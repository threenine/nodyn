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

use nostr::prelude::{Keys, PublicKey, RelayUrl, ToBech32, Url};
use nostr_connect::prelude::{
    AsyncGetPublicKey, AuthUrlHandler, ErrorKind, NostrConnect, NostrConnectUri,
};

use crate::session::Session;

/// How long to wait for the signer. Long enough to approve on a phone.
pub const SIGNER_TIMEOUT: Duration = Duration::from_mins(2);

/// Relays offered in a `nostrconnect://` URI, where the signer answers.
pub const NOSTR_CONNECT_RELAYS: [&str; 2] =
    ["wss://relay.threenine.services", "wss://relay.nsec.app"];

/// Permissions asked for in a `nostrconnect://` URI, as `method[:params]`. Nodyn only
/// reads, so knowing who the user is is enough. Add `sign_event:<kind>` here when Nodyn
/// starts publishing that kind, and nothing wider.
pub const NOSTR_CONNECT_PERMS: [&str; 1] = ["get_public_key"];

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

    /// True if the signer answered and said no, as opposed to not answering at all.
    /// The user may have revoked Nodyn there, so waiting for the signer will not help.
    #[must_use]
    pub fn is_refusal(&self) -> bool {
        matches!(self, Self::Rejected(_))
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

/// A connected remote signer.
#[derive(Clone)]
pub struct RemoteSigner {
    // Boxed behind an `Arc`: `NostrConnect` is large and the UI moves this around in
    // messages.
    inner: Arc<NostrConnect>,
    public_key: PublicKey,
}

impl RemoteSigner {
    /// The signed-in user's `npub`.
    #[must_use]
    pub fn npub(&self) -> String {
        self.public_key
            .to_bech32()
            .unwrap_or_else(|_| self.public_key.to_hex())
    }

    /// Closes the connection to the signer's relays.
    pub async fn shutdown(self) {
        // Clones share one relay pool, so shutting down a clone closes it.
        NostrConnect::clone(&self.inner).shutdown().await;
    }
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
    /// Creates a request with a fresh client keypair and secret.
    ///
    /// # Panics
    ///
    /// Never in practice: the built-in relay URLs are valid.
    #[must_use]
    pub fn new() -> Self {
        let keys = Keys::generate();
        let relays = NOSTR_CONNECT_RELAYS
            .iter()
            .map(|r| RelayUrl::parse(r).expect("built-in relay URL is valid"));
        let uri = NostrConnectUri::client(keys.public_key(), relays, crate::NAME);
        Self { keys, uri }
    }

    /// The `nostrconnect://` URI to show as a QR code or copy.
    ///
    /// Built here rather than with the library's `Display`, which still writes the older
    /// `metadata={…}` form, unencoded and without permissions. NIP-46 now uses separate
    /// `name`, `url` and `perms` parameters. The library's own URI is still what
    /// [`Self::connect`] uses: both carry the same key, relays and secret.
    ///
    /// # Panics
    ///
    /// Never in practice: a hex public key is a valid host.
    #[must_use]
    pub fn uri(&self) -> String {
        let base = format!("nostrconnect://{}", self.keys.public_key().to_hex());
        let mut uri = Url::parse(&base).expect("a hex public key is a valid host");
        {
            let mut query = uri.query_pairs_mut();
            for relay in self.uri.relays() {
                query.append_pair("relay", relay.as_str_without_trailing_slash());
            }
            if let Some(secret) = self.uri.secret() {
                query.append_pair("secret", secret);
            }
            query
                .append_pair("perms", &NOSTR_CONNECT_PERMS.join(","))
                .append_pair("name", crate::NAME)
                .append_pair("url", env!("CARGO_PKG_REPOSITORY"));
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

impl Default for NostrConnectRequest {
    fn default() -> Self {
        Self::new()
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
/// means the signer is offline: keep the session and show the app read-only. A
/// [`SignInError::Rejected`] means it answered and refused: see
/// [`SignInError::is_refusal`].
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
    use super::*;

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
        let request = NostrConnectRequest::new();
        assert_eq!(
            parse_bunker_uri(&request.uri()),
            Err(SignInError::NotABunkerUri)
        );
    }

    /// The decoded query parameters of a URI, in order.
    fn params(uri: &str) -> Vec<(String, String)> {
        Url::parse(uri)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    #[test]
    fn nostr_connect_uri_uses_separate_parameters() {
        let request = NostrConnectRequest::new();
        let uri = request.uri();
        let client_key = request.keys.public_key().to_hex();
        assert!(
            uri.starts_with(&format!("nostrconnect://{client_key}?")),
            "{uri}"
        );

        // The secret must be the one the library waits for, or no signer can connect.
        let secret = request.uri.secret().unwrap();
        assert!(!secret.is_empty());
        let expected = [
            ("relay", NOSTR_CONNECT_RELAYS[0]),
            ("relay", NOSTR_CONNECT_RELAYS[1]),
            ("secret", secret),
            ("perms", "get_public_key"),
            ("name", "Nodyn"),
            ("url", "https://github.com/threenine/nodyn"),
        ]
        .map(|(key, value)| (key.to_string(), value.to_string()));
        assert_eq!(params(&uri), expected);
    }

    #[test]
    fn nostr_connect_uri_encodes_values() {
        let uri = NostrConnectRequest::new().uri();
        assert!(
            uri.contains("relay=wss%3A%2F%2Frelay.threenine.services&"),
            "{uri}"
        );
        assert!(
            uri.contains("url=https%3A%2F%2Fgithub.com%2Fthreenine%2Fnodyn"),
            "{uri}"
        );
        assert!(!uri.contains(['{', '}', '"', ' ']), "{uri}");
    }

    #[test]
    fn each_nostr_connect_request_is_unique() {
        let (a, b) = (NostrConnectRequest::new(), NostrConnectRequest::new());
        assert_ne!(a.keys.public_key(), b.keys.public_key());
        assert_ne!(a.uri.secret(), b.uri.secret());
    }

    #[test]
    fn debug_hides_connect_secret() {
        let request = NostrConnectRequest::new();
        let secret = request.uri.secret().unwrap();
        assert!(!format!("{request:?}").contains(secret));
    }

    #[test]
    fn a_refusal_is_not_an_offline_signer() {
        let refused = SignInError::from(nostr_connect::error::Error::new(
            ErrorKind::Rejected,
            "unauthorized",
        ));
        assert!(refused.is_refusal());
        // Kept until the user chooses to sign in again.
        assert!(!refused.ends_session());

        let timeout =
            SignInError::from(nostr_connect::error::Error::new(ErrorKind::Timeout, "slow"));
        assert_eq!(timeout, SignInError::Timeout);
        assert!(!timeout.is_refusal());
        assert!(!SignInError::Signer("relay down".into()).is_refusal());
    }

    #[test]
    fn only_permanent_failures_end_the_session() {
        assert!(SignInError::AccountChanged.ends_session());
        assert!(SignInError::NoSession.ends_session());
        assert!(SignInError::CorruptSession("x".into()).ends_session());
        assert!(!SignInError::Timeout.ends_session());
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
