//! Who follows the user.

use std::cmp::Reverse;
use std::collections::HashSet;

use nodyn_core::profile::{PersonKey, Profile};
use nodyn_core::reader::{Follower, FollowerSearch, Reader, RequestId, Unavailable};

use crate::follows::Follows;
use crate::people::{Listing, People};

/// Everyone found to follow the user. It lasts for one sign-in.
#[derive(Default)]
pub struct Followers {
    all: HashSet<PersonKey>,
    /// The search in progress.
    request: Option<RequestId>,
    /// How far the latest search has got. `None` if there was no relay to search.
    search: Option<FollowerSearch>,
    /// Whether any search has been over.
    searched: bool,
    unavailable: Option<Unavailable>,
    /// They stay in the order they were found while the user may be looking, so that nobody moves
    /// away from under the pointer. [`arrange`](Self::arrange) puts them in order.
    pub listing: Listing,
    /// Whether that would change anything.
    is_untidy: bool,
    /// Whether the pointer is over a list of followers.
    pub is_pointed_at: bool,
}

/// How complete the list is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Relays have still to answer.
    Looking,
    /// This many of the user's read relays, out of so many, returned everything asked for.
    Checked { checked: usize, relays: usize },
    /// None of them did.
    Unreachable,
    /// The user has relays, but none to read from.
    NoReadRelays,
    /// The user's relays are not known.
    NoRelays,
}

impl Followers {
    /// Starts a search, unless there is one in progress.
    pub fn ask(&mut self, reader: &Reader) {
        if self.request.is_none() {
            self.request = reader.find_followers();
            // `None` means reading has stopped, so no answer will come.
            self.searched |= self.request.is_none();
            self.search = None;
        }
    }

    /// Takes in people who follow the user, or no longer do.
    pub fn add(&mut self, people: &[Follower]) {
        let mut new = Vec::new();
        let mut changed = false;
        for Follower { person, follows } in people {
            if *follows && self.all.insert(*person) {
                new.push(*person);
                changed = true;
            } else if !follows {
                changed |= self.all.remove(person);
            }
        }
        // Someone who left and came back may still be listed.
        if !new.is_empty() {
            let listed: HashSet<PersonKey> = self.listing.everyone().iter().copied().collect();
            new.retain(|person| !listed.contains(person));
            self.listing.append(new);
        }
        self.is_untidy |= changed;
    }

    pub fn progress(&mut self, request: RequestId, search: FollowerSearch) {
        if self.request == Some(request) {
            self.search = Some(search);
        }
    }

    /// Every relay has finished with a request. True if it was the search.
    pub fn finished(&mut self, request: RequestId) -> bool {
        let is_it = self.request.take_if(|id| *id == request).is_some();
        self.searched |= is_it;
        is_it
    }

    /// Nothing can be read from relays.
    pub fn unavailable(&mut self, reason: Option<Unavailable>) {
        self.unavailable = reason;
    }

    pub fn all(&self) -> &HashSet<PersonKey> {
        &self.all
    }

    /// Whether the user has more followers than Nodyn looks for.
    pub fn is_limited(&self) -> bool {
        self.search.is_some_and(|search| search.limited)
    }

    pub fn status(&self) -> Status {
        if self.request.is_some() || !self.searched {
            return Status::Looking;
        }
        match self.search {
            None if self.unavailable == Some(Unavailable::SignInRelaysUnreachable) => {
                Status::Unreachable
            }
            None => Status::NoRelays,
            Some(FollowerSearch { relays: 0, .. }) => Status::NoReadRelays,
            Some(FollowerSearch { checked: 0, .. }) => Status::Unreachable,
            Some(FollowerSearch {
                checked, relays, ..
            }) => Status::Checked { checked, relays },
        }
    }

    /// A name, or who the user follows, has changed, so the order may too.
    pub fn untidy(&mut self) {
        self.is_untidy = true;
    }

    /// Puts everyone in order if nobody would notice: the lists are at the top, and the pointer
    /// is elsewhere.
    pub fn arrange_unseen(&mut self, follows: &Follows, people: &People) {
        if !self.is_pointed_at && self.listing.is_at_top() {
            self.arrange(follows, people);
        }
    }

    /// Lists everyone in order: people the user follows, then the rest, each by name. Those
    /// without a name come after the others.
    pub fn arrange(&mut self, follows: &Follows, people: &People) {
        if !std::mem::take(&mut self.is_untidy) {
            return;
        }
        let mut everyone: Vec<PersonKey> = self.all.iter().copied().collect();
        everyone.sort_by_cached_key(|person| {
            let name = people.profile(*person).and_then(Profile::name);
            (
                Reverse(follows.includes(*person) == Some(true)),
                name.is_none(),
                name.map(str::to_lowercase),
                *person,
            )
        });
        self.listing.set(everyone);
    }
}

#[cfg(test)]
pub mod tests;
