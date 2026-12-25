//! The main window once someone is signed in: the toolbar, the main area, and a right
//! column when there is room for one.

use cosmic::iced::Length;
use cosmic::prelude::*;
use cosmic::widget;

use nodyn_core::profile::PersonKey;

use super::{List, account, notes, people, people_panel, profile};
use crate::app::{Link, Message};
use crate::follows::{Follows, Nobody};
use crate::notes::Notes;
use crate::people::People;
use crate::theme;
use crate::widgets::{Person, card, panel, toolbar, toolbar_width};

/// The narrowest content with a right column: a 900px window, less the 16px libcosmic
/// takes for its borders and padding.
const WIDE: f32 = 884.0;
const GAP: f32 = 12.0;
/// How the space is shared between the main area and the right column.
const MAIN: u16 = 123;
const RIGHT: u16 = 100;
/// Below the cards. Matches what libcosmic leaves at the sides.
const BOTTOM: f32 = 8.0;

/// What the main area is for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum View {
    #[default]
    Notes,
    Following,
    Followers,
}

impl View {
    /// Its name in the toolbar.
    pub fn name(self) -> &'static str {
        match self {
            Self::Notes => "Notes",
            Self::Following => "Following",
            Self::Followers => "Followers",
        }
    }

    pub(super) fn heading(self) -> &'static str {
        match self {
            Self::Notes => "Your notes",
            Self::Following | Self::Followers => self.name(),
        }
    }
}

/// Opens over the right column, or over the main area in a narrow window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Account,
    Profile(PersonKey),
}

/// Where the user is in the main window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Home {
    pub view: View,
    pub panel: Option<Panel>,
    /// Who is selected in a list of people. Their profile shows beside the list if there is room.
    pub selected: Option<PersonKey>,
    /// Whether the public key in the panel has been copied since it opened.
    pub copied: bool,
}

/// The whole window below the header. `error` shows above the main area, or above the panel
/// covering it.
pub fn home<'a>(
    home: Home,
    user: PersonKey,
    link: &'a Link,
    people: &'a People,
    notes: &'a Notes,
    follows: &'a Follows,
    error: Option<&'a str>,
) -> Element<'a, Message> {
    // Measures the space rather than using libcosmic's window width, which is not adjusted
    // for `COSMIC_SCALE`.
    widget::responsive(move |size| {
        let wide = size.width >= WIDE;
        let height = size.height - BOTTOM;
        // There is nothing to close when the selected profile is always beside its list.
        let selected = home.selected.filter(|_| wide);
        let shown = match home.panel {
            Some(Panel::Account) => Some((Panel::Account, true)),
            Some(panel) if selected.is_none() => Some((panel, true)),
            _ => selected.map(|person| (Panel::Profile(person), false)),
        };
        let open = shown.map(|(panel, can_close)| {
            open_panel(panel, can_close, home.copied, user, link, people)
        });
        let following = List {
            view: View::Following,
            listing: &follows.listing,
            people,
            user,
            nobody: follows.nobody().map(nobody),
        };

        let main_width = if wide {
            (size.width - toolbar_width(wide) - 2.0 * GAP) * f32::from(MAIN)
                / f32::from(MAIN + RIGHT)
        } else {
            size.width - toolbar_width(wide) - GAP
        };
        let main_area = || match home.view {
            View::Notes => card(self::notes(notes, people, main_width)),
            View::Following => {
                let count = match follows.listing.everyone().len() {
                    1 => "1 person in your follow list".to_owned(),
                    count => format!("{count} people in your follow list"),
                };
                card(self::people(following, count, selected, main_width))
            }
            View::Followers => followers(),
        };
        let (main, right) = match open {
            Some(panel) if wide => (main_area(), Some(panel)),
            Some(panel) => (panel, None),
            None => (main_area(), wide.then(|| lists(following))),
        };
        let main = widget::Column::new()
            .spacing(GAP)
            .push_maybe(error.map(|e| widget::warning(e).on_close(Message::DismissError)))
            .push(main);

        widget::Row::new()
            .spacing(GAP)
            .height(height)
            .push(toolbar(home, user, wide, height))
            .push(widget::container(main).width(Length::FillPortion(MAIN)))
            .push_maybe(right.map(|r| widget::container(r).width(Length::FillPortion(RIGHT))))
            .into()
    })
    .into()
}

fn open_panel<'a>(
    panel: Panel,
    can_close: bool,
    copied: bool,
    user: PersonKey,
    link: &'a Link,
    people: &'a People,
) -> Element<'a, Message> {
    let person = |key| Person {
        key,
        profile: people.profile(key),
        own: key == user,
    };
    let (title, content) = match panel {
        Panel::Account => ("Account", account(person(user), copied, link)),
        Panel::Profile(key) => ("Profile", profile(person(key), copied, people.latest())),
    };
    self::panel(title, can_close.then_some(Message::ClosePanel), content)
}

fn nobody(why: Nobody) -> &'static str {
    match why {
        Nobody::Looking => "Looking for your follow list…",
        Nobody::Empty => "You are not following anyone yet.",
        Nobody::NoList => "No follow list found on your relays.",
        Nobody::Unreachable => "Your relays could not be reached.",
        Nobody::NoRelays => "Nodyn could not find any relays for your profile.",
    }
}

/// Stands in for the list of followers until that is built (threenine/workspace#189).
const NO_FOLLOWERS: &str = "Nodyn cannot show who follows you yet.";

fn followers<'a>() -> Element<'a, Message> {
    card(
        widget::Column::new()
            .spacing(16)
            .padding([20, 24, 24, 24])
            .push(widget::text::title3(View::Followers.heading()))
            .push(widget::text::body(NO_FOLLOWERS).class(theme::SECONDARY_TEXT)),
    )
}

/// Following above Followers.
fn lists(following: List<'_>) -> Element<'_, Message> {
    let followers = widget::Column::new()
        .spacing(4)
        .padding([12, 20])
        .push(widget::text::heading(View::Followers.heading()))
        .push(widget::text::body(NO_FOLLOWERS).class(theme::SECONDARY_TEXT));
    let following = people_panel(following, "From your follow list");
    widget::Column::new()
        .spacing(GAP)
        .push(widget::container(card(following)).height(Length::FillPortion(28)))
        .push(widget::container(card(followers)).height(Length::FillPortion(25)))
        .into()
}

#[cfg(test)]
mod tests;
