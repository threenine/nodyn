//! Finding the relay list and fetching events, on top of `nostr-sdk`.

use std::collections::HashSet;
use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::future::join_all;
use futures::stream::{self, FuturesUnordered};
use futures::{FutureExt, Stream, StreamExt};
use nostr::prelude::{
    Event as NostrEvent, Filter, Kind, PublicKey, RelayMessage, RelayUrl, SubscriptionId, Timestamp,
};
use nostr_sdk::client::Client;
use nostr_sdk::error::Error;
use nostr_sdk::policy::{AdmitPolicy, AdmitStatus};
use nostr_sdk::relay::{Relay, RelayCapabilities, RelayNotification, RelayStatus};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout, timeout_at};

use super::followers::{Lists, Place, Search};
use super::recorder::{Record, Recorder};
use super::relay_list::Choice;
use super::{
    About, Ask, Connection, Reader, ReaderSettings, RelayAddress, RelayFailure, RelayRole,
    RelayState, Request, RequestId, Unavailable, Update, others, picture, relay_list,
};
use crate::picture::Network;
use crate::profile::PersonKey;
use crate::store::{Accounts, FollowList};

/// The most relay lists to accept from one relay. It should only have one.
const MAX_LISTS: usize = 10;

type Notifications = Pin<Box<dyn Stream<Item = RelayNotification> + Send>>;

#[derive(Debug, Clone, Copy)]
pub(super) struct Timeouts {
    /// For each sign-in relay to connect and answer the relay list lookup.
    pub lookup: Duration,
    /// For a relay to connect.
    pub connect: Duration,
    /// For a connected relay to send the next part of an answer.
    pub answer: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            lookup: Duration::from_secs(10),
            connect: Duration::from_secs(10),
            answer: Duration::from_secs(10),
        }
    }
}

pub(super) fn read(
    settings: ReaderSettings,
    accounts: Accounts,
    timeouts: Timeouts,
    network: Network,
) -> impl Stream<Item = Update> + Send + 'static {
    // Wrapped so that nothing is spawned until the stream is polled, inside the runtime.
    stream::once(async move {
        // Unbounded, so a busy app cannot hold up saving. Each request's page limit bounds
        // what can wait here.
        let (updates, receiver) = mpsc::unbounded_channel();
        let mut tasks = JoinSet::new();
        tasks.spawn(run(settings, accounts, timeouts, network, updates));
        // Dropping the stream drops `tasks`, which aborts `run` and everything it owns.
        stream::unfold((receiver, tasks), |(mut receiver, tasks)| async move {
            let update = receiver.recv().await?;
            Some((update, (receiver, tasks)))
        })
    })
    .flatten()
}

async fn run(
    settings: ReaderSettings,
    accounts: Accounts,
    timeouts: Timeouts,
    network: Network,
    updates: UnboundedSender<Update>,
) {
    let (sender, mut requests) = mpsc::unbounded_channel();
    // Sending fails only once the stream is dropped, which also aborts this task. The
    // same goes for every other ignored send here.
    let _ = updates.send(Update::Started(Reader::new(sender)));

    let Ok(user) = PublicKey::from_hex(&settings.public_key) else {
        // Not reachable: `ReaderSettings::new` checked the key.
        let _ = updates.send(Update::Unavailable(Unavailable::NoRelayList));
        return;
    };
    let (recorder, saved, wanted) = Recorder::start(accounts, user, updates).await;
    let retry_picture = Arc::new(Notify::new());
    // Stopped with this task.
    let mut pictures = JoinSet::new();
    pictures.spawn(picture::download(
        network.clone(),
        wanted.own,
        retry_picture.clone(),
        recorder.records.clone(),
    ));
    let retry_others = Arc::new(Notify::new());
    pictures.spawn(others::download(
        network,
        wanted.others,
        retry_others.clone(),
        recorder.records.clone(),
    ));

    let saved_relays = saved.as_ref().map(relay_list::parse).unwrap_or_default();
    let source = if saved_relays.is_empty() {
        Source::Unknown(Vec::new())
    } else {
        Source::Relays(Serving::start(saved_relays, timeouts, &recorder).await)
    };
    let mut reading = Reading {
        user,
        timeouts,
        recorder,
        list: saved,
        source,
        any_answered: false,
    };
    let find = |connected| find_list(user, &settings.sign_in_relays, connected, timeouts).boxed();
    let mut lookup = Some(find(reading.source.relays()));

    loop {
        // Not polled unless there is a lookup.
        let found = async {
            match &mut lookup {
                Some(lookup) => lookup.await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            Some((id, ask)) = requests.recv() => {
                let reconnect = matches!(ask, Ask::Reconnect);
                reading.ask(id, ask).await;
                if reconnect {
                    retry_picture.notify_one();
                    retry_others.notify_one();
                }
                if reconnect && lookup.is_none() && reading.needs_lookup() {
                    lookup = Some(find(reading.source.relays()));
                }
            }
            found = found => {
                lookup = None;
                reading.found(found).await;
            }
        }
    }
}

/// What is being read from, and what to do about each ask.
struct Reading {
    user: PublicKey,
    timeouts: Timeouts,
    recorder: Recorder,
    /// The user's newest relay list.
    list: Option<NostrEvent>,
    source: Source,
    /// Whether any relay answered the last time that list was looked for.
    any_answered: bool,
}

impl Reading {
    async fn ask(&mut self, id: RequestId, ask: Ask) {
        let recorder = &self.recorder;
        match ask {
            Ask::Events(request) => {
                let filter = filter(self.user, &request);
                recorder.begin(id, filter.clone());
                let asked = Asked::from(&request.about);
                self.source.ask(id, Work::Events(asked, filter), recorder);
            }
            Ask::Saved(kinds) => {
                recorder.begin(id, saved_filter(self.user, &kinds));
                recorder.record(Record::Asked { id, relays: 0 });
            }
            Ask::SavedFeed => {
                recorder.begin_feed(id);
                recorder.record(Record::Asked { id, relays: 0 });
            }
            Ask::Followers => {
                recorder.begin_followers(id);
                self.source.ask(id, Work::Followers(self.user), recorder);
            }
            Ask::Reconnect => match &mut self.source {
                Source::Relays(serving) => serving.reconnect(self.timeouts).await,
                Source::Unavailable => self.source = Source::Unknown(Vec::new()),
                Source::Unknown(_) => {}
            },
            Ask::PicturesOf(people) => recorder.show_pictures_of(id, people),
            Ask::OthersPictures(shown) => recorder.show_others_pictures(id, shown),
            Ask::SaveChecked(of, time) => recorder.record(Record::Checked(of, time)),
        }
    }

    /// Whether to look for the relay list again when the user tries again.
    fn needs_lookup(&self) -> bool {
        !self.any_answered || !matches!(self.source, Source::Relays(_))
    }

    /// Reads from the relays in the list that a lookup found, if it is a newer one.
    async fn found(&mut self, found: Found) {
        self.any_answered = found.any_answered;
        let choice = relay_list::choose(found.lists, found.any_answered, self.list.as_ref());
        let (list, next) = match choice {
            Choice::Saved => return,
            Choice::New(list, relays) => (Some(list), Ok(relays)),
            Choice::Nothing(list, reason) => (list, Err(reason)),
        };
        if let Some(list) = list {
            self.recorder
                .record(Record::RelayList(Box::new(list.clone())));
            self.list = Some(list);
        }
        if let (Ok(relays), Source::Relays(serving)) = (&next, &self.source)
            && serving.reads_from(relays)
        {
            return;
        }
        let waiting = self.source.stop().await;
        self.source = match next {
            Ok(relays) => {
                Source::Relays(Serving::start(relays, self.timeouts, &self.recorder).await)
            }
            Err(reason) => {
                self.recorder.record(Record::Unavailable(reason));
                Source::Unavailable
            }
        };
        for (id, work) in waiting {
            self.source.ask(id, work, &self.recorder);
        }
    }
}

/// Which relays a request is for.
#[derive(Debug, Clone, Copy)]
enum Asked {
    Write,
    Read,
    Every,
    None,
}

impl Asked {
    fn includes(self, role: RelayRole) -> bool {
        match self {
            Self::Write => role.writes(),
            Self::Read => role.reads(),
            Self::Every => true,
            Self::None => false,
        }
    }
}

impl From<&About> for Asked {
    fn from(about: &About) -> Self {
        match about {
            About::FromUser => Self::Write,
            About::MentioningUser => Self::Read,
            // Relays do not agree on what a request for no authors means.
            About::FromPeople(people) if people.is_empty() => Self::None,
            About::FromPeople(_) => Self::Every,
        }
    }
}

/// What to ask relays for.
enum Work {
    Events(Asked, Filter),
    /// Who follows this user.
    Followers(PublicKey),
}

/// Where requests go.
enum Source {
    /// The relay list has not been found yet. Holds the requests waiting for it.
    Unknown(Vec<(RequestId, Work)>),
    Relays(Serving),
    /// Only what is saved can be read.
    Unavailable,
}

impl Source {
    fn ask(&mut self, id: RequestId, work: Work, recorder: &Recorder) {
        match self {
            Self::Unknown(waiting) => waiting.push((id, work)),
            Self::Relays(serving) => match work {
                Work::Events(asked, filter) => serving.ask(id, asked, &filter, recorder),
                Work::Followers(user) => serving.find_followers(id, user, recorder),
            },
            Self::Unavailable => recorder.record(Record::Asked { id, relays: 0 }),
        }
    }

    /// The relays being read from.
    fn relays(&self) -> Vec<Relay> {
        match self {
            Self::Relays(serving) => serving.handles(),
            _ => Vec::new(),
        }
    }

    /// Disconnects, and returns the requests that no relay has been asked yet.
    async fn stop(&mut self) -> Vec<(RequestId, Work)> {
        match std::mem::replace(self, Self::Unavailable) {
            Self::Unknown(waiting) => waiting,
            Self::Relays(mut serving) => {
                // Waits for the tasks, so nothing they report can come after this.
                serving.tasks.shutdown().await;
                Vec::new()
            }
            Self::Unavailable => Vec::new(),
        }
    }
}

/// What asking for the user's relay list returned.
struct Found {
    lists: Vec<NostrEvent>,
    any_answered: bool,
}

/// Asks every sign-in relay, and every relay already being read from, for the user's relay
/// list. Then disconnects from the sign-in relays, unless they are being read from.
async fn find_list(
    user: PublicKey,
    sign_in_relays: &[RelayAddress],
    connected: Vec<Relay>,
    timeouts: Timeouts,
) -> Found {
    let others: Vec<RelayAddress> = sign_in_relays
        .iter()
        .filter(|address| !connected.iter().any(|relay| *relay.url() == address.0))
        .cloned()
        .collect();
    let connections = Connections::new(&others, timeouts).await;
    let filter = Filter::new()
        .author(user)
        .kind(Kind::RelayList)
        .limit(MAX_LISTS);

    let answers = join_all(connected.iter().chain(&connections.relays).map(|relay| {
        let filter = filter.clone();
        async move {
            let mut lists = Vec::new();
            let fetched = timeout(
                timeouts.lookup,
                fetch(relay, filter, timeouts.answer, |list| lists.push(list)),
            )
            .await;
            // A list counts even if the relay never said it had finished.
            let answered = matches!(fetched, Ok(Ok(_))) || !lists.is_empty();
            (answered, lists)
        }
    }));
    connections.connect();
    let answers = answers.await;

    Found {
        any_answered: answers.iter().any(|(answered, _)| *answered),
        lists: answers.into_iter().flat_map(|(_, lists)| lists).collect(),
    }
}

/// Reading from the relays in the user's list. Dropping it disconnects from them.
struct Serving {
    relays: Vec<Served>,
    /// One task per relay, so none can hold up another, and one per search for followers.
    tasks: JoinSet<()>,
}

/// One relay being read from.
struct Served {
    address: RelayAddress,
    role: RelayRole,
    /// The way to give its task something to do.
    orders: UnboundedSender<Order>,
    /// Holds only this relay, so that it can be replaced without touching the others.
    connection: Connections,
    /// Whether its last answer never came, although it looked connected.
    is_silent: Arc<AtomicBool>,
}

/// Something for a relay's task to do.
pub(super) enum Order {
    Fetch(Box<Job>),
    /// Use this new connection from now on.
    Use(Box<Relay>, Notifications),
}

impl Serving {
    /// Connects to the relays, and tells the app which they are.
    async fn start(
        listed: Vec<(RelayAddress, RelayRole)>,
        timeouts: Timeouts,
        recorder: &Recorder,
    ) -> Self {
        let states: Vec<RelayState> = listed
            .into_iter()
            .map(|(address, role)| RelayState {
                address,
                role,
                connection: Connection::Connecting,
                results: 0,
                failure: None,
            })
            .collect();
        recorder.record(Record::Relays(states.clone()));

        let mut tasks = JoinSet::new();
        let mut relays = Vec::new();
        for state in states {
            let address = state.address.clone();
            let connection = Connections::new(std::slice::from_ref(&address), timeouts).await;
            let Some(relay) = connection.relays.first().cloned() else {
                // Not reachable: see `Connections::new`.
                continue;
            };
            let (orders, receiver) = mpsc::unbounded_channel();
            let is_silent = Arc::new(AtomicBool::new(false));
            let role = state.role;
            let serve = ServeRelay {
                // Subscribed before connecting, so no change is missed.
                notifications: relay.notifications(),
                relay,
                state,
                is_silent: is_silent.clone(),
                answer_timeout: timeouts.answer,
                records: recorder.records.clone(),
            };
            tasks.spawn(serve.run(receiver));
            connection.connect();
            relays.push(Served {
                address,
                role,
                orders,
                connection,
                is_silent,
            });
        }
        Self { relays, tasks }
    }

    /// Whether these are the relays it reads from.
    fn reads_from(&self, relays: &[(RelayAddress, RelayRole)]) -> bool {
        let own = self.relays.iter().map(|r| (&r.address, r.role));
        own.eq(relays.iter().map(|(address, role)| (address, *role)))
    }

    fn handles(&self) -> Vec<Relay> {
        let relays = self.relays.iter();
        relays.flat_map(|r| r.connection.relays.clone()).collect()
    }

    /// Replaces the connection to each relay that has dropped or gone silent. The SDK has no way
    /// to try again sooner than it had planned, which can be a minute away.
    async fn reconnect(&mut self, timeouts: Timeouts) {
        for served in &mut self.relays {
            let has_dropped = served
                .connection
                .relays
                .iter()
                .any(|relay| connection(relay.status()) == Connection::Disconnected);
            if !served.is_silent.swap(false, Ordering::Relaxed) && !has_dropped {
                continue;
            }
            let new = Connections::new(std::slice::from_ref(&served.address), timeouts).await;
            if let Some(relay) = new.relays.first() {
                let order = Order::Use(Box::new(relay.clone()), relay.notifications());
                let _ = served.orders.send(order);
            }
            // Closes the old one, so the relay never keeps two.
            served.connection = new;
            served.connection.connect();
        }
    }

    /// Asks every relay with the role this needs.
    fn ask(&self, id: RequestId, asked: Asked, filter: &Filter, recorder: &Recorder) {
        let relays: Vec<_> = self
            .relays
            .iter()
            .filter(|relay| asked.includes(relay.role))
            .collect();
        recorder.record(Record::Asked {
            id,
            relays: relays.len(),
        });
        for relay in relays {
            let _ = relay.orders.send(Order::Fetch(Box::new(Job {
                id,
                filter: filter.clone(),
                lists: None,
            })));
        }
    }

    fn find_followers(&mut self, id: RequestId, user: PublicKey, recorder: &Recorder) {
        // Finishes early if these relays are no longer read from.
        recorder.record(Record::Asked { id, relays: 1 });
        let places = self.relays.iter().map(|relay| Place {
            address: relay.address.clone(),
            role: relay.role,
            jobs: relay.orders.clone(),
        });
        let search = Search {
            id,
            user,
            places: places.collect(),
            records: recorder.records.clone(),
        };
        self.tasks.spawn(search.run());
    }
}

fn filter(user: PublicKey, request: &Request) -> Filter {
    let mut filter = Filter::new()
        .kinds(request.kinds.iter().copied().map(Kind::from_u16))
        .limit(request.limit.into());
    if let Some(until) = request.until {
        filter = filter.until(Timestamp::from_secs(until));
    }
    match &request.about {
        About::FromUser => filter.author(user),
        About::MentioningUser => filter.pubkey(user),
        About::FromPeople(people) => {
            filter.authors(people.iter().copied().map(PersonKey::to_nostr))
        }
    }
}

/// All of the user's own events of these kinds. For the store only: relays limit how many they
/// return.
fn saved_filter(user: PublicKey, kinds: &[u16]) -> Filter {
    Filter::new()
        .author(user)
        .kinds(kinds.iter().copied().map(Kind::from_u16))
        // The store has a limit of its own, unless it is given one.
        .limit(u32::MAX as usize)
}

/// A request for one relay to answer.
pub(super) struct Job {
    id: RequestId,
    filter: Filter,
    /// Set in a search for followers. Then only what matters is kept, and is sent there.
    lists: Option<ForLists>,
}

struct ForLists {
    user: PublicKey,
    reply: oneshot::Sender<(Lists, Result<u64, RelayFailure>)>,
}

/// A relay's whole answer to a [`Job`].
struct Answer {
    id: RequestId,
    result: Result<u64, RelayFailure>,
    /// When the oldest event it returned was made.
    oldest: Option<u64>,
    /// Whether this was one step of a search, which has already been given the result.
    is_step: bool,
}

impl Job {
    /// Fetches follow lists for a search for followers of `user`.
    pub fn lists(
        id: RequestId,
        filter: Filter,
        user: PublicKey,
        reply: oneshot::Sender<(Lists, Result<u64, RelayFailure>)>,
    ) -> Self {
        Self {
            id,
            filter,
            lists: Some(ForLists { user, reply }),
        }
    }

    /// Runs this job on one relay, passing on each event it returns.
    async fn run(
        self,
        relay: Relay,
        answer_timeout: Duration,
        records: &UnboundedSender<Record>,
    ) -> Answer {
        let Self { id, filter, lists } = self;
        if let Some(ForLists { user, reply }) = lists {
            let mut lists = Vec::new();
            let result = fetch(&relay, filter, answer_timeout, |event| {
                let person = PersonKey::from_nostr(event.pubkey);
                lists.push((person, FollowList::read(&event, &user)));
            })
            .await;
            let _ = reply.send((lists, result.clone()));
            return Answer {
                id,
                result,
                oldest: None,
                is_step: true,
            };
        }
        let mut oldest: Option<u64> = None;
        let result = fetch(&relay, filter, answer_timeout, |event| {
            let made = event.created_at.as_secs();
            oldest = Some(oldest.map_or(made, |oldest| oldest.min(made)));
            let _ = records.send(Record::Event {
                id,
                event: Box::new(event),
            });
        })
        .await;
        Answer {
            id,
            result,
            oldest,
            is_step: false,
        }
    }
}

/// Looks after one relay: reports its connection and runs its jobs side by side.
struct ServeRelay {
    relay: Relay,
    notifications: Notifications,
    state: RelayState,
    is_silent: Arc<AtomicBool>,
    answer_timeout: Duration,
    records: UnboundedSender<Record>,
}

impl ServeRelay {
    async fn run(mut self, mut orders: UnboundedReceiver<Order>) {
        let records = self.records.clone();
        let mut running = FuturesUnordered::new();
        loop {
            tokio::select! {
                Some(order) = orders.recv() => match order {
                    Order::Fetch(job) => {
                        running.push(job.run(self.relay.clone(), self.answer_timeout, &records));
                    }
                    Order::Use(relay, notifications) => {
                        // What is still running on the old one fails when that closes.
                        self.relay = *relay;
                        self.notifications = notifications;
                        self.connection_is(Connection::Connecting);
                    }
                },
                Some(notification) = self.notifications.next() => {
                    if let RelayNotification::RelayStatus { status } = notification {
                        self.connection_is(connection(status));
                    }
                }
                Some(answer) = running.next() => self.answered(answer),
                else => break,
            }
        }
    }

    fn connection_is(&mut self, connection: Connection) {
        if self.state.connection != connection {
            self.state.connection = connection;
            let _ = self.records.send(Record::Relay(self.state.clone()));
        }
    }

    fn answered(&mut self, answer: Answer) {
        let Answer {
            id,
            result,
            oldest,
            is_step,
        } = answer;
        let is_silent = matches!(result, Err(RelayFailure::TimedOut));
        self.is_silent.store(is_silent, Ordering::Relaxed);
        match &result {
            Ok(count) => {
                self.state.results += count;
                self.state.failure = None;
            }
            Err(failure) => self.state.failure = Some(failure.clone()),
        }
        let state = self.state.clone();
        let _ = self.records.send(if is_step {
            Record::Relay(state)
        } else {
            Record::Answered {
                id,
                state,
                result,
                oldest,
            }
        });
    }
}

fn connection(status: RelayStatus) -> Connection {
    match status {
        RelayStatus::Initialized | RelayStatus::Pending | RelayStatus::Connecting => {
            Connection::Connecting
        }
        RelayStatus::Connected => Connection::Connected,
        RelayStatus::Disconnected
        | RelayStatus::Terminated
        | RelayStatus::Banned
        | RelayStatus::Sleeping
        | RelayStatus::Shutdown => Connection::Disconnected,
    }
}

/// Fetches the stored events that match `filter` from one relay, and returns how many
/// there were.
///
/// The SDK's own `stream_events` ends the same way whether the relay finished, went
/// silent or disconnected. This reads the relay's messages instead, to tell them apart.
async fn fetch(
    relay: &Relay,
    filter: Filter,
    answer_timeout: Duration,
    on_event: impl FnMut(NostrEvent),
) -> Result<u64, RelayFailure> {
    let mut notifications = relay.notifications();
    wait_for_connection(relay, &mut notifications).await?;
    let id = relay
        .subscribe(filter)
        .await
        .map_err(|_| RelayFailure::Disconnected)?;
    let result = receive(&mut notifications, &id, answer_timeout, on_event).await;
    // Also stops the SDK from asking again after it reconnects.
    let _ = relay.unsubscribe(&id).await;
    result
}

/// Waits for the connection attempt in progress. The SDK limits how long that takes.
async fn wait_for_connection(
    relay: &Relay,
    notifications: &mut Notifications,
) -> Result<(), RelayFailure> {
    let mut status = relay.status();
    loop {
        match connection(status) {
            Connection::Connected => return Ok(()),
            Connection::Disconnected => return Err(RelayFailure::Unreachable),
            Connection::Connecting => {}
        }
        status = loop {
            match notifications.next().await {
                Some(RelayNotification::RelayStatus { status }) => break status,
                Some(_) => {}
                None => return Err(RelayFailure::Unreachable),
            }
        };
    }
}

/// Collects one subscription's events until the relay ends it or fails.
async fn receive(
    notifications: &mut Notifications,
    id: &SubscriptionId,
    answer_timeout: Duration,
    mut on_event: impl FnMut(NostrEvent),
) -> Result<u64, RelayFailure> {
    let mut ids = HashSet::new();
    let mut deadline = Instant::now() + answer_timeout;
    loop {
        let notification = timeout_at(deadline, notifications.next())
            .await
            .map_err(|_| RelayFailure::TimedOut)?
            .ok_or(RelayFailure::Disconnected)?;
        let message = match notification {
            RelayNotification::Message { message } => *message,
            RelayNotification::RelayStatus { status }
                if connection(status) == Connection::Disconnected =>
            {
                return Err(RelayFailure::Disconnected);
            }
            _ => continue,
        };
        match message {
            RelayMessage::Event {
                subscription_id,
                event,
            } if *subscription_id == *id => {
                deadline = Instant::now() + answer_timeout;
                if ids.insert(event.id) {
                    on_event(event.into_owned());
                }
            }
            RelayMessage::EndOfStoredEvents(subscription_id) if *subscription_id == *id => {
                return Ok(ids.len() as u64);
            }
            // A relay that closes the subscription instead of finishing it may be holding
            // events back, so this is never taken as a complete answer.
            RelayMessage::Closed {
                subscription_id,
                message,
            } if *subscription_id == *id => {
                return Err(RelayFailure::Refused(message.into_owned()));
            }
            _ => {}
        }
    }
}

/// Connections to a fixed set of relays. They close when this is dropped.
struct Connections {
    relays: Vec<Relay>,
    /// Shared state for `relays`. Its settings apply to all of them.
    _client: Client,
    /// While this exists, [`WhileOpen`] lets the relays connect.
    _open: Arc<()>,
}

impl Connections {
    /// Prepares the connections, in the same order as `addresses`, without opening them.
    async fn new(addresses: &[RelayAddress], timeouts: Timeouts) -> Self {
        let open = Arc::new(());
        // Gossip stays off, so the SDK never picks relays of its own. There is no
        // authenticator, so a relay that needs one refuses instead.
        let client = Client::builder()
            .admit_policy(WhileOpen(Arc::downgrade(&open)))
            .connect_timeout(timeouts.connect)
            // Drops events that do not match what was asked for. IDs and signatures are
            // always checked.
            .verify_subscriptions(true)
            .build();
        let mut relays = Vec::with_capacity(addresses.len());
        for RelayAddress(url) in addresses {
            // Read only: the SDK refuses to publish to these relays.
            let added = client
                .add_relay(url)
                .capabilities(RelayCapabilities::READ)
                .await;
            // Adding fails only for a rejected or invalid URL, or a full pool. None of
            // those can happen here.
            debug_assert!(added.is_ok(), "{added:?}");
            if let Ok(Some(relay)) = client.relay(url).await {
                relays.push(relay);
            }
        }
        Self {
            relays,
            _client: client,
            _open: open,
        }
    }

    /// Starts connecting. The SDK reconnects if a connection drops.
    fn connect(&self) {
        for relay in &self.relays {
            relay.connect();
        }
    }
}

impl Drop for Connections {
    fn drop(&mut self) {
        for relay in &self.relays {
            relay.shutdown();
        }
    }
}

/// Lets relays connect only while their [`Connections`] exists.
///
/// `Relay::shutdown` alone is not enough. If it runs just as a connection opens, the SDK
/// can overwrite the shut down status, close that connection, and later reconnect.
struct WhileOpen(Weak<()>);

impl fmt::Debug for WhileOpen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WhileOpen")
    }
}

impl AdmitPolicy for WhileOpen {
    fn admit_connection<'a>(
        &'a self,
        _relay_url: &'a RelayUrl,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, Error>> + Send + 'a>> {
        let status = if self.0.strong_count() > 0 {
            AdmitStatus::success()
        } else {
            AdmitStatus::rejected("stopped reading")
        };
        Box::pin(async move { Ok(status) })
    }
}
