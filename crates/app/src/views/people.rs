//! Lists of people: the full one, and the panel beside the notes.

use cosmic::iced::core::image::Handle;
use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, Id};
use nodyn_core::profile::{PersonKey, Profile};

use super::checking::{self, heading};
use super::{Below, Reach, View};
use crate::app::Message;
use crate::people::{Filter, Listing, People};
use crate::theme;
use crate::widgets::{LongList, Person, Whose, person_row, tabs};

const PADDING: u16 = 24;
/// The narrowest main area with the count beside the heading.
const ONE_LINE: f32 = 368.0;
/// The same for followers, whose count says more.
const ONE_LINE_FOLLOWERS: f32 = 480.0;
/// The narrowest main area with the filters and search on one line.
const FILTERS_ONE_LINE: f32 = 520.0;
/// The narrowest main area with the usual space inside the filters.
const TIGHT: f32 = 300.0;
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
    /// The user's own.
    pub picture: Option<&'a Handle>,
}

/// What is said about a whole list.
pub struct Summary {
    /// How many there are.
    pub number: usize,
    /// The same, in words, for the full list.
    pub count: String,
    /// Where they are from, for the panel.
    pub source: String,
    /// Why there is nobody in it. `None` if there is somebody.
    pub nobody: Option<String>,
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
            whose: if key == self.user {
                Whose::User(self.picture)
            } else {
                Whose::SomeoneElse(self.people.picture(key))
            },
        }
    }

    fn label(&self, key: PersonKey) -> Option<&'static str> {
        let label = match self.view {
            View::Followers => "You follow",
            _ => "Follows you",
        };
        (key != self.user && self.listing.is_marked(key)).then_some(label)
    }
}

/// The filters for a list of people, by name.
fn filters(view: View) -> [(&'static str, Filter); 2] {
    let other = match view {
        View::Followers => ("You do not follow", Filter::Unmarked),
        _ => ("Follow you back", Filter::Marked),
    };
    [("Everyone", Filter::Everyone), other]
}

/// A row of the panel beside the notes.
pub fn panel_row_id(view: View, person: PersonKey) -> Id {
    Id::new(format!("panel-{}-{}", view.name(), person.to_hex()))
}

/// The full list, with search and filters. `selected` is whose profile shows beside it. `width` is
/// that of the whole main area.
pub fn people<'a>(
    list: List<'a>,
    summary: Summary,
    selected: Option<PersonKey>,
    reach: Reach<'a>,
    width: f32,
) -> Element<'a, Message> {
    let List {
        listing, people, ..
    } = list;
    let rows = listing.rows(people);
    let below = if summary.nobody.is_none() {
        Below::Saved("This list was saved on this computer.")
    } else {
        Below::Nothing
    };
    let count = summary.nobody.is_none().then_some(summary.count);
    // Where the count is while the user waits for a refresh.
    let about = checking::running(reach).or(count).unwrap_or_default();
    let content: Element<'a, Message> = if rows.is_empty() {
        let why = summary.nobody.unwrap_or_else(|| no_match(list));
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
                    list.label(key),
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
        .on_view(move |rows| Message::PeopleSeen(list.view, rows))
        .into()
    };
    // Someone not found yet may be among those still loading.
    let loading = (listing.is_searching() && people.is_looking()).then(|| {
        widget::container(secondary("Still loading some profiles.".into()))
            .padding([12, PADDING, 0, PADDING])
    });
    widget::Column::new()
        .push(header(list, about, width))
        .push(widget::divider::horizontal::default())
        .push_maybe(checking::lines(reach, below, width))
        .push_maybe(loading)
        .push(content)
        .into()
}

/// Why the search and filter find nobody.
fn no_match(list: List<'_>) -> String {
    match list.view {
        _ if list.listing.is_searching() => {
            format!("Nothing matches “{}”.", list.listing.query().trim())
        }
        View::Followers => "You follow everyone found so far.".into(),
        _ => "Nobody you follow has been found following you.".into(),
    }
}

fn secondary<'a>(text: String) -> widget::Text<'a, cosmic::Theme> {
    widget::text::body(text).class(theme::SECONDARY_TEXT)
}

/// A description can have several lines, and a row has room for one.
fn on_one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The heading, what is said about the list, filters and search, which stay put while the list scrolls.
fn header(list: List<'_>, about: String, width: f32) -> Element<'_, Message> {
    let one_line = match list.view {
        View::Followers => ONE_LINE_FOLLOWERS,
        _ => ONE_LINE,
    };
    let heading = heading(list.view.heading(), about, width >= one_line);
    let search = widget::search_input("Search people", list.listing.query())
        .id(Id::new("people-search"))
        .on_input(move |query| Message::SearchPeople(list.view, query))
        .on_clear(Message::SearchPeople(list.view, String::new()))
        .width(Length::Fill);
    let filters = list.listing.can_filter().then(|| {
        tabs(
            filters(list.view).map(|(name, filter)| {
                let id = Id::new(format!("people-tab-{name}"));
                let message = Message::FilterPeople(list.view, filter);
                (name, id, filter == list.listing.filter(), message)
            }),
            width < TIGHT,
        )
    });
    let controls: Element<'_, Message> = if width >= FILTERS_ONE_LINE {
        widget::Row::new()
            .spacing(12)
            .align_y(Alignment::Center)
            .push_maybe(filters)
            .push(search)
            .into()
    } else {
        widget::Column::new()
            .spacing(8)
            .push_maybe(filters)
            .push(search)
            .into()
    };
    widget::Column::new()
        .spacing(14)
        .padding([20, PADDING, 16, PADDING])
        .push(heading)
        .push(controls)
        .into()
}

/// The panel beside the notes.
pub fn people_panel<'a>(list: List<'a>, summary: Summary) -> Element<'a, Message> {
    let everyone = list.listing.everyone();
    let mut heading = widget::Row::new()
        .spacing(6)
        .push(widget::text::heading(list.view.heading()));
    let mut text = widget::Column::new().width(Length::Fill);
    if summary.nobody.is_none() {
        let number = widget::text::heading(summary.number.to_string());
        heading = heading.push(number.class(theme::SECONDARY_TEXT));
        text = text.push(heading);
        text = text.push(widget::text::caption(summary.source).class(theme::SECONDARY_TEXT));
    } else {
        text = text.push(heading);
    }
    let view_all = summary
        .nobody
        .is_none()
        .then(|| widget::button::text("View all").on_press(Message::Show(list.view)));
    let header = widget::Row::new()
        .align_y(Alignment::Center)
        .padding([12, 12, 8, 20])
        .push(text)
        .push_maybe(view_all);
    let content: Element<'a, Message> = if let Some(nobody) = summary.nobody {
        widget::container(secondary(nobody))
            .padding([0, 20, 12, 20])
            .into()
    } else {
        LongList::new(
            Id::new(format!("people-panel-{}", list.view.name())),
            &list.listing.scroll_beside,
            everyone.len(),
            |index| everyone[index],
            move |index| {
                let key = everyone[index];
                let person = list.person(key);
                let nip05 = person.profile.and_then(Profile::nip05).unwrap_or_default();
                let id = panel_row_id(list.view, key);
                let row = person_row(person, id, nip05, list.label(key), PANEL_ROW, false);
                widget::container(row).padding([0, 8]).into()
            },
        )
        .on_view(move |rows| Message::PeopleSeenBeside(list.view, rows))
        // Those keys are for the main area.
        .without_page_keys()
        .into()
    };
    widget::Column::new().push(header).push(content).into()
}

#[cfg(test)]
mod tests;
