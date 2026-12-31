use cosmic::iced::core::keyboard::key::Named;
use cosmic::iced::core::widget::operation::focusable;
use cosmic::iced::{Rectangle, Size};

use nodyn_core::reader::{RelayFailure, RelayState};

use super::*;
use crate::app::Link;
use crate::checking::{Checking, tests as checking};
use crate::followers::Followers;
use crate::followers::tests::followed_by;
use crate::follows::tests::{following, person};
use crate::follows::{Follows, Nobody};
use crate::notes::Notes;
use crate::notes::tests::named;
use crate::people::Place;
use crate::people::tests::{event, reader};
use crate::views::{Home, Known, Panel, PictureSwitch, home};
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
    picture: Option<Handle>,
    notes: Notes,
    follows: Follows,
    followers: Followers,
    checking: Checking,
    relays: Vec<RelayState>,
}

impl Window {
    /// The user, who is person 0, follows this many others.
    fn new(home: Home, count: u32) -> Self {
        let oldest_first: Vec<_> = (1..=count).rev().map(person).collect();
        Self {
            home,
            people: People::default(),
            picture: None,
            notes: Notes::new(person(0)),
            follows: following(person(0), &oldest_first),
            followers: Followers::default(),
            checking: Checking::default(),
            relays: Vec::new(),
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
            picture,
            notes,
            follows,
            followers,
            checking,
            relays,
        } = self;
        home(
            *state,
            person(0),
            &Link::Offline,
            Known {
                feed: Box::leak(Box::default()),
                people,
                picture: picture.as_ref(),
                pictures: PictureSwitch {
                    on: true,
                    unsaved: None,
                },
                notes,
                follows,
                followers,
                relays: crate::views::UserRelays {
                    listed: relays,
                    unavailable: None,
                },
                checking,
            },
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
        Message::PeopleSeen(View::Following, rows) => Some(rows.end),
        _ => None,
    });
    assert!(seen.is_some_and(|end| end < 16), "{messages:?}");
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

const FOLLOWERS: Home = Home {
    view: View::Followers,
    ..FOLLOWING
};

impl Window {
    /// Followed by these people too. The labels are as the app sets them.
    fn followed_by(mut self, people: &[PersonKey], relays: usize, checked: usize) -> Self {
        self.followers = followed_by(people, relays, checked);
        self.followers.arrange(&self.follows, &self.people);
        self.followers.listing.mark(self.follows.people().cloned());
        let all = self.followers.all().clone();
        self.follows.listing.mark(Some(all));
        self
    }
}

#[tokio::test]
async fn followers_say_how_many_relays_were_checked() {
    let two = [person(1), person(2)];
    for (home, checked, relays, texts) in [
        (
            Home::default(),
            4,
            4,
            ["2", "Found on your 4 relays. There may be more."],
        ),
        (
            Home::default(),
            3,
            4,
            ["2", "Found on 3 of your 4 relays. There may be more."],
        ),
        (
            Home::default(),
            1,
            1,
            ["2", "Found on your relay. There may be more."],
        ),
        (
            Home::default(),
            0,
            4,
            ["2", "Found earlier. Your relays could not be reached."],
        ),
        (
            FOLLOWERS,
            4,
            4,
            ["2 found on your 4 relays", "You do not follow"],
        ),
        (
            FOLLOWERS,
            3,
            4,
            ["2 found on 3 of your 4 relays", "Everyone"],
        ),
        (FOLLOWERS, 0, 4, ["2 found earlier", "Everyone"]),
    ] {
        let window = Window::new(home, 0).followed_by(&two, relays, checked);
        let mut screen = Screen::new(WIDE);
        for text in texts {
            assert!(window.shows(&mut screen, text), "{text}");
        }
    }
    for (relays, checked, text) in [
        (
            4,
            4,
            "Nobody found on your 4 relays. You may have followers on others.",
        ),
        (4, 0, "Your relays could not be reached."),
        (
            0,
            0,
            "None of the relays in your relay list are for reading.",
        ),
    ] {
        for home in [Home::default(), FOLLOWERS] {
            let window = Window::new(home, 1).followed_by(&[], relays, checked);
            assert!(window.shows(&mut Screen::new(WIDE), text), "{text}");
        }
    }
}

#[tokio::test]
async fn labels_and_filters_say_who_follows_whom() {
    // The user follows 1 and 2, and is followed by 2 and 3.
    let known = async |home| {
        let window = Window::with_profiles(home, &[NERYS, IFAN]).await;
        window.followed_by(&[person(2), person(3)], 1, 1)
    };
    let mut screen = Screen::new(WIDE);
    let window = known(Home::default()).await;
    assert!(window.shows(&mut screen, "Follows you") && window.shows(&mut screen, "You follow"));

    // With someone else's profile beside the list, so that names are only in the list.
    let beside = |home| Home {
        selected: Some(person(9)),
        ..home
    };
    let stranger = person(3).short_npub();
    let mut window = known(beside(FOLLOWING)).await;
    let mut screen = Screen::new(WIDE);
    assert!(window.shows(&mut screen, "Nerys") && window.shows(&mut screen, "Ifan"));
    window.follows.listing.show(Filter::Marked);
    assert!(!window.shows(&mut screen, "Nerys") && window.shows(&mut screen, "Ifan"));
    // The search is within the filter.
    window.follows.listing.search("nerys".into());
    assert!(window.shows(&mut screen, "Nothing matches “nerys”."));
    window.follows.listing.show(Filter::Everyone);
    assert!(window.shows(&mut screen, "Nerys"));

    let mut window = known(beside(FOLLOWERS)).await;
    let mut screen = Screen::new(WIDE);
    assert!(window.shows(&mut screen, "Ifan") && window.shows(&mut screen, &stranger));
    window.followers.listing.show(Filter::Unmarked);
    assert!(!window.shows(&mut screen, "Ifan") && window.shows(&mut screen, &stranger));

    // It is not known whom the user follows.
    window.followers.listing.mark(None);
    assert!(window.shows(&mut screen, "Ifan") && !window.shows(&mut screen, "Everyone"));

    let mut window = Window::new(FOLLOWERS, 1).followed_by(&[person(1)], 1, 1);
    window.followers.listing.show(Filter::Unmarked);
    assert!(window.shows(&mut screen, "You follow everyone found so far."));
    let mut window = Window::new(FOLLOWING, 1).followed_by(&[], 1, 1);
    window.follows.listing.show(Filter::Marked);
    let nobody = "Nobody you follow has been found following you.";
    assert!(window.shows(&mut screen, nobody));
}

#[test]
fn a_profile_says_who_follows_whom() {
    for (number, relation) in [
        (1, Some("You follow this person.")),
        (2, Some("You follow each other.")),
        (3, Some("Follows you. You do not follow them.")),
        (4, None),
        (0, None),
    ] {
        let home = Home {
            panel: Some(Panel::Profile(person(number))),
            ..Home::default()
        };
        let mut window = Window::new(home, 2).followed_by(&[person(2), person(3)], 1, 1);
        let mut screen = Screen::new(WIDE);
        for text in [
            "You follow this person.",
            "You follow each other.",
            "Follows you. You do not follow them.",
        ] {
            let expected = relation == Some(text);
            assert_eq!(window.shows(&mut screen, text), expected, "{number} {text}");
        }
        window.follows = Follows::new(person(0));
        let expected = [2, 3].contains(&number);
        assert_eq!(window.shows(&mut screen, "Follows you."), expected);
    }
}

#[test]
fn followers_fit_the_smallest_window() {
    let people: Vec<_> = (1..=50).map(person).collect();
    let window = Window::new(FOLLOWERS, 50).followed_by(&people, 4, 3);
    let mut screen = Screen::new(SMALLEST);
    screen.events(window.view(), []);
    for text in [
        "50 found on 3 of your 4 relays",
        "Everyone",
        "You do not follow",
        &person(1).short_npub(),
        "You follow",
    ] {
        let bounds = screen.text(window.view(), text).unwrap();
        assert!(bounds.height < 31.0, "{text} wraps");
        assert!(bounds.x + bounds.width <= SMALLEST.width - 12.0, "{text}");
        assert!(bounds.is_within(&Rectangle::with_size(SMALLEST)), "{text}");
    }
}

#[test]
fn the_app_hears_when_the_pointer_is_over_followers() {
    use cosmic::iced::{Point, event::Event, mouse};
    for (home, over, elsewhere) in [
        // Beside the notes, followers are at the bottom right.
        (Home::default(), (1000.0, 600.0), (1000.0, 100.0)),
        (FOLLOWERS, (400.0, 400.0), (1000.0, 400.0)),
    ] {
        let window = Window::new(home, 5).followed_by(&[person(1), person(2)], 1, 1);
        let mut screen = Screen::new(WIDE);
        for (at, expected) in [(over, true), (elsewhere, false)] {
            let position = Point::new(at.0, at.1);
            screen.cursor = mouse::Cursor::Available(position);
            let moved = Event::Mouse(mouse::Event::CursorMoved { position });
            let messages = screen.events(window.view(), [moved]);
            let heard = messages.iter().find_map(|message| match message {
                Message::PointAtFollowers(is) => Some(*is),
                _ => None,
            });
            assert_eq!(heard, Some(expected), "{home:?}");
        }
    }
}

#[tokio::test]
async fn a_refresh_shows_in_place_of_the_count() {
    for size in [SMALLEST, WIDE] {
        let mut window = Window::new(FOLLOWING, 2);
        let mut screen = Screen::new(size);
        window.relays = checking::write_relays(4);
        let count = "2 people in your follow list";
        let row = |window: &Window, screen: &mut Screen| {
            screen.text(window.view(), &person(1).short_npub()).unwrap()
        };
        assert!(window.shows(&mut screen, count));
        let before = row(&window, &mut screen);
        window.checking = checking::running(&window.relays, &[]).await;
        assert!(window.shows(&mut screen, "Checking 4 relays"));
        assert!(!window.shows(&mut screen, count));
        assert_eq!(row(&window, &mut screen), before);

        let failed = vec![Err(RelayFailure::Unreachable); 4];
        window.checking = checking::finished(&window.relays, &failed, None).await;
        assert!(window.shows(&mut screen, count));
        // The signer in these tests cannot be reached either.
        let both = "Your relays and your signer could not be reached. This list was saved on \
                    this computer.";
        assert!(window.shows(&mut screen, both));
    }
}

const MAGENTA: [u8; 3] = [255, 0, 255];

#[test]
fn the_users_picture_shows_wherever_they_do_and_for_nobody_else() {
    let side = nodyn_core::picture::Picture::SIZE;
    let plain = [255, 0, 255, 255].repeat(256 * 256);
    let mut window = Window::new(Home::default(), 3);
    // Someone can follow themselves.
    let everyone: Vec<_> = (0..=3).map(person).collect();
    window.follows = following(person(0), &everyone);
    window.picture = Some(Handle::from_rgba(side, side, plain));
    let mut screen = Screen::new(WIDE);
    let with = |view, panel| Home {
        view,
        panel,
        ..Home::default()
    };
    for (home, sizes) in [
        // The toolbar, and the panel with the list.
        (with(View::Notes, None), &[32, 36][..]),
        (with(View::Following, None), &[32, 36, 36]),
        (with(View::Notes, Some(Panel::Account)), &[32, 72]),
        (
            with(View::Notes, Some(Panel::Profile(person(0)))),
            &[32, 72],
        ),
        // Somebody else.
        (with(View::Notes, Some(Panel::Profile(person(1)))), &[32]),
    ] {
        window.home = home;
        // This one still has its corners, so it fills each avatar's square.
        let expected: usize = sizes.iter().map(|size| size * size).sum();
        assert_eq!(
            screen.count_pixels(window.view(), MAGENTA),
            expected,
            "{home:?}"
        );
    }

    // The dots are back once there is none.
    let picture = window.picture.take();
    window.home = with(View::Following, None);
    assert_eq!(screen.count_pixels(window.view(), MAGENTA), 0);
    window.picture = picture;
    assert!(screen.count_pixels(window.view(), MAGENTA) > 0);
}

/// A plain picture as the reader sends it for someone else, still with its corners.
fn plain() -> Handle {
    let side = nodyn_core::picture::Picture::SMALL;
    let pixels = [255, 0, 255, 255].repeat(side as usize * side as usize);
    Handle::from_rgba(side, side, pixels)
}

#[test]
fn other_peoples_pictures_show_wherever_they_do_and_move_nothing() {
    let with = |view, panel, selected| Home {
        view,
        panel,
        selected,
        ..Home::default()
    };
    let narrow = Size::new(600.0, 700.0);
    for (size, home, sizes) in [
        // Both panels.
        (WIDE, with(View::Notes, None, None), &[36, 36][..]),
        // The full list, and the profile beside it.
        (
            WIDE,
            with(View::Following, None, Some(person(2))),
            &[36, 72],
        ),
        (
            WIDE,
            with(View::Followers, None, Some(person(2))),
            &[36, 72],
        ),
        (narrow, with(View::Following, None, Some(person(2))), &[36]),
        (narrow, with(View::Followers, None, None), &[36]),
        (
            narrow,
            with(View::Notes, Some(Panel::Profile(person(2))), None),
            &[72],
        ),
        (narrow, with(View::Notes, Some(Panel::Account), None), &[]),
    ] {
        let mut window = Window::new(home, 3);
        window.followers = followed_by(&[1, 2, 3].map(person), 1, 1);
        let mut screen = Screen::new(size);
        let name = person(3).short_npub();
        let before = screen.text(window.view(), &name);
        assert_eq!(screen.count_pixels(window.view(), MAGENTA), 0);

        window.people.set_picture(vec![person(2)], Some(&plain()));
        let expected: usize = sizes.iter().map(|size| size * size).sum();
        let count = screen.count_pixels(window.view(), MAGENTA);
        assert_eq!(count, expected, "{home:?}");
        assert_eq!(screen.text(window.view(), &name), before);

        window.people.set_picture(vec![person(2)], None);
        assert_eq!(screen.count_pixels(window.view(), MAGENTA), 0);
    }
}

/// `cargo test --release -p nodyn-app -- --ignored --nocapture time_`.
#[test]
#[ignore = "a measurement, not a check"]
fn time_scrolling_past_thousands_of_pictures() {
    let mut window = Window::new(FOLLOWING, 2000);
    let mut screen = Screen::new(WIDE);
    let side = nodyn_core::picture::Picture::SMALL;
    let pixels = side as usize * side as usize * 4;
    for step in 0..2_u32 {
        let start = std::time::Instant::now();
        for turn in 0..200_u32 {
            if step == 1 {
                // New ones for about as many as come into view.
                for n in 0..2 {
                    let shade = (turn % 250).to_le_bytes()[0];
                    let picture = Handle::from_rgba(side, side, vec![shade; pixels]);
                    let who = person(turn * 2 + n + 12);
                    window.people.set_picture(vec![who], Some(&picture));
                }
            }
            screen.wheel(window.view(), 120.0);
            screen.count_pixels(window.view(), MAGENTA);
        }
        let with = ["without", "with"][step as usize];
        eprintln!(
            "each scroll drawn {with} pictures: {:?}",
            start.elapsed() / 200
        );
        window.follows.listing.scroll.to_top();
    }
}
