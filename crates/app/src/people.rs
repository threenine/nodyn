//! What Nodyn knows about people: their profiles, and the latest note of the one whose profile
//! is open.

use std::collections::{HashMap, HashSet};

use jiff::Timestamp;
use nodyn_core::profile::{PersonKey, Profile, note_text};
use nodyn_core::reader::{About, Event, Reader, Request, RequestId};

const PROFILE: u16 = 0;
const NOTE: u16 = 1;
const DELETION: u16 = 5;

/// The most people to ask about in one request. Relays limit how many events they return.
const PEOPLE_PER_REQUEST: u16 = 100;
/// More than one, in case the newest have been deleted.
const LATEST_NOTES: u16 = 10;
const LATEST_DELETIONS: u16 = 100;

/// Profiles for the people on screen. It lasts for one sign-in.
#[derive(Default)]
pub struct People {
    profiles: HashMap<PersonKey, Known>,
    /// Who is on screen, to ask about again after a refresh.
    on_screen: Vec<PersonKey>,
    /// Who not to ask about again until a refresh.
    asked: HashSet<PersonKey>,
    /// Requests for profiles that some relay has still to answer.
    requests: HashMap<RequestId, Asked>,
    latest: Option<LatestNote>,
}

/// The newest profile found for someone.
struct Known {
    event: String,
    created_at: u64,
    profile: Profile,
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

    /// Tells it who is on screen now. Asks for the profiles of those it has not asked about yet.
    // Lists of people call this (threenine/workspace#187 to #189).
    #[allow(dead_code)]
    pub fn show(&mut self, reader: Option<&Reader>, people: Vec<PersonKey>) {
        self.on_screen = people;
        self.ask(reader);
    }

    /// Starts showing one person's profile and looks for their latest note.
    pub fn open(&mut self, reader: Option<&Reader>, person: PersonKey) {
        let mut latest = LatestNote::new(person);
        if let Some(reader) = reader {
            latest.ask(reader);
        }
        self.latest = Some(latest);
        self.ask(reader);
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

    /// Asks again about everyone on screen, apart from those still being asked about.
    pub fn refresh(&mut self, reader: &Reader) {
        self.asked = self
            .requests
            .values()
            .flat_map(|asked| asked.people.iter().copied())
            .collect();
        self.ask(Some(reader));
        if let Some(latest) = &mut self.latest {
            latest.ask(reader);
        }
    }

    fn ask(&mut self, reader: Option<&Reader>) {
        let Some(reader) = reader else { return };
        let open = self.latest.as_ref().map(|latest| latest.person);
        let mut new = Vec::new();
        for person in self.on_screen.iter().copied().chain(open) {
            if self.asked.insert(person) {
                new.push(person);
            }
        }
        for people in new.chunks(PEOPLE_PER_REQUEST.into()) {
            let request = reader.request(Request {
                about: About::FromPeople(people.to_vec()),
                kinds: vec![PROFILE],
                limit: PEOPLE_PER_REQUEST,
                until: None,
            });
            // `None` means reading has stopped, so there is nothing to wait for.
            if let Some(request) = request {
                let asked = Asked {
                    people: people.to_vec(),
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
            let known = Known {
                event: event.id.clone(),
                created_at: event.created_at,
                profile: Profile::parse(&event.content),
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
    pub fn finished(&mut self, request: RequestId) {
        if let Some(asked) = self.requests.remove(&request) {
            if !asked.answered {
                // Nobody could say, so ask the next time they are shown.
                for person in &asked.people {
                    self.asked.remove(person);
                }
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
