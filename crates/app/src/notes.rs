//! The user's own notes: finding them, and arranging them as a diary.

use std::cell::OnceCell;
use std::collections::HashSet;

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use nodyn_core::notes::{self, Part, shorten};
use nodyn_core::profile::PersonKey;
use nodyn_core::reader::{About, Event, Reader, RelayFailure, Request, RequestId};

use crate::people::People;
use crate::widgets::Scroll;

const NOTE: u16 = 1;
/// How many of the newest notes to ask for.
const NEWEST: u16 = 50;
/// How many older notes to ask for at a time. Relays may return fewer.
const PAGE: u16 = 200;
/// Older notes are asked for when this many rows, or fewer, follow the last one in view.
const NEAR_END: usize = 10;
/// Longer notes are shortened, in characters.
const LONG: usize = 2000;

/// Which notes are listed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Notes,
    Replies,
}

/// Tells one note from another for as long as the user is signed in.
pub type NoteNumber = u64;

/// One of the user's notes.
pub struct Note {
    pub number: NoteNumber,
    id: String,
    /// Unix time in seconds, as claimed by the author.
    created_at: u64,
    /// As published, for copying.
    original: String,
    read: notes::Note,
    /// The start of a long note.
    shortened: Option<Vec<Part>>,
}

impl Note {
    fn new(number: NoteNumber, event: &Event) -> Self {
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

    pub fn is_shortened(&self) -> bool {
        self.shortened.is_some()
    }

    /// The time of day it was made. Empty if it is outside the calendar.
    pub fn time(&self) -> String {
        zoned(self.created_at, &TimeZone::system())
            .map(|time| time.strftime("%H:%M").to_string())
            .unwrap_or_default()
    }

    fn tab(&self) -> Tab {
        if self.read.reply.is_some() {
            Tab::Replies
        } else {
            Tab::Notes
        }
    }

    /// Newest first. Two from the same second are in order of ID.
    fn order(&self) -> (std::cmp::Reverse<u64>, &str) {
        (std::cmp::Reverse(self.created_at), &self.id)
    }
}

/// A Unix time in a time zone. `None` if it is outside the calendar.
pub fn zoned(time: u64, zone: &TimeZone) -> Option<ZonedDateTime> {
    let time = Timestamp::from_second(i64::try_from(time).ok()?).ok()?;
    Some(time.to_zoned_datetime(zone.clone()))
}

/// Who a reply answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answers {
    /// The user's own note.
    User,
    Person(PersonKey),
    /// It cannot be told.
    Unknown,
}

/// A line of the diary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    /// The first day of a month, above its notes.
    Month(Date),
    Note {
        index: usize,
        /// Set on the first note of each day.
        day: Option<Date>,
        /// Whether a line goes under it, as the last of its day.
        last: bool,
    },
}

/// Tells rows apart as others are added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowKey {
    Month(Date),
    Note(NoteNumber),
}

/// What is known about notes older than the ones asked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Older {
    /// Nothing until relays answer.
    #[default]
    Unknown,
    /// Some relay may have notes from this Unix time or earlier.
    From(u64),
    /// Every relay that answered has returned its oldest note.
    None,
}

/// A request for notes, and what its relays have answered.
struct Asked {
    id: RequestId,
    until: Option<u64>,
    /// The newest time that some relay may have more from.
    next: Option<u64>,
    answered: bool,
}

impl Asked {
    fn new(reader: &Reader, limit: u16, until: Option<u64>) -> Option<Self> {
        let id = reader.request(Request {
            about: About::FromUser,
            kinds: vec![NOTE],
            limit,
            until,
        })?;
        Some(Self {
            id,
            until,
            next: None,
            answered: false,
        })
    }

    /// One relay has finished. `oldest` is the time of its oldest note in this answer.
    fn answered(&mut self, succeeded: bool, oldest: Option<u64>) {
        self.answered |= succeeded || oldest.is_some();
        let next = match oldest {
            // Everything it returned is from one second. It would return the same again.
            Some(oldest) if self.until == Some(oldest) => oldest.checked_sub(1),
            oldest => oldest,
        };
        // The newest, or notes that only this relay has would be skipped.
        self.next = self.next.max(next);
    }

    /// What this says about older notes. `None` if no relay answered.
    fn older(&self) -> Option<Older> {
        self.answered
            .then(|| self.next.map_or(Older::None, Older::From))
    }
}

/// The notes of the signed-in user. It lasts for one sign-in.
#[derive(Default)]
pub struct Notes {
    user: Option<PersonKey>,
    /// Newest first, each once.
    all: Vec<Note>,
    ids: HashSet<String>,
    /// Kept in case a note arrives after its deletion.
    deleted: HashSet<String>,
    next_number: NoteNumber,
    /// The request for every saved note, until it is answered.
    saved: Option<RequestId>,
    newest: Option<Asked>,
    page: Option<Asked>,
    older: Older,
    /// The last row in view.
    seen: usize,
    pub tab: Tab,
    query: String,
    /// The note whose text was copied last.
    pub copied: Option<NoteNumber>,
    pub scroll: Scroll<RowKey>,
    /// Made when needed, and again after anything in it changes.
    rows: OnceCell<Vec<Row>>,
}

impl Notes {
    pub fn new(user: PersonKey) -> Self {
        Self {
            user: Some(user),
            ..Self::default()
        }
    }

    /// Asks for every saved note, once, so that search covers them all.
    pub fn start(&mut self, reader: &Reader) {
        self.saved = reader.request_saved(vec![NOTE]);
    }

    /// Asks relays for the newest notes.
    pub fn refresh(&mut self, reader: &Reader) -> Option<RequestId> {
        self.newest = Asked::new(reader, NEWEST, None);
        self.newest.as_ref().map(|asked| asked.id)
    }

    /// Takes in the events that are the user's notes, whichever request they are for.
    pub fn add<'a>(&mut self, events: impl IntoIterator<Item = &'a Event>) {
        let Some(user) = self.user.map(|user| user.to_hex()) else {
            return;
        };
        let before = self.all.len();
        for event in events {
            if event.kind == NOTE
                && event.author == user
                && !self.deleted.contains(&event.id)
                && self.ids.insert(event.id.clone())
            {
                self.all.push(Note::new(self.next_number, event));
                self.next_number += 1;
            }
        }
        if self.all.len() > before {
            // Quick when most are in order already.
            self.all.sort_by(|a, b| a.order().cmp(&b.order()));
            self.changed();
        }
    }

    pub fn delete(&mut self, events: &[String]) {
        self.deleted.extend(events.iter().cloned());
        let before = self.all.len();
        self.all.retain(|note| !self.deleted.contains(&note.id));
        if self.all.len() < before {
            self.changed();
        }
    }

    fn requests(&mut self) -> impl Iterator<Item = &mut Asked> {
        self.newest.iter_mut().chain(&mut self.page)
    }

    /// One relay has finished with a request.
    pub fn answered(
        &mut self,
        request: RequestId,
        result: &Result<u64, RelayFailure>,
        oldest: Option<u64>,
    ) {
        if let Some(asked) = self.requests().find(|asked| asked.id == request) {
            asked.answered(result.is_ok(), oldest);
        }
    }

    /// Every relay has finished with a request.
    pub fn finished(&mut self, request: RequestId, reader: Option<&Reader>) {
        if self.saved == Some(request) {
            self.saved = None;
        }
        let is_it = |asked: &mut Asked| asked.id == request;
        let newest = self.newest.take_if(is_it);
        let page = self.page.take_if(is_it);
        if let Some(asked) = newest.or(page) {
            // After a refresh this goes back over notes already found, in case relays that did
            // not answer before have others. If nobody answered, that waits for a refresh.
            self.older = asked.older().unwrap_or_default();
            self.load_older(reader);
        }
    }

    /// The last row in view is now this one.
    pub fn seen(&mut self, row: usize, reader: Option<&Reader>) {
        self.seen = row;
        self.load_older(reader);
    }

    /// Asks for another page if the user is near the end of what relays have returned.
    fn load_older(&mut self, reader: Option<&Reader>) {
        let Older::From(until) = self.older else {
            return;
        };
        // A page asked for before a refresh would go on from the wrong place.
        if self.page.is_some() || self.newest.is_some() || self.is_searching() {
            return;
        }
        let rows = self.rows(&People::default());
        let last = (self.seen + NEAR_END).min(rows.len().saturating_sub(1));
        let near_end = last + 1 >= rows.len();
        // Saved notes can be older than some that have not been fetched yet, which then go
        // between them.
        let passed = rows[..rows.len().min(last + 1)]
            .iter()
            .rev()
            .find_map(|row| match row {
                Row::Note { index, .. } => Some(self.all[*index].created_at),
                Row::Month(_) => None,
            })
            .is_some_and(|oldest| oldest <= until);
        if (near_end || passed)
            && let Some(reader) = reader
        {
            self.page = Asked::new(reader, PAGE, Some(until));
        }
    }

    /// Everyone mentioned or answered, whose names are needed.
    pub fn people(&self) -> Vec<PersonKey> {
        let mut seen = HashSet::new();
        self.all
            .iter()
            .flat_map(|note| {
                let mentioned = note.read.parts.iter().filter_map(|part| match part {
                    Part::Person(person) => Some(*person),
                    _ => None,
                });
                let answered = match self.answers(note) {
                    Some(Answers::Person(person)) => Some(person),
                    _ => None,
                };
                mentioned.chain(answered)
            })
            .filter(|person| seen.insert(*person))
            .collect()
    }

    /// Who a note answers. `None` if it is not a reply.
    pub fn answers(&self, note: &Note) -> Option<Answers> {
        let (user, reply) = (self.user?, note.read.reply.as_ref()?);
        let answers = match reply.answers(user, |id| self.ids.contains(id)) {
            Some(person) if person == user => Answers::User,
            Some(person) => Answers::Person(person),
            None => Answers::Unknown,
        };
        Some(answers)
    }

    pub fn show(&mut self, tab: Tab) {
        if self.tab != tab {
            self.tab = tab;
            self.go_to_top();
        }
    }

    pub fn search(&mut self, query: String) {
        self.query = query;
        self.go_to_top();
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn is_searching(&self) -> bool {
        !self.query.trim().is_empty()
    }

    fn go_to_top(&mut self) {
        self.seen = 0;
        self.scroll.to_top();
        self.changed();
    }

    /// Whether the user has neither notes nor replies, as far as is known.
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// Whether more notes may be on their way.
    pub fn is_looking(&self) -> bool {
        self.saved.is_some() || self.newest.is_some() || self.page.is_some()
    }

    /// Shows all of a long note.
    pub fn show_all(&mut self, number: NoteNumber) {
        if let Some(note) = self.all.iter_mut().find(|note| note.number == number) {
            note.shortened = None;
        }
    }

    /// A note's text as it was published, so that mentions still work where it is pasted.
    /// Remembers that it was copied.
    pub fn copy(&mut self, number: NoteNumber) -> Option<String> {
        let note = self.all.iter().find(|note| note.number == number)?;
        self.copied = Some(number);
        Some(note.original.clone())
    }

    /// Something in the rows has changed: a note, a name, or the time zone.
    pub fn changed(&mut self) {
        self.rows.take();
    }

    pub fn note(&self, index: usize) -> &Note {
        &self.all[index]
    }

    /// The diary, newest first: the open tab, or what the search finds in it. `people` has the
    /// names that mentions are shown with.
    pub fn rows(&self, people: &People) -> &[Row] {
        self.rows.get_or_init(|| {
            let query = self.query.trim().to_lowercase();
            let shown = self.all.iter().enumerate().filter(|(_, note)| {
                note.tab() == self.tab
                    && (query.is_empty()
                        || shown_text(note, people).contains(&query)
                        || self.answers_match(note, people, &query))
            });
            let zone = TimeZone::system();
            diary(shown.map(|(index, note)| (index, note.created_at)), &zone)
        })
    }

    /// Whether the name of the person a note answers has the query in it.
    fn answers_match(&self, note: &Note, people: &People, query: &str) -> bool {
        match self.answers(note) {
            Some(Answers::Person(person)) => name_of(person, people).to_lowercase().contains(query),
            _ => false,
        }
    }

    pub fn key(&self, row: Row) -> RowKey {
        match row {
            Row::Month(month) => RowKey::Month(month),
            Row::Note { index, .. } => RowKey::Note(self.all[index].number),
        }
    }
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

/// All of a note's text as it is shown, in lower case.
fn shown_text(note: &Note, people: &People) -> String {
    let mut text = String::new();
    for part in &note.read.parts {
        match part {
            Part::Text(part) => text.push_str(part),
            Part::Person(person) => text.push_str(&name_of(*person, people)),
            Part::Reference(reference) => text.push_str(reference.text()),
            Part::Link(link) => text.push_str(link.address()),
            Part::Picture(link) => {
                text.push('\n');
                text.push_str(&picture_text(link.host()));
                text.push('\n');
            }
        }
    }
    text.to_lowercase()
}

/// Groups notes, given as their index and Unix time, by month and day in `zone`.
fn diary(notes: impl Iterator<Item = (usize, u64)>, zone: &TimeZone) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut previous: Option<Option<Date>> = None;
    for (index, time) in notes {
        // `None` for times outside the calendar, which have no heading.
        let date = zoned(time, zone).map(|time| time.date());
        let is_new_day = previous != Some(date);
        if is_new_day {
            if let Some(Row::Note { last, .. }) = rows.last_mut() {
                *last = true;
            }
            let month = date.map(Date::first_of_month);
            if let Some(month) = month
                && previous.flatten().map(Date::first_of_month) != Some(month)
            {
                rows.push(Row::Month(month));
            }
        }
        rows.push(Row::Note {
            index,
            day: date.filter(|_| is_new_day),
            last: false,
        });
        previous = Some(date);
    }
    if let Some(Row::Note { last, .. }) = rows.last_mut() {
        *last = true;
    }
    rows
}

#[cfg(test)]
pub mod tests;
