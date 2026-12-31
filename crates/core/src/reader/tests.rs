//! Tests against relays on this computer.
//!
//! Most use [`TestRelay`], which can misbehave and records who connected and what they
//! asked. The SDK's own relay checks that Nodyn works with a real one.

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{SinkExt, Stream, StreamExt};
use nostr::prelude::{
    ClientMessage, Event as NostrEvent, EventBuilder, Filter, FinalizeEvent, Keys, Kind,
    MatchEventOptions, RelayMessage, Tag, Timestamp,
};
use nostr_sdk::local_relay::{LocalRelay, LocalRelayBuilderNip42};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::tungstenite::Message;

mod followers;
mod others;
mod picture;
mod reconnect;

use super::client::{Timeouts, read};
use super::*;
use crate::profile::Profile;

/// How long a test waits for something that should happen.
const PATIENCE: Duration = Duration::from_secs(10);

/// Short, but well above what a local relay needs.
const TIMEOUTS: Timeouts = Timeouts {
    lookup: Duration::from_millis(1500),
    connect: Duration::from_secs(1),
    answer: Duration::from_secs(1),
};

/// What a [`TestRelay`] does with each request.
#[derive(Clone)]
enum Script {
    /// Sends every one of these events, whether or not it matches, then finishes.
    Answer(Vec<NostrEvent>),
    /// Sends the newest of these events that match, up to its own limit, as real relays do.
    Store(Arc<Mutex<Vec<NostrEvent>>>, usize),
    /// Never answers.
    Silent,
    /// Closes the subscription with this message.
    Refuse(&'static str),
    /// Sends these events, then drops the connection.
    Drop(Vec<NostrEvent>),
    /// Accepts the TCP connection but never completes the WebSocket handshake.
    NoHandshake,
}

#[derive(Default)]
struct Log {
    connections: AtomicUsize,
    open: AtomicUsize,
    filters: Mutex<Vec<Filter>>,
}

struct TestRelay {
    url: String,
    log: Arc<Log>,
    _tasks: JoinSet<()>,
}

impl TestRelay {
    async fn start(script: Script) -> Self {
        Self::start_at("ws://127.0.0.1:0", script).await
    }

    /// Starts where another relay was, or could have been.
    async fn start_at(url: &str, script: Script) -> Self {
        let address = url.strip_prefix("ws://").unwrap();
        // Another relay that was dropped there takes a moment to stop.
        let deadline = Instant::now() + PATIENCE;
        let listener = loop {
            match TcpListener::bind(address).await {
                Ok(listener) => break listener,
                Err(error) => assert!(Instant::now() < deadline, "{error}"),
            }
            sleep(Duration::from_millis(10)).await;
        };
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let log = Arc::new(Log::default());
        let mut tasks = JoinSet::new();
        tasks.spawn({
            let log = log.clone();
            async move {
                let mut connections = JoinSet::new();
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    log.connections.fetch_add(1, Ordering::SeqCst);
                    log.open.fetch_add(1, Ordering::SeqCst);
                    let (script, log) = (script.clone(), log.clone());
                    connections.spawn(async move {
                        talk(stream, script, &log).await;
                        log.open.fetch_sub(1, Ordering::SeqCst);
                    });
                }
            }
        });
        Self {
            url,
            log,
            _tasks: tasks,
        }
    }

    fn connections(&self) -> usize {
        self.log.connections.load(Ordering::SeqCst)
    }

    fn open(&self) -> usize {
        self.log.open.load(Ordering::SeqCst)
    }

    /// The filters it was sent, leaving out relay list lookups.
    fn filters(&self) -> Vec<Filter> {
        let mut filters = self.log.filters.lock().unwrap().clone();
        filters.retain(|f| f.kinds != Some([Kind::RelayList].into()));
        filters
    }
}

/// Runs one connection until either side closes it.
async fn talk(stream: TcpStream, script: Script, log: &Log) {
    if matches!(script, Script::NoHandshake) {
        // Reading ends when the client gives up.
        let mut buffer = [0; 1024];
        loop {
            stream.readable().await.unwrap();
            match stream.try_read(&mut buffer) {
                Ok(0) => return,
                Err(e) if e.kind() != std::io::ErrorKind::WouldBlock => return,
                _ => {}
            }
        }
    }
    let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
        return;
    };
    while let Some(Ok(message)) = socket.next().await {
        let Message::Text(text) = message else {
            continue;
        };
        let Ok(ClientMessage::Req {
            subscription_id,
            filters,
        }) = ClientMessage::from_json(text.as_str())
        else {
            continue;
        };
        let filters: Vec<Filter> = filters
            .into_iter()
            .map(std::borrow::Cow::into_owned)
            .collect();
        log.filters.lock().unwrap().extend(filters.clone());
        let id = subscription_id.into_owned();
        let mut replies = Vec::new();
        match &script {
            Script::Answer(events) | Script::Drop(events) => {
                for event in events {
                    replies.push(RelayMessage::event(id.clone(), event.clone()));
                }
                if matches!(script, Script::Answer(_)) {
                    replies.push(RelayMessage::eose(id));
                }
            }
            Script::Store(events, most) => {
                let mut events = events.lock().unwrap().clone();
                events.retain(|e| filters[0].match_event(e, MatchEventOptions::new()));
                events.sort_by_key(|event| std::cmp::Reverse(event.created_at));
                events.truncate(filters[0].limit.unwrap_or(*most).min(*most));
                let events = events.into_iter();
                replies.extend(events.map(|event| RelayMessage::event(id.clone(), event)));
                replies.push(RelayMessage::eose(id));
            }
            Script::Refuse(message) => replies.push(RelayMessage::closed(id, *message)),
            Script::Silent | Script::NoHandshake => {}
        }
        for reply in replies {
            if socket.send(Message::text(reply.as_json())).await.is_err() {
                return;
            }
        }
        if matches!(script, Script::Drop(_)) {
            return;
        }
    }
}

type Updates = Pin<Box<dyn Stream<Item = Update> + Send>>;

/// Starts reading with nothing saved, and returns the handle from the first update.
async fn start(keys: &Keys, sign_in_relays: &[&str]) -> (Updates, Reader) {
    start_with(keys, sign_in_relays, &in_memory()).await
}

/// Starts reading with what is saved in `accounts`.
async fn start_with(
    keys: &Keys,
    sign_in_relays: &[&str],
    accounts: &Accounts,
) -> (Updates, Reader) {
    let settings =
        ReaderSettings::new(&keys.public_key().to_hex(), sign_in_relays.iter().copied()).unwrap();
    let mut updates: Updates = Box::pin(read(
        settings,
        accounts.clone(),
        TIMEOUTS,
        Network::default(),
    ));
    let Update::Started(reader) = next(&mut updates).await else {
        panic!("the first update must be the handle");
    };
    (updates, reader)
}

async fn next(updates: &mut Updates) -> Update {
    timeout(PATIENCE, updates.next())
        .await
        .expect("no update in time")
        .expect("the reader stopped")
}

/// Waits for the lookup to end.
async fn relays(updates: &mut Updates) -> Result<Vec<(String, RelayRole)>, Unavailable> {
    match next(updates).await {
        Update::Relays(states) => {
            for state in &states {
                assert_eq!(state.connection, Connection::Connecting);
                assert_eq!((state.results, &state.failure), (0, &None));
            }
            Ok(states
                .into_iter()
                .map(|s| (s.address.to_string(), s.role))
                .collect())
        }
        Update::Unavailable(reason) => Err(reason),
        other => panic!("unexpected {other:?}"),
    }
}

/// Everything reported about one request.
#[derive(Default)]
struct Answer {
    /// From the store, if that was reported.
    saved: Option<Vec<Event>>,
    /// From relays.
    events: Vec<Event>,
    relays: Vec<(String, Result<u64, RelayFailure>)>,
    oldest: Vec<Option<u64>>,
    deleted: Vec<String>,
    /// The last state reported for each relay that changed.
    states: Vec<RelayState>,
    first_event: Option<Instant>,
}

impl Answer {
    fn from(&self, relay: &TestRelay) -> &Result<u64, RelayFailure> {
        &self.relays.iter().find(|(r, _)| *r == relay.url).unwrap().1
    }

    fn state(&self, relay: &TestRelay) -> &RelayState {
        self.states
            .iter()
            .find(|s| s.address.as_str() == relay.url)
            .unwrap()
    }
}

/// Collects updates until `id` is finished.
async fn finish(updates: &mut Updates, id: RequestId) -> Answer {
    let mut answer = Answer::default();
    loop {
        match next(updates).await {
            Update::Saved { request, events } if request == id => {
                assert!(answer.saved.is_none() && answer.events.is_empty());
                answer.saved = Some(events);
            }
            Update::Deleted(ids) => answer.deleted.extend(ids),
            Update::Event { request, event } if request == id => {
                answer.first_event.get_or_insert_with(Instant::now);
                answer.events.push(*event);
            }
            Update::Answered {
                request,
                relay,
                result,
                oldest,
            } if request == id => {
                answer.relays.push((relay.to_string(), result));
                answer.oldest.push(oldest);
            }
            Update::Relay(state) => {
                answer.states.retain(|s| s.address != state.address);
                answer.states.push(state);
            }
            Update::Finished(request) if request == id => return answer,
            _ => {}
        }
    }
}

async fn eventually(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        sleep(Duration::from_millis(10)).await;
    }
}

fn list(keys: &Keys, relays: &[(&str, &str)]) -> NostrEvent {
    EventBuilder::new(Kind::RelayList, "")
        .tags(
            relays
                .iter()
                .map(|(url, marker)| Tag::parse(["r", *url, *marker]).unwrap()),
        )
        .finalize(keys)
        .unwrap()
}

fn note(keys: &Keys, text: &str) -> NostrEvent {
    EventBuilder::new(Kind::TextNote, text)
        .finalize(keys)
        .unwrap()
}

fn mention(author: &Keys, user: &Keys) -> NostrEvent {
    EventBuilder::new(Kind::TextNote, "hello")
        .tag(Tag::public_key(user.public_key()))
        .finalize(author)
        .unwrap()
}

fn notes(about: About) -> Request {
    Request {
        about,
        kinds: vec![1],
        limit: 50,
        until: None,
    }
}

/// A sign-in relay holding a list of `relays`.
async fn sign_in_relay(keys: &Keys, relays: &[(&TestRelay, &str)]) -> TestRelay {
    let relays: Vec<_> = relays.iter().map(|(r, m)| (r.url.as_str(), *m)).collect();
    TestRelay::start(Script::Answer(vec![list(keys, &relays)])).await
}

/// Accounts with no folder, so nothing outlives the reader.
fn in_memory() -> Accounts {
    Accounts::none()
}

/// An address nothing listens on.
async fn offline() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    format!("ws://{}", listener.local_addr().unwrap())
}

#[tokio::test]
async fn reads_only_from_the_listed_relays() {
    let keys = Keys::generate();
    let listed = TestRelay::start(Script::Answer(vec![])).await;
    let unlisted = TestRelay::start(Script::Answer(vec![])).await;
    // An older list, which must not be used.
    let old = EventBuilder::new(Kind::RelayList, "")
        .tag(Tag::parse(["r", unlisted.url.as_str()]).unwrap())
        .custom_created_at(Timestamp::from_secs(1))
        .finalize(&keys)
        .unwrap();
    let stale = TestRelay::start(Script::Answer(vec![old])).await;
    let current = sign_in_relay(&keys, &[(&listed, "write")]).await;

    let (mut updates, reader) = start(&keys, &[&stale.url, &current.url]).await;
    assert_eq!(
        relays(&mut updates).await,
        Ok(vec![(listed.url.clone(), RelayRole::Write)])
    );
    let id = reader.request(notes(About::FromUser)).unwrap();
    finish(&mut updates, id).await;

    assert_eq!(listed.open(), 1);
    assert_eq!(unlisted.connections(), 0);
    // The sign-in relays were used once and are not kept.
    eventually("sign-in relays disconnected", || {
        stale.open() + current.open() == 0
    })
    .await;
    assert_eq!((stale.connections(), current.connections()), (1, 1));
}

#[tokio::test]
async fn a_sign_in_relay_in_the_list_is_kept() {
    let keys = Keys::generate();
    // The SDK's relay, because its address must be known before its list is written.
    let relay = LocalRelay::new();
    relay.run().await.unwrap();
    let url = relay.url().await.to_string();
    relay.add_event(list(&keys, &[(&url, "")])).await.unwrap();
    let own = note(&keys, "mine");
    let other = Keys::generate();
    let tagged = mention(&other, &keys);
    for event in [own.clone(), tagged.clone(), note(&other, "unrelated")] {
        relay.add_event(event).await.unwrap();
    }

    let (mut updates, reader) = start(&keys, &[&url]).await;
    assert_eq!(
        relays(&mut updates).await,
        Ok(vec![(url.trim_end_matches('/').into(), RelayRole::Both)])
    );
    for (about, expected) in [(About::FromUser, own), (About::MentioningUser, tagged)] {
        let id = reader.request(notes(about)).unwrap();
        let answer = finish(&mut updates, id).await;
        assert_eq!(answer.events, [Event::from_nostr(expected)]);
        assert_eq!(answer.relays[0].1, Ok(1));
    }
}

#[tokio::test]
async fn the_saved_feed_contacts_no_relay() {
    let [keys, friend, stranger] = [(); 3].map(|()| Keys::generate());
    let follows = EventBuilder::new(Kind::ContactList, "")
        .tag(Tag::public_key(friend.public_key()))
        .finalize(&keys)
        .unwrap();
    let theirs = note(&friend, "from a friend");
    let events = vec![follows, theirs.clone(), note(&stranger, "from a stranger")];
    let relay = TestRelay::start(Script::Store(Arc::new(Mutex::new(events)), 100)).await;
    let sign_in = sign_in_relay(&keys, &[(&relay, "")]).await;
    let folder = tempfile::tempdir().unwrap();
    let accounts = Accounts::at(folder.path());

    let (mut updates, reader) = start_with(&keys, &[&sign_in.url], &accounts).await;
    let list = Request {
        kinds: vec![3],
        ..notes(About::FromUser)
    };
    let id = reader.request(list).unwrap();
    finish(&mut updates, id).await;
    let everyone = [&friend, &stranger].map(|k| PersonKey::from_nostr(k.public_key()));
    let id = reader.request(notes(About::FromPeople(everyone.to_vec())));
    assert_eq!(finish(&mut updates, id.unwrap()).await.events.len(), 2);
    let asked = relay.filters().len();
    let id = reader.request_saved_feed().unwrap();
    let answer = finish(&mut updates, id).await;
    assert_eq!(answer.saved, Some(vec![Event::from_nostr(theirs)]));
    assert!(answer.relays.is_empty());
    assert_eq!(relay.filters().len(), asked);
}

#[tokio::test]
async fn no_list_is_not_the_same_as_no_answer() {
    let keys = Keys::generate();
    let empty = TestRelay::start(Script::Answer(vec![])).await;
    let silent = TestRelay::start(Script::Silent).await;
    let refusing = TestRelay::start(Script::Refuse("blocked: signing only")).await;
    let hanging = TestRelay::start(Script::NoHandshake).await;
    let offline = offline().await;

    let (mut updates, reader) = start(&keys, &[&empty.url, &silent.url, &offline]).await;
    // Asked before it is known that there is no list.
    let early = reader.request(notes(About::FromUser)).unwrap();
    assert!(matches!(next(&mut updates).await, Update::Saved { .. }));
    assert_eq!(relays(&mut updates).await, Err(Unavailable::NoRelayList));
    let late = reader.request(notes(About::FromUser)).unwrap();
    for id in [early, late] {
        assert!(finish(&mut updates, id).await.relays.is_empty());
    }

    let all = [&silent.url, &refusing.url, &hanging.url, offline.as_str()];
    let (mut updates, _) = start(&keys, &all).await;
    assert_eq!(
        relays(&mut updates).await,
        Err(Unavailable::SignInRelaysUnreachable)
    );

    let (mut updates, _) = start(&keys, &[]).await;
    assert_eq!(
        relays(&mut updates).await,
        Err(Unavailable::SignInRelaysUnreachable)
    );
}

#[tokio::test]
async fn a_list_without_usable_relays_is_reported() {
    let keys = Keys::generate();
    let events = vec![list(&keys, &[("https://not-a-relay.example", "read")])];
    let relay = TestRelay::start(Script::Answer(events)).await;
    let (mut updates, _) = start(&keys, &[&relay.url]).await;
    assert_eq!(relays(&mut updates).await, Err(Unavailable::NoUsableRelays));
}

#[tokio::test]
async fn someone_elses_or_a_forged_list_is_not_used() {
    let keys = Keys::generate();
    let theirs = list(&Keys::generate(), &[("wss://a.example", "")]);
    let mut forged = list(&keys, &[("wss://b.example", "")]);
    forged.sig = theirs.sig;
    let relay = TestRelay::start(Script::Answer(vec![theirs, forged])).await;
    let (mut updates, _) = start(&keys, &[&relay.url]).await;
    assert_eq!(relays(&mut updates).await, Err(Unavailable::NoRelayList));
}

#[tokio::test]
async fn a_list_counts_even_if_the_relay_never_finishes() {
    let keys = Keys::generate();
    let events = vec![list(&keys, &[("ws://127.0.0.1:1", "")])];
    let relay = TestRelay::start(Script::Drop(events)).await;
    let (mut updates, _) = start(&keys, &[&relay.url]).await;
    assert_eq!(
        relays(&mut updates).await,
        Ok(vec![("ws://127.0.0.1:1".into(), RelayRole::Both)])
    );
}

#[tokio::test]
async fn each_request_goes_to_the_relays_with_its_role() {
    let keys = Keys::generate();
    let read = TestRelay::start(Script::Answer(vec![])).await;
    let write = TestRelay::start(Script::Answer(vec![])).await;
    let both = TestRelay::start(Script::Answer(vec![])).await;
    let sign_in = sign_in_relay(&keys, &[(&read, "read"), (&write, "write"), (&both, "")]).await;
    let (mut updates, reader) = start(&keys, &[&sign_in.url]).await;

    let from = Request {
        until: Some(1_700_000_000),
        ..notes(About::FromUser)
    };
    // Asked before the list is found, so this also checks that requests wait for it.
    let ids = [from, notes(About::MentioningUser)].map(|r| reader.request(r).unwrap());
    let mut answers = Vec::new();
    let mut finished = 0;
    while finished < ids.len() {
        match next(&mut updates).await {
            Update::Answered { request, relay, .. } => answers.push((request, relay.to_string())),
            Update::Finished(_) => finished += 1,
            _ => {}
        }
    }
    for (id, relays) in ids.into_iter().zip([[&write, &both], [&read, &both]]) {
        for relay in relays {
            assert!(answers.contains(&(id, relay.url.clone())), "{answers:?}");
        }
    }
    assert_eq!(answers.len(), 4);

    let from = Filter::new()
        .author(keys.public_key())
        .kind(Kind::TextNote)
        .limit(50)
        .until(Timestamp::from_secs(1_700_000_000));
    let about = Filter::new()
        .pubkey(keys.public_key())
        .kind(Kind::TextNote)
        .limit(50);
    assert_eq!(write.filters(), std::slice::from_ref(&from));
    assert_eq!(read.filters(), std::slice::from_ref(&about));
    let mut filters = both.filters();
    filters.sort_by_key(|f| f.authors.is_none());
    assert_eq!(filters, [from, about]);
}

#[tokio::test]
async fn a_request_no_relay_can_answer_finishes() {
    let keys = Keys::generate();
    let relay = TestRelay::start(Script::Answer(vec![])).await;
    let sign_in = sign_in_relay(&keys, &[(&relay, "read")]).await;
    let (mut updates, reader) = start(&keys, &[&sign_in.url]).await;
    let id = reader.request(notes(About::FromUser)).unwrap();
    let answer = finish(&mut updates, id).await;
    assert!(answer.relays.is_empty() && answer.events.is_empty());
    assert!(relay.filters().is_empty());
}

#[tokio::test]
async fn slow_and_failed_relays_do_not_delay_the_others() {
    let keys = Keys::generate();
    let good = TestRelay::start(Script::Answer(vec![note(&keys, "hi")])).await;
    let silent = TestRelay::start(Script::Silent).await;
    let hanging = TestRelay::start(Script::NoHandshake).await;
    let refusing = TestRelay::start(Script::Refuse("auth-required: sign in first")).await;
    let dropping = TestRelay::start(Script::Drop(vec![])).await;
    let listed = [&silent, &hanging, &refusing, &dropping, &good].map(|r| (r, ""));
    let sign_in = sign_in_relay(&keys, &listed).await;

    let (mut updates, reader) = start(&keys, &[&sign_in.url]).await;
    relays(&mut updates).await.unwrap();
    let asked = Instant::now();
    let id = reader.request(notes(About::FromUser)).unwrap();
    let answer = finish(&mut updates, id).await;
    let waited = answer.first_event.unwrap() - asked;
    assert!(waited < TIMEOUTS.answer, "{waited:?}");

    assert_eq!(answer.from(&good), &Ok(1));
    assert_eq!(answer.from(&silent), &Err(RelayFailure::TimedOut));
    assert_eq!(answer.from(&hanging), &Err(RelayFailure::Unreachable));
    assert_eq!(answer.from(&dropping), &Err(RelayFailure::Disconnected));
    let refused = RelayFailure::Refused("auth-required: sign in first".into());
    assert_eq!(answer.from(&refusing), &Err(refused.clone()));

    let state = answer.state(&good);
    assert_eq!(state.connection, Connection::Connected);
    assert_eq!((state.results, &state.failure), (1, &None));
    assert_eq!(answer.state(&refusing).failure, Some(refused));
    assert_eq!(answer.state(&dropping).connection, Connection::Disconnected);
}

#[tokio::test]
async fn a_relay_that_wants_sign_in_is_reported_as_refusing() {
    let keys = Keys::generate();
    let relay = LocalRelay::builder()
        .nip42(LocalRelayBuilderNip42::read())
        .build();
    relay.run().await.unwrap();
    let url = relay.url().await.to_string();
    let events = vec![list(&keys, &[(&url, "")])];
    let sign_in = TestRelay::start(Script::Answer(events)).await;

    let (mut updates, reader) = start(&keys, &[&sign_in.url]).await;
    let id = reader.request(notes(About::FromUser)).unwrap();
    let answer = finish(&mut updates, id).await;
    assert!(
        matches!(&answer.relays[0].1, Err(RelayFailure::Refused(m)) if m.starts_with("auth-required")),
        "{:?}",
        answer.relays
    );
}

#[tokio::test]
async fn duplicates_are_sent_once_but_counted_for_each_relay() {
    let keys = Keys::generate();
    let (shared, extra) = (note(&keys, "shared"), note(&keys, "extra"));
    let first = TestRelay::start(Script::Answer(vec![shared.clone(), shared.clone()])).await;
    let second = TestRelay::start(Script::Answer(vec![shared.clone(), extra.clone()])).await;
    let sign_in = sign_in_relay(&keys, &[(&first, ""), (&second, "")]).await;
    let (mut updates, reader) = start(&keys, &[&sign_in.url]).await;

    // The second request is a new question, so it gets a full answer: from the store.
    for results in [1, 2] {
        let id = reader.request(notes(About::FromUser)).unwrap();
        let answer = finish(&mut updates, id).await;
        let (saved, new) = (answer.saved.as_ref().unwrap(), &answer.events);
        assert!(saved.is_empty() || new.is_empty());
        let mut ids: Vec<_> = saved.iter().chain(new).map(|e| e.id.clone()).collect();
        ids.sort();
        let mut expected = vec![shared.id.to_hex(), extra.id.to_hex()];
        expected.sort();
        assert_eq!(ids, expected);
        assert_eq!(answer.from(&first), &Ok(1));
        assert_eq!(answer.from(&second), &Ok(2));
        assert_eq!(answer.state(&first).results, results);
        assert_eq!(answer.state(&second).results, 2 * results);
    }
}

#[tokio::test]
async fn invalid_and_unrequested_events_are_dropped() {
    let keys = Keys::generate();
    let good = note(&keys, "good");
    let mut wrong_id = note(&keys, "original");
    wrong_id.content = "changed".into();
    let mut wrong_signature = note(&keys, "badly signed");
    wrong_signature.sig = good.sig;
    let relay = TestRelay::start(Script::Answer(vec![
        wrong_id,
        wrong_signature,
        note(&Keys::generate(), "wrong author"),
        EventBuilder::new(Kind::Metadata, "{}")
            .finalize(&keys)
            .unwrap(),
        good.clone(),
    ]))
    .await;
    let sign_in = sign_in_relay(&keys, &[(&relay, "")]).await;
    let (mut updates, reader) = start(&keys, &[&sign_in.url]).await;
    let id = reader.request(notes(About::FromUser)).unwrap();
    let answer = finish(&mut updates, id).await;
    assert_eq!(answer.events, [Event::from_nostr(good)]);
    assert_eq!(answer.from(&relay), &Ok(1));
}

#[tokio::test]
async fn stopping_during_lookup_closes_every_connection() {
    let keys = Keys::generate();
    let silent = TestRelay::start(Script::Silent).await;
    let hanging = TestRelay::start(Script::NoHandshake).await;
    let (mut updates, _reader) = start(&keys, &[&silent.url, &hanging.url]).await;
    let waiting = timeout(Duration::from_millis(300), updates.next()).await;
    assert!(waiting.is_err(), "the lookup must still be running");
    assert_eq!((silent.open(), hanging.open()), (1, 1));

    drop(updates);
    // Sooner than any timeout could do it.
    let stopped = Instant::now();
    eventually("connections closed", || silent.open() + hanging.open() == 0).await;
    assert!(stopped.elapsed() < Duration::from_millis(500));
}

#[tokio::test]
async fn stopping_while_reading_closes_every_connection() {
    let keys = Keys::generate();
    let good = TestRelay::start(Script::Answer(vec![])).await;
    let silent = TestRelay::start(Script::Silent).await;
    let hanging = TestRelay::start(Script::NoHandshake).await;
    let listed = [(&good, ""), (&silent, ""), (&hanging, "")];
    let sign_in = sign_in_relay(&keys, &listed).await;
    let (mut updates, reader) = start(&keys, &[&sign_in.url]).await;
    relays(&mut updates).await.unwrap();
    let _id = reader.request(notes(About::FromUser));
    eventually("a request in progress", || silent.filters().len() == 1).await;
    eventually("all connected", || {
        good.open() + silent.open() + hanging.open() == 3
    })
    .await;

    drop(updates);
    let stopped = Instant::now();
    eventually("connections closed", || {
        good.open() + silent.open() + hanging.open() == 0
    })
    .await;
    assert!(stopped.elapsed() < Duration::from_millis(500));
    eventually("requests refused", || {
        reader.request(notes(About::FromUser)).is_none()
    })
    .await;
}

fn at(keys: &Keys, kind: Kind, time: u64, content: &str) -> NostrEvent {
    EventBuilder::new(kind, content)
        .custom_created_at(Timestamp::from_secs(time))
        .finalize(keys)
        .unwrap()
}

fn own(kinds: &[u16]) -> Request {
    Request {
        kinds: kinds.to_vec(),
        ..notes(About::FromUser)
    }
}

#[tokio::test]
async fn what_was_read_is_there_after_a_restart_without_a_network() {
    let keys = Keys::generate();
    let folder = tempfile::tempdir().unwrap();
    let accounts = Accounts::at(folder.path());
    let events = [
        at(&keys, Kind::TextNote, 50, "newest"),
        at(&keys, Kind::Metadata, 40, "{}"),
        at(&keys, Kind::ContactList, 30, ""),
        at(&keys, Kind::TextNote, 20, "oldest"),
    ];
    let expected = events.clone().map(Event::from_nostr);
    let relay = TestRelay::start(Script::Answer(events.to_vec())).await;
    let sign_in = sign_in_relay(&keys, &[(&relay, "")]).await;
    let (relay_url, sign_in_url) = (relay.url.clone(), sign_in.url.clone());

    let (mut updates, reader) = start_with(&keys, &[&sign_in_url], &accounts).await;
    let id = reader.request(own(&[0, 1, 3])).unwrap();
    let answer = finish(&mut updates, id).await;
    assert_eq!(answer.saved, Some(vec![]));
    assert_eq!(answer.events, expected);
    assert_eq!(answer.oldest, [Some(20)]);

    drop((updates, reader, relay, sign_in));

    let (mut updates, reader) = start_with(&keys, &[&sign_in_url], &accounts).await;
    assert_eq!(
        relays(&mut updates).await,
        Ok(vec![(relay_url.clone(), RelayRole::Both)])
    );
    let id = reader.request(own(&[0, 1, 3])).unwrap();
    let answer = finish(&mut updates, id).await;
    assert_eq!(answer.saved, Some(expected.to_vec()));
    assert!(answer.events.is_empty());
    assert_eq!(answer.relays, [(relay_url, Err(RelayFailure::Unreachable))]);
}

#[tokio::test]
async fn saved_events_come_first_and_are_not_repeated() {
    let keys = Keys::generate();
    let folder = tempfile::tempdir().unwrap();
    let accounts = Accounts::at(folder.path());
    let (old, new) = (
        at(&keys, Kind::TextNote, 10, "old"),
        at(&keys, Kind::TextNote, 20, "new"),
    );
    let first = TestRelay::start(Script::Answer(vec![old.clone()])).await;
    let sign_in = sign_in_relay(&keys, &[(&first, "")]).await;
    let (mut updates, reader) = start_with(&keys, &[&sign_in.url], &accounts).await;
    let id = reader.request(notes(About::FromUser)).unwrap();
    finish(&mut updates, id).await;
    drop(updates);

    let second = TestRelay::start(Script::Answer(vec![new.clone(), old.clone()])).await;
    // A newer list than the saved one.
    let list = EventBuilder::new(Kind::RelayList, "")
        .tag(Tag::parse(["r", second.url.as_str()]).unwrap())
        .custom_created_at(Timestamp::now() + Duration::from_secs(5))
        .finalize(&keys)
        .unwrap();
    let sign_in = TestRelay::start(Script::Answer(vec![list])).await;
    let (mut updates, reader) = start_with(&keys, &[&sign_in.url], &accounts).await;
    // The saved list is used at once, then replaced.
    for relay in [&first, &second] {
        let listed = loop {
            if let Update::Relays(states) = next(&mut updates).await {
                break states;
            }
        };
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].address.as_str(), relay.url);
    }
    eventually("the old relay disconnected", || first.open() == 0).await;

    let id = reader.request(notes(About::FromUser)).unwrap();
    let answer = finish(&mut updates, id).await;
    assert_eq!(answer.saved, Some(vec![Event::from_nostr(old)]));
    assert_eq!(answer.events, [Event::from_nostr(new)]);
    assert_eq!(answer.relays, [(second.url.clone(), Ok(2))]);
    drop(updates);

    // The newer list was saved.
    drop(sign_in);
    let (mut updates, _reader) = start_with(&keys, &[], &accounts).await;
    assert_eq!(
        relays(&mut updates).await,
        Ok(vec![(second.url.clone(), RelayRole::Both)])
    );
}

#[tokio::test]
async fn a_listed_relay_can_have_the_newer_list() {
    let keys = Keys::generate();
    let folder = tempfile::tempdir().unwrap();
    let accounts = Accounts::at(folder.path());
    let target = TestRelay::start(Script::Answer(vec![])).await;
    let newer = EventBuilder::new(Kind::RelayList, "")
        .tag(Tag::parse(["r", target.url.as_str()]).unwrap())
        .custom_created_at(Timestamp::now() + Duration::from_secs(5))
        .finalize(&keys)
        .unwrap();
    let listed = TestRelay::start(Script::Answer(vec![newer])).await;
    let sign_in = sign_in_relay(&keys, &[(&listed, "")]).await;
    let (mut updates, _reader) = start_with(&keys, &[&sign_in.url], &accounts).await;
    relays(&mut updates).await.unwrap();
    drop(updates);

    // Offline sign-in relays do not matter once a list is saved.
    let (mut updates, reader) = start_with(&keys, &[&offline().await], &accounts).await;
    assert_eq!(relays(&mut updates).await.unwrap()[0].0, listed.url);
    // Too slow to finish before the switch, or not: either way it finishes once.
    let id = reader.request(notes(About::FromUser)).unwrap();
    let mut finished = 0;
    loop {
        match next(&mut updates).await {
            Update::Finished(done) if done == id => finished += 1,
            Update::Relays(states) => {
                assert_eq!(states[0].address.as_str(), target.url);
                break;
            }
            _ => {}
        }
    }
    assert_eq!(finished, 1);
}

#[tokio::test]
async fn a_newer_list_without_relays_stops_reading_but_not_the_store() {
    let keys = Keys::generate();
    let folder = tempfile::tempdir().unwrap();
    let accounts = Accounts::at(folder.path());
    let saved = at(&keys, Kind::TextNote, 10, "saved");
    let relay = TestRelay::start(Script::Answer(vec![saved.clone()])).await;
    let sign_in = sign_in_relay(&keys, &[(&relay, "")]).await;
    let (mut updates, reader) = start_with(&keys, &[&sign_in.url], &accounts).await;
    let id = reader.request(notes(About::FromUser)).unwrap();
    finish(&mut updates, id).await;
    drop(updates);

    let empty = EventBuilder::new(Kind::RelayList, "")
        .custom_created_at(Timestamp::now() + Duration::from_secs(5))
        .finalize(&keys)
        .unwrap();
    let sign_in = TestRelay::start(Script::Answer(vec![empty])).await;
    let (mut updates, reader) = start_with(&keys, &[&sign_in.url], &accounts).await;
    relays(&mut updates).await.unwrap();
    let reason = loop {
        if let Update::Unavailable(reason) = next(&mut updates).await {
            break reason;
        }
    };
    assert_eq!(reason, Unavailable::NoUsableRelays);
    eventually("disconnected", || relay.open() == 0).await;
    let id = reader.request(notes(About::FromUser)).unwrap();
    let answer = finish(&mut updates, id).await;
    assert_eq!(answer.saved, Some(vec![Event::from_nostr(saved)]));
    assert!(answer.relays.is_empty());
}

#[tokio::test]
async fn a_deleted_note_is_taken_away_and_stays_away() {
    let keys = Keys::generate();
    let deleted = at(&keys, Kind::TextNote, 10, "oops");
    let deletion = EventBuilder::new(Kind::EventDeletion, "")
        .tag(Tag::event(deleted.id))
        .finalize(&keys)
        .unwrap();
    // The relay still has the note, and sends it before and after the deletion.
    let events = vec![deleted.clone(), deletion, deleted.clone()];
    let relay = TestRelay::start(Script::Answer(events)).await;
    let sign_in = sign_in_relay(&keys, &[(&relay, "")]).await;
    let (mut updates, reader) = start(&keys, &[&sign_in.url]).await;
    let id = reader.request(own(&[1, 5])).unwrap();
    let answer = finish(&mut updates, id).await;
    assert_eq!(answer.deleted, [deleted.id.to_hex()]);

    let id = reader.request(notes(About::FromUser)).unwrap();
    let answer = finish(&mut updates, id).await;
    assert_eq!(answer.saved, Some(vec![]));
    assert!(answer.events.is_empty());
}

#[tokio::test]
async fn an_account_can_be_deleted_while_saving_and_used_again() {
    let keys = Keys::generate();
    let folder = tempfile::tempdir().unwrap();
    let accounts = Accounts::at(folder.path());
    let events: Vec<_> = (1..=400)
        .map(|time| at(&keys, Kind::TextNote, time, "note"))
        .collect();
    let relay = TestRelay::start(Script::Answer(events)).await;
    let sign_in = sign_in_relay(&keys, &[(&relay, "")]).await;
    for _ in 0..3 {
        let (mut updates, reader) = start_with(&keys, &[&sign_in.url], &accounts).await;
        let id = reader.request(notes(About::FromUser)).unwrap();
        // Until the first is saved, with many still to come.
        loop {
            match next(&mut updates).await {
                Update::Event { .. } => break,
                Update::Saved { request, events } => {
                    assert_eq!((request, events.len()), (id, 0));
                }
                _ => {}
            }
        }
        drop((updates, reader));
        accounts.remove_all_except(None).await.unwrap();
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
    }
}

fn from_people(people: &[&Keys], kinds: &[u16]) -> Request {
    let key = |keys: &&Keys| PersonKey::from_hex(&keys.public_key().to_hex()).unwrap();
    Request {
        kinds: kinds.to_vec(),
        ..notes(About::FromPeople(people.iter().map(key).collect()))
    }
}

#[tokio::test]
async fn other_people_are_looked_for_on_every_listed_relay_and_no_other() {
    let user = Keys::generate();
    let people = [Keys::generate(), Keys::generate(), Keys::generate()];
    let [first, second, third] = &people;
    // Loading any of these would be a connection to this address.
    let elsewhere = TestRelay::start(Script::Answer(vec![])).await;
    let web = elsewhere.url.replace("ws://", "http://");
    let content = format!(
        r#"{{"name":"first","picture":"{web}/a.png","banner":"{web}/b.png","website":"{web}"}}"#
    );
    let profiles = [
        at(first, Kind::Metadata, 30, &content),
        at(second, Kind::Metadata, 20, "{}"),
        at(third, Kind::Metadata, 10, "{}"),
    ];
    // Where one of them publishes. It must not be used either.
    let their_list = list(first, &[(&elsewhere.url, "")]);
    let answers = |events: &[NostrEvent]| Script::Answer(events.to_vec());
    let read = TestRelay::start(answers(&[profiles[0].clone(), their_list])).await;
    let write = TestRelay::start(answers(&profiles[1..2])).await;
    let both = TestRelay::start(answers(&profiles)).await;
    let sign_in = sign_in_relay(&user, &[(&read, "read"), (&write, "write"), (&both, "")]).await;

    let (mut updates, reader) = start(&user, &[&sign_in.url]).await;
    let request = from_people(&[first, second, third], &[0]);
    let id = reader.request(request.clone()).unwrap();
    let answer = finish(&mut updates, id).await;
    let mut found = answer.events;
    found.sort_by_key(|event| std::cmp::Reverse(event.created_at));
    assert_eq!(found, profiles.clone().map(Event::from_nostr));
    assert_eq!(answer.relays.len(), 3);
    let profile = Profile::parse(&found[0].content);
    assert_eq!(profile.name(), Some("first"));

    // One request to each relay, for all of them.
    let expected = Filter::new()
        .authors(people.iter().map(Keys::public_key))
        .kind(Kind::Metadata)
        .limit(50);
    for relay in [&read, &write, &both] {
        assert_eq!(relay.filters(), std::slice::from_ref(&expected));
    }
    assert_eq!(elsewhere.connections(), 0);
    assert_eq!(sign_in.filters(), []);

    // Saved, so they are there at once next time.
    let id = reader.request(request).unwrap();
    let saved = finish(&mut updates, id).await.saved;
    assert_eq!(saved, Some(profiles.map(Event::from_nostr).to_vec()));
}

#[tokio::test]
async fn asking_about_nobody_finds_nothing() {
    let user = Keys::generate();
    let own = note(&user, "mine");
    let relay = TestRelay::start(Script::Answer(vec![own])).await;
    let sign_in = sign_in_relay(&user, &[(&relay, "")]).await;
    let (mut updates, reader) = start(&user, &[&sign_in.url]).await;
    let id = reader.request(notes(About::FromUser)).unwrap();
    finish(&mut updates, id).await;

    let id = reader.request(from_people(&[], &[1])).unwrap();
    let answer = finish(&mut updates, id).await;
    assert_eq!(answer.saved, Some(vec![]));
    assert!(answer.events.is_empty() && answer.relays.is_empty());
}

#[tokio::test]
async fn other_peoples_notes_are_shown_but_not_saved() {
    let user = Keys::generate();
    let person = Keys::generate();
    let events = vec![
        at(&person, Kind::TextNote, 20, "hello"),
        at(&person, Kind::EventDeletion, 10, ""),
    ];
    let relay = TestRelay::start(Script::Answer(events.clone())).await;
    let sign_in = sign_in_relay(&user, &[(&relay, "")]).await;
    let (mut updates, reader) = start(&user, &[&sign_in.url]).await;
    for _ in 0..2 {
        let request = from_people(&[&person], &[1, 5]);
        let id = reader.request(request).unwrap();
        let answer = finish(&mut updates, id).await;
        assert_eq!(answer.saved, Some(vec![]));
        let expected: Vec<_> = events.iter().cloned().map(Event::from_nostr).collect();
        assert_eq!(answer.events, expected);
    }
}

#[tokio::test]
async fn later_events_are_dropped_even_if_a_relay_sends_them() {
    let user = Keys::generate();
    let person = Keys::generate();
    let past = at(&person, Kind::TextNote, 50, "past");
    let future = at(&person, Kind::TextNote, 51, "future");
    let relay = TestRelay::start(Script::Answer(vec![future, past.clone()])).await;
    let sign_in = sign_in_relay(&user, &[(&relay, "")]).await;
    let (mut updates, reader) = start(&user, &[&sign_in.url]).await;
    let request = Request {
        until: Some(50),
        ..from_people(&[&person], &[1])
    };
    let id = reader.request(request).unwrap();
    let answer = finish(&mut updates, id).await;
    assert_eq!(answer.events, [Event::from_nostr(past)]);
}

#[tokio::test]
async fn saved_events_can_be_asked_for_without_contacting_a_relay() {
    let keys = Keys::generate();
    let notes: Vec<_> = (1..=3)
        .map(|time| at(&keys, Kind::TextNote, time, "Saved"))
        .collect();
    let relay = TestRelay::start(Script::Answer(notes)).await;
    let sign_in = sign_in_relay(&keys, &[(&relay, "")]).await;
    let folder = tempfile::tempdir().unwrap();
    let accounts = Accounts::at(folder.path());

    let (mut updates, reader) = start_with(&keys, &[&sign_in.url], &accounts).await;
    let id = reader.request(own(&[1])).unwrap();
    assert_eq!(finish(&mut updates, id).await.events.len(), 3);
    let asked = relay.filters().len();
    let check = |answer: Answer| {
        let saved: Vec<_> = answer.saved.unwrap().iter().map(|e| e.created_at).collect();
        assert_eq!(saved, [3, 2, 1]);
        assert!(answer.events.is_empty() && answer.relays.is_empty());
    };
    let id = reader.request_saved(vec![1]).unwrap();
    check(finish(&mut updates, id).await);
    assert_eq!(relay.filters().len(), asked);
    drop(updates);

    // Asked before the relay list has been looked for, and finished without it.
    let slow = TestRelay::start(Script::NoHandshake).await;
    std::fs::remove_dir_all(folder.path()).unwrap();
    let (mut updates, reader) = start_with(&keys, &[&slow.url], &accounts).await;
    let id = reader.request_saved(vec![1]).unwrap();
    let started = Instant::now();
    let answer = finish(&mut updates, id).await;
    assert_eq!(answer.saved, Some(Vec::new()));
    assert!(started.elapsed() < TIMEOUTS.connect);
}
