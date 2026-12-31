//! Signing in with a NIP-46 remote signer.
//!
//! Two ways to connect, as NIP-46 defines them:
//!
//! - The user pastes a `bunker://` URI from their signer ([`connect_bunker`]).
//! - Nodyn shows a `nostrconnect://` URI, usually as a QR code, and the signer
//!   connects to it ([`NostrConnectRequest`]).
//!
//! Both end with a [`SignedIn`]: a live [`RemoteSigner`] and a [`Session`] to save.
//! [`restore`] reconnects from a saved session on the next start.
//!
//! Anything that looks like a private key is refused before it is parsed, so it never
//! becomes a key in memory.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use nostr::nips::nip46::NostrConnectRequest as SignerRequest;
use nostr::nips::nip46::{NostrConnectEventBuilder, NostrConnectMessage};
use nostr::prelude::{Event, Filter, FinalizeEvent, Keys, Kind, PublicKey, RelayUrl, Url, nip44};
use nostr_connect::prelude::{
    AsyncGetPublicKey, AuthUrlHandler, ErrorKind, NostrConnect, NostrConnectUri,
};
use nostr_sdk::client::Client;
use nostr_sdk::relay::{Relay, RelayNotification, RelayOptions, RelayStatus};
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::session::Session;
use crate::sign_in_relays::SignInRelays;

/// How long to wait for the signer. Long enough to approve on a phone.
pub const SIGNER_TIMEOUT: Duration = Duration::from_mins(2);

/// How long a signer has to answer [`RemoteSigner::check`]. Nobody has to approve anything.
const CHECK_TIMEOUT: Duration = Duration::from_secs(15);

/// NIP-46 permissions requested in a `nostrconnect://` URI. Nodyn only reads for now, so
/// it asks for nothing beyond the public key. Add `sign_event:<kind>` here with the first
/// feature that publishes that kind.
const REQUESTED_PERMISSIONS: &str = "get_public_key";

/// Where the signer can send the user to learn about Nodyn.
const APP_URL: &str = env!("CARGO_PKG_REPOSITORY");

/// Called with an `auth_url` the signer asks the user to open. Only `https` URLs are
/// passed on.
pub type AuthUrlCallback = Arc<dyn Fn(String) + Send + Sync>;

/// Why sign-in, restore or a keyring operation failed. Messages are shown to the user.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SignInError {
    /// The input looked like a private key.
    #[error(
        "That looks like a private key. Nodyn never takes your private key: it signs through your remote signer. Paste the bunker:// link from your signer instead."
    )]
    PrivateKeyRejected,
    /// The input was not a `bunker://` URI.
    #[error(
        "That is not a bunker:// link. Copy the connection link from your signer and paste it here."
    )]
    NotABunkerUri,
    /// The signer did not answer in time.
    #[error("Your signer did not answer in time. Check it is online and try again.")]
    Timeout,
    /// The signer refused.
    #[error("Your signer refused the connection: {0}")]
    Rejected(String),
    /// The saved session belongs to a different key than the signer reports.
    #[error("Your signer now reports a different account. Sign in again.")]
    AccountChanged,
    /// Any other signer or relay failure.
    #[error("Could not connect to your signer: {0}")]
    Signer(String),
    /// The keyring could not be used.
    #[error("Could not use the system keyring: {0}")]
    Keyring(String),
    /// The saved session could not be read.
    #[error("The saved sign-in is unreadable: {0}")]
    CorruptSession(String),
    /// There is no saved session to reconnect with.
    #[error("There is no saved sign-in. Sign in again.")]
    NoSession,
}

impl SignInError {
    /// True if the saved session can never work again and should be deleted, as
    /// opposed to a signer that is only offline for now.
    #[must_use]
    pub fn ends_session(&self) -> bool {
        matches!(
            self,
            Self::AccountChanged | Self::CorruptSession(_) | Self::NoSession
        )
    }
}

impl From<nostr_connect::error::Error> for SignInError {
    fn from(error: nostr_connect::error::Error) -> Self {
        match error.kind() {
            ErrorKind::Timeout => Self::Timeout,
            ErrorKind::Rejected => Self::Rejected(error.to_string()),
            _ => Self::Signer(error.to_string()),
        }
    }
}

/// True if `input` looks like a private key in any form Nostr uses: `nsec`,
/// `ncryptsec` (NIP-49) or 64 hex characters.
#[must_use]
pub fn looks_like_private_key(input: &str) -> bool {
    let input = input.trim();
    let input = input.strip_prefix("nostr:").unwrap_or(input);
    let lower = input.to_ascii_lowercase();
    lower.starts_with("nsec1")
        || lower.starts_with("ncryptsec1")
        || (input.len() == 64 && input.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Parses a pasted `bunker://` URI, refusing private keys first.
///
/// # Errors
///
/// [`SignInError::PrivateKeyRejected`] for a private key, [`SignInError::NotABunkerUri`]
/// for anything else that is not a `bunker://` URI.
pub fn parse_bunker_uri(input: &str) -> Result<NostrConnectUri, SignInError> {
    if looks_like_private_key(input) {
        return Err(SignInError::PrivateKeyRejected);
    }
    match NostrConnectUri::parse(input.trim()) {
        Ok(uri) if uri.is_bunker() => Ok(uri),
        _ => Err(SignInError::NotABunkerUri),
    }
}

/// What [`RemoteSigner::check`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// The signer replied, even if only to refuse.
    Answered,
    /// It did not reply in time. A signer may ignore this kind of request, so this alone does
    /// not mean that it is offline.
    Silent {
        /// Whether Nodyn is still connected to any of the signer's relays.
        relay_connected: bool,
    },
}

/// A connected remote signer.
#[derive(Clone)]
pub struct RemoteSigner {
    // Boxed behind an `Arc`: `NostrConnect` is large and the UI moves this around in
    // messages.
    inner: Arc<NostrConnect>,
    public_key: PublicKey,
}

impl RemoteSigner {
    /// The signed-in user.
    #[cfg(feature = "reader")]
    #[must_use]
    pub fn user(&self) -> crate::profile::PersonKey {
        crate::profile::PersonKey::from_nostr(self.public_key)
    }

    /// Asks the signer for a sign of life (NIP-46 `ping`), on its own relays.
    ///
    /// [`NostrConnect`] cannot tell: it remembers the public key instead of asking again, and
    /// its relays stay connected when the signer goes away.
    pub async fn check(&self) -> Check {
        self.check_within(CHECK_TIMEOUT).await
    }

    async fn check_within(&self, limit: Duration) -> Check {
        if timeout(limit, self.ping()).await == Ok(true) {
            return Check::Answered;
        }
        let relays = self.inner.status().await;
        Check::Silent {
            relay_connected: relays.values().any(|r| *r == RelayStatus::Connected),
        }
    }

    /// Sends one `ping` to every relay the signer uses, on connections of its own that close
    /// when this ends or is dropped. True once the signer replies, false if no relay is left to
    /// hear from.
    async fn ping(&self) -> bool {
        let Ok(NostrConnectUri::Bunker {
            remote_signer_public_key: signer,
            relays,
            ..
        }) = self.inner.bunker_uri().await
        else {
            return false;
        };
        let keys = self.inner.local_keys();
        let message = NostrConnectMessage::request(&SignerRequest::Ping);
        let id = message.id().to_owned();
        let Ok(ping) = NostrConnectEventBuilder::new(signer, message).finalize(keys) else {
            return false;
        };

        let client = Client::default();
        // One task each, so a relay that is down does not hold up the others. The same event
        // goes to all of them, so the signer sees one request.
        let mut waiting = JoinSet::new();
        for url in relays {
            if let Some(relay) = connection(&client, &url).await {
                let (keys, ping, id) = (keys.clone(), ping.clone(), id.clone());
                waiting.spawn(async move {
                    ping_on(&relay, &ping, |event| is_reply(event, &keys, signer, &id)).await
                });
            }
        }
        while let Some(answered) = waiting.join_next().await {
            if matches!(answered, Ok(Some(()))) {
                return true;
            }
        }
        false
    }

    /// Closes the connection to the signer's relays.
    pub async fn shutdown(self) {
        // Clones share one relay pool, so shutting down a clone closes it.
        NostrConnect::clone(&self.inner).shutdown().await;
    }
}

/// A connection used once, so it is not opened again if it drops.
async fn connection(client: &Client, url: &RelayUrl) -> Option<Relay> {
    let options = RelayOptions::new().reconnect(false);
    client.add_relay(url).opts(options).await.ok()?;
    client.relay(url).await.ok()?
}

/// Sends `ping` to one relay and waits for a reply. `None` if the relay fails first.
async fn ping_on(relay: &Relay, ping: &Event, is_reply: impl Fn(&Event) -> bool) -> Option<()> {
    let mut notifications = relay.notifications();
    relay.try_connect().await.ok()?;
    // Before asking, so the reply is not missed.
    let replies = Filter::new()
        .pubkey(ping.pubkey)
        .kind(Kind::NostrConnect)
        .limit(0);
    relay.subscribe(replies).await.ok()?;
    relay.send_event(ping).await.ok()?;
    while let Some(notification) = notifications.next().await {
        match notification {
            RelayNotification::Event { event, .. } if is_reply(&event) => return Some(()),
            RelayNotification::RelayStatus {
                status: RelayStatus::Disconnected | RelayStatus::Terminated,
            } => return None,
            _ => {}
        }
    }
    None
}

/// Whether `event` is the signer's reply to the request with this ID. Anyone can send events to
/// Nodyn's key, so the sender counts.
fn is_reply(event: &Event, keys: &Keys, signer: PublicKey, id: &str) -> bool {
    event.pubkey == signer
        && nip44::decrypt(keys.secret_key(), &signer, &event.content)
            .ok()
            .and_then(|text| NostrConnectMessage::from_json(text).ok())
            .is_some_and(|message| message.is_response() && message.id() == id)
}

impl fmt::Debug for RemoteSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteSigner")
            .field("public_key", &self.public_key.to_hex())
            .finish_non_exhaustive()
    }
}

/// The result of a successful sign-in.
#[derive(Debug, Clone)]
pub struct SignedIn {
    /// The live signer.
    pub signer: RemoteSigner,
    /// What to save in the keyring for next time.
    pub session: Session,
}

/// Connects with a pasted `bunker://` URI.
///
/// # Errors
///
/// See [`SignInError`].
pub async fn connect_bunker(
    uri: NostrConnectUri,
    on_auth_url: AuthUrlCallback,
) -> Result<SignedIn, SignInError> {
    connect(uri, Keys::generate(), on_auth_url).await
}

/// A `nostrconnect://` request waiting for a signer to scan it.
pub struct NostrConnectRequest {
    keys: Keys,
    uri: NostrConnectUri,
}

impl NostrConnectRequest {
    /// Creates a request with a fresh client keypair and secret, for a signer to answer on
    /// the relays the user chose.
    #[must_use]
    pub fn new(relays: &SignInRelays) -> Self {
        let keys = Keys::generate();
        let uri = NostrConnectUri::client(keys.public_key(), relays.urls().to_vec(), crate::NAME);
        Self { keys, uri }
    }

    /// The `nostrconnect://` URI to show as a QR code or copy.
    ///
    /// Built here because `nostr-connect` 0.45.4 still writes the older form, with the app
    /// name as unescaped JSON in `metadata` and no way to request permissions. NIP-46 now
    /// has a query parameter for each.
    ///
    /// # Panics
    ///
    /// Never in practice: a hex public key is a valid URI host.
    #[must_use]
    pub fn uri(&self) -> String {
        let mut uri = Url::parse(&format!("nostrconnect://{}", self.keys.public_key()))
            .expect("a hex public key is a valid host");
        {
            let mut query = uri.query_pairs_mut();
            for relay in self.uri.relays() {
                query.append_pair("relay", relay.as_str_without_trailing_slash());
            }
            if let Some(secret) = self.uri.secret() {
                query.append_pair("secret", secret);
            }
            query
                .append_pair("perms", REQUESTED_PERMISSIONS)
                .append_pair("name", crate::NAME)
                .append_pair("url", APP_URL);
        }
        uri.into()
    }

    /// Waits for a signer to connect, up to [`SIGNER_TIMEOUT`].
    ///
    /// # Errors
    ///
    /// See [`SignInError`].
    pub async fn connect(self, on_auth_url: AuthUrlCallback) -> Result<SignedIn, SignInError> {
        connect(self.uri, self.keys, on_auth_url).await
    }
}

// The URI carries the connection secret, so keep it out of logs.
impl fmt::Debug for NostrConnectRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("NostrConnectRequest(<redacted>)")
    }
}

/// Reconnects from a saved session and checks the signer still reports the same user.
///
/// # Errors
///
/// See [`SignInError`]. A [`SignInError::Timeout`] or [`SignInError::Signer`] usually
/// means the signer is offline: keep the session and show the app read-only.
pub async fn restore(
    session: &Session,
    on_auth_url: AuthUrlCallback,
) -> Result<RemoteSigner, SignInError> {
    let uri = NostrConnectUri::parse(&session.bunker_uri)
        .map_err(|e| SignInError::CorruptSession(e.to_string()))?;
    let keys = Keys::parse(&session.client_secret_key)
        .map_err(|e| SignInError::CorruptSession(e.to_string()))?;
    let signed_in = connect(uri, keys, on_auth_url).await?;
    if signed_in.session.user_public_key != session.user_public_key {
        signed_in.signer.shutdown().await;
        return Err(SignInError::AccountChanged);
    }
    Ok(signed_in.signer)
}

async fn connect(
    uri: NostrConnectUri,
    keys: Keys,
    on_auth_url: AuthUrlCallback,
) -> Result<SignedIn, SignInError> {
    let mut inner = NostrConnect::new(uri, keys.clone(), SIGNER_TIMEOUT, None)?;
    inner.auth_url_handler(AuthUrl(on_auth_url));

    // The first request runs the NIP-46 handshake.
    let public_key = inner.get_public_key_async().await?;
    let bunker_uri = inner.bunker_uri().await?;

    let session = Session {
        client_secret_key: keys.secret_key().to_secret_hex(),
        bunker_uri: bunker_uri.to_string(),
        user_public_key: public_key.to_hex(),
    };
    Ok(SignedIn {
        signer: RemoteSigner {
            inner: Arc::new(inner),
            public_key,
        },
        session,
    })
}

struct AuthUrl(AuthUrlCallback);

impl fmt::Debug for AuthUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AuthUrl")
    }
}

impl AuthUrlHandler for AuthUrl {
    fn on_auth_url(
        &self,
        auth_url: Url,
    ) -> Pin<Box<dyn Future<Output = Result<(), nostr_connect::error::Error>> + Send + '_>> {
        Box::pin(async move {
            // Only open web pages. A signer must not make Nodyn open file:// or
            // other local handlers.
            if auth_url.scheme() != "https" {
                return Err(nostr_connect::error::Error::other(
                    "auth_url must use https",
                ));
            }
            (self.0)(auth_url.to_string());
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use nostr::nips::nip46::{NostrConnectResponse, ResponseResult};
    use nostr_connect::prelude::{
        NostrConnectKeys, NostrConnectRemoteSigner, NostrConnectSignerActions,
    };
    use nostr_sdk::local_relay::LocalRelay;
    use tokio::task::JoinHandle;

    use super::*;

    /// Approves everything except, if `refuses`, a `ping`.
    struct Approve {
        refuses: bool,
    }

    impl NostrConnectSignerActions for Approve {
        fn approve(&self, _: &PublicKey, request: &SignerRequest) -> bool {
            !(self.refuses && matches!(request, SignerRequest::Ping))
        }
    }

    const SOON: Duration = Duration::from_secs(2);

    /// A signer that is running on `relays`, and Nodyn's connection to it.
    async fn connected(relays: Vec<RelayUrl>, refuses: bool) -> (JoinHandle<()>, RemoteSigner) {
        let keys = NostrConnectKeys::new(Keys::generate(), Keys::generate());
        let signer = NostrConnectRemoteSigner::new(keys, relays, None, None).unwrap();
        let uri = signer.bunker_uri();
        let running = tokio::spawn(async move {
            let _ = signer.serve(Approve { refuses }).await;
        });
        // It has no way to say that it is listening.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let signed_in = connect_bunker(uri, Arc::new(|_| {})).await.unwrap();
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
            let (running, signer) = connected(vec![url], refuses).await;
            assert_eq!(signer.check_within(SOON).await, Check::Answered);
            // Again, on a new connection.
            assert_eq!(signer.check_within(SOON).await, Check::Answered);

            running.abort();
            let _ = running.await;
            let silent = |relay_connected| Check::Silent { relay_connected };
            assert_eq!(signer.check_within(SOON).await, silent(true));

            relay.shutdown();
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(signer.check_within(SOON).await, silent(false));
        }
    }

    #[tokio::test]
    async fn one_relay_that_is_down_does_not_matter() {
        let (_relay, url) = relay().await;
        let down = RelayUrl::parse("ws://127.0.0.1:1").unwrap();
        let (_running, signer) = connected(vec![down, url], false).await;
        // The full time: this signer first waits a few seconds for the relay that is down.
        assert_eq!(signer.check().await, Check::Answered);
    }

    #[test]
    fn only_the_signers_reply_to_this_request_counts() {
        let (nodyn, signer, other) = (Keys::generate(), Keys::generate(), Keys::generate());
        let reply = |from: &Keys, id: &str| {
            let pong = NostrConnectResponse::with_result(ResponseResult::Pong);
            let message = NostrConnectMessage::response(id, pong);
            NostrConnectEventBuilder::new(nodyn.public_key(), message)
                .finalize(from)
                .unwrap()
        };
        let counts = |event: &Event| is_reply(event, &nodyn, signer.public_key(), "1");
        assert!(counts(&reply(&signer, "1")));
        assert!(!counts(&reply(&signer, "2")));
        assert!(!counts(&reply(&other, "1")));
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
}
