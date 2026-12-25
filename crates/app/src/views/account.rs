//! The signed-in user's account.

use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget;
use nodyn_core::account::shorten_npub;

use crate::app::{Link, Message};

/// Who is signed in, whether their signer can be reached, and Sign out.
pub fn account<'a>(npub: &str, link: &Link) -> Element<'a, Message> {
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
                    .push(widget::button::suggested("Sign in again").on_press(Message::SignOut))
                    // Too wide for one line in the narrowest window.
                    .wrap(),
            )
            .into(),
    };

    widget::Column::new()
        .spacing(16)
        .push(
            widget::settings::section()
                .title("Signed in as")
                .add(public_key)
                .add(status),
        )
        .push(widget::button::destructive("Sign out").on_press(Message::SignOut))
        .into()
}
