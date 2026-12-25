//! Checking the user's relays for anything new: which were asked, what each said, and when.
//!
//! Everything the window says about this comes from here, so no two places can disagree. The
//! user's own notes and the feed are checked apart. For the user's own, only relays that they
//! write to count, because no other relay is asked for them. The feed asks every relay.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use nodyn_core::reader::{
    Connection, Event, RelayAddress, RelayFailure, RelayState, RequestId, Unavailable,
};
use nodyn_core::store::NotesOf;

const RELAY_LIST: u16 = 10002;
/// The least time between two checks that the user did not ask for.
const AUTOMATIC_EVERY: Duration = Duration::from_mins(1);

/// The latest check, and the one before while that is running. It lasts for one sign-in.
pub struct Checking {
    of: NotesOf,
    /// Requests of the running check that some relay has still to answer.
    pub unfinished: HashSet<RequestId>,
    /// Those for the newest notes, which stand for the whole check.
    notes: HashSet<RequestId>,
    /// How many of those there are in all, sent or not.
    parts: usize,
    /// How many of them have still to be sent.
    unsent: usize,
    /// What each relay has said to them.
    answers: HashMap<RelayAddress, Answers>,
    outcome: Option<Outcome>,
    /// When any relay last answered, as a Unix time. It can be from before Nodyn started.
    last_checked: Option<u64>,
    /// Whether anything was saved for the user before this check.
    has_saved: bool,
    /// Whether a relay that failed has connected since.
    is_missed: bool,
    last_automatic: Option<Instant>,
}

/// What one relay has said to the requests for the newest notes.
#[derive(Default)]
struct Answers {
    /// How many it has fully answered.
    complete: usize,
    /// Why it did not fully answer the first that it failed.
    failure: Option<RelayFailure>,
}

/// How a check went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    /// How many relays returned everything asked for.
    pub answered: usize,
    /// How many were asked.
    pub relays: usize,
    /// When it finished, as a Unix time.
    pub at: u64,
    /// Why no relay answered. `None` if any did.
    pub problem: Option<Problem>,
}

/// Why a check found out nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// No relay answered.
    Unreachable,
    /// Every relay that could be reached refused.
    Refused,
    /// The user has relays, but none for their own notes.
    NoWriteRelays,
    /// There are no relays to ask.
    Unavailable(Unavailable),
}

impl Problem {
    /// Whether it is likely to be the network.
    pub fn is_unreachable(self) -> bool {
        matches!(
            self,
            Self::Unreachable | Self::Unavailable(Unavailable::SignInRelaysUnreachable)
        )
    }
}

/// How far one relay has got with the running check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    Connecting,
    Checking,
    Checked,
    Unreachable,
    Silent,
    Refused,
}

impl Default for Checking {
    fn default() -> Self {
        Self::new(NotesOf::User)
    }
}

impl Checking {
    pub fn new(of: NotesOf) -> Self {
        Self {
            of,
            unfinished: HashSet::new(),
            notes: HashSet::new(),
            parts: 0,
            unsent: 0,
            answers: HashMap::new(),
            outcome: None,
            last_checked: None,
            has_saved: false,
            is_missed: false,
            last_automatic: None,
        }
    }

    /// Whose notes are looked for.
    pub fn of(&self) -> NotesOf {
        self.of
    }

    /// Which of the user's relays are asked for those notes.
    pub fn asked<'a>(&self, relays: &'a [RelayState]) -> impl Iterator<Item = &'a RelayState> {
        let of = self.of;
        relays.iter().filter(move |relay| match of {
            NotesOf::User => relay.role.writes(),
            NotesOf::Followed => true,
        })
    }

    /// These requests make up a new check. `None` means reading has stopped, so no answer will
    /// come.
    pub fn start(
        &mut self,
        notes: Option<RequestId>,
        others: impl IntoIterator<Item = Option<RequestId>>,
    ) {
        self.start_in_parts(1);
        self.sent(notes);
        self.unfinished.extend(others.into_iter().flatten());
    }

    /// The same, for notes that take this many requests. Tell [`sent`](Self::sent) of each.
    pub fn start_in_parts(&mut self, parts: usize) {
        self.notes.clear();
        self.parts = parts;
        self.unsent = parts;
        self.answers.clear();
        self.is_missed = false;
    }

    pub fn sent(&mut self, notes: Option<RequestId>) {
        self.unsent = self.unsent.saturating_sub(1);
        self.unfinished.extend(notes);
        self.notes.extend(notes);
    }

    pub fn is_running(&self) -> bool {
        !self.unfinished.is_empty() || self.unsent > 0
    }

    /// What a relay has said to the whole check. `None` until that is known.
    fn answer(&self, relay: &RelayAddress) -> Option<Result<(), &RelayFailure>> {
        let answers = self.answers.get(relay)?;
        match &answers.failure {
            Some(failure) => Some(Err(failure)),
            None => (answers.complete >= self.parts).then_some(Ok(())),
        }
    }

    /// What was saved for a request, from before this check.
    pub fn saved(&mut self, request: RequestId, events: &[Event]) {
        // A relay list alone is nothing to look at.
        self.has_saved |= self.unfinished.contains(&request)
            && events.iter().any(|event| event.kind != RELAY_LIST);
    }

    /// Whether anything was saved for the user before this check.
    pub fn has_saved(&self) -> bool {
        self.has_saved
    }

    /// One relay has finished with a request.
    pub fn answered(
        &mut self,
        request: RequestId,
        relay: RelayAddress,
        result: &Result<u64, RelayFailure>,
    ) {
        if self.notes.contains(&request) {
            let answers = self.answers.entry(relay).or_default();
            match result {
                Ok(_) => answers.complete += 1,
                Err(failure) => {
                    answers.failure.get_or_insert_with(|| failure.clone());
                }
            }
        }
    }

    /// Every relay has finished with a request. If that ends the check, and any relay answered,
    /// returns the time to save.
    pub fn finished(
        &mut self,
        request: RequestId,
        relays: &[RelayState],
        unavailable: Option<Unavailable>,
    ) -> Option<u64> {
        if !self.unfinished.remove(&request) || self.is_running() {
            return None;
        }
        let at = now();
        let answers = self.answers.values();
        let is_complete = |answers: &&Answers| answers.failure.is_none();
        let answered = answers.clone().filter(is_complete).count();
        let relays = self.asked(relays).count();
        // One that answered only in part can still have returned something.
        let problem = if answers.clone().any(|answers| answers.complete > 0) {
            None
        } else if let Some(reason) = unavailable {
            Some(Problem::Unavailable(reason))
        } else if relays == 0 {
            Some(Problem::NoWriteRelays)
        } else if answers.filter_map(|a| a.failure.as_ref()).any(is_refusal) {
            Some(Problem::Refused)
        } else {
            Some(Problem::Unreachable)
        };
        self.outcome = Some(Outcome {
            answered,
            relays,
            at,
            problem,
        });
        if answered == 0 {
            return None;
        }
        self.last_checked = Some(at);
        Some(at)
    }

    /// There are no relays to ask any more. A check may have ended just before.
    pub fn unavailable(&mut self, reason: Unavailable) {
        self.outcome = Some(Outcome {
            answered: 0,
            relays: 0,
            at: now(),
            problem: Some(Problem::Unavailable(reason)),
        });
    }

    /// The latest finished check.
    pub fn outcome(&self) -> Option<Outcome> {
        self.outcome
    }

    /// Why the latest finished check found out nothing.
    pub fn problem(&self) -> Option<Problem> {
        self.outcome.and_then(|outcome| outcome.problem)
    }

    /// When any relay last answered before Nodyn started.
    pub fn checked_before(&mut self, time: u64) {
        self.last_checked = self.last_checked.max(Some(time));
    }

    pub fn last_checked(&self) -> Option<u64> {
        self.last_checked
    }

    pub fn progress(&self, relay: &RelayState) -> Progress {
        match (self.answer(&relay.address), relay.connection) {
            (Some(Ok(())), _) => Progress::Checked,
            (Some(Err(RelayFailure::Unreachable | RelayFailure::Disconnected)), _) => {
                Progress::Unreachable
            }
            (Some(Err(RelayFailure::TimedOut)), _) => Progress::Silent,
            (Some(Err(RelayFailure::Refused(_))), _) => Progress::Refused,
            (None, Connection::Connected) => Progress::Checking,
            (None, _) => Progress::Connecting,
        }
    }

    /// A relay has connected. If it failed before, it may have something new.
    pub fn connected(&mut self, relay: &RelayAddress) {
        // One that refused is likely to refuse again.
        self.is_missed |= matches!(self.answer(relay), Some(Err(failure)) if !is_refusal(failure));
    }

    /// Whether to check again without being asked, because a relay that failed is back. If so,
    /// that counts as done.
    pub fn is_due(&mut self, now: Instant) -> bool {
        let is_due = self.is_missed
            && !self.is_running()
            && self
                .last_automatic
                .is_none_or(|last| now.duration_since(last) >= AUTOMATIC_EVERY);
        if is_due {
            self.last_automatic = Some(now);
            self.is_missed = false;
        }
        is_due
    }
}

fn is_refusal(failure: &RelayFailure) -> bool {
    matches!(failure, RelayFailure::Refused(_))
}

fn now() -> u64 {
    u64::try_from(Timestamp::now().as_second()).unwrap_or_default()
}

#[cfg(test)]
pub mod tests;
