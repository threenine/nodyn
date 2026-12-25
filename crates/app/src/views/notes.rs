//! The user's own notes, as a diary.

use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, Id};
use jiff::ZonedDateTime;
use jiff::civil::Date;

use super::checking::{self, STATUS_BESIDE, STATUS_IN_FULL, no_notes};
use super::note::{body, copy_button, line};
use super::{Below, Reach, View};
use crate::app::Message;
use crate::notes::{Answers, Note, Notes, Row, Tab, name_of};
use crate::people::People;
use crate::theme;
use crate::widgets::{LongList, tabs};

const PADDING: u16 = 24;
/// The narrowest main area with the tabs and search on one line.
const ONE_LINE: f32 = 440.0;
const DAY_WIDTH: f32 = 52.0;

/// The list, which takes the keyboard focus itself.
pub fn list_id() -> Id {
    Id::new("notes-list")
}

impl Tab {
    fn name(self) -> &'static str {
        match self {
            Self::Notes => "Notes",
            Self::Replies => "Replies",
        }
    }
}

/// `width` is that of the whole main area.
pub fn notes<'a>(
    notes: &'a Notes,
    people: &'a People,
    reach: Reach<'a>,
    width: f32,
) -> Element<'a, Message> {
    let rows = notes.rows(people);
    let content: Element<'a, Message> = if notes.is_empty() {
        no_notes(reach, notes.is_looking())
    } else if rows.is_empty() {
        widget::container(widget::text::body(nothing(notes, reach)).class(theme::SECONDARY_TEXT))
            .padding(PADDING)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    } else {
        let today = ZonedDateTime::now().date();
        LongList::new(
            list_id(),
            &notes.scroll,
            rows.len(),
            |index| notes.key(rows[index]),
            move |index| match rows[index] {
                Row::Month(month) => month_heading(month),
                Row::Note { index, day, last } => {
                    let note = notes.note(index);
                    let note = note_view(note, notes, people, width);
                    let row = widget::Row::new()
                        .spacing(12)
                        .push(day_label(day, today))
                        .push(note);
                    widget::Column::new()
                        .padding([0, PADDING])
                        .push(row)
                        .push(line(last))
                        .into()
                }
            },
        )
        .headings(|index| matches!(rows[index], Row::Month(_)))
        .on_view(Message::NotesSeen)
        .into()
    };
    let below = if notes.is_empty() {
        Below::Explained
    } else {
        Below::Saved("These notes were saved on this computer.")
    };
    widget::Column::new()
        .push(header(notes, reach, width))
        .push(line(true))
        .push_maybe(checking::lines(reach, below, width))
        .push(content)
        .into()
}

/// Why there is nothing to list, although there is something in the other tab.
fn nothing(notes: &Notes, reach: Reach<'_>) -> String {
    if notes.is_searching() {
        return format!(
            "Nothing matches “{}”. Search covers the notes saved on this computer.",
            notes.query().trim()
        );
    }
    let what = match notes.tab {
        Tab::Notes => "notes",
        Tab::Replies => "replies",
    };
    let outcome = reach.checking.outcome();
    match outcome {
        _ if notes.is_looking() || reach.checking.is_running() => {
            format!("Looking for your {what}…")
        }
        Some(outcome) if outcome.answered == outcome.relays && outcome.problem.is_none() => {
            format!("No {what} to show yet.")
        }
        // Relays that did not answer may have some.
        _ => format!("No {what} found so far."),
    }
}

/// The heading, tabs and search, which stay put while the notes scroll.
fn header<'a>(notes: &'a Notes, reach: Reach<'_>, width: f32) -> Element<'a, Message> {
    let is_beside = width >= STATUS_BESIDE;
    let status = checking::status(reach, !notes.is_empty(), width < STATUS_IN_FULL);
    let heading = checking::heading(View::Notes.heading(), status, is_beside);
    let header = widget::Column::new()
        .spacing(14)
        .padding([20, PADDING, 16, PADDING])
        .push(heading);
    // There is nothing to choose from or search in.
    if notes.is_empty() {
        return header.into();
    }
    let tabs = tabs(
        [Tab::Notes, Tab::Replies].map(|tab| {
            let id = Id::new(format!("notes-tab-{}", tab.name()));
            (tab.name(), id, tab == notes.tab, Message::ShowTab(tab))
        }),
        false,
    );
    let prompt = match notes.tab {
        // The longer ones are cut off in the narrowest windows.
        _ if width < ONE_LINE => "Search",
        Tab::Notes => "Search your notes",
        Tab::Replies => "Search your replies",
    };
    let search = widget::search_input(prompt, notes.query())
        .id(Id::new("notes-search"))
        .on_input(Message::SearchNotes)
        .on_clear(Message::SearchNotes(String::new()))
        .width(Length::Fill);
    let controls: Element<'_, Message> = if width >= ONE_LINE {
        widget::Row::new()
            .spacing(12)
            .align_y(Alignment::Center)
            .push(tabs)
            .push(search)
            .into()
    } else {
        widget::Column::new()
            .spacing(8)
            .push(tabs)
            .push(search)
            .into()
    };
    header.push(controls).into()
}

fn month_heading<'a>(month: Date) -> Element<'a, Message> {
    let text = widget::text::body(month.strftime("%B %Y").to_string())
        .font(cosmic::font::semibold())
        .class(theme::SECONDARY_TEXT);
    widget::container(text)
        .padding([20, PADDING, 4, PADDING])
        .into()
}

/// The number and weekday beside the first note of a day, or the space they would take.
fn day_label<'a>(day: Option<Date>, today: Date) -> Element<'a, Message> {
    let Some(day) = day else {
        return widget::Space::new().width(DAY_WIDTH).into();
    };
    let mut number = widget::text(day.strftime("%-d").to_string())
        .size(28)
        .line_height(cosmic::iced::core::text::LineHeight::Absolute(32.0.into()))
        .font(cosmic::font::semibold());
    if day == today {
        number = number.class(theme::ACCENT_TEXT);
    }
    let weekday =
        widget::text::caption(day.strftime("%a").to_string()).class(theme::SECONDARY_TEXT);
    widget::Column::new()
        .padding([14, 0, 0, 0])
        .width(DAY_WIDTH)
        .push(number)
        .push(weekday)
        .into()
}

fn note_view<'a>(
    note: &'a Note,
    notes: &'a Notes,
    people: &'a People,
    width: f32,
) -> Element<'a, Message> {
    let answers = notes.answers(note).map(|answers| match answers {
        Answers::User => "Replying to yourself".to_owned(),
        Answers::Person(person) => format!("Replying to {}", name_of(person, people)),
        Answers::Unknown => "Replying to a note".to_owned(),
    });
    let time = widget::text::body(note.time()).class(theme::SECONDARY_TEXT);
    let footer = widget::Row::new()
        .align_y(Alignment::Center)
        .push(time.width(Length::Fill))
        .push(copy_button(note, notes.copied));
    body(note, answers, people, width)
        .padding([16, 0, 6, 0])
        .push(footer)
        .into()
}

#[cfg(test)]
mod tests;
