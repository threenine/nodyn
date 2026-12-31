//! Reading from the user's own relays.
//!
//! [`read`] looks for the signed-in user's relay list (NIP-65, kind 10002) on the relays
//! they signed in with, connects to exactly the relays in it, and fetches what the app
//! asks for through a [`Reader`]. There are no default relays: without a list, no relay is
//! read and [`Update::Unavailable`] says why.
//!
//! Each request is answered from the [`store`](crate::store) first, then from the relays,
//! and what they return is saved. The relay list is saved too, so later starts connect at
//! once and look for a newer list meanwhile.
//!
//! Pictures are the one thing that does not come from a relay. The user's own is downloaded from the
//! address in their newest profile, and saved: see [`picture`](crate::picture). Other people's are
//! too, but only once the app has asked for them with [`Reader::show_others_pictures`], and only for
//! the people it names with [`Reader::show_pictures_of`].
//!
//! It needs only the public key, so it works while the signer is offline. It never
//! publishes anything and never answers a relay's sign-in request (NIP-42).
//!
//! `nostr-sdk` stays behind the types here, because its API changes between versions.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures::Stream;
use nostr::prelude::{Event as NostrEvent, PublicKey, RelayUrl, Tag};
use tokio::sync::mpsc::UnboundedSender;

use crate::picture::{Network, Picture};
use crate::profile::PersonKey;
use crate::store::{Accounts, NotesOf};

mod client;
mod followers;
mod others;
mod picture;
mod recorder;
mod relay_list;
#[cfg(test)]
mod tests;

/// A relay's address, such as `wss://relay.example`, without a trailing slash.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelayAddress(RelayUrl);

impl RelayAddress {
    /// Parses a `wss://` or `ws://` address. `None` if it is not one.
    #[must_use]
    pub fn parse(address: &str) -> Option<Self> {
        RelayUrl::parse(address).ok().map(Self)
    }

    /// The address as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str_without_trailing_slash()
    }
}

impl fmt::Display for RelayAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for RelayAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What the user's relay list says a relay is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelayRole {
    /// Events about the user are found here.
    Read,
    /// The user's own events are found here.
    Write,
    /// Both of the above.
    Both,
}

impl RelayRole {
    /// True for [`Read`](Self::Read) and [`Both`](Self::Both).
    #[must_use]
    pub fn reads(self) -> bool {
        matches!(self, Self::Read | Self::Both)
    }

    /// True for [`Write`](Self::Write) and [`Both`](Self::Both).
    #[must_use]
    pub fn writes(self) -> bool {
        matches!(self, Self::Write | Self::Both)
    }

    /// The role of a relay listed once as `self` and once as `other`.
    fn and(self, other: Self) -> Self {
        if self == other { self } else { Self::Both }
    }
}

/// Whether a relay is connected. Dropped connections are retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Connection {
    Connecting,
    Connected,
    /// Not connected. Another attempt follows shortly.
    Disconnected,
}

/// One relay from the user's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayState {
    pub address: RelayAddress,
    pub role: RelayRole,
    pub connection: Connection,
    /// How many events it has returned, including ones other relays returned too.
    pub results: u64,
    /// Why its latest request failed. `None` if that succeeded.
    pub failure: Option<RelayFailure>,
}

/// Why one relay did not fully answer a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayFailure {
    /// It could not be connected to.
    Unreachable,
    /// The connection dropped before it finished answering.
    Disconnected,
    /// It stopped answering.
    TimedOut,
    /// It refused, for example because it wants the user to sign in (NIP-42). Holds the
    /// relay's own words, which are untrusted.
    Refused(String),
}

/// Why nothing can be read from relays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unavailable {
    /// The sign-in relays answered, but none has a relay list for the user. One may
    /// still exist elsewhere.
    NoRelayList,
    /// The user's newest relay list has no usable address in it.
    NoUsableRelays,
    /// No sign-in relay answered, so it is not known whether there is a list.
    SignInRelaysUnreachable,
}

/// A Nostr event. Its ID and signature have been checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Hex event ID.
    pub id: String,
    /// The author's public key, hex.
    pub author: String,
    /// Unix time in seconds, as claimed by the author.
    pub created_at: u64,
    pub kind: u16,
    pub tags: Vec<Vec<String>>,
    pub content: String,
    /// Hex signature.
    pub signature: String,
}

impl Event {
    // Not a `From` impl, which would put the `nostr` type in the public API.
    fn from_nostr(event: NostrEvent) -> Self {
        Self {
            id: event.id.to_hex(),
            author: event.pubkey.to_hex(),
            created_at: event.created_at.as_secs(),
            kind: event.kind.as_u16(),
            tags: event.tags.to_vec().into_iter().map(Tag::to_vec).collect(),
            content: event.content,
            signature: event.sig.to_string(),
        }
    }
}

/// Which events a [`Request`] is for. This decides which relays are asked.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum About {
    /// Events the user wrote, from their write relays.
    FromUser,
    /// Events that tag the user, from their read relays.
    MentioningUser,
    /// Events these people wrote, from every relay in the user's list, whatever its role.
    /// Their own relays are never contacted. With no people, there is nothing to find.
    FromPeople(Vec<PersonKey>),
}

/// One page of events to fetch.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Request {
    pub about: About,
    pub kinds: Vec<u16>,
    /// The most events each relay may return. A relay may return fewer than it has.
    pub limit: u16,
    /// Only events from this Unix time or earlier, for paging back.
    pub until: Option<u64>,
}

/// Whether someone follows the user, by their newest follow list found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Follower {
    pub person: PersonKey,
    pub follows: bool,
}

/// How far a search for followers has got.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FollowerSearch {
    /// How many relays to look on: the user's read relays.
    pub relays: usize,
    /// How many of those have returned everything asked for.
    pub checked: usize,
    /// Whether any has more followers than Nodyn looks for.
    pub limited: bool,
}

/// Tells the updates for one request from those for another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(u64);

/// Something the app asked for.
#[derive(Debug)]
enum Ask {
    /// Events from the store, then from relays.
    Events(Request),
    /// The user's own saved events of these kinds.
    Saved(Vec<u16>),
    /// The saved notes by the people the user follows.
    SavedFeed,
    /// Who follows the user.
    Followers,
    /// To try again whatever is not working.
    Reconnect,
    /// Pictures of these people, and nobody else.
    PicturesOf(Vec<PersonKey>),
    /// Whether to show other people's pictures.
    OthersPictures(bool),
    /// To save when notes were last looked for, as a Unix time.
    SaveChecked(NotesOf, u64),
}

/// Asks for events. Clones share one set of connections.
#[derive(Debug, Clone)]
pub struct Reader {
    requests: UnboundedSender<(RequestId, Ask)>,
    next: Arc<AtomicU64>,
}

impl Reader {
    fn new(requests: UnboundedSender<(RequestId, Ask)>) -> Self {
        Self {
            requests,
            next: Arc::default(),
        }
    }

    /// Asks for events. They arrive as [`Update`]s with the returned ID: saved ones at once,
    /// and the rest once the relay list has been found.
    ///
    /// `None` if reading has stopped.
    #[must_use = "the ID is needed to recognise the results"]
    pub fn request(&self, request: Request) -> Option<RequestId> {
        self.ask(Ask::Events(request))
    }

    /// Asks for all of the user's own saved events of these kinds, however many there are. No
    /// relay is asked, so [`Update::Saved`] and [`Update::Finished`] follow at once.
    ///
    /// `None` if reading has stopped.
    #[must_use = "the ID is needed to recognise the results"]
    pub fn request_saved(&self, kinds: Vec<u16>) -> Option<RequestId> {
        self.ask(Ask::Saved(kinds))
    }

    /// Asks for the saved notes by the people in the user's newest saved follow list. Only the
    /// newest are kept. No relay is asked, so [`Update::Saved`] and [`Update::Finished`] follow at
    /// once.
    ///
    /// `None` if reading has stopped.
    #[must_use = "the ID is needed to recognise the results"]
    pub fn request_saved_feed(&self) -> Option<RequestId> {
        self.ask(Ask::SavedFeed)
    }

    /// Looks for people who follow the user. [`Update::Followers`] comes at once, with those
    /// already known, and again as others are found. [`Update::FollowerSearch`] says how far it
    /// has got, and [`Update::Finished`] comes last. It can take minutes, so ask once at a time.
    ///
    /// `None` if reading has stopped.
    #[must_use = "the ID is needed to recognise the results"]
    pub fn find_followers(&self) -> Option<RequestId> {
        self.ask(Ask::Followers)
    }

    /// Connects again to every relay that has dropped or stopped answering, without waiting for
    /// the next automatic attempt. Looks for the relay list again if there is none to use, or if
    /// nobody answered the last time. Requests made after this wait for both. Tries again to
    /// download any picture too, if that failed.
    pub fn reconnect(&self) {
        // Fails only if reading has stopped.
        let _ = self.ask(Ask::Reconnect);
    }

    /// Turns other people's pictures on or off. They start off, and no host is contacted for one
    /// until this turns them on. Off takes them all back with [`Update::OthersPicture`], stops
    /// every download and deletes the saved ones.
    pub fn show_others_pictures(&self, shown: bool) {
        let _ = self.ask(Ask::OthersPictures(shown));
    }

    /// Asks for pictures of these people, who are in or near the view, and of nobody else.
    /// [`Update::OthersPicture`] follows for each that has one: at once if it is saved, or after
    /// it has been downloaded. The first ones go first. Leave out the user, whose picture is always
    /// sent.
    pub fn show_pictures_of(&self, people: Vec<PersonKey>) {
        let _ = self.ask(Ask::PicturesOf(people));
    }

    /// Saves when these notes were last looked for, as a Unix time. The next time reading
    /// starts, [`Update::LastChecked`] gives it back.
    pub fn save_checked(&self, of: NotesOf, time: u64) {
        let _ = self.ask(Ask::SaveChecked(of, time));
    }

    fn ask(&self, ask: Ask) -> Option<RequestId> {
        let id = RequestId(self.next.fetch_add(1, Ordering::Relaxed));
        self.requests.send((id, ask)).ok().map(|()| id)
    }
}

/// What the reader reports.
///
/// Each request gets [`Saved`](Self::Saved), then any number of [`Event`](Self::Event) and
/// [`Answered`](Self::Answered), then [`Finished`](Self::Finished).
#[derive(Debug, Clone)]
pub enum Update {
    /// Always first. Requests made now are answered from the store without waiting.
    Started(Reader),
    /// When these notes were last looked for before now, as a Unix time. Not sent if that is not
    /// known.
    LastChecked(NotesOf, u64),
    /// The user's own picture, or `None` if there is none to show any more. Sent without being
    /// asked for: first the saved one, then whenever it changes.
    Picture(Option<Picture>),
    /// Another person's picture, or `None` to show none any more. All of these people have the same
    /// one. Sent for those named with [`Reader::show_pictures_of`], and again when it changes. The
    /// picture of someone who has long been out of view is taken back, so keep each until then.
    OthersPicture {
        people: Vec<PersonKey>,
        picture: Option<Picture>,
    },
    /// Relays cannot be read. Requests are still answered from the store.
    Unavailable(Unavailable),
    /// The user's relays, in the order they are listed. Sent again if a newer list has
    /// different relays. Unfinished requests have then finished early, so ask again.
    Relays(Vec<RelayState>),
    /// One of those relays changed.
    Relay(RelayState),
    /// The saved events for a request, newest first. Always sent, even if there are none.
    Saved {
        request: RequestId,
        events: Vec<Event>,
    },
    /// An event from a relay that was not in [`Saved`](Self::Saved). Sent once per request,
    /// however many relays return it. Left out if it is deleted or a newer version is saved.
    Event {
        request: RequestId,
        event: Box<Event>,
    },
    /// Hex IDs of events their author has deleted. Stop showing them. They may be from any
    /// request.
    Deleted(Vec<String>),
    /// One relay has finished with a request.
    Answered {
        request: RequestId,
        relay: RelayAddress,
        /// How many events it returned, including ones already saved.
        result: Result<u64, RelayFailure>,
        /// The Unix time of the oldest event it returned. Page back from this rather than
        /// from the oldest event shown: saved events can be older than ones not fetched yet.
        oldest: Option<u64>,
    },
    /// People who follow the user, or no longer do. The first for a request has everyone known
    /// already, even if that is nobody. Later ones have only those who changed.
    Followers {
        request: RequestId,
        people: Vec<Follower>,
    },
    /// How far a search for followers has got. Not sent if there are no relays to read from.
    FollowerSearch {
        request: RequestId,
        search: FollowerSearch,
    },
    /// Every relay has finished with a request. If there is no relay to ask, this comes
    /// without any [`Answered`](Self::Answered).
    Finished(RequestId),
}

/// Whose events to read, and where to look for their relay list.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReaderSettings {
    /// Hex, checked by [`ReaderSettings::new`].
    public_key: String,
    sign_in_relays: Vec<RelayAddress>,
}

impl ReaderSettings {
    /// `None` if `public_key` is not a hex public key. Invalid addresses are skipped.
    #[must_use]
    pub fn new<'a>(
        public_key: &str,
        sign_in_relays: impl IntoIterator<Item = &'a str>,
    ) -> Option<Self> {
        let public_key = PublicKey::from_hex(public_key).ok()?.to_hex();
        let mut relays: Vec<RelayAddress> = Vec::new();
        for relay in sign_in_relays.into_iter().filter_map(RelayAddress::parse) {
            if !relays.contains(&relay) {
                relays.push(relay);
            }
        }
        Some(Self {
            public_key,
            sign_in_relays: relays,
        })
    }

    /// The user's public key, hex.
    #[must_use]
    pub fn public_key(&self) -> &str {
        &self.public_key
    }

    /// The relays the user signed in with. Used only to find their relay list.
    #[must_use]
    pub fn sign_in_relays(&self) -> &[RelayAddress] {
        &self.sign_in_relays
    }
}

/// Starts reading when first polled, on the current Tokio runtime. Dropping the stream
/// stops everything and closes every connection, then the user's database in `accounts`.
pub fn read(
    settings: ReaderSettings,
    accounts: Accounts,
) -> impl Stream<Item = Update> + Send + 'static {
    client::read(
        settings,
        accounts,
        client::Timeouts::default(),
        Network::default(),
    )
}
