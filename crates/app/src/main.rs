//! Nodyn desktop app.

mod app;
mod checking;
mod feed;
mod followers;
mod follows;
mod notes;
mod people;
mod theme;
mod views;
mod widgets;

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
                // Below this, the toolbar's items no longer all fit.
                .min_height(440.0),
        );

    // A second launch is passed to the running window over D-Bus activation.
    cosmic::app::run_single_instance::<app::App>(settings, app::Flags)
}
