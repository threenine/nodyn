use nostr::nips::nip46::NostrConnectRequest as SignerRequest;
use nostr_connect::prelude::{
    NostrConnectKeys, NostrConnectRemoteSigner, NostrConnectSignerActions,
};
use nostr_sdk::local_relay::LocalRelay;
use tokio::task::JoinHandle;

use super::*;

mod relays;

/// Approves everything except, if `refuses`, a `ping`.
struct Approve {
    refuses: bool,
}

impl NostrConnectSignerActions for Approve {
    fn approve(&self, _: &PublicKey, request: &SignerRequest) -> bool {
        !(self.refuses && matches!(request, SignerRequest::Ping))
    }
}

const SOON: Rules = Rules {
    answer: Duration::from_secs(2),
    name_relays: Duration::from_secs(1),
    change_relays: Duration::from_secs(2),
    ..RULES
};

/// A signer that is running on `relays`, and Nodyn's connection to it.
async fn connected(
    relays: Vec<RelayUrl>,
    refuses: bool,
    rules: Rules,
) -> (JoinHandle<()>, RemoteSigner) {
    let keys = NostrConnectKeys::new(Keys::generate(), Keys::generate());
    let signer = NostrConnectRemoteSigner::new(keys, relays, None, None).unwrap();
    let uri = signer.bunker_uri();
    let running = tokio::spawn(async move {
        let _ = signer.serve(Approve { refuses }).await;
    });
    // It has no way to say that it is listening.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let signed_in = connect(uri, Keys::generate(), Arc::new(|_| {}), rules)
        .await
        .unwrap();
    (running, signed_in.signer)
}

async fn relay() -> (LocalRelay, RelayUrl) {
    let relay = LocalRelay::new();
    relay.run().await.unwrap();
    let url = relay.url().await;
    (relay, url)
}

#[tokio::test]
async fn a_check_tells_whether_the_signer_answers() {
    for refuses in [false, true] {
        let (relay, url) = relay().await;
        let (running, signer) = connected(vec![url], refuses, SOON).await;
        assert_eq!(signer.check(Reach::Quietly).await, Check::Answered);
        // Again, on a new connection.
        assert_eq!(signer.check(Reach::Quietly).await, Check::Answered);

        running.abort();
        let _ = running.await;
        let silent = |relay_connected| Check::Silent { relay_connected };
        assert_eq!(signer.check(Reach::Quietly).await, silent(true));

        relay.shutdown();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(signer.check(Reach::Quietly).await, silent(false));
    }
}

#[tokio::test]
async fn one_relay_that_is_down_does_not_matter() {
    let (_relay, url) = relay().await;
    let down = RelayUrl::parse("ws://127.0.0.1:1").unwrap();
    let (_running, signer) = connected(vec![down, url], false, RULES).await;
    // The full time: this signer first waits a few seconds for the relay that is down.
    assert_eq!(signer.check(Reach::Quietly).await, Check::Answered);
}

fn new_request() -> NostrConnectRequest {
    let mut relays = SignInRelays::default();
    relays.add("wss://relay.one.example").unwrap();
    relays.add("wss://relay.two.example").unwrap();
    NostrConnectRequest::new(&relays)
}

const BUNKER: &str = "bunker://79dff8f82963424e0bb02708a22e44b4980893e3a4be0fa3cb60a43b946764e3?relay=wss://relay.nsec.app&secret=abc";

#[test]
fn refuses_private_keys_in_every_form() {
    for input in [
        "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5",
        "  NSEC1VL029MGPSPEDVA04G90VLTKH6FVH240ZQTV9K0T9AF8935KE9LAQSNLFE5  ",
        "nostr:nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5",
        "ncryptsec1qgg9947rlpvqu76pj5ecreduf9jxhselq2nae2kghhvd5g7dgjtcxfqtd67p9m0w57lspw8gsq6yphnm8623nsl8xn9j4jdzz84zm3frztj3z7s35vpzmqf6ksu8r89qk5z2zxfmu5gv8th8wclt0h4p",
        "6b911fd37cdf5c81d4c0adb1ab7fa822ed253ab0ad9aa18d77257c88b29b718e",
    ] {
        assert_eq!(
            parse_bunker_uri(input),
            Err(SignInError::PrivateKeyRejected),
            "{input}"
        );
    }
}

#[test]
fn accepts_bunker_uri() {
    let uri = parse_bunker_uri(&format!("  {BUNKER}\n")).unwrap();
    assert!(uri.is_bunker());
}

#[test]
fn refuses_other_input() {
    for input in [
        "",
        "hello",
        "https://example.com",
        "npub1sg6plzptd64u62a878hep2kev88swjh3tw00gjsfl8f237lmu63q0uf63m",
    ] {
        assert_eq!(
            parse_bunker_uri(input),
            Err(SignInError::NotABunkerUri),
            "{input}"
        );
    }
}

#[test]
fn refuses_client_uri_where_bunker_expected() {
    let request = new_request();
    assert_eq!(
        parse_bunker_uri(&request.uri()),
        Err(SignInError::NotABunkerUri)
    );
}

/// The decoded query parameters of a `nostrconnect://` URI.
fn params(uri: &str) -> Vec<(String, String)> {
    Url::parse(uri)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

fn param(uri: &str, name: &str) -> Vec<String> {
    params(uri)
        .into_iter()
        .filter_map(|(key, value)| (key == name).then_some(value))
        .collect()
}

#[test]
fn nostr_connect_uri_has_the_nip46_parameters() {
    let request = new_request();
    let uri = request.uri();
    assert!(
        uri.starts_with(&format!("nostrconnect://{}?", request.keys.public_key())),
        "{uri}"
    );
    assert_eq!(
        param(&uri, "relay"),
        ["wss://relay.one.example", "wss://relay.two.example"]
    );
    assert_eq!(param(&uri, "name"), ["Nodyn"]);
    assert_eq!(param(&uri, "url"), ["https://github.com/threenine/nodyn"]);
    assert_eq!(param(&uri, "perms"), ["get_public_key"]);
    // The older form of the URI.
    assert_eq!(param(&uri, "metadata"), [] as [String; 0]);
}

#[test]
fn nostr_connect_uri_carries_the_secret_the_connection_checks() {
    let request = new_request();
    let secret = param(&request.uri(), "secret");
    assert_eq!(secret.len(), 1);
    assert_ne!(secret[0], "");
    assert_eq!(request.uri.secret(), Some(secret[0].as_str()));
    // Each request gets its own keypair and secret.
    let other = new_request();
    assert_ne!(request.keys.public_key(), other.keys.public_key());
    assert_ne!(secret, param(&other.uri(), "secret"));
}

#[test]
fn nostr_connect_uri_escapes_its_values() {
    let uri = new_request().uri();
    assert!(
        uri.contains("relay=wss%3A%2F%2Frelay.one.example&"),
        "{uri}"
    );
    assert!(!uri.contains(['{', '"', ' ']), "{uri}");
}

#[test]
fn debug_hides_connect_secret() {
    let request = new_request();
    let secret = request.uri.secret().unwrap();
    assert!(!format!("{request:?}").contains(secret));
}

#[test]
fn only_permanent_failures_end_the_session() {
    assert!(SignInError::AccountChanged.ends_session());
    assert!(SignInError::NoSession.ends_session());
    assert!(SignInError::CorruptSession("x".into()).ends_session());
    assert!(!SignInError::Timeout.ends_session());
    // The user decides whether to try a refused session again.
    assert!(!SignInError::Rejected("revoked".into()).ends_session());
    assert!(!SignInError::Signer("offline".into()).ends_session());
    assert!(!SignInError::Keyring("locked".into()).ends_session());
}

#[tokio::test]
async fn auth_url_only_opens_https() {
    let opened = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = opened.clone();
    let handler = AuthUrl(Arc::new(move |url| sink.lock().unwrap().push(url)));

    handler
        .on_auth_url(Url::parse("https://signer.example/approve").unwrap())
        .await
        .unwrap();
    assert!(
        handler
            .on_auth_url(Url::parse("file:///etc/passwd").unwrap())
            .await
            .is_err()
    );
    assert_eq!(
        *opened.lock().unwrap(),
        vec!["https://signer.example/approve".to_string()]
    );
}
