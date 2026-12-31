//! The local store of events, so Nodyn opens quickly and can be read offline.
//!
//! Each account has one `SQLite` database, in a folder named after its public key inside
//! [`Accounts`]. The reader does all the saving and reading, through `Database`. The app only
//! says where the folders are and when to delete them.
//!
//! A second database there says who follows the user, but not what else is in their lists. A small
//! copy of the user's own picture is there too, and a third database with other people's.
//!
//! Only public information is stored: never a bunker link, a client key or any other secret.
//!
//! `nostr-sqlite` stays behind the types here, because its API changes between versions.

use std::fs;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, OwnedMutexGuard};
use tokio::time::timeout;

mod database;
mod followers;
mod picture;
mod pictures;
#[cfg(test)]
mod tests;

pub(crate) use database::{Database, Saved};
pub(crate) use followers::{FollowList, Followers, Known, Searched};
pub(crate) use picture::SavedPicture;
pub(crate) use pictures::Pictures;

/// How long to wait for the reader to close its database before giving up on deleting it.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

/// Whose notes something is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NotesOf {
    /// The signed-in user.
    User,
    /// The people they follow.
    Followed,
}

/// The folder that holds one folder per account.
///
/// Clones share a lock, so an account is never deleted while its database is open. Create
/// one per process and clone it.
#[derive(Debug, Clone)]
pub struct Accounts {
    /// `None` if the user has no data folder. Events are then kept in memory only.
    folder: Option<PathBuf>,
    open: Arc<Mutex<()>>,
}

/// Why saved events could not be deleted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RemoveError {
    #[error("The saved events are still in use.")]
    InUse,
    #[error("The saved events in {folder} could not be deleted: {reason}")]
    Io { folder: String, reason: String },
}

impl Accounts {
    /// The folder in the user's data folder, usually
    /// `~/.local/share/io.threenine.Nodyn/accounts`.
    #[must_use]
    pub fn in_data_folder() -> Self {
        Self::new(dirs::data_dir().map(|data| data.join(crate::APP_ID).join("accounts")))
    }

    /// Uses this folder instead. For tests.
    #[must_use]
    pub fn at(folder: impl Into<PathBuf>) -> Self {
        Self::new(Some(folder.into()))
    }

    fn new(folder: Option<PathBuf>) -> Self {
        Self {
            folder,
            open: Arc::default(),
        }
    }

    /// Keeps everything in memory.
    #[cfg(test)]
    pub(crate) fn none() -> Self {
        Self::new(None)
    }

    /// Deletes the saved events of every account except `keep`, a hex public key.
    ///
    /// Waits for an open database to close, so stop the reader first.
    ///
    /// # Errors
    ///
    /// If a database stays open, or a folder cannot be deleted. The others are still deleted.
    pub async fn remove_all_except(&self, keep: Option<&str>) -> Result<(), RemoveError> {
        let _closed = timeout(CLOSE_TIMEOUT, self.lock())
            .await
            .map_err(|_| RemoveError::InUse)?;
        let Some(folder) = self.folder.clone() else {
            return Ok(());
        };
        let keep = keep.map(str::to_owned);
        let shown = folder.display().to_string();
        tokio::task::spawn_blocking(move || remove_folders(&folder, keep.as_deref()))
            .await
            .unwrap_or_else(|error| Err(io::Error::other(error)))
            .map_err(|error| RemoveError::Io {
                folder: shown,
                reason: error.to_string(),
            })
    }

    /// Held for as long as a database is open.
    async fn lock(&self) -> OwnedMutexGuard<()> {
        self.open.clone().lock_owned().await
    }
}

// The folder identifies it. The lock is only shared state.
impl PartialEq for Accounts {
    fn eq(&self, other: &Self) -> bool {
        self.folder == other.folder
    }
}

impl Eq for Accounts {}

impl Hash for Accounts {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.folder.hash(state);
    }
}

/// Deletes an `SQLite` file, and those it keeps beside it. Close it first: deleting an open one
/// can damage its replacement.
fn remove_database(file: &Path) -> io::Result<()> {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut path = file.as_os_str().to_owned();
        path.push(suffix);
        match fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// Deletes account folders, leaving anything Nodyn did not create. Carries on after a
/// failure and returns the first one.
fn remove_folders(folder: &Path, keep: Option<&str>) -> io::Result<()> {
    let entries = match fs::read_dir(folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    let mut result = Ok(());
    for entry in entries {
        let removed = entry.and_then(|entry| {
            let name = entry.file_name();
            let is_account = name.to_str().is_some_and(|name| {
                name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())
            });
            if !is_account || name.to_str() == keep || !entry.file_type()?.is_dir() {
                return Ok(());
            }
            fs::remove_dir_all(entry.path())
        });
        result = result.and(removed);
    }
    result
}
