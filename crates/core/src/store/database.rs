//! One account's database, on top of `nostr-sqlite`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use nostr::prelude::{Event, EventId, Filter, Kind, PublicKey, Timestamp};
use nostr_database::error::{Error, ErrorKind};
use nostr_database::{NostrDatabase, RejectedReason, SaveEventStatus};
use nostr_sqlite::store::NostrSqlite;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use tokio::sync::OwnedMutexGuard;

use super::{Accounts, NotesOf, SavedPicture, picture, remove_database};
use crate::picture::{Address, Picture};
use crate::profile::PersonKey;

const FILE_NAME: &str = "events.sqlite3";

/// The most notes to keep by the people the user follows. The user's own have no limit.
pub(super) const FEED_NOTES: usize = if cfg!(test) { 50 } else { 5000 };
/// The most deletions to keep by those people.
const FEED_DELETIONS: usize = FEED_NOTES;
/// How many are saved between checks of those limits.
pub(super) const TIDY_EVERY: usize = FEED_NOTES / 10;

/// How many event IDs to put in one query. `SQLite` limits how many values one can hold.
const IDS_PER_QUERY: usize = 500;

/// Holds the Unix time when notes were last looked for.
fn checked_file(of: NotesOf) -> &'static str {
    match of {
        NotesOf::User => "checked",
        NotesOf::Followed => "feed-checked",
    }
}

/// The signed-in user's saved events, and the newest notes by the people they follow.
///
/// Used by one task only, which owns it and drops it when it has finished. That closes the
/// file, and lets [`Accounts::remove_all_except`] go ahead.
///
/// Nothing here fails: if the file cannot be used, events are kept in memory instead, so
/// reading from relays always works.
#[derive(Debug)]
pub(crate) struct Database {
    // Dropped in this order, so the file is closed before it may be deleted.
    /// `None` if not even a database in memory could be made. Then nothing is kept.
    events: Option<NostrSqlite>,
    /// `None` while the events are only in memory.
    folder: Option<PathBuf>,
    user: PublicKey,
    /// Everyone in the user's newest saved follow list, apart from the user.
    followed: HashSet<PublicKey>,
    /// How many of their events have been saved since the limit was last checked.
    untidied: usize,
    /// Notes by them from before this are over the limit, so there is no use in saving them.
    too_old: Option<Timestamp>,
    _open: OwnedMutexGuard<()>,
}

/// What became of an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Saved {
    /// It is stored now, or was already. Holds the events it deleted (NIP-09).
    Kept { deleted: Vec<EventId> },
    /// Its author has deleted it, or a newer version is stored. It should not be shown.
    Outdated,
    /// Not something Nodyn stores, or it could not be stored.
    NotKept,
}

impl Database {
    /// Opens the user's database, or makes one. A damaged one is replaced.
    pub async fn open(accounts: &Accounts, user: PublicKey) -> Self {
        let open = accounts.lock().await;
        let mut database = Self {
            events: None,
            folder: accounts.folder.as_ref().map(|f| f.join(user.to_hex())),
            user,
            followed: HashSet::new(),
            untidied: 0,
            too_old: None,
            _open: open,
        };
        if let Err(error) = database.open_file().await
            && !database.recover(&error).await
        {
            // The file may be fine, so leave it for the next run.
            database.keep_in_memory(&error.to_string()).await;
        }
        database.followed = database.find_followed().await;
        database
    }

    /// The account's folder. `None` while the events are only in memory.
    pub fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    /// Stores an event if it is one Nodyn keeps, and applies it if it is a deletion.
    pub async fn save(&mut self, event: &Event) -> Saved {
        if !self.keeps(event) {
            return Saved::NotKept;
        }
        let saved = self.save_kept(event).await;
        if let Saved::Kept { deleted } = &saved {
            let is_own = event.pubkey == self.user;
            if is_own && (event.kind == Kind::ContactList || !deleted.is_empty()) {
                self.follow_list_changed().await;
            } else if !is_own && event.kind != Kind::Metadata {
                self.untidied += 1;
                if self.untidied >= TIDY_EVERY {
                    self.tidy().await;
                }
            }
        }
        saved
    }

    async fn save_kept(&mut self, event: &Event) -> Saved {
        match self.try_save(event).await {
            Ok(saved) => saved,
            Err(error) => {
                if self.recover(&error).await {
                    self.try_save(event).await.unwrap_or(Saved::NotKept)
                } else {
                    // A full disk, for example. The event can still be shown.
                    eprintln!("nodyn: could not save an event: {error}");
                    Saved::NotKept
                }
            }
        }
    }

    /// The stored events that match, newest first.
    pub async fn find(&mut self, filter: Filter) -> Vec<Event> {
        // The library takes no authors to mean any author.
        if filter.authors.as_ref().is_some_and(BTreeSet::is_empty) {
            return Vec::new();
        }
        match self.query(filter).await {
            Ok(events) => events,
            Err(error) => {
                if !self.recover(&error).await {
                    eprintln!("nodyn: could not read the saved events: {error}");
                }
                Vec::new()
            }
        }
    }

    /// The user's newest saved relay list.
    pub async fn relay_list(&mut self) -> Option<Event> {
        let filter = Filter::new().author(self.user).kind(Kind::RelayList);
        self.find(filter.limit(1)).await.into_iter().next()
    }

    /// Where the user's picture is, by their newest saved profile. Never anyone else's.
    pub async fn picture_address(&mut self) -> Option<Address> {
        let filter = Filter::new().author(self.user).kind(Kind::Metadata);
        let profile = self.find(filter.limit(1)).await.into_iter().next()?;
        Address::in_profile(&profile.content)
    }

    /// Where these people's pictures are, by their newest saved profiles. Those without one are left
    /// out.
    pub async fn picture_addresses(&mut self, people: &[PersonKey]) -> HashMap<PersonKey, Address> {
        let authors = people.iter().copied().map(PersonKey::to_nostr);
        let filter = Filter::new().authors(authors).kind(Kind::Metadata);
        let profiles = self.find(filter.limit(people.len())).await;
        let address = |profile: Event| {
            let address = Address::in_profile(&profile.content)?;
            Some((PersonKey::from_nostr(profile.pubkey), address))
        };
        profiles.into_iter().filter_map(address).collect()
    }

    /// The saved picture, if it came from `address`. Any other is deleted.
    pub async fn picture(&self, address: Option<&Address>) -> Option<SavedPicture> {
        let (folder, address) = (self.folder.clone()?, address.cloned());
        tokio::task::spawn_blocking(move || picture::load(&folder, address.as_ref()))
            .await
            .ok()?
    }

    pub async fn save_picture(&self, address: &Address, picture: &Picture) {
        let Some(folder) = self.folder.clone() else {
            return;
        };
        let (address, picture) = (address.clone(), picture.clone());
        let saved =
            tokio::task::spawn_blocking(move || picture::save(&folder, &address, &picture)).await;
        if let Err(error) = saved.unwrap_or_else(|error| Err(io::Error::other(error))) {
            eprintln!("nodyn: could not save the picture: {error}");
        }
    }

    /// The saved notes by the people the user follows, newest first.
    pub async fn feed(&mut self) -> Vec<Event> {
        let filter = Filter::new().kind(Kind::TextNote);
        // Like the limit in `tidy`, which may not have been checked for a while.
        let most = FEED_NOTES + TIDY_EVERY;
        self.find(filter.authors(self.followed.iter().copied()).limit(most))
            .await
    }

    /// Everyone in the user's newest saved follow list, apart from the user.
    async fn find_followed(&mut self) -> HashSet<PublicKey> {
        let filter = Filter::new().author(self.user).kind(Kind::ContactList);
        let list = self.find(filter.limit(1)).await.into_iter().next();
        let mut people: HashSet<PublicKey> = list
            .iter()
            .flat_map(|list| list.tags.public_keys())
            .collect();
        people.remove(&self.user);
        people
    }

    /// Forgets the notes of those who are no longer followed.
    async fn follow_list_changed(&mut self) {
        let followed = self.find_followed().await;
        if followed != self.followed {
            self.followed = followed;
            // There may be room for older ones now.
            self.too_old = None;
            self.tidy().await;
        }
    }

    /// Removes notes and deletions by people who are not followed, and the oldest over the limit.
    pub async fn tidy(&mut self) {
        self.untidied = 0;
        if let Err(error) = self.try_tidy().await
            && !self.recover(&error).await
        {
            eprintln!("nodyn: could not remove old notes: {error}");
        }
    }

    async fn try_tidy(&mut self) -> Result<(), Error> {
        let mut unwanted: Vec<EventId> = Vec::new();
        for (kind, most) in [
            (Kind::TextNote, FEED_NOTES),
            (Kind::EventDeletion, FEED_DELETIONS),
        ] {
            let filter = Filter::new().kind(kind).limit(u32::MAX as usize);
            let (mut kept, mut oldest) = (0, None);
            // Newest first.
            for event in self.query(filter).await? {
                if event.pubkey == self.user {
                    continue;
                }
                // Any note from before then has gone, so nothing is left to delete.
                let is_too_old = kind == Kind::EventDeletion
                    && self.too_old.is_some_and(|time| event.created_at < time);
                if kept < most && !is_too_old && self.followed.contains(&event.pubkey) {
                    kept += 1;
                    oldest = Some(event.created_at);
                } else {
                    unwanted.push(event.id);
                }
            }
            if kind == Kind::TextNote && kept == most {
                self.too_old = oldest;
            }
        }
        if let Some(events) = &self.events {
            for ids in unwanted.chunks(IDS_PER_QUERY) {
                events
                    .delete(Filter::new().ids(ids.iter().copied()))
                    .await?;
            }
        }
        Ok(())
    }

    /// When notes were last looked for, as a Unix time. `None` if that is not known.
    pub async fn last_checked(&self, of: NotesOf) -> Option<u64> {
        let file = self.folder.as_ref()?.join(checked_file(of));
        let time = tokio::fs::read_to_string(file).await.ok()?;
        let time: u64 = time.trim().parse().ok()?;
        // A time in the future means the clock was wrong.
        (time <= Timestamp::now().as_secs()).then_some(time)
    }

    pub async fn save_checked(&self, of: NotesOf, time: u64) {
        let Some(folder) = &self.folder else { return };
        if let Err(error) = tokio::fs::write(folder.join(checked_file(of)), time.to_string()).await
        {
            eprintln!("nodyn: could not save when notes were last looked for: {error}");
        }
    }

    /// The user's own profile, notes, follow list, deletions and relay list, and anyone's
    /// profile. Also notes and deletions by the people the user follows. Not other people's
    /// follow lists: they are large, and there is one per follower.
    fn keeps(&self, event: &Event) -> bool {
        match event.kind {
            Kind::Metadata => true,
            Kind::TextNote | Kind::EventDeletion => {
                event.pubkey == self.user
                    || self.followed.contains(&event.pubkey)
                        && self.too_old.is_none_or(|time| event.created_at >= time)
            }
            Kind::ContactList | Kind::RelayList => event.pubkey == self.user,
            _ => false,
        }
    }

    async fn try_save(&self, event: &Event) -> Result<Saved, Error> {
        let Some(events) = &self.events else {
            return Ok(Saved::NotKept);
        };
        // The library can apply deletions itself, but it lets a deleted note back in if the
        // deletion came first, and ignores a deletion that also names someone else's event.
        let deleted = if event.kind == Kind::EventDeletion {
            self.apply_deletion(event).await?
        } else if self.is_deleted(event).await? {
            return Ok(Saved::Outdated);
        } else {
            Vec::new()
        };
        Ok(match events.save_event(event).await? {
            SaveEventStatus::Success | SaveEventStatus::Rejected(RejectedReason::Duplicate) => {
                Saved::Kept { deleted }
            }
            SaveEventStatus::Rejected(RejectedReason::Replaced) => Saved::Outdated,
            SaveEventStatus::Rejected(_) => Saved::NotKept,
        })
    }

    /// Removes the stored events that `deletion` names, if they have the same author.
    ///
    /// This comes before the deletion itself is stored, so if Nodyn stops in between, it is
    /// fetched and applied again.
    async fn apply_deletion(&self, deletion: &Event) -> Result<Vec<EventId>, Error> {
        let by_author = Filter::new().author(deletion.pubkey);
        let mut named = Vec::new();
        let ids: Vec<EventId> = deletion.tags.event_ids().collect();
        for ids in ids.chunks(IDS_PER_QUERY) {
            let filter = by_author.clone().ids(ids.iter().copied());
            named.extend(self.query(filter.limit(IDS_PER_QUERY)).await?);
        }
        for coordinate in deletion.tags.coordinates() {
            if coordinate.public_key == deletion.pubkey && coordinate.kind.is_replaceable() {
                let filter = by_author.clone().kind(coordinate.kind);
                named.extend(self.query(filter.until(deletion.created_at)).await?);
            }
        }
        // Deleting a deletion has no effect (NIP-09).
        named.retain(|event| event.kind != Kind::EventDeletion);

        let mut deleted: Vec<EventId> = named.into_iter().map(|event| event.id).collect();
        deleted.sort_unstable();
        deleted.dedup();
        if let Some(events) = &self.events {
            for ids in deleted.chunks(IDS_PER_QUERY) {
                events
                    .delete(Filter::new().ids(ids.iter().copied()))
                    .await?;
            }
        }
        Ok(deleted)
    }

    /// Whether a stored deletion by the same author covers this event.
    async fn is_deleted(&self, event: &Event) -> Result<bool, Error> {
        let deletions = Filter::new().author(event.pubkey).kind(Kind::EventDeletion);
        let by_id = deletions.clone().event(event.id).limit(1);
        if !self.query(by_id).await?.is_empty() {
            return Ok(true);
        }
        if !event.kind.is_replaceable() {
            return Ok(false);
        }
        // Covers every version up to the time of the deletion.
        let later = self.query(deletions.since(event.created_at)).await?;
        Ok(later.iter().any(|deletion| {
            deletion
                .tags
                .coordinates()
                .any(|c| c.kind == event.kind && c.public_key == event.pubkey)
        }))
    }

    async fn query(&self, filter: Filter) -> Result<Vec<Event>, Error> {
        match &self.events {
            Some(events) => Ok(events.query(filter).await?.into_iter().collect()),
            None => Ok(Vec::new()),
        }
    }

    /// Opens or makes the file, if there is a folder for it.
    async fn open_file(&mut self) -> Result<(), Error> {
        let Some(folder) = self.folder.clone() else {
            self.keep_in_memory("there is no data folder").await;
            return Ok(());
        };
        // Which account is used here is nobody else's business.
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&folder)?;
        self.events = Some(open(Some(&folder.join(FILE_NAME))).await?);
        Ok(())
    }

    /// Replaces the file after `error` if it is damaged or too new for this version, and
    /// returns whether it did. Any other error, such as a full disk, must not cost the user
    /// a good file.
    async fn recover(&mut self, error: &Error) -> bool {
        let Some(folder) = self.folder.clone() else {
            return false;
        };
        let file = folder.join(FILE_NAME);
        let unusable = error.kind() == ErrorKind::Migration
            || tokio::task::spawn_blocking(move || is_damaged(&file))
                .await
                .unwrap_or(false);
        if !unusable {
            return false;
        }
        eprintln!("nodyn: the saved events are unreadable, so they will be fetched again: {error}");
        // Closes the file. Deleting an open SQLite file can damage its replacement.
        self.events = None;
        // Not the whole folder, which holds the followers too.
        let file = folder.join(FILE_NAME);
        let removed = tokio::task::spawn_blocking(move || remove_database(&file))
            .await
            .unwrap_or_else(|error| Err(io::Error::other(error)))
            .map_err(Error::from);
        let replaced = match removed {
            Ok(()) => self.open_file().await,
            Err(error) => Err(error),
        };
        if let Err(error) = replaced {
            self.keep_in_memory(&error.to_string()).await;
        }
        true
    }

    async fn keep_in_memory(&mut self, reason: &str) {
        eprintln!("nodyn: events will not be saved this time: {reason}");
        self.folder = None;
        self.events = open(None).await.ok();
    }
}

async fn open(file: Option<&Path>) -> Result<NostrSqlite, Error> {
    let builder = NostrSqlite::builder()
        // `Database` applies deletions itself. Requests to vanish (NIP-62) are for relays.
        .process_nip09(false)
        .process_nip62(false);
    match file {
        Some(file) => builder.in_file(file),
        None => builder.in_memory(),
    }
    .build()
    .await
}

/// Whether the file itself is bad. False if that cannot be told.
fn is_damaged(file: &Path) -> bool {
    let check = || -> rusqlite::Result<bool> {
        let connection = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let result: String = connection.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
        Ok(result != "ok")
    };
    match check() {
        Ok(damaged) => damaged,
        Err(error) => matches!(
            error.sqlite_error_code(),
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
        ),
    }
}
