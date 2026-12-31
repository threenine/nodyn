//! Lays the window out and uses it, without a display.

use cosmic::iced::core::keyboard::key::Named;
use cosmic::iced::core::widget::operation::focusable;
use cosmic::iced::{Rectangle, Size, event::Event, mouse};
use cosmic::widget::Id;
use iced_test::selector;
use iced_test::simulator::{Simulator, click};

use nodyn_core::profile::Profile;
use nodyn_core::reader::{
    Connection, RelayAddress, RelayFailure, RelayRole, RelayState, Unavailable,
};

use super::*;
use crate::people::tests::with_open;
use crate::widgets;
use crate::widgets::testing::{Screen, label, settings};

/// The smallest window, less libcosmic's header, borders and padding.
const SMALLEST: Size = Size::new(344.0, 390.0);
const LABELS: [&str; 6] = [
    "Feed",
    "Notes",
    "Following",
    "Followers",
    "Refresh",
    "Account",
];

type Ui<'a> = Simulator<'a, Message, cosmic::Theme, cosmic::Renderer>;

const ACCOUNT_OPEN: Home = Home {
    view: View::Notes,
    panel: Some(Panel::Account),
    selected: None,
    copied: false,
};

fn key(byte: u8) -> PersonKey {
    PersonKey::from_hex(&format!("{byte:02x}").repeat(32)).unwrap()
}

/// The signed-in user. Nothing else is known about them unless a test says so.
fn user() -> PersonKey {
    key(7)
}

/// Nobody's profile has been found.
fn nobody() -> &'static People {
    Box::leak(Box::default())
}

/// No notes have been found.
fn no_notes() -> &'static Notes {
    Box::leak(Box::default())
}

/// No follow list has been found.
fn no_follows() -> &'static Follows {
    Box::leak(Box::default())
}

/// Nothing but this has been found.
fn known(people: &People) -> Known<'_> {
    Known {
        people,
        picture: None,
        pictures: PictureSwitch {
            on: true,
            unsaved: None,
        },
        notes: no_notes(),
        feed: Box::leak(Box::default()),
        follows: no_follows(),
        followers: no_followers(),
        relays: UserRelays {
            listed: &[],
            unavailable: None,
        },
        checking: Box::leak(Box::default()),
    }
}

/// Nobody has been found to follow the user.
fn no_followers() -> &'static Followers {
    Box::leak(Box::default())
}

const NO_FOLLOWERS: &str = "Looking for people who follow you…";
const NO_FOLLOWS: &str = "Looking for your follow list…";

fn ui(size: Size, state: Home, error: Option<&'static str>) -> Ui<'static> {
    Simulator::with_size(
        settings(),
        size,
        home(state, user(), &Link::Refused, known(nobody()), error),
    )
}

fn shows(ui: &mut Ui<'_>, text: &str) -> bool {
    ui.find(label(text)).is_ok()
}

/// Where some text is. Fails if part of it is outside the window.
fn in_window(ui: &mut Ui<'_>, size: Size, text: &str) -> Rectangle {
    let bounds = ui.find(label(text)).unwrap().bounds();
    let window = Rectangle::with_size(size);
    assert!(bounds.is_within(&window), "{text} is cut off: {bounds:?}");
    bounds
}

#[test]
fn the_right_column_needs_a_900px_window() {
    let heading = View::Notes.heading();
    for (width, wide) in [(884.0, true), (883.0, false)] {
        let mut ui = ui(Size::new(width, 700.0), Home::default(), None);
        assert!(shows(&mut ui, heading));
        for text in [NO_FOLLOWS, NO_FOLLOWERS] {
            assert_eq!(shows(&mut ui, text), wide, "{width}");
        }
    }
}

#[test]
fn the_feed_has_the_right_column_too_and_says_why_it_is_empty() {
    for (size, wide) in [(Size::new(884.0, 700.0), true), (SMALLEST, false)] {
        let state = Home {
            view: View::Feed,
            ..Home::default()
        };
        let mut ui = ui(size, state, None);
        assert_eq!(shows(&mut ui, NO_FOLLOWERS), wide);
        // In the feed itself, and in the panel beside it.
        in_window(&mut ui, size, NO_FOLLOWS);
    }
}

#[test]
fn an_open_panel_replaces_the_right_column_or_the_main_area() {
    let heading = View::Notes.heading();
    let mut wide = ui(Size::new(884.0, 700.0), ACCOUNT_OPEN, None);
    assert!(shows(&mut wide, heading) && shows(&mut wide, "Sign out"));
    assert!(!shows(&mut wide, NO_FOLLOWS));

    let mut narrow = ui(Size::new(883.0, 700.0), ACCOUNT_OPEN, None);
    assert!(!shows(&mut narrow, heading) && shows(&mut narrow, "Sign out"));
    narrow.click(label("Close")).unwrap();
    let messages: Vec<_> = narrow.into_messages().collect();
    assert!(
        matches!(messages[..], [Message::ClosePanel]),
        "{messages:?}"
    );
}

#[test]
fn errors_show_with_the_panel_open_or_closed() {
    for state in [Home::default(), ACCOUNT_OPEN] {
        for size in [SMALLEST, Size::new(1264.0, 700.0)] {
            in_window(&mut ui(size, state, Some("Offline.")), size, "Offline.");
        }
    }
}

#[test]
fn toolbar_labels_fit_the_smallest_window() {
    for label in LABELS {
        // Bold when current, which is wider.
        let current = match label {
            "Feed" => View::Feed,
            "Following" => View::Following,
            "Followers" => View::Followers,
            _ => View::Notes,
        };
        let state = Home {
            view: current,
            panel: (label == "Account").then_some(Panel::Account),
            ..Home::default()
        };
        let bounds = in_window(&mut ui(SMALLEST, state, None), SMALLEST, label);

        // Clear of the focus ring, which is 2px inside a button 4px from the toolbar's edge.
        assert!(bounds.x > 6.0 && bounds.x + bounds.width < 70.0, "{label}");

        let mut text = widget::text::caption(label);
        if label != "Refresh" {
            text = text.font(cosmic::font::bold());
        }
        let free: Element<'_, Message> = text.into();
        let mut free: Ui<'_> = Simulator::with_size(settings(), Size::new(500.0, 500.0), free);
        assert_eq!(bounds.size(), free.find(label).unwrap().bounds().size());
    }
}

#[test]
fn account_controls_fit_the_narrowest_window() {
    let size = TALL;
    let mut ui = ui(size, ACCOUNT_OPEN, None);
    for text in ["Copy", "Try again", "Sign in again", "Sign out", "Close"] {
        let bounds = in_window(&mut ui, size, text);
        assert!(bounds.height < 30.0, "{text} wraps");
    }
}

/// Everything that could be too wide, in one profile.
fn awkward() -> [(&'static str, String); 4] {
    let wide = "W".repeat(3000);
    let profile = |name: &str, about: &str| {
        format!(r#"{{"display_name":"{name}","nip05":"{name}@example.org","about":"{about}"}}"#)
    };
    [
        ("long", profile(&wide, &wide)),
        (
            "right to left",
            profile("عربي مرحبا بكم في هذا المكان الجميل جدا", "مرحبا"),
        ),
        (
            "many marks",
            profile(&format!("Z{}", "\\u0301".repeat(90)), "日本語の名前"),
        ),
        ("missing", String::new()),
    ]
}

#[tokio::test]
async fn profiles_fit_the_smallest_window() {
    let person = key(9);
    let size = Size::new(SMALLEST.width, 900.0);
    for (what, profile) in awkward() {
        let long_note = "W".repeat(200);
        let found = with_open(person, &profile, Some((1, &long_note))).await;
        for panel in [Panel::Profile(person), Panel::Account] {
            // The user's own profile is the awkward one in the Account panel.
            let state = Home {
                panel: Some(panel),
                ..Home::default()
            };
            let view = home(state, person, &Link::Offline, known(&found), None);
            let mut ui: Ui<'_> = Simulator::with_size(settings(), size, view);
            let shown = Person {
                key: person,
                profile: found.profile(person),
                whose: Whose::User(None),
            };
            let name = in_window(&mut ui, size, &shown.name());
            // One line of `title4`.
            assert!(name.height < 31.0, "{what}: {name:?}");
            // Clear of the 72px avatar, and inside the panel.
            assert!(name.x > 180.0, "{what}: {name:?}");
            assert!(name.x + name.width <= size.width - 24.0, "{what}: {name:?}");
            for text in ["Copy", "Close", &person.short_npub()] {
                // A long description pushes these down, and the panel scrolls.
                let bounds = ui.find(label(text)).unwrap().bounds();
                assert!(
                    bounds.x + bounds.width <= size.width - 24.0,
                    "{what}: {text}"
                );
                assert!(bounds.height < 31.0, "{what}: {text} wraps");
            }
            if let Some(about) = shown.profile.and_then(Profile::about) {
                let about = ui.find(label(about)).unwrap().bounds();
                assert!(about.x + about.width <= size.width - 24.0, "{what}");
            }
        }
    }
}

#[tokio::test]
async fn a_profile_shows_who_it_is_and_their_latest_note() {
    let size = Size::new(1264.0, 700.0);
    let person = key(9);
    let profile = r#"{"name":"nerys","display_name":"Nerys Pugh","nip05":"nerys@example.org",
        "about":"Type designer.","picture":"https://example.org/nerys.png"}"#;
    let found = with_open(person, profile, Some((1, "It is nearly a g."))).await;
    let state = Home {
        view: View::Following,
        panel: Some(Panel::Profile(person)),
        ..Home::default()
    };
    let show = |state| {
        let view = home(state, user(), &Link::Offline, known(&found), None);
        Simulator::<Message, cosmic::Theme, cosmic::Renderer>::with_size(settings(), size, view)
    };
    let mut ui = show(state);
    for text in [
        "Nerys Pugh",
        "nerys@example.org",
        "Type designer.",
        "It is nearly a g.",
    ] {
        in_window(&mut ui, size, text);
    }
    assert!(!shows(&mut ui, "Sign out") && !shows(&mut ui, "Copied"));
    ui.click(label("Copy")).unwrap();
    let messages: Vec<_> = ui.into_messages().collect();
    assert!(
        matches!(messages[..], [Message::CopyNpub(copied)] if copied == person),
        "{messages:?}"
    );
    let mut copied = show(Home {
        copied: true,
        ..state
    });
    assert!(shows(&mut copied, "Copied") && !shows(&mut copied, "Copy"));
}

#[test]
fn a_person_row_says_which_row_opened_the_profile() {
    let id = Id::new("row-9");
    let person = Person {
        key: key(9),
        profile: None,
        whose: Whose::SomeoneElse(None),
    };
    let size = Size::new(300.0, 60.0);
    let long = "W".repeat(100);
    let row = widgets::person_row(
        person,
        id.clone(),
        long.clone(),
        Some("Follows you"),
        7,
        false,
    );
    let mut ui: Ui<'_> = Simulator::with_size(settings(), size, row);
    let label = in_window(&mut ui, size, "Follows you");
    let line = in_window(&mut ui, size, &long);
    assert!(line.height < 22.0 && line.x + line.width <= label.x);
    // What focus returns to.
    assert!(ui.find(selector::id(id.clone())).is_ok());
    ui.click(key(9).short_npub().as_str()).unwrap();
    let messages: Vec<_> = ui.into_messages().collect();
    assert!(
        matches!(&messages[..], [Message::OpenProfile(opened, row)] if *opened == key(9) && *row == id),
        "{messages:?}"
    );
}

#[test]
fn a_very_short_window_scrolls_to_account() {
    let size = Size::new(SMALLEST.width, 200.0);
    let mut ui = ui(size, Home::default(), None);
    assert!(ui.find(label("Account")).unwrap().bounds().y > size.height);
    // Near the bottom of the toolbar.
    ui.point_at((40.0, 170.0));
    ui.simulate([Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Pixels { x: 0.0, y: -500.0 },
    })]);
    ui.simulate(click());
    let messages: Vec<_> = ui.into_messages().collect();
    assert!(
        matches!(messages[..], [Message::OpenAccount]),
        "{messages:?}"
    );
}

fn is_message_for(label: &str, message: &Message) -> bool {
    match label {
        "Feed" => matches!(message, Message::Show(View::Feed)),
        "Notes" => matches!(message, Message::Show(View::Notes)),
        "Following" => matches!(message, Message::Show(View::Following)),
        "Followers" => matches!(message, Message::Show(View::Followers)),
        "Refresh" => matches!(message, Message::Refresh),
        "Account" => matches!(message, Message::OpenAccount),
        _ => false,
    }
}

#[test]
fn toolbar_items_work_by_click() {
    for label in LABELS {
        // Narrow, so that each label is only in the toolbar.
        let mut ui = ui(SMALLEST, Home::default(), None);
        ui.click(label).unwrap();
        let messages: Vec<_> = ui.into_messages().collect();
        assert!(
            matches!(&messages[..], [message] if is_message_for(label, message)),
            "{label}: {messages:?}"
        );
    }
}

fn keyboard_view(state: Home) -> Element<'static, Message> {
    home(state, user(), &Link::Offline, known(nobody()), None)
}

#[test]
fn toolbar_items_work_by_tab_and_enter() {
    let mut screen = Screen::new(SMALLEST);
    let view = || keyboard_view(Home::default());
    for label in LABELS {
        screen.operate(view(), focusable::focus_next());
        let messages = screen.key(view(), Named::Enter);
        assert!(
            matches!(&messages[..], [message] if is_message_for(label, message)),
            "{label}: {messages:?}"
        );
    }
}

#[test]
fn focus_survives_a_resize_and_a_panel_closing() {
    let account = widgets::account_button();
    let (narrow, wide) = (SMALLEST, Size::new(1264.0, 700.0));
    let mut screen = Screen::new(narrow);
    screen.operate(
        keyboard_view(ACCOUNT_OPEN),
        focusable::focus(account.clone()),
    );
    for (size, state) in [
        (narrow, Home::default()),
        (wide, Home::default()),
        (wide, ACCOUNT_OPEN),
        (narrow, ACCOUNT_OPEN),
    ] {
        screen.size = size;
        let focused = screen.focused(keyboard_view(state)).map(|(id, _)| id);
        assert_eq!(focused.as_ref(), Some(&account), "{size:?}");
    }
}

fn relay(address: &str, role: RelayRole, connection: Connection) -> RelayState {
    RelayState {
        address: RelayAddress::parse(address).unwrap(),
        role,
        connection,
        results: 0,
        failure: None,
    }
}

fn account_with(size: Size, listed: &[RelayState], unavailable: Option<Unavailable>) -> Ui<'_> {
    let relays = UserRelays {
        listed,
        unavailable,
    };
    let known = Known {
        relays,
        ..known(nobody())
    };
    let view = home(ACCOUNT_OPEN, user(), &Link::Offline, known, None);
    Simulator::with_size(settings(), size, view)
}

/// As narrow as the window gets, but tall enough for the whole panel.
const TALL: Size = Size::new(SMALLEST.width, 1200.0);

#[test]
fn the_account_panel_lists_relays_with_their_role_and_state() {
    let long = format!("wss://{}.example/path", "relay-".repeat(30));
    let (both, connected) = (RelayRole::Both, Connection::Connected);
    let failed = |failure| RelayState {
        failure: Some(failure),
        ..relay("wss://a.example", both, connected)
    };
    let refused = RelayFailure::Refused("Visit evil.example".into());
    for (state, [address, role, condition]) in [
        (
            relay("wss://a.example", both, connected),
            ["a.example", "Read and write", "Connected"],
        ),
        // Not encrypted, so it says so.
        (
            relay("ws://b.example", RelayRole::Read, Connection::Connecting),
            ["ws://b.example", "Read", "Connecting…"],
        ),
        (
            relay(&long, RelayRole::Write, Connection::Disconnected),
            [
                &long["wss://".len()..],
                "Write",
                "Not connected. Nodyn will keep trying.",
            ],
        ),
        (
            failed(RelayFailure::TimedOut),
            [
                "a.example",
                "Read and write",
                "Connected, but not answering.",
            ],
        ),
        (
            failed(refused),
            [
                "a.example",
                "Read and write",
                "Connected, but it refused the last request.",
            ],
        ),
        // It has reconnected since.
        (
            failed(RelayFailure::Disconnected),
            ["a.example", "Read and write", "Connected"],
        ),
    ] {
        let listed = [state];
        let mut ui = account_with(TALL, &listed, None);
        for text in [address, role, condition] {
            in_window(&mut ui, TALL, text);
        }
    }
}

#[test]
fn the_account_panel_says_why_there_are_no_relays() {
    for (why, text) in [
        (None, "Looking for your relay list…"),
        (
            Some(Unavailable::NoRelayList),
            "Nodyn could not find a relay list for your profile.",
        ),
        (
            Some(Unavailable::NoUsableRelays),
            "Your relay list has no address in it that Nodyn can use.",
        ),
        (
            Some(Unavailable::SignInRelaysUnreachable),
            "Nodyn could not look for your relay list, because the relays you signed in with \
             could not be reached.",
        ),
    ] {
        in_window(&mut account_with(TALL, &[], why), TALL, text);
    }
}

#[test]
fn the_account_panel_explains_changing_a_profile_and_signing_out() {
    let mut ui = account_with(TALL, &[], None);
    for text in [
        "To change your profile, use your Diogel signer app.",
        "Removes this sign-in, and everything Nodyn saved from your relays and the pictures it \
         saved, from this computer. Your notes stay on your relays.",
    ] {
        in_window(&mut ui, TALL, text);
    }
}

#[test]
fn many_relays_make_the_account_panel_scroll() {
    let listed: Vec<_> = (0..30)
        .map(|n| {
            let address = format!("wss://relay-{n}.example");
            relay(&address, RelayRole::Both, Connection::Connected)
        })
        .collect();
    let mut ui = account_with(SMALLEST, &listed, None);
    let last = ui.find(label("relay-29.example")).unwrap().bounds();
    let sign_out = ui.find(label("Sign out")).unwrap().bounds();
    assert!(last.height > 0.0 && last.y > SMALLEST.height && sign_out.y > last.y);
}

#[test]
fn the_signer_is_mentioned_once_and_not_while_connecting_at_startup() {
    const LINE: &str = "Your signer cannot be reached, so Nodyn cannot sign. Reading still works.";
    let wide = Size::new(1264.0, 700.0);
    let shown = |link: &'static Link, state| {
        let view = home(state, user(), link, known(nobody()), None);
        let mut ui: Ui<'_> = Simulator::with_size(settings(), wide, view);
        shows(&mut ui, LINE)
    };
    for view in [View::Feed, View::Notes, View::Following, View::Followers] {
        let state = Home {
            view,
            ..Home::default()
        };
        assert!(shown(&Link::Offline, state));
        assert!(shown(&Link::Reconnecting { again: true }, state));
        assert!(!shown(&Link::Reconnecting { again: false }, state));
        // The panel says it instead.
        let panel = Some(Panel::Account);
        assert!(!shown(&Link::Offline, Home { panel, ..state }));
    }
}

#[test]
fn the_account_panel_has_a_switch_for_other_peoples_pictures() {
    const SWITCH: &str = "Show other people's profile pictures";
    for (size, on) in [(TALL, true), (Size::new(1264.0, 1200.0), false)] {
        let show = |unsaved| {
            let known = Known {
                pictures: PictureSwitch { on, unsaved },
                ..known(nobody())
            };
            let view = home(ACCOUNT_OPEN, user(), &Link::Offline, known, None);
            Ui::with_size(settings(), size, view)
        };
        let mut ui = show(None);
        in_window(&mut ui, size, SWITCH);
        in_window(&mut ui, size, "Sign out");
        ui.click(label(SWITCH)).unwrap();
        let messages: Vec<_> = ui.into_messages().collect();
        assert!(
            messages
                .iter()
                .any(|message| matches!(message, Message::ShowPictures(to) if *to != on)),
            "{messages:?}"
        );
        let why = "This choice could not be saved, so it lasts only until Nodyn closes. No room.";
        assert!(!shows(&mut show(None), why));
        in_window(&mut show(Some("No room.")), size, why);
    }
}
