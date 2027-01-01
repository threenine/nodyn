//! NIP-46 requests that `nostr-connect` does not offer: `ping` and `switch_relays`.
//!
//! Each is sent on connections of its own, to relays the caller chooses. So a request that the
//! user did not ask for can leave out a relay that wakes their phone.

use futures::StreamExt;
use nostr::nips::nip44::{self, Version};
use nostr::prelude::{
    Event, EventBuilder, Filter, FinalizeEvent, Keys, Kind, PublicKey, RelayUrl, Tag,
};
use nostr_sdk::client::Client;
use nostr_sdk::relay::{Relay, RelayNotification, RelayOptions, RelayStatus};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::task::JoinSet;

use crate::sign_in_relays::{self, MAX_RELAYS};

/// What a signer replied.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Reply {
    id: String,
    /// Only requests have one.
    method: Value,
    result: Value,
    error: Value,
}

/// Sends one request to the signer on these relays, on connections that close when this ends or
/// is dropped. `None` if no relay is left to hear from. It has no time limit.
pub(super) async fn ask(
    keys: &Keys,
    signer: PublicKey,
    relays: &[RelayUrl],
    method: &str,
) -> Option<Reply> {
    // Any unique text will do, and a new key's is random.
    let id = Keys::generate().public_key().to_hex();
    let request = request(keys, signer, &id, method)?;

    let client = Client::default();
    // One task each, so a relay that is down does not hold up the others. The same event goes to
    // all of them, so the signer sees one request.
    let mut waiting = JoinSet::new();
    for url in relays {
        if let Some(relay) = connection(&client, url).await {
            let (keys, request, id) = (keys.clone(), request.clone(), id.clone());
            waiting.spawn(async move {
                send(&relay, &request, |event| reply(event, &keys, signer, &id)).await
            });
        }
    }
    while let Some(answer) = waiting.join_next().await {
        if let Ok(Some(reply)) = answer {
            return Some(reply);
        }
    }
    None
}

/// Built by hand, because the library's list of methods has no `switch_relays`.
fn request(keys: &Keys, signer: PublicKey, id: &str, method: &str) -> Option<Event> {
    let message = json!({ "id": id, "method": method, "params": [] }).to_string();
    let content = nip44::encrypt(keys.secret_key(), &signer, message, Version::default()).ok()?;
    EventBuilder::new(Kind::NostrConnect, content)
        .tag(Tag::public_key(signer))
        .finalize(keys)
        .ok()
}

/// A connection used once, so it is not opened again if it drops.
async fn connection(client: &Client, url: &RelayUrl) -> Option<Relay> {
    let options = RelayOptions::new().reconnect(false);
    client.add_relay(url).opts(options).await.ok()?;
    client.relay(url).await.ok()?
}

/// Sends `request` to one relay and waits for a reply. `None` if the relay fails first.
async fn send(
    relay: &Relay,
    request: &Event,
    reply: impl Fn(&Event) -> Option<Reply>,
) -> Option<Reply> {
    let mut notifications = relay.notifications();
    relay.try_connect().await.ok()?;
    // Before asking, so the reply is not missed.
    let replies = Filter::new()
        .pubkey(request.pubkey)
        .kind(Kind::NostrConnect)
        .limit(0);
    relay.subscribe(replies).await.ok()?;
    relay.send_event(request).await.ok()?;
    while let Some(notification) = notifications.next().await {
        match notification {
            RelayNotification::Event { event, .. } => {
                if let Some(reply) = reply(&event) {
                    return Some(reply);
                }
            }
            RelayNotification::RelayStatus {
                status: RelayStatus::Disconnected | RelayStatus::Terminated,
            } => return None,
            _ => {}
        }
    }
    None
}

/// The signer's reply to the request with this ID, if `event` is that. Anyone can send events to
/// Nodyn's key, so the sender counts.
fn reply(event: &Event, keys: &Keys, signer: PublicKey, id: &str) -> Option<Reply> {
    if event.pubkey != signer {
        return None;
    }
    let text = nip44::decrypt(keys.secret_key(), &signer, &event.content).ok()?;
    let reply: Reply = serde_json::from_str(&text).ok()?;
    (reply.method.is_null() && reply.id == id).then_some(reply)
}

impl Reply {
    /// The relays a signer named in reply to `switch_relays`: only those that are `usable`, each
    /// once, and no more than [`MAX_RELAYS`]. Empty means stay on the current ones.
    ///
    /// The first ones are kept, because Symudol puts its own relay before up to 8 others.
    pub(super) fn relays(&self, usable: fn(&str) -> Option<RelayUrl>) -> Vec<RelayUrl> {
        let mut relays = Vec::new();
        if !self.error.is_null() {
            return relays;
        }
        // NIP-46 results are text, so the list is JSON inside it. Allow a plain list too.
        let named = match &self.result {
            Value::String(text) => serde_json::from_str(text).unwrap_or_default(),
            other => other.clone(),
        };
        let named = named.as_array().map(Vec::as_slice).unwrap_or_default();
        for relay in named.iter().filter_map(Value::as_str).filter_map(usable) {
            if relays.len() < MAX_RELAYS && !relays.contains(&relay) {
                relays.push(relay);
            }
        }
        relays
    }
}

/// The address, if it follows the rules for the sign-in relays a user types. Unlike there, the
/// signer has to write `wss://`.
pub(super) fn usable(address: &str) -> Option<RelayUrl> {
    let is_secure = address
        .get(..6)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("wss://"));
    is_secure
        .then(|| sign_in_relays::parse(address).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(result: &Value) -> Reply {
        serde_json::from_value(json!({ "id": "1", "result": result })).unwrap()
    }

    fn relays(reply: &Reply) -> Vec<String> {
        let relays = reply.relays(usable);
        relays.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn only_the_signers_reply_to_this_request_counts() {
        let (nodyn, signer, other) = (Keys::generate(), Keys::generate(), Keys::generate());
        let event = |from: &Keys, message: Value| {
            let to = nodyn.public_key();
            let content = nip44::encrypt(
                from.secret_key(),
                &to,
                message.to_string(),
                Version::default(),
            );
            EventBuilder::new(Kind::NostrConnect, content.unwrap())
                .finalize(from)
                .unwrap()
        };
        let counts = |event: &Event| reply(event, &nodyn, signer.public_key(), "1").is_some();
        let pong = |id: &str| json!({ "id": id, "result": "pong", "error": null });
        assert!(counts(&event(&signer, pong("1"))));
        assert!(!counts(&event(&signer, pong("2"))));
        assert!(!counts(&event(&other, pong("1"))));
        // A request is not a reply.
        let request = json!({ "id": "1", "method": "ping", "params": [] });
        assert!(!counts(&event(&signer, request)));
    }

    #[test]
    fn reads_the_relays_a_signer_names() {
        let list = json!(["wss://a.example", "WSS://B.example/path"]);
        for result in [Value::String(list.to_string()), list] {
            assert_eq!(
                relays(&answer(&result)),
                ["wss://a.example", "wss://b.example/path"]
            );
        }
    }

    #[test]
    fn stays_when_no_usable_relay_is_named() {
        for result in [
            Value::Null,
            json!("null"),
            json!("[]"),
            json!("ack"),
            json!("[\"wss://a.example\""),
            json!("{\"relay\":\"wss://a.example\"}"),
            json!(7),
        ] {
            assert_eq!(relays(&answer(&result)), [] as [&str; 0], "{result}");
        }
        let refused = json!({ "id": "1", "result": "[\"wss://a.example\"]", "error": "no" });
        let refused: Reply = serde_json::from_value(refused).unwrap();
        assert_eq!(relays(&refused), [] as [&str; 0]);
    }

    #[test]
    fn leaves_out_what_is_not_a_secure_relay() {
        let list = json!([
            "ws://a.example",
            "a.example",
            "https://a.example",
            "wss://nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5",
            "wss://6b911fd37cdf5c81d4c0adb1ab7fa822ed253ab0ad9aa18d77257c88b29b718e",
            "wss://user:password@a.example",
            "wss://word",
            "wss://",
            "",
            "é€é€",
            7,
            "wss://good.example",
            "wss://good.example/",
        ]);
        assert_eq!(relays(&answer(&list)), ["wss://good.example"]);
    }

    #[test]
    fn keeps_the_first_eight() {
        let list: Vec<_> = (0..9).map(|n| format!("wss://{n}.relay.example")).collect();
        assert_eq!(relays(&answer(&json!(list))), list[..8]);
    }
}
