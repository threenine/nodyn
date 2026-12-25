//! A long list of people that can be searched, shown in full and in a panel beside the notes.

use std::cell::OnceCell;
use std::ops::Range;

use nodyn_core::profile::PersonKey;

use super::People;
use crate::widgets::Scroll;

/// Profiles are asked for this many rows at a time, so that scrolling fast does not send a
/// request for each row.
const BLOCK: usize = 100;
/// How far from the last row in view a profile may be needed. More than fit in a tall window.
const NEAR: usize = 40;

/// Some people, and where the user is among them.
#[derive(Default)]
pub struct Listing {
    everyone: Vec<PersonKey>,
    query: String,
    /// The last row in view in the full list. `None` until it has been shown.
    seen: Option<usize>,
    /// The same, for the panel.
    seen_beside: Option<usize>,
    pub scroll: Scroll<PersonKey>,
    pub scroll_beside: Scroll<PersonKey>,
    /// Who the search finds. Made when needed, and again after a name changes.
    found: OnceCell<Vec<PersonKey>>,
}

impl Listing {
    pub fn everyone(&self) -> &[PersonKey] {
        &self.everyone
    }

    pub fn set(&mut self, everyone: Vec<PersonKey>) {
        self.everyone = everyone;
        self.changed();
    }

    /// Goes back to the top, with no search, as each time the list is opened or left.
    pub fn open(&mut self) {
        self.search(String::new());
    }

    pub fn search(&mut self, query: String) {
        self.query = query;
        self.seen = self.seen.map(|_| 0);
        self.scroll.to_top();
        self.changed();
    }

    /// As typed.
    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn is_searching(&self) -> bool {
        !self.query.trim().is_empty()
    }

    /// Someone's profile has changed, so the search may find others.
    pub fn changed(&mut self) {
        self.found.take();
    }

    /// The rows of the full list: everyone, or who the search finds.
    pub fn rows(&self, people: &People) -> &[PersonKey] {
        if !self.is_searching() {
            return &self.everyone;
        }
        self.found.get_or_init(|| {
            let query = self.query.trim().to_lowercase();
            let everyone = self.everyone.iter().copied();
            everyone
                .filter(|person| people.matches(*person, &query))
                .collect()
        })
    }

    pub fn seen(&mut self, row: usize) {
        self.seen = Some(row);
    }

    pub fn seen_beside(&mut self, row: usize) {
        self.seen_beside = Some(row);
    }

    /// Whose profiles the full list needs now. A search needs everyone's, because a name that has
    /// not been loaded cannot be found.
    pub fn needed(&self) -> &[PersonKey] {
        match self.seen {
            _ if self.is_searching() => &self.everyone,
            seen => &self.everyone[self.near(seen)],
        }
    }

    /// Whose profiles the panel needs now.
    pub fn needed_beside(&self) -> &[PersonKey] {
        &self.everyone[self.near(self.seen_beside)]
    }

    /// The blocks of rows around the last one in view.
    fn near(&self, seen: Option<usize>) -> Range<usize> {
        let Some(seen) = seen else { return 0..0 };
        let end = (seen + NEAR).next_multiple_of(BLOCK);
        let end = end.min(self.everyone.len());
        let start = seen.saturating_sub(NEAR) / BLOCK * BLOCK;
        start.min(end)..end
    }
}
