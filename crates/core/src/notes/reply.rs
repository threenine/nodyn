//! Whether a note is a reply, and to whom (NIP-10).

use nostr::prelude::EventId;

use super::Part;
use crate::profile::PersonKey;

/// What a reply answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// Hex ID of the note it answers.
    event: String,
    /// Who the reply says wrote that note.
    author: Option<PersonKey>,
    /// The only person it tags, if there is just one and its text does not mention them.
    only_tagged: Option<PersonKey>,
}

impl Reply {
    /// Who it answers, as far as can be told. `is_own` says whether `user` wrote the event
    /// with this hex ID.
    ///
    /// The last way is a good guess rather than proof: replies tag whoever they answer.
    #[must_use]
    pub fn answers(&self, user: PersonKey, is_own: impl FnOnce(&str) -> bool) -> Option<PersonKey> {
        self.author
            .or_else(|| is_own(&self.event).then_some(user))
            .or(self.only_tagged)
    }
}

/// An `e` tag with a valid ID.
struct EventTag<'a> {
    id: EventId,
    marker: &'a str,
    author: Option<PersonKey>,
}

/// Parses 64 hex digits.
pub(super) fn event_id(hex: &str) -> Option<EventId> {
    // The library may ignore anything after the first 64.
    (hex.len() == 64)
        .then(|| EventId::from_hex(hex).ok())
        .flatten()
}

/// What a note with these tags and parts answers.
pub(super) fn find(tags: &[Vec<String>], parts: &[Part]) -> Option<Reply> {
    let named = |name: &'static str| {
        tags.iter()
            .filter(move |tag| tag.first().is_some_and(|n| n == name))
    };
    let field = |tag: &'_ Vec<String>, index: usize| tag.get(index).cloned().unwrap_or_default();
    let events: Vec<EventTag<'_>> = named("e")
        .filter_map(|tag| {
            Some(EventTag {
                id: event_id(&field(tag, 1))?,
                marker: tag.get(3).map_or("", String::as_str),
                author: PersonKey::from_hex(&field(tag, 4)),
            })
        })
        .collect();
    let marked = |marker| events.iter().rfind(|event| event.marker == marker);
    let is_quoted = |event: &EventTag<'_>| {
        let id = event.id.to_hex();
        named("q").any(|tag| field(tag, 1).eq_ignore_ascii_case(&id))
            || parts
                .iter()
                .any(|part| matches!(part, Part::Reference(r) if r.event.as_ref() == Some(&id)))
    };
    let answered = marked("reply")
        // A direct answer to the note that started the conversation has only this one.
        .or_else(|| marked("root"))
        // Older notes have no markers, and put the note they answer last.
        .or_else(|| {
            events
                .iter()
                .rfind(|event| event.marker != "mention" && !is_quoted(event))
        })?;

    let mut tagged: Vec<PersonKey> = named("p")
        .filter_map(|tag| PersonKey::from_hex(&field(tag, 1)))
        .collect();
    tagged.sort_unstable();
    tagged.dedup();
    let only_tagged = match tagged[..] {
        [person] if !parts.contains(&Part::Person(person)) => Some(person),
        _ => None,
    };
    Some(Reply {
        event: answered.id.to_hex(),
        author: answered.author,
        only_tagged,
    })
}
