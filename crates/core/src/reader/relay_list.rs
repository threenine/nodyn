//! The user's relay list (NIP-65, kind 10002).
//!
//! Parsed here rather than with the SDK's `extract_relay_list`, which silently drops a
//! relay with an empty or unknown marker.

use nostr::prelude::{Event, Tag};

use super::{RelayAddress, RelayRole, Unavailable};

/// Decides what to read from, given every list found on the sign-in relays and whether
/// any of those relays answered at all.
pub(super) fn choose(
    lists: impl IntoIterator<Item = Event>,
    any_answered: bool,
) -> Result<Vec<(RelayAddress, RelayRole)>, Unavailable> {
    match newest(lists) {
        Some(list) => {
            let relays = parse(list.tags.iter().map(Tag::as_slice));
            if relays.is_empty() {
                Err(Unavailable::NoUsableRelays)
            } else {
                Ok(relays)
            }
        }
        None if any_answered => Err(Unavailable::NoRelayList),
        None => Err(Unavailable::SignInRelaysUnreachable),
    }
}

/// The list to use: the latest, or the lowest ID if two have the same time (NIP-01).
fn newest(lists: impl IntoIterator<Item = Event>) -> Option<Event> {
    lists
        .into_iter()
        .min_by_key(|list| (std::cmp::Reverse(list.created_at), list.id))
}

/// Reads the `r` tags. Invalid addresses are skipped, and a relay listed twice keeps its
/// first position with both roles.
fn parse<'a>(tags: impl IntoIterator<Item = &'a [String]>) -> Vec<(RelayAddress, RelayRole)> {
    let mut relays: Vec<(RelayAddress, RelayRole)> = Vec::new();
    for tag in tags {
        let [name, address, rest @ ..] = tag else {
            continue;
        };
        if name != "r" {
            continue;
        }
        let Some(address) = RelayAddress::parse(address) else {
            continue;
        };
        let role = match rest.first().map(String::as_str) {
            Some("read") => RelayRole::Read,
            Some("write") => RelayRole::Write,
            // No marker means both. An unknown one is treated the same, so a relay the
            // user listed is not lost.
            _ => RelayRole::Both,
        };
        match relays.iter_mut().find(|(listed, _)| *listed == address) {
            Some((_, listed)) => *listed = listed.and(role),
            None => relays.push((address, role)),
        }
    }
    relays
}

#[cfg(test)]
mod tests {
    use nostr::prelude::{EventBuilder, FinalizeEvent, Keys, Kind, Timestamp};

    use super::*;

    fn parsed(tags: &[&[&str]]) -> Vec<(String, RelayRole)> {
        let tags: Vec<Vec<String>> = tags
            .iter()
            .map(|tag| tag.iter().map(ToString::to_string).collect())
            .collect();
        parse(tags.iter().map(Vec::as_slice))
            .into_iter()
            .map(|(address, role)| (address.to_string(), role))
            .collect()
    }

    fn list(keys: &Keys, created_at: u64, relays: &[&str]) -> Event {
        EventBuilder::new(Kind::RelayList, "")
            .tags(relays.iter().map(|r| Tag::parse(["r", *r]).unwrap()))
            .custom_created_at(Timestamp::from_secs(created_at))
            .finalize(keys)
            .unwrap()
    }

    #[test]
    fn markers_give_roles() {
        assert_eq!(
            parsed(&[
                &["r", "wss://read.example", "read"],
                &["r", "wss://write.example", "write"],
                &["r", "wss://none.example"],
                &["r", "wss://empty.example", ""],
                &["r", "wss://unknown.example", "archive"],
            ]),
            [
                ("wss://read.example".into(), RelayRole::Read),
                ("wss://write.example".into(), RelayRole::Write),
                ("wss://none.example".into(), RelayRole::Both),
                ("wss://empty.example".into(), RelayRole::Both),
                ("wss://unknown.example".into(), RelayRole::Both),
            ]
        );
    }

    #[test]
    fn repeated_relays_are_merged() {
        assert_eq!(
            parsed(&[
                &["r", "wss://a.example", "read"],
                &["r", "wss://b.example", "write"],
                &["r", "wss://A.example/", "write"],
                &["r", "wss://b.example", "write"],
            ]),
            [
                ("wss://a.example".into(), RelayRole::Both),
                ("wss://b.example".into(), RelayRole::Write),
            ]
        );
    }

    #[test]
    fn invalid_addresses_and_other_tags_are_skipped() {
        assert_eq!(
            parsed(&[
                &["r"],
                &["r", ""],
                &["r", "relay.example"],
                &["r", "https://relay.example"],
                &["e", "wss://not-a-relay-tag.example"],
                &["r", "ws://plain.example", "read"],
            ]),
            [("ws://plain.example".into(), RelayRole::Read)]
        );
    }

    #[test]
    fn newest_list_wins() {
        let keys = Keys::generate();
        let lists = [
            list(&keys, 10, &["wss://old.example"]),
            list(&keys, 30, &["wss://new.example"]),
            list(&keys, 20, &["wss://middle.example"]),
        ];
        let chosen = choose(lists, true).unwrap();
        assert_eq!(chosen.len(), 1);
        assert_eq!(chosen[0].0.as_str(), "wss://new.example");
    }

    #[test]
    fn lowest_id_wins_a_tie() {
        let keys = Keys::generate();
        let a = list(&keys, 10, &["wss://a.example"]);
        let b = list(&keys, 10, &["wss://b.example"]);
        let lowest = a.id.min(b.id);
        assert_eq!(newest([a.clone(), b.clone()]).unwrap().id, lowest);
        assert_eq!(newest([b, a]).unwrap().id, lowest);
    }

    #[test]
    fn says_why_there_is_nothing_to_read() {
        let keys = Keys::generate();
        assert_eq!(choose([], true), Err(Unavailable::NoRelayList));
        assert_eq!(choose([], false), Err(Unavailable::SignInRelaysUnreachable));
        for relays in [&[][..], &["not an address"][..]] {
            assert_eq!(
                choose([list(&keys, 10, relays)], true),
                Err(Unavailable::NoUsableRelays)
            );
        }
        // An older usable list does not replace a newer empty one.
        assert_eq!(
            choose(
                [list(&keys, 10, &["wss://a.example"]), list(&keys, 20, &[])],
                true
            ),
            Err(Unavailable::NoUsableRelays)
        );
    }
}
