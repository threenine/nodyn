//! Shared logic for the Nodyn applet and app.
//!
//! This crate holds no UI code. It owns the NIP-46 remote signer, the keyring
//! session store, the relay reader, the event store, profiles, notes, follow
//! lists and the shared account state, behind Nodyn's own types so the fast-moving `nostr-sdk` and `nostr-connect` APIs stay out
//! of the UI crates.
//!
//! Nodyn never receives, stores, generates or logs the user's private key. Every
//! signature, encryption and decryption goes to a remote signer over NIP-46.
//!
//! The `signer` feature enables [`signer`], [`sign_in_relays`] and [`session`], and the
//! `reader` feature enables [`reader`], [`store`], [`profile`], [`picture`],
//! [`other_pictures`], [`notes`] and [`follows`]. The applet leaves both off: it only reads [`account::AccountState`].

pub mod account;
#[cfg(feature = "reader")]
pub mod follows;
#[cfg(feature = "reader")]
pub mod notes;
#[cfg(feature = "reader")]
pub mod other_pictures;
#[cfg(feature = "reader")]
pub mod picture;
#[cfg(feature = "reader")]
pub mod profile;
#[cfg(feature = "reader")]
pub mod reader;
#[cfg(feature = "signer")]
pub mod session;
#[cfg(feature = "signer")]
pub mod sign_in_relays;
#[cfg(feature = "signer")]
pub mod signer;
#[cfg(feature = "reader")]
pub mod store;

/// Application ID of the full desktop app. Also used as the shared cosmic-config ID.
pub const APP_ID: &str = "io.threenine.Nodyn";

/// Application ID of the panel applet.
pub const APPLET_ID: &str = "io.threenine.Nodyn.Applet";

/// Display name.
pub const NAME: &str = "Nodyn";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applet_id_is_namespaced_under_app_id() {
        assert!(APPLET_ID.starts_with(APP_ID));
        assert_ne!(APPLET_ID, APP_ID);
    }
}
