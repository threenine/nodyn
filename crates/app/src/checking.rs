//! Checking the user's relays for anything new: which were asked, what each said, and when.
//!
//! Everything the window says about this comes from here, so no two places can disagree. Only
//! relays that hold the user's own notes count, because no other relay is asked for them.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use nodyn_core::reader::{
    Connection, Event, RelayAddress, RelayFailure, RelayState, RequestId, Unavailable,
};

const RELAY_LIST: u16 = 10002;
/// The least time between two checks that the user did not ask for.
const AUTOMATIC_EVERY: Duration = Duration::from_mins(1);

/// The latest check, and the one before while that is running. It lasts for one sign-in.
#[derive(Default)]
pub struct Checking {
    /// Requests of the running check that some relay has still to answer.
    pub unfinished: HashSet<RequestId>,
    /// The one for the newest notes, which stands for the whole check.
    notes: Option<RequestId>,
    /// What each relay has said to that.
    answers: HashMap<RelayAddress, Result<(), RelayFailure>>,
    outcome: Option<Outcome>,
    /// When any relay last answered, as a Unix time. It can be from before Nodyn started.
    last_checked: Option<u64>,
    /// Whether anything was saved for the user before this check.
    has_saved: bool,
    /// Whether a relay that failed has connected since.
    is_missed: bool,
    last_automatic: Option<Instant>,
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

/// The relays that hold the user's own notes.
pub fn asked(relays: &[RelayState]) -> impl Iterator<Item = &RelayState> {
    relays.iter().filter(|relay| relay.role.writes())
}

impl Checking {
    /// These requests make up a new check. `None` means reading has stopped, so no answer will
    /// come.
    pub fn start(
        &mut self,
        notes: Option<RequestId>,
        others: impl IntoIterator<Item = Option<RequestId>>,
    ) {
        self.unfinished.extend(notes);
        self.unfinished.extend(others.into_iter().flatten());
        self.notes = notes;
        self.answers.clear();
        self.is_missed = false;
    }

    pub fn is_running(&self) -> bool {
        !self.unfinished.is_empty()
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
        if self.notes == Some(request) {
            let result = result.as_ref().map(drop).map_err(Clone::clone);
            self.answers.insert(relay, result);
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
        let answered = self.answers.values().filter(|answer| answer.is_ok());
        let answered = answered.count();
        let relays = asked(relays).count();
        let problem = if answered > 0 {
            None
        } else if let Some(reason) = unavailable {
            Some(Problem::Unavailable(reason))
        } else if relays == 0 {
            Some(Problem::NoWriteRelays)
        } else if self.answers.values().any(is_refusal) {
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
        match (self.answers.get(&relay.address), relay.connection) {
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
        let answer = self.answers.get(relay);
        // One that refused is likely to refuse again.
        self.is_missed |= answer.is_some_and(|answer| answer.is_err() && !is_refusal(answer));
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

fn is_refusal(answer: &Result<(), RelayFailure>) -> bool {
    matches!(answer, Err(RelayFailure::Refused(_)))
}

fn now() -> u64 {
    u64::try_from(Timestamp::now().as_second()).unwrap_or_default()
}

#[cfg(test)]
pub mod tests;
