//! Finding the relay list and fetching events, on top of `nostr-sdk`.

use std::collections::HashSet;
use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use futures::future::join_all;
use futures::stream::{self, FuturesUnordered};
use futures::{Stream, StreamExt};
use nostr::prelude::{
    Event as NostrEvent, EventId, Filter, Kind, PublicKey, RelayMessage, RelayUrl, SubscriptionId,
    Timestamp,
};
use nostr_sdk::client::Client;
use nostr_sdk::error::Error;
use nostr_sdk::policy::{AdmitPolicy, AdmitStatus};
use nostr_sdk::relay::{Relay, RelayCapabilities, RelayNotification, RelayStatus};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout, timeout_at};

use super::{
    About, Connection, Event, Reader, ReaderSettings, RelayAddress, RelayFailure, RelayRole,
    RelayState, Request, RequestId, Unavailable, Update, relay_list,
};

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
    timeouts: Timeouts,
) -> impl Stream<Item = Update> + Send + 'static {
    // Wrapped so that nothing is spawned until the stream is polled, inside the runtime.
    stream::once(async move {
        // Unbounded, so a busy app cannot make a relay task miss messages. Each request's
        // page limit bounds what can wait here.
        let (updates, receiver) = mpsc::unbounded_channel();
        let mut tasks = JoinSet::new();
        tasks.spawn(run(settings, timeouts, updates));
        // Dropping the stream drops `tasks`, which aborts `run` and everything it owns.
        stream::unfold((receiver, tasks), |(mut receiver, tasks)| async move {
            let update = receiver.recv().await?;
            Some((update, (receiver, tasks)))
        })
    })
    .flatten()
}

async fn run(settings: ReaderSettings, timeouts: Timeouts, updates: UnboundedSender<Update>) {
    let (sender, requests) = mpsc::unbounded_channel();
    // Sending fails only once the stream is dropped, which also aborts this task. The
    // same goes for every other ignored send here.
    let _ = updates.send(Update::Started(Reader::new(sender)));

    let relays = match PublicKey::from_hex(&settings.public_key) {
        Ok(user) => find_relays(user, &settings.sign_in_relays, timeouts)
            .await
            .map(|relays| (user, relays)),
        // Not reachable: `ReaderSettings::new` checked the key.
        Err(_) => Err(Unavailable::NoRelayList),
    };
    match relays {
        Ok((user, relays)) => serve(user, relays, timeouts, requests, updates).await,
        Err(reason) => {
            // Refuse requests before the app hears why.
            drop(requests);
            let _ = updates.send(Update::Unavailable(reason));
        }
    }
}

/// Asks every sign-in relay for the user's relay list, then disconnects from them.
async fn find_relays(
    user: PublicKey,
    sign_in_relays: &[RelayAddress],
    timeouts: Timeouts,
) -> Result<Vec<(RelayAddress, RelayRole)>, Unavailable> {
    let connections = Connections::new(sign_in_relays, timeouts).await;
    let filter = Filter::new()
        .author(user)
        .kind(Kind::RelayList)
        .limit(MAX_LISTS);

    let answers = join_all(connections.relays.iter().map(|relay| {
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

    let any_answered = answers.iter().any(|(answered, _)| *answered);
    relay_list::choose(
        answers.into_iter().flat_map(|(_, lists)| lists),
        any_answered,
    )
}

/// Connects to the user's relays and passes requests to them until dropped.
async fn serve(
    user: PublicKey,
    listed: Vec<(RelayAddress, RelayRole)>,
    timeouts: Timeouts,
    mut requests: UnboundedReceiver<(RequestId, Request)>,
    updates: UnboundedSender<Update>,
) {
    let addresses: Vec<RelayAddress> = listed.iter().map(|(a, _)| a.clone()).collect();
    let connections = Connections::new(&addresses, timeouts).await;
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
    let _ = updates.send(Update::Relays(states.clone()));

    // One task per relay, so none can hold up another.
    let mut tasks = JoinSet::new();
    let mut relays = Vec::new();
    for (relay, state) in connections.relays.iter().zip(states) {
        let (jobs, receiver) = mpsc::unbounded_channel();
        relays.push((state.role, jobs));
        tasks.spawn(serve_relay(
            relay.clone(),
            // Subscribed before connecting, so no change is missed.
            relay.notifications(),
            state,
            timeouts,
            receiver,
            updates.clone(),
        ));
    }
    connections.connect();

    while let Some((id, request)) = requests.recv().await {
        let asked: Vec<_> = relays
            .iter()
            .filter(|(role, _)| match request.about {
                About::FromUser => role.writes(),
                About::MentioningUser => role.reads(),
            })
            .collect();
        if asked.is_empty() {
            let _ = updates.send(Update::Finished(id));
            continue;
        }
        let job = Arc::new(Job {
            id,
            filter: filter(user, &request),
            seen: Mutex::default(),
            unfinished: AtomicUsize::new(asked.len()),
        });
        for (_, jobs) in asked {
            let _ = jobs.send(job.clone());
        }
    }

    // The app dropped its last `Reader`. Keep reporting relay state until it stops us.
    while tasks.join_next().await.is_some() {}
}

fn filter(user: PublicKey, request: &Request) -> Filter {
    let mut filter = Filter::new()
        .kinds(request.kinds.iter().copied().map(Kind::from_u16))
        .limit(request.limit.into());
    if let Some(until) = request.until {
        filter = filter.until(Timestamp::from_secs(until));
    }
    match request.about {
        About::FromUser => filter.author(user),
        About::MentioningUser => filter.pubkey(user),
    }
}

/// A request being answered by one or more relays.
struct Job {
    id: RequestId,
    filter: Filter,
    /// Events already passed on, from any relay.
    seen: Mutex<HashSet<EventId>>,
    /// Relays that have not finished yet.
    unfinished: AtomicUsize,
}

impl Job {
    /// Runs this job on one relay, passing on events no other relay has returned.
    async fn run(
        self: Arc<Self>,
        relay: &Relay,
        answer_timeout: Duration,
        updates: &UnboundedSender<Update>,
    ) -> (Arc<Self>, Result<u64, RelayFailure>) {
        let result = fetch(relay, self.filter.clone(), answer_timeout, |event| {
            let new = self
                .seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(event.id);
            if new {
                let _ = updates.send(Update::Event {
                    request: self.id,
                    event: Box::new(Event::from_nostr(event)),
                });
            }
        })
        .await;
        (self, result)
    }
}

/// Looks after one relay: reports its connection and runs its jobs side by side.
async fn serve_relay(
    relay: Relay,
    mut notifications: Notifications,
    mut state: RelayState,
    timeouts: Timeouts,
    mut jobs: UnboundedReceiver<Arc<Job>>,
    updates: UnboundedSender<Update>,
) {
    let mut running = FuturesUnordered::new();
    loop {
        tokio::select! {
            Some(job) = jobs.recv() => {
                running.push(job.run(&relay, timeouts.answer, &updates));
            }
            Some(notification) = notifications.next() => {
                if let RelayNotification::RelayStatus { status } = notification {
                    let connection = connection(status);
                    if state.connection != connection {
                        state.connection = connection;
                        let _ = updates.send(Update::Relay(state.clone()));
                    }
                }
            }
            Some((job, result)) = running.next() => {
                match &result {
                    Ok(count) => {
                        state.results += count;
                        state.failure = None;
                    }
                    Err(failure) => state.failure = Some(failure.clone()),
                }
                let _ = updates.send(Update::Relay(state.clone()));
                let _ = updates.send(Update::Answered {
                    request: job.id,
                    relay: state.address.clone(),
                    result,
                });
                if job.unfinished.fetch_sub(1, Ordering::AcqRel) == 1 {
                    let _ = updates.send(Update::Finished(job.id));
                }
            }
            else => break,
        }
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
