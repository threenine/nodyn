//! Signing in with a NIP-46 remote signer.
//!
//! Two ways to connect, as NIP-46 defines them:
//!
//! - The user pastes a `bunker://` URI from their signer ([`connect_bunker`]).
//! - Nodyn shows a `nostrconnect://` URI, usually as a QR code, and the signer
//!   connects to it ([`NostrConnectRequest`]).
//!
//! Both end with a [`SignedIn`]: a live [`RemoteSigner`] and a [`Session`] to save.
//! [`restore`] reconnects from a saved session on the next start. After either,
//! [`RemoteSigner::follow_relays`] moves to the relays the signer wants to be reached on.
//!
//! Some signers are on a phone that one of their relays can wake, which notifies the user. So
//! each request says whether the user asked for it ([`Reach`]).
//!
//! Anything that looks like a private key is refused before it is parsed, so it never
//! becomes a key in memory.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use nostr::prelude::{Host, Keys, PublicKey, RelayUrl, Url};
use nostr_connect::prelude::{
    AsyncGetPublicKey, AuthUrlHandler, ErrorKind, NostrConnect, NostrConnectUri,
};
use nostr_sdk::relay::RelayStatus;
use tokio::time::timeout;

use crate::session::Session;
use crate::sign_in_relays::SignInRelays;

use request::ask;

mod request;
#[cfg(test)]
mod tests;

/// How long to wait for the signer. Long enough to approve on a phone.
pub const SIGNER_TIMEOUT: Duration = Duration::from_mins(2);

/// Relays that notify the user's phone of a request that its signer does not answer. NIP-46 has no
/// way to ask a relay. These are not defaults: one is used only if the signer names it.
///
/// Diogel's does it for Symudol, which always names another relay too.
const WAKE_A_PHONE: [&str; 1] = ["relay.diogel.io"];

/// What the tests change, because their relays are on this computer.
#[derive(Debug, Clone, Copy)]
struct Rules {
    /// How long a signer has to answer a request that nobody has to approve.
    answer: Duration,
    /// How long it has to say which relays to use. Many signers ignore the question.
    name_relays: Duration,
    /// How long it has to answer on relays it has named.
    change_relays: Duration,
    /// The address of a relay the signer named, if Nodyn may use it.
    usable: fn(&str) -> Option<RelayUrl>,
    /// Whether the relay notifies the user's phone.
    wakes_a_phone: fn(&RelayUrl) -> bool,
}

const RULES: Rules = Rules {
    answer: Duration::from_secs(15),
    name_relays: Duration::from_secs(10),
    change_relays: Duration::from_secs(15),
    usable: request::usable,
    wakes_a_phone,
};

fn wakes_a_phone(relay: &RelayUrl) -> bool {
    matches!(relay.host(), Some(Host::Domain(host)) if WAKE_A_PHONE.contains(&host))
}

/// Which of the signer's relays to use for a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// Leave out those that notify the user's phone. For what Nodyn does by itself. A signer
    /// that is open listens on the others too.
    Quietly,
    /// Use them all. Only for what the user asked for.
    Everywhere,
}

impl Reach {
    /// All of them if each one notifies the phone: see [`RemoteSigner::can_check_quietly`].
    fn of(self, relays: &[RelayUrl], rules: Rules) -> Vec<RelayUrl> {
        let quiet = relays.iter().filter(|relay| !(rules.wakes_a_phone)(relay));
        let quiet: Vec<_> = quiet.cloned().collect();
        if self == Self::Everywhere || quiet.is_empty() {
            relays.to_vec()
        } else {
            quiet
        }
    }
}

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

/// What [`RemoteSigner::follow_relays`] did.
#[derive(Debug, Clone)]
pub enum Followed {
    /// The signer wants other relays, and answers on them. Save the session, use this signer and
    /// shut down the earlier one.
    Moved(Box<SignedIn>),
    /// Carry on with the same signer. This is whether it answered.
    Stayed(Check),
}

/// A connected remote signer.
#[derive(Clone)]
pub struct RemoteSigner {
    // Boxed behind an `Arc`: `NostrConnect` is large and the UI moves this around in
    // messages.
    inner: Arc<NostrConnect>,
    public_key: PublicKey,
    /// The signer's own key, which is not always the user's.
    signer: PublicKey,
    relays: Vec<RelayUrl>,
    session: Arc<Session>,
    rules: Rules,
}

impl RemoteSigner {
    /// The signed-in user.
    #[cfg(feature = "reader")]
    #[must_use]
    pub fn user(&self) -> crate::profile::PersonKey {
        crate::profile::PersonKey::from_nostr(self.public_key)
    }

    /// Whether [`check`](Self::check) can be quiet. If not, every relay notifies the user's phone,
    /// so do not check unless they ask.
    #[must_use]
    pub fn can_check_quietly(&self) -> bool {
        !self.relays.iter().all(self.rules.wakes_a_phone)
    }

    /// Asks the signer for a sign of life (NIP-46 `ping`), on its own relays.
    ///
    /// [`NostrConnect`] cannot tell: it remembers the public key instead of asking again, and
    /// its relays stay connected when the signer goes away.
    pub async fn check(&self, reach: Reach) -> Check {
        let wakes = self.relays.iter().any(self.rules.wakes_a_phone);
        let limit = if reach == Reach::Everywhere && wakes {
            // The user has to see the notification and open their signer.
            SIGNER_TIMEOUT
        } else {
            self.rules.answer
        };
        if self.ask("ping", reach, limit).await.is_some() {
            return Check::Answered;
        }
        let relays = self.inner.status().await;
        Check::Silent {
            relay_connected: relays.values().any(|r| *r == RelayStatus::Connected),
        }
    }

    async fn ask(&self, method: &str, reach: Reach, limit: Duration) -> Option<request::Reply> {
        let relays = reach.of(&self.relays, self.rules);
        let answer = ask(self.inner.local_keys(), self.signer, &relays, method);
        timeout(limit, answer).await.ok().flatten()
    }

    /// Asks the signer which relays to use (NIP-46 `switch_relays`), and moves to them if it
    /// answers there as the same user. Call this after connecting, in place of a first
    /// [`check`](Self::check).
    pub async fn follow_relays(&self) -> Followed {
        let limit = self.rules.name_relays;
        let Some(reply) = self.ask("switch_relays", Reach::Quietly, limit).await else {
            // It may ignore only this request.
            return Followed::Stayed(self.check(Reach::Quietly).await);
        };
        let relays = reply.relays(self.rules.usable);
        let is_same =
            relays.len() == self.relays.len() && relays.iter().all(|r| self.relays.contains(r));
        if relays.is_empty() || is_same {
            return Followed::Stayed(Check::Answered);
        }
        match self.connect_on(relays).await {
            Some(signed_in) => Followed::Moved(Box::new(signed_in)),
            None => Followed::Stayed(Check::Answered),
        }
    }

    /// Connects to the same signer on other relays. `None` if it does not answer there, or not as
    /// the same user.
    async fn connect_on(&self, relays: Vec<RelayUrl>) -> Option<SignedIn> {
        let uri = NostrConnectUri::Bunker {
            remote_signer_public_key: self.signer,
            relays,
            secret: None,
        };
        // The user asked for nothing, so open no page.
        let no_page: AuthUrlCallback = Arc::new(|_| {});
        let keys = self.inner.local_keys().clone();
        let limit = self.rules.change_relays;
        let mut moved = connect_within(uri, keys, no_page, limit, self.rules)
            .await
            .ok()?;
        if moved.signer.public_key != self.public_key {
            moved.signer.shutdown().await;
            return None;
        }
        // Still where the user's relay list is looked for.
        moved.session.sign_in_relays = self.session.sign_in_relays();
        moved.signer.session = Arc::new(moved.session.clone());
        Some(moved)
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
    connect(uri, Keys::generate(), on_auth_url, RULES).await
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
        connect(self.uri, self.keys, on_auth_url, RULES).await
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
/// With [`Reach::Quietly`], a signer on a phone that one of its relays can wake is first looked for
/// on the others. If it is asleep this fails with [`SignInError::Timeout`], and the phone is left
/// alone.
///
/// # Errors
///
/// See [`SignInError`]. A [`SignInError::Timeout`] or [`SignInError::Signer`] usually
/// means the signer is offline: keep the session and show the app read-only.
pub async fn restore(
    session: &Session,
    reach: Reach,
    on_auth_url: AuthUrlCallback,
) -> Result<RemoteSigner, SignInError> {
    restore_with(session, reach, on_auth_url, RULES).await
}

async fn restore_with(
    session: &Session,
    reach: Reach,
    on_auth_url: AuthUrlCallback,
    rules: Rules,
) -> Result<RemoteSigner, SignInError> {
    let uri = NostrConnectUri::parse(&session.bunker_uri)
        .map_err(|e| SignInError::CorruptSession(e.to_string()))?;
    let keys = Keys::parse(&session.client_secret_key)
        .map_err(|e| SignInError::CorruptSession(e.to_string()))?;
    if let Some(signer) = uri.remote_signer_public_key() {
        let quiet = reach.of(uri.relays(), rules);
        if quiet.len() < uri.relays().len() {
            timeout(rules.answer, ask(&keys, *signer, &quiet, "ping"))
                .await
                .ok()
                .flatten()
                .ok_or(SignInError::Timeout)?;
        }
    }
    let mut signer = connect(uri, keys, on_auth_url, rules).await?.signer;
    if signer.session.user_public_key != session.user_public_key {
        signer.shutdown().await;
        return Err(SignInError::AccountChanged);
    }
    // It may say where to look for the user's relay list, which the link does not.
    signer.session = Arc::new(session.clone());
    Ok(signer)
}

async fn connect(
    uri: NostrConnectUri,
    keys: Keys,
    on_auth_url: AuthUrlCallback,
    rules: Rules,
) -> Result<SignedIn, SignInError> {
    // `NostrConnect` has a time limit for each request.
    connect_within(uri, keys, on_auth_url, Duration::MAX, rules).await
}

/// Closes the connection if this fails or takes longer than `limit`.
async fn connect_within(
    uri: NostrConnectUri,
    keys: Keys,
    on_auth_url: AuthUrlCallback,
    limit: Duration,
    rules: Rules,
) -> Result<SignedIn, SignInError> {
    let relays = uri.relays().to_vec();
    let mut inner = NostrConnect::new(uri, keys.clone(), SIGNER_TIMEOUT, None)?;
    inner.auth_url_handler(AuthUrl(on_auth_url));

    let handshake = async {
        // The first request runs the NIP-46 handshake.
        let public_key = inner.get_public_key_async().await?;
        Ok::<_, SignInError>((public_key, inner.bunker_uri().await?))
    };
    let result = timeout(limit, handshake).await;
    let (public_key, bunker_uri) = match result.unwrap_or(Err(SignInError::Timeout)) {
        Ok(answers) => answers,
        Err(error) => {
            inner.shutdown().await;
            return Err(error);
        }
    };
    let Some(signer) = bunker_uri.remote_signer_public_key().copied() else {
        // Not reachable: `NostrConnect::bunker_uri` always has one.
        return Err(SignInError::NotABunkerUri);
    };

    let session = Session {
        client_secret_key: keys.secret_key().to_secret_hex(),
        bunker_uri: bunker_uri.to_string(),
        user_public_key: public_key.to_hex(),
        sign_in_relays: Some(relays.iter().map(ToString::to_string).collect()),
    };
    Ok(SignedIn {
        signer: RemoteSigner {
            inner: Arc::new(inner),
            public_key,
            signer,
            relays,
            session: Arc::new(session.clone()),
            rules,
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
