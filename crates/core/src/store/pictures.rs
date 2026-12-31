//! Small copies of other people's pictures, by address, up to a limit.
//!
//! In a file of their own beside the events, because they can all be downloaded again and the user
//! can turn them off.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nostr::prelude::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};

use super::remove_database;
use crate::picture::{Address, Picture};

pub(super) const FILE_NAME: &str = "pictures.sqlite3";
const VERSION: i64 = 1;
const TABLES: &str = "
    CREATE TABLE pictures (
        address TEXT PRIMARY KEY, checked INTEGER NOT NULL, shown INTEGER NOT NULL,
        png BLOB NOT NULL
    ) STRICT;
    CREATE INDEX by_shown ON pictures (shown);
    PRAGMA user_version = 1;";

/// The most to keep, in bytes. About 2,600 pictures.
const MOST_BYTES: u64 = 64 * 1024 * 1024;
/// How long until the same address is worth another look.
const FRESH: Duration = Duration::from_hours(7 * 24);
/// When a picture was last shown is only noted this often, so that scrolling does not write to the
/// disk each time.
const SHOWN_EVERY: Duration = Duration::from_hours(1);

/// A picture that was saved.
#[derive(Debug, Clone)]
pub(crate) struct SavedCopy {
    pub picture: Picture,
    /// Whether it has been so long that there may be another one at the address by now.
    pub is_old: bool,
}

/// The saved pictures.
///
/// Nothing here fails: if the file cannot be used, they are kept in memory instead, up to the same
/// limit, so that no host is contacted more often for it.
#[derive(Debug)]
pub(crate) struct Pictures {
    /// `None` only if not even one in memory could be made.
    file: Option<Connection>,
    /// How much the pictures take.
    bytes: u64,
    /// The most they may.
    pub(super) most: u64,
}

impl Pictures {
    /// Opens the file in an account's folder, or makes one. `None` keeps them in memory.
    pub async fn open(folder: Option<&Path>) -> Self {
        let file = folder.map(|folder| folder.join(FILE_NAME));
        let opened = tokio::task::spawn_blocking(move || open_or_replace(file)).await;
        let (file, bytes) = opened.ok().flatten().unzip();
        Self {
            file,
            bytes: bytes.unwrap_or_default(),
            most: MOST_BYTES,
        }
    }

    /// Deletes the file in an account's folder. Drop what [`Self::open`] returned first.
    pub async fn remove(folder: Option<&Path>) {
        let Some(file) = folder.map(|folder| folder.join(FILE_NAME)) else {
            return;
        };
        let removed = tokio::task::spawn_blocking(move || remove_database(&file)).await;
        if let Err(error) = removed.unwrap_or_else(|error| Err(io::Error::other(error))) {
            eprintln!("nodyn: could not delete the saved pictures: {error}");
        }
    }

    /// The saved pictures from these addresses, which are about to be shown.
    pub async fn find(&mut self, addresses: Vec<Address>) -> HashMap<Address, SavedCopy> {
        if addresses.is_empty() {
            return HashMap::new();
        }
        self.with(|file| find(file, addresses, now()))
            .await
            .unwrap_or_default()
    }

    /// Saves a picture that has just been downloaded, and removes others if there is no room. Those
    /// not shown for longest go first.
    pub async fn save(&mut self, address: Address, picture: Picture) {
        let (bytes, most) = (self.bytes, self.most);
        let saved = self
            .with(move |file| {
                let Some(png) = picture.to_png() else {
                    return Ok(bytes);
                };
                save(file, &address, &png, bytes, most, now())
            })
            .await;
        if let Some(bytes) = saved {
            self.bytes = bytes;
        }
    }

    /// Runs this on the file. After a failure, such as a full disk, pictures are kept in memory.
    async fn with<T: Send + 'static>(
        &mut self,
        run: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Option<T> {
        let mut file = self.file.take()?;
        let done = tokio::task::spawn_blocking(move || {
            let result = run(&mut file);
            (file, result)
        });
        match done.await {
            Ok((file, Ok(result))) => {
                self.file = Some(file);
                Some(result)
            }
            Ok((file, Err(error))) => {
                eprintln!("nodyn: pictures will not be saved this time: {error}");
                drop(file);
                (self.file, self.bytes) = (in_memory(), 0);
                None
            }
            Err(error) => {
                eprintln!("nodyn: pictures will not be saved this time: {error}");
                (self.file, self.bytes) = (in_memory(), 0);
                None
            }
        }
    }
}

fn open_or_replace(file: Option<PathBuf>) -> Option<(Connection, u64)> {
    if let Some(file) = file {
        let opened = open(&file).or_else(|error| {
            // They can all be downloaded again.
            eprintln!("nodyn: the saved pictures are unreadable: {error}");
            remove_database(&file)?;
            open(&file).map_err(io::Error::other)
        });
        match opened {
            Ok(opened) => return Some(opened),
            Err(error) => eprintln!("nodyn: pictures will not be saved this time: {error}"),
        }
    }
    Some((in_memory()?, 0))
}

fn in_memory() -> Option<Connection> {
    let file = Connection::open_in_memory().ok()?;
    file.execute_batch(TABLES).ok()?;
    Some(file)
}

/// Returns how much the pictures in it take, too.
fn open(path: &Path) -> rusqlite::Result<(Connection, u64)> {
    let file = Connection::open(path)?;
    // Many can arrive at once. Without this, each would wait for the disk.
    file.pragma_update(None, "journal_mode", "WAL")?;
    file.pragma_update(None, "synchronous", "NORMAL")?;
    let version: i64 = file.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version == 0 {
        file.execute_batch(&format!("BEGIN; {TABLES} COMMIT;"))?;
    } else if version != VERSION {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let bytes: i64 = file.query_row(
        "SELECT coalesce(sum(length(png)), 0) FROM pictures",
        [],
        |row| row.get(0),
    )?;
    Ok((file, u64::try_from(bytes).unwrap_or_default()))
}

fn find(
    file: &mut Connection,
    addresses: Vec<Address>,
    now: i64,
) -> rusqlite::Result<HashMap<Address, SavedCopy>> {
    let mut found = HashMap::new();
    let mut unshown = Vec::new();
    {
        let mut select =
            file.prepare_cached("SELECT png, checked, shown FROM pictures WHERE address = ?1")?;
        for address in addresses {
            let row = select.query_row([address.as_str()], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get(1)?, row.get(2)?))
            });
            let Some((png, checked, shown)) = row.optional()? else {
                continue;
            };
            // Damaged ones are downloaded again.
            let Some(picture) = Picture::from_png(&png, Picture::SMALL) else {
                continue;
            };
            if is_past(shown, SHOWN_EVERY, now) {
                unshown.push(address.clone());
            }
            let is_old = is_past(checked, FRESH, now);
            found.insert(address, SavedCopy { picture, is_old });
        }
    }
    if !unshown.is_empty() {
        let transaction = file.transaction()?;
        for address in &unshown {
            transaction.execute(
                "UPDATE pictures SET shown = ?1 WHERE address = ?2",
                params![now, address.as_str()],
            )?;
        }
        transaction.commit()?;
    }
    Ok(found)
}

/// Returns how much the pictures take after it.
fn save(
    file: &mut Connection,
    address: &Address,
    png: &[u8],
    mut bytes: u64,
    most: u64,
    now: i64,
) -> rusqlite::Result<u64> {
    let transaction = file.transaction()?;
    bytes -= remove(&transaction, address.as_str())?.min(bytes);
    transaction.execute(
        "INSERT INTO pictures VALUES (?1, ?2, ?2, ?3)",
        params![address.as_str(), now, png],
    )?;
    bytes += png.len() as u64;
    while bytes > most {
        let oldest = "SELECT address FROM pictures WHERE address != ?1 ORDER BY shown LIMIT 1";
        let oldest: Option<String> = transaction
            .query_row(oldest, [address.as_str()], |row| row.get(0))
            .optional()?;
        let Some(oldest) = oldest else { break };
        bytes -= remove(&transaction, &oldest)?.min(bytes);
    }
    transaction.commit()?;
    Ok(bytes)
}

/// Returns how much it took.
fn remove(file: &Connection, address: &str) -> rusqlite::Result<u64> {
    let length: Option<i64> = file
        .query_row(
            "DELETE FROM pictures WHERE address = ?1 RETURNING length(png)",
            [address],
            |row| row.get(0),
        )
        .optional()?;
    Ok(length
        .and_then(|length| u64::try_from(length).ok())
        .unwrap_or_default())
}

/// Whether `time` was at least this long ago. A time in the future means the clock was wrong.
fn is_past(time: i64, ago: Duration, now: i64) -> bool {
    let ago = i64::try_from(ago.as_secs()).unwrap_or(i64::MAX);
    time > now || now - time >= ago
}

fn now() -> i64 {
    i64::try_from(Timestamp::now().as_secs()).unwrap_or(i64::MAX)
}
