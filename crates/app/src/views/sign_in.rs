//! The screens before someone is signed in.

use cosmic::iced::Alignment;
use cosmic::iced::widget::qr_code;
use cosmic::prelude::*;
use cosmic::widget;
use nodyn_core::sign_in_relays::SignInRelays;

use crate::app::{Message, Typed};

/// Where the user pastes a connection link or asks for a QR code.
pub fn sign_in(typed: &Typed, visible: bool) -> Element<'_, Message> {
    let input = widget::secure_input(
        "bunker://…",
        typed.0.as_str(),
        Some(Message::ToggleBunkerVisible),
        !visible,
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
                .add(
                    widget::Column::new().spacing(8).push(input).push(
                        widget::button::suggested("Connect").on_press(Message::ConnectBunker),
                    ),
                ),
        )
        .push(
            widget::settings::section()
                .title("Or scan with your signer")
                .add(
                    widget::Row::new()
                        .spacing(8)
                        .push(
                            widget::button::standard("Show QR code").on_press(Message::ShowQrCode),
                        )
                        .push(widget::button::text("Change relays").on_press(Message::EditRelays))
                        // Too wide for one line in the narrowest window.
                        .wrap(),
                ),
        )
        .into()
}

/// What signing out could not delete, with a way to try again.
pub fn left_behind(what: &str) -> Element<'_, Message> {
    widget::Column::new()
        .spacing(8)
        .push(widget::warning(what).on_close(Message::DismissLeftBehind))
        .push(widget::button::standard("Try again").on_press(Message::DeleteAgain))
        .into()
}

/// A step the user waits for, with an optional way out.
pub fn waiting(text: &str, cancel: Option<Message>) -> Element<'_, Message> {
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

/// Shows a `nostrconnect://` link for the signer to scan or copy, and the relays in it.
pub fn scan<'a>(qr: Option<&'a qr_code::Data>, relays: &SignInRelays) -> Element<'a, Message> {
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
        .push(widget::text::caption(format!(
            "Waiting for your signer on {}",
            relays.iter().collect::<Vec<_>>().join(", ")
        )))
        .into()
}
