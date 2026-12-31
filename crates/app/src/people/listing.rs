//! A long list of people that can be searched, shown in full and in a panel beside the notes.

use std::cell::OnceCell;
use std::collections::HashSet;
use std::ops::Range;

use nodyn_core::profile::PersonKey;

use super::People;
use crate::widgets::Scroll;

/// Profiles are asked for this many rows at a time, so that scrolling fast does not send a
/// request for each row.
const BLOCK: usize = 100;
/// How far from the last row in view a profile may be needed. More than fit in a tall window.
const NEAR: usize = 40;

/// Pictures are shown for this many rows after those in view. Few, because each one shown tells a
/// host that the user is here.
pub const PICTURES_AFTER: usize = 10;

/// These rows, and a few after them.
pub fn in_view<T>(rows: &[T], seen: Option<Range<usize>>) -> &[T] {
    let seen = seen.unwrap_or_default();
    if seen.is_empty() {
        return &[];
    }
    let end = (seen.end + PICTURES_AFTER).min(rows.len());
    // There may be fewer rows than when it was drawn.
    &rows[seen.start.min(end)..end]
}

/// Which people are listed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    Everyone,
    Marked,
    Unmarked,
}

/// Some people, and where the user is among them.
#[derive(Default)]
pub struct Listing {
    everyone: Vec<PersonKey>,
    /// Those with a label: who follows the user, or who the user follows. `None` if that is not
    /// known, and then there is nothing to filter by.
    marked: Option<HashSet<PersonKey>>,
    filter: Filter,
    query: String,
    /// The rows in view in the full list. `None` until it has been shown.
    seen: Option<Range<usize>>,
    /// The same, for the panel.
    seen_beside: Option<Range<usize>>,
    pub scroll: Scroll<PersonKey>,
    pub scroll_beside: Scroll<PersonKey>,
    /// Who the search and filter find. Made when needed, and again after a name changes.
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

    /// Adds people at the end.
    pub fn append(&mut self, people: impl IntoIterator<Item = PersonKey>) {
        self.everyone.extend(people);
        self.changed();
    }

    /// Who gets a label.
    pub fn mark(&mut self, people: Option<HashSet<PersonKey>>) {
        self.marked = people;
        self.changed();
    }

    pub fn is_marked(&self, person: PersonKey) -> bool {
        self.marked
            .as_ref()
            .is_some_and(|marked| marked.contains(&person))
    }

    pub fn filter(&self) -> Filter {
        match self.marked {
            Some(_) => self.filter,
            None => Filter::Everyone,
        }
    }

    pub fn can_filter(&self) -> bool {
        self.marked.is_some()
    }

    pub fn show(&mut self, filter: Filter) {
        self.filter = filter;
        self.back_to_top();
    }

    /// Whether both lists are at the top.
    pub fn is_at_top(&self) -> bool {
        self.scroll.is_at_top() && self.scroll_beside.is_at_top()
    }

    /// Goes back to the top, with no search or filter, as each time the list is opened or left.
    pub fn open(&mut self) {
        self.filter = Filter::Everyone;
        self.search(String::new());
    }

    pub fn search(&mut self, query: String) {
        self.query = query;
        self.back_to_top();
    }

    fn back_to_top(&mut self) {
        self.seen = self.seen.take().map(|seen| 0..seen.len());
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

    /// Someone's profile or label has changed, so others may be listed.
    pub fn changed(&mut self) {
        self.found.take();
    }

    /// The rows of the full list: everyone, or who the search and filter find.
    pub fn rows(&self, people: &People) -> &[PersonKey] {
        let filter = self.filter();
        if !self.is_searching() && filter == Filter::Everyone {
            return &self.everyone;
        }
        self.found.get_or_init(|| {
            let query = self.query.trim().to_lowercase();
            let everyone = self.everyone.iter().copied();
            everyone
                .filter(|person| match filter {
                    Filter::Everyone => true,
                    Filter::Marked => self.is_marked(*person),
                    Filter::Unmarked => !self.is_marked(*person),
                })
                .filter(|person| query.is_empty() || people.matches(*person, &query))
                .collect()
        })
    }

    /// The full list is being opened. Its first rows are about to be in view.
    pub fn about_to_show(&mut self) {
        self.seen.get_or_insert(0..1);
    }

    /// These rows are in view.
    pub fn seen(&mut self, rows: Range<usize>) {
        self.seen = Some(rows);
    }

    pub fn seen_beside(&mut self, rows: Range<usize>) {
        self.seen_beside = Some(rows);
    }

    /// Who is in view in the full list, or a few rows below.
    pub fn in_view(&self, people: &People) -> &[PersonKey] {
        in_view(self.rows(people), self.seen.clone())
    }

    /// The same, for the panel.
    pub fn in_view_beside(&self) -> &[PersonKey] {
        in_view(&self.everyone, self.seen_beside.clone())
    }

    /// Whose profiles the full list needs now. A search needs everyone's, because a name that has
    /// not been loaded cannot be found. So does a filter, because its rows are fewer.
    pub fn needed(&self) -> &[PersonKey] {
        match &self.seen {
            _ if self.is_searching() || self.filter() != Filter::Everyone => &self.everyone,
            seen => &self.everyone[self.near(seen.as_ref())],
        }
    }

    /// Whose profiles the panel needs now.
    pub fn needed_beside(&self) -> &[PersonKey] {
        &self.everyone[self.near(self.seen_beside.as_ref())]
    }

    /// The blocks of rows around the last one in view.
    fn near(&self, seen: Option<&Range<usize>>) -> Range<usize> {
        let Some(seen) = seen else { return 0..0 };
        let seen = seen.end.saturating_sub(1);
        let end = (seen + NEAR).next_multiple_of(BLOCK);
        let end = end.min(self.everyone.len());
        let start = seen.saturating_sub(NEAR) / BLOCK * BLOCK;
        start.min(end)..end
    }
}
