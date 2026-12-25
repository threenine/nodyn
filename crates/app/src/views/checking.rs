//! What the window says about checking relays and reaching the signer: beside a heading, above a
//! list, and in place of the notes when there are none.

use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget;
use jiff::ZonedDateTime;
use jiff::tz::TimeZone;
use nodyn_core::reader::{RelayState, Unavailable};
use nodyn_core::store::NotesOf;

use super::account::short_address;
use crate::app::{Link, Message};
use crate::checking::{Checking, Outcome, Problem, Progress};
use crate::notes::zoned;
use crate::theme::{self, colours};
use crate::widgets::{filled, long_text, one_line};

const PADDING: u16 = 24;
/// The narrowest main area with a button beside what it is about.
const BUTTON_BESIDE: f32 = 480.0;
/// About as wide as is easy to read.
const TEXT_WIDTH: f32 = 460.0;

/// The narrowest main area with how up to date the notes are beside the heading.
pub const STATUS_BESIDE: f32 = 540.0;
/// The narrowest with that in full below the heading.
pub const STATUS_IN_FULL: f32 = 400.0;

/// What there is to say about the signer above a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signer {
    /// Nothing: it works, it is being connected to for the first time, or the Account panel
    /// already says it.
    Quiet,
    /// It cannot be reached. `retrying` is whether the user has asked to try again.
    Unreachable {
        retrying: bool,
    },
    Refused,
}

impl From<&Link> for Signer {
    fn from(link: &Link) -> Self {
        match link {
            Link::Connected(_) | Link::Reconnecting { again: false } => Self::Quiet,
            Link::Reconnecting { again: true } => Self::Unreachable { retrying: true },
            Link::Silent { retrying, .. } => Self::Unreachable {
                retrying: *retrying,
            },
            Link::Offline => Self::Unreachable { retrying: false },
            Link::Refused => Self::Refused,
        }
    }
}

/// What can be reached, as far as is known.
#[derive(Clone, Copy)]
pub struct Reach<'a> {
    pub checking: &'a Checking,
    /// Every relay in the user's list.
    pub relays: &'a [RelayState],
    pub signer: Signer,
}

/// What is below the lines above a list.
#[derive(Clone, Copy)]
pub enum Below {
    /// Something to look at. Holds what to say about it when no relay can be reached.
    Saved(&'static str),
    /// Nothing, and it says why itself, with [`no_notes`].
    Explained,
    /// Nothing, and it says why itself, without a word about the signer.
    Nothing,
}

impl Reach<'_> {
    /// Whether neither the relays nor the signer can be reached, which is best said once.
    fn is_offline(self) -> bool {
        let problem = self.checking.problem();
        matches!(self.signer, Signer::Unreachable { .. })
            && problem.is_some_and(Problem::is_unreachable)
    }

    fn is_retrying(self) -> bool {
        self.checking.is_running() || self.signer == Signer::Unreachable { retrying: true }
    }
}

fn relays(number: usize) -> String {
    match number {
        1 => "1 relay".into(),
        _ => format!("{number} relays"),
    }
}

/// What a running check is doing. `None` if there is none.
pub fn running(reach: Reach<'_>) -> Option<String> {
    reach.checking.is_running().then(|| {
        if reach.relays.is_empty() {
            return "Looking for your relays".into();
        }
        match reach.checking.asked(reach.relays).count() {
            0 => "Checking your relays".into(),
            number => format!("Checking {}", relays(number)),
        }
    })
}

/// How up to date the notes are. Empty if that is not known. `is_short` is for where there is
/// little room.
pub fn status(reach: Reach<'_>, has_notes: bool, is_short: bool) -> String {
    if let Some(running) = running(reach) {
        return running;
    }
    let (what, at) = match reach.checking.outcome() {
        Some(Outcome {
            answered,
            relays: all,
            at,
            problem: None,
        }) => {
            let what = if answered < all && is_short {
                format!("{answered} of {}", relays(all))
            } else if answered < all {
                format!("Checked {answered} of {}", relays(all))
            } else if has_notes {
                "Up to date".into()
            } else {
                "Checked".into()
            };
            (what, Some(at))
        }
        _ => ("Last updated".into(), reach.checking.last_checked()),
    };
    at.and_then(|at| when(at, &ZonedDateTime::now(), is_short))
        .map(|when| what + &when)
        .unwrap_or_default()
}

/// A time to go after a few words, with the date if it is not today. `None` if it is outside the
/// calendar.
fn when(time: u64, now: &ZonedDateTime, is_short: bool) -> Option<String> {
    let time = zoned(time, &TimeZone::system())?;
    let format = match (is_short, time.date() == now.date()) {
        (false, true) => " at %H:%M",
        (true, true) => ", %H:%M",
        (false, false) if time.year() == now.year() => " on %-d %B at %H:%M",
        (false, false) => " on %-d %B %Y at %H:%M",
        (true, false) if time.year() == now.year() => ", %-d %b, %H:%M",
        (true, false) => ", %-d %b %Y",
    };
    Some(time.strftime(format).to_string())
}

/// The lines above a list, each with a way to put things right. They stay while that is tried.
pub fn lines<'a>(reach: Reach<'_>, below: Below, width: f32) -> Option<Element<'a, Message>> {
    let mut lines = Vec::new();
    let problem = reach.checking.problem();
    let is_offline = reach.is_offline() && !matches!(below, Below::Nothing);
    match reach.signer {
        Signer::Quiet => {}
        Signer::Unreachable { .. } if is_offline => {}
        Signer::Unreachable { retrying } => lines.push(line(
            "Your signer cannot be reached, so Nodyn cannot sign. Reading still works.".into(),
            again(Message::Retry, retrying),
            width,
        )),
        Signer::Refused => lines.push(line(
            "Your signer refused to reconnect, so Nodyn cannot sign. Reading still works.".into(),
            widget::button::standard("Open Account").on_press(Message::OpenAccount),
            width,
        )),
    }
    if let (Below::Saved(saved), Some(problem)) = (below, problem) {
        let (text, button) = if is_offline {
            (OFFLINE, again(Message::RetryAll, reach.is_retrying()))
        } else {
            let is_retrying = reach.checking.is_running();
            (
                explain(problem, reach.checking.of()).0,
                again(Message::Refresh, is_retrying),
            )
        };
        lines.push(line(format!("{text}. {saved}"), button, width));
    }
    (!lines.is_empty()).then(|| widget::Column::with_children(lines).spacing(1).into())
}

fn again<'a>(message: Message, is_retrying: bool) -> widget::button::TextButton<'a, Message> {
    if is_retrying {
        widget::button::standard("Trying again…")
    } else {
        widget::button::standard("Try again").on_press(message)
    }
}

fn line<'a>(
    text: String,
    button: widget::button::TextButton<'a, Message>,
    width: f32,
) -> Element<'a, Message> {
    let text = widget::text::body(text).width(Length::Fill);
    let content: Element<'a, Message> = if width >= BUTTON_BESIDE {
        widget::Row::new()
            .spacing(16)
            .align_y(Alignment::Center)
            .push(text)
            .push(button)
            .into()
    } else {
        widget::Column::new()
            .spacing(8)
            .push(text)
            .push(button)
            .into()
    };
    widget::container(content)
        .padding([10, PADDING])
        .width(Length::Fill)
        .class(filled(|theme| colours(theme).selected_background, 0.0))
        .into()
}

const OFFLINE: &str = "Your relays and your signer could not be reached";

/// What is wrong, as a heading and an explanation.
fn explain(problem: Problem, of: NotesOf) -> (&'static str, &'static str) {
    let is_own = of == NotesOf::User;
    match problem {
        Problem::Unreachable if !is_own => (
            "Your relays could not be reached",
            "None of them answered, so Nodyn cannot look for notes by the people you follow. \
             Check your network connection, then try again.",
        ),
        Problem::Refused if !is_own => (
            "Your relays refused to send any notes",
            "Some relays only answer people who sign in to them, which Nodyn cannot do.",
        ),
        Problem::Unavailable(Unavailable::NoRelayList) if !is_own => (
            "Nodyn could not find any relays for your profile",
            "Your relay list says which relays, or servers, to read notes from. The relays you \
             signed in with do not have one for you.",
        ),
        Problem::Unavailable(Unavailable::NoUsableRelays) if !is_own => (
            "Your relay list has no address in it that Nodyn can use",
            "It says which relays, or servers, to read notes from. Without one, Nodyn has \
             nowhere to look.",
        ),
        Problem::Unavailable(Unavailable::SignInRelaysUnreachable) if !is_own => (
            "Nodyn could not look for your relays",
            "The relays you signed in with could not be reached, so Nodyn does not know yet \
             which relays to read notes from. Check your network connection, then try again.",
        ),
        Problem::Unreachable => (
            "Your relays could not be reached",
            "None of them answered, so Nodyn cannot tell whether you have any notes. Check your \
             network connection, then try again.",
        ),
        Problem::Refused => (
            "Your relays refused to send your notes",
            "Some relays only answer people who sign in to them, which Nodyn cannot do.",
        ),
        Problem::NoWriteRelays => (
            "None of your relays are for your own notes",
            "Your relay list marks every relay as read only. Nodyn looks for your notes on the \
             ones marked for writing.",
        ),
        Problem::Unavailable(Unavailable::NoRelayList) => (
            "Nodyn could not find any relays for your profile",
            "Your relay list says which relays, or servers, store your notes. The relays you \
             signed in with do not have one for you.",
        ),
        Problem::Unavailable(Unavailable::NoUsableRelays) => (
            "Your relay list has no address in it that Nodyn can use",
            "It says which relays, or servers, store your notes. Without one, Nodyn has nowhere \
             to look.",
        ),
        Problem::Unavailable(Unavailable::SignInRelaysUnreachable) => (
            "Nodyn could not look for your relays",
            "The relays you signed in with could not be reached, so Nodyn does not know yet \
             which relays store your notes. Check your network connection, then try again.",
        ),
    }
}

/// In place of the notes when there are neither notes nor replies. `is_looking` is whether
/// some may still come.
pub fn no_notes(reach: Reach<'_>, is_looking: bool) -> Element<'_, Message> {
    let content = match reach.checking.outcome() {
        _ if reach.checking.is_running() && !reach.checking.has_saved() => first_load(reach),
        None => return looking(reach.checking.of()),
        Some(_) if is_looking || reach.checking.is_running() => {
            return looking(reach.checking.of());
        }
        Some(outcome) => nothing_found(reach, outcome),
    };
    // A small window has no room for a long relay list.
    widget::scrollable(
        widget::container(widget::container(content).max_width(TEXT_WIDTH))
            .padding(PADDING)
            .width(Length::Fill),
    )
    .height(Length::Fill)
    .into()
}

fn looking<'a>(of: NotesOf) -> Element<'a, Message> {
    let text = match of {
        NotesOf::User => "Looking for your notes…",
        NotesOf::Followed => "Looking for notes by the people you follow…",
    };
    widget::container(secondary(text.into()))
        .padding(PADDING)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn secondary<'a>(text: String) -> widget::Text<'a, cosmic::Theme> {
    widget::text::body(text).class(theme::SECONDARY_TEXT)
}

/// Each relay, until the first note arrives.
fn first_load(reach: Reach<'_>) -> Element<'_, Message> {
    let mut rows = widget::Column::new();
    for relay in reach.checking.asked(reach.relays) {
        let progress = match reach.checking.progress(relay) {
            Progress::Connecting => "Connecting",
            Progress::Checking => "Checking",
            Progress::Checked => "Checked",
            Progress::Unreachable => "Could not be reached",
            Progress::Silent => "Did not answer",
            Progress::Refused => "Refused",
        };
        let row = widget::Row::new()
            .spacing(16)
            .padding([12, 0])
            .push(long_text(short_address(relay)))
            .push(secondary(progress.into()));
        rows = rows.push(row).push(widget::divider::horizontal::default());
    }
    let what = match reach.checking.of() {
        NotesOf::User => {
            "You are signed in. Nodyn is collecting your notes and follow list from your relays, \
             the servers that store them."
        }
        NotesOf::Followed => {
            "Nodyn is collecting notes by the people you follow from your relays, the servers \
             that store them."
        }
    };
    widget::Column::new()
        .spacing(16)
        .push(
            widget::text(what)
                .size(16)
                .line_height(cosmic::iced::core::text::LineHeight::Absolute(24.0.into())),
        )
        .push(rows)
        .push(secondary(
            "Notes appear as they arrive. Next time they load from this computer first.".into(),
        ))
        .into()
}

fn nothing_found(reach: Reach<'_>, outcome: Outcome) -> Element<'_, Message> {
    let Outcome {
        answered,
        relays: all,
        ..
    } = outcome;
    let of = reach.checking.of();
    let whose = match of {
        NotesOf::User => "signed by your key",
        NotesOf::Followed => "by the people you follow",
    };
    let view_relays =
        || widget::button::standard("View your relays").on_press(Message::OpenAccount);
    let (heading, text, button) = match outcome.problem {
        Some(_) if reach.is_offline() => (
            OFFLINE,
            "Nodyn cannot read or sign at the moment. Check your network connection, then try \
             again."
                .into(),
            again(Message::RetryAll, reach.is_retrying()),
        ),
        Some(problem) => {
            let (heading, text) = explain(problem, of);
            let button = match problem {
                Problem::NoWriteRelays => view_relays(),
                _ => again(Message::Refresh, false),
            };
            (heading, text.into(), button)
        }
        None if answered < all => (
            "No notes found so far",
            format!(
                "{answered} of your {} answered, without any notes {whose}. There may be some on \
                 the others.",
                relays(all)
            ),
            again(Message::Refresh, false),
        ),
        None if of == NotesOf::Followed => (
            "No notes in your feed yet",
            format!(
                "Nodyn checked {} and found no notes by the people you follow. They may post to \
                 relays that are not in your list.",
                relays(all)
            ),
            view_relays(),
        ),
        None => (
            "No notes on your relays yet",
            format!(
                "Nodyn checked {} and found no notes signed by your key. If you have posted \
                 before, those notes may be on a relay that is not in your list.",
                relays(all)
            ),
            view_relays(),
        ),
    };
    widget::Column::new()
        .spacing(12)
        .push(widget::text::title4(heading))
        .push(secondary(text))
        .push(button)
        .into()
}

/// A heading with something about the list below it: beside it, or under it where there is no
/// room. That line is always there, so that the list never moves when the text changes.
pub fn heading(heading: &str, about: String, is_beside: bool) -> Element<'_, Message> {
    let heading = widget::text::title3(heading);
    if is_beside {
        return widget::Row::new()
            .align_y(Alignment::End)
            .push(heading.width(Length::Fill))
            .push(secondary(about))
            .into();
    }
    // Nothing at all would have no height.
    let about = if about.is_empty() { " ".into() } else { about };
    widget::Column::new()
        .push(heading)
        .push(one_line(secondary(about)))
        .into()
}

#[cfg(test)]
mod tests {
    use cosmic::iced::Size;
    use jiff::civil::date;

    use super::*;
    use crate::widgets::testing::Screen;

    #[test]
    fn a_time_has_its_date_unless_it_is_today() {
        let at = |year, month, day| {
            let zone = TimeZone::system();
            date(year, month, day)
                .at(15, 20, 0, 0)
                .to_zoned_datetime(zone)
        };
        let now = at(2026, 12, 24).unwrap();
        for (time, long, short) in [
            (at(2026, 12, 24), " at 15:20", ", 15:20"),
            (at(2026, 9, 3), " on 3 September at 15:20", ", 3 Sep, 15:20"),
            (
                at(2025, 12, 24),
                " on 24 December 2025 at 15:20",
                ", 24 Dec 2025",
            ),
        ] {
            let time = u64::try_from(time.unwrap().timestamp().as_second()).unwrap();
            assert_eq!(when(time, &now, false).as_deref(), Some(long));
            assert_eq!(when(time, &now, true).as_deref(), Some(short));
        }
    }

    /// Whether some text is no wider than this when it is on one line.
    fn fits(text: &str, width: f32) -> bool {
        let mut screen = Screen::new(Size::new(2000.0, 100.0));
        let view = Element::<Message>::from(widget::text::body(text.to_owned()));
        screen.text(view, text).unwrap().width <= width
    }

    #[test]
    fn the_longest_status_fits() {
        // The narrowest main area, less its padding.
        for text in [
            "10 of 12 relays, 24 Dec, 15:20",
            "Last updated, 24 Dec, 15:20",
            "Last updated, 24 Dec 2025",
        ] {
            assert!(fits(text, 208.0), "{text}");
        }
        // The same, where it is not shortened.
        let long = "Checked 10 of 12 relays on 24 September at 15:20";
        assert!(fits(long, 352.0));
    }
}
