//! Nodyn desktop app.

mod app;
mod theme;

fn main() -> cosmic::iced::Result {
    let settings = cosmic::app::Settings::default()
        .theme(theme::brand_for_system())
        .size_limits(
            cosmic::iced::Limits::NONE
                .min_width(360.0)
                .min_height(240.0),
        );

    // A second launch is passed to the running window over D-Bus activation.
    cosmic::app::run_single_instance::<app::App>(settings, app::Flags)
}
