//! Following a signer to other relays, and leaving a phone asleep.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::StreamExt;
use nostr::nips::nip44::{self, Version};
use nostr::prelude::{EventBuilder, Filter, FinalizeEvent, Kind, Tag};
use nostr_sdk::client::{Client, ClientNotification};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

use super::*;

/// These relays are on this computer, and one with this path wakes a phone.
const TEST: Rules = Rules {
    usable: |address| {
        let is_local = address.starts_with("ws://127.0.0.1:");
        is_local.then(|| RelayUrl::parse(address).ok()).flatten()
    },
    wakes_a_phone: |relay| relay.as_str().contains("/wakes"),
    ..SOON
};

/// A relay that counts who connects.
struct Relay {
    url: RelayUrl,
    /// How many have connected.
    all: Arc<AtomicUsize>,
    /// How many still are.
    open: Arc<AtomicUsize>,
    _running: JoinSet<()>,
}

impl Relay {
    async fn start(path: &str) -> Self {
        let (relay, inner) = relay().await;
        let inner = inner.as_str().trim_start_matches("ws://").to_owned();
        let inner = inner.trim_end_matches('/').to_owned();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (all, open) = (Arc::<AtomicUsize>::default(), Arc::<AtomicUsize>::default());
        let (counted, still_open) = (all.clone(), open.clone());
        let mut running = JoinSet::new();
        running.spawn(async move {
            let _relay = relay;
            let mut connections = JoinSet::new();
            while let Ok((mut near, _)) = listener.accept().await {
                counted.fetch_add(1, Ordering::SeqCst);
                let (inner, open) = (inner.clone(), still_open.clone());
                connections.spawn(async move {
                    open.fetch_add(1, Ordering::SeqCst);
                    let mut far = TcpStream::connect(inner).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut near, &mut far).await;
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        Self {
            url: RelayUrl::parse(&format!("ws://{address}{path}")).unwrap(),
            all,
            open,
            _running: running,
        }
    }

    fn all(&self) -> usize {
        self.all.load(Ordering::SeqCst)
    }

    async fn is_left_with(&self, open: usize) -> bool {
        for _ in 0..40 {
            if self.open.load(Ordering::SeqCst) == open {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }
}

/// What the signer replies to `switch_relays`.
#[derive(Clone)]
enum Says {
    Nothing,
    Result(Value),
    Error,
}

impl Says {
    fn relays(relays: &[&RelayUrl]) -> Self {
        Self::Result(json!(json!(relays).to_string()))
    }
}

/// A signer, because the library's cannot answer `switch_relays`. It stops when dropped.
struct Signer {
    keys: Keys,
    user: Keys,
    asked: Arc<Mutex<Vec<String>>>,
    _running: JoinSet<()>,
}

impl Signer {
    async fn start(relays: &[&RelayUrl], says: Says) -> Self {
        Self::start_as(Keys::generate(), Keys::generate(), relays, says, None).await
    }

    /// `code` is who showed a QR code, and its secret.
    async fn start_as(
        keys: Keys,
        user: Keys,
        relays: &[&RelayUrl],
        says: Says,
        code: Option<(PublicKey, String)>,
    ) -> Self {
        let client = Client::default();
        for relay in relays {
            client.add_relay(*relay).await.unwrap();
        }
        client.connect().await;
        let requests = Filter::new()
            .pubkey(keys.public_key())
            .kind(Kind::NostrConnect)
            .limit(0);
        let mut events = client.notifications();
        client.subscribe(requests).await.unwrap();
        let asked = Arc::<Mutex<Vec<String>>>::default();
        let (signer, me, heard) = (keys.clone(), user.public_key(), asked.clone());
        let mut running = JoinSet::new();
        running.spawn(async move {
            let send = async |to: PublicKey, message: Value| {
                let text = message.to_string();
                let text = nip44::encrypt(signer.secret_key(), &to, text, Version::default());
                let event = EventBuilder::new(Kind::NostrConnect, text.unwrap())
                    .tag(Tag::public_key(to))
                    .finalize(&signer)
                    .unwrap();
                let _ = client.send_event(&event).await;
            };
            if let Some((nodyn, secret)) = code {
                send(nodyn, json!({ "id": "code", "result": secret })).await;
            }
            while let Some(event) = events.next().await {
                let ClientNotification::Event { event, .. } = event else {
                    continue;
                };
                let text = nip44::decrypt(signer.secret_key(), &event.pubkey, &event.content);
                let request: Value = serde_json::from_str(&text.unwrap()).unwrap();
                let method = request["method"].as_str().unwrap();
                heard.lock().unwrap().push(method.to_owned());
                let (result, error) = match (method, &says) {
                    ("connect", _) => (json!("ack"), Value::Null),
                    ("get_public_key", _) => (json!(me.to_hex()), Value::Null),
                    ("ping", _) => (json!("pong"), Value::Null),
                    ("switch_relays", Says::Result(result)) => (result.clone(), Value::Null),
                    ("switch_relays", Says::Error) => (Value::Null, json!("unsupported method")),
                    _ => continue,
                };
                let reply = json!({ "id": request["id"], "result": result, "error": error });
                send(event.pubkey, reply).await;
            }
        });
        // Until the relays know what it listens for.
        tokio::time::sleep(Duration::from_millis(200)).await;
        Self {
            keys,
            user,
            asked,
            _running: running,
        }
    }

    /// Signs in to it with its `bunker://` link.
    async fn sign_in(&self, relays: &[&RelayUrl]) -> SignedIn {
        let uri = NostrConnectUri::Bunker {
            remote_signer_public_key: self.keys.public_key(),
            relays: relays.iter().copied().cloned().collect(),
            secret: None,
        };
        connect(uri, Keys::generate(), nothing(), TEST)
            .await
            .unwrap()
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

fn nothing() -> AuthUrlCallback {
    Arc::new(|_| panic!("no page should open"))
}

fn relays_in(session: &Session) -> Vec<String> {
    let uri = NostrConnectUri::parse(&session.bunker_uri).unwrap();
    uri.relays().iter().map(ToString::to_string).collect()
}

fn names(relays: &[&RelayUrl]) -> Vec<String> {
    relays.iter().map(ToString::to_string).collect()
}

/// Asks for the relays, and expects to stay on the same ones, still connected.
async fn stays(signed_in: &SignedIn, expected: Check) {
    match signed_in.signer.follow_relays().await {
        Followed::Stayed(check) => assert_eq!(check, expected),
        Followed::Moved(moved) => panic!("moved to {:?}", relays_in(&moved.session)),
    }
    assert_eq!(
        signed_in.signer.check(Reach::Quietly).await,
        Check::Answered
    );
}

#[tokio::test]
async fn follows_the_signer_after_a_qr_code_and_a_restart() {
    let (first, second) = (Relay::start("").await, Relay::start("").await);
    let nodyn = Keys::generate();
    let uri = NostrConnectUri::client(nodyn.public_key(), [first.url.clone()], "Nodyn");
    let code = Some((nodyn.public_key(), uri.secret().unwrap().to_owned()));
    let waiting = tokio::spawn(connect(uri, nodyn, nothing(), TEST));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let signer = Signer::start_as(
        Keys::generate(),
        Keys::generate(),
        &[&first.url, &second.url],
        Says::relays(&[&second.url]),
        code,
    )
    .await;
    let signed_in = waiting.await.unwrap().unwrap();
    assert_eq!(relays_in(&signed_in.session), names(&[&first.url]));

    let Followed::Moved(moved) = signed_in.signer.follow_relays().await else {
        panic!("it stayed");
    };
    signed_in.signer.shutdown().await;
    assert_eq!(relays_in(&moved.session), names(&[&second.url]));
    assert_eq!(
        moved.session.user_public_key,
        signer.user.public_key().to_hex()
    );
    // The user's relay list is still looked for where they signed in.
    assert_eq!(
        moved.session.sign_in_relays().unwrap(),
        names(&[&first.url])
    );
    assert_eq!(moved.signer.check(Reach::Quietly).await, Check::Answered);
    // It has nothing more to say.
    stays(&moved, Check::Answered).await;
    moved.signer.shutdown().await;

    let before = first.all();
    let restored = restore_with(&moved.session, Reach::Quietly, nothing(), TEST)
        .await
        .unwrap();
    assert_eq!(restored.check(Reach::Quietly).await, Check::Answered);
    assert_eq!(first.all(), before);
    // It may move again, and the first relays are still remembered.
    assert_eq!(*restored.session, moved.session);
}

#[tokio::test]
async fn a_session_from_before_keeps_its_relays_for_the_lookup() {
    let (first, second) = (Relay::start("").await, Relay::start("").await);
    let both = [&first.url, &second.url];
    let signer = Signer::start(&both, Says::relays(&[&second.url])).await;
    let mut session = signer.sign_in(&[&first.url]).await.session;
    session.sign_in_relays = None;
    let restored = restore_with(&session, Reach::Quietly, nothing(), TEST)
        .await
        .unwrap();
    let Followed::Moved(moved) = restored.follow_relays().await else {
        panic!("it stayed");
    };
    assert_eq!(moved.session.sign_in_relays, Some(names(&[&first.url])));
}

#[tokio::test]
async fn stays_with_a_signer_that_names_no_other_relay() {
    let (a, b) = (Relay::start("").await, Relay::start("").await);
    for says in [
        Says::Nothing,
        Says::Error,
        Says::Result(Value::Null),
        Says::Result(json!("null")),
        Says::Result(json!("[\"ws://127.0")),
        Says::Result(json!("[\"wss://elsewhere.example\", 3]")),
        // The same ones in another order.
        Says::relays(&[&b.url, &a.url]),
    ] {
        let signer = Signer::start(&[&a.url, &b.url], says).await;
        let signed_in = signer.sign_in(&[&a.url, &b.url]).await;
        stays(&signed_in, Check::Answered).await;
    }
}

#[tokio::test]
async fn stays_if_the_signer_does_not_answer_on_the_new_relays() {
    let (first, second) = (Relay::start("").await, Relay::start("").await);
    let signer = Signer::start(&[&first.url], Says::relays(&[&second.url])).await;
    let signed_in = signer.sign_in(&[&first.url]).await;
    stays(&signed_in, Check::Answered).await;
    assert!(second.all() > 0 && second.is_left_with(0).await);

    // Nor if the user there is someone else.
    let other = Signer::start_as(
        signer.keys.clone(),
        Keys::generate(),
        &[&second.url],
        Says::Nothing,
        None,
    )
    .await;
    stays(&signed_in, Check::Answered).await;
    assert_eq!(other.asked(), ["connect", "get_public_key"]);
    assert!(second.is_left_with(1).await, "only the signer is left");
}

#[tokio::test]
async fn a_sleeping_phone_is_only_woken_when_the_user_asks() {
    let (wakes, quiet) = (Relay::start("/wakes").await, Relay::start("").await);
    let relays = [&wakes.url, &quiet.url];
    let signer = Signer::start(&relays, Says::Nothing).await;
    let signed_in = signer.sign_in(&relays).await;
    let session = signed_in.session.clone();
    assert!(signed_in.signer.can_check_quietly());
    let (keys, user) = (signer.keys.clone(), signer.user.clone());

    // Asleep.
    drop(signer);
    let before = wakes.all();
    let silent = Check::Silent {
        relay_connected: true,
    };
    assert_eq!(signed_in.signer.check(Reach::Quietly).await, silent);
    assert!(matches!(
        signed_in.signer.follow_relays().await,
        Followed::Stayed(check) if check == silent
    ));
    let restored = restore_with(&session, Reach::Quietly, nothing(), TEST).await;
    assert_eq!(restored.unwrap_err(), SignInError::Timeout);
    assert_eq!(wakes.all(), before);

    // Listening only on the relay that wakes it, so a quiet request misses it.
    let signer = Signer::start_as(keys, user, &[&wakes.url], Says::Nothing, None).await;
    assert_eq!(signed_in.signer.check(Reach::Quietly).await, silent);
    assert_eq!(signer.asked(), [] as [&str; 0]);
    let check = signed_in.signer.check(Reach::Everywhere).await;
    assert_eq!(check, Check::Answered);
    restore_with(&session, Reach::Everywhere, nothing(), TEST)
        .await
        .unwrap();
    assert_eq!(signer.asked(), ["ping", "connect", "get_public_key"]);
}

#[tokio::test]
async fn an_open_signer_on_a_phone_is_found_quietly() {
    let (wakes, quiet) = (Relay::start("/wakes").await, Relay::start("").await);
    let relays = [&wakes.url, &quiet.url];
    let signer = Signer::start(&relays, Says::Nothing).await;
    let session = signer.sign_in(&relays).await.session;
    restore_with(&session, Reach::Quietly, nothing(), TEST)
        .await
        .unwrap();
    assert_eq!(
        signer.asked(),
        [
            "connect",
            "get_public_key",
            "ping",
            "connect",
            "get_public_key"
        ]
    );
}

#[tokio::test]
async fn other_signers_start_as_before() {
    let relay = Relay::start("").await;
    let signer = Signer::start(&[&relay.url], Says::Nothing).await;
    let session = signer.sign_in(&[&relay.url]).await.session;
    for reach in [Reach::Quietly, Reach::Everywhere] {
        restore_with(&session, reach, nothing(), TEST)
            .await
            .unwrap();
    }
    assert!(!signer.asked().contains(&"ping".to_owned()));
}

#[tokio::test]
async fn without_a_quiet_relay_only_the_start_is_not_quiet() {
    let wakes = Relay::start("/wakes").await;
    let signer = Signer::start(&[&wakes.url], Says::Nothing).await;
    let signed_in = signer.sign_in(&[&wakes.url]).await;
    assert!(!signed_in.signer.can_check_quietly());
    let restored = restore_with(&signed_in.session, Reach::Quietly, nothing(), TEST).await;
    assert!(restored.is_ok());
}

#[test]
fn knows_which_relay_wakes_a_phone() {
    for (relay, wakes) in [
        ("wss://relay.diogel.io", true),
        ("wss://Relay.Diogel.io/", true),
        ("wss://relay.diogel.io.example", false),
        ("wss://relay.example", false),
    ] {
        let relay = RelayUrl::parse(relay).unwrap();
        assert_eq!((RULES.wakes_a_phone)(&relay), wakes, "{relay}");
    }
}
