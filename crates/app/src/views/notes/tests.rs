use std::io::ErrorKind;
use std::net::TcpListener;

use cosmic::iced::core::keyboard::key::Named;
use cosmic::iced::core::theme::Base as _;
use cosmic::iced::core::widget::operation::focusable;
use cosmic::iced::{Point, Rectangle, Size, mouse};
use cosmic::iced::{event::Event as Input, mouse::Button};
use iced_test::simulator::{Simulator, click};
use nodyn_core::reader::Event;

use super::*;
use crate::notes::tests::{event, named, person, reply, with};
use crate::people::tests::reader;
use crate::theme::brand;
use crate::widgets::testing::{Screen, label, settings};

/// The main area in the smallest window.
const SMALLEST: Size = Size::new(256.0, 382.0);
const USUAL: Size = Size::new(640.0, 700.0);

struct Diary {
    notes: Notes,
    people: People,
    width: f32,
}

impl Diary {
    fn new(size: Size, events: &[Event]) -> (Self, Screen) {
        let diary = Self {
            notes: with(events),
            people: People::default(),
            width: size.width,
        };
        (diary, Screen::new(size))
    }

    fn view(&self) -> Element<'_, Message> {
        notes(&self.notes, &self.people, self.width)
    }
}

/// 24 December 2026, 12:00 UTC.
const NOON: u64 = 1_798_113_600;

fn mention(byte: u8) -> String {
    format!("nostr:{}", person(byte).npub())
}

#[test]
fn a_note_shows_its_day_time_and_text() {
    let (diary, mut screen) = Diary::new(USUAL, &[event(1, NOON, "Frost on the window")]);
    for text in [
        "Your notes",
        "December 2026",
        "24",
        "Thu",
        "Frost on the window",
        "Copy text",
    ] {
        assert!(screen.text(diary.view(), text).is_some(), "{text}");
    }
}

#[test]
fn an_empty_list_says_why() {
    let (mut diary, mut screen) = Diary::new(USUAL, &[]);
    assert!(screen.text(diary.view(), "No notes to show yet.").is_some());
    diary.notes = with(&[event(1, NOON, "Frost")]);
    diary.notes.show(Tab::Replies);
    let none = "No replies to show yet.";
    assert!(screen.text(diary.view(), none).is_some());
    diary.notes.show(Tab::Notes);
    diary.notes.search(" Snow ".into());
    let nothing = "Nothing matches “Snow”. Search covers the notes saved on this computer.";
    assert!(screen.text(diary.view(), nothing).is_some());
}

#[test]
fn replies_say_who_they_answer() {
    let own = event(1, NOON, "Mine");
    let other = event(9, 0, "").id;
    let (mut diary, mut screen) = Diary::new(
        USUAL,
        &[
            reply(2, NOON + 3, &own.id, ""),
            reply(3, NOON + 2, &other, &person(9).to_hex()),
            reply(4, NOON + 1, &other, ""),
            own,
        ],
    );
    diary.notes.show(Tab::Replies);
    let name = format!("Replying to {}", person(9).short_npub());
    for text in ["Replying to yourself", &name, "Replying to a note"] {
        assert!(screen.text(diary.view(), text).is_some(), "{text}");
    }
}

/// Everything in the diary that can be pressed, in the order that Tab reaches it.
fn tab_order(diary: &Diary, screen: &mut Screen) -> Vec<(String, Rectangle)> {
    let mut order: Vec<(String, Rectangle)> = Vec::new();
    loop {
        screen.operate(diary.view(), focusable::focus_next());
        let (id, bounds) = screen.focused(diary.view()).unwrap();
        let id = id.to_string();
        if order.first().is_some_and(|(first, _)| *first == id) {
            return order;
        }
        let window = Rectangle::with_size(screen.size);
        // Something taller than the list shows its start.
        let start = Size::new(bounds.width, bounds.height.min(100.0));
        let start = Rectangle::new(bounds.position(), start);
        assert!(start.is_within(&window), "{id} is out of view: {bounds:?}");
        assert!(order.len() < 500, "Tab never comes round");
        order.push((id, bounds));
    }
}

#[test]
fn tab_reaches_every_mention_link_and_button() {
    let text = format!(
        "With {} and {}, see https://a.example/x\nhttps://b.example/a.jpg\nBye {}",
        mention(8),
        mention(9),
        mention(8)
    );
    let events: Vec<_> = (0..12)
        .map(|i| event(i, NOON - i * 90_000, &text))
        .collect();
    for size in [SMALLEST, USUAL] {
        let (diary, mut screen) = Diary::new(size, &events);
        let order = tab_order(&diary, &mut screen);
        let mut expected: Vec<String> = ["notes-tab-Notes", "notes-tab-Replies"]
            .map(str::to_owned)
            .to_vec();
        expected.extend(["notes-search".into(), "notes-list".into()]);
        for i in 0..12 {
            expected.extend(
                ["0-0", "0-1", "0-2", "picture-7", "8-0", "copy"]
                    .map(|part| format!("note-{i}-{part}")),
            );
        }
        // The search field's own clear button may be there too.
        let order: Vec<_> = order
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| id.starts_with("note"))
            .collect();
        assert_eq!(order, expected, "{size:?}");
    }
}

#[test]
fn mentions_open_a_profile_by_keyboard_and_mouse() {
    let text = format!("With {} today", mention(9));
    let (diary, mut screen) = Diary::new(USUAL, &[event(1, NOON, &text)]);
    let id = Id::new("note-0-0-0");
    screen.operate(diary.view(), focusable::focus(id.clone()));
    let is_right = |messages: &[Message]| {
        messages.iter().any(|message| {
            matches!(message, Message::OpenMention(who, opener, 0) if *who == person(9) && *opener == id)
        })
    };
    assert!(is_right(&screen.key(diary.view(), Named::Enter)));

    let (_, bounds) = screen.focused(diary.view()).unwrap();
    screen.cursor = mouse::Cursor::Available(bounds.center());
    assert!(is_right(&screen.events(diary.view(), click())));
    // The text beside it does nothing.
    screen.cursor = mouse::Cursor::Available(Point::new(bounds.x - 10.0, bounds.center_y()));
    let messages = screen.events(diary.view(), click());
    assert!(!is_right(&messages), "{messages:?}");
}

/// Pressing the mouse on a mention and letting go elsewhere does nothing.
#[test]
fn a_press_can_be_taken_back() {
    let (diary, mut screen) = Diary::new(USUAL, &[event(1, NOON, "https://a.example/x")]);
    screen.operate(diary.view(), focusable::focus(Id::new("note-0-0-0")));
    let (_, bounds) = screen.focused(diary.view()).unwrap();
    screen.cursor = mouse::Cursor::Available(bounds.center());
    screen.events(
        diary.view(),
        [Input::Mouse(mouse::Event::ButtonPressed(Button::Left))],
    );
    screen.cursor = mouse::Cursor::Available(Point::new(5.0, 600.0));
    let messages = screen.events(
        diary.view(),
        [Input::Mouse(mouse::Event::ButtonReleased(Button::Left))],
    );
    assert!(!messages.iter().any(|m| matches!(m, Message::OpenLink(_))));
}

#[test]
fn focus_returns_to_a_mention_after_the_list_was_covered() {
    let text = format!("With {} today", mention(9));
    let events: Vec<_> = (0..200).map(|i| event(i, NOON - i * 9000, &text)).collect();
    let (diary, mut screen) = Diary::new(SMALLEST, &events);
    screen.events(diary.view(), []);
    diary.notes.scroll.reveal(crate::notes::RowKey::Note(150));
    let id = Id::new("note-150-0-0");
    screen.operate(diary.view(), focusable::focus(id.clone()));
    let before = screen.focused(diary.view());
    assert_eq!(before.as_ref().map(|(id, _)| id), Some(&id));

    // A panel covers the list, then closes.
    let panel = || Element::<Message>::from(widget::text::body("Profile"));
    screen.with(panel(), |_, _| ());
    diary.notes.scroll.reveal(crate::notes::RowKey::Note(150));
    screen.operate(diary.view(), focusable::focus(id));
    assert_eq!(screen.focused(diary.view()), before);
}

/// Laying out, drawing and scrolling past a link and a picture contacts nobody.
#[test]
fn nothing_named_in_a_note_is_contacted_until_it_is_pressed() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let picture = format!("{address}/a.jpg");
    let (diary, _) = Diary::new(USUAL, &[event(1, NOON, &format!("{address}/x {picture}"))]);
    let mut ui: Simulator<'_, Message, cosmic::Theme, cosmic::Renderer> =
        Simulator::with_size(settings(), USUAL, diary.view());
    let _ = ui.snapshot(&brand(true)).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(200));
    let refused = listener.accept().map(|_| ()).map_err(|error| error.kind());
    assert_eq!(refused, Err(ErrorKind::WouldBlock));

    assert!(ui.find(label("Picture on 127.0.0.1, not loaded")).is_ok());
    ui.click(label("Open in browser")).unwrap();
    let messages: Vec<_> = ui
        .into_messages()
        .filter(|message| !matches!(message, Message::NotesSeen(_)))
        .collect();
    assert!(
        matches!(&messages[..], [Message::OpenLink(link)] if link.address() == picture),
        "{messages:?}"
    );
}

#[tokio::test]
async fn awkward_notes_fit_the_smallest_window() {
    let (_updates, reader) = reader().await;
    let request = reader.request_saved(Vec::new()).unwrap();
    let wide = "W".repeat(300);
    let arabic = "مرحبا بكم في هذا المكان الجميل جدا اليوم";
    let events = [
        event(1, NOON + 3, &wide),
        event(2, NOON + 2, &format!("{arabic} {} {arabic}", mention(8))),
        event(
            3,
            NOON + 1,
            &format!("https://{}.example/{wide}.png", "w".repeat(60)),
        ),
        event(
            4,
            NOON,
            &format!("{} {}", mention(9), "日本語の名前".repeat(20)),
        ),
    ];
    let (mut diary, mut screen) = Diary::new(SMALLEST, &events);
    diary.people = named(
        &[(person(8), arabic), (person(9), &"W".repeat(90))],
        request,
    );
    let right = SMALLEST.width - f32::from(PADDING);
    for (id, bounds) in tab_order(&diary, &mut screen) {
        if !id.starts_with("note-") {
            continue;
        }
        assert!(bounds.x >= f32::from(PADDING), "{id}: {bounds:?}");
        assert!(bounds.x + bounds.width <= right + 1.0, "{id}: {bounds:?}");
        assert!(
            bounds.width > 10.0 && bounds.height > 10.0,
            "{id}: {bounds:?}"
        );
    }
    for theme in [brand(true), brand(false)] {
        assert!(theme.palette().is_some());
        let mut ui: Simulator<'_, Message, cosmic::Theme, cosmic::Renderer> =
            Simulator::with_size(settings(), SMALLEST, diary.view());
        ui.snapshot(&theme).unwrap();
    }
}

#[test]
fn keys_scroll_the_list_unless_search_is_in_use() {
    let events: Vec<_> = (0..100)
        .map(|i| event(i, NOON - i, &format!("Note number {i}")))
        .collect();
    let (diary, mut screen) = Diary::new(USUAL, &events);
    screen.events(diary.view(), []);
    let first = |screen: &mut Screen| screen.text(diary.view(), "Note number 0").is_some();
    screen.operate(diary.view(), focusable::focus(Id::new("notes-search")));
    for key in [Named::PageDown, Named::End] {
        screen.key(diary.view(), key);
        assert!(first(&mut screen), "{key:?}");
    }
    screen.operate(diary.view(), focusable::focus(Id::new("notes-tab-Notes")));
    screen.key(diary.view(), Named::End);
    assert!(!first(&mut screen));
    assert!(screen.text(diary.view(), "Note number 99").is_some());
    screen.key(diary.view(), Named::Home);
    assert!(first(&mut screen));
}

#[test]
fn thousands_of_notes_show_in_the_first_frame() {
    let events: Vec<_> = (0..5000)
        .map(|i| event(i, NOON - i * 7000, &format!("Note number {i}")))
        .collect();
    let (diary, mut screen) = Diary::new(USUAL, &events);
    assert!(screen.text(diary.view(), "Note number 0").is_some());
    assert!(screen.text(diary.view(), "Note number 40").is_none());
}

/// Prints how long things take with 5,000 notes. Run it with
/// `cargo test --release -p nodyn-app -- --ignored --nocapture time_`.
#[test]
#[ignore = "a measurement, not a check"]
fn time_scrolling_thousands_of_notes() {
    let text = format!("With {} at https://a.example/x. ", mention(9)).repeat(4);
    let events: Vec<_> = (0..5000)
        .map(|i| event(i, NOON - i * 7000, &text))
        .collect();
    let start = std::time::Instant::now();
    let (diary, mut screen) = Diary::new(USUAL, &events);
    eprintln!("reading: {:?}", start.elapsed());
    let start = std::time::Instant::now();
    screen.events(diary.view(), []);
    eprintln!("first frame: {:?}", start.elapsed());
    let start = std::time::Instant::now();
    for _ in 0..500 {
        screen.wheel(diary.view(), 120.0);
    }
    eprintln!("each scroll: {:?}", start.elapsed() / 500);
    let start = std::time::Instant::now();
    screen.size.width = 500.0;
    screen.events(diary.view(), []);
    eprintln!("resize: {:?}", start.elapsed());
}
