use super::*;
use crate::notes::tests::{event, person, reply, user};
use crate::people::tests::{Updates, reader};

/// A note by someone.
pub fn by(author: PersonKey, id: u64, created_at: u64, content: &str) -> Event {
    Event {
        author: author.to_hex(),
        ..event(id, created_at, content)
    }
}

fn deletion(author: PersonKey, ids: &[u64]) -> Event {
    let tag = |id: &u64| vec!["e".to_owned(), event(*id, 0, "").id];
    Event {
        kind: DELETION,
        tags: ids.iter().map(tag).collect(),
        ..by(author, 1_000_000, 1_000_000, "")
    }
}

fn set(people: &[PersonKey]) -> HashSet<PersonKey> {
    people.iter().copied().collect()
}

/// The feed of a user who follows these people.
pub fn following(people: &[PersonKey]) -> Feed {
    let mut feed = Feed::new(user());
    feed.follow(Some(&set(people)), None);
    feed
}

pub fn with(people: &[PersonKey], events: &[Event]) -> Feed {
    let mut feed = following(people);
    feed.add(events);
    feed
}

fn numbered(number: usize) -> PersonKey {
    PersonKey::from_hex(&format!("{number:064x}")).unwrap()
}

fn times(feed: &Feed) -> Vec<u64> {
    feed.rows()
        .iter()
        .filter_map(|row| match row {
            Row::Note { index, .. } => Some(feed.note(*index).note.created_at),
            Row::Day(_) => None,
        })
        .collect()
}

#[test]
fn only_notes_by_followed_people_are_listed_once_and_newest_first() {
    let (a, b, stranger) = (person(2), person(3), person(9));
    let mut feed = Feed::new(user());
    // Until the list is known, nobody is followed.
    feed.add(&[by(a, 9, 9, "early")]);
    // Following yourself changes nothing.
    feed.follow(Some(&set(&[a, b, user()])), None);
    let events = [
        by(a, 1, 10, "a"),
        by(b, 2, 30, "b"),
        by(stranger, 3, 40, "c"),
        event(4, 50, "the user's own"),
    ];
    for _relay in 0..3 {
        feed.add(&events);
    }
    feed.add(&[by(a, 5, 20, "d"), by(b, 6, now() + 3600, "from the future")]);
    assert_eq!(times(&feed), [30, 20, 10]);
}

#[test]
fn the_feed_follows_the_follow_list() {
    let (a, b) = (person(2), person(3));
    let events = [by(a, 1, 10, "a"), by(b, 2, 20, "b")];
    let mut feed = with(&[a, b], &events);
    feed.follow(Some(&set(&[a])), None);
    assert_eq!(times(&feed), [10]);
    feed.follow(Some(&set(&[a, b])), None);
    feed.add(&events);
    assert_eq!(times(&feed), [20, 10]);
    feed.follow(None, None);
    assert!(feed.is_empty() && !feed.follows_anyone());
    feed.follow(Some(&set(&[user()])), None);
    assert!(!feed.follows_anyone());
}

#[test]
fn a_deleted_note_goes_and_stays_away() {
    let (a, b) = (person(2), person(3));
    let mut feed = with(&[a, b], &[by(a, 1, 10, "a"), by(b, 2, 20, "b")]);
    // Someone else's is not theirs to delete.
    feed.add(&[deletion(a, &[1, 2, 3])]);
    assert_eq!(times(&feed), [20]);
    // Either may come first.
    feed.add(&[by(a, 1, 10, "a"), by(a, 3, 30, "c"), by(b, 4, 40, "d")]);
    assert_eq!(times(&feed), [40, 20]);
    feed.delete(&[event(4, 0, "").id]);
    assert_eq!(times(&feed), [20]);
}

#[test]
fn replies_have_their_own_tab_and_say_who_they_answer() {
    let (a, b) = (person(2), person(3));
    let unknown = event(99, 0, "").id;
    let own = by(a, 1, 10, "Mine");
    let answer = |id, to: &str, whom: &str| Event {
        author: a.to_hex(),
        ..reply(id, id * 10, to, whom)
    };
    let mut feed = with(
        &[a, b],
        &[
            own.clone(),
            answer(2, &own.id, ""),
            answer(3, &unknown, &user().to_hex()),
            answer(4, &unknown, &b.to_hex()),
            answer(5, &unknown, ""),
        ],
    );
    assert_eq!(times(&feed), [10]);
    feed.show(Tab::Replies, None);
    assert_eq!(times(&feed), [50, 40, 30, 20]);
    let answers: Vec<_> = feed.all.iter().map(|entry| feed.answers(entry)).collect();
    assert_eq!(
        answers,
        [
            Some(Answers::Unknown),
            Some(Answers::Person(b)),
            Some(Answers::User),
            Some(Answers::Person(a)),
            None
        ]
    );
    assert_eq!(set(&feed.people_near()), set(&[a, b]));
}

#[test]
fn names_are_needed_only_near_the_view() {
    let people: Vec<_> = (100..400).map(numbered).collect();
    let events: Vec<_> = (0..300)
        .map(|n| by(people[n], n as u64, 1000 - n as u64, "x"))
        .collect();
    let mut feed = with(&people, &events);
    assert_eq!(feed.people_near().first(), Some(&people[0]));
    assert!(feed.people_near().len() <= NEAR);
    feed.seen(0..201, None);
    let near = feed.people_near();
    assert!(near.contains(&people[200]) && !near.contains(&people[0]) && near.len() <= 2 * NEAR);
}

#[test]
fn days_follow_the_time_zone() {
    // 24 December 2026, 23:30 UTC, then an hour before and a day before.
    let late = 1_798_155_000;
    let days = |zone| {
        let notes = [u64::MAX, late, late - 3600, late - 86_400].into_iter();
        by_day(notes.enumerate(), &TimeZone::get(zone).unwrap())
            .into_iter()
            .map(|row| match row {
                Row::Day(day) => day.strftime("%-d").to_string(),
                Row::Note { index, last } => format!("#{index}{}", if last { " |" } else { "" }),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(days("UTC"), ["#0 |", "24", "#1", "#2 |", "23", "#3 |"]);
    assert_eq!(
        days("Europe/Berlin"),
        ["#0 |", "25", "#1 |", "24", "#2", "#3 |"]
    );
}

#[test]
fn a_note_in_the_feed_never_has_the_number_of_one_of_the_users_own() {
    let mut feed = with(&[person(2)], &[by(person(2), 1, 10, "x")]);
    let number = feed.note(0).note.number;
    let own = crate::notes::tests::with(&[event(2, 10, "y")]);
    assert_ne!(number, own.note(0).number);
    assert_eq!(feed.copy(number).as_deref(), Some("x"));
    assert_eq!(feed.copy(own.note(0).number), None);
}

/// Relays that hold some notes, and answer as real ones do.
struct Relays {
    /// Who wrote each note that a relay has, and when.
    held: Vec<Vec<(PersonKey, u64)>>,
    /// The most events a relay returns, whatever it was asked for.
    cap: usize,
    /// The request each group had, as it was answered.
    asked: Vec<(usize, u64)>,
    _updates: Updates,
    reader: Reader,
}

impl Relays {
    async fn new(cap: usize, held: Vec<Vec<(PersonKey, u64)>>) -> Self {
        let (updates, reader) = reader().await;
        Self {
            held,
            cap,
            asked: Vec::new(),
            _updates: updates,
            reader,
        }
    }

    /// Answers one request in progress, the last sent first. False if there is none.
    fn answer(&mut self, feed: &mut Feed) -> bool {
        let in_progress = feed.groups.iter().filter(|g| g.asked.is_some()).count();
        assert!(in_progress <= REQUESTS_AT_ONCE);
        let Some(index) = feed.groups.iter().rposition(|g| g.asked.is_some()) else {
            return false;
        };
        let group = &feed.groups[index];
        let people = group.people.clone();
        let (asked, _) = group.asked.as_ref().unwrap();
        let (id, until) = (asked.id, asked.until.unwrap());
        self.asked.push((index, until));
        assert!(self.asked.len() < 300, "it never stops asking");
        for (relay, held) in self.held.iter().enumerate() {
            let mut found: Vec<_> = held
                .iter()
                .copied()
                .filter(|(author, time)| *time <= until && people.contains(author))
                .collect();
            found.sort_unstable_by_key(|(_, time)| std::cmp::Reverse(*time));
            found.truncate(self.cap);
            let events: Vec<_> = found
                .iter()
                .map(|(a, time)| by(*a, *time, *time, "x"))
                .collect();
            feed.add(&events);
            let relay = RelayAddress::parse(&format!("wss://{relay}.example")).unwrap();
            let oldest = found.last().map(|(_, time)| *time);
            feed.answered(id, relay, &Ok(events.len() as u64), oldest);
        }
        feed.finished(id, &[], None, Some(&self.reader));
        true
    }

    /// Scrolls to the end until nothing more comes.
    fn read_all(&mut self, feed: &mut Feed) -> Vec<u64> {
        while self.answer(feed) {
            let last = feed.rows().len().saturating_sub(1);
            feed.seen(0..last + 1, Some(&self.reader));
        }
        times(feed)
    }
}

#[tokio::test]
async fn people_are_asked_about_in_groups_two_at_a_time() {
    let mut relays = Relays::new(50, vec![Vec::new()]).await;
    let people: Vec<_> = (100..1300).map(numbered).collect();
    let mut feed = following(&people);
    let sizes: Vec<_> = feed.groups.iter().map(|g| g.people.len()).collect();
    assert_eq!(sizes, [500, 500, 200]);
    let in_progress = |feed: &Feed| feed.groups.iter().filter(|g| g.asked.is_some()).count();

    // Not until the user opens it.
    feed.refresh(Some(&relays.reader));
    feed.seen(0..1, Some(&relays.reader));
    assert!(in_progress(&feed) == 0 && !feed.checking.is_running());
    feed.open(Some(&relays.reader));
    assert_eq!(in_progress(&feed), 2);
    assert!(relays.answer(&mut feed));
    // The third has begun, so the check is not over.
    assert!(in_progress(&feed) == 2 && feed.checking.is_running());
    assert!(relays.answer(&mut feed) && feed.checking.is_running());
    assert!(relays.answer(&mut feed) && !feed.checking.is_running());
    assert!(!feed.is_looking() && feed.checking.outcome().is_some());

    // Opening it again asks for nothing so soon after, but Refresh does.
    feed.open(Some(&relays.reader));
    assert!(!feed.is_looking());
    feed.refresh(Some(&relays.reader));
    assert!(feed.is_looking());
}

#[tokio::test]
async fn paging_skips_nothing_when_groups_and_relays_stop_at_different_dates() {
    // The first group has a note every second, the second only a few.
    let people: Vec<_> = (100..700).map(numbered).collect();
    let (busy, quiet) = (people[0], people[599]);
    let mut dense: Vec<_> = (1000..1100).map(|time| (busy, time)).collect();
    dense.push((quiet, 950));
    let sparse: Vec<_> = [1099, 900, 700, 500, 300, 100]
        .map(|time| (quiet, time + 10_000))
        .into_iter()
        .chain([(busy, 200), (quiet, 100)])
        .collect();
    let mut all: Vec<u64> = dense.iter().chain(&sparse).map(|(_, time)| *time).collect();
    all.sort_unstable_by(|a, b| b.cmp(a));
    let mut relays = Relays::new(5, vec![dense, sparse, Vec::new()]).await;
    let mut feed = following(&people);
    feed.open(Some(&relays.reader));
    assert_eq!(relays.read_all(&mut feed), all);

    // Nothing more is asked for until a refresh.
    let asked = relays.asked.len();
    feed.seen(0..1, Some(&relays.reader));
    assert!(!feed.is_looking() && relays.asked.len() == asked);
}

#[tokio::test]
async fn a_quiet_group_is_not_read_further_back_than_the_view() {
    let people: Vec<_> = (100..700).map(numbered).collect();
    let (busy, quiet) = (people[0], people[599]);
    let held = (10_000..10_500).map(|time| (busy, time));
    let old = (0..500).map(|time| (quiet, time));
    let mut relays = Relays::new(50, vec![held.chain(old).collect()]).await;
    let mut feed = following(&people);
    feed.open(Some(&relays.reader));
    while relays.answer(&mut feed) {
        // As far as the busy one goes, up to a point.
        let busy = times(&feed).iter().filter(|time| **time >= 10_000).count();
        feed.seen(0..(busy.min(200)) + 1, Some(&relays.reader));
    }
    // Each group's newest, then only the busy one.
    assert!(relays.asked.len() > 3);
    let quiet = relays.asked.iter().filter(|(group, _)| *group == 1);
    assert_eq!(quiet.count(), 1);
}

#[tokio::test]
async fn a_refresh_goes_on_from_where_reading_had_got_to() {
    let friend = person(2);
    let start = now() - 100_000;
    let old: Vec<_> = (0..500).map(|n| (friend, start + n * 100)).collect();
    let mut relays = Relays::new(50, vec![old]).await;
    let mut feed = following(&[friend]);
    feed.open(Some(&relays.reader));
    while relays.answer(&mut feed) {
        feed.seen(0..301, Some(&relays.reader));
    }
    let Older::From(bottom) = feed.groups[0].older else {
        panic!("there is more")
    };
    // More has been written since than fits in one page, and a relay had failed or not.
    for has_failed in [false, true] {
        feed.groups[0].has_failed = has_failed;
        feed.groups[0].older = Older::From(bottom);
        feed.groups[0].from = now() + 10_000;
        relays.asked.clear();
        feed.refresh(Some(&relays.reader));
        assert!(relays.answer(&mut feed));
        assert_eq!(feed.groups[0].older == Older::From(bottom), !has_failed);
        while relays.answer(&mut feed) {}
    }
    // Other relays may have other notes.
    feed.relays_changed(Some(&relays.reader));
    assert!(feed.groups[0].before.is_none());
}

#[tokio::test]
async fn nothing_is_taken_as_the_end_when_no_relay_answers() {
    let relays = Relays::new(1, Vec::new()).await;
    let mut feed = following(&[person(2)]);
    feed.open(Some(&relays.reader));
    let id = feed.groups[0].asked.as_ref().unwrap().0.id;
    let relay = RelayAddress::parse("wss://a.example").unwrap();
    feed.answered(id, relay, &Err(RelayFailure::TimedOut), None);
    assert_eq!(feed.finished(id, &[], None, Some(&relays.reader)), None);
    assert_eq!(feed.groups[0].older, Older::Unknown);
}

#[tokio::test]
async fn a_changed_follow_list_is_asked_about_at_once() {
    let relays = Relays::new(1, Vec::new()).await;
    let reader = Some(&relays.reader);
    let mut feed = following(&[person(2)]);
    feed.open(reader);
    let before = feed.checking.unfinished.clone();
    feed.follow(Some(&set(&[person(2)])), reader);
    assert_eq!(feed.checking.unfinished, before, "it is the same list");
    feed.follow(Some(&set(&[person(2), person(3)])), reader);
    assert_eq!(feed.checking.unfinished.len(), 1);
    assert_ne!(feed.checking.unfinished, before);
    feed.follow(None, reader);
    assert!(!feed.checking.is_running());
}
