use std::pin::Pin;

use cosmic::iced::futures::{Stream, StreamExt};
use nodyn_core::reader::{self, ReaderSettings, Update};
use nodyn_core::store::Accounts;

use super::*;

pub type Updates = Pin<Box<dyn Stream<Item = Update>>>;

/// A reader that takes requests, with no relay to send them to. It stops when the updates are
/// dropped.
pub async fn reader() -> (Updates, Reader) {
    let settings = ReaderSettings::new(&"1".repeat(64), []).unwrap();
    // No folder can be made there, so nothing is saved.
    let accounts = Accounts::at("/dev/null/nodyn");
    let mut updates: Updates = Box::pin(reader::read(settings, accounts));
    let Some(Update::Started(reader)) = updates.next().await else {
        panic!("the first update must be the reader");
    };
    (updates, reader)
}

pub fn event(author: PersonKey, kind: u16, created_at: u64, content: &str) -> Event {
    Event {
        id: format!("{kind}-{created_at}"),
        author: author.to_hex(),
        created_at,
        kind,
        tags: Vec::new(),
        content: content.into(),
        signature: String::new(),
    }
}

/// With this person's profile open, and all relays finished.
pub async fn with_open(person: PersonKey, profile: &str, note: Option<(u64, &str)>) -> People {
    let (_updates, reader) = reader().await;
    let mut people = People::default();
    people.open(Some(&reader), person);
    let latest = people.latest.as_ref().unwrap();
    let (notes, deletions) = (latest.notes.request, latest.deletions.request);
    people.add(notes.unwrap(), &event(person, PROFILE, 1, profile));
    if let Some((created_at, text)) = note {
        people.add(notes.unwrap(), &event(person, NOTE, created_at, text));
    }
    for request in [notes, deletions].into_iter().flatten() {
        people.answered(request, true);
        people.finished(request, None);
    }
    people
}

fn deletion(author: PersonKey, event: &str) -> Event {
    Event {
        tags: vec![vec!["e".into(), event.into()]],
        ..self::event(author, DELETION, 99, "")
    }
}

fn person(number: u32) -> PersonKey {
    PersonKey::from_hex(&format!("{number:064x}")).unwrap()
}

fn name(people: &People, number: u32) -> Option<&str> {
    people.profile(person(number)).and_then(Profile::name)
}

/// The requests for profiles in progress, oldest first.
fn requests(people: &People) -> Vec<RequestId> {
    let mut requests: Vec<_> = people.requests.keys().copied().collect();
    requests.sort_unstable();
    requests
}

#[tokio::test]
async fn people_are_asked_about_in_batches_and_once_until_a_refresh() {
    let (_updates, reader) = reader().await;
    let mut people = People::default();
    let everyone: Vec<_> = (0..250).map(person).collect();

    // Before reading starts, they wait.
    people.show(None, Place::List, everyone.clone());
    assert!(people.requests.is_empty());

    // The same person can be on screen twice.
    let twice = [everyone.clone(), everyone.clone()].concat();
    people.show(Some(&reader), Place::List, twice);
    let first = requests(&people);
    let mut sizes: Vec<_> = people.requests.values().map(|a| a.people.len()).collect();
    sizes.sort_unstable();
    assert_eq!(sizes, [50, 100, 100]);

    people.show(Some(&reader), Place::List, everyone.clone());
    // Still being asked about.
    people.refresh(&reader);
    assert_eq!(requests(&people), first);

    for request in first {
        people.answered(request, true);
        people.finished(request, None);
    }
    people.show(Some(&reader), Place::List, everyone);
    assert!(people.requests.is_empty());
    people.refresh(&reader);
    assert_eq!(people.requests.len(), 3);
}

#[tokio::test]
async fn people_are_asked_about_again_if_no_relay_answered() {
    let (_updates, reader) = reader().await;
    let mut people = People::default();
    people.show(Some(&reader), Place::List, vec![person(1)]);
    let request = requests(&people)[0];
    people.answered(request, false);
    people.finished(request, None);
    // Not while they stay on screen, or it would never stop asking.
    people.show(Some(&reader), Place::List, vec![person(1)]);
    assert!(people.requests.is_empty());
    people.show(Some(&reader), Place::List, vec![]);
    people.show(Some(&reader), Place::List, vec![person(1)]);
    assert_eq!(people.requests.len(), 1);
}

#[tokio::test]
async fn the_newest_profile_is_kept_until_it_is_deleted() {
    let (_updates, reader) = reader().await;
    let mut people = People::default();
    people.show(Some(&reader), Place::List, vec![person(1)]);
    let request = requests(&people)[0];
    for (created_at, content, expected) in [
        (20, r#"{"name":"new"}"#, "new"),
        (10, r#"{"name":"old"}"#, "new"),
        (30, r#"{"name":"newest"}"#, "newest"),
    ] {
        people.add(request, &event(person(1), PROFILE, created_at, content));
        assert_eq!(name(&people, 1), Some(expected));
    }
    // Made in the same second. The lowest ID counts as newest, whichever comes first.
    let mut same = event(person(1), PROFILE, 30, r#"{"name":"higher"}"#);
    same.id = "9".into();
    people.add(request, &same);
    assert_eq!(name(&people, 1), Some("newest"));
    same.id = "0-3".into();
    same.content = r#"{"name":"lower"}"#.into();
    people.add(request, &same);
    assert_eq!(name(&people, 1), Some("lower"));

    people.add(
        request,
        &event(person(2), PROFILE, 1, r#"{"name":"other"}"#),
    );
    people.delete(&["0-3".into()]);
    assert_eq!(name(&people, 1), None);
    assert_eq!(name(&people, 2), Some("other"));
}

/// Opens a profile, and returns the requests for its notes and deletions.
fn open(people: &mut People, reader: &Reader, number: u32) -> (RequestId, RequestId) {
    people.open(Some(reader), person(number));
    let latest = people.latest.as_ref().unwrap();
    (
        latest.notes.request.unwrap(),
        latest.deletions.request.unwrap(),
    )
}

fn note(text: &str, created_at: u64) -> Latest<'_> {
    Latest::Note { text, created_at }
}

#[tokio::test]
async fn the_latest_note_is_the_newest_that_is_not_deleted() {
    let (_updates, reader) = reader().await;
    let mut people = People::default();
    let (notes, deletions) = open(&mut people, &reader, 1);
    for (created_at, text) in [(10, "older"), (30, "deleted"), (20, "newer"), (40, " \n")] {
        people.add(notes, &event(person(1), NOTE, created_at, text));
    }
    // Shown only once it is known what has been deleted.
    assert_eq!(people.latest(), Latest::Looking);
    people.add(deletions, &deletion(person(1), "1-30"));
    people.answered(deletions, true);
    assert_eq!(people.latest(), note("newer", 20));

    // A refresh keeps showing it.
    people.refresh(&reader);
    people.finished(notes, None);
    let deletions = people.latest.as_ref().unwrap().deletions.request.unwrap();
    people.answered(deletions, true);
    assert_eq!(people.latest(), note("newer", 20));
}

#[tokio::test]
async fn no_note_is_not_the_same_as_no_answer() {
    let (_updates, reader) = reader().await;
    let mut people = People::default();
    for (answered, expected) in [(true, Latest::None), (false, Latest::Unreachable)] {
        let (notes, deletions) = open(&mut people, &reader, 1);
        assert_eq!(people.latest(), Latest::Looking);
        for request in [notes, deletions] {
            people.answered(request, answered);
            people.finished(request, None);
        }
        assert_eq!(people.latest(), expected);
    }
}

#[tokio::test]
async fn answers_for_a_closed_profile_are_ignored() {
    let (_updates, reader) = reader().await;
    let mut people = People::default();
    let (notes, deletions) = open(&mut people, &reader, 1);
    people.close();
    let (_, second_deletions) = open(&mut people, &reader, 2);
    people.add(notes, &event(person(1), NOTE, 10, "late"));
    for request in [notes, deletions] {
        people.answered(request, true);
        people.finished(request, None);
    }
    people.answered(second_deletions, true);
    assert_eq!(people.latest(), Latest::Looking);
}

#[test]
fn notes_dated_in_the_future_are_not_asked_for() {
    let [notes, deletions] = LatestNote::new(person(1)).requests(50);
    assert_eq!((notes.kinds, notes.until), (vec![NOTE], Some(50)));
    assert_eq!((deletions.kinds, deletions.until), (vec![DELETION], None));
}

#[tokio::test]
async fn few_requests_run_at_once_and_all_are_sent_in_the_end() {
    let (_updates, reader) = reader().await;
    let mut people = People::default();
    let everyone: Vec<_> = (0..2000).map(person).collect();
    people.show(Some(&reader), Place::List, everyone.clone());
    let mut asked = Vec::new();
    let mut sent = 0;
    while people.is_looking() {
        assert!(people.requests.len() <= REQUESTS_AT_ONCE);
        let request = requests(&people)[0];
        asked.extend(people.requests[&request].people.clone());
        sent += 1;
        // Every other one is refused by every relay.
        people.answered(request, sent % 2 == 0);
        people.finished(request, Some(&reader));
    }
    assert_eq!(sent, 20);
    asked.sort_unstable();
    assert_eq!(asked, everyone);
}

#[tokio::test]
async fn whoever_is_on_screen_is_asked_about_first() {
    let (_updates, reader) = reader().await;
    let mut people = People::default();
    people.show(Some(&reader), Place::List, (0..2000).map(person).collect());
    people.show(Some(&reader), Place::List, vec![person(1999)]);
    let first = requests(&people)[0];
    people.finished(first, Some(&reader));
    let last = *requests(&people).last().unwrap();
    assert!(people.requests[&last].people.contains(&person(1999)));
}

#[tokio::test]
async fn one_place_does_not_replace_who_is_in_another() {
    let (_updates, reader) = reader().await;
    let mut people = People::default();
    people.show(Some(&reader), Place::Notes, vec![person(1)]);
    people.show(Some(&reader), Place::List, vec![person(2)]);
    for request in requests(&people) {
        people.answered(request, true);
        people.finished(request, Some(&reader));
    }
    people.refresh(&reader);
    let asked: HashSet<_> = people
        .requests
        .values()
        .flat_map(|asked| asked.people.clone())
        .collect();
    assert_eq!(asked, HashSet::from([person(1), person(2)]));
}

fn listing(count: u32) -> Listing {
    let mut listing = Listing::default();
    listing.set((0..count).map(person).collect());
    listing
}

#[test]
fn only_profiles_near_the_view_are_needed() {
    let mut listing = listing(2000);
    // Not until the list has been shown.
    assert!(listing.needed().is_empty() && listing.needed_beside().is_empty());
    for (seen, from, to) in [
        (0, 0, 100),
        (12, 0, 100),
        (70, 0, 200),
        (199, 100, 300),
        (1999, 1900, 2000),
    ] {
        listing.seen(0..seen + 1);
        assert_eq!(listing.needed().first(), Some(&person(from)), "{seen}");
        assert_eq!(listing.needed().last(), Some(&person(to - 1)), "{seen}");
    }
    assert!(listing.needed_beside().is_empty());
    listing.search("n".into());
    assert_eq!(listing.needed().len(), 2000);
    listing.search(" ".into());
    assert_eq!(listing.needed().len(), 100);
    // A shorter list may arrive before the view changes.
    listing.seen(1480..1501);
    listing.set(vec![person(1)]);
    assert!(listing.needed().is_empty());
}

#[tokio::test]
async fn search_finds_names_identifiers_and_descriptions() {
    let (_updates, reader) = reader().await;
    let mut people = People::default();
    people.show(Some(&reader), Place::List, vec![person(1)]);
    let request = requests(&people)[0];
    let mut listing = listing(4);
    let found = |listing: &mut Listing, people: &People, query: &str| {
        listing.search(query.into());
        listing.rows(people).to_vec()
    };
    assert_eq!(found(&mut listing, &people, "nerys"), []);

    let nerys = r#"{"name":"Nerys Pugh","nip05":"np@Example.org","about":"Type\nDesigner Éa"}"#;
    people.add(request, &event(person(1), PROFILE, 1, nerys));
    // The same search finds someone whose profile has arrived meanwhile.
    listing.changed();
    assert_eq!(listing.rows(&people), [person(1)]);
    for query in [" PUGH ", "@example", "designer", "éA"] {
        assert_eq!(found(&mut listing, &people, query), [person(1)], "{query}");
    }
    // Not across two of them, nor by public key.
    let npub = person(1).npub();
    for query in ["pugh np", "pughnp", &npub] {
        assert_eq!(found(&mut listing, &people, query), [], "{query}");
    }
    assert_eq!(found(&mut listing, &people, "  ").len(), 4);
}
