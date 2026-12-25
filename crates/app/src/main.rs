//! Nodyn desktop app.

mod app;
mod theme;
mod views;

/// When Nodyn was launched. Read first thing in `main`.
static LAUNCHED: std::sync::LazyLock<std::time::Instant> =
    std::sync::LazyLock::new(std::time::Instant::now);

fn main() -> cosmic::iced::Result {
    std::sync::LazyLock::force(&LAUNCHED);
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
