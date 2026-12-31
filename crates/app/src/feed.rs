//! The feed: notes by the people the user follows, newest first.
//!
//! Relays limit how long a request can be, so people are asked about in groups. Each group has
//! its own place to page back from.

use std::cell::OnceCell;
use std::collections::HashSet;
use std::ops::Range;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use nodyn_core::profile::PersonKey;
use nodyn_core::reader::{
    About, Event, Reader, RelayAddress, RelayFailure, RelayState, Request, RequestId, Unavailable,
};
use nodyn_core::store::NotesOf;

use crate::checking::Checking;
use crate::notes::{Answers, Asked, NEAR_END, Note, NoteNumber, Older, Tab, zoned};
use crate::people::in_view;
use crate::widgets::Scroll;

const NOTE: u16 = 1;
const DELETION: u16 = 5;
/// The most people to ask about in one request. Several relays refuse a message over 128 KB,
/// which is about 2,000 people.
const PEOPLE_PER_REQUEST: usize = 500;
/// The most requests at once. Some relays allow only 10, and other things need most of those.
const REQUESTS_AT_ONCE: usize = 2;
/// How many events to ask for at a time. Relays may return fewer.
const PAGE: u16 = 200;
/// The least time between two checks because the user opened the feed.
const OPENED_EVERY: Duration = Duration::from_mins(1);
/// How far a check goes back over what was found before, in seconds. A note can reach a relay
/// some time after it was written.
const OVERLAP: u64 = 600;
/// How many rows before and after the last one in view need the names in them.
const NEAR: usize = 40;
/// Numbers start here, so that no note in the feed has the number of one of the user's own.
const FIRST_NUMBER: NoteNumber = 1 << 32;

/// A note and who wrote it.
pub struct FeedNote {
    pub author: PersonKey,
    pub note: Note,
}

/// A line of the feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    /// Above the notes of each day.
    Day(Date),
    Note {
        index: usize,
        /// Whether it is the last of its day.
        last: bool,
    },
}

/// Tells rows apart as others are added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowKey {
    Day(Date),
    Note(NoteNumber),
}

/// Some of the people the user follows.
struct Group {
    people: Vec<PersonKey>,
    /// Whether their newest notes have still to be asked for.
    is_waiting: bool,
    /// The request in progress. Holds whether it is for the newest notes.
    asked: Option<(Asked, bool)>,
    older: Older,
    /// When their newest notes were last asked for, as a Unix time.
    from: u64,
    /// Whether any relay has failed since.
    has_failed: bool,
    /// What was read before that: everything from this Unix time back to there.
    before: Option<(u64, Older)>,
}

impl Group {
    fn new(people: &[PersonKey]) -> Self {
        Self {
            people: people.to_vec(),
            is_waiting: false,
            asked: None,
            older: Older::default(),
            from: 0,
            has_failed: false,
            before: None,
        }
    }

    fn request(&self, until: u64) -> Request {
        Request {
            about: About::FromPeople(self.people.clone()),
            // A deletion is newer than what it deletes, so it is found first.
            kinds: vec![NOTE, DELETION],
            limit: PAGE,
            until: Some(until),
        }
    }

    /// Their newest notes are needed again.
    fn restart(&mut self) {
        // Only if every relay returned all of it.
        self.before = match self.older {
            Older::Unknown => None,
            _ if self.has_failed => None,
            older => Some((self.from, older)),
        };
        self.is_waiting = true;
        // Its answer would be about the wrong place.
        self.asked = None;
        self.older = Older::Unknown;
        self.has_failed = false;
    }

    fn finished(&mut self, asked: &Asked) {
        self.older = asked.older().unwrap_or_default();
        // Goes on from where it had got to before, rather than over all of it again.
        if let (Older::From(until), Some((from, older))) = (self.older, self.before)
            && until.saturating_add(OVERLAP) <= from
        {
            self.older = older;
            self.before = None;
        }
    }
}

/// Notes by the people the user follows. It lasts for one sign-in.
pub struct Feed {
    user: Option<PersonKey>,
    /// Everyone the user follows, without the user. `None` until that is known.
    people: Option<HashSet<PersonKey>>,
    groups: Vec<Group>,
    /// Newest first, each once.
    all: Vec<FeedNote>,
    ids: HashSet<String>,
    /// Each with who deleted it, as only its author can.
    deleted: HashSet<(PersonKey, String)>,
    next_number: NoteNumber,
    /// The request for the saved notes, until it is answered.
    saved: Option<RequestId>,
    /// Whether the user has opened it. Relays are not asked for it before then.
    is_open: bool,
    last_asked: Option<Instant>,
    pub checking: Checking,
    /// The last row in view.
    seen: usize,
    /// The rows in view.
    in_view: Range<usize>,
    pub tab: Tab,
    /// The note whose text was copied last.
    pub copied: Option<NoteNumber>,
    pub scroll: Scroll<RowKey>,
    /// Made when needed, and again after anything in it changes.
    rows: OnceCell<Vec<Row>>,
}

impl Default for Feed {
    fn default() -> Self {
        Self {
            user: None,
            people: None,
            groups: Vec::new(),
            all: Vec::new(),
            ids: HashSet::new(),
            deleted: HashSet::new(),
            next_number: FIRST_NUMBER,
            saved: None,
            is_open: false,
            last_asked: None,
            checking: Checking::new(NotesOf::Followed),
            seen: 0,
            in_view: 0..0,
            tab: Tab::default(),
            copied: None,
            scroll: Scroll::default(),
            rows: OnceCell::new(),
        }
    }
}

impl Feed {
    pub fn new(user: PersonKey) -> Self {
        Self {
            user: Some(user),
            ..Self::default()
        }
    }

    /// The user follows these people now. `None` if they have no follow list.
    pub fn follow(&mut self, people: Option<&HashSet<PersonKey>>, reader: Option<&Reader>) {
        let people = people.map(|people| {
            let mut people = people.clone();
            // Their own notes are elsewhere, even if they follow themselves.
            people.retain(|person| Some(*person) != self.user);
            people
        });
        if people == self.people {
            return;
        }
        let mut everyone: Vec<PersonKey> = people.iter().flatten().copied().collect();
        everyone.sort_unstable();
        self.groups = everyone
            .chunks(PEOPLE_PER_REQUEST)
            .map(Group::new)
            .collect();
        self.people = people;
        let Self { people, ids, .. } = self;
        let is_followed = |author: &PersonKey| people.as_ref().is_some_and(|p| p.contains(author));
        self.all.retain(|entry| {
            let is_followed = is_followed(&entry.author);
            if !is_followed {
                // It comes back if they are followed again.
                ids.remove(&entry.note.id);
            }
            is_followed
        });
        self.changed();
        if let Some(reader) = reader
            && self.people.is_some()
        {
            // Only those by people in the list are saved, so this waits until there is one.
            self.saved = reader.request_saved_feed();
        }
        // A check for the people before is of no use.
        self.checking.unfinished.clear();
        self.checking.start_in_parts(0);
        if self.is_open {
            self.refresh(reader);
        }
    }

    /// The user has opened the feed, which asks for new notes unless that was done just now.
    pub fn open(&mut self, reader: Option<&Reader>) {
        self.is_open = true;
        let is_recent = self
            .last_asked
            .is_some_and(|time| time.elapsed() < OPENED_EVERY);
        if !is_recent && !self.checking.is_running() {
            self.refresh(reader);
        }
    }

    pub fn is_open(&self) -> bool {
        self.is_open
    }

    /// The user's relays are others now, which may have notes that the ones before did not.
    pub fn relays_changed(&mut self, reader: Option<&Reader>) {
        for group in &mut self.groups {
            group.older = Older::Unknown;
        }
        self.refresh(reader);
    }

    /// Asks relays for the newest notes, if the feed has been opened.
    pub fn refresh(&mut self, reader: Option<&Reader>) {
        let Some(reader) = reader.filter(|_| self.is_open && !self.groups.is_empty()) else {
            return;
        };
        self.last_asked = Some(Instant::now());
        for group in &mut self.groups {
            group.restart();
        }
        self.checking.unfinished.clear();
        self.checking.start_in_parts(self.groups.len());
        self.ask(reader);
    }

    /// Takes in notes and deletions by the people the user follows, whichever request they are for.
    pub fn add<'a>(&mut self, events: impl IntoIterator<Item = &'a Event>) {
        let Some(people) = &self.people else { return };
        let before = self.all.len();
        let now = now();
        let mut is_deleted = false;
        for event in events {
            if !matches!(event.kind, NOTE | DELETION) {
                continue;
            }
            let author = PersonKey::from_hex(&event.author).filter(|a| people.contains(a));
            let Some(author) = author else { continue };
            if event.kind == DELETION {
                let named = event.tags.iter().filter_map(|tag| match &tag[..] {
                    [name, id, ..] if name == "e" => Some((author, id.to_ascii_lowercase())),
                    _ => None,
                });
                for named in named {
                    is_deleted |= self.deleted.insert(named);
                }
            // One dated in the future would stay at the top.
            } else if event.created_at <= now
                && !self.deleted.contains(&(author, event.id.clone()))
                && self.ids.insert(event.id.clone())
            {
                let note = Note::new(self.next_number, event);
                self.all.push(FeedNote { author, note });
                self.next_number += 1;
            }
        }
        let is_new = self.all.len() > before;
        if is_new {
            // Quick when most are in order already.
            self.all.sort_by(|a, b| a.note.order().cmp(&b.note.order()));
        }
        if is_deleted {
            let deleted = &self.deleted;
            self.all
                .retain(|entry| !deleted.contains(&(entry.author, entry.note.id.clone())));
        }
        if is_deleted || is_new {
            self.changed();
        }
    }

    /// These events have been deleted by their author.
    pub fn delete(&mut self, events: &[String]) {
        let before = self.all.len();
        self.all.retain(|entry| !events.contains(&entry.note.id));
        if self.all.len() < before {
            self.changed();
        }
    }

    /// One relay has finished with a request.
    pub fn answered(
        &mut self,
        request: RequestId,
        relay: RelayAddress,
        result: &Result<u64, RelayFailure>,
        oldest: Option<u64>,
    ) {
        self.checking.answered(request, relay, result);
        for group in &mut self.groups {
            if let Some((asked, _)) = &mut group.asked
                && asked.id == request
            {
                asked.answered(result.is_ok(), oldest);
                group.has_failed |= result.is_err();
            }
        }
    }

    /// Every relay has finished with a request. If that ends a check, and any relay answered,
    /// returns the time to save.
    pub fn finished(
        &mut self,
        request: RequestId,
        relays: &[RelayState],
        unavailable: Option<Unavailable>,
        reader: Option<&Reader>,
    ) -> Option<u64> {
        if self.saved == Some(request) {
            self.saved = None;
        }
        for group in &mut self.groups {
            if let Some((asked, _)) = group.asked.take_if(|(asked, _)| asked.id == request) {
                group.finished(&asked);
            }
        }
        if let Some(reader) = reader {
            self.ask(reader);
        }
        self.checking.finished(request, relays, unavailable)
    }

    /// These rows are in view now.
    pub fn seen(&mut self, rows: Range<usize>, reader: Option<&Reader>) {
        self.seen = rows.end.saturating_sub(1);
        self.in_view = rows;
        if let Some(reader) = reader {
            self.ask(reader);
        }
    }

    /// Sends the next requests, up to the limit: first for the newest notes, then for older ones
    /// if the user is near the end of what relays have returned.
    fn ask(&mut self, reader: &Reader) {
        let mut free = REQUESTS_AT_ONCE
            .saturating_sub(self.groups.iter().filter(|g| g.asked.is_some()).count());
        for group in &mut self.groups {
            if free == 0 {
                return;
            }
            if std::mem::take(&mut group.is_waiting) {
                group.from = now();
                let asked = Asked::new(reader, group.request(group.from));
                self.checking.sent(asked.as_ref().map(|asked| asked.id));
                group.asked = asked.map(|asked| (asked, true));
                free -= 1;
            }
        }
        // Until every group's newest notes are here, others may still come above.
        let is_newest = |group: &Group| matches!(group.asked, Some((_, true)));
        if free == 0 || self.groups.iter().any(is_newest) {
            return;
        }
        let rows = self.rows();
        let last = (self.seen + NEAR_END).min(rows.len().saturating_sub(1));
        let near_end = last + 1 >= rows.len();
        // The oldest that is or soon will be in view.
        let reached = rows[..rows.len().min(last + 1)]
            .iter()
            .rev()
            .find_map(|row| match row {
                Row::Note { index, .. } => Some(self.all[*index].note.created_at),
                Row::Day(_) => None,
            });
        // Those who have been read the least far back come first.
        let mut next: Vec<(u64, usize)> = self
            .groups
            .iter()
            .enumerate()
            .filter(|(_, group)| group.asked.is_none())
            .filter_map(|(index, group)| match group.older {
                Older::From(until) => Some((until, index)),
                _ => None,
            })
            .collect();
        next.sort_unstable_by(|a, b| b.cmp(a));
        let mut is_first = free == REQUESTS_AT_ONCE;
        for (until, index) in next.into_iter().take(free) {
            let is_passed = reached.is_some_and(|oldest| oldest <= until);
            // At the end, one group is enough to go on with.
            if is_passed || near_end && is_first {
                let group = &mut self.groups[index];
                let asked = Asked::new(reader, group.request(until));
                group.asked = asked.map(|asked| (asked, false));
            }
            is_first = false;
        }
    }

    /// Everyone whose name is needed in or near the view: who wrote, is mentioned or is answered.
    pub fn people_near(&self) -> Vec<PersonKey> {
        let rows = self.rows();
        let near = self.seen.saturating_sub(NEAR)..(self.seen + NEAR).min(rows.len());
        let mut seen = HashSet::new();
        rows.get(near)
            .unwrap_or_default()
            .iter()
            .filter_map(|row| match row {
                Row::Note { index, .. } => Some(&self.all[*index]),
                Row::Day(_) => None,
            })
            .flat_map(|entry| {
                let answered = match self.answers(entry) {
                    Some(Answers::Person(person)) => Some(person),
                    _ => None,
                };
                let named = entry.note.mentioned().chain(answered);
                std::iter::once(entry.author).chain(named)
            })
            .filter(|person| seen.insert(*person))
            .collect()
    }

    /// Who wrote the notes in view, or a few rows below.
    pub fn authors_in_view(&self) -> impl Iterator<Item = PersonKey> {
        let rows = in_view(self.rows(), Some(self.in_view.clone()));
        rows.iter().filter_map(|row| match row {
            Row::Note { index, .. } => Some(self.all[*index].author),
            Row::Day(_) => None,
        })
    }

    /// Who a note answers. `None` if it is not a reply.
    pub fn answers(&self, entry: &FeedNote) -> Option<Answers> {
        let reply = entry.note.read.reply.as_ref()?;
        let is_by_author = |id: &str| {
            self.ids.contains(id)
                && self
                    .all
                    .iter()
                    .any(|other| other.note.id == id && other.author == entry.author)
        };
        Some(match reply.answers(entry.author, is_by_author) {
            Some(person) if Some(person) == self.user => Answers::User,
            Some(person) => Answers::Person(person),
            None => Answers::Unknown,
        })
    }

    pub fn show(&mut self, tab: Tab, reader: Option<&Reader>) {
        if self.tab != tab {
            self.tab = tab;
            self.go_to_top();
        }
        if let Some(reader) = reader {
            self.ask(reader);
        }
    }

    fn go_to_top(&mut self) {
        self.seen = 0;
        self.in_view = 0..self.in_view.len();
        self.scroll.to_top();
        self.changed();
    }

    /// Whether there are neither notes nor replies, as far as is known.
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// Whether more notes may be on their way.
    pub fn is_looking(&self) -> bool {
        self.saved.is_some()
            || self
                .groups
                .iter()
                .any(|group| group.is_waiting || group.asked.is_some())
    }

    /// Whether the user follows someone other than themselves. False if that is not known.
    pub fn follows_anyone(&self) -> bool {
        !self.groups.is_empty()
    }

    /// Shows all of a long note.
    pub fn show_all(&mut self, number: NoteNumber) {
        if let Some(entry) = self.all.iter_mut().find(|e| e.note.number == number) {
            entry.note.show_all();
        }
    }

    /// The text to copy for a note. Remembers that it was copied.
    pub fn copy(&mut self, number: NoteNumber) -> Option<String> {
        let entry = self.all.iter().find(|e| e.note.number == number)?;
        self.copied = Some(number);
        Some(entry.note.original().to_owned())
    }

    /// Something in the rows has changed: a note, or the time zone.
    pub fn changed(&mut self) {
        self.rows.take();
    }

    pub fn note(&self, index: usize) -> &FeedNote {
        &self.all[index]
    }

    /// The open tab, newest first.
    pub fn rows(&self) -> &[Row] {
        self.rows.get_or_init(|| {
            let shown = self.all.iter().enumerate();
            let shown = shown.filter(|(_, entry)| entry.note.tab() == self.tab);
            let zone = TimeZone::system();
            by_day(
                shown.map(|(index, entry)| (index, entry.note.created_at)),
                &zone,
            )
        })
    }

    pub fn key(&self, row: Row) -> RowKey {
        match row {
            Row::Day(day) => RowKey::Day(day),
            Row::Note { index, .. } => RowKey::Note(self.all[index].note.number),
        }
    }
}

/// Groups notes, given as their index and Unix time, by day in `zone`.
fn by_day(notes: impl Iterator<Item = (usize, u64)>, zone: &TimeZone) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut previous: Option<Date> = None;
    for (index, time) in notes {
        // `None` for times outside the calendar, which have no heading.
        let date = zoned(time, zone).map(|time| time.date());
        if let Some(date) = date.filter(|date| previous != Some(*date)) {
            if let Some(Row::Note { last, .. }) = rows.last_mut() {
                *last = true;
            }
            rows.push(Row::Day(date));
            previous = Some(date);
        }
        rows.push(Row::Note { index, last: false });
    }
    if let Some(Row::Note { last, .. }) = rows.last_mut() {
        *last = true;
    }
    rows
}

fn now() -> u64 {
    u64::try_from(Timestamp::now().as_second()).unwrap_or_default()
}

#[cfg(test)]
pub mod tests;
