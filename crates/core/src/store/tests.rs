use std::fs;
use std::os::unix::fs::PermissionsExt;

use nostr::prelude::{Event, EventBuilder, Filter, FinalizeEvent, Keys, Kind, Tag, Timestamp};

use super::database::{FEED_NOTES, TIDY_EVERY};
use super::*;
use crate::profile::PersonKey;

struct Fixture {
    folder: tempfile::TempDir,
    accounts: Accounts,
    keys: Keys,
}

impl Fixture {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        Self {
            accounts: Accounts::at(folder.path().join("accounts")),
            folder,
            keys: Keys::generate(),
        }
    }

    async fn open(&self) -> Database {
        Database::open(&self.accounts, self.keys.public_key()).await
    }

    fn account(&self) -> PathBuf {
        let name = self.keys.public_key().to_hex();
        self.folder.path().join("accounts").join(name)
    }

    fn file(&self) -> PathBuf {
        self.account().join("events.sqlite3")
    }
}

fn event(keys: &Keys, kind: Kind, time: u64, tags: Vec<Tag>) -> Event {
    EventBuilder::new(kind, "content")
        .tags(tags)
        .custom_created_at(Timestamp::from_secs(time))
        .finalize(keys)
        .unwrap()
}

fn note(keys: &Keys, time: u64) -> Event {
    event(keys, Kind::TextNote, time, vec![])
}

fn deletion(keys: &Keys, time: u64, events: &[&Event]) -> Event {
    let tags = events.iter().map(|event| Tag::event(event.id)).collect();
    event(keys, Kind::EventDeletion, time, tags)
}

fn kept() -> Saved {
    Saved::Kept { deleted: vec![] }
}

async fn all(database: &mut Database) -> Vec<Event> {
    database.find(Filter::new().limit(10_000)).await
}

#[tokio::test]
async fn an_older_version_never_replaces_a_newer_one() {
    let f = Fixture::new();
    let mut database = f.open().await;
    for kind in [Kind::Metadata, Kind::ContactList, Kind::RelayList] {
        let [old, new] = [10, 20].map(|time| event(&f.keys, kind, time, vec![]));
        assert_eq!(database.save(&new).await, kept());
        assert_eq!(database.save(&old).await, Saved::Outdated);
        assert_eq!(database.find(Filter::new().kind(kind)).await, [new]);

        // With equal times, the lowest ID wins, whichever comes first.
        let mut tied = ["a", "b"].map(|v| {
            let tag = Tag::parse(["version", v]).unwrap();
            event(&f.keys, kind, 30, vec![tag])
        });
        tied.sort_by_key(|event| event.id);
        let [lowest, highest] = tied;
        assert_eq!(database.save(&highest).await, kept());
        assert_eq!(database.save(&lowest).await, kept());
        assert_eq!(database.save(&highest).await, Saved::Outdated);
        assert_eq!(database.find(Filter::new().kind(kind)).await, [lowest]);
    }
}

#[tokio::test]
async fn deletions_work_in_any_order() {
    let f = Fixture::new();
    let mut database = f.open().await;
    let [before, after, other] = [1, 2, 3].map(|time| note(&f.keys, time));
    let theirs = event(&Keys::generate(), Kind::Metadata, 4, vec![]);
    for event in [&before, &other, &theirs] {
        database.save(event).await;
    }
    // Names someone else's event too, which must not spoil the rest of it.
    let deletion = deletion(&f.keys, 10, &[&theirs, &before, &after]);
    let deleted = vec![before.id];
    assert_eq!(database.save(&deletion).await, Saved::Kept { deleted });
    assert_eq!(database.save(&after).await, Saved::Outdated);
    assert_eq!(database.save(&before).await, Saved::Outdated);
    assert_eq!(all(&mut database).await, [deletion, theirs, other]);
}

#[tokio::test]
async fn others_cannot_delete_the_users_events() {
    let f = Fixture::new();
    let mut database = f.open().await;
    let own = note(&f.keys, 1);
    database.save(&own).await;
    let theirs = deletion(&Keys::generate(), 10, &[&own]);
    assert_eq!(database.save(&theirs).await, Saved::NotKept);
    assert_eq!(all(&mut database).await, [own]);
}

#[tokio::test]
async fn a_deletion_cannot_be_deleted() {
    let f = Fixture::new();
    let mut database = f.open().await;
    let gone = note(&f.keys, 1);
    let first = deletion(&f.keys, 10, &[&gone]);
    let second = deletion(&f.keys, 20, &[&first]);
    database.save(&first).await;
    assert_eq!(database.save(&second).await, kept());
    // Nor if it arrives after the deletion that names it.
    let late = deletion(&f.keys, 5, &[&gone]);
    database.save(&deletion(&f.keys, 30, &[&late])).await;
    assert_eq!(database.save(&late).await, kept());
    assert_eq!(database.save(&gone).await, Saved::Outdated);
}

#[tokio::test]
async fn a_deletion_by_address_covers_versions_up_to_its_time() {
    let f = Fixture::new();
    let mut database = f.open().await;
    let [old, late, new] = [10, 15, 30].map(|time| event(&f.keys, Kind::ContactList, time, vec![]));
    let address = format!("3:{}:", f.keys.public_key());
    let theirs = format!("0:{}:", Keys::generate().public_key());
    let tags = [address, theirs].map(|a| Tag::parse(["a".to_owned(), a]).unwrap());
    let profile = event(&f.keys, Kind::Metadata, 1, vec![]);
    database.save(&profile).await;
    database.save(&old).await;
    let deletion = event(&f.keys, Kind::EventDeletion, 20, tags.to_vec());
    let deleted = vec![old.id];
    assert_eq!(database.save(&deletion).await, Saved::Kept { deleted });
    assert_eq!(database.save(&late).await, Saved::Outdated);
    assert_eq!(database.save(&new).await, kept());
    assert_eq!(all(&mut database).await, [new, deletion, profile]);
}

#[tokio::test]
async fn keeps_only_what_nodyn_needs() {
    let f = Fixture::new();
    let mut database = f.open().await;
    let other = Keys::generate();
    for kind in [0, 1, 3, 5, 10002].map(Kind::from_u16) {
        assert_eq!(
            database.save(&event(&f.keys, kind, 1, vec![])).await,
            kept()
        );
        let expected = if kind == Kind::Metadata {
            kept()
        } else {
            Saved::NotKept
        };
        let theirs = event(&other, kind, 1, vec![]);
        assert_eq!(database.save(&theirs).await, expected, "{kind}");
    }
    // Direct messages and remote signing messages, even the user's own.
    for kind in [4, 13, 14, 1059, 24133].map(Kind::from_u16) {
        let event = event(&f.keys, kind, 1, vec![]);
        assert_eq!(database.save(&event).await, Saved::NotKept, "{kind}");
    }
    assert_eq!(all(&mut database).await.len(), 6);
}

/// The user's follow list, with these people in it.
fn follow_list(keys: &Keys, time: u64, people: &[&Keys]) -> Event {
    let tags = people.iter().map(|keys| Tag::public_key(keys.public_key()));
    event(keys, Kind::ContactList, time, tags.collect())
}

#[tokio::test]
async fn notes_are_kept_only_while_their_author_is_followed() {
    let f = Fixture::new();
    let [friend, leaving, stranger] = [(); 3].map(|()| Keys::generate());
    let mut database = f.open().await;
    let own = note(&f.keys, 5);
    database.save(&own).await;
    // Nobody is followed yet.
    let [first, second] = [note(&friend, 10), note(&leaving, 20)];
    assert_eq!(database.save(&first).await, Saved::NotKept);

    // Following yourself changes nothing.
    let list = follow_list(&f.keys, 1, &[&friend, &leaving, &f.keys]);
    database.save(&list).await;
    let gone = deletion(&leaving, 30, &[&note(&leaving, 1)]);
    for event in [&first, &second, &gone] {
        assert_eq!(database.save(event).await, kept());
    }
    for event in [note(&stranger, 40), deletion(&stranger, 41, &[&first])] {
        assert_eq!(database.save(&event).await, Saved::NotKept);
    }
    // Followed or not, nobody else's follow list or relay list.
    for kind in [Kind::ContactList, Kind::RelayList] {
        let event = event(&friend, kind, 50, vec![]);
        assert_eq!(database.save(&event).await, Saved::NotKept);
    }
    assert_eq!(database.feed().await, [second.clone(), first.clone()]);
    drop(database);

    let mut database = f.open().await;
    assert_eq!(database.feed().await, [second, first.clone()]);
    let newer = follow_list(&f.keys, 2, &[&friend]);
    database.save(&newer).await;
    assert_eq!(
        all(&mut database).await,
        [first, own.clone(), newer.clone()]
    );

    // Without a list, nobody is followed.
    let address = format!("3:{}:", f.keys.public_key());
    let deletion = event(
        &f.keys,
        Kind::EventDeletion,
        60,
        vec![Tag::parse(["a".to_owned(), address]).unwrap()],
    );
    database.save(&deletion).await;
    assert_eq!(all(&mut database).await, [deletion, own]);
}

#[tokio::test]
async fn followed_people_can_delete_only_their_own_notes() {
    let f = Fixture::new();
    let [friend, other] = [(); 2].map(|()| Keys::generate());
    let mut database = f.open().await;
    database
        .save(&follow_list(&f.keys, 1, &[&friend, &other]))
        .await;
    let [early, late] = [note(&friend, 10), note(&friend, 11)];
    let (theirs, own) = (note(&other, 12), note(&f.keys, 13));
    for event in [&early, &theirs, &own] {
        database.save(event).await;
    }
    let deletion = deletion(&friend, 20, &[&early, &late, &theirs, &own]);
    let deleted = vec![early.id];
    assert_eq!(database.save(&deletion).await, Saved::Kept { deleted });
    drop(database);
    let mut database = f.open().await;
    for event in [&early, &late] {
        assert_eq!(database.save(event).await, Saved::Outdated);
    }
    assert_eq!(database.feed().await, [theirs]);
}

#[tokio::test]
async fn only_the_newest_notes_in_the_feed_are_kept() {
    let f = Fixture::new();
    let friend = Keys::generate();
    let mut database = f.open().await;
    database.save(&follow_list(&f.keys, 1, &[&friend])).await;
    let own: Vec<Event> = (1..=60).map(|time| note(&f.keys, time)).collect();
    let old_deletion = deletion(&friend, 100, &[&note(&friend, 2)]);
    for event in own.iter().chain([&old_deletion]) {
        database.save(event).await;
    }
    // Oldest first, so that every one is saved before the limit is reached.
    let limit = FEED_NOTES as u64;
    let theirs: Vec<Event> = (1..=limit + 20).map(|n| note(&friend, 100 + n)).collect();
    for event in &theirs {
        database.save(event).await;
        assert!(database.feed().await.len() <= FEED_NOTES + TIDY_EVERY);
    }
    database.tidy().await;
    let newest: Vec<Event> = theirs.iter().rev().take(FEED_NOTES).cloned().collect();
    assert_eq!(database.feed().await, newest);
    // There is no use in saving an old one again.
    assert_eq!(database.save(&theirs[0]).await, Saved::NotKept);
    assert_eq!(database.save(&newest[0]).await, kept());
    // The user's own events have no limit.
    let mut everything = all(&mut database).await;
    everything.retain(|event| event.pubkey == f.keys.public_key());
    assert_eq!(everything.len(), own.len() + 1);
    assert!(!all(&mut database).await.contains(&old_deletion));
}

#[tokio::test]
async fn unusable_files_are_replaced() {
    let f = Fixture::new();
    let mut database = f.open().await;
    let notes: Vec<Event> = (1..=300).map(|time| note(&f.keys, time)).collect();
    for note in &notes {
        database.save(note).await;
    }
    drop(database);
    let good = fs::read(f.file()).unwrap();

    let mut overwritten = good.clone();
    let quarter = good.len() / 4;
    overwritten[quarter..3 * quarter].fill(0xAA);
    let mut newer = good.clone();
    // SQLite's `user_version`.
    newer[60..64].copy_from_slice(&99_u32.to_be_bytes());
    for (name, bytes) in [
        ("empty", vec![]),
        ("garbage", b"not a database".repeat(1000)),
        ("cut short", good[..good.len() / 2].to_vec()),
        ("overwritten", overwritten),
        ("newer version", newer),
    ] {
        fs::write(f.file(), bytes).unwrap();
        let mut database = f.open().await;
        assert!(all(&mut database).await.is_empty(), "{name}");
        assert_eq!(database.save(&notes[0]).await, kept(), "{name}");
        drop(database);
        // On disk, not only in memory.
        let mut database = f.open().await;
        assert_eq!(all(&mut database).await, notes[..1], "{name}");
    }

    // Damage that is only found when saving.
    fs::write(f.file(), &good).unwrap();
    let mut database = f.open().await;
    let mut damaged = good.clone();
    damaged[4096..].fill(0xAA);
    fs::write(f.file(), damaged).unwrap();
    assert_eq!(database.save(&note(&f.keys, 1000)).await, kept());
    drop(database);
    assert_eq!(all(&mut f.open().await).await.len(), 1);
}

#[tokio::test]
async fn a_failed_save_does_not_cost_a_good_file() {
    let f = Fixture::new();
    let mut database = f.open().await;
    let saved = note(&f.keys, 1);
    database.save(&saved).await;
    // Another connection is writing, so saving fails when SQLite gives up waiting.
    let blocker = rusqlite::Connection::open(f.file()).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let new = note(&f.keys, 2);
    assert_eq!(database.save(&new).await, Saved::NotKept);
    assert_eq!(all(&mut database).await, std::slice::from_ref(&saved));
    blocker.execute_batch("ROLLBACK").unwrap();
    assert_eq!(database.save(&new).await, kept());
    drop(database);
    assert_eq!(all(&mut f.open().await).await, [new, saved]);
}

#[tokio::test]
async fn works_without_a_usable_folder() {
    let mut f = Fixture::new();
    // A file where the folder should be.
    let blocked = f.folder.path().join("file");
    fs::write(&blocked, "in the way").unwrap();
    for accounts in [Accounts::none(), Accounts::at(&blocked)] {
        f.accounts = accounts;
        let mut database = f.open().await;
        let note = note(&f.keys, 1);
        assert_eq!(database.save(&note).await, kept());
        assert_eq!(all(&mut database).await, [note]);
    }
    assert_eq!(fs::read_to_string(blocked).unwrap(), "in the way");
}

#[tokio::test]
async fn removes_other_accounts_and_nothing_else() {
    let mut f = Fixture::new();
    f.accounts.remove_all_except(None).await.unwrap();
    drop(f.open().await);
    let kept_account = f.account();
    f.keys = Keys::generate();
    drop(f.open().await);
    let mode = fs::metadata(f.account()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    let unrelated = f.folder.path().join("accounts").join("notes.txt");
    fs::write(&unrelated, "").unwrap();

    let keep = kept_account.file_name().unwrap().to_str();
    f.accounts.remove_all_except(keep).await.unwrap();
    assert!(kept_account.join("events.sqlite3").exists());
    assert!(!f.account().exists());
    f.accounts.remove_all_except(None).await.unwrap();
    assert!(!kept_account.exists() && unrelated.exists());
}

#[tokio::test(start_paused = true)]
async fn an_open_database_is_not_deleted() {
    let f = Fixture::new();
    let _open = f.accounts.lock().await;
    let result = f.accounts.remove_all_except(None).await;
    assert_eq!(result, Err(RemoveError::InUse));
}

/// Times the store with many notes. Run with
/// `cargo test --release -p nodyn-core --features reader -- --ignored --nocapture time_`.
#[tokio::test]
#[ignore = "a measurement, not a check"]
async fn time_opening_with_many_notes() {
    use std::time::Instant;

    let f = Fixture::new();
    let mut database = f.open().await;
    let start = Instant::now();
    for time in 1..=5000 {
        let content = "Some words, as long as a usual note. ".repeat(5);
        let note = EventBuilder::new(Kind::TextNote, content)
            .custom_created_at(Timestamp::from_secs(time))
            .finalize(&f.keys)
            .unwrap();
        database.save(&note).await;
    }
    println!("made and saved 5,000 notes in {:?}", start.elapsed());
    drop(database);
    let start = Instant::now();
    let mut database = f.open().await;
    let newest = Filter::new()
        .author(f.keys.public_key())
        .kind(Kind::TextNote);
    assert_eq!(database.find(newest.limit(50)).await.len(), 50);
    println!("opened and read the newest 50 in {:?}", start.elapsed());
}

fn list_from(keys: &Keys, time: u64, follows: Option<&Keys>) -> (PersonKey, FollowList) {
    let tags = follows.map(|keys| Tag::public_key(keys.public_key()));
    let event = event(keys, Kind::ContactList, time, tags.into_iter().collect());
    let user = follows.unwrap_or(keys).public_key();
    (
        PersonKey::from_nostr(keys.public_key()),
        FollowList::read(&event, &user),
    )
}

#[tokio::test]
async fn followers_are_kept_by_their_newest_list_in_any_order() {
    let f = Fixture::new();
    let folder = f.folder.path();
    let them = Keys::generate();
    let follows = list_from(&them, 10, Some(&f.keys));
    let left = list_from(&them, 20, None);
    let person = follows.0;

    let mut followers = Followers::open(Some(folder)).await;
    assert_eq!(followers.add(vec![follows]).await, [(person, true)]);
    assert_eq!(followers.add(vec![follows]).await, []);
    assert_eq!(followers.add(vec![left]).await, [(person, false)]);
    assert_eq!(followers.add(vec![follows]).await, []);
    let searched = Searched {
        at: 30,
        full: 20,
        limited: true,
    };
    followers.searched("wss://a.example".into(), searched).await;
    drop(followers);

    let mut followers = Followers::open(Some(folder)).await;
    assert_eq!(followers.known().people[&person], left.1);
    assert_eq!(followers.known().relays["wss://a.example"], searched);
    assert_eq!(followers.add(vec![follows]).await, []);

    // Both at once, so there is no change to report.
    let mut followers = Followers::open(None).await;
    for lists in [vec![follows, left], vec![left, follows]] {
        assert_eq!(followers.add(lists).await, []);
    }
}

#[tokio::test]
async fn a_damaged_followers_file_is_replaced_and_the_events_are_kept() {
    let f = Fixture::new();
    let own = note(&f.keys, 1);
    let mut database = f.open().await;
    database.save(&own).await;
    let file = f.account().join("followers.sqlite3");
    fs::write(&file, "not a database, but long enough to look at").unwrap();
    let mut followers = Followers::open(database.folder()).await;
    let list = list_from(&Keys::generate(), 10, Some(&f.keys));
    followers.add(vec![list]).await;
    drop(followers);
    let followers = Followers::open(database.folder()).await;
    assert_eq!(followers.known().people.len(), 1);
    assert_eq!(all(&mut database).await, [own]);

    // And the other way round.
    drop((database, followers));
    fs::write(f.file(), "not a database, but long enough to look at").unwrap();
    let database = f.open().await;
    let followers = Followers::open(database.folder()).await;
    assert_eq!(followers.known().people.len(), 1);
}

mod pictures {
    use std::path::Path;

    use super::super::pictures::{FILE_NAME, Pictures};
    use crate::picture::{Address, Picture};

    fn address(n: usize) -> Address {
        Address::parse(&format!("https://a.example/{n}")).unwrap()
    }

    fn picture(shade: u8) -> Picture {
        let side = Picture::SMALL;
        Picture::from_pixels(side, vec![shade; side as usize * side as usize * 4]).unwrap()
    }

    async fn has(pictures: &mut Pictures, n: usize) -> bool {
        pictures
            .find(vec![address(n)])
            .await
            .contains_key(&address(n))
    }

    /// Notes that a picture was last shown this many days ago.
    fn shown(folder: &Path, n: usize, days: i64) {
        let file = rusqlite::Connection::open(folder.join(FILE_NAME)).unwrap();
        let changed = file.execute(
            "UPDATE pictures SET shown = shown - ?1 WHERE address = ?2",
            rusqlite::params![days * 86400, address(n).as_str()],
        );
        assert_eq!(changed, Ok(1));
    }

    #[tokio::test]
    async fn those_not_shown_for_longest_make_room() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path();
        let size = picture(1).to_png().unwrap().len() as u64;
        let mut pictures = Pictures::open(Some(path)).await;
        pictures.most = 3 * size + size / 2;
        for n in 0..3 {
            pictures.save(address(n), picture(1)).await;
            shown(path, n, 9 - i64::try_from(n).unwrap());
        }
        // Showing the oldest makes it the newest. Saving one again takes no more room.
        assert!(has(&mut pictures, 0).await);
        pictures.save(address(2), picture(1)).await;
        assert!(has(&mut pictures, 1).await);
        shown(path, 1, 9);
        pictures.save(address(3), picture(1)).await;
        drop(pictures);

        // The size is known after a restart too.
        let mut pictures = Pictures::open(Some(path)).await;
        pictures.most = 3 * size + size / 2;
        for (n, kept) in [(0, true), (1, false), (2, true), (3, true)] {
            assert_eq!(has(&mut pictures, n).await, kept, "{n}");
        }
        shown(path, 0, 9);
        pictures.save(address(4), picture(1)).await;
        assert!(!has(&mut pictures, 0).await && has(&mut pictures, 2).await);
    }

    #[tokio::test]
    async fn a_damaged_file_is_replaced_and_without_a_folder_they_are_kept_in_memory() {
        let folder = tempfile::tempdir().unwrap();
        for _ in 0..2 {
            let file = folder.path().join(FILE_NAME);
            std::fs::write(&file, "not a database at all").unwrap();
            let mut pictures = Pictures::open(Some(folder.path())).await;
            pictures.save(address(1), picture(7)).await;
            let mut found = pictures.find(vec![address(1), address(2)]).await;
            assert_eq!(found.len(), 1);
            let saved = found.remove(&address(1)).unwrap();
            assert!(saved.picture == picture(7) && !saved.is_old);
            drop(pictures);
            Pictures::remove(Some(folder.path())).await;
            assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
        }
        for nowhere in [None, Some(Path::new("/dev/null/nowhere"))] {
            let mut pictures = Pictures::open(nowhere).await;
            pictures.save(address(1), picture(7)).await;
            assert!(has(&mut pictures, 1).await);
        }
    }
}
