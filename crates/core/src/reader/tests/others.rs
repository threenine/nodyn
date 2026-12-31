//! Tests of other people's pictures: whose are downloaded, and when they are sent, changed and
//! forgotten.

use std::fs;

use image::ImageFormat;

use super::picture::{BLUE, Fixture, RED, Session};
use super::*;
use crate::picture::Picture;
use crate::picture::tests::{Reply, colour, plain};
use crate::reader::others::{AT_ONCE, MOST_HELD, MOST_NEAR, WAIT};

/// Longer than it takes for a download that should not happen to start.
const LONG: Duration = Duration::from_millis(600);

/// Some other people, on a relay with the user's, and a web server for pictures.
struct Others {
    f: Fixture,
    people: Vec<Keys>,
}

fn person(keys: &Keys) -> PersonKey {
    PersonKey::from_nostr(keys.public_key())
}

fn late(wait: Duration, colour: [u8; 3]) -> Reply {
    let Reply::Raw(bytes) = Reply::file(&plain(colour, ImageFormat::Png)) else {
        unreachable!()
    };
    Reply::Late(wait, bytes)
}

fn rgb(picture: &Picture) -> [u8; 3] {
    let [r, g, b, _] = colour(picture);
    [r, g, b]
}

impl Others {
    /// Each has their picture at `/0`, `/1` and so on. They are all red.
    async fn new(count: usize) -> Self {
        let f = Fixture::new().await;
        let others = Self {
            f,
            people: (0..count).map(|_| Keys::generate()).collect(),
        };
        for n in 0..count {
            let path = format!("/{n}");
            others.at(&path, Reply::file(&plain(RED, ImageFormat::Png)));
            others.publish(n, 10, &path);
        }
        others
    }

    fn at(&self, path: &str, reply: Reply) {
        self.f.web.at(path, reply);
    }

    fn publish(&self, n: usize, time: u64, path: &str) {
        let url = self.f.web.url(path);
        let decoy = self.f.web.url("/decoy");
        self.publish_content(
            n,
            time,
            &format!(r#"{{"picture":"{url}","banner":"{decoy}","website":"{decoy}"}}"#),
        );
    }

    fn publish_content(&self, n: usize, time: u64, content: &str) {
        let event = at(&self.people[n], Kind::Metadata, time, content);
        self.f.events.lock().unwrap().push(event);
    }

    fn keys(&self, who: impl IntoIterator<Item = usize>) -> Vec<PersonKey> {
        who.into_iter().map(|n| person(&self.people[n])).collect()
    }

    /// Reads with pictures turned on, once everyone's profile has been saved.
    async fn start(&self) -> Session {
        let mut session = self.start_unasked().await;
        reader(&session).show_others_pictures(true);
        self.profiles(&mut session).await;
        session
    }

    async fn start_unasked(&self) -> Session {
        let mut session = self.f.start();
        while session.reader.is_none() {
            session.next().await;
        }
        session
    }

    /// Looks for everyone's profile again. Returns the pictures sent meanwhile.
    async fn profiles(&self, session: &mut Session) -> Vec<Sent> {
        let mut sent = Vec::new();
        // The relay returns only so many at once.
        for people in self.people.chunks(100) {
            let request = Request {
                limit: 200,
                ..from_people(&people.iter().collect::<Vec<_>>(), &[0, 5])
            };
            let request = reader(session).request(request).unwrap();
            loop {
                match session.next().await {
                    Update::Finished(id) if id == request => break,
                    update => sent.extend(self.sent(update)),
                }
            }
        }
        sent
    }

    fn sent(&self, update: Update) -> Option<Sent> {
        let Update::OthersPicture { people, picture } = update else {
            return None;
        };
        let number = |key| self.people.iter().position(|keys| person(keys) == key);
        let mut people: Vec<usize> = people.into_iter().map(|p| number(p).unwrap()).collect();
        people.sort_unstable();
        if let Some(picture) = &picture {
            assert_eq!(picture.side(), Picture::SMALL);
        }
        Some((people, picture.as_ref().map(rgb)))
    }

    async fn picture(&self, session: &mut Session) -> Sent {
        loop {
            let update = session.next().await;
            if let Some(sent) = self.sent(update) {
                return sent;
            }
        }
    }

    /// The pictures sent until none comes for a while.
    async fn pictures(&self, session: &mut Session) -> Vec<Sent> {
        let mut all = Vec::new();
        while let Ok(sent) = timeout(LONG, self.picture(session)).await {
            all.push(sent);
        }
        all
    }

    fn paths(&self) -> Vec<String> {
        self.f.web.paths()
    }

    fn file(&self) -> std::path::PathBuf {
        let account = self.f.keys.public_key().to_hex();
        self.f.folder.path().join(account).join("pictures.sqlite3")
    }
}

/// Whose picture was sent, and its colour.
type Sent = (Vec<usize>, Option<[u8; 3]>);

fn reader(session: &Session) -> &Reader {
    session.reader.as_ref().unwrap()
}

#[tokio::test]
async fn only_people_near_the_view_are_downloaded_and_only_once() {
    let o = Others::new(6).await;
    let mut session = o.start().await;
    sleep(LONG).await;
    assert_eq!(o.f.web.connections(), 0);

    reader(&session).show_pictures_of(o.keys([3, 1, 3]));
    let mut sent = o.pictures(&mut session).await;
    sent.sort();
    assert_eq!(sent, [(vec![1], Some(RED)), (vec![3], Some(RED))]);
    let mut paths = o.paths();
    paths.sort();
    assert_eq!(paths, ["/1", "/3"]);

    // Away and back again, and the same after a restart.
    reader(&session).show_pictures_of(vec![]);
    reader(&session).show_pictures_of(o.keys([1, 3]));
    assert!(o.pictures(&mut session).await.is_empty());
    session.stop(&o.f.accounts, &o.f.keys).await;
    let mut session = o.f.start_offline().await;
    while session.reader.is_none() {
        session.next().await;
    }
    reader(&session).show_others_pictures(true);
    reader(&session).show_pictures_of(o.keys([1, 3]));
    assert_eq!(o.pictures(&mut session).await.len(), 2);
    assert_eq!(o.paths().len(), 2);
}

#[tokio::test]
async fn scrolling_past_someone_does_not_contact_their_host() {
    let o = Others::new(3).await;
    let mut session = o.start().await;
    for n in [0, 1, 0, 1] {
        reader(&session).show_pictures_of(o.keys([n]));
        sleep(WAIT / 5).await;
    }
    reader(&session).show_pictures_of(o.keys([2]));
    assert_eq!(
        o.pictures(&mut session).await,
        [(vec![2], Some(RED))] as [Sent; 1]
    );
    assert_eq!(o.paths(), ["/2"]);
}

#[tokio::test]
async fn a_few_are_downloaded_at_once_and_one_is_opened() {
    let o = Others::new(6).await;
    for n in 0..6 {
        o.at(&format!("/{n}"), late(LONG, RED));
    }
    let network = o.f.web.network();
    let opening = network.opening.clone();
    let mut session = {
        let sign_in = o.f.sign_in.url.clone();
        let mut session = o.f.start_with(&sign_in, network);
        while session.reader.is_none() {
            session.next().await;
        }
        session
    };
    reader(&session).show_others_pictures(true);
    o.profiles(&mut session).await;
    // As if a large one were being opened. The user's own would be, in the same way.
    let turn = opening.acquire().await.unwrap();
    reader(&session).show_pictures_of(o.keys(0..6));
    eventually("the first few", || o.paths().len() == AT_ONCE).await;
    // They have arrived, but wait for their turn to be opened.
    assert!(timeout(2 * LONG, o.picture(&mut session)).await.is_err());
    assert_eq!(o.paths().len(), AT_ONCE);
    assert_eq!(o.paths()[..2], ["/0", "/1"], "from the top");
    drop(turn);
    for _ in 0..6 {
        o.picture(&mut session).await;
    }
    assert_eq!(o.paths().len(), 6);
}

#[tokio::test]
async fn people_with_the_same_picture_share_it() {
    let o = Others::new(3).await;
    o.publish(1, 20, "/0");
    let mut session = o.start().await;
    reader(&session).show_pictures_of(o.keys([0, 1]));
    assert_eq!(o.picture(&mut session).await, (vec![0, 1], Some(RED)));
    assert_eq!(o.paths(), ["/0"]);
    // Someone who takes it later gets the one that is saved, and so do the others.
    o.publish(2, 20, "/0");
    reader(&session).show_pictures_of(o.keys([0, 1, 2]));
    o.profiles(&mut session).await;
    assert_eq!(o.paths(), ["/0"]);
}

#[tokio::test]
async fn a_newer_profile_changes_the_picture_and_an_older_one_does_not() {
    let o = Others::new(2).await;
    o.at("/blue", Reply::file(&plain(BLUE, ImageFormat::Png)));
    let mut session = o.start().await;
    reader(&session).show_pictures_of(o.keys([0]));
    assert_eq!(o.picture(&mut session).await, (vec![0], Some(RED)));

    o.publish(0, 5, "/blue");
    o.publish_content(1, 20, "{}");
    assert!(o.profiles(&mut session).await.is_empty());

    o.publish(0, 20, "/blue");
    assert_eq!(o.profiles(&mut session).await, [(vec![0], None)]);
    assert_eq!(o.picture(&mut session).await, (vec![0], Some(BLUE)));

    // Also while they are out of view, so that the old one is not there when they are back.
    reader(&session).show_pictures_of(vec![]);
    o.publish_content(0, 30, r#"{"name":"o"}"#);
    assert_eq!(o.profiles(&mut session).await, [(vec![0], None)]);
    reader(&session).show_pictures_of(o.keys([0, 1]));
    assert!(o.pictures(&mut session).await.is_empty());
    assert_eq!(o.paths(), ["/0", "/blue"]);
}

#[tokio::test]
async fn a_download_for_an_old_address_is_not_shown() {
    let o = Others::new(1).await;
    o.at("/0", late(LONG, RED));
    o.at("/blue", Reply::file(&plain(BLUE, ImageFormat::Png)));
    let mut session = o.start().await;
    reader(&session).show_pictures_of(o.keys([0]));
    eventually("the download starts", || o.paths().len() == 1).await;
    o.publish(0, 20, "/blue");
    let mut sent = o.profiles(&mut session).await;
    sent.extend(o.pictures(&mut session).await);
    sleep(LONG).await;
    sent.extend(o.pictures(&mut session).await);
    assert_eq!(sent, [(vec![0], Some(BLUE))]);
}

#[tokio::test]
async fn a_failed_one_is_tried_again_only_when_asked() {
    let o = Others::new(1).await;
    o.publish(0, 20, "/later");
    let mut session = o.start().await;
    for _ in 0..2 {
        reader(&session).show_pictures_of(o.keys([0]));
        assert!(o.pictures(&mut session).await.is_empty());
        reader(&session).show_pictures_of(vec![]);
    }
    assert_eq!(o.paths(), ["/later"]);
    reader(&session).show_pictures_of(o.keys([0]));
    o.at("/later", Reply::file(&plain(BLUE, ImageFormat::Png)));
    reader(&session).reconnect();
    assert_eq!(o.picture(&mut session).await, (vec![0], Some(BLUE)));
    assert_eq!(o.paths().len(), 2);
}

#[tokio::test]
async fn nobody_is_contacted_until_they_are_turned_on() {
    let o = Others::new(2).await;
    o.f.publish(10, "/red.png");
    let mut session = o.start_unasked().await;
    reader(&session).show_pictures_of(o.keys([0, 1]));
    // The user's own does not depend on it.
    session.check().await;
    o.profiles(&mut session).await;
    sleep(LONG).await;
    assert_eq!(o.paths(), ["/red.png"]);
    assert!(!o.file().exists());

    // Those near the view are remembered.
    reader(&session).show_others_pictures(true);
    assert_eq!(o.pictures(&mut session).await.len(), 2);
    assert_eq!(o.paths().len(), 3);
}

#[tokio::test]
async fn turning_them_off_stops_downloads_and_deletes_the_rest() {
    let o = Others::new(3).await;
    o.at("/1", late(LONG, BLUE));
    let mut session = o.start().await;
    reader(&session).show_pictures_of(o.keys([0, 1]));
    assert_eq!(o.picture(&mut session).await, (vec![0], Some(RED)));
    eventually("the slow one starts", || o.paths().len() == 2).await;
    assert!(o.file().exists());

    reader(&session).show_others_pictures(false);
    assert_eq!(o.picture(&mut session).await, (vec![0], None));
    reader(&session).show_pictures_of(o.keys([0, 1, 2]));
    sleep(2 * LONG).await;
    assert!(o.pictures(&mut session).await.is_empty());
    assert_eq!(o.paths().len(), 2);
    assert!(!o.file().exists());
    session.stop(&o.f.accounts, &o.f.keys).await;

    // One that was left behind goes too.
    fs::write(o.file(), "old").unwrap();
    let session = o.start_unasked().await;
    reader(&session).show_others_pictures(false);
    eventually("it is deleted", || !o.file().exists()).await;
    drop(session);
}

#[tokio::test]
async fn those_out_of_view_for_longest_are_taken_back() {
    let count = MOST_HELD + 2;
    let o = Others::new(count).await;
    let mut session = o.start().await;
    // More than the limit, all in view.
    reader(&session).show_pictures_of(o.keys(0..count));
    for _ in 0..count {
        assert!(o.picture(&mut session).await.1.is_some());
    }
    reader(&session).show_pictures_of(o.keys(1..count));
    assert_eq!(o.picture(&mut session).await, (vec![0], None));
    reader(&session).show_pictures_of(o.keys(2..count));
    assert_eq!(o.picture(&mut session).await, (vec![1], None));
    // Now there is room, so nobody else goes.
    reader(&session).show_pictures_of(o.keys(3..count));
    assert!(o.pictures(&mut session).await.is_empty());
    // Whoever comes back has theirs at once, and the one away for longest goes.
    reader(&session).show_pictures_of(o.keys([0]));
    let mut sent = o.pictures(&mut session).await;
    sent.sort();
    assert_eq!(sent, [(vec![0], Some(RED)), (vec![2], None)]);
    assert_eq!(o.paths().len(), count);
}

#[tokio::test]
async fn a_view_of_everyone_at_once_is_cut_short() {
    let o = Others::new(1).await;
    let mut session = o.start().await;
    let mut all: Vec<PersonKey> = (0..MOST_NEAR).map(|_| person(&Keys::generate())).collect();
    all.extend(o.keys([0]));
    reader(&session).show_pictures_of(all.clone());
    assert!(o.pictures(&mut session).await.is_empty());
    all.remove(0);
    reader(&session).show_pictures_of(all);
    assert_eq!(o.pictures(&mut session).await.len(), 1);
}

#[tokio::test]
async fn an_old_copy_shows_while_it_is_checked() {
    let o = Others::new(1).await;
    let mut session = o.start().await;
    reader(&session).show_pictures_of(o.keys([0]));
    o.picture(&mut session).await;
    session.stop(&o.f.accounts, &o.f.keys).await;
    let week = 7 * 24 * 60 * 60;
    let file = rusqlite::Connection::open(o.file()).unwrap();
    file.execute("UPDATE pictures SET checked = checked - ?1", [week])
        .unwrap();
    drop(file);

    o.at("/0", Reply::file(&plain(BLUE, ImageFormat::Png)));
    let mut session = o.start().await;
    reader(&session).show_pictures_of(o.keys([0]));
    assert_eq!(o.picture(&mut session).await, (vec![0], Some(RED)));
    assert_eq!(o.picture(&mut session).await, (vec![0], Some(BLUE)));
    assert!(o.pictures(&mut session).await.is_empty());
    assert_eq!(o.paths().len(), 2);
}

#[tokio::test]
async fn signing_out_while_they_download_leaves_nothing() {
    let o = Others::new(2).await;
    o.at("/1", late(LONG, BLUE));
    let mut session = o.start().await;
    reader(&session).show_pictures_of(o.keys([0, 1]));
    o.picture(&mut session).await;
    eventually("the slow one starts", || o.paths().len() == 2).await;
    drop(session);
    o.f.accounts.remove_all_except(None).await.unwrap();
    sleep(2 * LONG).await;
    assert_eq!(fs::read_dir(o.f.folder.path()).unwrap().count(), 0);
}

/// How much memory this process uses, in MB.
fn memory() -> u64 {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|line| line.starts_with("VmRSS:"));
    let kilobytes = line.unwrap().split_whitespace().nth(1).unwrap();
    kilobytes.parse::<u64>().unwrap() / 1024
}

/// Scrolls through everyone, as the app does, stopping long enough for pictures to arrive. The
/// limits are those of the app only in a build without tests, so it keeps what the app would.
/// `cargo test --release -p nodyn-core --all-features -- --ignored --nocapture time_`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement, not a check"]
async fn time_scrolling_past_thousands_of_pictures() {
    const PEOPLE: usize = 2000;
    const IN_VIEW: usize = 25;
    let o = Others::new(PEOPLE).await;
    let photos: Vec<_> = (0..20).map(|n| Reply::file(&photo(n))).collect();
    for n in 0..PEOPLE {
        o.at(&format!("/{n}"), photos[n % 20].clone());
    }
    let mut session = o.start().await;
    let (before, mut most) = (memory(), 0);
    let mut held = std::collections::VecDeque::new();
    let start = Instant::now();
    let mut sent = 0;
    for top in (0..PEOPLE).step_by(IN_VIEW) {
        reader(&session).show_pictures_of(o.keys(top..(top + IN_VIEW).min(PEOPLE)));
        for _ in 0..IN_VIEW {
            let picture = loop {
                if let Update::OthersPicture { picture, .. } = session.next().await
                    && let Some(picture) = picture
                {
                    break picture;
                }
            };
            sent += 1;
            held.push_back(picture.pixels().to_vec());
            held.truncate(300);
            most = most.max(memory());
        }
    }
    let each = start.elapsed() / u32::try_from(PEOPLE / IN_VIEW).unwrap();
    let size = fs::metadata(o.file()).unwrap().len() >> 20;
    eprintln!("{sent} pictures: {each:?} a screen, {before} to {most} MB, {size} MB saved");

    // Not the last ones, which the app still has, nor the first, which may have made room.
    let start = Instant::now();
    for top in (1000..1500).step_by(IN_VIEW) {
        reader(&session).show_pictures_of(o.keys(top..top + IN_VIEW));
        for _ in 0..IN_VIEW {
            while !matches!(
                session.next().await,
                Update::OthersPicture {
                    picture: Some(_),
                    ..
                }
            ) {}
        }
    }
    eprintln!("saved ones: {:?} a screen", start.elapsed() / 20);
}

/// Something with the detail of a photo.
fn photo(seed: usize) -> Vec<u8> {
    let mut noise = u32::try_from(seed).unwrap() + 1;
    let image = image::RgbImage::from_fn(800, 800, |x, y| {
        noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let grain = noise >> 27;
        let shade = |n: u32| ((x * (n + 1) / 5 + y * n / 7 + grain) % 256).to_le_bytes()[0];
        image::Rgb([shade(1), shade(2), shade(3)])
    });
    let mut file = std::io::Cursor::new(Vec::new());
    image.write_to(&mut file, ImageFormat::Jpeg).unwrap();
    file.into_inner()
}
