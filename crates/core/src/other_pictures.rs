//! Whether to show other people's profile pictures.
//!
//! Showing one tells its host the user's network address, so the user can turn them off. The choice
//! is saved in cosmic-config (`~/.config/cosmic/io.threenine.Nodyn/`) and outlives a sign-out. The
//! app gives it to the [reader](crate::reader), which is what keeps to it.

use std::path::Path;

use cosmic_config::{Config, ConfigGet, ConfigSet, Error};

/// The same as for the sign-in relays, which are in the same folder.
const VERSION: u64 = 1;
const KEY: &str = "show_other_pictures";

/// The saved choice.
#[derive(Debug)]
pub struct OtherPictures {
    /// `None` if there is nowhere to save it.
    config: Option<Config>,
}

impl OtherPictures {
    /// The choice in the user's settings.
    #[must_use]
    pub fn in_settings() -> Self {
        Self {
            config: Config::new(crate::APP_ID, VERSION).ok(),
        }
    }

    /// Uses this folder instead. For tests.
    #[must_use]
    pub fn at(folder: &Path) -> Self {
        Self {
            config: Config::with_custom_path(crate::APP_ID, VERSION, folder.into()).ok(),
        }
    }

    /// Whether to show them. They are shown unless the user has turned them off. If the settings
    /// cannot be read, the user may have, so then they are not.
    #[must_use]
    pub fn are_shown(&self) -> bool {
        let Some(config) = &self.config else {
            return false;
        };
        match config.get(KEY) {
            Ok(shown) => shown,
            Err(Error::NotFound | Error::NoConfigDirectory) => true,
            Err(_) => false,
        }
    }

    /// Saves the user's choice.
    ///
    /// # Errors
    ///
    /// Returns an error if the settings cannot be written.
    pub fn save(&self, shown: bool) -> Result<(), Error> {
        let config = self.config.as_ref().ok_or(Error::NoConfigDirectory)?;
        config.set(KEY, shown)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn they_are_shown_until_the_user_says_not_to() {
        let folder = tempfile::tempdir().unwrap();
        let open = || OtherPictures::at(folder.path());
        assert!(open().are_shown());
        for shown in [false, true, false] {
            open().save(shown).unwrap();
            assert_eq!(open().are_shown(), shown);
        }
    }

    #[test]
    fn a_choice_that_cannot_be_read_counts_as_no() {
        let folder = tempfile::tempdir().unwrap();
        let setting = OtherPictures::at(folder.path());
        setting.save(true).unwrap();
        let file = setting.config.as_ref().unwrap().user_path().unwrap();
        for content in [&b"perhaps"[..], b"", b"\xff\xfe"] {
            fs::write(file.join(KEY), content).unwrap();
            assert!(!setting.are_shown(), "{content:?}");
        }
        let nowhere = OtherPictures { config: None };
        assert!(!nowhere.are_shown());
        assert!(nowhere.save(true).is_err());
    }
}
