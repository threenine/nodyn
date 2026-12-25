//! Tests of the search for followers.

use std::collections::BTreeMap;

use nostr::prelude::SingleLetterTag;
use rusqlite::Connection as File;

use super::*;
use crate::reader::followers::MOST;

/// Events that can be changed while a relay is running.
type Events = Arc<Mutex<Vec<NostrEvent>>>;

/// A relay's own limit, below what is asked for.
const FEW: usize = 3;

fn follow_list(author: &Keys, created_at: u64, follows: &[&Keys]) -> NostrEvent {
    EventBuilder::new(Kind::ContactList, "")
        .tags(
            follows
                .iter()
                .map(|keys| Tag::public_key(keys.public_key())),
        )
        .custom_created_at(Timestamp::from_secs(created_at))
        .finalize(author)
        .unwrap()
}

async fn store(events: Vec<NostrEvent>, most: usize) -> (TestRelay, Events) {
    let events = Arc::new(Mutex::new(events));
    let relay = TestRelay::start(Script::Store(events.clone(), most)).await;
    (relay, events)
}

fn person(keys: &Keys) -> PersonKey {
    PersonKey::from_nostr(keys.public_key())
}

fn people(count: usize) -> Vec<Keys> {
    (0..count).map(|_| Keys::generate()).collect()
}

/// How one search went.
struct Found {
    /// Those known before it.
    saved: Vec<PersonKey>,
    /// Every follower, once it was over.
    followers: Vec<PersonKey>,
    search: Option<FollowerSearch>,
}

async fn search(updates: &mut Updates, reader: &Reader) -> Found {
    let id = reader.find_followers().unwrap();
    let mut follows = BTreeMap::new();
    let (mut saved, mut search) = (None, None);
    loop {
        match next(updates).await {
            Update::Followers { request, people } if request == id => {
                for Follower {
                    person,
                    follows: now,
                } in people
                {
                    // Only changes are reported.
                    assert_ne!(follows.insert(person, now).unwrap_or_default(), now);
                }
                saved.get_or_insert_with(|| follows.keys().copied().collect());
            }
            Update::FollowerSearch {
                request,
                search: now,
            } if request == id => search = Some(now),
            Update::Finished(request) if request == id => break,
            _ => {}
        }
    }
    follows.retain(|_, follows| *follows);
    Found {
        saved: saved.unwrap(),
        followers: follows.into_keys().collect(),
        search,
    }
}

fn sorted<'a>(keys: impl IntoIterator<Item = &'a Keys>) -> Vec<PersonKey> {
    let mut people: Vec<_> = keys.into_iter().map(person).collect();
    people.sort_unstable();
    people
}

/// Signs in with these relays and searches once.
async fn search_once(
    user: &Keys,
    relays: &[(&TestRelay, &str)],
    accounts: &Accounts,
) -> (Found, Updates, Reader) {
    // Each list is newer than the last, or the saved one would still be used.
    static LATER: AtomicUsize = AtomicUsize::new(1);
    let later = Duration::from_secs(LATER.fetch_add(1, Ordering::SeqCst) as u64);
    let tags = relays
        .iter()
        .map(|(relay, marker)| Tag::parse(["r", relay.url.as_str(), *marker]).unwrap());
    let list = EventBuilder::new(Kind::RelayList, "")
        .tags(tags)
        .custom_created_at(Timestamp::now() + later)
        .finalize(user)
        .unwrap();
    let sign_in = TestRelay::start(Script::Answer(vec![list])).await;
    let (mut updates, reader) = start_with(user, &[&sign_in.url], accounts).await;
    // A search made before these relays are in use would be cut short.
    loop {
        if let Update::Relays(states) = next(&mut updates).await
            && states.len() == relays.len()
        {
            break;
        }
    }
    let found = search(&mut updates, &reader).await;
    (found, updates, reader)
}

/// Whether a filter asks who follows the user, and not for lists by certain people.
fn is_search(filter: &Filter) -> bool {
    let p = SingleLetterTag::from_char('p').unwrap();
    filter.generic_tags.contains_key(&p)
}

fn checked(checked: usize, relays: usize) -> FollowerSearch {
    FollowerSearch {
        relays,
        checked,
        limited: false,
    }
}

#[tokio::test]
async fn each_follower_counts_once_by_their_newest_list() {
    let user = Keys::generate();
    let other = Keys::generate();
    let [twice, two_lists, left, came_back, themself] = <[Keys; 5]>::try_from(people(5)).unwrap();
    let same = follow_list(&twice, 10, &[&other, &user]);
    let a = vec![
        same.clone(),
        follow_list(&two_lists, 10, &[&user]),
        follow_list(&left, 10, &[&user]),
        follow_list(&came_back, 10, &[&other]),
        // The user can follow themselves.
        follow_list(&user, 50, &[&user]),
        follow_list(&themself, 5, &[&other]),
    ];
    let b = vec![
        same,
        follow_list(&two_lists, 20, &[&user, &other]),
        // Only found by asking for it, as it does not name the user.
        follow_list(&left, 20, &[&other]),
        follow_list(&came_back, 20, &[&user]),
    ];
    let (a, _) = store(a, 100).await;
    let (b, _) = store(b, 100).await;
    for order in [[(&a, ""), (&b, "")], [(&b, "read"), (&a, "read")]] {
        let (found, ..) = search_once(&user, &order, &in_memory()).await;
        assert_eq!(found.followers, sorted([&twice, &two_lists, &came_back]));
        assert_eq!(found.search, Some(checked(2, 2)));
        assert!(found.saved.is_empty());
    }
}

#[tokio::test]
async fn write_relays_are_only_asked_for_newer_lists() {
    let user = Keys::generate();
    let [stays, leaves, unseen] = <[Keys; 3]>::try_from(people(3)).unwrap();
    let lists = [&stays, &leaves].map(|keys| follow_list(keys, 10, &[&user]));
    let (read, _) = store(lists.to_vec(), 100).await;
    let newer = vec![
        follow_list(&leaves, 20, &[&stays]),
        follow_list(&unseen, 20, &[&user]),
    ];
    let (write, _) = store(newer, 100).await;
    let (found, ..) = search_once(&user, &[(&read, "read"), (&write, "write")], &in_memory()).await;
    assert_eq!(found.followers, sorted([&stays]));
    assert_eq!(found.search, Some(checked(1, 1)));
    assert!(!write.filters().iter().any(is_search));
    // What the read relay returned is its newest, so it is not asked again.
    assert!(read.filters().iter().all(is_search));

    let (found, ..) = search_once(&user, &[(&write, "write")], &in_memory()).await;
    assert!(found.followers.is_empty());
    assert_eq!(found.search, Some(checked(0, 0)));
}

#[tokio::test]
async fn relays_that_return_a_few_at_a_time_are_asked_for_more() {
    let user = Keys::generate();
    let keys = people(10);
    // Two in most seconds, so that pages end in the middle of one.
    let lists: Vec<_> = (0..)
        .zip(&keys)
        .map(|(n, keys)| follow_list(keys, 100 + n / 2, &[&user]))
        .collect();
    let (relay, _) = store(lists, FEW).await;
    let (found, ..) = search_once(&user, &[(&relay, "")], &in_memory()).await;
    assert_eq!(found.followers, sorted(&keys));

    // A page full of one second would come again and again.
    let mut lists: Vec<_> = (0..FEW)
        .map(|_| follow_list(&Keys::generate(), 100, &[&user]))
        .collect();
    let earlier = Keys::generate();
    lists.push(follow_list(&earlier, 50, &[&user]));
    let (relay, _) = store(lists, FEW).await;
    let (found, ..) = search_once(&user, &[(&relay, "")], &in_memory()).await;
    assert!(found.followers.contains(&person(&earlier)));
    assert_eq!(found.followers.len(), FEW + 1);
}

#[tokio::test]
async fn a_search_stops_at_the_limit_and_says_so() {
    let user = Keys::generate();
    let lists: Vec<_> = (0..)
        .zip(people(MOST * 2))
        .map(|(n, keys)| follow_list(&keys, 100 + n, &[&user]))
        .collect();
    let (relay, _) = store(lists, 15).await;
    let folder = tempfile::tempdir().unwrap();
    let accounts = Accounts::at(folder.path());
    let (found, updates, _) = search_once(&user, &[(&relay, "")], &accounts).await;
    assert!((MOST - 15..MOST + 15).contains(&found.followers.len()));
    assert!(found.search.unwrap().limited);
    // It still says so when only changes are asked for.
    drop(updates);
    let (found, ..) = search_once(&user, &[(&relay, "")], &accounts).await;
    assert!(found.search.unwrap().limited);
}

/// What a relay was asked for since the last call.
fn asked(relay: &TestRelay) -> Vec<Filter> {
    let filters = relay.filters();
    relay.log.filters.lock().unwrap().clear();
    filters
}

#[tokio::test]
async fn later_searches_ask_only_for_changes() {
    let now = Timestamp::now().as_secs();
    let user = Keys::generate();
    let [stays, leaves, joins] = <[Keys; 3]>::try_from(people(3)).unwrap();
    let lists = [&stays, &leaves].map(|keys| follow_list(keys, 10, &[&user]));
    let (relay, events) = store(lists.to_vec(), 100).await;
    let listed = [(&relay, "")];
    let folder = tempfile::tempdir().unwrap();
    let accounts = Accounts::at(folder.path());

    let (found, updates, _) = search_once(&user, &listed, &accounts).await;
    assert_eq!(found.followers, sorted([&stays, &leaves]));
    assert!(asked(&relay).iter().all(|filter| filter.since.is_none()));
    drop(updates);

    *events.lock().unwrap() = vec![
        follow_list(&stays, 10, &[&user]),
        follow_list(&leaves, now, &[&stays]),
        follow_list(&joins, now, &[&user]),
    ];
    let (found, updates, _) = search_once(&user, &listed, &accounts).await;
    assert_eq!(found.saved, sorted([&stays, &leaves]));
    assert_eq!(found.followers, sorted([&stays, &joins]));
    let recent = Timestamp::from_secs(now - 2 * 24 * 60 * 60);
    let filters = asked(&relay);
    assert!(filters.iter().any(is_search) && !filters.iter().all(is_search));
    assert!(filters.iter().all(|filter| filter.since > Some(recent)));
    drop(updates);

    // An old copy elsewhere does not bring anyone back, and a new relay is searched in full.
    let (other, _) = store(lists.to_vec(), 100).await;
    let both = [(&relay, ""), (&other, "")];
    let (found, updates, _) = search_once(&user, &both, &accounts).await;
    assert_eq!(found.saved, sorted([&stays, &joins]));
    assert_eq!(found.followers, sorted([&stays, &joins]));
    assert!(
        asked(&other)
            .iter()
            .any(|f| is_search(f) && f.since.is_none())
    );
    assert!(asked(&relay).iter().all(|filter| filter.since.is_some()));
    drop(updates);

    // After a week, everything is looked for again.
    let path = folder.path().join(user.public_key().to_hex());
    accounts
        .remove_all_except(Some(&user.public_key().to_hex()))
        .await
        .unwrap();
    let file = File::open(path.join("followers.sqlite3")).unwrap();
    let week = 7 * 24 * 60 * 60 + 60;
    file.execute("UPDATE relays SET full = full - ?1", [week])
        .unwrap();
    drop(file);
    let _ = search_once(&user, &listed, &accounts).await;
    assert!(
        asked(&relay)
            .iter()
            .any(|f| is_search(f) && f.since.is_none())
    );
}

#[tokio::test]
async fn a_failed_relay_is_searched_from_the_same_place_next_time() {
    let user = Keys::generate();
    let follower = Keys::generate();
    let lists = vec![follow_list(&follower, 10, &[&user])];
    let (good, _) = store(lists.clone(), 100).await;
    let dropping = TestRelay::start(Script::Drop(lists)).await;
    let refusing = TestRelay::start(Script::Refuse("blocked: too large")).await;
    let folder = tempfile::tempdir().unwrap();
    let accounts = Accounts::at(folder.path());

    let failing = [(&dropping, ""), (&refusing, "")];
    let (found, updates, _) = search_once(&user, &failing, &accounts).await;
    // What it did return is kept.
    assert_eq!(found.followers, sorted([&follower]));
    assert_eq!(found.search, Some(checked(0, 2)));
    drop(updates);
    for relay in [&dropping, &refusing] {
        asked(relay);
    }
    let all = [(&good, ""), (&dropping, ""), (&refusing, "")];
    let (found, ..) = search_once(&user, &all, &accounts).await;
    assert_eq!(found.search, Some(checked(1, 3)));
    for relay in [&dropping, &refusing] {
        let filters = asked(relay);
        assert!(!filters.is_empty());
        assert!(filters.iter().all(|f| is_search(f) && f.since.is_none()));
    }
}

#[tokio::test]
async fn without_relays_only_known_followers_are_reported() {
    let user = Keys::generate();
    let follower = Keys::generate();
    let (relay, _) = store(vec![follow_list(&follower, 10, &[&user])], 100).await;
    let folder = tempfile::tempdir().unwrap();
    let accounts = Accounts::at(folder.path());
    let (_, updates, _) = search_once(&user, &[(&relay, "")], &accounts).await;
    drop(updates);

    // Its newest list has nothing usable in it.
    let later = EventBuilder::new(Kind::RelayList, "")
        .custom_created_at(Timestamp::now() + Duration::from_mins(1))
        .finalize(&user)
        .unwrap();
    let sign_in = TestRelay::start(Script::Answer(vec![later])).await;
    let (mut updates, reader) = start_with(&user, &[&sign_in.url], &accounts).await;
    // The first search may be cut short by the change of relays.
    search(&mut updates, &reader).await;
    let found = search(&mut updates, &reader).await;
    assert_eq!(found.saved, sorted([&follower]));
    assert_eq!((found.followers, found.search), (found.saved, None));
}

#[tokio::test]
async fn signing_out_during_a_search_leaves_nothing_behind() {
    let user = Keys::generate();
    let lists: Vec<_> = (0..)
        .zip(people(30))
        .map(|(n, keys)| follow_list(&keys, 100 + n, &[&user]))
        .collect();
    let (relay, _) = store(lists, FEW).await;
    let sign_in = sign_in_relay(&user, &[(&relay, "")]).await;
    let folder = tempfile::tempdir().unwrap();
    let accounts = Accounts::at(folder.path());
    let (mut updates, reader) = start_with(&user, &[&sign_in.url], &accounts).await;
    let _ = reader.find_followers().unwrap();
    let mut batches = 0;
    while batches < 3 {
        batches += usize::from(matches!(next(&mut updates).await, Update::Followers { .. }));
    }
    let account = folder.path().join(user.public_key().to_hex());
    assert!(account.join("followers.sqlite3").exists());
    drop(updates);
    accounts.remove_all_except(None).await.unwrap();
    assert!(!account.exists());
}
