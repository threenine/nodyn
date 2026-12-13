use cosmic::applet::token::subscription::{
    TokenRequest, TokenUpdate, activation_token_subscription,
};
use cosmic::cctk::sctk::reexports::calloop;
use cosmic::cosmic_config::CosmicConfigEntry;
use cosmic::iced::platform_specific::shell::wayland::commands::popup::{destroy_popup, get_popup};
use cosmic::iced::window::Id;
use cosmic::iced::{Limits, Subscription};
use cosmic::prelude::*;
use cosmic::widget;
use nodyn_core::account::{AccountState, state_config};

/// Icon shown in the panel. Installed by `just install`.
const ICON: &str = "io.threenine.Nodyn";

/// Command that starts the full app. Installed by `just install`.
const APP_EXEC: &str = "nodyn";

#[derive(Default)]
pub struct Applet {
    core: cosmic::Core,
    popup: Option<Id>,
    /// Who is signed in, as the app last reported.
    account: AccountState,
    /// Asks the compositor for an activation token, so the app window gets focus.
    token_tx: Option<calloop::channel::Sender<TokenRequest>>,
}

#[derive(Debug, Clone)]
pub enum Message {
    TogglePopup,
    PopupClosed(Id),
    Account(AccountState),
    Token(TokenUpdate),
    OpenApp,
}

impl cosmic::Application for Applet {
    type Executor = cosmic::executor::Default;
    type Flags = ();
    type Message = Message;

    const APP_ID: &'static str = nodyn_core::APPLET_ID;

    fn core(&self) -> &cosmic::Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut cosmic::Core {
        &mut self.core
    }

    fn init(core: cosmic::Core, _flags: ()) -> (Self, Task<cosmic::Action<Message>>) {
        let account = state_config()
            .map(|config| AccountState::get_entry(&config).unwrap_or_else(|(_, state)| state))
            .unwrap_or_default();
        let applet = Self {
            core,
            account,
            ..Self::default()
        };
        (applet, Task::none())
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            self.core
                .watch_state::<AccountState>(nodyn_core::APP_ID)
                .map(|update| Message::Account(update.config)),
            activation_token_subscription(0).map(Message::Token),
        ])
    }

    fn on_close_requested(&self, id: Id) -> Option<Message> {
        Some(Message::PopupClosed(id))
    }

    fn view(&self) -> Element<'_, Message> {
        self.core
            .applet
            .icon_button(ICON)
            .on_press_down(Message::TogglePopup)
            .into()
    }

    fn view_window(&self, _id: Id) -> Element<'_, Message> {
        let mut content = widget::Column::new()
            .padding(16)
            .spacing(8)
            .push(widget::text::heading(nodyn_core::NAME));

        content = match self.account.short_npub() {
            Some(npub) => content
                .push(widget::text::body(format!("Signed in as {npub}")))
                .push(widget::button::standard("Open Nodyn").on_press(Message::OpenApp)),
            None => content
                .push(widget::text::body("Not signed in."))
                .push(widget::button::suggested("Sign in").on_press(Message::OpenApp)),
        };

        self.core.applet.popup_container(content).into()
    }

    fn update(&mut self, message: Message) -> Task<cosmic::Action<Message>> {
        match message {
            Message::TogglePopup => {
                if let Some(id) = self.popup.take() {
                    return destroy_popup(id);
                }
                let Some(parent) = self.core.main_window_id() else {
                    return Task::none();
                };
                let id = Id::unique();
                self.popup = Some(id);
                let mut settings = self
                    .core
                    .applet
                    .get_popup_settings(parent, id, None, None, None);
                // COSMIC applet popups are at most 360px wide.
                settings.positioner.size_limits = Limits::NONE
                    .min_width(300.0)
                    .max_width(360.0)
                    .min_height(120.0)
                    .max_height(1080.0);
                return get_popup(settings);
            }
            Message::PopupClosed(id) => {
                if self.popup == Some(id) {
                    self.popup = None;
                }
            }
            Message::Account(account) => self.account = account,
            Message::OpenApp => {
                let request = TokenRequest {
                    app_id: nodyn_core::APP_ID.to_string(),
                    exec: APP_EXEC.to_string(),
                };
                // Without a token channel, launch anyway: the window may just not
                // take focus.
                let sent = self
                    .token_tx
                    .as_ref()
                    .is_some_and(|tx| tx.send(request).is_ok());
                if !sent {
                    launch(APP_EXEC, None);
                }
                if let Some(id) = self.popup.take() {
                    return destroy_popup(id);
                }
            }
            Message::Token(TokenUpdate::Init(tx)) => self.token_tx = Some(tx),
            Message::Token(TokenUpdate::Finished) => self.token_tx = None,
            Message::Token(TokenUpdate::ActivationToken { token, exec }) => {
                launch(&exec, token.as_deref());
            }
        }
        Task::none()
    }

    fn style(&self) -> Option<cosmic::iced::theme::Style> {
        Some(cosmic::applet::style())
    }
}

/// Starts the app. It runs single instance, so if it is already open its window is
/// raised instead.
fn launch(exec: &str, token: Option<&str>) {
    let mut command = std::process::Command::new(exec);
    if let Some(token) = token {
        command
            .env("XDG_ACTIVATION_TOKEN", token)
            .env("DESKTOP_STARTUP_ID", token);
    }
    match command.spawn() {
        // Reap the child when it exits so it does not linger as a zombie.
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(error) => eprintln!("nodyn-applet: could not start {exec}: {error}"),
    }
}
