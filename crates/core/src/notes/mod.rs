//! What a note (kind 1) says, and what it answers.
//!
//! Notes are untrusted text. [`Note::read`] cleans it up as [`profile`](crate::profile) does,
//! then finds the people, notes, links and pictures in it. Nothing here opens a link or
//! contacts anyone.

use crate::reader::Event;

mod parts;
mod reply;
#[cfg(test)]
mod tests;

pub use parts::{Link, Part, Reference, shorten};
pub use reply::Reply;

/// A note, ready to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// The whole text, in order. Empty if there is nothing to see.
    pub parts: Vec<Part>,
    /// What it answers. `None` if it starts a conversation, or only quotes or mentions others.
    pub reply: Option<Reply>,
}

impl Note {
    /// Reads a kind 1 event.
    #[must_use]
    pub fn read(event: &Event) -> Self {
        let parts = parts::split(&event.content, &event.tags);
        let reply = reply::find(&event.tags, &parts);
        Self { parts, reply }
    }
}
