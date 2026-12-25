//! Lists of people: the full one, and the panel beside the notes.

use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, Id};
use nodyn_core::profile::{PersonKey, Profile};

use super::View;
use crate::app::Message;
use crate::people::{Listing, People};
use crate::theme;
use crate::widgets::{LongList, Person, person_row};

const PADDING: u16 = 24;
/// The narrowest main area with the count beside the heading.
const ONE_LINE: f32 = 368.0;
/// At each side of a row. The rest of the space is inside it, where its background reaches.
const BESIDE_ROW: u16 = 12;
/// Above and below what a row says.
const ROW: u16 = 11;
const PANEL_ROW: u16 = 5;

/// What a list of people shows.
#[derive(Clone, Copy)]
pub struct List<'a> {
    /// What it is a list of.
    pub view: View,
    pub listing: &'a Listing,
    pub people: &'a People,
    /// The signed-in user, who can be in it too.
    pub user: PersonKey,
    /// Why there is nobody in it. `None` if there is somebody.
    pub nobody: Option<&'static str>,
}

/// The full list, which takes the keyboard focus itself.
pub fn list_id() -> Id {
    Id::new("people-list")
}

impl<'a> List<'a> {
    fn person(&self, key: PersonKey) -> Person<'a> {
        Person {
            key,
            profile: self.people.profile(key),
            own: key == self.user,
        }
    }
}

/// The full list, with search. `count` says how many there are. `selected` is whose profile
/// shows beside it. `width` is that of the whole main area.
pub fn people<'a>(
    list: List<'a>,
    count: String,
    selected: Option<PersonKey>,
    width: f32,
) -> Element<'a, Message> {
    let List {
        listing, people, ..
    } = list;
    let rows = listing.rows(people);
    let content: Element<'a, Message> = if rows.is_empty() {
        let why = list.nobody.map_or_else(|| no_match(listing), str::to_owned);
        widget::container(secondary(why))
            .padding(PADDING)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    } else {
        LongList::new(
            list_id(),
            &listing.scroll,
            rows.len(),
            |index| rows[index],
            move |index| {
                let key = rows[index];
                let person = list.person(key);
                let line = person.profile.and_then(|profile| {
                    let about = profile.about().map(on_one_line);
                    about.or_else(|| profile.nip05().map(str::to_owned))
                });
                let row = person_row(
                    person,
                    Id::new(format!("person-{}", key.to_hex())),
                    line.unwrap_or_default(),
                    None,
                    ROW,
                    selected == Some(key),
                );
                let gap = |at_end: bool| if at_end { 8 } else { 0 };
                widget::container(row)
                    .padding([
                        gap(index == 0),
                        BESIDE_ROW,
                        gap(index + 1 == rows.len()),
                        BESIDE_ROW,
                    ])
                    .into()
            },
        )
        .on_view(Message::PeopleSeen)
        .into()
    };
    // Someone not found yet may be among those still loading.
    let loading = (listing.is_searching() && people.is_looking()).then(|| {
        widget::container(secondary("Still loading some profiles.".into()))
            .padding([12, PADDING, 0, PADDING])
    });
    widget::Column::new()
        .push(header(list, count, width))
        .push(widget::divider::horizontal::default())
        .push_maybe(loading)
        .push(content)
        .into()
}

fn no_match(listing: &Listing) -> String {
    format!("Nothing matches “{}”.", listing.query().trim())
}

fn secondary<'a>(text: String) -> widget::Text<'a, cosmic::Theme> {
    widget::text::body(text).class(theme::SECONDARY_TEXT)
}

/// A description can have several lines, and a row has room for one.
fn on_one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The heading, count and search, which stay put while the list scrolls.
fn header(list: List<'_>, count: String, width: f32) -> Element<'_, Message> {
    let heading = widget::text::title3(list.view.heading());
    let count = list.nobody.is_none().then(|| secondary(count));
    let heading: Element<'_, Message> = if width >= ONE_LINE {
        widget::Row::new()
            .align_y(Alignment::End)
            .push(heading.width(Length::Fill))
            .push_maybe(count)
            .into()
    } else {
        widget::Column::new().push(heading).push_maybe(count).into()
    };
    let search = widget::search_input("Search people", list.listing.query())
        .id(Id::new("people-search"))
        .on_input(Message::SearchPeople)
        .on_clear(Message::SearchPeople(String::new()))
        .width(Length::Fill);
    widget::Column::new()
        .spacing(14)
        .padding([20, PADDING, 16, PADDING])
        .push(heading)
        .push(search)
        .into()
}

/// The panel beside the notes. `source` says where the list is from.
pub fn people_panel<'a>(list: List<'a>, source: &'a str) -> Element<'a, Message> {
    let everyone = list.listing.everyone();
    let mut heading = widget::Row::new()
        .spacing(6)
        .push(widget::text::heading(list.view.heading()));
    if list.nobody.is_none() {
        heading = heading
            .push(widget::text::heading(everyone.len().to_string()).class(theme::SECONDARY_TEXT));
    }
    let text = widget::Column::new()
        .width(Length::Fill)
        .push(heading)
        .push(widget::text::caption(source).class(theme::SECONDARY_TEXT));
    let view_all = list
        .nobody
        .is_none()
        .then(|| widget::button::text("View all").on_press(Message::Show(list.view)));
    let header = widget::Row::new()
        .align_y(Alignment::Center)
        .padding([12, 12, 8, 20])
        .push(text)
        .push_maybe(view_all);
    let content: Element<'a, Message> = if let Some(nobody) = list.nobody {
        widget::container(secondary(nobody.to_owned()))
            .padding([0, 20, 12, 20])
            .into()
    } else {
        LongList::new(
            Id::new("people-panel"),
            &list.listing.scroll_beside,
            everyone.len(),
            |index| everyone[index],
            move |index| {
                let key = everyone[index];
                let person = list.person(key);
                let nip05 = person.profile.and_then(Profile::nip05).unwrap_or_default();
                let id = Id::new(format!("panel-person-{}", key.to_hex()));
                let row = person_row(person, id, nip05, None, PANEL_ROW, false);
                widget::container(row).padding([0, 8]).into()
            },
        )
        .on_view(Message::PeopleSeenBeside)
        // Those keys are for the main area.
        .without_page_keys()
        .into()
    };
    widget::Column::new().push(header).push(content).into()
}

#[cfg(test)]
mod tests;
