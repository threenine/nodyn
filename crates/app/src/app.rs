use std::fmt;
use std::sync::Arc;

use cosmic::app::CosmicFlags;
use cosmic::cosmic_config::CosmicConfigEntry;
use cosmic::iced::futures::{Stream, StreamExt};
use cosmic::iced::task::Handle;
use cosmic::iced::widget::qr_code;
use cosmic::iced::{Alignment, Length, Subscription};
use cosmic::prelude::*;
use cosmic::widget;
use nodyn_core::account::{AccountState, shorten_npub, state_config};
use nodyn_core::reader::{
    self, About, Reader, ReaderSettings, RelayState, Request, Unavailable, Update,
};
use nodyn_core::session::{KeyringStore, Session, SessionStore};
use nodyn_core::signer::{
    self, AuthUrlCallback, NostrConnectRequest, RemoteSigner, SignInError, SignedIn,
};
use nodyn_core::store::Accounts;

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
    /// Deleting the session and saved events. A new sign-in waits for this, so its events
    /// are not deleted too.
    SigningOut,
    SignedOut,
    /// Waiting for the signer after a pasted `bunker://` link.
    WaitingForBunker,
    /// Showing a `nostrconnect://` QR code and waiting for a signer to scan it.
    WaitingForScan {
        uri: String,
        qr: Option<Box<qr_code::Data>>,
    },
    /// Signed in. The `npub` comes from the saved session, so it shows even while
    /// the signer cannot be reached.
    SignedIn {
        npub: String,
        link: Link,
        /// What to read. From the session, so reading does not wait for the signer.
        /// `None` if the saved session is unreadable, which reconnecting reports.
        reader: Option<ReaderSettings>,
    },
}

/// The connection to the signer while signed in.
enum Link {
    Connected(RemoteSigner),
    /// Reconnecting from the saved session.
    Reconnecting,
    /// The signer did not answer: reading still works, signing does not.
    Offline,
    /// The signer answered but refused, for example because the user removed Nodyn
    /// there. The session is kept until the user tries again or signs in again.
    Refused,
}

impl Link {
    /// The state after a reconnect fails with an error that does not end the session.
    fn after_failure(error: &SignInError) -> Self {
        match error {
            SignInError::Rejected(_) => Self::Refused,
            _ => Self::Offline,
        }
    }
}

/// Tells the reader for one sign-in from the reader for another, so a late update from
/// an earlier one is ignored.
type SignInNumber = u64;

/// What the reader has reported since the user signed in.
#[derive(Default)]
struct Reading {
    sign_in: SignInNumber,
    reader: Option<Reader>,
    // Nothing shows this yet. That starts with the loading and offline states
    // (threenine/workspace#191).
    #[allow(dead_code)]
    unavailable: Option<Unavailable>,
    relays: Vec<RelayState>,
}

impl Reading {
    /// Forgets the last sign-in's reader and ignores anything it still sends.
    fn reset(&mut self) {
        *self = Self {
            sign_in: self.sign_in + 1,
            ..Self::default()
        };
    }

    fn update(&mut self, sign_in: SignInNumber, update: Update) {
        if sign_in != self.sign_in {
            return;
        }
        match update {
            Update::Started(reader) => {
                request_newest(&reader);
                self.reader = Some(reader);
            }
            Update::Unavailable(reason) => {
                self.unavailable = Some(reason);
                self.relays.clear();
            }
            Update::Relays(relays) => {
                // The first time, the requests made at the start are still waiting for these.
                let changed = !self.relays.is_empty();
                self.relays = relays;
                if changed && let Some(reader) = &self.reader {
                    request_newest(reader);
                }
            }
            Update::Relay(state) => {
                if let Some(relay) = self.relays.iter_mut().find(|r| r.address == state.address) {
                    *relay = state;
                }
            }
            // The reader has saved these. Showing them starts with the profile and note
            // views (threenine/workspace#186 and #187).
            Update::Saved { .. }
            | Update::Event { .. }
            | Update::Deleted(_)
            | Update::Answered { .. }
            | Update::Finished(_) => {}
        }
    }
}

/// With `NODYN_TIMING` set, prints how long after launch saved events arrived, to check the
/// startup target (under one second).
fn log_timing(events: usize) {
    if std::env::var_os("NODYN_TIMING").is_some() {
        let elapsed = crate::LAUNCHED.elapsed().as_millis();
        eprintln!("nodyn: {events} saved events after {elapsed} ms");
    }
}

/// Asks for the user's own newest events: profile, follow list and relay list, then notes,
/// then deletions. Separately, so many of one kind cannot crowd out another.
fn request_newest(reader: &Reader) {
    for (kinds, limit) in [(vec![0, 3, 10002], 10), (vec![1], 50), (vec![5], 500)] {
        // `None` means reading has stopped, which ends the subscription too.
        let _ = reader.request(Request {
            about: About::FromUser,
            kinds,
            limit,
            until: None,
        });
    }
}

/// Runs the reader for one sign-in. iced drops the stream when the subscription ends,
/// which closes every relay connection and the saved events.
fn read_relays(
    (sign_in, settings, accounts): &(SignInNumber, ReaderSettings, Accounts),
) -> impl Stream<Item = Message> + use<> {
    let sign_in = *sign_in;
    reader::read(settings.clone(), accounts.clone())
        .map(move |update| Message::Reading(sign_in, update))
}

/// What the app found in the keyring at startup.
#[derive(Debug, Clone)]
pub enum Loaded {
    NoSession,
    Session {
        npub: String,
        session: Session,
    },
    /// The session cannot be used and has been deleted, with any saved events.
    Discarded(SignInError),
    KeyringFailed(SignInError),
}

/// Tells one sign-in or reconnect attempt from another, so a result that arrives
/// after the user has moved on (Cancel, Sign out, a newer attempt) is ignored.
type Attempt = u64;

#[derive(Debug, Clone)]
pub enum Message {
    Loaded(Loaded),
    BunkerInput(Typed),
    ToggleBunkerVisible,
    ConnectBunker,
    ShowQrCode,
    CopyUri,
    CopyNpub,
    Cancel,
    SignInFinished(Attempt, Result<SignedIn, SignInError>),
    Retry,
    Reconnected(Attempt, Result<RemoteSigner, SignInError>),
    SignOut,
    /// Holds what could not be deleted, for the user.
    SignedOut(Result<(), String>),
    Reading(SignInNumber, Update),
    DismissError,
}

pub struct App {
    core: cosmic::Core,
    account: Account,
    bunker_input: Typed,
    bunker_visible: bool,
    error: Option<String>,
    /// Aborts the sign-in or reconnect in progress.
    pending: Option<Handle>,
    /// The current attempt. Results from any other attempt are stale.
    attempt: Attempt,
    reading: Reading,
    /// Where events are saved.
    accounts: Accounts,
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
        let accounts = Accounts::in_data_folder();
        let load = cosmic::task::future({
            let accounts = accounts.clone();
            async move { Message::Loaded(load_session(&accounts).await) }
        });
        let app = Self {
            core,
            account: Account::Restoring,
            bunker_input: Typed::default(),
            bunker_visible: false,
            error: None,
            pending: None,
            attempt: 0,
            reading: Reading::default(),
            accounts,
        };
        (app, Task::batch([title, crate::theme::load_fonts(), load]))
    }

    /// Reads from the user's relays while they are signed in.
    fn subscription(&self) -> Subscription<Message> {
        match &self.account {
            Account::SignedIn {
                reader: Some(settings),
                ..
            } => Subscription::run_with(
                (
                    self.reading.sign_in,
                    settings.clone(),
                    self.accounts.clone(),
                ),
                read_relays,
            ),
            _ => Subscription::none(),
        }
    }

    /// Keeps the threenine theme when the user switches COSMIC between light and dark.
    fn system_theme_mode_update(
        &mut self,
        _keys: &[&'static str],
        mode: &cosmic::cosmic_theme::ThemeMode,
    ) -> Task<cosmic::Action<Message>> {
        cosmic::command::set_theme(crate::theme::brand(mode.is_dark))
    }

    fn view(&self) -> Element<'_, Message> {
        let content = match &self.account {
            Account::Restoring => waiting("Loading your sign-in…", None),
            Account::SigningOut => waiting("Signing out…", None),
            Account::SignedOut => self.sign_in_view(),
            Account::WaitingForBunker => waiting(
                "Waiting for your signer. Approve the connection there if it asks.",
                Some(Message::Cancel),
            ),
            Account::WaitingForScan { qr, .. } => scan_view(qr.as_deref()),
            Account::SignedIn { npub, link, .. } => account_view(npub, link),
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
            Message::Loaded(loaded) => return self.loaded(loaded),
            Message::BunkerInput(text) => self.bunker_input = text,
            Message::ToggleBunkerVisible => self.bunker_visible = !self.bunker_visible,
            Message::ConnectBunker => return self.connect_bunker(),
            Message::ShowQrCode => return self.show_qr_code(),
            Message::CopyUri => {
                if let Account::WaitingForScan { uri, .. } = &self.account {
                    return cosmic::iced::clipboard::write(uri.clone());
                }
            }
            Message::CopyNpub => {
                if let Account::SignedIn { npub, .. } = &self.account {
                    return cosmic::iced::clipboard::write(npub.clone());
                }
            }
            Message::Cancel => {
                if self.is_waiting() {
                    self.stop_pending();
                    self.account = Account::SignedOut;
                }
            }
            Message::SignInFinished(attempt, result) => {
                return self.sign_in_finished(attempt, result);
            }
            Message::Retry => {
                if let Account::SignedIn { link, .. } = &mut self.account
                    && matches!(link, Link::Offline | Link::Refused)
                {
                    *link = Link::Reconnecting;
                    self.error = None;
                    return self.reconnect(None);
                }
            }
            Message::Reconnected(attempt, result) => return self.reconnected(attempt, result),
            Message::SignOut => {
                self.stop_pending();
                // A reconnect error means nothing on the sign-in page.
                self.error = None;
                let signer = match std::mem::replace(&mut self.account, Account::SigningOut) {
                    Account::SignedIn {
                        link: Link::Connected(signer),
                        ..
                    } => Some(signer),
                    _ => None,
                };
                return self.end_session(signer);
            }
            Message::SignedOut(result) => {
                self.account = Account::SignedOut;
                if let Err(error) = result {
                    // Keep the reason the session ended, if there is one.
                    let reason = self
                        .error
                        .take()
                        .map(|e| format!("{e} "))
                        .unwrap_or_default();
                    self.error = Some(format!("{reason}{error}"));
                }
            }
            Message::Reading(sign_in, update) => {
                if let Update::Saved { events, .. } = &update {
                    log_timing(events.len());
                }
                self.reading.update(sign_in, update);
            }
            Message::DismissError => self.error = None,
        }
        Task::none()
    }
}

impl App {
    fn loaded(&mut self, loaded: Loaded) -> Task<cosmic::Action<Message>> {
        match loaded {
            Loaded::NoSession => self.sign_out_locally(None),
            Loaded::Session { npub, session } => {
                // Show the account straight away and reconnect behind it, so an
                // offline signer does not hold up the app.
                self.signed_in(npub, Link::Reconnecting, &session);
                return self.reconnect(Some(session));
            }
            Loaded::Discarded(error) | Loaded::KeyringFailed(error) => {
                self.sign_out_locally(Some(error));
            }
        }
        Task::none()
    }

    /// Shows the account, starts reading and tells the applet.
    fn signed_in(&mut self, npub: String, link: Link, session: &Session) {
        publish_account(Some(npub.clone()));
        self.reading.reset();
        self.account = Account::SignedIn {
            npub,
            link,
            reader: session.reader_settings(),
        };
    }

    /// Stops reading, then deletes the saved events and the session. The sign-in page shows
    /// when that is done.
    fn end_session(&mut self, signer: Option<RemoteSigner>) -> Task<cosmic::Action<Message>> {
        // Ends the subscription, so the reader closes the saved events.
        self.account = Account::SigningOut;
        self.reading.reset();
        publish_account(None);
        let accounts = self.accounts.clone();
        cosmic::task::future(async move {
            if let Some(signer) = signer {
                signer.shutdown().await;
            }
            Message::SignedOut(delete_session(&accounts, &KeyringStore).await)
        })
    }

    /// Shows the sign-in page, with an optional error, and tells the applet.
    fn sign_out_locally(&mut self, error: Option<SignInError>) {
        if let Some(error) = error {
            self.error = Some(error.to_string());
        }
        self.account = Account::SignedOut;
        self.reading.reset();
        publish_account(None);
    }

    fn is_waiting(&self) -> bool {
        matches!(
            self.account,
            Account::WaitingForBunker | Account::WaitingForScan { .. }
        )
    }

    /// Aborts the attempt in progress and makes any result it still sends stale.
    fn stop_pending(&mut self) {
        if let Some(handle) = self.pending.take() {
            handle.abort();
        }
        self.attempt += 1;
    }

    fn sign_in_finished(
        &mut self,
        attempt: Attempt,
        result: Result<SignedIn, SignInError>,
    ) -> Task<cosmic::Action<Message>> {
        if attempt != self.attempt || !self.is_waiting() {
            // The user cancelled, but the signer answered first. The sign-in task
            // already saved the session, so undo that too.
            if let Ok(signed_in) = result {
                return Task::future(async move {
                    signed_in.signer.shutdown().await;
                    let _ = KeyringStore.clear().await;
                })
                .discard();
            }
            return Task::none();
        }
        self.pending = None;
        match result {
            Ok(signed_in) => {
                self.error = None;
                self.bunker_input = Typed::default();
                let npub = signed_in.signer.npub();
                self.signed_in(npub, Link::Connected(signed_in.signer), &signed_in.session);
            }
            Err(error) => {
                self.error = Some(error.to_string());
                self.account = Account::SignedOut;
            }
        }
        Task::none()
    }

    /// Reconnects from `session`, or from the keyring if `None`.
    fn reconnect(&mut self, session: Option<Session>) -> Task<cosmic::Action<Message>> {
        self.start(move |attempt| async move {
            let session = match session {
                Some(session) => Ok(session),
                None => KeyringStore
                    .load()
                    .await
                    .and_then(|saved| saved.ok_or(SignInError::NoSession)),
            };
            let result = match session {
                Ok(session) => signer::restore(&session, open_auth_url()).await,
                Err(error) => Err(error),
            };
            Message::Reconnected(attempt, result)
        })
    }

    fn reconnected(
        &mut self,
        attempt: Attempt,
        result: Result<RemoteSigner, SignInError>,
    ) -> Task<cosmic::Action<Message>> {
        let current = attempt == self.attempt
            && matches!(
                self.account,
                Account::SignedIn {
                    link: Link::Reconnecting,
                    ..
                }
            );
        if !current {
            // The user signed out meanwhile: close the connection and keep them
            // signed out.
            if let Ok(signer) = result {
                return Task::future(signer.shutdown()).discard();
            }
            return Task::none();
        }
        self.pending = None;
        let Account::SignedIn { link, .. } = &mut self.account else {
            return Task::none();
        };
        match result {
            Ok(signer) => *link = Link::Connected(signer),
            Err(error) if error.ends_session() => {
                self.error = Some(error.to_string());
                return self.end_session(None);
            }
            Err(error) => {
                *link = Link::after_failure(&error);
                self.error = Some(error.to_string());
            }
        }
        Task::none()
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
        self.start(move |attempt| async move {
            let result = sign_in(signer::connect_bunker(uri, open_auth_url()).await).await;
            Message::SignInFinished(attempt, result)
        })
    }

    fn show_qr_code(&mut self) -> Task<cosmic::Action<Message>> {
        let request = NostrConnectRequest::new();
        let uri = request.uri();
        let qr = qr_code::Data::new(&uri).ok().map(Box::new);
        self.error = None;
        self.account = Account::WaitingForScan { uri, qr };
        self.start(move |attempt| async move {
            let result = sign_in(request.connect(open_auth_url()).await).await;
            Message::SignInFinished(attempt, result)
        })
    }

    /// Starts a new attempt, replacing any in progress, and keeps its abort handle.
    fn start<F>(&mut self, attempt: impl FnOnce(Attempt) -> F) -> Task<cosmic::Action<Message>>
    where
        F: Future<Output = Message> + Send + 'static,
    {
        self.stop_pending();
        let (task, handle) = cosmic::task::future(attempt(self.attempt)).abortable();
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

fn account_view<'a>(npub: &str, link: &Link) -> Element<'a, Message> {
    // The whole key is one long word that does not fit the section, so show it
    // shortened. Copy gives the whole key.
    let public_key = widget::Row::new()
        .spacing(8)
        .align_y(Alignment::Center)
        .push(widget::text::body(shorten_npub(npub)).width(Length::Fill))
        .push(widget::button::standard("Copy").on_press(Message::CopyNpub));

    let status: Element<'_, Message> = match link {
        Link::Connected(_) => widget::text::body("Connected to your signer.").into(),
        Link::Reconnecting => widget::Row::new()
            .spacing(8)
            .align_y(Alignment::Center)
            .push(widget::progress_bar::indeterminate_circular().size(16.0))
            .push(widget::text::body("Reconnecting to your signer…"))
            .into(),
        Link::Offline => widget::Column::new()
            .spacing(8)
            .push(widget::text::body(
                "Your signer cannot be reached, so Nodyn cannot sign or post. Reading still works.",
            ))
            .push(widget::button::standard("Try again").on_press(Message::Retry))
            .into(),
        Link::Refused => widget::Column::new()
            .spacing(8)
            .push(widget::text::body(
                "Your signer refused to reconnect, so Nodyn cannot sign or post. \
                 If you removed Nodyn from your signer, sign in again. Reading still works.",
            ))
            .push(
                widget::Row::new()
                    .spacing(8)
                    .push(widget::button::standard("Try again").on_press(Message::Retry))
                    // Signing out deletes the refused session and shows the sign-in page.
                    .push(widget::button::suggested("Sign in again").on_press(Message::SignOut)),
            )
            .into(),
    };

    widget::Column::new()
        .spacing(16)
        .push(widget::text::title3("Account"))
        .push(
            widget::settings::section()
                .title("Signed in as")
                .add(public_key)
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

/// Deletes the saved events, then the session. In that order, stopping in between never
/// leaves saved events with nobody signed in. Tries both, and says what is left.
async fn delete_session(accounts: &Accounts, store: &impl SessionStore) -> Result<(), String> {
    let mut left = Vec::new();
    if let Err(error) = accounts.remove_all_except(None).await {
        left.push(format!(
            "Signed out, but your saved events could not be deleted. {error}"
        ));
    }
    if let Err(error) = store.clear().await {
        left.push(format!(
            "Signed out, but the saved sign-in could not be deleted. {error}"
        ));
    }
    if left.is_empty() {
        Ok(())
    } else {
        Err(left.join(" "))
    }
}

/// Reads the saved session, and deletes events saved for anyone else, in case an earlier
/// sign-out was cut short. Reconnecting happens afterwards, in the background.
async fn load_session(accounts: &Accounts) -> Loaded {
    let loaded = find_session().await;
    let keep = match &loaded {
        Loaded::Session { session, .. } => Some(session.public_key()),
        Loaded::NoSession | Loaded::Discarded(_) => None,
        // Someone may still be signed in.
        Loaded::KeyringFailed(_) => return loaded,
    };
    if let Err(error) = accounts.remove_all_except(keep).await {
        eprintln!("nodyn: could not delete old saved events: {error}");
    }
    loaded
}

async fn find_session() -> Loaded {
    match KeyringStore.load().await {
        Ok(Some(session)) => {
            if let Some(npub) = session.npub() {
                Loaded::Session { npub, session }
            } else {
                let _ = KeyringStore.clear().await;
                Loaded::Discarded(SignInError::CorruptSession(
                    "the saved public key is invalid".into(),
                ))
            }
        }
        Ok(None) => Loaded::NoSession,
        Err(error @ SignInError::CorruptSession(_)) => {
            let _ = KeyringStore.clear().await;
            Loaded::Discarded(error)
        }
        Err(error) => Loaded::KeyringFailed(error),
    }
}

/// Opens an `auth_url` from the signer in the default browser. The core only passes
/// `https` URLs through.
fn open_auth_url() -> AuthUrlCallback {
    Arc::new(|url: String| {
        match std::process::Command::new("xdg-open").arg(&url).spawn() {
            // Reap xdg-open when it exits so it does not linger as a zombie.
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(error) => eprintln!("nodyn: could not open the signer's approval page: {error}"),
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

#[cfg(test)]
mod tests {
    use nodyn_core::reader::{Connection, RelayAddress, RelayRole};
    use nodyn_core::session::MemoryStore;

    use super::*;

    fn relay(address: &str, connection: Connection) -> RelayState {
        RelayState {
            address: RelayAddress::parse(address).unwrap(),
            role: RelayRole::Both,
            connection,
            results: 0,
            failure: None,
        }
    }

    #[test]
    fn keeps_the_latest_state_of_each_relay() {
        let mut reading = Reading::default();
        let (a, b) = ("wss://a.example", "wss://b.example");
        reading.update(
            0,
            Update::Relays(vec![
                relay(a, Connection::Connecting),
                relay(b, Connection::Connecting),
            ]),
        );
        reading.update(0, Update::Relay(relay(b, Connection::Connected)));
        assert_eq!(
            reading.relays,
            [
                relay(a, Connection::Connecting),
                relay(b, Connection::Connected)
            ]
        );
    }

    #[test]
    fn ignores_updates_from_an_earlier_sign_in() {
        let mut reading = Reading::default();
        let relays = vec![relay("wss://a.example", Connection::Connected)];
        reading.update(0, Update::Relays(relays.clone()));
        reading.update(0, Update::Unavailable(Unavailable::NoRelayList));

        reading.reset();
        assert!(reading.relays.is_empty() && reading.unavailable.is_none());
        reading.update(0, Update::Relays(relays.clone()));
        reading.update(0, Update::Unavailable(Unavailable::NoRelayList));
        assert!(reading.relays.is_empty() && reading.unavailable.is_none());

        reading.update(1, Update::Relays(relays.clone()));
        assert_eq!(reading.relays, relays);
    }

    /// Reads for real, from a relay address nothing listens on.
    #[tokio::test]
    async fn asks_for_the_users_events_when_reading_starts() {
        let key = "82341f882b6eabcd2ba7f1ef90aad961cf074af15b9ef44a09f9d2a8fbfbe6a2";
        let settings = ReaderSettings::new(key, []).unwrap();
        let folder = tempfile::tempdir().unwrap();
        let accounts = Accounts::at(folder.path().join("accounts"));
        let mut reading = Reading::default();
        let mut updates = Box::pin(reader::read(settings, accounts.clone()));
        let mut saved = 0;
        while reading.unavailable.is_none() || saved < 3 {
            let update = updates.next().await.unwrap();
            saved += usize::from(matches!(update, Update::Saved { .. }));
            reading.update(0, update);
        }
        assert_eq!(saved, 3);

        let store = MemoryStore::default();
        drop(updates);
        assert_eq!(delete_session(&accounts, &store).await, Ok(()));
        assert_eq!(
            std::fs::read_dir(folder.path().join("accounts"))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn a_refusal_is_not_shown_as_offline() {
        assert!(matches!(
            Link::after_failure(&SignInError::Rejected("revoked".into())),
            Link::Refused
        ));
        for error in [
            SignInError::Timeout,
            SignInError::Signer("relay down".into()),
            SignInError::Keyring("locked".into()),
        ] {
            assert!(
                matches!(Link::after_failure(&error), Link::Offline),
                "{error:?}"
            );
        }
    }
}
