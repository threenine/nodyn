//! Reading from the user's own relays.
//!
//! [`read`] looks for the signed-in user's relay list (NIP-65, kind 10002) on the relays
//! they signed in with, connects to exactly the relays in it, and fetches what the app
//! asks for through a [`Reader`]. There are no default relays: without a list, nothing is
//! read and [`Update::Unavailable`] says why.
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

mod client;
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

/// Why nothing can be read.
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum About {
    /// Events the user wrote, from their write relays.
    FromUser,
    /// Events that tag the user, from their read relays.
    MentioningUser,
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

/// Tells the updates for one request from those for another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(u64);

/// Asks for events. Clones share one set of connections.
#[derive(Debug, Clone)]
pub struct Reader {
    requests: UnboundedSender<(RequestId, Request)>,
    next: Arc<AtomicU64>,
}

impl Reader {
    fn new(requests: UnboundedSender<(RequestId, Request)>) -> Self {
        Self {
            requests,
            next: Arc::default(),
        }
    }

    /// Asks for events. They arrive as [`Update`]s with the returned ID, once the relay
    /// list has been found.
    ///
    /// `None` if reading has stopped or is [`Unavailable`].
    #[must_use = "the ID is needed to recognise the results"]
    pub fn request(&self, request: Request) -> Option<RequestId> {
        let id = RequestId(self.next.fetch_add(1, Ordering::Relaxed));
        self.requests.send((id, request)).ok().map(|()| id)
    }
}

/// What the reader reports.
#[derive(Debug, Clone)]
pub enum Update {
    /// Always first. Requests made now wait for the relay list.
    Started(Reader),
    /// Nothing can be read. This is the last update.
    Unavailable(Unavailable),
    /// The user's relays, in the order they are listed.
    Relays(Vec<RelayState>),
    /// One of those relays changed.
    Relay(RelayState),
    /// A new event. Sent once per request, however many relays return it.
    Event {
        request: RequestId,
        event: Box<Event>,
    },
    /// One relay has finished with a request. Holds how many events it returned.
    Answered {
        request: RequestId,
        relay: RelayAddress,
        result: Result<u64, RelayFailure>,
    },
    /// Every relay has finished with a request. If the user has no relay with the role
    /// it needs, this comes without any [`Answered`](Self::Answered).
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
/// stops everything and closes every connection.
pub fn read(settings: ReaderSettings) -> impl Stream<Item = Update> + Send + 'static {
    client::read(settings, client::Timeouts::default())
}
