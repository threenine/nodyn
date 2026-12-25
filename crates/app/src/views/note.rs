//! A note, as it is drawn in any list of notes.

use cosmic::iced::widget::container;
use cosmic::iced::{Alignment, Background, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, Id};
use nodyn_core::notes::{Link, Part};

use crate::app::Message;
use crate::notes::{Note, NoteNumber, Tab, name_of, picture_text};
use crate::people::People;
use crate::theme::{self, colours};
use crate::widgets::{NoteText, filled, one_line, quiet_button};

/// The narrowest main area with a picture's button beside its text.
const PICTURE_ONE_LINE: f32 = 420.0;
/// About 62 letters. Longer lines are hard to follow.
const TEXT_WIDTH: f32 = 540.0;

impl Tab {
    pub fn name(self) -> &'static str {
        match self {
            Self::Notes => "Notes",
            Self::Replies => "Replies",
        }
    }
}

fn secondary<'a>(text: String) -> widget::Text<'a, cosmic::Theme> {
    widget::text::body(text).class(theme::SECONDARY_TEXT)
}

/// Who the note answers, its text and pictures, and Show all if it is a long one. `width` is that
/// of the whole main area.
pub fn body<'a>(
    note: &'a Note,
    answers: Option<String>,
    people: &'a People,
    width: f32,
) -> widget::Column<'a, Message, cosmic::Theme> {
    let number = note.number;
    let mut column = widget::Column::new()
        .spacing(6)
        .width(Length::Fill)
        .push_maybe(answers.map(|answers| one_line(secondary(answers))));

    let accent = colours(&cosmic::theme::active()).selected_text;
    let parts = note.parts();
    let new_text = |block| NoteText::new(format!("note-{number}-{block}"));
    let mut text = new_text(0);
    for (index, part) in parts.iter().enumerate() {
        let is_picture = |index: usize| matches!(parts.get(index), Some(Part::Picture(_)));
        match part {
            Part::Text(part) => {
                let mut part = part.as_str();
                // A picture is on a line of its own already.
                if is_picture(index + 1) {
                    part = part.trim_end();
                }
                if index > 0 && is_picture(index - 1) {
                    part = part.trim_start();
                }
                if !part.is_empty() {
                    text.plain(part);
                }
            }
            Part::Person(person) => text.person(&name_of(*person, people), accent, |id| {
                Message::OpenMention(*person, id, number)
            }),
            Part::Reference(reference) => text.plain(reference.text()),
            Part::Link(link) => text.link(link.address(), Message::OpenLink(link.clone())),
            Part::Picture(link) => {
                let before = std::mem::replace(&mut text, new_text(index + 1));
                column = column.push_maybe(wrapped(before)).push(picture(
                    link,
                    Id::new(format!("note-{number}-picture-{index}")),
                    width,
                ));
            }
        }
    }
    let show_all = note.is_shortened().then(|| {
        quiet_button(
            widget::text::body("Show all").font(cosmic::font::semibold()),
            Id::new(format!("note-{number}-all")),
            Message::ShowAll(number),
        )
    });
    column.push_maybe(wrapped(text)).push_maybe(show_all)
}

/// Copies the note's text. `copied` is the note whose text was copied last.
pub fn copy_button(note: &Note, copied: Option<NoteNumber>) -> Element<'_, Message> {
    let number = note.number;
    let copy = if copied == Some(number) {
        "Copied"
    } else {
        "Copy text"
    };
    quiet_button(
        secondary(copy.to_owned()),
        Id::new(format!("note-{number}-copy")),
        Message::CopyNote(number),
    )
}

/// A thin line across, or the space for one, so that a row stays the same height when another
/// day begins after it.
pub fn line<'a>(drawn: bool) -> Element<'a, Message> {
    let space = widget::Space::new().width(Length::Fill).height(1);
    let class = cosmic::theme::Container::custom(move |theme| container::Style {
        background: drawn.then(|| Background::Color(theme.cosmic().primary(false).divider.into())),
        ..container::Style::default()
    });
    widget::container(space).class(class).into()
}

fn wrapped<'a>(text: NoteText<Message>) -> Option<Element<'a, Message>> {
    (!text.is_empty()).then(|| widget::container(text).max_width(TEXT_WIDTH).into())
}

/// Stands in for a picture. Loading it would tell its host who is reading.
fn picture<'a>(link: &Link, id: Id, width: f32) -> Element<'a, Message> {
    let text = widget::text::body(picture_text(link.host()))
        .class(theme::SECONDARY_TEXT)
        .wrapping(cosmic::iced::core::text::Wrapping::WordOrGlyph)
        .width(Length::Fill);
    let open = quiet_button(
        widget::text::body("Open in browser").font(cosmic::font::semibold()),
        id,
        Message::OpenLink(link.clone()),
    );
    let content: Element<'a, Message> = if width >= PICTURE_ONE_LINE {
        widget::Row::new()
            .spacing(12)
            .align_y(Alignment::Center)
            .push(text)
            .push(open)
            .padding([4, 6, 4, 14])
            .into()
    } else {
        widget::Column::new()
            .push(widget::container(text).padding([4, 8]))
            .push(open)
            .padding([4, 6])
            .into()
    };
    widget::container(content)
        .class(filled(|theme| colours(theme).selected_background, 10.0))
        .into()
}
