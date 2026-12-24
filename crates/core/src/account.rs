//! Account state shared between the app and the applet.
//!
//! The app writes it after sign-in and sign-out; the applet watches it. It lives in
//! cosmic-config *state* (`~/.local/state/cosmic/io.threenine.Nodyn/`) and holds only
//! public information. Secrets never go here: they stay in the system keyring.

use cosmic_config::{Config, CosmicConfigEntry};
use serde::{Deserialize, Serialize};

/// Who is signed in, if anyone.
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
pub struct AccountState {
    /// The signed-in user's `npub`, or `None` when signed out.
    pub npub: Option<String>,
}

impl AccountState {
    /// The signed-in user's `npub`, shortened with [`shorten_npub`].
    #[must_use]
    pub fn short_npub(&self) -> Option<String> {
        self.npub.as_deref().map(shorten_npub)
    }
}

/// Opens the shared account state. Both the app and the applet use this ID.
///
/// # Errors
///
/// Returns an error if the state directory cannot be created.
pub fn state_config() -> Result<Config, cosmic_config::Error> {
    Config::new_state(crate::APP_ID, AccountState::VERSION)
}

/// Shortens an `npub` for small spaces such as the applet popup, for example
/// `npub1abcd…wxyz`.
#[must_use]
pub fn shorten_npub(npub: &str) -> String {
    const HEAD: usize = 9; // "npub1" plus four characters
    const TAIL: usize = 4;
    if !npub.is_ascii() || npub.len() <= HEAD + TAIL + 1 {
        return npub.to_string();
    }
    format!("{}…{}", &npub[..HEAD], &npub[npub.len() - TAIL..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_long_npub() {
        let state = AccountState {
            npub: Some("npub1sg6plzptd64u62a878hep2kev88swjh3tw00gjsfl8f237lmu63q0uf63m".into()),
        };
        assert_eq!(state.short_npub().as_deref(), Some("npub1sg6p…f63m"));
    }

    #[test]
    fn signed_out_has_no_npub() {
        assert_eq!(AccountState::default().short_npub(), None);
    }
}
