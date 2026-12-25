use cosmic::iced::core::keyboard::key::Named;
use cosmic::iced::core::widget::operation::focusable;
use cosmic::iced::{Rectangle, Size};

use super::*;
use crate::app::Link;
use crate::follows::tests::{following, person};
use crate::follows::{Follows, Nobody};
use crate::notes::Notes;
use crate::notes::tests::named;
use crate::people::Place;
use crate::people::tests::{event, reader};
use crate::views::{Home, Panel, home};
use crate::widgets::testing::Screen;

/// The smallest window, less libcosmic's header, borders and padding.
const SMALLEST: Size = Size::new(344.0, 390.0);
const WIDE: Size = Size::new(1264.0, 700.0);
const FOLLOWING: Home = Home {
    view: View::Following,
    panel: None,
    selected: None,
    copied: false,
};

/// The main window, with a follow list.
struct Window {
    home: Home,
    people: People,
    notes: Notes,
    follows: Follows,
}

impl Window {
    /// The user, who is person 0, follows this many others.
    fn new(home: Home, count: u32) -> Self {
        let oldest_first: Vec<_> = (1..=count).rev().map(person).collect();
        Self {
            home,
            people: People::default(),
            notes: Notes::new(person(0)),
            follows: following(person(0), &oldest_first),
        }
    }

    async fn with_profiles(home: Home, profiles: &[&str]) -> Self {
        let (_updates, reader) = reader().await;
        let count = u32::try_from(profiles.len()).unwrap();
        let mut window = Self::new(home, count);
        let request = reader.request_saved(vec![0]).unwrap();
        for (number, profile) in (1..).zip(profiles) {
            let profile = event(person(number), 0, 1, profile);
            window.people.add(request, &profile);
        }
        window
    }

    fn view(&self) -> Element<'_, Message> {
        let Self {
            home: state,
            people,
            notes,
            follows,
        } = self;
        home(
            *state,
            person(0),
            &Link::Offline,
            people,
            notes,
            follows,
            None,
        )
    }

    fn shows(&self, screen: &mut Screen, text: &str) -> bool {
        screen.text(self.view(), text).is_some()
    }
}

const NERYS: &str = r#"{"name":"Nerys","nip05":"nerys@example.org","about":"Type\n designer."}"#;
const IFAN: &str = r#"{"name":"Ifan","nip05":"ifan@example.org"}"#;

#[tokio::test]
async fn the_panel_shows_the_count_and_each_identifier() {
    let window = Window::with_profiles(Home::default(), &[NERYS, IFAN, "{}"]).await;
    let mut screen = Screen::new(WIDE);
    let nobody = person(3).short_npub();
    for text in [
        "3",
        "From your follow list",
        "View all",
        "Nerys",
        "nerys@example.org",
        "ifan@example.org",
        &nobody,
    ] {
        assert!(window.shows(&mut screen, text), "{text}");
    }
    assert!(!window.shows(&mut screen, "Type designer."));
}

#[tokio::test]
async fn the_list_shows_the_count_and_each_description_on_one_line() {
    let home = Home {
        selected: Some(person(2)),
        ..FOLLOWING
    };
    let window = Window::with_profiles(home, &[NERYS, IFAN, "{}"]).await;
    let mut screen = Screen::new(WIDE);
    let nobody = person(3).short_npub();
    for text in [
        "3 people in your follow list",
        "Type designer.",
        "ifan@example.org",
        &nobody,
    ] {
        assert!(window.shows(&mut screen, text), "{text}");
    }
    assert!(!window.shows(&mut screen, "nerys@example.org"));
    let window = Window::new(FOLLOWING, 1);
    assert!(window.shows(&mut screen, "1 person in your follow list"));
}

/// So that nothing moves as profiles arrive.
#[tokio::test]
async fn rows_are_the_same_height_with_and_without_a_profile() {
    for view in [View::Notes, View::Following] {
        let home = Home { view, ..FOLLOWING };
        let window = Window::with_profiles(home, &["{}", NERYS, "{}", IFAN, "{}"]).await;
        let mut screen = Screen::new(WIDE);
        screen.events(window.view(), []);
        let names = [
            person(1).short_npub(),
            "Nerys".into(),
            person(3).short_npub(),
            "Ifan".into(),
            person(5).short_npub(),
        ];
        let tops: Vec<f32> = names
            .iter()
            .map(|name| screen.text(window.view(), name).unwrap().y)
            .collect();
        let step = tops[1] - tops[0];
        for pair in tops.windows(2) {
            assert!((pair[1] - pair[0] - step).abs() < 0.1, "{view:?} {tops:?}");
        }
    }
}

#[test]
fn a_selected_profile_shows_beside_the_list_only_if_there_is_room() {
    /// Only above the full list.
    const COUNT: &str = "3 people in your follow list";
    let selected = Home {
        selected: Some(person(2)),
        ..FOLLOWING
    };
    let mut window = Window::new(selected, 3);
    let mut wide = Screen::new(WIDE);
    let mut narrow = Screen::new(Size::new(883.0, 700.0));
    assert!(window.shows(&mut wide, "Latest note") && window.shows(&mut wide, COUNT));
    assert!(!window.shows(&mut wide, "Close"));
    assert!(!window.shows(&mut narrow, "Latest note"));

    // Once pressed, it covers the list in a narrow window.
    window.home.panel = Some(Panel::Profile(person(2)));
    assert!(window.shows(&mut narrow, "Close") && !window.shows(&mut narrow, COUNT));
    assert!(window.shows(&mut wide, COUNT) && !window.shows(&mut wide, "Close"));

    // Account opens over either, and can be closed.
    window.home.panel = Some(Panel::Account);
    for screen in [&mut wide, &mut narrow] {
        assert!(window.shows(screen, "Sign out") && window.shows(screen, "Close"));
    }

    // Beside the notes, a profile can be closed too.
    window.home = Home {
        panel: Some(Panel::Profile(person(2))),
        ..Home::default()
    };
    assert!(window.shows(&mut wide, "Close"));
}

#[tokio::test]
async fn an_empty_list_says_why() {
    let mut window = Window::with_profiles(FOLLOWING, &[NERYS]).await;
    let mut screen = Screen::new(WIDE);
    window.follows.listing.search(" Ifan ".into());
    assert!(window.shows(&mut screen, "Nothing matches “Ifan”."));
    let loading = "Still loading some profiles.";
    assert!(!window.shows(&mut screen, loading));
    let (_updates, reader) = reader().await;
    window
        .people
        .show(Some(&reader), Place::List, vec![person(9)]);
    assert!(window.shows(&mut screen, loading));

    window.follows = Follows::new(person(0));
    assert_eq!(window.follows.nobody(), Some(Nobody::Looking));
    assert!(window.shows(&mut screen, "Looking for your follow list…"));
    window.follows = following(person(0), &[]);
    assert!(window.shows(&mut screen, "You are not following anyone yet."));
}

#[test]
fn page_keys_scroll_only_the_main_area() {
    let window = Window::new(Home::default(), 200);
    let mut screen = Screen::new(WIDE);
    screen.events(window.view(), []);
    let first = person(1).short_npub();
    let before = screen.text(window.view(), &first);
    assert!(before.is_some());
    for key in [Named::PageDown, Named::End] {
        screen.key(window.view(), key);
        assert_eq!(screen.text(window.view(), &first), before);
    }
    let window = Window::new(FOLLOWING, 200);
    screen.key(window.view(), Named::End);
    assert!(window.shows(&mut screen, &person(200).short_npub()));
}

#[test]
fn focus_returns_to_a_row_after_the_list_was_covered() {
    let mut window = Window::new(FOLLOWING, 200);
    let mut screen = Screen::new(SMALLEST);
    screen.events(window.view(), []);
    window.follows.listing.scroll.reveal(person(150));
    let id = Id::new(format!("person-{}", person(150).to_hex()));
    screen.operate(window.view(), focusable::focus(id.clone()));
    let before = screen.focused(window.view());
    assert_eq!(before.as_ref().map(|(id, _)| id), Some(&id));
    let messages = screen.key(window.view(), Named::Enter);
    assert!(
        matches!(&messages[..], [Message::OpenProfile(opened, row), ..]
            if *opened == person(150) && *row == id),
        "{messages:?}"
    );

    window.home.panel = Some(Panel::Profile(person(150)));
    screen.events(window.view(), []);
    window.home.panel = None;
    window.follows.listing.scroll.reveal(person(150));
    screen.operate(
        window.view(),
        crate::widgets::focus_operation(id, list_id()),
    );
    assert_eq!(screen.focused(window.view()), before);
}

#[test]
fn thousands_of_people_show_only_what_is_near_and_say_what_is_seen() {
    let window = Window::new(FOLLOWING, 2000);
    let mut screen = Screen::new(WIDE);
    let messages = screen.events(window.view(), []);
    let seen = messages.iter().find_map(|message| match message {
        Message::PeopleSeen(row) => Some(*row),
        _ => None,
    });
    assert!(seen.is_some_and(|row| row < 15), "{messages:?}");
    assert!(window.shows(&mut screen, &person(2).short_npub()));
    assert!(!window.shows(&mut screen, &person(40).short_npub()));
}

#[tokio::test]
async fn awkward_people_fit_the_smallest_window() {
    let wide = "W".repeat(3000);
    let long = format!(r#"{{"name":"{wide}","nip05":"{wide}@example.org","about":"{wide}"}}"#);
    let arabic = r#"{"name":"عربي مرحبا بكم في هذا المكان الجميل جدا","about":"مرحبا\nبكم"}"#;
    let window = Window::with_profiles(FOLLOWING, &[arabic, &long]).await;
    let mut screen = Screen::new(SMALLEST);
    screen.events(window.view(), []);
    let mut check = |text: &str| {
        let bounds = screen.text(window.view(), text).unwrap();
        assert!(bounds.height < 31.0, "{text} wraps");
        assert!(bounds.is_within(&Rectangle::with_size(SMALLEST)), "{text}");
        assert!(bounds.x + bounds.width <= SMALLEST.width - 24.0, "{text}");
    };
    check("2 people in your follow list");
    for number in [1, 2] {
        let profile = window.people.profile(person(number)).unwrap();
        check(profile.name().unwrap());
        check(&on_one_line(profile.about().unwrap()));
    }
}

/// `cargo test --release -p nodyn-app time_searching -- --ignored --nocapture`
#[tokio::test]
#[ignore = "a measurement"]
async fn time_searching_thousands_of_people() {
    let (_updates, reader) = reader().await;
    let request = reader.request_saved(vec![0]).unwrap();
    let mut window = Window::new(FOLLOWING, 2000);
    let names: Vec<_> = (1..=2000).map(|n| (person(n), "Nerys Pugh")).collect();
    window.people = named(&names, request);
    let mut screen = Screen::new(WIDE);
    for query in ["", "n", "ner", "nobody"] {
        let start = std::time::Instant::now();
        window.follows.listing.search(query.into());
        screen.events(window.view(), []);
        println!("{query:?}: {:?}", start.elapsed());
    }
    window.follows.listing.search(String::new());
    let start = std::time::Instant::now();
    for _ in 0..500 {
        screen.wheel(window.view(), 200.0);
    }
    println!("each scroll step: {:?}", start.elapsed() / 500);
}
