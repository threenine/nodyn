use nodyn_core::reader::{Reader, RelayRole};

use super::*;
use crate::people::tests::{event, reader};

pub type Answered = Result<u64, RelayFailure>;

pub fn relay(name: &str, role: RelayRole, connection: Connection) -> RelayState {
    RelayState {
        address: RelayAddress::parse(&format!("wss://{name}.example")).unwrap(),
        role,
        connection,
        results: 0,
        failure: None,
    }
}

/// Relays for the user's own notes, called `a`, `b` and so on.
pub fn write_relays(count: u8) -> Vec<RelayState> {
    (b'a'..b'a' + count)
        .map(|name| {
            let name = char::from(name).to_string();
            relay(&name, RelayRole::Both, Connection::Connected)
        })
        .collect()
}

pub fn refused() -> Answered {
    Err(RelayFailure::Refused("Visit evil.example".into()))
}

fn id(reader: &Reader) -> RequestId {
    reader.request_saved(Vec::new()).unwrap()
}

/// A check that is still running, after these answers from the first relays.
pub async fn running(relays: &[RelayState], answers: &[Answered]) -> Checking {
    running_for(NotesOf::User, relays, answers).await
}

/// The same, for either list of notes.
pub async fn running_for(of: NotesOf, relays: &[RelayState], answers: &[Answered]) -> Checking {
    let (_updates, reader) = reader().await;
    let mut checking = Checking::new(of);
    let notes = id(&reader);
    checking.start(Some(notes), [Some(id(&reader))]);
    for (relay, answer) in checking
        .asked(relays)
        .collect::<Vec<_>>()
        .into_iter()
        .zip(answers)
    {
        checking.answered(notes, relay.address.clone(), answer);
    }
    checking
}

/// The same, once it has finished.
pub async fn finished(
    relays: &[RelayState],
    answers: &[Answered],
    unavailable: Option<Unavailable>,
) -> Checking {
    let mut checking = running(relays, answers).await;
    finish(&mut checking, relays, unavailable);
    checking
}

/// Ends the running check. Returns the time to save.
pub fn finish(
    checking: &mut Checking,
    relays: &[RelayState],
    unavailable: Option<Unavailable>,
) -> Option<u64> {
    let mut time = None;
    for request in checking.unfinished.clone() {
        assert_eq!(time, None, "it ended early");
        time = checking.finished(request, relays, unavailable);
    }
    time
}

/// Starts another check while the outcome of the last is still known.
pub async fn again(checking: &mut Checking) {
    let (_updates, reader) = reader().await;
    // IDs count up for each reader.
    let ids: Vec<_> = (0..10).map(|_| id(&reader)).collect();
    checking.start(ids.last().copied(), []);
}

/// As if something was saved before.
pub fn with_saved(checking: &mut Checking) {
    checking.has_saved = true;
}

#[tokio::test]
async fn says_why_nothing_was_found_out() {
    let two = write_relays(2);
    let read_only = [relay("a", RelayRole::Read, Connection::Connected)];
    let unreachable = || Err(RelayFailure::Unreachable);
    let no_list = Unavailable::NoRelayList;
    for (relays, answers, unavailable, answered, problem) in [
        (&two[..], vec![Ok(0), Ok(3)], None, 2, None),
        (&two, vec![unreachable(), Ok(0)], None, 1, None),
        (
            &two,
            vec![unreachable(), Err(RelayFailure::TimedOut)],
            None,
            0,
            Some(Problem::Unreachable),
        ),
        (
            &two,
            vec![refused(), unreachable()],
            None,
            0,
            Some(Problem::Refused),
        ),
        (&read_only, vec![], None, 0, Some(Problem::NoWriteRelays)),
        (
            &[],
            vec![],
            Some(no_list),
            0,
            Some(Problem::Unavailable(no_list)),
        ),
    ] {
        let mut checking = running(relays, &answers).await;
        assert!(checking.is_running() && checking.outcome().is_none());
        let time = finish(&mut checking, relays, unavailable);
        let outcome = checking.outcome().unwrap();
        assert_eq!((outcome.answered, outcome.problem), (answered, problem));
        assert_eq!(outcome.relays, checking.asked(relays).count());
        // Only an answer makes anything more up to date.
        assert_eq!(time, (answered > 0).then_some(outcome.at));
        assert_eq!(checking.last_checked(), time);
    }
}

#[tokio::test]
async fn a_failed_check_keeps_the_time_of_the_last_good_one() {
    let relays = write_relays(1);
    let mut checking = running(&relays, &[Err(RelayFailure::Unreachable)]).await;
    checking.checked_before(5);
    assert_eq!(finish(&mut checking, &relays, None), None);
    assert_eq!(checking.last_checked(), Some(5));
}

#[tokio::test]
async fn each_relay_has_its_own_progress() {
    let mut relays = write_relays(6);
    relays[5].connection = Connection::Connecting;
    let answers = [
        Ok(0),
        Err(RelayFailure::Disconnected),
        Err(RelayFailure::TimedOut),
        refused(),
    ];
    let checking = running(&relays, &answers).await;
    let progress: Vec<_> = relays.iter().map(|r| checking.progress(r)).collect();
    assert_eq!(
        progress,
        [
            Progress::Checked,
            Progress::Unreachable,
            Progress::Silent,
            Progress::Refused,
            Progress::Checking,
            Progress::Connecting
        ]
    );
}

#[tokio::test]
async fn only_what_was_there_before_counts_as_saved() {
    let (_updates, reader) = reader().await;
    let user = crate::follows::tests::person(0);
    let (notes, other) = (id(&reader), id(&reader));
    let mut checking = Checking::default();
    checking.start(Some(notes), []);
    checking.saved(notes, &[event(user, RELAY_LIST, 1, "")]);
    checking.saved(other, &[event(user, 1, 1, "")]);
    assert!(!checking.has_saved());
    checking.saved(notes, &[event(user, 1, 1, "")]);
    assert!(checking.has_saved());
}

#[tokio::test]
async fn a_relay_that_comes_back_is_checked_at_most_once_a_minute() {
    let relays = write_relays(3);
    let answers = [Ok(0), Err(RelayFailure::Unreachable), refused()];
    let start = Instant::now();
    let mut checking = running(&relays, &answers).await;
    // Neither of these has anything new.
    checking.connected(&relays[0].address);
    checking.connected(&relays[2].address);
    checking.connected(&relays[1].address);
    // Not while a check is running.
    assert!(!checking.is_due(start));
    finish(&mut checking, &relays, None);
    assert!(checking.is_due(start));
    assert!(!checking.is_due(start + AUTOMATIC_EVERY));

    checking.connected(&relays[1].address);
    let almost = start + AUTOMATIC_EVERY.saturating_sub(Duration::from_secs(1));
    assert!(!checking.is_due(almost));
    assert!(checking.is_due(start + AUTOMATIC_EVERY));

    let mut checking = finished(&relays, &answers, None).await;
    for relay in [&relays[0], &relays[2]] {
        checking.connected(&relay.address);
    }
    assert!(!checking.is_due(start));
}

#[tokio::test]
async fn a_check_in_parts_needs_every_part_from_a_relay() {
    let (_updates, reader) = reader().await;
    let relays = write_relays(3);
    let mut checking = Checking::new(NotesOf::Followed);
    checking.start_in_parts(2);
    let parts = [id(&reader), id(&reader)];
    let timed_out = || Err(RelayFailure::TimedOut);
    for (part, answers) in parts
        .into_iter()
        .zip([[Ok(1), Ok(1), timed_out()], [Ok(0), timed_out(), Ok(0)]])
    {
        checking.sent(Some(part));
        for (relay, answer) in relays.iter().zip(&answers) {
            checking.answered(part, relay.address.clone(), answer);
        }
        // One that has answered only the first is not done yet.
        if part == parts[0] {
            assert_eq!(checking.progress(&relays[0]), Progress::Checking);
            assert_eq!(checking.finished(part, &relays, None), None);
            assert!(checking.is_running() && checking.outcome().is_none());
        }
    }
    assert_eq!(checking.progress(&relays[0]), Progress::Checked);
    assert_eq!(checking.progress(&relays[1]), Progress::Silent);
    assert!(checking.finished(parts[1], &relays, None).is_some());
    let outcome = checking.outcome().unwrap();
    assert_eq!((outcome.answered, outcome.relays), (1, 3));
    assert_eq!(outcome.problem, None);
}
