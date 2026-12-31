//! The signed-in user's account.

use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget;
use nodyn_core::reader::{Connection, RelayFailure, RelayRole, RelayState, Unavailable};

use crate::app::{Link, Message};
use crate::theme;
use crate::widgets::{Person, long_text, profile_header};

/// The relays in the user's own list.
#[derive(Clone, Copy)]
pub struct UserRelays<'a> {
    pub listed: &'a [RelayState],
    /// Why there are none, if that is known.
    pub unavailable: Option<Unavailable>,
}

/// Whether other people's pictures are shown.
#[derive(Clone, Copy)]
pub struct PictureSwitch<'a> {
    pub on: bool,
    /// Why the last change was not saved, if it was not.
    pub unsaved: Option<&'a str>,
}

/// Who is signed in, whether their signer can be reached, their relays, the switch for pictures and
/// Sign out. `wide` is
/// whether there is room for a relay's role beside its address.
pub fn account<'a>(
    user: Person<'a>,
    copied: bool,
    link: &Link,
    relays: UserRelays<'a>,
    pictures: PictureSwitch<'a>,
    wide: bool,
) -> Element<'a, Message> {
    let who = widget::Column::new()
        .spacing(12)
        .push(profile_header(user, copied))
        .push(
            widget::text::body("To change your profile, use your Diogel signer app.")
                .class(theme::SECONDARY_TEXT),
        );
    let sign_out = widget::Column::new()
        .spacing(8)
        .push(widget::button::destructive("Sign out").on_press(Message::SignOut))
        .push(
            widget::text::caption(
                "Removes this sign-in, and everything Nodyn saved from your relays and the \
                 pictures it saved, from this computer. Your notes stay on your relays.",
            )
            .class(theme::SECONDARY_TEXT),
        );
    widget::Column::new()
        .spacing(20)
        .push(who)
        .push(
            widget::settings::section()
                .title("Signer")
                .add(signer(link)),
        )
        .push(self::relays(relays, wide))
        .push(self::pictures(pictures))
        .push(sign_out)
        .into()
}

fn signer<'a>(link: &Link) -> Element<'a, Message> {
    match link {
        Link::Connected(_) => widget::text::body("Connected to your signer.").into(),
        Link::Reconnecting { .. } | Link::Silent { retrying: true, .. } => widget::Row::new()
            .spacing(8)
            .align_y(Alignment::Center)
            .push(widget::progress_bar::indeterminate_circular().size(16.0))
            .push(widget::text::body("Reconnecting to your signer…"))
            .into(),
        Link::Offline | Link::Silent { .. } => widget::Column::new()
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
    }
}

fn pictures(pictures: PictureSwitch<'_>) -> Element<'_, Message> {
    let switch = widget::settings::item::builder("Show other people's profile pictures")
        .description(
            "Their picture hosts can see your IP address and that you use Nodyn. Anyone who \
             follows you can choose such a host.",
        )
        .toggler(pictures.on, Message::ShowPictures);
    let unsaved = pictures.unsaved.map(|why| {
        widget::text::body(format!(
            "This choice could not be saved, so it lasts only until Nodyn closes. {why}"
        ))
    });
    let section = widget::settings::section().title("Pictures").add(switch);
    match unsaved {
        Some(unsaved) => section.add(unsaved).into(),
        None => section.into(),
    }
}

fn relays(relays: UserRelays<'_>, wide: bool) -> Element<'_, Message> {
    let section = widget::settings::section().title("Relays");
    if relays.listed.is_empty() {
        return section
            .add(widget::text::body(no_relays(relays.unavailable)))
            .into();
    }
    relays
        .listed
        .iter()
        .fold(section, |section, state| section.add(relay(state, wide)))
        .into()
}

fn no_relays(why: Option<Unavailable>) -> &'static str {
    match why {
        None => "Looking for your relay list…",
        Some(Unavailable::NoRelayList) => "Nodyn could not find a relay list for your profile.",
        Some(Unavailable::NoUsableRelays) => {
            "Your relay list has no address in it that Nodyn can use."
        }
        Some(Unavailable::SignInRelaysUnreachable) => {
            "Nodyn could not look for your relay list, because the relays you signed in with \
             could not be reached."
        }
    }
}

/// A relay's address, without what nearly all start with. One that starts with `ws://` is not
/// encrypted, so that stays visible.
pub(super) fn short_address(relay: &RelayState) -> &str {
    let address = relay.address.as_str();
    address.strip_prefix("wss://").unwrap_or(address)
}

fn relay(state: &RelayState, wide: bool) -> Element<'_, Message> {
    let role = match state.role {
        RelayRole::Both => "Read and write",
        RelayRole::Read => "Read",
        RelayRole::Write => "Write",
    };
    let caption = |text| widget::text::caption(text).class(theme::SECONDARY_TEXT);
    let about = widget::Column::new()
        .width(Length::Fill)
        .push(long_text(short_address(state)))
        .push(caption(condition(state)));
    if !wide {
        return about.push(caption(role)).into();
    }
    widget::Row::new()
        .spacing(12)
        .align_y(Alignment::Center)
        .push(about)
        .push(caption(role))
        .into()
}

/// How a relay is doing, in words. Never the relay's own, which could say anything.
fn condition(state: &RelayState) -> &'static str {
    match (state.connection, &state.failure) {
        (Connection::Connecting, _) => "Connecting…",
        (Connection::Disconnected, _) => "Not connected. Nodyn will keep trying.",
        (Connection::Connected, Some(RelayFailure::TimedOut)) => "Connected, but not answering.",
        (Connection::Connected, Some(RelayFailure::Refused(_))) => {
            "Connected, but it refused the last request."
        }
        // The others are about a connection that has been replaced since.
        (Connection::Connected, _) => "Connected",
    }
}
