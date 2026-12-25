//! The main window once someone is signed in: the toolbar, the main area, and a right
//! column when there is room for one.

use cosmic::iced::Length;
use cosmic::prelude::*;
use cosmic::widget;

use nodyn_core::profile::PersonKey;

use super::{account, profile};
use crate::app::{Link, Message};
use crate::people::People;
use crate::theme;
use crate::widgets::{Person, card, panel, toolbar};

/// The narrowest content with a right column: a 900px window, less the 16px libcosmic
/// takes for its borders and padding.
const WIDE: f32 = 884.0;
const GAP: f32 = 12.0;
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

    fn heading(self) -> &'static str {
        match self {
            Self::Notes => "Your notes",
            Self::Following | Self::Followers => self.name(),
        }
    }

    /// Stands in for the content until that is built (threenine/workspace#187 to #189).
    fn placeholder(self) -> &'static str {
        match self {
            Self::Notes => "Nodyn cannot show your notes yet.",
            Self::Following => "Nodyn cannot show who you follow yet.",
            Self::Followers => "Nodyn cannot show who follows you yet.",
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
    error: Option<&'a str>,
) -> Element<'a, Message> {
    // Measures the space rather than using libcosmic's window width, which is not adjusted
    // for `COSMIC_SCALE`.
    widget::responsive(move |size| {
        let wide = size.width >= WIDE;
        let height = size.height - BOTTOM;
        let open = home
            .panel
            .map(|panel| open_panel(panel, home.copied, user, link, people));

        let (main, right) = match open {
            Some(panel) if wide => (main_area(home.view), Some(panel)),
            Some(panel) => (panel, None),
            None => (main_area(home.view), wide.then(lists)),
        };
        let main = widget::Column::new()
            .spacing(GAP)
            .push_maybe(error.map(|e| widget::warning(e).on_close(Message::DismissError)))
            .push(main);

        widget::Row::new()
            .spacing(GAP)
            .height(height)
            .push(toolbar(home, user, wide, height))
            .push(widget::container(main).width(Length::FillPortion(123)))
            .push_maybe(right.map(|r| widget::container(r).width(Length::FillPortion(100))))
            .into()
    })
    .into()
}

fn open_panel<'a>(
    panel: Panel,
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
    self::panel(title, Message::ClosePanel, content)
}

fn main_area<'a>(view: View) -> Element<'a, Message> {
    card(
        widget::Column::new()
            .spacing(16)
            .padding([20, 24, 24, 24])
            .push(widget::text::title3(view.heading()))
            .push(placeholder(view)),
    )
}

/// Following above Followers.
fn lists<'a>() -> Element<'a, Message> {
    let list = |view: View, portion| {
        let content = widget::Column::new()
            .spacing(4)
            .padding([12, 20])
            .push(widget::text::heading(view.heading()))
            .push(placeholder(view));
        widget::container(card(content)).height(Length::FillPortion(portion))
    };
    widget::Column::new()
        .spacing(GAP)
        .push(list(View::Following, 28))
        .push(list(View::Followers, 25))
        .into()
}

fn placeholder<'a>(view: View) -> Element<'a, Message> {
    widget::text::body(view.placeholder())
        .class(theme::SECONDARY_TEXT)
        .into()
}

#[cfg(test)]
mod tests;
