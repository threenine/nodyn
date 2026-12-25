//! Looking for the people who follow the user.
//!
//! Relays cannot be asked who follows someone, only for the follow lists (kind 3) that name them.
//! That says nothing about anyone who has a newer list without the user on another relay. So
//! there are two steps:
//!
//! 1. Page back through the lists that name the user, on each of their read relays.
//! 2. Ask every relay for newer lists by the people found.
//!
//! Each list is reduced to a [`FollowList`] as it arrives, because they are large. For the same
//! reason a relay is only searched in full now and then. In between, only lists that have
//! changed since the last search are asked for.

use std::collections::{HashMap, HashSet};

use futures::StreamExt;
use futures::future::join_all;
use futures::stream::FuturesUnordered;
use nostr::prelude::{Filter, Kind, PublicKey, Timestamp};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use super::client::{Job, Order};
use super::recorder::Record;
use super::{FollowerSearch, RelayAddress, RelayFailure, RelayRole, RequestId};
use crate::profile::PersonKey;
use crate::store::{FollowList, Known, Searched};

/// How many lists to ask for at a time. Relays may return fewer. A whole page can be in memory at
/// once, for each relay.
const PAGE: usize = 100;
/// How many lists to take from one relay in a search. Each is often tens of kilobytes.
#[cfg(not(test))]
pub(super) const MOST: usize = 5000;
#[cfg(test)]
pub(super) const MOST: usize = 40;
/// How many people to ask about at a time.
const PEOPLE: usize = 100;
const DAY: u64 = 24 * 60 * 60;
/// How long before each relay is searched in full again. That finds old lists that reached it
/// late.
const FULL_EVERY: u64 = 7 * DAY;
/// Clocks differ, and lists can take a while to reach a relay.
const MARGIN: u64 = DAY;

/// Follow lists by different people, reduced to what matters.
pub(super) type Lists = Vec<(PersonKey, FollowList)>;

/// One relay to search.
pub(super) struct Place {
    pub address: RelayAddress,
    pub role: RelayRole,
    pub jobs: UnboundedSender<Order>,
}

/// One search for followers.
pub(super) struct Search {
    pub id: RequestId,
    pub user: PublicKey,
    pub places: Vec<Place>,
    pub records: UnboundedSender<Record>,
}

/// What the first step found on one relay.
struct Found {
    /// The newest list this relay has from each of these people is known.
    people: HashSet<PersonKey>,
    limited: bool,
}

impl Search {
    pub async fn run(self) {
        // `None` means the app has stopped reading.
        let _ = self.search().await;
        let _ = self.records.send(Record::FollowersDone(self.id));
    }

    async fn search(&self) -> Option<()> {
        let now = Timestamp::now().as_secs();
        let before = self.known().await?;
        let last = |place: &Place| last(&before, &place.address, now);

        let read = || self.places.iter().filter(|place| place.role.reads());
        let mut progress = FollowerSearch {
            relays: read().count(),
            checked: 0,
            limited: read().any(|place| last(place).is_some_and(|last| last.limited)),
        };
        self.report(progress);
        let mut finding: FuturesUnordered<_> = self
            .places
            .iter()
            .enumerate()
            .filter(|(_, place)| place.role.reads())
            .map(|(index, place)| async move {
                let since = last(place).map(|last| last.at.saturating_sub(MARGIN));
                (index, self.find(place, since).await)
            })
            .collect();
        // Write relays have nothing to find in this step.
        let mut found: HashMap<usize, Result<Found, RelayFailure>> = HashMap::new();
        while let Some((index, result)) = finding.next().await {
            if let Ok(found) = &result {
                progress.checked += 1;
                progress.limited |= found.limited;
                self.report(progress);
            }
            found.insert(index, result);
        }

        let known = self.known().await?;
        join_all(self.places.iter().enumerate().map(|(index, place)| {
            let (known, before) = (&known, &before);
            let found = found.get(&index);
            async move {
                let found = match found {
                    // It is tried again next time, from where it was.
                    Some(Err(_)) => return,
                    Some(Ok(found)) => Some(found),
                    None => None,
                };
                let last = last(place);
                let people = to_check(known, before, found, last);
                if self.check(place, people).await.is_ok() {
                    let limited = found.is_some_and(|found| found.limited);
                    let searched = Searched {
                        at: now,
                        full: last.map_or(now, |last| last.full),
                        limited: limited || last.is_some_and(|last| last.limited),
                    };
                    let address = place.address.to_string();
                    let _ = self.records.send(Record::Searched { address, searched });
                }
            }
        }))
        .await;
        Some(())
    }

    fn report(&self, search: FollowerSearch) {
        let id = self.id;
        let _ = self.records.send(Record::FollowerSearch { id, search });
    }

    /// What is known once everything found so far has been saved.
    async fn known(&self) -> Option<Known> {
        let (reply, known) = oneshot::channel();
        self.records.send(Record::KnownFollowers(reply)).ok()?;
        known.await.ok()
    }

    /// Pages back through the lists on one relay that name the user.
    async fn find(&self, place: &Place, since: Option<u64>) -> Result<Found, RelayFailure> {
        let mut filter = Filter::new()
            .kind(Kind::ContactList)
            .pubkey(self.user)
            .limit(PAGE);
        if let Some(since) = since {
            filter = filter.since(Timestamp::from_secs(since));
        }
        let mut found = Found {
            people: HashSet::new(),
            limited: false,
        };
        let mut count = 0;
        let mut until = None;
        loop {
            let mut filter = filter.clone();
            if let Some(until) = until {
                filter = filter.until(Timestamp::from_secs(until));
            }
            let (page, result) = self.ask(place, filter).await;
            count += page.len();
            found.people.extend(page.iter().map(|(person, _)| *person));
            let oldest = page.iter().map(|(_, list)| list.created_at).min();
            self.save(page);
            result?;
            // A relay may return fewer than it has, so only an empty page is the end.
            let Some(oldest) = oldest else { break };
            if count >= MOST {
                found.limited = true;
                break;
            }
            until = if until == Some(oldest) {
                // Everything it returned is from one second. It would return the same again.
                let Some(earlier) = oldest.checked_sub(1) else {
                    break;
                };
                Some(earlier)
            } else {
                Some(oldest)
            };
        }
        Ok(found)
    }

    /// Asks one relay for lists by these people, each from the given time or later.
    async fn check(
        &self,
        place: &Place,
        mut people: Vec<(PersonKey, u64)>,
    ) -> Result<(), RelayFailure> {
        // Those with similar times together, so that each request leaves out as much as it can.
        people.sort_unstable_by_key(|(person, since)| (*since, *person));
        for people in people.chunks(PEOPLE) {
            let filter = Filter::new()
                .kind(Kind::ContactList)
                .authors(people.iter().map(|(person, _)| person.to_nostr()))
                .since(Timestamp::from_secs(people[0].1))
                .limit(PEOPLE);
            let (lists, result) = self.ask(place, filter).await;
            self.save(lists);
            result?;
        }
        Ok(())
    }

    async fn ask(&self, place: &Place, filter: Filter) -> (Lists, Result<u64, RelayFailure>) {
        let (reply, answer) = oneshot::channel();
        let _ = place.jobs.send(Order::Fetch(Box::new(Job::lists(
            self.id, filter, self.user, reply,
        ))));
        answer
            .await
            .unwrap_or((Vec::new(), Err(RelayFailure::Disconnected)))
    }

    fn save(&self, mut lists: Lists) {
        // Someone can follow themselves, but is not their own follower.
        let user = PersonKey::from_nostr(self.user);
        lists.retain(|(person, _)| *person != user);
        if !lists.is_empty() {
            let id = self.id;
            let _ = self.records.send(Record::FollowLists { id, lists });
        }
    }
}

/// When a relay was last searched. `None` if it is time to search it in full.
fn last(known: &Known, address: &RelayAddress, now: u64) -> Option<Searched> {
    let searched = known.relays.get(address.as_str()).copied();
    // A time in the future means the clock was wrong.
    searched.filter(|last| last.at <= now && now.abs_diff(last.full) < FULL_EVERY)
}

/// Whose lists to ask one relay for, and from what time. Its newest list from anyone it returned
/// in the first step is known already.
fn to_check(
    known: &Known,
    before: &Known,
    found: Option<&Found>,
    last: Option<Searched>,
) -> Vec<(PersonKey, u64)> {
    known
        .people
        .iter()
        .filter(|(person, list)| {
            list.follows && found.is_none_or(|found| !found.people.contains(person))
        })
        .map(|(person, list)| {
            // This relay has not been asked about a list that has just been found.
            let is_new = before.people.get(person) != Some(list);
            let since = last
                .filter(|_| !is_new)
                .map_or(0, |last| last.at.saturating_sub(MARGIN));
            (*person, list.created_at.max(since))
        })
        .collect()
}
