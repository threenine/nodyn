//! One note, as it is shown in any list of notes.

use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use nodyn_core::notes::{self, Part, shorten};
use nodyn_core::profile::PersonKey;
use nodyn_core::reader::Event;

use crate::people::People;

/// Longer notes are shortened, in characters.
pub const LONG: usize = 2000;

/// Which notes are listed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Notes,
    Replies,
}

/// Tells one note from another for as long as the user is signed in.
pub type NoteNumber = u64;

/// A note, by the user or someone they follow.
pub struct Note {
    pub number: NoteNumber,
    pub id: String,
    /// Unix time in seconds, as claimed by the author.
    pub created_at: u64,
    /// As published, for copying.
    original: String,
    pub read: notes::Note,
    /// The start of a long note.
    shortened: Option<Vec<Part>>,
}

impl Note {
    pub fn new(number: NoteNumber, event: &Event) -> Self {
        let read = notes::Note::read(event);
        Self {
            number,
            id: event.id.clone(),
            created_at: event.created_at,
            original: event.content.clone(),
            shortened: shorten(&read.parts, LONG),
            read,
        }
    }

    /// What to show, which is the start of a long note.
    pub fn parts(&self) -> &[Part] {
        self.shortened.as_ref().unwrap_or(&self.read.parts)
    }

    /// Shows all of a long note.
    pub fn show_all(&mut self) {
        self.shortened = None;
    }

    /// Its text as it was published, so that mentions still work where it is pasted.
    pub fn original(&self) -> &str {
        &self.original
    }

    /// Everyone it mentions.
    pub fn mentioned(&self) -> impl Iterator<Item = PersonKey> {
        self.read.parts.iter().filter_map(|part| match part {
            Part::Person(person) => Some(*person),
            _ => None,
        })
    }

    pub fn is_shortened(&self) -> bool {
        self.shortened.is_some()
    }

    /// The time of day it was made. Empty if it is outside the calendar.
    pub fn time(&self) -> String {
        zoned(self.created_at, &TimeZone::system())
            .map(|time| time.strftime("%H:%M").to_string())
            .unwrap_or_default()
    }

    pub fn tab(&self) -> Tab {
        if self.read.reply.is_some() {
            Tab::Replies
        } else {
            Tab::Notes
        }
    }

    /// Newest first. Two from the same second are in order of ID.
    pub fn order(&self) -> (std::cmp::Reverse<u64>, &str) {
        (std::cmp::Reverse(self.created_at), &self.id)
    }
}

/// A Unix time in a time zone. `None` if it is outside the calendar.
pub fn zoned(time: u64, zone: &TimeZone) -> Option<ZonedDateTime> {
    let time = Timestamp::from_second(i64::try_from(time).ok()?).ok()?;
    Some(time.to_zoned_datetime(zone.clone()))
}

/// The name to show for someone.
pub fn name_of(person: PersonKey, people: &People) -> String {
    people
        .profile(person)
        .and_then(|profile| profile.name())
        .map_or_else(|| person.short_npub(), str::to_owned)
}

/// The words for a picture that is not loaded.
pub fn picture_text(host: &str) -> String {
    format!("Picture on {host}, not loaded")
}
