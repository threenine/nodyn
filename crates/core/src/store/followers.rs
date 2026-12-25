//! Who follows the user, as far as their relays have shown.
//!
//! Follow lists are large, and there is one for each follower. So only who made each list, when,
//! its ID and whether the user is in it are kept, in a file of their own beside the events.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::io;
use std::path::Path;

use nostr::prelude::{Event, PublicKey};
use rusqlite::{Connection, params};

use super::remove_database;
use crate::follows::includes;
use crate::profile::PersonKey;

pub(super) const FILE_NAME: &str = "followers.sqlite3";
const VERSION: i64 = 1;
const TABLES: &str = "
    CREATE TABLE people (
        person BLOB PRIMARY KEY, created_at INTEGER NOT NULL, event BLOB NOT NULL,
        follows INTEGER NOT NULL
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE relays (
        address TEXT PRIMARY KEY, searched INTEGER NOT NULL, full INTEGER NOT NULL,
        limited INTEGER NOT NULL
    ) STRICT, WITHOUT ROWID;
    PRAGMA user_version = 1;";

/// What matters in someone's follow list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FollowList {
    pub created_at: u64,
    pub event: [u8; 32],
    /// Whether the user is in it.
    pub follows: bool,
}

impl FollowList {
    pub fn read(event: &Event, user: &PublicKey) -> Self {
        Self {
            created_at: event.created_at.as_secs(),
            event: event.id.to_bytes(),
            follows: includes(event, user),
        }
    }

    /// The lowest is the newest: the latest, or the lowest ID if two have the same time (NIP-01).
    fn age(&self) -> (Reverse<u64>, [u8; 32]) {
        (Reverse(self.created_at), self.event)
    }
}

/// When a relay was last searched for followers. Unix times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Searched {
    pub at: u64,
    /// The last time that was for everyone, and not only for lists changed since the time before.
    pub full: u64,
    /// It had more followers than Nodyn looks for.
    pub limited: bool,
}

/// Everything known about followers.
#[derive(Debug, Clone, Default)]
pub(crate) struct Known {
    /// The newest list found from each person. Someone who no longer follows the user is kept,
    /// or an old copy of their list on another relay would bring them back.
    pub people: HashMap<PersonKey, FollowList>,
    /// By address.
    pub relays: HashMap<String, Searched>,
}

/// [`Known`], and the file it is saved in.
///
/// Nothing here fails: if the file cannot be used, this is kept in memory only.
#[derive(Debug)]
pub(crate) struct Followers {
    known: Known,
    /// `None` while there is no file.
    file: Option<Connection>,
}

impl Followers {
    /// Opens the file in an account's folder, or makes one. `None` keeps everything in memory.
    pub async fn open(folder: Option<&Path>) -> Self {
        let mut followers = Self {
            known: Known::default(),
            file: None,
        };
        let Some(path) = folder.map(|folder| folder.join(FILE_NAME)) else {
            return followers;
        };
        let opened = tokio::task::spawn_blocking(move || {
            open(&path).or_else(|error| {
                // It can all be found again.
                eprintln!("nodyn: the saved followers are unreadable: {error}");
                remove_database(&path)?;
                open(&path)
            })
        });
        match opened.await.unwrap_or_else(|e| Err(e.into())) {
            Ok((file, known)) => {
                followers.file = Some(file);
                followers.known = known;
            }
            Err(error) => eprintln!("nodyn: followers will not be saved this time: {error}"),
        }
        followers
    }

    pub fn known(&self) -> &Known {
        &self.known
    }

    /// Takes in lists, keeping the newest from each person. Returns who has started or stopped
    /// following the user.
    pub async fn add(&mut self, lists: Vec<(PersonKey, FollowList)>) -> Vec<(PersonKey, bool)> {
        let mut before = HashMap::new();
        for (person, list) in lists {
            let old = self.known.people.get(&person).copied();
            if old.is_none_or(|old| list.age() < old.age()) {
                self.known.people.insert(person, list);
                before
                    .entry(person)
                    .or_insert(old.is_some_and(|old| old.follows));
            }
        }
        let lists: Vec<_> = before
            .keys()
            .map(|person| (*person, self.known.people[person]))
            .collect();
        let changed = lists
            .iter()
            .filter(|(person, list)| list.follows != before[person])
            .map(|(person, list)| (*person, list.follows))
            .collect();
        if !lists.is_empty() {
            self.save(move |file| save_people(file, &lists)).await;
        }
        changed
    }

    /// Notes that a relay has been searched.
    pub async fn searched(&mut self, address: String, searched: Searched) {
        self.known.relays.insert(address.clone(), searched);
        self.save(move |file| {
            let Searched { at, full, limited } = searched;
            file.execute(
                "INSERT OR REPLACE INTO relays VALUES (?1, ?2, ?3, ?4)",
                params![address, signed(at), signed(full), limited],
            )
            .map(drop)
        })
        .await;
    }

    async fn save(
        &mut self,
        save: impl FnOnce(&mut Connection) -> rusqlite::Result<()> + Send + 'static,
    ) {
        let Some(mut file) = self.file.take() else {
            return;
        };
        let saved = tokio::task::spawn_blocking(move || save(&mut file).map(|()| file));
        match saved.await {
            Ok(Ok(file)) => self.file = Some(file),
            // What is in the file is still true, only older.
            Ok(Err(error)) => eprintln!("nodyn: could not save followers: {error}"),
            Err(error) => eprintln!("nodyn: could not save followers: {error}"),
        }
    }
}

fn save_people(file: &mut Connection, lists: &[(PersonKey, FollowList)]) -> rusqlite::Result<()> {
    let transaction = file.transaction()?;
    {
        let mut insert =
            transaction.prepare("INSERT OR REPLACE INTO people VALUES (?1, ?2, ?3, ?4)")?;
        for (person, list) in lists {
            let person = person.to_nostr().to_bytes();
            insert.execute(params![
                person,
                signed(list.created_at),
                list.event,
                list.follows
            ])?;
        }
    }
    transaction.commit()
}

fn open(path: &Path) -> io::Result<(Connection, Known)> {
    let read = || -> rusqlite::Result<_> {
        let file = Connection::open(path)?;
        let version: i64 = file.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version == 0 {
            file.execute_batch(&format!("BEGIN; {TABLES} COMMIT;"))?;
        } else if version != VERSION {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let known = Known {
            people: file
                .prepare("SELECT person, created_at, event, follows FROM people")?
                .query_map([], |row| {
                    let person = PublicKey::from_byte_array(row.get(0)?);
                    let list = FollowList {
                        created_at: unsigned(row.get(1)?),
                        event: row.get(2)?,
                        follows: row.get(3)?,
                    };
                    Ok((PersonKey::from_nostr(person), list))
                })?
                .collect::<Result<_, _>>()?,
            relays: file
                .prepare("SELECT address, searched, full, limited FROM relays")?
                .query_map([], |row| {
                    let searched = Searched {
                        at: unsigned(row.get(1)?),
                        full: unsigned(row.get(2)?),
                        limited: row.get(3)?,
                    };
                    Ok((row.get(0)?, searched))
                })?
                .collect::<Result<_, _>>()?,
        };
        Ok((file, known))
    };
    read().map_err(io::Error::other)
}

/// `SQLite` has no unsigned numbers. No real time is too large.
fn signed(time: u64) -> i64 {
    i64::try_from(time).unwrap_or(i64::MAX)
}

fn unsigned(time: i64) -> u64 {
    u64::try_from(time).unwrap_or_default()
}
