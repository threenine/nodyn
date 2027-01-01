//! Where a NIP-46 session is kept between runs.
//!
//! A [`Session`] holds Nodyn's own NIP-46 client key and the bunker URI with its
//! one-time secret removed. It never holds the user's private key. It is stored as one
//! item in the system keyring (Secret Service, or the portal-backed file keyring in a
//! sandbox) and nowhere else.

use std::fmt;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::signer::SignInError;

pub use saving::Saving;

mod saving;

/// Keyring attributes that identify Nodyn's session item.
const ATTRIBUTES: [(&str, &str); 2] = [("application", crate::APP_ID), ("kind", "nip46-session")];

/// Label shown in keyring managers such as Seahorse.
const LABEL: &str = "Nodyn remote signer session";

/// A saved NIP-46 session.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    /// Hex secret key of Nodyn's NIP-46 client keypair (not the user's key).
    pub(crate) client_secret_key: String,
    /// `bunker://` URI for the remote signer, without the one-time secret.
    pub(crate) bunker_uri: String,
    /// The user's public key, hex.
    pub(crate) user_public_key: String,
    /// The relays the user signed in with, where their relay list is looked for. The signer may
    /// have moved to others since. `None` if saved by a version that did not move: then they are
    /// those in `bunker_uri`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sign_in_relays: Option<Vec<String>>,
}

impl Session {
    /// The signed-in user, so the app can show who that is even when the signer cannot be
    /// reached. `None` if the saved key is invalid.
    #[cfg(feature = "reader")]
    #[must_use]
    pub fn user(&self) -> Option<crate::profile::PersonKey> {
        crate::profile::PersonKey::from_hex(&self.user_public_key)
    }

    /// The signed-in user's public key, hex.
    #[must_use]
    pub fn public_key(&self) -> &str {
        &self.user_public_key
    }

    /// What the relay reader needs from this session: the user's public key and the
    /// sign-in relays, never those the signer moved to. The client key and the bunker URI stay
    /// here.
    ///
    /// `None` if the saved session is unreadable.
    #[cfg(feature = "reader")]
    #[must_use]
    pub fn reader_settings(&self) -> Option<crate::reader::ReaderSettings> {
        let relays = self.sign_in_relays()?;
        crate::reader::ReaderSettings::new(&self.user_public_key, relays.iter().map(String::as_str))
    }

    /// `None` if the bunker URI is unreadable.
    pub(crate) fn sign_in_relays(&self) -> Option<Vec<String>> {
        let uri = nostr::nips::nip46::NostrConnectUri::parse(&self.bunker_uri).ok()?;
        let in_uri = || uri.relays().iter().map(ToString::to_string).collect();
        Some(self.sign_in_relays.clone().unwrap_or_else(in_uri))
    }
}

// Never print the client key or the bunker URI, so a session cannot reach logs.
impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("client_secret_key", &"<redacted>")
            .field("bunker_uri", &"<redacted>")
            .field("user_public_key", &self.user_public_key)
            .field("sign_in_relays", &self.sign_in_relays)
            .finish()
    }
}

/// Saves, loads and deletes the session.
#[allow(async_fn_in_trait)]
pub trait SessionStore {
    /// Loads the saved session, if there is one.
    ///
    /// # Errors
    ///
    /// Returns an error if the store cannot be read or the item is unreadable.
    async fn load(&self) -> Result<Option<Session>, SignInError>;

    /// Saves the session, replacing any earlier one.
    ///
    /// # Errors
    ///
    /// Returns an error if the store cannot be written.
    async fn save(&self, session: &Session) -> Result<(), SignInError>;

    /// Deletes the saved session. Succeeds if there is none.
    ///
    /// # Errors
    ///
    /// Returns an error if the store cannot be written.
    async fn clear(&self) -> Result<(), SignInError>;
}

/// The system keyring.
#[derive(Debug, Clone, Copy, Default)]
pub struct KeyringStore;

impl KeyringStore {
    async fn keyring() -> Result<oo7::Keyring, SignInError> {
        oo7::Keyring::new().await.map_err(keyring_error)
    }
}

impl SessionStore for KeyringStore {
    async fn load(&self) -> Result<Option<Session>, SignInError> {
        let keyring = Self::keyring().await?;
        keyring.unlock().await.map_err(keyring_error)?;
        let items = keyring
            .search_items(&ATTRIBUTES)
            .await
            .map_err(keyring_error)?;
        let Some(item) = items.first() else {
            return Ok(None);
        };
        item.unlock().await.map_err(keyring_error)?;
        let secret = item.secret().await.map_err(keyring_error)?;
        serde_json::from_slice(secret.as_bytes())
            .map(Some)
            .map_err(|e| SignInError::CorruptSession(e.to_string()))
    }

    async fn save(&self, session: &Session) -> Result<(), SignInError> {
        let json =
            serde_json::to_vec(session).map_err(|e| SignInError::CorruptSession(e.to_string()))?;
        let keyring = Self::keyring().await?;
        keyring.unlock().await.map_err(keyring_error)?;
        keyring
            .create_item(LABEL, &ATTRIBUTES, json, true)
            .await
            .map_err(keyring_error)
    }

    async fn clear(&self) -> Result<(), SignInError> {
        let keyring = Self::keyring().await?;
        keyring.unlock().await.map_err(keyring_error)?;
        keyring.delete(&ATTRIBUTES).await.map_err(keyring_error)
    }
}

#[allow(clippy::needless_pass_by_value)]
fn keyring_error(error: oo7::Error) -> SignInError {
    SignInError::Keyring(error.to_string())
}

/// A store that keeps the session in memory only. For tests.
#[derive(Debug, Default)]
pub struct MemoryStore(Mutex<Option<Session>>);

impl SessionStore for MemoryStore {
    async fn load(&self) -> Result<Option<Session>, SignInError> {
        Ok(self.0.lock().await.clone())
    }

    async fn save(&self, session: &Session) -> Result<(), SignInError> {
        *self.0.lock().await = Some(session.clone());
        Ok(())
    }

    async fn clear(&self) -> Result<(), SignInError> {
        *self.0.lock().await = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Session {
        Session {
            client_secret_key: "6b911fd37cdf5c81d4c0adb1ab7fa822ed253ab0ad9aa18d77257c88b29b718e"
                .into(),
            bunker_uri: "bunker://79dff8f82963424e0bb02708a22e44b4980893e3a4be0fa3cb60a43b946764e3?relay=wss%3A%2F%2Frelay.example".into(),
            user_public_key: "82341f882b6eabcd2ba7f1ef90aad961cf074af15b9ef44a09f9d2a8fbfbe6a2"
                .into(),
            sign_in_relays: None,
        }
    }

    #[tokio::test]
    async fn memory_store_round_trip() {
        let store = MemoryStore::default();
        assert_eq!(store.load().await.unwrap(), None);
        store.save(&sample()).await.unwrap();
        assert_eq!(store.load().await.unwrap(), Some(sample()));
        store.clear().await.unwrap();
        assert_eq!(store.load().await.unwrap(), None);
    }

    #[test]
    fn debug_never_shows_secrets() {
        let printed = format!("{:?}", sample());
        assert!(!printed.contains("6b911fd3"));
        assert!(!printed.contains("bunker://"));
        assert!(printed.contains("<redacted>"));
    }

    #[cfg(feature = "reader")]
    #[test]
    fn reader_gets_only_the_public_key_and_sign_in_relays() {
        let settings = sample().reader_settings().unwrap();
        assert_eq!(settings.public_key(), sample().user_public_key);
        let relays: Vec<_> = settings
            .sign_in_relays()
            .iter()
            .map(crate::reader::RelayAddress::as_str)
            .collect();
        assert_eq!(relays, ["wss://relay.example"]);

        let printed = format!("{settings:?}");
        assert!(!printed.contains("6b911fd3"), "{printed}");
        assert!(!printed.contains("bunker"), "{printed}");
        assert!(!printed.contains("79dff8f8"), "{printed}");
    }

    #[test]
    fn a_session_saved_before_signers_could_move_still_loads() {
        let saved = serde_json::to_string(&sample()).unwrap();
        assert!(!saved.contains("sign_in_relays"), "{saved}");
        assert_eq!(serde_json::from_str::<Session>(&saved).unwrap(), sample());
        assert_eq!(sample().sign_in_relays().unwrap(), ["wss://relay.example"]);
    }

    #[cfg(feature = "reader")]
    #[test]
    fn the_reader_never_gets_the_relays_the_signer_moved_to() {
        let mut session = sample();
        session.sign_in_relays = Some(vec!["wss://first.example".into()]);
        let settings = session.reader_settings().unwrap();
        let relays = settings.sign_in_relays().iter();
        let relays: Vec<_> = relays.map(crate::reader::RelayAddress::as_str).collect();
        assert_eq!(relays, ["wss://first.example"]);
    }

    #[cfg(feature = "reader")]
    #[test]
    fn unreadable_session_has_no_reader_settings() {
        let mut session = sample();
        session.bunker_uri = "not a link".into();
        assert_eq!(session.reader_settings(), None);
    }

    #[cfg(feature = "reader")]
    #[test]
    fn user_from_saved_public_key() {
        assert_eq!(
            sample().user().unwrap().npub(),
            "npub1sg6plzptd64u62a878hep2kev88swjh3tw00gjsfl8f237lmu63q0uf63m"
        );
        let mut session = sample();
        session.user_public_key = "not a key".into();
        assert_eq!(session.user(), None);
    }
}
