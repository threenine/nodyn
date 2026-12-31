use cosmic::iced::core::keyboard::key::Named;
use cosmic::iced::core::widget::operation::focusable;
use cosmic::iced::{Rectangle, Size};
use iced_test::simulator::Simulator;
use jiff::civil::date;
use nodyn_core::profile::PersonKey;
use nodyn_core::reader::{Connection, Event, RelayFailure, RelayRole, RelayState, Unavailable};
use nodyn_core::store::NotesOf;

use super::super::Signer;
use super::*;
use crate::checking::Checking;
use crate::checking::tests::{self as checking, refused, relay};
use crate::feed::RowKey;
use crate::feed::tests::{by, following, with};
use crate::notes::tests::{event, named, person, reply, user};
use crate::people::tests::reader;
use crate::theme::brand;
use crate::widgets::testing::{Screen, settings};

/// The main area in the smallest window.
const SMALLEST: Size = Size::new(256.0, 382.0);
const USUAL: Size = Size::new(640.0, 700.0);
/// 24 December 2026, 12:00 UTC.
const NOON: u64 = 1_798_113_600;

struct Shown {
    feed: Feed,
    people: People,
    nobody: Option<&'static str>,
    relays: Vec<RelayState>,
    width: f32,
}

impl Shown {
    fn new(size: Size, feed: Feed) -> (Self, Screen) {
        let shown = Self {
            feed,
            people: People::default(),
            nobody: None,
            relays: Vec::new(),
            width: size.width,
        };
        (shown, Screen::new(size))
    }

    fn view(&self) -> Element<'_, Message> {
        let reach = Reach {
            checking: &self.feed.checking,
            relays: &self.relays,
            signer: Signer::Quiet,
        };
        feed(&self.feed, &self.people, self.nobody, reach, self.width)
    }
}

fn authors() -> [PersonKey; 2] {
    [person(8), person(9)]
}

#[tokio::test]
async fn a_note_shows_who_wrote_it_and_when() {
    let (_updates, reader) = reader().await;
    let [mari, unknown] = authors();
    let events = [
        by(mari, 1, NOON, "Frost on the window"),
        by(unknown, 2, NOON - 60, "No profile"),
    ];
    for size in [SMALLEST, USUAL] {
        let (mut shown, mut screen) = Shown::new(size, with(&authors(), &events));
        let request = reader.request_saved(Vec::new()).unwrap();
        shown.people = named(&[(mari, "Mari")], request);
        let time = shown.feed.note(0).note.time();
        for text in [
            "Feed",
            "From the relays in your list. Some notes may be missing.",
            "Mari",
            &time,
            "Frost on the window",
            &unknown.short_npub(),
            "Copy text",
        ] {
            assert!(screen.text(shown.view(), text).is_some(), "{text}");
        }
        assert!(screen.text(shown.view(), "Your notes").is_none());
    }
}

#[test]
fn days_are_named() {
    let today = date(2026, 1, 1);
    for (day, name) in [
        (today, "Today"),
        (date(2025, 12, 31), "Yesterday"),
        (date(2025, 12, 30), "Tuesday 30 December 2025"),
        (date(2026, 1, 2), "Friday 2 January"),
    ] {
        assert_eq!(day_name(day, today), name);
    }
}

#[test]
fn replies_say_who_they_answer() {
    let [a, b] = authors();
    let unknown = event(99, 0, "").id;
    let own = by(a, 1, NOON, "Mine");
    let answer = |id, to: &str, whom: &str| Event {
        author: a.to_hex(),
        ..reply(id, NOON + id, to, whom)
    };
    let events = [
        own.clone(),
        answer(2, &own.id, ""),
        answer(3, &unknown, &user().to_hex()),
        answer(4, &unknown, &b.to_hex()),
        answer(5, &unknown, ""),
    ];
    let (mut shown, mut screen) = Shown::new(USUAL, with(&authors(), &events));
    shown.feed.show(Tab::Replies, None);
    let name = format!("Replying to {}", b.short_npub());
    for text in [
        "Replying to themselves",
        "Replying to you",
        &name,
        "Replying to a note",
    ] {
        assert!(screen.text(shown.view(), text).is_some(), "{text}");
    }
}

/// Everything that can be pressed, in the order that Tab reaches it.
fn tab_order(shown: &Shown, screen: &mut Screen) -> Vec<(String, Rectangle)> {
    let mut order: Vec<(String, Rectangle)> = Vec::new();
    loop {
        screen.operate(shown.view(), focusable::focus_next());
        let (id, bounds) = screen.focused(shown.view()).unwrap();
        let id = id.to_string();
        if order.first().is_some_and(|(first, _)| *first == id) {
            return order;
        }
        assert!(order.len() < 200, "Tab never comes round");
        order.push((id, bounds));
    }
}

#[test]
fn tab_reaches_the_author_and_everything_in_each_note() {
    let [a, b] = authors();
    let text = format!("With nostr:{} at https://a.example/x", b.npub());
    let events: Vec<_> = (0..8).map(|n| by(a, n, NOON - n * 90_000, &text)).collect();
    for size in [SMALLEST, USUAL] {
        let (shown, mut screen) = Shown::new(size, with(&authors(), &events));
        let mut expected: Vec<String> = ["feed-tab-Notes", "feed-tab-Replies", "feed-list"]
            .map(str::to_owned)
            .to_vec();
        for index in 0..8 {
            let number = shown.feed.note(index).note.number;
            expected.extend(["author", "0-0", "0-1", "copy"].map(|p| format!("note-{number}-{p}")));
        }
        let order: Vec<_> = tab_order(&shown, &mut screen)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(order, expected, "{size:?}");
    }
}

#[test]
fn the_author_opens_their_profile_and_focus_can_return() {
    let [a, _] = authors();
    let events: Vec<_> = (0..100)
        .map(|n| by(a, n, NOON - n * 9000, "Hello"))
        .collect();
    let (shown, mut screen) = Shown::new(SMALLEST, with(&authors(), &events));
    let number = shown.feed.note(60).note.number;
    let id = Id::new(format!("note-{number}-author"));
    screen.events(shown.view(), []);
    // As when a panel that covered the list closes.
    shown.feed.scroll.reveal(RowKey::Note(number));
    screen.operate(shown.view(), focusable::focus(id.clone()));
    assert_eq!(
        screen.focused(shown.view()).map(|(id, _)| id),
        Some(id.clone())
    );
    let messages = screen.key(shown.view(), Named::Enter);
    assert!(
        messages.iter().any(|message| matches!(
            message,
            Message::OpenMention(who, opener, note) if *who == a && *opener == id && *note == number
        )),
        "{messages:?}"
    );
}

#[test]
fn what_is_being_read_stays_still() {
    let [a, b] = authors();
    let events: Vec<_> = (0..100)
        .map(|n| by(a, n, NOON - n * 600, &format!("Note number {n}")))
        .collect();
    let (mut shown, mut screen) = Shown::new(USUAL, with(&authors(), &events));
    screen.events(shown.view(), []);
    screen.wheel(shown.view(), 2000.0);
    let place = |shown: &Shown, screen: &mut Screen| {
        (0..100).find_map(|n| {
            let bounds = screen.text(shown.view(), &format!("Note number {n}"))?;
            (bounds.y > 250.0).then_some((n, bounds.y))
        })
    };
    let before = place(&shown, &mut screen).unwrap();
    assert!(before.0 > 5);
    // New ones above, some between those above, and one above that is deleted.
    let new: Vec<_> = (200..230)
        .map(|n| by(b, n, NOON - n * 11 + 2500, "New"))
        .collect();
    shown.feed.add(&new);
    assert_eq!(place(&shown, &mut screen), Some(before));
    shown.feed.delete(&[event(1, 0, "").id]);
    assert_eq!(place(&shown, &mut screen), Some(before));
    // At the top, new ones show at once.
    shown.feed.scroll.to_top();
    shown.feed.add(&[by(b, 300, NOON + 9000, "Newest")]);
    assert!(screen.text(shown.view(), "Newest").is_some());
}

#[tokio::test]
async fn awkward_notes_fit_the_smallest_window() {
    let (_updates, reader) = reader().await;
    let wide = "W".repeat(300);
    let arabic = "مرحبا بكم في هذا المكان الجميل جدا اليوم";
    let events = [
        by(person(8), 1, NOON + 2, &wide),
        by(person(9), 2, NOON + 1, arabic),
        by(person(8), 3, NOON, &format!("https://a.example/{wide}.png")),
    ];
    let (mut shown, mut screen) = Shown::new(SMALLEST, with(&authors(), &events));
    let request = reader.request_saved(Vec::new()).unwrap();
    shown.people = named(&[(person(8), &wide[..90]), (person(9), arabic)], request);
    let right = SMALLEST.width - f32::from(PADDING);
    for (id, bounds) in tab_order(&shown, &mut screen) {
        if id.starts_with("note-") {
            // The author's button reaches past what is in it.
            let edge = if id.ends_with("author") {
                f32::from(AUTHOR_PADDING)
            } else {
                0.0
            };
            assert!(bounds.x + edge >= f32::from(PADDING), "{id}: {bounds:?}");
            let end = bounds.x + bounds.width;
            assert!(end <= right + edge + 1.0, "{id}: {bounds:?}");
            // The author stays on one line, however long the name.
            assert!(
                !id.ends_with("author") || bounds.height < 50.0,
                "{bounds:?}"
            );
        }
    }
    let time = screen
        .text(shown.view(), &shown.feed.note(0).note.time())
        .unwrap();
    assert!(time.height < 30.0 && time.x + time.width <= right);
    for theme in [brand(true), brand(false)] {
        let mut ui: Simulator<'_, Message, cosmic::Theme, cosmic::Renderer> =
            Simulator::with_size(settings(), SMALLEST, shown.view());
        ui.snapshot(&theme).unwrap();
    }
}

/// How a check of the feed went.
async fn checked(
    relays: &[RelayState],
    answers: &[checking::Answered],
    unavailable: Option<Unavailable>,
) -> Checking {
    let mut checking = checking::running_for(NotesOf::Followed, relays, answers).await;
    checking::finish(&mut checking, relays, unavailable);
    checking
}

#[tokio::test]
async fn an_empty_feed_says_why() {
    let failed = || Err(RelayFailure::Unreachable);
    // One that is only for reading is asked too.
    let relays = vec![
        relay("a", RelayRole::Both, Connection::Connected),
        relay("b", RelayRole::Read, Connection::Connected),
    ];
    for (answers, unavailable, text) in [
        (vec![Ok(0), Ok(0)], None, "No notes in your feed yet"),
        (
            vec![Ok(0), failed()],
            None,
            "1 of your 2 relays answered, without any notes by the people you follow. There may \
             be some on the others.",
        ),
        (
            vec![failed(), failed()],
            None,
            "Your relays could not be reached",
        ),
        (
            vec![refused(), refused()],
            None,
            "Your relays refused to send any notes",
        ),
        (
            vec![],
            Some(Unavailable::NoRelayList),
            "Nodyn could not find any relays for your profile",
        ),
        (
            vec![],
            Some(Unavailable::NoUsableRelays),
            "Your relay list has no address in it that Nodyn can use",
        ),
        (
            vec![],
            Some(Unavailable::SignInRelaysUnreachable),
            "Nodyn could not look for your relays",
        ),
    ] {
        let relays = if unavailable.is_some() {
            &[]
        } else {
            &relays[..]
        };
        for size in [Size::new(SMALLEST.width, 700.0), USUAL] {
            let (mut shown, mut screen) = Shown::new(size, following(&authors()));
            shown.relays = relays.to_vec();
            shown.feed.checking = checked(relays, &answers, unavailable).await;
            let found = screen.text(shown.view(), text);
            let found = found.unwrap_or_else(|| panic!("{text}"));
            assert!(found.x + found.width <= size.width - f32::from(PADDING) + 1.0);
            assert!(screen.text(shown.view(), "Replies").is_none());
        }
    }

    // Looking comes before any of those, and following nobody before that.
    let (mut shown, mut screen) = Shown::new(USUAL, following(&authors()));
    shown.relays.clone_from(&relays);
    shown.feed.checking = checking::running_for(NotesOf::Followed, &relays, &[]).await;
    assert!(screen.text(shown.view(), "Checking 2 relays").is_some());
    shown.nobody = Some("You are not following anyone yet.");
    assert!(
        screen
            .text(shown.view(), "You are not following anyone yet.")
            .is_some()
    );
}

#[tokio::test]
async fn a_saved_feed_says_that_it_is() {
    let relays = vec![relay("a", RelayRole::Read, Connection::Connected)];
    let events = [by(person(8), 1, NOON, "Frost")];
    let (mut shown, mut screen) = Shown::new(USUAL, with(&authors(), &events));
    shown.relays.clone_from(&relays);
    shown.feed.checking = checked(&relays, &[Err(RelayFailure::Unreachable)], None).await;
    let line = "Your relays could not be reached. These notes were saved on this computer.";
    assert!(screen.text(shown.view(), line).is_some());
    shown.feed.show(Tab::Replies, None);
    let none = "No replies found so far.";
    assert!(screen.text(shown.view(), none).is_some());
}

#[test]
fn thousands_of_notes_show_in_the_first_frame() {
    let (shown, mut screen) = Shown::new(USUAL, many());
    assert!(screen.text(shown.view(), "Note number 0").is_some());
    assert!(screen.text(shown.view(), "Note number 40").is_none());
}

/// 5,000 notes by 2,000 people.
fn many() -> Feed {
    let people: Vec<_> = (100..2100)
        .map(|n| PersonKey::from_hex(&format!("{n:064x}")).unwrap())
        .collect();
    let events: Vec<_> = (0..5000)
        .map(|n| {
            let author = people[(n * 7919 % 2000) as usize];
            by(author, n, NOON - n * 20, &format!("Note number {n}"))
        })
        .collect();
    with(&people, &events)
}

/// Prints how long things take with 5,000 notes. Run it with
/// `cargo test --release -p nodyn-app -- --ignored --nocapture time_`.
#[test]
#[ignore = "a measurement, not a check"]
fn time_scrolling_the_feed() {
    let time = std::time::Instant::now;
    let start = time();
    let (mut shown, mut screen) = Shown::new(USUAL, many());
    eprintln!("reading: {:?}", start.elapsed());
    let start = time();
    screen.events(shown.view(), []);
    eprintln!("first frame: {:?}", start.elapsed());
    let start = time();
    for _ in 0..500 {
        screen.wheel(shown.view(), 120.0);
    }
    eprintln!("each scroll: {:?}", start.elapsed() / 500);
    let start = time();
    for n in 0..100 {
        shown.feed.add(&[by(person(1), 9000 + n, NOON, "x")]);
        shown.feed.add(&[by(
            PersonKey::from_hex(&format!("{:064x}", 100 + n)).unwrap(),
            9000 + n,
            NOON - n * 77,
            "New",
        )]);
        screen.events(shown.view(), []);
    }
    eprintln!("each new note: {:?}", start.elapsed() / 100);
}

#[test]
fn authors_pictures_show_in_both_tabs_and_move_nothing() {
    let [a, b] = authors();
    let unknown = event(99, 0, "").id;
    let answer = Event {
        author: a.to_hex(),
        ..reply(3, NOON, &unknown, "")
    };
    let events = [by(a, 1, NOON, "One"), by(b, 2, NOON - 60, "Two"), answer];
    let side = nodyn_core::picture::Picture::SMALL;
    let magenta = [255, 0, 255, 255].repeat(side as usize * side as usize);
    let picture = cosmic::iced::core::image::Handle::from_rgba(side, side, magenta);
    for size in [SMALLEST, USUAL] {
        let (mut shown, mut screen) = Shown::new(size, with(&authors(), &events));
        // Tall enough for both notes.
        screen.size.height = 700.0;
        for (tab, text) in [(Tab::Notes, "Two"), (Tab::Replies, "Replying to a note")] {
            shown.feed.show(tab, None);
            shown.people = People::default();
            let before = screen.text(shown.view(), text);
            assert!(before.is_some());
            assert_eq!(screen.count_pixels(shown.view(), [255, 0, 255]), 0);
            shown.people.set_picture(vec![a], Some(&picture));
            assert_eq!(screen.count_pixels(shown.view(), [255, 0, 255]), 36 * 36);
            assert_eq!(screen.text(shown.view(), text), before);
        }
    }
}
