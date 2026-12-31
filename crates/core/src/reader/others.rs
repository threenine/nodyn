//! Other people's pictures: whose the app has, and downloading those of the people near the view.
//!
//! Each host is one a stranger chose, and learns the user's network address. So nothing here
//! happens until the app says that the user wants these pictures, and then only for the people the
//! app names, a few at a time.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{Notify, watch};
use tokio::time::{Instant, sleep_until};

use super::Update;
use super::recorder::Record;
use crate::picture::{Address, Network, Picture};
use crate::profile::PersonKey;
use crate::store::{Database, Pictures};

/// The most pictures for the app to have at once: about 24 MB. Those in view always count, so it
/// has more if more are in view.
pub(super) const MOST_HELD: usize = if cfg!(test) { 4 } else { 300 };
/// The most people who can be near the view. More than fit on any screen.
pub(super) const MOST_NEAR: usize = 300;
/// How many to download at once.
pub(super) const AT_ONCE: usize = 4;
/// How long someone has to stay near the view before their host is contacted, so that scrolling
/// past them does not.
pub(super) const WAIT: Duration = Duration::from_millis(250);

/// The addresses to download from, those for people first in the view first. `None` stops
/// everything at once.
pub(super) type Wanted = Option<Vec<Address>>;

/// What the recorder knows about other people's pictures.
pub(super) struct Others {
    /// `None` while they are turned off, and until the app has said that they are not.
    pictures: Option<Pictures>,
    /// Who is near the view, in order. Kept while they are turned off, for when that changes.
    near: Vec<PersonKey>,
    /// Everyone near the view, and everyone else whose picture the app has.
    known: HashMap<PersonKey, Known>,
    /// Counts each change of who is near.
    turn: u64,
    wanted: watch::Sender<Wanted>,
    updates: UnboundedSender<Update>,
}

struct Known {
    /// Where their picture is, by their newest profile.
    address: Option<Address>,
    held: Held,
    /// The last turn when they were near.
    turn: u64,
}

/// Whether the app has someone's picture.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Held {
    No,
    /// It has one that is worth checking again.
    Old,
    Yes,
}

impl Others {
    pub fn new(updates: UnboundedSender<Update>) -> (Self, watch::Receiver<Wanted>) {
        let (wanted, receiver) = watch::channel(None);
        let others = Self {
            pictures: None,
            near: Vec::new(),
            known: HashMap::new(),
            turn: 0,
            wanted,
            updates,
        };
        (others, receiver)
    }

    /// Turns them on or off. Off takes them away from the app and deletes the saved ones.
    pub async fn turn(&mut self, on: bool, database: &mut Database) {
        if on {
            if self.pictures.is_none() {
                self.pictures = Some(Pictures::open(database.folder()).await);
                self.show(self.near.clone(), database).await;
            }
            return;
        }
        self.wanted.send_replace(None);
        let known = std::mem::take(&mut self.known).into_iter();
        let held = known.filter(|(_, known)| known.held != Held::No);
        self.send(held.map(|(person, _)| person).collect(), None);
        // Closes the file. Even if it was not open, one may be left from before.
        self.pictures = None;
        Pictures::remove(database.folder()).await;
    }

    /// These people are near the view now, and nobody else is.
    pub async fn show(&mut self, people: Vec<PersonKey>, database: &mut Database) {
        self.near.clear();
        let mut seen = HashSet::new();
        let people = people.into_iter().filter(|person| seen.insert(*person));
        self.near.extend(people.take(MOST_NEAR));
        if self.pictures.is_none() {
            return;
        }
        self.turn += 1;
        let mut new = Vec::new();
        for person in &self.near {
            match self.known.get_mut(person) {
                Some(known) => known.turn = self.turn,
                None => new.push(*person),
            }
        }
        if !new.is_empty() {
            let mut addresses = database.picture_addresses(&new).await;
            for person in new {
                let known = Known {
                    address: addresses.remove(&person),
                    held: Held::No,
                    turn: self.turn,
                };
                self.known.insert(person, known);
            }
            self.send_saved().await;
        }
        self.forget();
        self.want();
    }

    /// Someone's profile is another one now, or has been deleted.
    pub async fn profile_changed(&mut self, person: PersonKey, database: &mut Database) {
        if !self.known.contains_key(&person) {
            return;
        }
        let address = database.picture_addresses(&[person]).await.remove(&person);
        let Some(known) = self.known.get_mut(&person) else {
            return;
        };
        if known.address == address {
            return;
        }
        known.address = address;
        // The avatar comes back until there is another picture.
        if std::mem::replace(&mut known.held, Held::No) != Held::No {
            self.send(vec![person], None);
        }
        self.send_saved().await;
        self.forget();
        self.want();
    }

    /// A picture has been downloaded. By now it may be nobody's.
    pub async fn downloaded(&mut self, address: Address, picture: Picture) {
        let Some(pictures) = &mut self.pictures else {
            return;
        };
        pictures.save(address.clone(), picture.clone()).await;
        self.hold(&address, &picture, Held::Yes);
        self.forget();
        self.want();
    }

    /// Sends the saved pictures of those near the view that the app does not have.
    async fn send_saved(&mut self) {
        let Some(pictures) = &mut self.pictures else {
            return;
        };
        let mut missing = HashSet::new();
        for person in &self.near {
            if let Some(known) = self.known.get(person)
                && known.held == Held::No
                && let Some(address) = &known.address
            {
                missing.insert(address.clone());
            }
        }
        for (address, saved) in pictures.find(missing.into_iter().collect()).await {
            let held = if saved.is_old { Held::Old } else { Held::Yes };
            self.hold(&address, &saved.picture, held);
        }
    }

    /// Gives the app this picture for everyone who has it, so that it keeps only one copy.
    fn hold(&mut self, address: &Address, picture: &Picture, held: Held) {
        let mut people = Vec::new();
        for (person, known) in &mut self.known {
            if known.address.as_ref() == Some(address) {
                known.held = held;
                people.push(*person);
            }
        }
        self.send(people, Some(picture.clone()));
    }

    /// Takes away the pictures of those who have been out of view for longest, if there are too
    /// many.
    fn forget(&mut self) {
        let turn = self.turn;
        self.known
            .retain(|_, known| known.turn == turn || known.held != Held::No);
        let held = self.known.values().filter(|known| known.held != Held::No);
        let extra = held.count().saturating_sub(MOST_HELD);
        if extra == 0 {
            return;
        }
        let mut away: Vec<(u64, PersonKey)> = self
            .known
            .iter()
            .filter(|(_, known)| known.turn != turn)
            .map(|(person, known)| (known.turn, *person))
            .collect();
        away.sort_unstable();
        away.truncate(extra);
        let away: Vec<PersonKey> = away.into_iter().map(|(_, person)| person).collect();
        for person in &away {
            self.known.remove(person);
        }
        self.send(away, None);
    }

    /// Says which pictures to download now.
    fn want(&self) {
        let mut seen = HashSet::new();
        let missing = self.near.iter().filter_map(|person| {
            let known = self.known.get(person)?;
            let address = known.address.as_ref()?;
            (known.held != Held::Yes && seen.insert(address)).then(|| address.clone())
        });
        let wanted = Some(missing.collect());
        self.wanted.send_if_modified(|before| {
            let is_new = *before != wanted;
            *before = wanted;
            is_new
        });
    }

    fn send(&self, people: Vec<PersonKey>, picture: Option<Picture>) {
        if !people.is_empty() {
            // Fails only once the app has stopped reading.
            let _ = self.updates.send(Update::OthersPicture { people, picture });
        }
    }
}

/// Downloads the pictures that are wanted, until the recorder stops. One that is no longer wanted
/// is not started, but if it has been, it is finished. After a failure, `retry` is the only thing
/// that tries again.
///
/// A task of its own, so that slow hosts hold up nothing else.
pub(super) async fn download(
    network: Network,
    mut wanted: watch::Receiver<Wanted>,
    retry: Arc<Notify>,
    records: UnboundedSender<Record>,
) {
    let mut queue = Queue::default();
    let mut running = FuturesUnordered::new();
    loop {
        let next = loop {
            match queue.next(running.len()) {
                Some((address, at)) if at <= Instant::now() => {
                    queue.running.insert(address.clone());
                    let network = &network;
                    running.push(async move {
                        let picture = network.picture(&address, Picture::SMALL).await;
                        (address, picture)
                    });
                }
                next => break next.map(|(_, at)| at),
            }
        };
        let wait = async {
            match next {
                Some(at) => sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            changed = wanted.changed() => {
                if changed.is_err() {
                    return;
                }
                if let Some(wanted) = &*wanted.borrow_and_update() {
                    queue.want(wanted);
                } else {
                    running.clear();
                    queue = Queue::default();
                }
            }
            Some((address, picture)) = running.next() => {
                queue.running.remove(&address);
                match picture {
                    Some(picture) => {
                        queue.done.insert(address.clone());
                        // Fails only once the app has stopped reading.
                        let _ = records.send(Record::OthersPicture { address, picture });
                    }
                    None => {
                        queue.failed.insert(address);
                    }
                }
            }
            () = retry.notified() => queue.failed.clear(),
            () = wait => {}
        }
    }
}

/// Which download is next.
#[derive(Default)]
struct Queue {
    /// Each address that is wanted, and when it can start.
    wanted: Vec<(Address, Instant)>,
    running: HashSet<Address>,
    /// Finished, but the recorder may not have heard of it yet.
    done: HashSet<Address>,
    failed: HashSet<Address>,
}

impl Queue {
    fn want(&mut self, wanted: &[Address]) {
        let before: HashMap<Address, Instant> = self.wanted.drain(..).collect();
        let soon = Instant::now() + WAIT;
        let start = |address: &Address| before.get(address).copied().unwrap_or(soon);
        self.wanted = wanted.iter().map(|a| (a.clone(), start(a))).collect();
        self.done.retain(|address| wanted.contains(address));
    }

    /// The next to start and when, given how many are running.
    fn next(&self, running: usize) -> Option<(Address, Instant)> {
        if running >= AT_ONCE {
            return None;
        }
        let is_waiting = |address: &Address| {
            !self.running.contains(address)
                && !self.done.contains(address)
                && !self.failed.contains(address)
        };
        let waiting = self
            .wanted
            .iter()
            .filter(|(address, _)| is_waiting(address));
        waiting.min_by_key(|(_, at)| *at).cloned()
    }
}
