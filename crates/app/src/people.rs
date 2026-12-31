//! What Nodyn knows about people: their profiles, and the latest note of the one whose profile
//! is open.

use std::collections::{HashMap, HashSet};

use cosmic::iced::core::image::Handle;
use jiff::Timestamp;
use nodyn_core::profile::{PersonKey, Profile, note_text};
use nodyn_core::reader::{About, Event, Reader, Request, RequestId};

mod listing;

#[cfg(test)]
pub use listing::PICTURES_AFTER;
pub use listing::{Filter, Listing, in_view};

const PROFILE: u16 = 0;
const NOTE: u16 = 1;
const DELETION: u16 = 5;

/// The most people to ask about in one request. Relays limit how many events they return.
const PEOPLE_PER_REQUEST: u16 = 100;
/// The most requests for profiles at once. Relays limit how many they accept, and refuse others.
const REQUESTS_AT_ONCE: usize = 4;
/// More than one, in case the newest have been deleted.
const LATEST_NOTES: u16 = 10;
const LATEST_DELETIONS: u16 = 100;

/// A part of the window that shows people.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Place {
    /// Those named in the user's notes.
    Notes,
    /// Those who wrote the notes in view in the feed, or are named in them.
    Feed,
    /// The Following panel beside the notes.
    SidePanel,
    /// The full list of people.
    List,
    /// Everyone who follows the user, in view or not, because they are in order of name. The
    /// others come first.
    Followers,
}

/// Profiles for the people on screen. It lasts for one sign-in.
#[derive(Default)]
pub struct People {
    profiles: HashMap<PersonKey, Known>,
    /// Other people's pictures. The reader says which to keep.
    pictures: HashMap<PersonKey, Handle>,
    /// Who is on screen, to ask about again after a refresh.
    on_screen: HashMap<Place, Vec<PersonKey>>,
    /// Who not to ask about again until a refresh.
    asked: HashSet<PersonKey>,
    /// Those of them that no relay could say anything about. They are asked about again when
    /// they next come on screen, but not while they stay there, or that would never stop.
    failed: HashSet<PersonKey>,
    /// Those of them still to be asked about, in order.
    waiting: Vec<PersonKey>,
    /// Requests for profiles that some relay has still to answer.
    requests: HashMap<RequestId, Asked>,
    latest: Option<LatestNote>,
}

/// The newest profile found for someone.
struct Known {
    event: String,
    created_at: u64,
    profile: Profile,
    /// The name, NIP-05 identifier and description in lower case, for searching.
    text: String,
}

struct Asked {
    people: Vec<PersonKey>,
    /// Whether any relay has answered.
    answered: bool,
}

impl People {
    /// What this person says about themselves, if that has been found.
    pub fn profile(&self, person: PersonKey) -> Option<&Profile> {
        self.profiles.get(&person).map(|known| &known.profile)
    }

    /// This person's picture, if the reader has sent one. Never the user's own.
    pub fn picture(&self, person: PersonKey) -> Option<&Handle> {
        self.pictures.get(&person)
    }

    /// Keeps one picture for all of these people, or takes theirs away.
    pub fn set_picture(&mut self, people: Vec<PersonKey>, picture: Option<&Handle>) {
        for person in people {
            match picture {
                Some(picture) => self.pictures.insert(person, picture.clone()),
                None => self.pictures.remove(&person),
            };
        }
    }

    /// Whether their name, NIP-05 identifier or description has `query` in it, which must be in
    /// lower case.
    pub fn matches(&self, person: PersonKey, query: &str) -> bool {
        self.profiles
            .get(&person)
            .is_some_and(|known| known.text.contains(query))
    }

    /// Whether profiles are still being looked for.
    pub fn is_looking(&self) -> bool {
        !self.requests.is_empty() || !self.waiting.is_empty()
    }

    /// Tells it who one place shows now. Asks for the profiles of those it has not asked about
    /// yet.
    pub fn show(&mut self, reader: Option<&Reader>, place: Place, people: Vec<PersonKey>) {
        let before = self.on_screen.remove(&place).unwrap_or_default();
        if !self.failed.is_empty() {
            let before: HashSet<PersonKey> = before.into_iter().collect();
            for person in people.iter().filter(|person| !before.contains(person)) {
                self.retry(*person);
            }
        }
        self.on_screen.insert(place, people);
        self.ask(reader);
    }

    /// Starts showing one person's profile and looks for their latest note.
    pub fn open(&mut self, reader: Option<&Reader>, person: PersonKey) {
        let mut latest = LatestNote::new(person);
        if let Some(reader) = reader {
            latest.ask(reader);
        }
        self.latest = Some(latest);
        self.retry(person);
        self.ask(reader);
    }

    fn retry(&mut self, person: PersonKey) {
        if self.failed.remove(&person) {
            self.asked.remove(&person);
        }
    }

    /// Forgets the open profile's latest note. Late answers about it are then ignored.
    pub fn close(&mut self) {
        self.latest = None;
    }

    /// The latest note of the person whose profile is open.
    pub fn latest(&self) -> Latest<'_> {
        self.latest
            .as_ref()
            .map_or(Latest::Looking, LatestNote::get)
    }

    /// Asks again about everyone on screen and all followers, apart from those still being asked about.
    pub fn refresh(&mut self, reader: &Reader) {
        self.asked = self
            .requests
            .values()
            .flat_map(|asked| asked.people.iter().copied())
            .collect();
        self.failed.clear();
        self.waiting.clear();
        self.ask(Some(reader));
        if let Some(latest) = &mut self.latest {
            latest.ask(reader);
        }
    }

    /// Everyone on screen, and whoever's profile is open.
    fn everyone_on_screen(&self) -> impl Iterator<Item = PersonKey> {
        let open = self.latest.as_ref().map(|latest| latest.person);
        let places = self.on_screen.iter();
        places
            .filter(|(place, _)| **place != Place::Followers)
            .flat_map(|(_, people)| people)
            .copied()
            .chain(open)
    }

    /// The same, then all followers.
    fn everyone_needed(&self) -> impl Iterator<Item = PersonKey> {
        let followers = self.on_screen.get(&Place::Followers);
        self.everyone_on_screen()
            .chain(followers.into_iter().flatten().copied())
    }

    fn ask(&mut self, reader: Option<&Reader>) {
        let Some(reader) = reader else { return };
        let new: Vec<PersonKey> = self
            .everyone_needed()
            .filter(|person| !self.asked.contains(person))
            .collect();
        for person in new {
            // The same person can be on screen twice.
            if self.asked.insert(person) {
                self.waiting.push(person);
            }
        }
        self.send(reader);
    }

    /// Sends the next requests, up to the limit.
    fn send(&mut self, reader: &Reader) {
        let is_free = |requests: &HashMap<_, _>| requests.len() < REQUESTS_AT_ONCE;
        if self.waiting.is_empty() || !is_free(&self.requests) {
            return;
        }
        // Whoever has gone off screen meanwhile can wait longer.
        let on_screen: HashSet<PersonKey> = self.everyone_on_screen().collect();
        self.waiting
            .sort_by_key(|person| !on_screen.contains(person));
        while is_free(&self.requests) && !self.waiting.is_empty() {
            let count = self.waiting.len().min(PEOPLE_PER_REQUEST.into());
            let people: Vec<PersonKey> = self.waiting.drain(..count).collect();
            let request = reader.request(Request {
                about: About::FromPeople(people.clone()),
                kinds: vec![PROFILE],
                limit: PEOPLE_PER_REQUEST,
                until: None,
            });
            // `None` means reading has stopped, so there is nothing to wait for.
            if let Some(request) = request {
                let asked = Asked {
                    people,
                    answered: false,
                };
                self.requests.insert(request, asked);
            }
        }
    }

    /// Takes in an event from any request. Everyone's profile is of use, whoever asked for it.
    pub fn add(&mut self, request: RequestId, event: &Event) {
        if event.kind == PROFILE {
            self.add_profile(event);
        } else if let Some(latest) = &mut self.latest {
            latest.add(request, event);
        }
    }

    fn add_profile(&mut self, event: &Event) {
        let Some(person) = PersonKey::from_hex(&event.author) else {
            return;
        };
        // For two made in the same second, the lowest ID is the newest (NIP-01).
        let is_newer = self.profiles.get(&person).is_none_or(|known| {
            event.created_at > known.created_at
                || event.created_at == known.created_at && event.id < known.event
        });
        if is_newer {
            let profile = Profile::parse(&event.content);
            // On lines of their own, so that a search never matches across two of them.
            let text = [profile.name(), profile.nip05(), profile.about()];
            let text: Vec<&str> = text.into_iter().flatten().collect();
            let known = Known {
                event: event.id.clone(),
                created_at: event.created_at,
                text: text.join("\n").to_lowercase(),
                profile,
            };
            self.profiles.insert(person, known);
        }
    }

    /// Stops showing events that their author has deleted.
    pub fn delete(&mut self, events: &[String]) {
        self.profiles
            .retain(|_, known| !events.contains(&known.event));
        if let Some(latest) = &mut self.latest {
            latest.deleted.extend(events.iter().cloned());
        }
    }

    /// One relay has answered a request, or failed to.
    pub fn answered(&mut self, request: RequestId, succeeded: bool) {
        if let Some(asked) = self.requests.get_mut(&request) {
            asked.answered |= succeeded;
        } else if let Some(latest) = &mut self.latest {
            latest.answered(request, succeeded);
        }
    }

    /// Every relay has finished with a request.
    pub fn finished(&mut self, request: RequestId, reader: Option<&Reader>) {
        if let Some(asked) = self.requests.remove(&request) {
            if !asked.answered {
                self.failed.extend(asked.people);
            }
            if let Some(reader) = reader {
                self.send(reader);
            }
        } else if let Some(latest) = &mut self.latest {
            latest.finished(request);
        }
    }
}

/// What to show as someone's latest note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Latest<'a> {
    /// Relays have still to answer.
    Looking,
    Note {
        text: &'a str,
        /// Unix time in seconds, as claimed by the author.
        created_at: u64,
    },
    /// Relays answered, but none has a note by them.
    None,
    /// No relay answered.
    Unreachable,
}

/// One person's newest notes. Kept in memory only.
struct LatestNote {
    person: PersonKey,
    notes: Search,
    deletions: Search,
    found: Vec<Note>,
    /// IDs of events that they have deleted.
    deleted: HashSet<String>,
}

struct Note {
    id: String,
    created_at: u64,
    /// Cleaned up for showing.
    text: String,
}

/// How far one request has got.
#[derive(Default)]
struct Search {
    /// `None` until it can be asked.
    request: Option<RequestId>,
    /// Whether any relay has answered.
    answered: bool,
    finished: bool,
}

impl Search {
    fn start(reader: &Reader, request: Request) -> Self {
        let request = reader.request(request);
        Self {
            request,
            answered: false,
            // `None` means reading has stopped, so no answer will come.
            finished: request.is_none(),
        }
    }

    fn is(&self, request: RequestId) -> bool {
        self.request == Some(request)
    }
}

impl LatestNote {
    fn new(person: PersonKey) -> Self {
        Self {
            person,
            notes: Search::default(),
            deletions: Search::default(),
            found: Vec::new(),
            deleted: HashSet::new(),
        }
    }

    /// Looks for notes, keeping any already found.
    fn ask(&mut self, reader: &Reader) {
        let now = u64::try_from(Timestamp::now().as_second()).unwrap_or_default();
        let [notes, deletions] = self.requests(now);
        self.notes = Search::start(reader, notes);
        self.deletions = Search::start(reader, deletions);
    }

    /// What to ask for at the Unix time `now`: notes, then deletions.
    fn requests(&self, now: u64) -> [Request; 2] {
        let from_them = |kind, limit, until| Request {
            about: About::FromPeople(vec![self.person]),
            kinds: vec![kind],
            limit,
            until,
        };
        [
            // Without a limit on the time, a note dated in the future would always be the
            // latest.
            from_them(NOTE, LATEST_NOTES, Some(now)),
            from_them(DELETION, LATEST_DELETIONS, None),
        ]
    }

    fn add(&mut self, request: RequestId, event: &Event) {
        if self.deletions.is(request) && event.kind == DELETION {
            // Only the author's own deletions were asked for, and they can only name their own
            // events, so nobody else's note can be hidden by them.
            let named = event.tags.iter().filter_map(|tag| match &tag[..] {
                [name, id, ..] if name == "e" => Some(id.to_ascii_lowercase()),
                _ => None,
            });
            self.deleted.extend(named);
        } else if self.notes.is(request) && event.kind == NOTE {
            let text = note_text(&event.content);
            if !text.is_empty() && !self.found.iter().any(|note| note.id == event.id) {
                self.found.push(Note {
                    id: event.id.clone(),
                    created_at: event.created_at,
                    text,
                });
            }
        }
    }

    fn answered(&mut self, request: RequestId, succeeded: bool) {
        for search in [&mut self.notes, &mut self.deletions] {
            search.answered |= succeeded && search.is(request);
        }
    }

    fn finished(&mut self, request: RequestId) {
        for search in [&mut self.notes, &mut self.deletions] {
            search.finished |= search.is(request);
        }
    }

    fn get(&self) -> Latest<'_> {
        // Waits to hear what has been deleted, so a deleted note does not flash up.
        let checked = self.deletions.answered || self.deletions.finished;
        let newest = self
            .found
            .iter()
            .filter(|note| !self.deleted.contains(&note.id))
            .max_by_key(|note| note.created_at);
        match newest {
            Some(note) if checked => Latest::Note {
                text: &note.text,
                created_at: note.created_at,
            },
            _ if !self.notes.finished || !checked => Latest::Looking,
            _ if self.notes.answered => Latest::None,
            _ => Latest::Unreachable,
        }
    }
}

#[cfg(test)]
pub mod tests;
