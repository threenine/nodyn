use cosmic::app::CosmicFlags;
use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget;

/// Launch flags. Later this will carry `--open <id>` from the applet.
#[derive(Debug, Clone, Default)]
pub struct Flags;

impl CosmicFlags for Flags {
    type SubCommand = String;
    type Args = Vec<String>;
}

pub struct App {
    core: cosmic::Core,
}

#[derive(Debug, Clone)]
pub enum Message {}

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
        (
            Self { core },
            Task::batch([title, crate::theme::load_fonts()]),
        )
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
        widget::container(widget::text::title3("Nothing here yet."))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .into()
    }

    fn update(&mut self, message: Message) -> Task<cosmic::Action<Message>> {
        match message {}
    }
}
