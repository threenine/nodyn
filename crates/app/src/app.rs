use std::fmt;
use std::sync::Arc;

use cosmic::app::CosmicFlags;
use cosmic::cosmic_config::CosmicConfigEntry;
use cosmic::iced::task::Handle;
use cosmic::iced::widget::qr_code;
use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget;
use nodyn_core::account::{AccountState, state_config};
use nodyn_core::session::{KeyringStore, SessionStore};
use nodyn_core::signer::{
    self, AuthUrlCallback, NostrConnectRequest, RemoteSigner, SignInError, SignedIn,
};

/// Launch flags. Later this will carry `--open <id>` from the applet.
#[derive(Debug, Clone, Default)]
pub struct Flags;

impl CosmicFlags for Flags {
    type SubCommand = String;
    type Args = Vec<String>;
}

/// Text typed into the bunker field. It may hold a connection secret, or a private key
/// pasted by mistake, so it never appears in `Debug` output.
#[derive(Clone, Default)]
pub struct Typed(String);

impl fmt::Debug for Typed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Typed(<redacted>)")
    }
}

enum Account {
    /// Loading the saved session and reconnecting at startup.
    Restoring,
    SignedOut,
    /// Waiting for the signer after a pasted `bunker://` link.
    WaitingForBunker,
    /// Showing a `nostrconnect://` QR code and waiting for a signer to scan it.
    WaitingForScan {
        uri: String,
        qr: Option<Box<qr_code::Data>>,
    },
    /// `signer` is `None` while the signer cannot be reached: reading still works,
    /// signing does not.
    SignedIn {
        npub: String,
        signer: Option<RemoteSigner>,
    },
}

/// What happened when the app tried to restore the saved session.
#[derive(Debug, Clone)]
pub enum Restored {
    NoSession,
    Connected(RemoteSigner),
    /// The session is kept, but the signer did not answer.
    Offline {
        npub: String,
        error: SignInError,
    },
    /// The session cannot be used and has been deleted.
    Discarded(SignInError),
    KeyringFailed(SignInError),
}

#[derive(Debug, Clone)]
pub enum Message {
    Restored(Restored),
    BunkerInput(Typed),
    ToggleBunkerVisible,
    ConnectBunker,
    ShowQrCode,
    CopyUri,
    Cancel,
    SignInFinished(Result<SignedIn, SignInError>),
    Retry,
    Reconnected(Result<RemoteSigner, SignInError>),
    SignOut,
    SignedOut(Result<(), SignInError>),
    DismissError,
}

pub struct App {
    core: cosmic::Core,
    account: Account,
    bunker_input: Typed,
    bunker_visible: bool,
    error: Option<String>,
    /// Aborts the sign-in in progress when the user presses Cancel.
    pending: Option<Handle>,
}

impl cosmic::Application for App {
    type Executor = cosmic::executor::Default;
    type Flags = Flags;
    type Message = Message;

    const APP_ID: &'static str = nodyn_core::APP_ID;

    fn core(&self) -> &cosmic::Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut cosmic::Core {
        &mut self.core
    }

    fn init(core: cosmic::Core, _flags: Flags) -> (Self, Task<cosmic::Action<Message>>) {
        let title = core.set_title(None, nodyn_core::NAME.to_string());
        let app = Self {
            core,
            account: Account::Restoring,
            bunker_input: Typed::default(),
            bunker_visible: false,
            error: None,
            pending: None,
        };
        let restore = cosmic::task::future(async { Message::Restored(restore_session().await) });
        (app, Task::batch([title, restore]))
    }

    fn view(&self) -> Element<'_, Message> {
        let content = match &self.account {
            Account::Restoring => waiting("Connecting to your signer…", None),
            Account::SignedOut => self.sign_in_view(),
            Account::WaitingForBunker => waiting(
                "Waiting for your signer. Approve the connection there if it asks.",
                Some(Message::Cancel),
            ),
            Account::WaitingForScan { qr, .. } => scan_view(qr.as_deref()),
            Account::SignedIn { npub, signer } => account_view(npub, signer.is_some()),
        };

        let mut column = widget::Column::new().spacing(16).max_width(480);
        if let Some(error) = &self.error {
            column = column.push(widget::warning(error.as_str()).on_close(Message::DismissError));
        }
        column = column.push(content);

        widget::container(column)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(24)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .into()
    }

    fn update(&mut self, message: Message) -> Task<cosmic::Action<Message>> {
        match message {
            Message::Restored(outcome) => self.restored(outcome),
            Message::BunkerInput(text) => self.bunker_input = text,
            Message::ToggleBunkerVisible => self.bunker_visible = !self.bunker_visible,
            Message::ConnectBunker => return self.connect_bunker(),
            Message::ShowQrCode => return self.show_qr_code(),
            Message::CopyUri => {
                if let Account::WaitingForScan { uri, .. } = &self.account {
                    return cosmic::iced::clipboard::write(uri.clone());
                }
            }
            Message::Cancel => {
                if let Some(handle) = self.pending.take() {
                    handle.abort();
                }
                self.account = Account::SignedOut;
            }
            Message::SignInFinished(result) => {
                self.pending = None;
                match result {
                    Ok(signed_in) => {
                        self.error = None;
                        self.bunker_input = Typed::default();
                        self.signed_in(signed_in.signer.npub(), Some(signed_in.signer));
                    }
                    Err(error) => {
                        self.error = Some(error.to_string());
                        self.account = Account::SignedOut;
                    }
                }
            }
            Message::Retry => {
                self.error = None;
                return cosmic::task::future(async {
                    let result = match KeyringStore.load().await {
                        Ok(Some(session)) => signer::restore(&session, open_auth_url()).await,
                        Ok(None) => Err(SignInError::CorruptSession("no saved session".into())),
                        Err(error) => Err(error),
                    };
                    Message::Reconnected(result)
                });
            }
            Message::Reconnected(result) => match result {
                Ok(signer) => self.signed_in(signer.npub(), Some(signer)),
                Err(error) => self.error = Some(error.to_string()),
            },
            Message::SignOut => {
                let signer = match &mut self.account {
                    Account::SignedIn { signer, .. } => signer.take(),
                    _ => None,
                };
                self.account = Account::SignedOut;
                publish_account(None);
                return cosmic::task::future(async move {
                    if let Some(signer) = signer {
                        signer.shutdown().await;
                    }
                    Message::SignedOut(KeyringStore.clear().await)
                });
            }
            Message::SignedOut(result) => {
                if let Err(error) = result {
                    self.error = Some(format!(
                        "Signed out, but the saved sign-in could not be deleted. {error}"
                    ));
                }
            }
            Message::DismissError => self.error = None,
        }
        Task::none()
    }
}

impl App {
    fn restored(&mut self, outcome: Restored) {
        match outcome {
            Restored::NoSession => {
                self.account = Account::SignedOut;
                publish_account(None);
            }
            Restored::Connected(signer) => self.signed_in(signer.npub(), Some(signer)),
            Restored::Offline { npub, error } => {
                self.error = Some(error.to_string());
                self.signed_in(npub, None);
            }
            Restored::Discarded(error) | Restored::KeyringFailed(error) => {
                self.error = Some(error.to_string());
                self.account = Account::SignedOut;
                publish_account(None);
            }
        }
    }

    fn signed_in(&mut self, npub: String, signer: Option<RemoteSigner>) {
        publish_account(Some(npub.clone()));
        self.account = Account::SignedIn { npub, signer };
    }

    fn connect_bunker(&mut self) -> Task<cosmic::Action<Message>> {
        let uri = match signer::parse_bunker_uri(&self.bunker_input.0) {
            Ok(uri) => uri,
            Err(error) => {
                // Do not keep a pasted private key in the field.
                if error == SignInError::PrivateKeyRejected {
                    self.bunker_input = Typed::default();
                }
                self.error = Some(error.to_string());
                return Task::none();
            }
        };
        self.error = None;
        self.account = Account::WaitingForBunker;
        self.start(async move { sign_in(signer::connect_bunker(uri, open_auth_url()).await).await })
    }

    fn show_qr_code(&mut self) -> Task<cosmic::Action<Message>> {
        let request = NostrConnectRequest::new();
        let uri = request.uri();
        let qr = qr_code::Data::new(&uri).ok().map(Box::new);
        self.error = None;
        self.account = Account::WaitingForScan { uri, qr };
        self.start(async move { sign_in(request.connect(open_auth_url()).await).await })
    }

    fn start(
        &mut self,
        future: impl Future<Output = Result<SignedIn, SignInError>> + Send + 'static,
    ) -> Task<cosmic::Action<Message>> {
        let (task, handle) =
            cosmic::task::future(async move { Message::SignInFinished(future.await) }).abortable();
        self.pending = Some(handle);
        task
    }

    fn sign_in_view(&self) -> Element<'_, Message> {
        let input = widget::secure_input(
            "bunker://…",
            self.bunker_input.0.as_str(),
            Some(Message::ToggleBunkerVisible),
            !self.bunker_visible,
        )
        .on_input(|text| Message::BunkerInput(Typed(text)))
        .on_submit(|_| Message::ConnectBunker);

        widget::Column::new()
            .spacing(16)
            .push(widget::text::title3("Sign in to Nodyn"))
            .push(widget::text::body(
                "Nodyn signs through your remote signer, such as Bancwr or Symudol. \
                 It never asks for your private key.",
            ))
            .push(
                widget::settings::section()
                    .title("Paste a connection link")
                    .add(widget::Column::new().spacing(8).push(input).push(
                        widget::button::suggested("Connect").on_press(Message::ConnectBunker),
                    )),
            )
            .push(
                widget::settings::section()
                    .title("Or scan with your signer")
                    .add(widget::button::standard("Show QR code").on_press(Message::ShowQrCode)),
            )
            .into()
    }
}

fn waiting(text: &str, cancel: Option<Message>) -> Element<'_, Message> {
    let mut column = widget::Column::new()
        .spacing(16)
        .align_x(Alignment::Center)
        .push(widget::progress_bar::indeterminate_circular())
        .push(widget::text::body(text));
    if let Some(cancel) = cancel {
        column = column.push(widget::button::standard("Cancel").on_press(cancel));
    }
    column.into()
}

fn scan_view(qr: Option<&qr_code::Data>) -> Element<'_, Message> {
    let mut column = widget::Column::new()
        .spacing(16)
        .align_x(Alignment::Center)
        .push(widget::text::title3("Scan with your signer"))
        .push(widget::text::body(
            "Scan this code with a signer app such as Symudol, or copy the link into your signer.",
        ));
    if let Some(qr) = qr {
        column = column.push(widget::qr_code(qr).total_size(240));
    }
    column
        .push(
            widget::Row::new()
                .spacing(8)
                .push(widget::button::standard("Copy link").on_press(Message::CopyUri))
                .push(widget::button::standard("Cancel").on_press(Message::Cancel)),
        )
        .push(widget::text::caption("Waiting for your signer…"))
        .into()
}

fn account_view(npub: &str, connected: bool) -> Element<'_, Message> {
    let status: Element<'_, Message> = if connected {
        widget::text::body("Connected to your signer.").into()
    } else {
        widget::Column::new()
            .spacing(8)
            .push(widget::text::body(
                "Your signer cannot be reached, so Nodyn cannot sign or post. Reading still works.",
            ))
            .push(widget::button::standard("Try again").on_press(Message::Retry))
            .into()
    };

    widget::Column::new()
        .spacing(16)
        .push(widget::text::title3("Account"))
        .push(
            widget::settings::section()
                .title("Signed in as")
                .add(widget::text::body(npub))
                .add(status),
        )
        .push(widget::button::destructive("Sign out").on_press(Message::SignOut))
        .into()
}

/// Saves a new session before reporting sign-in, so a restart restores it.
async fn sign_in(result: Result<SignedIn, SignInError>) -> Result<SignedIn, SignInError> {
    let signed_in = result?;
    if let Err(error) = KeyringStore.save(&signed_in.session).await {
        signed_in.signer.shutdown().await;
        return Err(error);
    }
    Ok(signed_in)
}

async fn restore_session() -> Restored {
    let session = match KeyringStore.load().await {
        Ok(Some(session)) => session,
        Ok(None) => return Restored::NoSession,
        Err(error @ SignInError::CorruptSession(_)) => {
            let _ = KeyringStore.clear().await;
            return Restored::Discarded(error);
        }
        Err(error) => return Restored::KeyringFailed(error),
    };
    match signer::restore(&session, open_auth_url()).await {
        Ok(signer) => Restored::Connected(signer),
        Err(error @ (SignInError::AccountChanged | SignInError::CorruptSession(_))) => {
            let _ = KeyringStore.clear().await;
            Restored::Discarded(error)
        }
        Err(error) => match session.npub() {
            Some(npub) => Restored::Offline { npub, error },
            None => Restored::Discarded(SignInError::CorruptSession(
                "the saved public key is invalid".into(),
            )),
        },
    }
}

/// Opens an `auth_url` from the signer in the default browser. The core only passes
/// `https` URLs through.
fn open_auth_url() -> AuthUrlCallback {
    Arc::new(|url: String| {
        if let Err(error) = std::process::Command::new("xdg-open").arg(&url).spawn() {
            eprintln!("nodyn: could not open the signer's approval page: {error}");
        }
    })
}

/// Tells the applet who is signed in. Holds the public `npub` only.
fn publish_account(npub: Option<String>) {
    let result = state_config().and_then(|config| AccountState { npub }.write_entry(&config));
    if let Err(error) = result {
        eprintln!("nodyn: could not save the account state: {error}");
    }
}
