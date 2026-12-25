//! A person in a list, and at the top of a profile.

use std::borrow::Cow;

use cosmic::iced::core::text::{Ellipsize, EllipsizeHeightLimit, Wrapping};
use cosmic::iced::widget::container;
use cosmic::iced::{Alignment, Background, Border, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, Id, button};
use nodyn_core::profile::{PersonKey, Profile};

use super::avatar;
use crate::app::Message;
use crate::theme::{self, colours};

/// Someone to show, with whatever is known about them.
#[derive(Clone, Copy)]
pub struct Person<'a> {
    pub key: PersonKey,
    /// `None` until it is found.
    pub profile: Option<&'a Profile>,
    /// Whether this is the signed-in user.
    pub own: bool,
}

impl Person<'_> {
    /// The name they chose, or their short `npub`.
    pub fn name(&self) -> String {
        self.profile
            .and_then(Profile::name)
            .map_or_else(|| self.key.short_npub(), str::to_owned)
    }
}

/// A button for one person: their avatar and name, with `line` below and `label` on the right.
/// Give each row its own `id`, so focus can return to it when the profile closes. `padding` is
/// above and below. A `selected` row is filled in.
pub fn person_row<'a>(
    person: Person<'_>,
    id: Id,
    line: impl Into<Cow<'a, str>>,
    label: Option<&'a str>,
    padding: u16,
    selected: bool,
) -> Element<'a, Message> {
    let text = widget::Column::new()
        .width(Length::Fill)
        .push(one_line(widget::text::heading(person.name())))
        .push(one_line(
            widget::text::body(line.into()).class(theme::SECONDARY_TEXT),
        ));
    let content = widget::Row::new()
        .spacing(12)
        .align_y(Alignment::Center)
        .push(avatar(person.key, 36.0, person.own))
        .push(text)
        .push_maybe(label.map(|label| widget::text::caption(label).class(theme::SECONDARY_TEXT)));
    button::custom(content)
        .id(id.clone())
        .padding([padding, 12])
        .width(Length::Fill)
        .class(row_class(selected))
        .on_press(Message::OpenProfile(person.key, id))
        .into()
}

/// A button for whoever wrote a note: their avatar and name, with `about` on the right.
pub fn author<'a>(
    person: Person<'_>,
    about: String,
    id: Id,
    on_press: Message,
) -> Element<'a, Message> {
    let content = widget::Row::new()
        .spacing(12)
        .align_y(Alignment::Center)
        .push(avatar(person.key, 36.0, person.own))
        .push(one_line(widget::text::heading(person.name())))
        .push(widget::text::body(about).class(theme::SECONDARY_TEXT));
    button::custom(content)
        .id(id)
        .padding(4)
        .width(Length::Fill)
        .class(row_class(false))
        .on_press(on_press)
        .into()
}

/// Who someone is: avatar, name, NIP-05 identifier, description and public key. `copied` says
/// so on the Copy button.
pub fn profile_header(person: Person<'_>, copied: bool) -> Element<'_, Message> {
    let nip05 = person.profile.and_then(Profile::nip05);
    let names = widget::Column::new()
        .width(Length::Fill)
        .push(one_line(widget::text::title4(person.name())))
        // Plain text with no mark beside it, because Nodyn does not check it.
        .push_maybe(
            nip05.map(|nip05| one_line(widget::text::body(nip05).class(theme::SECONDARY_TEXT))),
        );
    let top = widget::Row::new()
        .spacing(16)
        .align_y(Alignment::Center)
        .push(avatar(person.key, 72.0, person.own))
        .push(names);
    let about = person.profile.and_then(Profile::about);
    widget::Column::new()
        .spacing(20)
        .push(top)
        .push_maybe(about.map(long_text))
        .push(public_key(person.key, copied))
        .into()
}

fn public_key<'a>(key: PersonKey, copied: bool) -> Element<'a, Message> {
    // The whole key does not fit, so show it shortened. Copy gives the whole key.
    let text = widget::Column::new()
        .width(Length::Fill)
        .push(widget::text::caption("Public key").class(theme::SECONDARY_TEXT))
        .push(widget::text::body(key.short_npub()));
    let copy = widget::button::text(if copied { "Copied" } else { "Copy" })
        .on_press(Message::CopyNpub(key));
    let row = widget::Row::new()
        .spacing(12)
        .align_y(Alignment::Center)
        .push(text)
        .push(copy);
    widget::container(row)
        .padding([6, 6, 6, 14])
        .class(cosmic::theme::Container::custom(|theme| container::Style {
            background: Some(Background::Color(colours(theme).selected_background)),
            border: Border {
                radius: 10.0.into(),
                ..Border::default()
            },
            ..container::Style::default()
        }))
        .into()
}

/// Text of any length, breaking inside a word that is too long for one line.
pub fn long_text(text: &str) -> Element<'_, Message> {
    widget::text::body(text)
        .wrapping(Wrapping::WordOrGlyph)
        .width(Length::Fill)
        .into()
}

/// Cuts text to one line, ending with "…" if it does not fit.
pub fn one_line(text: widget::Text<'_, cosmic::Theme>) -> widget::Text<'_, cosmic::Theme> {
    text.width(Length::Fill)
        .wrapping(Wrapping::WordOrGlyph)
        .ellipsize(Ellipsize::End(EllipsizeHeightLimit::Lines(1)))
}

/// A button that supports what is beside it, with no colour of its own.
pub fn quiet_button(
    text: widget::Text<'_, cosmic::Theme>,
    id: Id,
    on_press: Message,
) -> Element<'_, Message> {
    button::custom(text)
        .id(id)
        .padding([8, 8])
        .class(row_class(false))
        .on_press(on_press)
        .into()
}

fn row_class(selected: bool) -> cosmic::theme::Button {
    let style = |filled: bool| {
        move |focused: bool, theme: &cosmic::Theme| {
            let colours = colours(theme);
            let mut style = button::Style::new();
            style.border_radius = 10.0.into();
            style.background = filled.then_some(Background::Color(colours.selected_background));
            if focused {
                // Drawn inside the button, so scrolling never cuts it off.
                style.border_width = 2.0;
                style.border_color = colours.selected_text;
            }
            style
        }
    };
    cosmic::theme::Button::Custom {
        active: Box::new(style(selected)),
        disabled: Box::new(move |theme| style(selected)(false, theme)),
        hovered: Box::new(style(true)),
        pressed: Box::new(style(true)),
    }
}
