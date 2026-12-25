//! Who the user follows.

use std::collections::HashSet;

use nodyn_core::follows;
use nodyn_core::profile::PersonKey;
use nodyn_core::reader::{Event, RequestId, Unavailable};

use crate::people::Listing;

const FOLLOW_LIST: u16 = 3;

/// The user's newest follow list. It lasts for one sign-in.
#[derive(Default)]
pub struct Follows {
    user: Option<PersonKey>,
    newest: Option<Newest>,
    /// The same people as in the list.
    people: HashSet<PersonKey>,
    looking: Looking,
    pub listing: Listing,
}

struct Newest {
    event: String,
    created_at: u64,
}

/// How far looking for the list has got.
#[derive(Default)]
struct Looking {
    /// `None` until relays can be asked.
    request: Option<RequestId>,
    finished: bool,
    /// Whether any relay has answered.
    answered: bool,
    /// Whether any relay could not be reached.
    failed: bool,
}

/// Why there is nobody to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nobody {
    /// Relays have still to answer.
    Looking,
    /// There is a list, with nobody in it.
    Empty,
    /// Relays answered, but none has a list.
    NoList,
    /// No relay answered.
    Unreachable,
    /// There is no relay to ask.
    NoRelays,
}

impl Follows {
    pub fn new(user: PersonKey) -> Self {
        Self {
            user: Some(user),
            ..Self::default()
        }
    }

    /// The user's relays are being asked for the list. `None` means reading has stopped, so no
    /// answer will come.
    pub fn asked(&mut self, request: Option<RequestId>) {
        self.looking = Looking {
            request,
            finished: request.is_none(),
            ..Looking::default()
        };
    }

    /// Takes in the user's follow lists, and keeps the newest. True if who is listed may have
    /// changed.
    pub fn add<'a>(&mut self, events: impl IntoIterator<Item = &'a Event>) -> bool {
        let Some(user) = self.user else { return false };
        let mut changed = false;
        for event in events {
            if event.kind != FOLLOW_LIST || PersonKey::from_hex(&event.author) != Some(user) {
                continue;
            }
            // For two made in the same second, the lowest ID is the newest (NIP-01).
            let is_newer = self.newest.as_ref().is_none_or(|newest| {
                event.created_at > newest.created_at
                    || event.created_at == newest.created_at && event.id < newest.event
            });
            if is_newer {
                self.newest = Some(Newest {
                    event: event.id.clone(),
                    created_at: event.created_at,
                });
                let people = follows::read(event);
                self.people = people.iter().copied().collect();
                self.listing.set(people);
                changed = true;
            }
        }
        changed
    }

    /// Stops showing the list if the user has deleted it. True if so.
    pub fn delete(&mut self, events: &[String]) -> bool {
        let is_deleted = self
            .newest
            .take_if(|newest| events.contains(&newest.event))
            .is_some();
        if is_deleted {
            self.people.clear();
            self.listing.set(Vec::new());
        }
        is_deleted
    }

    /// Everyone the user follows. `None` until their list is found.
    pub fn people(&self) -> Option<&HashSet<PersonKey>> {
        self.newest.as_ref().map(|_| &self.people)
    }

    /// Whether the user follows someone. `None` if that is not known.
    pub fn includes(&self, person: PersonKey) -> Option<bool> {
        self.people().map(|people| people.contains(&person))
    }

    /// One relay has answered a request, or failed to.
    pub fn answered(&mut self, request: RequestId, succeeded: bool) {
        if self.looking.request == Some(request) {
            self.looking.answered |= succeeded;
            self.looking.failed |= !succeeded;
        }
    }

    /// Every relay has finished with a request.
    pub fn finished(&mut self, request: RequestId) {
        self.looking.finished |= self.looking.request == Some(request);
    }

    /// Nothing can be read from relays.
    pub fn unavailable(&mut self, reason: Unavailable) {
        self.looking.failed |= reason == Unavailable::SignInRelaysUnreachable;
    }

    /// Why nobody is listed. `None` if somebody is.
    pub fn nobody(&self) -> Option<Nobody> {
        if !self.listing.everyone().is_empty() {
            return None;
        }
        Some(match &self.looking {
            _ if self.newest.is_some() => Nobody::Empty,
            looking if !looking.finished => Nobody::Looking,
            looking if looking.answered => Nobody::NoList,
            looking if looking.failed => Nobody::Unreachable,
            _ => Nobody::NoRelays,
        })
    }
}

#[cfg(test)]
pub mod tests;
