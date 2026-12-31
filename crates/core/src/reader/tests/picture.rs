//! Tests of the user's own picture: when it is downloaded, saved, sent and forgotten.

use std::fs::{self, File};
use std::time::SystemTime;

use image::ImageFormat;

use super::*;
use crate::picture::tests::{Reply, TestWeb, colour, plain};

pub(super) const RED: [u8; 3] = [255, 0, 0];
pub(super) const BLUE: [u8; 3] = [0, 0, 255];
const DAY: Duration = Duration::from_hours(24);

/// A user with a relay that has their profile, and a web server for pictures.
pub(super) struct Fixture {
    pub(super) keys: Keys,
    pub(super) web: TestWeb,
    /// What the relay has.
    pub(super) events: Arc<Mutex<Vec<NostrEvent>>>,
    _relay: TestRelay,
    pub(super) sign_in: TestRelay,
    pub(super) folder: tempfile::TempDir,
    pub(super) accounts: Accounts,
}

impl Fixture {
    pub(super) async fn new() -> Self {
        let keys = Keys::generate();
        let web = TestWeb::start().await;
        web.at("/red.png", Reply::file(&plain(RED, ImageFormat::Png)));
        web.at("/blue.png", Reply::file(&plain(BLUE, ImageFormat::Png)));
        let events = Arc::<Mutex<Vec<NostrEvent>>>::default();
        let relay = TestRelay::start(Script::Store(events.clone(), 100)).await;
        let sign_in = sign_in_relay(&keys, &[(&relay, "")]).await;
        let folder = tempfile::tempdir().unwrap();
        Self {
            keys,
            web,
            events,
            _relay: relay,
            sign_in,
            accounts: Accounts::at(folder.path()),
            folder,
        }
    }

    /// Publishes a profile with its picture at this path of the web server.
    pub(super) fn publish(&self, time: u64, path: &str) {
        let content = format!(r#"{{"name":"me","picture":"{}"}}"#, self.web.url(path));
        self.publish_content(time, &content);
    }

    fn publish_content(&self, time: u64, content: &str) {
        let event = at(&self.keys, Kind::Metadata, time, content);
        self.events.lock().unwrap().push(event);
    }

    pub(super) fn start(&self) -> Session {
        self.start_with(&self.sign_in.url, self.web.network())
    }

    /// Starts with no relay and no web server to be reached.
    pub(super) async fn start_offline(&self) -> Session {
        let mut network = self.web.network();
        network.hosts.clear();
        network.allows = |_| false;
        self.start_with(&offline().await, network)
    }

    pub(super) fn start_with(&self, sign_in: &str, network: Network) -> Session {
        let settings = ReaderSettings::new(&self.keys.public_key().to_hex(), [sign_in]).unwrap();
        let updates = read(settings, self.accounts.clone(), TIMEOUTS, network);
        Session {
            updates: Box::pin(updates),
            reader: None,
        }
    }

    /// Changes when the saved picture was written.
    fn saved(&self, ago: Duration) {
        let file = File::options().write(true).open(self.file()).unwrap();
        file.set_modified(SystemTime::now() - ago).unwrap();
    }

    fn file(&self) -> std::path::PathBuf {
        let account = self.folder.path().join(self.keys.public_key().to_hex());
        account.join("picture")
    }
}

pub(super) struct Session {
    pub(super) updates: Updates,
    pub(super) reader: Option<Reader>,
}

impl Session {
    pub(super) async fn next(&mut self) -> Update {
        let update = next(&mut self.updates).await;
        if let Update::Started(reader) = &update {
            self.reader = Some(reader.clone());
        }
        update
    }

    /// The colour of the next picture sent, or `None` if there is to be none any more.
    async fn picture(&mut self) -> Option<[u8; 3]> {
        loop {
            if let Update::Picture(picture) = self.next().await {
                return picture.map(|picture| {
                    let [r, g, b, _] = colour(&picture);
                    [r, g, b]
                });
            }
        }
    }

    /// Asks for the user's profile, and returns the first picture.
    async fn first(&mut self) -> Option<[u8; 3]> {
        while self.reader.is_none() {
            self.next().await;
        }
        self.ask();
        self.picture().await
    }

    /// Asks for the user's profile and deletions, and returns the pictures sent until every relay
    /// has answered.
    pub(super) async fn check(&mut self) -> Vec<bool> {
        while self.reader.is_none() {
            self.next().await;
        }
        let request = self.ask();
        self.until(request).await
    }

    fn ask(&self) -> RequestId {
        self.reader.as_ref().unwrap().request(own(&[0, 5])).unwrap()
    }

    pub(super) async fn until(&mut self, request: RequestId) -> Vec<bool> {
        let mut pictures = Vec::new();
        loop {
            match self.next().await {
                Update::Picture(picture) => pictures.push(picture.is_some()),
                Update::Finished(id) if id == request => return pictures,
                _ => {}
            }
        }
    }

    /// Stops reading, and waits until everything is closed.
    pub(super) async fn stop(self, accounts: &Accounts, user: &Keys) {
        drop(self);
        let user = user.public_key().to_hex();
        accounts.remove_all_except(Some(&user)).await.unwrap();
    }
}

impl Fixture {
    /// Runs until the first picture has arrived and been saved.
    async fn once(&self) -> Option<[u8; 3]> {
        let mut session = self.start();
        let picture = session.first().await;
        session.stop(&self.accounts, &self.keys).await;
        picture
    }
}

#[tokio::test]
async fn the_picture_is_there_after_a_restart_without_a_network() {
    let f = Fixture::new().await;
    f.publish(10, "/red.png");
    assert_eq!(f.once().await, Some(RED));
    assert_eq!(f.web.paths(), ["/red.png"]);

    let mut session = f.start_offline().await;
    assert_eq!(session.picture().await, Some(RED));
    session.stop(&f.accounts, &f.keys).await;

    // Nor is it downloaded again when there is a network.
    let mut session = f.start();
    assert_eq!(session.picture().await, Some(RED));
    assert_eq!(session.check().await, [] as [bool; 0]);
    assert_eq!(f.web.paths(), ["/red.png"]);
}

#[tokio::test]
async fn a_newer_profile_changes_the_picture_and_an_older_one_does_not() {
    let f = Fixture::new().await;
    f.publish(10, "/red.png");
    let mut session = f.start();
    assert_eq!(session.first().await, Some(RED));

    // Another name, with the same picture.
    let same = format!(r#"{{"name":"I","picture":"{}"}}"#, f.web.url("/red.png"));
    f.publish_content(11, &same);
    f.publish(5, "/blue.png");
    assert_eq!(session.check().await, [] as [bool; 0]);

    f.publish(20, "/blue.png");
    session.ask();
    // The dots come back until it has been downloaded.
    assert_eq!(session.picture().await, None);
    assert_eq!(session.picture().await, Some(BLUE));
    assert_eq!(f.web.paths(), ["/red.png", "/blue.png"]);

    f.publish_content(30, r#"{"name":"me"}"#);
    assert_eq!(session.check().await, [false]);
    assert!(!f.file().exists());
    session.stop(&f.accounts, &f.keys).await;

    let mut session = f.start();
    assert_eq!(session.check().await, [] as [bool; 0]);
    assert_eq!(f.web.paths().len(), 2);
}

fn saved_is(f: &Fixture, path: &str) -> bool {
    let content = fs::read(f.file()).unwrap_or_default();
    content.starts_with(f.web.url(path).as_bytes())
}

#[tokio::test]
async fn deleting_the_profile_takes_the_picture_away() {
    let f = Fixture::new().await;
    f.publish(10, "/red.png");
    let mut session = f.start();
    assert_eq!(session.first().await, Some(RED));
    let profile = f.events.lock().unwrap()[0].id;
    let deletion = EventBuilder::new(Kind::EventDeletion, "")
        .tags([Tag::event(profile)])
        .finalize(&f.keys)
        .unwrap();
    f.events.lock().unwrap().push(deletion);
    assert_eq!(session.check().await, [false]);
    assert!(!f.file().exists());
}

#[tokio::test]
async fn a_download_for_an_old_address_is_ignored() {
    let f = Fixture::new().await;
    let red = plain(RED, ImageFormat::Png);
    let Reply::Raw(late) = Reply::file(&red) else {
        unreachable!()
    };
    f.web
        .at("/late.png", Reply::Late(Duration::from_millis(300), late));
    f.publish(10, "/late.png");
    let mut session = f.start();
    session.check().await;
    eventually("the download starts", || f.web.paths().len() == 1).await;
    f.publish(20, "/blue.png");
    session.ask();
    assert_eq!(session.picture().await, Some(BLUE));
    sleep(Duration::from_millis(400)).await;
    assert_eq!(session.check().await, [] as [bool; 0]);
    assert!(saved_is(&f, "/blue.png"));
}

#[tokio::test]
async fn a_failed_download_is_tried_again_only_when_asked() {
    let f = Fixture::new().await;
    f.publish(10, "/later.png");
    let mut session = f.start();
    session.check().await;
    eventually("the first try", || f.web.paths().len() == 1).await;
    // Reading goes on meanwhile.
    assert_eq!(session.check().await, [] as [bool; 0]);
    sleep(Duration::from_millis(200)).await;
    assert_eq!(f.web.paths().len(), 1);

    f.web
        .at("/later.png", Reply::file(&plain(BLUE, ImageFormat::Jpeg)));
    session.reader.as_ref().unwrap().reconnect();
    let picture = session.picture().await.unwrap();
    assert!(picture[2] > 240 && picture[0] < 10);
    assert_eq!(f.web.paths().len(), 2);
}

#[tokio::test]
async fn the_same_address_is_checked_again_after_a_week() {
    let f = Fixture::new().await;
    f.publish(10, "/red.png");
    f.once().await;
    f.web
        .at("/red.png", Reply::file(&plain(BLUE, ImageFormat::Png)));

    f.saved(6 * DAY);
    let mut session = f.start();
    assert_eq!(session.picture().await, Some(RED));
    session.check().await;
    session.stop(&f.accounts, &f.keys).await;
    assert_eq!(f.web.paths().len(), 1);

    // The old one stays if it cannot be checked.
    f.saved(8 * DAY);
    let mut session = f.start_offline().await;
    assert_eq!(session.picture().await, Some(RED));
    assert_eq!(session.check().await, [] as [bool; 0]);
    session.stop(&f.accounts, &f.keys).await;

    let mut session = f.start();
    assert_eq!(session.picture().await, Some(RED));
    assert_eq!(session.picture().await, Some(BLUE));
    session.stop(&f.accounts, &f.keys).await;
    // It counts as new again.
    let mut session = f.start();
    assert_eq!(session.picture().await, Some(BLUE));
    session.check().await;
    assert_eq!(f.web.paths().len(), 2);
}

#[tokio::test]
async fn a_damaged_saved_picture_is_downloaded_again() {
    let f = Fixture::new().await;
    f.publish(10, "/red.png");
    f.once().await;
    let content = fs::read(f.file()).unwrap();
    fs::write(f.file(), &content[..content.len() / 2]).unwrap();
    let mut session = f.start();
    assert_eq!(session.picture().await, Some(RED));
    assert_eq!(f.web.paths().len(), 2);
}

#[tokio::test]
async fn only_the_users_own_picture_is_downloaded() {
    let f = Fixture::new().await;
    let other = Keys::generate();
    let url = f.web.url("/red.png");
    let all = format!(r#"{{"name":"o","picture":"{url}","banner":"{url}","website":"{url}"}}"#);
    let theirs = at(&other, Kind::Metadata, 10, &all);
    f.events.lock().unwrap().push(theirs);
    f.publish_content(10, &format!(r#"{{"banner":"{url}","website":"{url}"}}"#));
    let mut session = f.start();
    assert_eq!(session.check().await, [] as [bool; 0]);
    let request = from_people(&[&other], &[0]);
    let id = session.reader.as_ref().unwrap().request(request).unwrap();
    assert_eq!(session.until(id).await, [] as [bool; 0]);
    sleep(Duration::from_millis(200)).await;
    assert_eq!(f.web.connections(), 0);
}

#[tokio::test]
async fn signing_out_while_it_downloads_leaves_nothing() {
    let f = Fixture::new().await;
    let Reply::Raw(late) = Reply::file(&plain(RED, ImageFormat::Png)) else {
        unreachable!()
    };
    f.web
        .at("/late.png", Reply::Late(Duration::from_millis(200), late));
    f.publish(10, "/late.png");
    let mut session = f.start();
    session.check().await;
    eventually("the download starts", || f.web.paths().len() == 1).await;
    drop(session);
    f.accounts.remove_all_except(None).await.unwrap();
    sleep(Duration::from_millis(400)).await;
    assert_eq!(fs::read_dir(f.folder.path()).unwrap().count(), 0);

    // Nor does a picture that was saved.
    f.publish(20, "/blue.png");
    assert_eq!(f.once().await, Some(BLUE));
    assert!(f.file().exists());
    f.accounts.remove_all_except(None).await.unwrap();
    assert_eq!(fs::read_dir(f.folder.path()).unwrap().count(), 0);
}
