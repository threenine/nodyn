//! Someone's profile. It can only be read: profiles are changed in the user's signer app.

use cosmic::prelude::*;
use cosmic::widget;
use jiff::ZonedDateTime;

use crate::app::Message;
use crate::notes::zoned;
use crate::people::Latest;
use crate::theme;
use crate::widgets::{Person, long_text, profile_header};

/// Who they are, then their latest note. `relation` says who follows whom, if that is known.
pub fn profile<'a>(
    person: Person<'a>,
    copied: bool,
    relation: Option<&'a str>,
    latest: Latest<'a>,
) -> Element<'a, Message> {
    let message = |text: &'a str| -> Element<'a, Message> {
        widget::text::body(text).class(theme::SECONDARY_TEXT).into()
    };
    let note: Element<'a, Message> = match latest {
        Latest::Looking => message("Looking for their latest note…"),
        Latest::None => message("No notes found on your relays."),
        Latest::Unreachable => message("Your relays could not be reached."),
        Latest::Note { text, created_at } => widget::Column::new()
            .spacing(6)
            .push(long_text(text))
            .push(
                widget::text::caption(when(created_at, &ZonedDateTime::now()))
                    .class(theme::SECONDARY_TEXT),
            )
            .into(),
    };
    widget::Column::new()
        .spacing(20)
        .push(profile_header(person, copied))
        .push_maybe(relation.map(message))
        .push(widget::divider::horizontal::default())
        .push(
            widget::Column::new()
                .spacing(8)
                .push(widget::text::heading("Latest note"))
                .push(note),
        )
        .into()
}

/// Who follows whom: whether the user follows someone, if that is known, and whether that person
/// has been found to follow the user. Not finding it does not mean that they do not.
pub fn relation(followed: Option<bool>, follows: bool) -> Option<&'static str> {
    match (followed, follows) {
        (Some(true), true) => Some("You follow each other."),
        (Some(true), false) => Some("You follow this person."),
        (Some(false), true) => Some("Follows you. You do not follow them."),
        (None, true) => Some("Follows you."),
        (_, false) => None,
    }
}

/// A Unix time in words, in the time zone of `now`. Empty if it is outside the calendar.
fn when(time: u64, now: &ZonedDateTime) -> String {
    let Some(time) = zoned(time, now.time_zone()) else {
        return String::new();
    };
    if time.date() == now.date() {
        time.strftime("Today, %H:%M").to_string()
    } else if now.date().yesterday().is_ok_and(|date| date == time.date()) {
        time.strftime("Yesterday, %H:%M").to_string()
    } else {
        time.strftime("%-d %B %Y").to_string()
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;

    #[test]
    fn times_are_in_the_users_time_zone() {
        let now = date(2026, 12, 25)
            .at(0, 30, 0, 0)
            .in_tz("Europe/Berlin")
            .unwrap();
        for ((day, hour, minute), expected) in [
            // An hour behind Berlin, so still the day before here.
            ((24, 23, 12), "Today, 00:12"),
            ((24, 22, 59), "Yesterday, 23:59"),
            ((23, 23, 0), "Yesterday, 00:00"),
            ((23, 22, 59), "23 December 2026"),
            ((1, 12, 0), "1 December 2026"),
        ] {
            let time = date(2026, 12, day).at(hour, minute, 0, 0).in_tz("UTC");
            let time = time.unwrap().timestamp().as_second();
            assert_eq!(when(time.try_into().unwrap(), &now), expected);
        }
        assert_eq!(when(u64::MAX, &now), "");
    }
}
