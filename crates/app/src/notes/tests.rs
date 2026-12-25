use std::time::Duration;

use jiff::civil::date;
use nodyn_core::reader::{ReaderSettings, Update};

use super::note::LONG;
use super::*;
use crate::people::tests::{Updates, reader};

pub fn user() -> PersonKey {
    PersonKey::from_hex(&"1".repeat(64)).unwrap()
}

pub fn person(byte: u8) -> PersonKey {
    PersonKey::from_hex(&format!("{byte:02x}").repeat(32)).unwrap()
}

pub fn event(id: u64, created_at: u64, content: &str) -> Event {
    Event {
        id: format!("{id:064x}"),
        author: user().to_hex(),
        created_at,
        kind: NOTE,
        tags: Vec::new(),
        content: content.into(),
        signature: String::new(),
    }
}

pub fn reply(id: u64, created_at: u64, to: &str, author: &str) -> Event {
    let tag = ["e", to, "", "reply", author].map(str::to_owned).to_vec();
    Event {
        tags: vec![tag],
        ..event(id, created_at, "A reply")
    }
}

/// People who have only a name.
pub fn named(names: &[(PersonKey, &str)], request: RequestId) -> People {
    let mut people = People::default();
    for (person, name) in names {
        let profile = format!(r#"{{"name":"{name}"}}"#);
        people.add(
            request,
            &crate::people::tests::event(*person, 0, 1, &profile),
        );
    }
    people
}

pub fn with(events: &[Event]) -> Notes {
    let mut notes = Notes::new(user());
    notes.add(events);
    notes
}

/// The times of the notes listed.
fn times(notes: &Notes, people: &People) -> Vec<u64> {
    notes
        .rows(people)
        .iter()
        .filter_map(|row| match row {
            Row::Note { index, .. } => Some(notes.note(*index).created_at),
            Row::Month(_) => None,
        })
        .collect()
}

#[test]
fn each_note_is_listed_once_newest_first() {
    let mut notes = with(&[event(1, 10, "a"), event(2, 30, "b")]);
    notes.add(&[event(2, 30, "b"), event(3, 20, "c")]);
    // From a third relay.
    notes.add(&[event(2, 30, "b")]);
    assert_eq!(times(&notes, &People::default()), [30, 20, 10]);
}

#[test]
fn only_the_users_notes_are_listed() {
    let mut other = event(1, 10, "a");
    other.author = person(9).to_hex();
    let mut profile = event(2, 20, "{}");
    profile.kind = 0;
    let notes = with(&[other, profile, event(3, 30, "c")]);
    assert_eq!(times(&notes, &People::default()), [30]);
}

#[test]
fn a_deleted_note_goes_and_stays_away() {
    let mut notes = with(&[event(1, 10, "a"), event(2, 20, "b")]);
    let id = |id| event(id, 0, "").id;
    notes.delete(&[id(1), id(3)]);
    assert_eq!(times(&notes, &People::default()), [20]);
    notes.add(&[event(1, 10, "a"), event(3, 30, "c")]);
    assert_eq!(times(&notes, &People::default()), [20]);
}

#[test]
fn replies_have_their_own_tab_and_say_who_they_answer() {
    let own = event(1, 10, "Mine");
    let (author, unknown) = (person(9), event(99, 0, "").id);
    let mut notes = with(&[
        own.clone(),
        reply(2, 20, &own.id, ""),
        reply(3, 30, &unknown, &author.to_hex()),
        reply(4, 40, &unknown, ""),
    ]);
    let people = People::default();
    assert_eq!(times(&notes, &people), [10]);
    notes.show(Tab::Replies);
    assert_eq!(times(&notes, &people), [40, 30, 20]);
    let answers: Vec<_> = notes.all.iter().map(|n| notes.answers(n)).collect();
    assert_eq!(
        answers,
        [
            Some(Answers::Unknown),
            Some(Answers::Person(author)),
            Some(Answers::User),
            None
        ]
    );
    assert_eq!(notes.people(), [author]);
}

#[tokio::test]
async fn search_covers_the_text_as_shown() {
    let (_updates, reader) = reader().await;
    let request = reader.request_saved(Vec::new()).unwrap();
    let friend = person(9);
    let people = named(&[(friend, "Sunniva Dahl")], request);
    let mut notes = with(&[
        event(1, 10, "Frost on the WINDOW"),
        event(2, 20, &format!("With nostr:{} today", friend.npub())),
        event(3, 30, "https://images.example.org/a.jpg"),
        event(4, 40, &format!("{} Llanfair", "a".repeat(LONG))),
    ]);
    for (query, expected) in [
        ("window", vec![10]),
        (" WINDOW ", vec![10]),
        ("sunniva dahl today", vec![20]),
        ("npub1", vec![]),
        ("images.example.org", vec![30]),
        // Past where a long note is cut.
        ("llanfair", vec![40]),
        ("nothing like it", vec![]),
        ("  ", vec![40, 30, 20, 10]),
    ] {
        notes.search(query.into());
        assert_eq!(times(&notes, &people), expected, "{query}");
    }
}

#[tokio::test]
async fn replies_are_found_by_who_they_answer() {
    let (_updates, reader) = reader().await;
    let friend = person(9);
    let people = named(
        &[(friend, "Sunniva Dahl")],
        reader.request_saved(Vec::new()).unwrap(),
    );
    let other = event(99, 0, "").id;
    let mut notes = with(&[
        reply(1, 10, &other, &friend.to_hex()),
        reply(2, 20, &other, ""),
    ]);
    notes.show(Tab::Replies);
    notes.search("sunniva".into());
    assert_eq!(times(&notes, &people), [10]);
}

/// The diary for some moments, as short lines of text.
fn lines(moments: &[u64], zone: &str) -> Vec<String> {
    let zone = TimeZone::get(zone).unwrap();
    diary(moments.iter().copied().enumerate(), &zone)
        .into_iter()
        .map(|row| match row {
            Row::Month(month) => month.strftime("%B %Y").to_string(),
            Row::Note { index, day, last } => {
                let day = day.map(|day| day.strftime("%a %-d ").to_string());
                let end = if last { " |" } else { "" };
                format!("{}#{index}{end}", day.unwrap_or_default())
            }
        })
        .collect()
}

fn at(day: jiff::civil::Date, hour: i8, minute: i8, zone: &str) -> u64 {
    let time = day.at(hour, minute, 0, 0).in_tz(zone).unwrap();
    time.timestamp().as_second().try_into().unwrap()
}

#[test]
fn days_and_months_follow_the_time_zone() {
    let moments = [
        at(date(2026, 12, 1), 0, 30, "UTC"),
        at(date(2026, 11, 30), 23, 30, "UTC"),
        at(date(2026, 11, 30), 22, 30, "UTC"),
        at(date(2025, 11, 30), 12, 0, "UTC"),
    ];
    assert_eq!(
        lines(&moments, "UTC"),
        [
            "December 2026",
            "Tue 1 #0 |",
            "November 2026",
            "Mon 30 #1",
            "#2 |",
            "November 2025",
            "Sun 30 #3 |"
        ]
    );
    // An hour ahead.
    assert_eq!(
        lines(&moments[..3], "Europe/Berlin"),
        [
            "December 2026",
            "Tue 1 #0",
            "#1 |",
            "November 2026",
            "Mon 30 #2 |"
        ]
    );
}

#[test]
fn a_clock_change_does_not_split_a_day() {
    // Clocks go back at 02:00 on this day, so it has 25 hours.
    let day = date(2026, 10, 25);
    let zone = "Europe/London";
    let moments = [
        at(day, 23, 59, zone),
        at(day, 1, 30, zone) + 3600,
        at(day, 1, 30, zone),
        at(day, 0, 0, zone),
        at(day, 0, 0, zone) - 1,
    ];
    assert_eq!(
        lines(&moments, zone),
        [
            "October 2026",
            "Sun 25 #0",
            "#1",
            "#2",
            "#3 |",
            "Sat 24 #4 |"
        ]
    );
}

#[test]
fn a_time_outside_the_calendar_is_listed_without_a_date() {
    let moments = [u64::MAX, at(date(2026, 12, 1), 12, 0, "UTC")];
    assert_eq!(
        lines(&moments, "UTC"),
        ["#0 |", "December 2026", "Tue 1 #1 |"]
    );
    assert_eq!(with(&[event(1, u64::MAX, "")]).note(0).time(), "");
}

/// Relays that hold some of the user's notes, and answer as real ones do.
struct Relays {
    /// The time of each note a relay has.
    held: Vec<Vec<u64>>,
    /// The most notes a relay returns, whatever it was asked for.
    cap: usize,
    /// How many pages have been asked for.
    pages: usize,
    _updates: Updates,
    reader: Reader,
}

impl Relays {
    async fn new(cap: usize, held: Vec<Vec<u64>>) -> Self {
        let (updates, reader) = reader().await;
        Self {
            held,
            cap,
            pages: 0,
            _updates: updates,
            reader,
        }
    }

    /// Answers the request in progress. False if there is none.
    fn answer(&mut self, notes: &mut Notes) -> bool {
        let Some(asked) = notes.requests().next() else {
            return false;
        };
        let (id, until) = (asked.id, asked.until);
        for held in &self.held {
            let mut found: Vec<u64> = held
                .iter()
                .copied()
                .filter(|time| until.is_none_or(|until| *time <= until))
                .collect();
            found.sort_unstable_by(|a, b| b.cmp(a));
            found.truncate(self.cap);
            let events: Vec<_> = found.iter().map(|time| event(*time, *time, "x")).collect();
            notes.add(&events);
            notes.answered(id, &Ok(events.len() as u64), found.last().copied());
        }
        self.pages += 1;
        assert!(self.pages < 200, "it never stops asking");
        notes.finished(id, Some(&self.reader));
        true
    }

    /// Scrolls to the end until nothing more comes.
    fn read_all(&mut self, notes: &mut Notes) -> Vec<u64> {
        notes.refresh(&self.reader).unwrap();
        while self.answer(notes) {
            let last = notes.rows(&People::default()).len().saturating_sub(1);
            notes.seen(last, Some(&self.reader));
        }
        times(notes, &People::default())
    }
}

#[tokio::test]
async fn paging_skips_nothing_when_relays_stop_at_different_dates() {
    // One has every note and the other only a few, so their pages end far apart.
    let dense: Vec<u64> = (1000..1100).collect();
    let sparse = vec![1099, 700, 600, 500, 400, 300, 200, 100];
    let mut all: Vec<u64> = [dense.clone(), sparse.clone()].concat();
    all.sort_unstable_by(|a, b| b.cmp(a));
    all.dedup();
    let mut relays = Relays::new(5, vec![dense, sparse, Vec::new()]).await;
    let mut notes = Notes::new(user());
    assert_eq!(relays.read_all(&mut notes), all);
    assert_eq!(notes.older, Older::None);

    // Nothing more is asked for until a refresh.
    let pages = relays.pages;
    notes.seen(0, Some(&relays.reader));
    assert!(!notes.is_looking() && relays.pages == pages);
}

#[tokio::test]
async fn paging_ends_when_many_notes_are_from_one_second() {
    let mut relays = Relays::new(3, vec![vec![50, 40, 40, 40, 40, 40, 30], vec![40]]).await;
    // Each has its own ID in `event`, so give the same ID to all of one second.
    assert_eq!(relays.read_all(&mut Notes::new(user())), [50, 40, 30]);
}

#[tokio::test]
async fn older_notes_wait_until_the_user_nears_the_end() {
    let mut relays = Relays::new(50, vec![(1..=500).collect()]).await;
    let mut notes = Notes::new(user());
    notes.refresh(&relays.reader).unwrap();
    assert!(relays.answer(&mut notes));
    assert!(!notes.is_looking(), "nothing has been scrolled yet");
    notes.seen(20, Some(&relays.reader));
    assert!(!notes.is_looking());
    notes.seen(45, Some(&relays.reader));
    assert!(notes.page.is_some());
    // One page at a time.
    let page = notes.page.as_ref().unwrap().id;
    notes.seen(46, Some(&relays.reader));
    assert_eq!(notes.page.as_ref().unwrap().id, page);
}

#[tokio::test]
async fn notes_missing_between_saved_ones_are_found_on_the_way() {
    // Saved long ago: 1 to 300. Written elsewhere since: 301 to 500.
    let mut relays = Relays::new(50, vec![(1..=500).collect()]).await;
    let saved: Vec<_> = (1..=300).map(|time| event(time, time, "x")).collect();
    let mut notes = with(&saved);
    notes.refresh(&relays.reader).unwrap();
    assert!(relays.answer(&mut notes));
    // The newest 50 are above the saved ones, with a gap between.
    notes.seen(60, Some(&relays.reader));
    while relays.answer(&mut notes) {
        notes.seen(150, Some(&relays.reader));
    }
    let times = times(&notes, &People::default());
    assert_eq!(times[..150], (351..=500).rev().collect::<Vec<_>>());
}

#[tokio::test]
async fn searching_asks_for_nothing_more() {
    let mut relays = Relays::new(50, vec![(1..=500).collect()]).await;
    let mut notes = Notes::new(user());
    notes.search("x".into());
    notes.refresh(&relays.reader).unwrap();
    assert!(relays.answer(&mut notes));
    notes.seen(49, Some(&relays.reader));
    assert!(!notes.is_looking());
    notes.search(String::new());
    notes.seen(49, Some(&relays.reader));
    assert!(notes.is_looking());
}

#[tokio::test]
async fn nothing_is_taken_as_the_end_when_no_relay_answers() {
    let (_updates, reader) = reader().await;
    let mut notes = with(&[event(1, 10, "a")]);
    let id = notes.refresh(&reader).unwrap();
    notes.answered(id, &Err(RelayFailure::TimedOut), None);
    notes.finished(id, Some(&reader));
    assert_eq!(notes.older, Older::Unknown);

    // One that failed part of the way through may have more.
    let id = notes.refresh(&reader).unwrap();
    notes.answered(id, &Err(RelayFailure::Disconnected), Some(10));
    notes.answered(id, &Ok(0), None);
    notes.finished(id, Some(&reader));
    assert_eq!(notes.older, Older::From(10));
    assert!(notes.is_looking());
}

#[tokio::test]
async fn a_long_note_is_shortened_until_asked_for() {
    let mut notes = with(&[event(1, 10, &"word ".repeat(1000)), event(2, 5, "short")]);
    let (long, short) = (notes.note(0).number, notes.note(1));
    assert!(notes.note(0).is_shortened() && !short.is_shortened());
    let length = |notes: &Notes| match notes.note(0).parts() {
        [Part::Text(text)] => text.chars().count(),
        other => panic!("{other:?}"),
    };
    assert!(length(&notes) <= LONG);
    notes.show_all(long);
    assert_eq!(length(&notes), 4999);
}

/// Every saved note is asked for once, from the store.
#[tokio::test]
async fn saved_notes_are_looked_for_first() {
    use cosmic::iced::futures::StreamExt;
    let settings = ReaderSettings::new(&user().to_hex(), []).unwrap();
    let accounts = nodyn_core::store::Accounts::at("/dev/null/nodyn");
    let mut updates = Box::pin(nodyn_core::reader::read(settings, accounts));
    let mut notes = Notes::new(user());
    let wait = Duration::from_secs(10);
    while let Some(update) = tokio::time::timeout(wait, updates.next()).await.unwrap() {
        match update {
            Update::Started(reader) => {
                notes.start(&reader);
                assert!(notes.is_looking());
            }
            Update::Finished(request) => {
                notes.finished(request, None);
                break;
            }
            _ => {}
        }
    }
    assert!(!notes.is_looking());
}
