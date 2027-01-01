//! The relays the user chose for signing in with a QR code.
//!
//! Nodyn and the signer meet on these relays, and [`crate::reader`] looks on them for the
//! user's own relay list. Nothing else is read from them. A pasted `bunker://` link brings
//! its own relays instead.
//!
//! They are saved in cosmic-config (`~/.config/cosmic/io.threenine.Nodyn/`) and outlive a
//! sign-out. They are not secret.

use cosmic_config::{Config, CosmicConfigEntry};
use nostr::prelude::{RelayUrl, Url};
use serde::{Deserialize, Serialize};

use crate::signer::looks_like_private_key;

/// The most relays to offer. Symudol refuses a link with more.
pub const MAX_RELAYS: usize = 8;

/// Suggested the first time, for the user to keep or replace. Never used until they do.
const SUGGESTED: [&str; 2] = ["wss://relay.threenine.services", "wss://relay.nostr.build"];

/// Why a relay was not added. Messages are shown to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RelayError {
    /// The input looked like a private key.
    #[error("That looks like a private key. Nodyn never takes your private key.")]
    PrivateKey,
    /// The input was not a usable relay address.
    #[error("That is not a relay address. It should look like wss://relay.example.com.")]
    Invalid,
    /// The address was not `wss://`.
    #[error("Sign-in relays must use a secure address that starts with wss://.")]
    NotSecure,
    /// The relay is in the list already.
    #[error("That relay is already in the list.")]
    Duplicate,
    /// The list is full.
    #[error("You can use up to {MAX_RELAYS} sign-in relays. Remove one first.")]
    TooMany,
}

/// The relays offered to a signer, in the user's order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SignInRelays(Vec<RelayUrl>);

impl SignInRelays {
    /// The relays suggested to someone who has not chosen any.
    ///
    /// # Panics
    ///
    /// Never in practice: the suggested addresses are valid.
    #[must_use]
    pub fn suggested() -> Self {
        let mut relays = Self::default();
        for relay in SUGGESTED {
            relays.add(relay).expect("suggested relay is valid");
        }
        relays
    }

    /// Adds a relay the user typed. `wss://` may be left out.
    ///
    /// # Errors
    ///
    /// See [`RelayError`].
    pub fn add(&mut self, input: &str) -> Result<(), RelayError> {
        let relay = parse(input)?;
        if self.0.contains(&relay) {
            return Err(RelayError::Duplicate);
        }
        if self.0.len() >= MAX_RELAYS {
            return Err(RelayError::TooMany);
        }
        self.0.push(relay);
        Ok(())
    }

    /// Removes the relay at `index`, if there is one.
    pub fn remove(&mut self, index: usize) {
        if index < self.0.len() {
            self.0.remove(index);
        }
    }

    /// The relay addresses.
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(RelayUrl::as_str_without_trailing_slash)
    }

    /// True if there are no relays, so a signer could not answer.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn urls(&self) -> &[RelayUrl] {
        &self.0
    }

    /// The relays the user chose, or `None` if they have not chosen any yet.
    #[must_use]
    pub fn load() -> Option<Self> {
        Self::load_from(&config().ok()?)
    }

    /// Saves the user's choice.
    ///
    /// # Errors
    ///
    /// Returns an error if the settings cannot be written.
    pub fn save(&self) -> Result<(), cosmic_config::Error> {
        self.save_to(&config()?)
    }

    fn load_from(config: &Config) -> Option<Self> {
        let saved = Saved::get_entry(config).unwrap_or_else(|(_, saved)| saved);
        // The file can be edited by hand, so check it as if it were typed.
        let mut relays = Self::default();
        for relay in &saved.sign_in_relays {
            let _ = relays.add(relay);
        }
        (!relays.is_empty()).then_some(relays)
    }

    fn save_to(&self, config: &Config) -> Result<(), cosmic_config::Error> {
        let sign_in_relays = self.iter().map(str::to_owned).collect();
        Saved { sign_in_relays }.write_entry(config)
    }
}

/// The setting as it is saved.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    cosmic_config::cosmic_config_derive::CosmicConfigEntry,
)]
#[version = 1]
struct Saved {
    sign_in_relays: Vec<String>,
}

fn config() -> Result<Config, cosmic_config::Error> {
    Config::new(crate::APP_ID, Saved::VERSION)
}

pub(crate) fn parse(input: &str) -> Result<RelayUrl, RelayError> {
    let input = input.trim();
    let address = input.split_once("://").map_or(input, |(_, rest)| rest);
    if looks_like_private_key(address.trim_end_matches('/')) {
        return Err(RelayError::PrivateKey);
    }
    let full = if input.contains("://") {
        input.to_owned()
    } else {
        format!("wss://{input}")
    };
    let url = Url::parse(&full).map_err(|_| RelayError::Invalid)?;
    match url.scheme() {
        "wss" => {}
        "ws" => return Err(RelayError::NotSecure),
        _ => return Err(RelayError::Invalid),
    }
    // A single word is a typing mistake, not a relay both devices can reach. A password
    // must not end up in a settings file.
    let reachable = url.host_str().is_some_and(|host| host.contains(['.', ':']));
    if !reachable || !url.username().is_empty() || url.password().is_some() {
        return Err(RelayError::Invalid);
    }
    RelayUrl::parse(&full).map_err(|_| RelayError::Invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(relays: &SignInRelays) -> Vec<&str> {
        relays.iter().collect()
    }

    #[test]
    fn adds_a_relay_with_or_without_the_scheme() {
        let mut relays = SignInRelays::default();
        relays.add("  relay.one.example ").unwrap();
        relays.add("wss://relay.two.example/path").unwrap();
        assert_eq!(
            list(&relays),
            ["wss://relay.one.example", "wss://relay.two.example/path"]
        );
        for again in ["relay.one.example", "WSS://Relay.One.Example/"] {
            assert_eq!(relays.add(again), Err(RelayError::Duplicate), "{again}");
        }
    }

    #[test]
    fn refuses_what_is_not_a_secure_relay() {
        let mut relays = SignInRelays::default();
        for (input, error) in [
            ("", RelayError::Invalid),
            ("relay", RelayError::Invalid),
            ("two words.example", RelayError::Invalid),
            ("https://relay.example", RelayError::Invalid),
            (
                "bunker://abc?relay=wss://relay.example",
                RelayError::Invalid,
            ),
            ("wss://user:password@relay.example", RelayError::Invalid),
            ("ws://relay.example", RelayError::NotSecure),
        ] {
            assert_eq!(relays.add(input), Err(error), "{input}");
        }
        assert!(relays.is_empty());
    }

    #[test]
    fn refuses_private_keys() {
        let mut relays = SignInRelays::default();
        let nsec = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
        let hex = "6b911fd37cdf5c81d4c0adb1ab7fa822ed253ab0ad9aa18d77257c88b29b718e";
        for input in [nsec, hex, &format!("wss://{nsec}/")] {
            assert_eq!(relays.add(input), Err(RelayError::PrivateKey), "{input}");
        }
        assert!(relays.is_empty());
    }

    #[test]
    fn keeps_to_the_limit_signers_accept() {
        let mut relays = SignInRelays::default();
        for n in 0..MAX_RELAYS {
            relays.add(&format!("relay{n}.example")).unwrap();
        }
        assert_eq!(relays.add("extra.example"), Err(RelayError::TooMany));
        relays.remove(0);
        relays.remove(100);
        assert_eq!(relays.add("extra.example"), Ok(()));
        assert_eq!(relays.iter().count(), MAX_RELAYS);
    }

    #[test]
    fn saves_and_loads_the_choice() {
        let folder = tempfile::tempdir().unwrap();
        let config =
            Config::with_custom_path(crate::APP_ID, Saved::VERSION, folder.path().into()).unwrap();
        assert_eq!(SignInRelays::load_from(&config), None);

        let mut relays = SignInRelays::suggested();
        relays.add("relay.example").unwrap();
        relays.save_to(&config).unwrap();
        assert_eq!(SignInRelays::load_from(&config), Some(relays));

        // Edited by hand: keep what is usable.
        let edited = Saved {
            sign_in_relays: vec!["ws://old.example".into(), "wss://ok.example".into()],
        };
        edited.write_entry(&config).unwrap();
        let loaded = SignInRelays::load_from(&config).unwrap();
        assert_eq!(list(&loaded), ["wss://ok.example"]);
        Saved::default().write_entry(&config).unwrap();
        assert_eq!(SignInRelays::load_from(&config), None);
    }
}
