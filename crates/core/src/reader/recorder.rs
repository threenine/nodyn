//! Saves what relays return, and sends the app its updates in order.
//!
//! One task does this, apart from the relay tasks. A relay task that waited for the disk
//! could miss messages from the SDK.

use std::collections::{HashMap, HashSet};

use nostr::prelude::{Event as NostrEvent, EventId, Filter, Kind, PublicKey};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::{oneshot, watch};

use super::followers::Lists;
use super::others::{Others, Wanted};
use super::{
    Event, Follower, FollowerSearch, RelayFailure, RelayState, RequestId, Unavailable, Update,
};
use crate::picture::{Address, Picture};
use crate::profile::PersonKey;
use crate::store::{Accounts, Database, Followers, Known, NotesOf, Saved, Searched};

/// Something for the recorder to save or pass on.
pub(super) enum Record {
    /// This many relays have been asked. Sent before any of their answers.
    Asked { id: RequestId, relays: usize },
    /// A relay returned this event.
    Event {
        id: RequestId,
        event: Box<NostrEvent>,
    },
    /// A relay's connection changed.
    Relay(RelayState),
    /// A relay has finished. `state` is its state after that.
    Answered {
        id: RequestId,
        state: RelayState,
        result: Result<u64, RelayFailure>,
        oldest: Option<u64>,
    },
    /// Follow lists found while searching for followers.
    FollowLists { id: RequestId, lists: Lists },
    /// How far a search for followers has got.
    FollowerSearch {
        id: RequestId,
        search: FollowerSearch,
    },
    /// A relay has been searched for followers.
    Searched { address: String, searched: Searched },
    /// Asks what is known about followers.
    KnownFollowers(oneshot::Sender<Known>),
    /// A search for followers is over.
    FollowersDone(RequestId),
    /// When notes were last looked for, to save.
    Checked(NotesOf, u64),
    /// The user's picture has been downloaded from here.
    Picture { address: Address, picture: Picture },
    /// Another person's picture has been downloaded from here.
    OthersPicture { address: Address, picture: Picture },
    /// A newer relay list to save.
    RelayList(Box<NostrEvent>),
    /// Reading starts on these relays. Relays asked before now will not answer.
    Relays(Vec<RelayState>),
    /// Nothing can be read from relays. Relays asked before now will not answer.
    Unavailable(Unavailable),
}

/// What to answer from the store.
enum Begin {
    Events(Filter),
    /// Notes by the people the user follows.
    Feed,
    Followers,
    /// These people are near the view, so their pictures are needed.
    PicturesOf(Vec<PersonKey>),
    /// Whether to show other people's pictures.
    OthersPictures(bool),
}

/// Where the recorder says what is to be downloaded.
pub(super) struct WantedPictures {
    /// The user's own, if it has to be. That changes with their profile.
    pub own: watch::Receiver<Option<Address>>,
    pub others: watch::Receiver<Wanted>,
}

/// The way to the recorder. It stops when every clone of `records` is gone.
pub(super) struct Recorder {
    /// Requests to answer from the store. Handled before any waiting records, so saving a
    /// long answer does not hold them up.
    begins: UnboundedSender<(RequestId, Begin)>,
    pub records: UnboundedSender<Record>,
}

impl Recorder {
    /// Starts the recorder. Returns it with the user's saved relay list, and what has to be
    /// downloaded.
    pub async fn start(
        accounts: Accounts,
        user: PublicKey,
        updates: UnboundedSender<Update>,
    ) -> (Self, Option<NostrEvent>, WantedPictures) {
        let (begins, begins_receiver) = mpsc::unbounded_channel();
        let (records, records_receiver) = mpsc::unbounded_channel();
        let (list_sender, list) = oneshot::channel();
        let (wanted_picture, own) = watch::channel(None);
        let (other_pictures, others) = Others::new(updates.clone());
        // Not aborted with the reader. It ends by itself after the step it is on, so the
        // database is never deleted while SQLite is still using it.
        tokio::spawn(async move {
            let mut database = Database::open(&accounts, user).await;
            for of in [NotesOf::User, NotesOf::Followed] {
                if let Some(time) = database.last_checked(of).await {
                    let _ = updates.send(Update::LastChecked(of, time));
                }
            }
            let _ = list_sender.send(database.relay_list().await);
            let followers = Followers::open(database.folder()).await;
            let mut recording = Recording {
                user,
                picture_address: None,
                has_picture: false,
                wanted_picture,
                other_pictures,
                followers,
                database,
                updates,
                requests: HashMap::new(),
            };
            recording.start_picture().await;
            recording.run(begins_receiver, records_receiver).await;
        });
        (
            Self { begins, records },
            list.await.unwrap_or_default(),
            WantedPictures { own, others },
        )
    }

    /// Answers a request from the store. Relays are asked separately.
    pub fn begin(&self, id: RequestId, filter: Filter) {
        // Sending fails only once the app has stopped reading.
        let _ = self.begins.send((id, Begin::Events(filter)));
    }

    /// Answers with the saved notes by the people the user follows.
    pub fn begin_feed(&self, id: RequestId) {
        let _ = self.begins.send((id, Begin::Feed));
    }

    /// Answers a search for followers with those already known.
    pub fn begin_followers(&self, id: RequestId) {
        let _ = self.begins.send((id, Begin::Followers));
    }

    /// Shows pictures of these people, and stops looking for others.
    pub fn show_pictures_of(&self, id: RequestId, people: Vec<PersonKey>) {
        let _ = self.begins.send((id, Begin::PicturesOf(people)));
    }

    /// Turns other people's pictures on or off.
    pub fn show_others_pictures(&self, id: RequestId, shown: bool) {
        let _ = self.begins.send((id, Begin::OthersPictures(shown)));
    }

    pub fn record(&self, record: Record) {
        let _ = self.records.send(record);
    }
}

/// A request that has not finished.
#[derive(Default)]
struct InProgress {
    /// Events the app already has for this request.
    sent: HashSet<EventId>,
    /// Relays that have not finished. `None` until they have been asked.
    unfinished: Option<usize>,
}

struct Recording {
    user: PublicKey,
    /// Where the user's picture is, by their newest profile.
    picture_address: Option<Address>,
    /// Whether the app has been sent one from there.
    has_picture: bool,
    /// The same address if it has to be downloaded from.
    wanted_picture: watch::Sender<Option<Address>>,
    // These two are dropped before the database, whose lock lets the folder be deleted.
    other_pictures: Others,
    followers: Followers,
    database: Database,
    updates: UnboundedSender<Update>,
    requests: HashMap<RequestId, InProgress>,
}

impl Recording {
    async fn run(
        &mut self,
        mut begins: UnboundedReceiver<(RequestId, Begin)>,
        mut records: UnboundedReceiver<Record>,
    ) {
        // Once the first requests have been answered and nothing else is waiting, so that it
        // never holds them up.
        let mut is_tidy = false;
        let mut has_begun = false;
        loop {
            let record = tokio::select! {
                biased;
                // The app has stopped reading. What is still waiting can be fetched again.
                () = self.updates.closed() => return,
                Some((id, begin)) = begins.recv() => {
                    has_begun |= !matches!(begin, Begin::PicturesOf(_) | Begin::OthersPictures(_));
                    self.begin(id, begin).await;
                    continue;
                }
                record = records.recv() => record,
                () = std::future::ready(()), if has_begun && !is_tidy => {
                    is_tidy = true;
                    self.database.tidy().await;
                    continue;
                }
            };
            let Some(record) = record else { return };
            // A request may have begun just after the check above, and its records must
            // come after it.
            while let Ok((id, begin)) = begins.try_recv() {
                self.begin(id, begin).await;
            }
            self.handle(record).await;
        }
    }

    fn send(&self, update: Update) {
        // Fails only once the app has stopped reading, which ends `run`.
        let _ = self.updates.send(update);
    }

    /// Sends the saved picture. Has it downloaded if there is none, or if it is an old one.
    async fn start_picture(&mut self) {
        self.picture_address = self.database.picture_address().await;
        let address = self.picture_address.as_ref();
        let saved = self.database.picture(address).await;
        if saved.as_ref().is_none_or(|saved| saved.is_old) {
            self.wanted_picture.send_replace(address.cloned());
        }
        if let Some(saved) = saved {
            self.has_picture = true;
            self.send(Update::Picture(Some(saved.picture)));
        }
    }

    /// The user's profile is another one now, or has been deleted. The picture may be the same.
    async fn profile_changed(&mut self) {
        let address = self.database.picture_address().await;
        if address == self.picture_address {
            return;
        }
        self.picture_address.clone_from(&address);
        // Nothing is saved from the new address, so this only deletes the old picture.
        self.database.picture(address.as_ref()).await;
        if std::mem::take(&mut self.has_picture) {
            self.send(Update::Picture(None));
        }
        self.wanted_picture.send_replace(address);
    }

    async fn begin(&mut self, request: RequestId, begin: Begin) {
        let events = match begin {
            Begin::Events(filter) => self.database.find(filter).await,
            Begin::Feed => self.database.feed().await,
            Begin::Followers => {
                self.requests.insert(request, InProgress::default());
                let known = &self.followers.known().people;
                let follows = known.iter().filter(|(_, list)| list.follows);
                let people = follows.map(|(person, _)| (*person, true)).collect();
                self.send_followers(request, people);
                return;
            }
            Begin::PicturesOf(people) => {
                self.other_pictures.show(people, &mut self.database).await;
                return;
            }
            Begin::OthersPictures(shown) => {
                self.other_pictures.turn(shown, &mut self.database).await;
                return;
            }
        };
        let in_progress = InProgress {
            sent: events.iter().map(|event| event.id).collect(),
            unfinished: None,
        };
        self.requests.insert(request, in_progress);
        self.send(Update::Saved {
            request,
            events: events.into_iter().map(Event::from_nostr).collect(),
        });
    }

    fn send_followers(&self, request: RequestId, people: Vec<(PersonKey, bool)>) {
        let follower = |(person, follows)| Follower { person, follows };
        self.send(Update::Followers {
            request,
            people: people.into_iter().map(follower).collect(),
        });
    }

    async fn handle(&mut self, record: Record) {
        match record {
            Record::Asked { id, relays } => {
                if let Some(request) = self.requests.get_mut(&id) {
                    request.unfinished = Some(relays);
                }
                self.finish_if_done(id);
            }
            Record::Event { id, event } => self.event(id, *event).await,
            Record::Relay(state) => self.send(Update::Relay(state)),
            Record::Answered {
                id,
                state,
                result,
                oldest,
            } => {
                let relay = state.address.clone();
                self.send(Update::Relay(state));
                let Some(request) = self.requests.get_mut(&id) else {
                    return;
                };
                request.unfinished = request.unfinished.map(|n| n.saturating_sub(1));
                self.send(Update::Answered {
                    request: id,
                    relay,
                    result,
                    oldest,
                });
                self.finish_if_done(id);
            }
            Record::FollowLists { id, lists } => {
                let changed = self.followers.add(lists).await;
                if !changed.is_empty() {
                    self.send_followers(id, changed);
                }
            }
            Record::FollowerSearch { id, search } => self.send(Update::FollowerSearch {
                request: id,
                search,
            }),
            Record::Searched { address, searched } => {
                self.followers.searched(address, searched).await;
            }
            Record::KnownFollowers(reply) => {
                // Fails only if the search has been stopped.
                let _ = reply.send(self.followers.known().clone());
            }
            Record::FollowersDone(id) => {
                if self.requests.remove(&id).is_some() {
                    self.send(Update::Finished(id));
                }
            }
            Record::Checked(of, time) => self.database.save_checked(of, time).await,
            Record::Picture { address, picture } => {
                // The profile may have changed since.
                if self.picture_address.as_ref() == Some(&address) {
                    self.database.save_picture(&address, &picture).await;
                    self.has_picture = true;
                    self.send(Update::Picture(Some(picture)));
                }
            }
            Record::OthersPicture { address, picture } => {
                self.other_pictures.downloaded(address, picture).await;
            }
            Record::RelayList(list) => {
                self.save(&list).await;
            }
            Record::Relays(states) => {
                self.finish_asked();
                self.send(Update::Relays(states));
            }
            Record::Unavailable(reason) => {
                self.finish_asked();
                self.send(Update::Unavailable(reason));
            }
        }
    }

    async fn event(&mut self, id: RequestId, event: NostrEvent) {
        // Another relay may have returned it, or it was in the store.
        let known = |r: &InProgress| r.sent.contains(&event.id);
        if self.requests.get(&id).is_none_or(known) || !self.save(&event).await {
            return;
        }
        if let Some(request) = self.requests.get_mut(&id) {
            request.sent.insert(event.id);
        }
        self.send(Update::Event {
            request: id,
            event: Box::new(Event::from_nostr(event)),
        });
    }

    /// Saves an event if it is one Nodyn keeps. False if it should not be shown.
    async fn save(&mut self, event: &NostrEvent) -> bool {
        match self.database.save(event).await {
            Saved::Kept { deleted } => {
                let is_own = event.pubkey == self.user;
                if event.kind == Kind::Metadata || !deleted.is_empty() {
                    if is_own {
                        self.profile_changed().await;
                    } else {
                        let person = PersonKey::from_nostr(event.pubkey);
                        let database = &mut self.database;
                        self.other_pictures.profile_changed(person, database).await;
                    }
                }
                if !deleted.is_empty() {
                    self.send(Update::Deleted(
                        deleted.iter().map(EventId::to_hex).collect(),
                    ));
                }
                true
            }
            Saved::NotKept => true,
            Saved::Outdated => false,
        }
    }

    fn finish_if_done(&mut self, id: RequestId) {
        if self
            .requests
            .get(&id)
            .is_some_and(|request| request.unfinished == Some(0))
        {
            self.requests.remove(&id);
            self.send(Update::Finished(id));
        }
    }

    /// Finishes every request whose relays are no longer being read.
    fn finish_asked(&mut self) {
        let mut asked: Vec<RequestId> = self
            .requests
            .extract_if(|_, request| request.unfinished.is_some())
            .map(|(id, _)| id)
            .collect();
        asked.sort_unstable();
        for id in asked {
            self.send(Update::Finished(id));
        }
    }
}
