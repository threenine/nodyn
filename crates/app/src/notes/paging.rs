//! How far back relays have been asked for notes.

use nodyn_core::reader::{Reader, Request, RequestId};

/// Older notes are asked for when this many rows, or fewer, follow the last one in view.
pub const NEAR_END: usize = 10;

/// What is known about notes older than the ones asked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Older {
    /// Nothing until relays answer.
    #[default]
    Unknown,
    /// Some relay may have notes from this Unix time or earlier.
    From(u64),
    /// Every relay that answered has returned its oldest note.
    None,
}

/// A request for notes, and what its relays have answered.
pub struct Asked {
    pub id: RequestId,
    pub until: Option<u64>,
    /// The newest time that some relay may have more from.
    next: Option<u64>,
    answered: bool,
}

impl Asked {
    /// `None` if reading has stopped.
    pub fn new(reader: &Reader, request: Request) -> Option<Self> {
        let until = request.until;
        Some(Self {
            id: reader.request(request)?,
            until,
            next: None,
            answered: false,
        })
    }

    /// One relay has finished. `oldest` is the time of its oldest note in this answer.
    pub fn answered(&mut self, succeeded: bool, oldest: Option<u64>) {
        self.answered |= succeeded || oldest.is_some();
        let next = match oldest {
            // Everything it returned is from one second. It would return the same again.
            Some(oldest) if self.until == Some(oldest) => oldest.checked_sub(1),
            oldest => oldest,
        };
        // The newest, or notes that only this relay has would be skipped.
        self.next = self.next.max(next);
    }

    /// What this says about older notes. `None` if no relay answered.
    pub fn older(&self) -> Option<Older> {
        self.answered
            .then(|| self.next.map_or(Older::None, Older::From))
    }
}
