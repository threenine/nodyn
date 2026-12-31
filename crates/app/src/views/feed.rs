//! The feed: notes by the people the user follows, with who wrote each.

use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, Id};
use jiff::ZonedDateTime;
use jiff::civil::Date;

use super::checking::{self, STATUS_BESIDE, STATUS_IN_FULL, no_notes};
use super::note::{body, copy_button, line};
use super::{Below, Reach, View};
use crate::app::Message;
use crate::feed::{Feed, FeedNote, Row};
use crate::notes::{Answers, Tab, name_of};
use crate::people::People;
use crate::theme;
use crate::widgets::{LongList, Person, Whose, author, tabs};

const PADDING: u16 = 24;
/// The author's button has space of its own inside its edges, so that the avatar lines up with
/// the heading.
const AUTHOR_PADDING: u16 = 4;
/// The narrowest main area with a note's text beside the avatar rather than below it.
const TEXT_BESIDE: f32 = 420.0;
/// The width of the avatar, and the space after it.
const AVATAR: u16 = 48;

/// The list, which takes the keyboard focus itself.
pub fn list_id() -> Id {
    Id::new("feed-list")
}

/// `nobody` says why there is nobody whose notes could be here, if so. `width` is that of the
/// whole main area.
pub fn feed<'a>(
    feed: &'a Feed,
    people: &'a People,
    nobody: Option<&'static str>,
    reach: Reach<'a>,
    width: f32,
) -> Element<'a, Message> {
    let rows = feed.rows();
    let plain = |text: String| -> Element<'a, Message> {
        widget::container(widget::text::body(text).class(theme::SECONDARY_TEXT))
            .padding(PADDING)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    };
    let content = if let Some(nobody) = nobody {
        plain(nobody.into())
    } else if feed.is_empty() {
        no_notes(reach, feed.is_looking())
    } else if rows.is_empty() {
        plain(nothing(feed, reach))
    } else {
        let today = ZonedDateTime::now().date();
        LongList::new(
            list_id(),
            &feed.scroll,
            rows.len(),
            |index| feed.key(rows[index]),
            move |index| match rows[index] {
                Row::Day(day) => day_heading(day, today),
                Row::Note { index, last } => {
                    let entry = note_view(feed.note(index), feed, people, width);
                    widget::Column::new()
                        .padding([0, PADDING - AUTHOR_PADDING])
                        .push(entry)
                        .push(widget::container(line(!last)).padding([0, AUTHOR_PADDING]))
                        .into()
                }
            },
        )
        .headings(|index| matches!(rows[index], Row::Day(_)))
        .on_view(Message::FeedSeen)
        .into()
    };
    let below = if nobody.is_some() {
        Below::Nothing
    } else if feed.is_empty() {
        Below::Explained
    } else {
        Below::Saved("These notes were saved on this computer.")
    };
    widget::Column::new()
        .push(header(feed, reach, width))
        .push(line(true))
        .push_maybe(checking::lines(reach, below, width))
        .push(content)
        .into()
}

/// Why there is nothing to list, although there is something in the other tab.
fn nothing(feed: &Feed, reach: Reach<'_>) -> String {
    let what = match feed.tab {
        Tab::Notes => "notes",
        Tab::Replies => "replies",
    };
    if feed.is_looking() || reach.checking.is_running() {
        format!("Looking for {what}…")
    } else {
        // Someone's own relays may have some.
        format!("No {what} found so far.")
    }
}

/// The heading and tabs, which stay put while the notes scroll.
fn header<'a>(feed: &'a Feed, reach: Reach<'_>, width: f32) -> Element<'a, Message> {
    let status = if feed.follows_anyone() {
        checking::status(reach, !feed.is_empty(), width < STATUS_IN_FULL)
    } else {
        String::new()
    };
    let header = widget::Column::new()
        .spacing(14)
        .padding([20, PADDING, 16, PADDING])
        .push(checking::heading(
            View::Feed.heading(),
            status,
            width >= STATUS_BESIDE,
        ));
    // There is nothing to choose from.
    if feed.is_empty() {
        return header.into();
    }
    let about = "From the relays in your list. Some notes may be missing.";
    let tabs = tabs(
        [Tab::Notes, Tab::Replies].map(|tab| {
            let id = Id::new(format!("feed-tab-{}", tab.name()));
            (tab.name(), id, tab == feed.tab, Message::ShowTab(tab))
        }),
        false,
    );
    header
        .push(widget::text::body(about).class(theme::SECONDARY_TEXT))
        .push(tabs)
        .into()
}

fn day_heading<'a>(day: Date, today: Date) -> Element<'a, Message> {
    let text = widget::text::body(day_name(day, today))
        .font(cosmic::font::semibold())
        .class(theme::SECONDARY_TEXT);
    widget::container(text)
        .padding([20, PADDING, 4, PADDING])
        .into()
}

fn day_name(day: Date, today: Date) -> String {
    if day == today {
        "Today".into()
    } else if today.yesterday().is_ok_and(|yesterday| yesterday == day) {
        "Yesterday".into()
    } else if day.year() == today.year() {
        day.strftime("%A %-d %B").to_string()
    } else {
        day.strftime("%A %-d %B %Y").to_string()
    }
}

fn note_view<'a>(
    entry: &'a FeedNote,
    feed: &'a Feed,
    people: &'a People,
    width: f32,
) -> Element<'a, Message> {
    let FeedNote { author: key, note } = entry;
    let answers = feed.answers(entry).map(|answers| match answers {
        Answers::User => "Replying to you".to_owned(),
        Answers::Person(person) if person == *key => "Replying to themselves".to_owned(),
        Answers::Person(person) => format!("Replying to {}", name_of(person, people)),
        Answers::Unknown => "Replying to a note".to_owned(),
    });
    let person = Person {
        key: *key,
        profile: people.profile(*key),
        // The user's own notes are not in the feed.
        whose: Whose::SomeoneElse(people.picture(*key)),
    };
    let id = Id::new(format!("note-{}-author", note.number));
    let open = Message::OpenMention(*key, id.clone(), note.number);
    let copy = widget::Row::new()
        .align_y(Alignment::Center)
        .push(widget::Space::new().width(Length::Fill))
        .push(copy_button(note, feed.copied));
    let left = if width >= TEXT_BESIDE { AVATAR } else { 0 };
    let text = body(note, answers, people, width)
        .padding([0, AUTHOR_PADDING, 0, left + AUTHOR_PADDING])
        .push(copy);
    widget::Column::new()
        .spacing(2)
        .padding([10, 0, 4, 0])
        .push(author(person, note.time(), id, open))
        .push(text)
        .into()
}

#[cfg(test)]
mod tests;
