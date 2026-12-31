//! The main window once someone is signed in: the toolbar, the main area, and a right
//! column when there is room for one.

use cosmic::iced::Length;
use cosmic::iced::core::image::Handle;
use cosmic::iced::widget::sensor;
use cosmic::prelude::*;
use cosmic::widget;

use nodyn_core::profile::PersonKey;

use super::people::Summary;
use super::{
    List, PictureSwitch, Reach, Signer, UserRelays, account, feed, notes, people, people_panel,
    profile, relation,
};
use crate::app::{Link, Message};
use crate::checking::Checking;
use crate::feed::Feed;
use crate::followers::{Followers, Status};
use crate::follows::{Follows, Nobody};
use crate::notes::Notes;
use crate::people::People;
use crate::widgets::{Person, Whose, card, panel, toolbar, toolbar_width};

/// The narrowest content with a right column: a 900px window, less the 16px libcosmic
/// takes for its borders and padding.
pub const WIDE: f32 = 884.0;
const GAP: f32 = 12.0;
/// How the space is shared between the main area and the right column.
const MAIN: u16 = 123;
const RIGHT: u16 = 100;
/// Below the cards. Matches what libcosmic leaves at the sides.
const BOTTOM: f32 = 8.0;

/// What the main area is for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum View {
    Feed,
    #[default]
    Notes,
    Following,
    Followers,
}

impl View {
    /// Its name in the toolbar.
    pub fn name(self) -> &'static str {
        match self {
            Self::Feed => "Feed",
            Self::Notes => "Notes",
            Self::Following => "Following",
            Self::Followers => "Followers",
        }
    }

    pub(super) fn heading(self) -> &'static str {
        match self {
            Self::Notes => "Your notes",
            Self::Feed | Self::Following | Self::Followers => self.name(),
        }
    }

    /// Whether it is a list of people, which has one of them selected.
    pub fn lists_people(self) -> bool {
        matches!(self, Self::Following | Self::Followers)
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

/// What there is to show.
#[derive(Clone, Copy)]
pub struct Known<'a> {
    pub people: &'a People,
    /// The user's own.
    pub picture: Option<&'a Handle>,
    pub notes: &'a Notes,
    pub feed: &'a Feed,
    pub follows: &'a Follows,
    pub followers: &'a Followers,
    pub relays: UserRelays<'a>,
    pub checking: &'a Checking,
    pub pictures: PictureSwitch<'a>,
}

/// The whole window below the header. `error` shows above the main area, or above the panel
/// covering it.
pub fn home<'a>(
    home: Home,
    user: PersonKey,
    link: &'a Link,
    known: Known<'a>,
    error: Option<&'a str>,
) -> Element<'a, Message> {
    let Known {
        people,
        picture,
        notes,
        follows,
        followers,
        relays,
        checking,
        ..
    } = known;
    let reach = Reach {
        checking,
        relays: relays.listed,
        signer: if home.panel == Some(Panel::Account) {
            // It says the same there.
            Signer::Quiet
        } else {
            link.into()
        },
    };
    // Measures the space rather than using libcosmic's window width, which is not adjusted
    // for `COSMIC_SCALE`.
    let window = widget::responsive(move |size| {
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
            open_panel(panel, can_close, wide, home.copied, user, link, known)
        });
        let following = List {
            view: View::Following,
            listing: &follows.listing,
            people,
            user,
            picture,
        };
        let followed_by = List {
            view: View::Followers,
            listing: &followers.listing,
            ..following
        };

        let main_width = if wide {
            (size.width - toolbar_width(wide) - 2.0 * GAP) * f32::from(MAIN)
                / f32::from(MAIN + RIGHT)
        } else {
            size.width - toolbar_width(wide) - GAP
        };
        let main_area = || match home.view {
            View::Feed => card(feed_area(known, reach, main_width)),
            View::Notes => card(self::notes(notes, people, reach, main_width)),
            View::Following => {
                let summary = about_following(follows);
                card(self::people(
                    following, summary, selected, reach, main_width,
                ))
            }
            View::Followers => {
                let summary = about_followers(followers);
                watched(card(self::people(
                    followed_by,
                    summary,
                    selected,
                    reach,
                    main_width,
                )))
            }
        };
        let (main, right) = match open {
            Some(panel) if wide => (main_area(), Some(panel)),
            Some(panel) => (panel, None),
            None => {
                let right = wide.then(|| {
                    let following = people_panel(following, about_following(follows));
                    lists(
                        following,
                        people_panel(followed_by, about_followers(followers)),
                    )
                });
                (main_area(), right)
            }
        };
        let main = widget::Column::new()
            .spacing(GAP)
            .push_maybe(error.map(|e| widget::warning(e).on_close(Message::DismissError)))
            .push(main);

        widget::Row::new()
            .spacing(GAP)
            .height(height)
            .push(toolbar(home, user, picture, wide, height))
            .push(widget::container(main).width(Length::FillPortion(MAIN)))
            .push_maybe(right.map(|r| widget::container(r).width(Length::FillPortion(RIGHT))))
            .into()
    });
    // The app has to know whether there is a right column too.
    sensor(window).on_resize(Message::Resized).into()
}

fn feed_area<'a>(known: Known<'a>, reach: Reach<'a>, width: f32) -> Element<'a, Message> {
    let Known {
        people,
        feed,
        follows,
        ..
    } = known;
    let reach = Reach {
        checking: &feed.checking,
        ..reach
    };
    // Someone who follows only themselves has an empty feed too.
    let nobody =
        (!feed.follows_anyone()).then(|| nobody(follows.nobody().unwrap_or(Nobody::Empty)));
    self::feed(feed, people, nobody, reach, width)
}

fn open_panel<'a>(
    panel: Panel,
    can_close: bool,
    wide: bool,
    copied: bool,
    user: PersonKey,
    link: &'a Link,
    known: Known<'a>,
) -> Element<'a, Message> {
    let person = |key| Person {
        key,
        profile: known.people.profile(key),
        whose: if key == user {
            Whose::User(known.picture)
        } else {
            Whose::SomeoneElse(known.people.picture(key))
        },
    };
    let (title, content) = match panel {
        Panel::Account => (
            "Account",
            account(
                person(user),
                copied,
                link,
                known.relays,
                known.pictures,
                wide,
            ),
        ),
        Panel::Profile(key) => {
            let follows = known.followers.all().contains(&key);
            let relation = (key != user)
                .then(|| relation(known.follows.includes(key), follows))
                .flatten();
            let latest = known.people.latest();
            ("Profile", profile(person(key), copied, relation, latest))
        }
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

fn about_following(follows: &Follows) -> Summary {
    let number = follows.listing.everyone().len();
    Summary {
        number,
        count: match number {
            1 => "1 person in your follow list".into(),
            _ => format!("{number} people in your follow list"),
        },
        source: "From your follow list".into(),
        nobody: follows.nobody().map(|why| nobody(why).into()),
    }
}

/// Always says how many relays were checked, because the list is never certain to be complete.
fn about_followers(followers: &Followers) -> Summary {
    let number = followers.all().len();
    let status = followers.status();
    let on_relays = match status {
        Status::Checked {
            checked: 1,
            relays: 1,
        } => "on your relay".to_owned(),
        Status::Checked { checked, relays } if checked == relays => {
            format!("on your {relays} relays")
        }
        Status::Checked { checked, relays } => format!("on {checked} of your {relays} relays"),
        _ => String::new(),
    };
    let problem = match status {
        Status::Looking | Status::Checked { .. } => "",
        Status::Unreachable => nobody(Nobody::Unreachable),
        Status::NoReadRelays => "None of the relays in your relay list are for reading.",
        Status::NoRelays => nobody(Nobody::NoRelays),
    };
    let found = match status {
        Status::Looking => "found so far".to_owned(),
        Status::Checked { .. } => format!("found {on_relays}"),
        _ => "found earlier".to_owned(),
    };
    let at_least = if followers.is_limited() {
        "At least "
    } else {
        ""
    };
    Summary {
        number,
        count: format!("{at_least}{number} {found}"),
        source: match status {
            Status::Looking => "Looking on your relays…".into(),
            Status::Checked { .. } => format!("Found {on_relays}. There may be more."),
            _ => format!("Found earlier. {problem}"),
        },
        nobody: (number == 0).then(|| match status {
            Status::Looking => "Looking for people who follow you…".into(),
            Status::Checked { .. } => {
                format!("Nobody found {on_relays}. You may have followers on others.")
            }
            _ => problem.into(),
        }),
    }
}

/// Says when the pointer is over a list, so that nobody in it moves meanwhile.
fn watched<'a>(list: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    widget::mouse_area(list)
        .on_enter(Message::PointAtFollowers(true))
        .on_exit(Message::PointAtFollowers(false))
        .into()
}

/// Following above Followers.
fn lists<'a>(
    following: Element<'a, Message>,
    followers: Element<'a, Message>,
) -> Element<'a, Message> {
    let followers = watched(card(followers));
    widget::Column::new()
        .spacing(GAP)
        .push(widget::container(card(following)).height(Length::FillPortion(28)))
        .push(widget::container(followers).height(Length::FillPortion(25)))
        .into()
}

#[cfg(test)]
mod tests;
