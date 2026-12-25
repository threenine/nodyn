//! Lays the window out and uses it, without a display.

use cosmic::iced::core::renderer::Headless;
use cosmic::iced::core::widget::operation::{Operation, Outcome, focusable};
use cosmic::iced::core::{Settings, clipboard, keyboard::key::Named};
use cosmic::iced::{Rectangle, Size, event::Event, futures::executor::block_on, mouse};
use cosmic::widget::Id;
use iced_test::runtime::{UserInterface, user_interface::Cache};
use iced_test::selector;
use iced_test::simulator::{Simulator, click, tap_key};

use nodyn_core::profile::Profile;

use super::*;
use crate::people::tests::with_open;
use crate::widgets;

/// The smallest window, less libcosmic's header, borders and padding.
const SMALLEST: Size = Size::new(344.0, 390.0);
const LABELS: [&str; 5] = ["Notes", "Following", "Followers", "Refresh", "Account"];

type Ui<'a> = Simulator<'a, Message, cosmic::Theme, cosmic::Renderer>;

const ACCOUNT_OPEN: Home = Home {
    view: View::Notes,
    panel: Some(Panel::Account),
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

fn settings() -> Settings {
    Settings {
        fonts: theme::FONTS.map(Into::into).to_vec(),
        default_font: cosmic::iced::Font::with_name(theme::FONT_FAMILY),
        ..Settings::default()
    }
}

fn ui(size: Size, state: Home, error: Option<&'static str>) -> Ui<'static> {
    Simulator::with_size(
        settings(),
        size,
        home(state, user(), &Link::Refused, nobody(), error),
    )
}

fn shows(ui: &mut Ui<'_>, text: &str) -> bool {
    ui.find(text).is_ok()
}

/// Where some text is. Fails if part of it is outside the window.
fn in_window(ui: &mut Ui<'_>, size: Size, text: &str) -> Rectangle {
    let bounds = ui.find(text).unwrap().bounds();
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
        for list in [View::Following, View::Followers] {
            assert_eq!(shows(&mut ui, list.placeholder()), wide, "{width}");
        }
    }
}

#[test]
fn an_open_panel_replaces_the_right_column_or_the_main_area() {
    let heading = View::Notes.heading();
    let mut wide = ui(Size::new(884.0, 700.0), ACCOUNT_OPEN, None);
    assert!(shows(&mut wide, heading) && shows(&mut wide, "Sign out"));
    assert!(!shows(&mut wide, View::Following.placeholder()));

    let mut narrow = ui(Size::new(883.0, 700.0), ACCOUNT_OPEN, None);
    assert!(!shows(&mut narrow, heading) && shows(&mut narrow, "Sign out"));
    narrow.click("Close").unwrap();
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
            "Following" => View::Following,
            "Followers" => View::Followers,
            _ => View::Notes,
        };
        let state = Home {
            view: current,
            panel: (label == "Account").then_some(Panel::Account),
            copied: false,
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
    let size = Size::new(SMALLEST.width, 700.0);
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
        let known = with_open(person, &profile, Some((1, &long_note))).await;
        for panel in [Panel::Profile(person), Panel::Account] {
            // The user's own profile is the awkward one in the Account panel.
            let state = Home {
                panel: Some(panel),
                ..Home::default()
            };
            let view = home(state, person, &Link::Offline, &known, None);
            let mut ui: Ui<'_> = Simulator::with_size(settings(), size, view);
            let shown = Person {
                key: person,
                profile: known.profile(person),
                own: true,
            };
            let name = in_window(&mut ui, size, &shown.name());
            // One line of `title4`.
            assert!(name.height < 31.0, "{what}: {name:?}");
            // Clear of the 72px avatar, and inside the panel.
            assert!(name.x > 180.0, "{what}: {name:?}");
            assert!(name.x + name.width <= size.width - 24.0, "{what}: {name:?}");
            for text in ["Copy", "Close", &person.short_npub()] {
                // A long description pushes these down, and the panel scrolls.
                let bounds = ui.find(text).unwrap().bounds();
                assert!(
                    bounds.x + bounds.width <= size.width - 24.0,
                    "{what}: {text}"
                );
                assert!(bounds.height < 31.0, "{what}: {text} wraps");
            }
            if let Some(about) = shown.profile.and_then(Profile::about) {
                let about = ui.find(about).unwrap().bounds();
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
    let known = with_open(person, profile, Some((1, "It is nearly a g."))).await;
    let state = Home {
        view: View::Following,
        panel: Some(Panel::Profile(person)),
        copied: false,
    };
    let show = |state| {
        let view = home(state, user(), &Link::Offline, &known, None);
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
    ui.click("Copy").unwrap();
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
        own: false,
    };
    let size = Size::new(300.0, 60.0);
    let long = "W".repeat(100);
    let row = widgets::person_row(person, id.clone(), &long, Some("Follows you"));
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
    assert!(ui.find("Account").unwrap().bounds().y > size.height);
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

/// The window with keyboard focus, which `Simulator` cannot move.
struct Keyboard {
    renderer: cosmic::Renderer,
    cache: Cache,
}

impl Keyboard {
    fn new() -> Self {
        let Settings {
            default_font,
            default_text_size,
            ..
        } = settings();
        let renderer = block_on(<cosmic::Renderer as Headless>::new(
            default_font,
            default_text_size,
            None,
        ));
        Self {
            renderer: renderer.unwrap(),
            cache: Cache::default(),
        }
    }

    fn with<T>(
        &mut self,
        size: Size,
        state: Home,
        use_it: impl FnOnce(
            &mut UserInterface<'_, Message, cosmic::Theme, cosmic::Renderer>,
            &mut cosmic::Renderer,
        ) -> T,
    ) -> T {
        let view = home(state, user(), &Link::Offline, nobody(), None);
        let cache = std::mem::take(&mut self.cache);
        let mut ui = UserInterface::build(view, size, cache, &mut self.renderer);
        let result = use_it(&mut ui, &mut self.renderer);
        self.cache = ui.into_cache();
        result
    }

    /// Runs an operation, and any that follow from it, as the app would.
    fn operate(&mut self, size: Size, state: Home, operation: impl Operation<()> + 'static) {
        self.with(size, state, |ui, renderer| {
            let mut next: Option<Box<dyn Operation<()>>> = Some(Box::new(operation));
            while let Some(mut operation) = next.take() {
                ui.operate(renderer, operation.as_mut());
                if let Outcome::Chain(chained) = operation.finish() {
                    next = Some(chained);
                }
            }
        });
    }

    /// What Tab does.
    fn tab(&mut self, size: Size, state: Home) {
        self.operate(size, state, focusable::focus_next());
    }

    fn enter(&mut self, size: Size, state: Home) -> Vec<Message> {
        self.with(size, state, |ui, renderer| {
            let mut messages = Vec::new();
            let _ = ui.update(
                &tap_key(Named::Enter, None).collect::<Vec<_>>(),
                mouse::Cursor::Unavailable,
                renderer,
                &mut clipboard::Null,
                &mut messages,
            );
            messages
        })
    }

    fn focused(&mut self, size: Size, state: Home) -> Option<Id> {
        self.with(size, state, |ui, renderer| {
            let mut find = selector::Selector::find(selector::is_focused());
            ui.operate(
                renderer,
                &mut cosmic::iced::core::widget::operation::black_box(&mut find),
            );
            match find.finish() {
                Outcome::Some(Some(selector::Target::Focusable { id, .. })) => id,
                _ => None,
            }
        })
    }
}

#[test]
fn toolbar_items_work_by_tab_and_enter() {
    let mut keyboard = Keyboard::new();
    for label in LABELS {
        keyboard.tab(SMALLEST, Home::default());
        let messages = keyboard.enter(SMALLEST, Home::default());
        assert!(
            matches!(&messages[..], [message] if is_message_for(label, message)),
            "{label}: {messages:?}"
        );
    }
}

#[test]
fn focus_survives_a_resize_and_a_panel_closing() {
    let account = widgets::account_button();
    let mut keyboard = Keyboard::new();
    let (narrow, wide) = (SMALLEST, Size::new(1264.0, 700.0));

    keyboard.operate(narrow, ACCOUNT_OPEN, focusable::focus(account.clone()));
    for (size, state) in [
        (narrow, Home::default()),
        (wide, Home::default()),
        (wide, ACCOUNT_OPEN),
        (narrow, ACCOUNT_OPEN),
    ] {
        assert_eq!(
            keyboard.focused(size, state).as_ref(),
            Some(&account),
            "{size:?}"
        );
    }
}
