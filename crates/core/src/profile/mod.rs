//! Who a person is: their public key, what they say about themselves, and an avatar drawn
//! from their key.
//!
//! Anyone can publish a profile saying anything. Nothing here is checked, so a name or NIP-05
//! identifier must never be shown as proof of who someone is.

use std::fmt;

use nostr::prelude::{PublicKey, ToBech32};
use serde_json::{Map, Value};

use crate::account::shorten_npub;

mod avatar;
#[cfg(test)]
mod tests;
mod text;

pub use avatar::{Avatar, DotSize};
pub use text::note_text;
pub(crate) use text::{shorten as shorten_text, whole_text};

/// A person's public key: 32 bytes. Not checked to be one that somebody holds.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PersonKey([u8; 32]);

impl PersonKey {
    /// Parses 64 hex digits. `None` if `hex` is anything else.
    #[must_use]
    pub fn from_hex(hex: &str) -> Option<Self> {
        // The library ignores anything after the first 64.
        if hex.len() != 64 {
            return None;
        }
        let key = PublicKey::from_hex(hex).ok()?;
        Some(Self(*key.as_bytes()))
    }

    /// The key as 64 lowercase hex digits.
    #[must_use]
    pub fn to_hex(&self) -> String {
        self.to_nostr().to_hex()
    }

    /// The whole `npub`.
    #[must_use]
    pub fn npub(&self) -> String {
        match self.to_nostr().to_bech32() {
            Ok(npub) => npub,
            Err(never) => match never {},
        }
    }

    /// The `npub` as shown in small spaces, shortened with [`shorten_npub`].
    #[must_use]
    pub fn short_npub(&self) -> String {
        shorten_npub(&self.npub())
    }

    /// The same key always gives the same avatar, on every computer.
    #[must_use]
    pub fn avatar(&self) -> Avatar {
        Avatar::new(&self.0)
    }

    // Not `From` impls, which would put the `nostr` type in the public API.
    pub(crate) fn from_nostr(key: PublicKey) -> Self {
        Self(*key.as_bytes())
    }

    pub(crate) fn to_nostr(self) -> PublicKey {
        PublicKey::from_byte_array(self.0)
    }
}

impl fmt::Debug for PersonKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.npub())
    }
}

/// What someone says about themselves (kind 0), cleaned up for showing.
///
/// Their picture, banner and website are left out, so no view can load one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Profile {
    display_name: Option<String>,
    name: Option<String>,
    nip05: Option<String>,
    about: Option<String>,
}

impl Profile {
    /// Reads the content of a kind 0 event. Each field is read on its own, so a mistake in one
    /// does not lose the rest. Anything unreadable is left out.
    #[must_use]
    pub fn parse(content: &str) -> Self {
        let fields: Map<String, Value> = serde_json::from_str(content).unwrap_or_default();
        let field = |name: &str| fields.get(name).and_then(Value::as_str);
        Self {
            display_name: field("display_name").and_then(text::name),
            name: field("name").and_then(text::name),
            nip05: field("nip05").and_then(text::nip05),
            about: field("about").and_then(text::description),
        }
    }

    /// The name they chose, on one line. `None` if there is nothing to see in it.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        self.display_name.as_deref().or(self.name.as_deref())
    }

    /// Their NIP-05 identifier, on one line. Never checked against its domain.
    #[must_use]
    pub fn nip05(&self) -> Option<&str> {
        self.nip05.as_deref()
    }

    /// How they describe themselves. Can have several lines.
    #[must_use]
    pub fn about(&self) -> Option<&str> {
        self.about.as_deref()
    }
}
