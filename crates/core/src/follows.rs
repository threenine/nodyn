//! Who someone follows, from their follow list (NIP-02, kind 3).

use std::collections::HashSet;

use nostr::prelude::{Event as NostrEvent, PublicKey};

use crate::profile::PersonKey;
use crate::reader::Event;

/// Reads a kind 3 event: everyone in it once, the newest follow first.
///
/// Clients add each new follow at the end, so someone listed twice was followed when they were
/// first listed. Tags without a valid key are left out. The relay addresses and names beside
/// each key are ignored, and those relays are never contacted.
#[must_use]
pub fn read(event: &Event) -> Vec<PersonKey> {
    let mut seen = HashSet::new();
    let mut people: Vec<PersonKey> = event
        .tags
        .iter()
        .filter_map(|tag| match &tag[..] {
            [name, key, ..] if name == "p" => PersonKey::from_hex(key),
            _ => None,
        })
        .filter(|person| seen.insert(*person))
        .collect();
    people.reverse();
    people
}

/// Whether a kind 3 event has `person` in it. Quicker than reading it all.
pub(crate) fn includes(event: &NostrEvent, person: &PublicKey) -> bool {
    let person = person.to_hex();
    event.tags.iter().any(|tag| match tag.as_slice() {
        [name, key, ..] => name == "p" && key.eq_ignore_ascii_case(&person),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use nostr::prelude::{EventBuilder, FinalizeEvent, Keys, Kind, Tag};

    use super::*;

    fn list(tags: &[&[&str]]) -> Event {
        Event {
            id: String::new(),
            author: String::new(),
            created_at: 0,
            kind: 3,
            tags: tags
                .iter()
                .map(|tag| tag.iter().map(|&part| part.to_owned()).collect())
                .collect(),
            content: String::new(),
            signature: String::new(),
        }
    }

    #[test]
    fn everyone_is_listed_once_newest_first() {
        let [a, b, c] = ["a1", "b2", "c3"].map(|byte| byte.repeat(32));
        let event = list(&[
            &["p", &a, "wss://relay.example", "Ann"],
            &["p", &b],
            // The same person again, in capitals.
            &["p", &a.to_uppercase()],
            &["p", &c, ""],
        ]);
        let expected = [&c, &b, &a].map(|key| PersonKey::from_hex(key).unwrap());
        assert_eq!(read(&event), expected);
    }

    #[test]
    fn anything_else_is_left_out() {
        let key = "a1".repeat(32);
        let long = format!("{key}00");
        let npub = PersonKey::from_hex(&key).unwrap().npub();
        let event = list(&[
            &[],
            &["p"],
            &["p", ""],
            &["p", "a1"],
            &["p", &long],
            &["p", &"zz".repeat(32)],
            &["p", &npub],
            &["P", &key],
            &["e", &key],
            &["t", "nostr"],
        ]);
        assert_eq!(read(&event), []);
        assert_eq!(read(&list(&[])), []);
    }

    #[test]
    fn someone_is_found_in_a_list_only_as_a_person() {
        let person = Keys::generate().public_key();
        let hex = person.to_hex();
        for (tag, expected) in [
            (vec!["p", hex.as_str()], true),
            (vec!["p", &hex.to_uppercase(), "wss://relay.example"], true),
            (vec!["p", &hex[..63]], false),
            (vec!["e", &hex], false),
            (vec!["p"], false),
        ] {
            let event = EventBuilder::new(Kind::ContactList, "")
                .tags([
                    Tag::parse(["p", &"a1".repeat(32)]).unwrap(),
                    Tag::parse(tag.clone()).unwrap(),
                ])
                .finalize(&Keys::generate())
                .unwrap();
            assert_eq!(includes(&event, &person), expected, "{tag:?}");
        }
    }
}
