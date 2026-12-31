use std::cell::Cell;

use cosmic::iced::core::widget::operation::focusable;
use cosmic::iced::mouse::{Button, Event as Mouse};
use cosmic::widget;

use super::*;
use crate::widgets::testing::Screen;

const SIZE: Size = Size::new(300.0, 400.0);

/// Rows of different heights. Each key is the row's number, and odd ones wrap.
struct Model {
    keys: Vec<u32>,
    scroll: Scroll<u32>,
    /// How many rows have been made.
    made: Cell<usize>,
    /// Added to the height of every row.
    extra: f32,
}

#[derive(Debug, Clone, PartialEq)]
enum Message {
    Seen(Range<usize>),
    Pressed(u32),
}

impl Model {
    fn new(keys: impl IntoIterator<Item = u32>) -> Self {
        Self {
            keys: keys.into_iter().collect(),
            scroll: Scroll::default(),
            made: Cell::new(0),
            extra: 0.0,
        }
    }

    fn view(&self) -> LongList<'_, u32, Message> {
        let row = |index: usize| {
            self.made.set(self.made.get() + 1);
            let key = self.keys[index];
            #[allow(clippy::cast_precision_loss)]
            let extra = self.extra + (key % 7) as f32 * 20.0;
            widget::Column::new()
                .push(widget::text::body(format!("Row {key}")))
                .push_maybe((key % 2 == 1).then(|| widget::text::body("several words ".repeat(9))))
                .push(
                    widget::button::text("Press")
                        .id(Id::new(format!("press-{key}")))
                        .on_press(Message::Pressed(key)),
                )
                .push(widget::Space::new().height(extra))
                .into()
        };
        LongList::new(
            Id::new("list"),
            &self.scroll,
            self.keys.len(),
            |index| self.keys[index],
            row,
        )
        .headings(|index| self.keys[index] >= 1_000_000)
        .on_view(Message::Seen)
    }

    /// The top edge of a row, if it is laid out.
    fn top(&self, screen: &mut Screen, key: u32) -> Option<f32> {
        screen
            .text(self.view(), &format!("Row {key}"))
            .map(|bounds| bounds.y)
    }

    /// The first row whose text starts in view, and its top edge.
    fn first(&self, screen: &mut Screen) -> (u32, f32) {
        self.keys
            .iter()
            .filter_map(|key| Some((*key, self.top_if_near(screen, *key)?)))
            .find(|(_, y)| *y >= 0.0)
            .unwrap()
    }

    /// Avoids looking through a long list for each key.
    fn top_if_near(&self, screen: &mut Screen, key: u32) -> Option<f32> {
        let near = self
            .scroll
            .0
            .borrow()
            .anchor
            .as_ref()
            .map_or(0, |a| a.index);
        let index = self.keys.iter().position(|k| *k == key)?;
        (index.abs_diff(near) < 20)
            .then(|| self.top(screen, key))
            .flatten()
    }
}

#[test]
fn only_rows_near_the_view_are_made() {
    let model = Model::new(0..5000);
    let mut screen = Screen::new(SIZE);
    assert_eq!(model.top(&mut screen, 0), Some(0.0));
    assert!(model.made.get() < 20, "{}", model.made.get());

    for key in [Named::End, Named::Home, Named::PageDown] {
        model.made.set(0);
        screen.key(model.view(), key);
        // Once for the view, and once after scrolling.
        assert!(model.made.get() < 40, "{key:?}: {}", model.made.get());
    }
}

#[test]
fn every_row_is_reached_by_scrolling_and_none_overlap() {
    let model = Model::new(0..60);
    let mut screen = Screen::new(SIZE);
    let mut next = 0;
    let mut last = None;
    for _ in 0..400 {
        if let Some(top) = model.top(&mut screen, next)
            && top < SIZE.height
        {
            next += 1;
        }
        let first = model.first(&mut screen);
        if last == Some(first) {
            break;
        }
        last = Some(first);
        screen.wheel(model.view(), 50.0);
    }
    assert_eq!(next, 60);
    // The last row ends at the bottom of the view.
    let bottom = screen.with(model.view(), |ui, renderer| {
        let mut bottom = Bottom(0.0);
        ui.operate(renderer, &mut bottom);
        bottom.0
    });
    let extra = f32::from(59_u8 % 7) * 20.0;
    assert!((bottom + extra - SIZE.height).abs() < 1.0, "{bottom}");
}

/// Finds the lowest button.
struct Bottom(f32);

impl Operation for Bottom {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn focusable(&mut self, id: Option<&Id>, bounds: Rectangle, _: &mut dyn Focusable) {
        if id != Some(&Id::new("list")) {
            self.0 = self.0.max(bounds.y + bounds.height);
        }
    }
}

#[test]
fn scrolling_moves_every_row_by_the_same_distance() {
    // Jumps to the end first, so that every row above is met for the first time going up.
    let model = Model::new(0..500);
    let mut screen = Screen::new(SIZE);
    screen.key(model.view(), Named::End);
    for _ in 0..200 {
        let (key, before) = model.first(&mut screen);
        screen.wheel(model.view(), -37.0);
        assert_eq!(model.top(&mut screen, key), Some(before + 37.0), "{key}");
    }
}

#[test]
fn what_is_being_read_stays_still() {
    let mut model = Model::new(100..600);
    let mut screen = Screen::new(SIZE);
    for _ in 0..5 {
        screen.wheel(model.view(), 333.0);
    }
    let (key, top) = model.first(&mut screen);

    // Rows are added far above, just above and below.
    model.keys.splice(0..0, 0..50);
    let at = model.keys.iter().position(|k| *k == key).unwrap();
    model.keys.splice(at + 1..=at, [7001, 7002]);
    assert_eq!(model.top(&mut screen, key), Some(top));

    // Another is taken away, just above.
    model.keys.remove(at - 1);
    assert_eq!(model.top(&mut screen, key), Some(top));

    // Its neighbour takes over if it goes too.
    model.scroll_to(at - 1, -5.0);
    let next = model.keys[at];
    let next_top = model.top(&mut screen, next);
    model.keys.retain(|k| *k != key);
    assert_eq!(model.top(&mut screen, next), next_top);
}

#[test]
fn a_heading_above_what_is_being_read_does_not_hold_it() {
    let mut model = Model::new((0..20).chain([1_000_000]).chain(20..60));
    let mut screen = Screen::new(SIZE);
    screen.with(model.view(), |_, _| ());
    // The heading is at the top of the view.
    model.scroll_to(20, 0.0);
    let top = model.top(&mut screen, 20).unwrap();
    assert!(top > 0.0);
    model.keys.insert(21, 77);
    assert_eq!(model.top(&mut screen, 20), Some(top));
}

impl Model {
    fn scroll_to(&self, index: usize, y: f32) {
        self.view().scroll_to(index, y);
    }
}

#[test]
fn a_resize_keeps_the_place() {
    let model = Model::new(0..300);
    let mut screen = Screen::new(SIZE);
    for _ in 0..20 {
        screen.wheel(model.view(), 200.0);
    }
    let (key, _) = model.first(&mut screen);
    for width in [200.0, 700.0, 300.0] {
        screen.size.width = width;
        let top = model.top(&mut screen, key).unwrap();
        assert!((-20.0..SIZE.height / 2.0).contains(&top), "{width}: {top}");
    }
}

#[test]
fn at_the_top_new_rows_show() {
    let mut model = Model::new(10..50);
    let mut screen = Screen::new(SIZE);
    assert_eq!(model.top(&mut screen, 10), Some(0.0));
    model.keys.insert(0, 9);
    assert_eq!(model.top(&mut screen, 9), Some(0.0));
}

#[test]
fn the_position_outlives_the_list() {
    let model = Model::new(0..300);
    let mut screen = Screen::new(SIZE);
    screen.wheel(model.view(), 1234.0);
    let before = model.first(&mut screen);
    screen.with(
        Element::<Message>::from(widget::text::body("Else")),
        |_, _| (),
    );
    assert_eq!(model.first(&mut screen), before);
}

#[test]
fn a_hidden_row_can_be_brought_back() {
    let model = Model::new(0..300);
    let mut screen = Screen::new(SIZE);
    assert_eq!(model.top(&mut screen, 200), None);
    model.scroll.reveal(200);
    assert_eq!(model.top(&mut screen, 200), Some(MARGIN));
    // Already in view, so it stays where it is.
    screen.wheel(model.view(), -50.0);
    model.scroll.reveal(200);
    assert_eq!(model.top(&mut screen, 200), Some(MARGIN + 50.0));
}

#[test]
fn it_says_what_has_been_seen_once() {
    let mut model = Model::new(0..300);
    let mut screen = Screen::new(SIZE);
    let first = screen.events(model.view(), []);
    assert!(
        matches!(&first[..], [Message::Seen(rows)] if rows.start == 0 && (2..10).contains(&rows.end)),
        "{first:?}"
    );
    assert_eq!(screen.events(model.view(), []), []);
    let end = screen.key(model.view(), Named::End);
    assert!(
        matches!(&end[..], [Message::Seen(rows)] if rows.start > 290 && rows.end == 300),
        "{end:?}"
    );
    model.keys.push(300);
    assert_eq!(screen.events(model.view(), []), end);
    // Another list in its place, scrolled to the same rows.
    let mut other = Model::new(0..301);
    std::mem::swap(&mut other.scroll, &mut model.scroll);
    let mut boxed = Box::new(other);
    boxed.keys.truncate(301);
    assert_eq!(screen.events(boxed.view(), []), end);
}

#[test]
fn tab_reaches_every_row_and_keeps_it_in_view() {
    let model = Model::new(0..40);
    let mut screen = Screen::new(SIZE);
    screen.operate(model.view(), focusable::focus_next());
    assert_eq!(screen.focused(model.view()).unwrap().0, Id::new("list"));
    let check = |key: u32, screen: &mut Screen| {
        let (id, bounds) = screen.focused(model.view()).unwrap();
        assert_eq!(id, Id::new(format!("press-{key}")));
        assert!(bounds.is_within(&Rectangle::with_size(SIZE)), "{bounds:?}");
        let messages = screen.key(model.view(), Named::Enter);
        assert!(messages.contains(&Message::Pressed(key)), "{messages:?}");
    };
    for key in 0..40 {
        screen.operate(model.view(), focusable::focus_next());
        check(key, &mut screen);
    }
    for key in (0..39).rev() {
        screen.operate(model.view(), focusable::focus_previous());
        check(key, &mut screen);
    }
}

#[test]
fn focus_stays_in_the_list_when_its_row_is_scrolled_away() {
    let model = Model::new(0..300);
    let mut screen = Screen::new(SIZE);
    screen.operate(model.view(), focusable::focus(Id::new("press-1")));
    screen.wheel(model.view(), 5000.0);
    assert_eq!(screen.focused(model.view()).unwrap().0, Id::new("list"));
    // Tab goes on from there, without going back.
    let (first, _) = model.first(&mut screen);
    screen.operate(model.view(), focusable::focus_next());
    let (id, _) = screen.focused(model.view()).unwrap();
    let near = (first - 3..first + 3).any(|key| id == Id::new(format!("press-{key}")));
    assert!(near, "{id:?}, {first}");
}

#[test]
fn the_bar_can_be_dragged_to_both_ends() {
    let model = Model::new(0..3000);
    let mut screen = Screen::new(SIZE);
    let x = SIZE.width - 5.0;
    let drag = |screen: &mut Screen, from: f32, to: f32| {
        screen.cursor = mouse::Cursor::Available(Point::new(x, from));
        screen.events(
            model.view(),
            [Event::Mouse(Mouse::ButtonPressed(Button::Left))],
        );
        let position = Point::new(x, to);
        screen.cursor = mouse::Cursor::Available(position);
        screen.events(
            model.view(),
            [
                Event::Mouse(Mouse::CursorMoved { position }),
                Event::Mouse(Mouse::ButtonReleased(Button::Left)),
            ],
        );
    };
    drag(&mut screen, 5.0, 200.0);
    let (middle, _) = model.first(&mut screen);
    assert!((1200..1800).contains(&middle), "{middle}");
    drag(&mut screen, 200.0, 900.0);
    assert!(model.top(&mut screen, 2999).is_some());
    drag(&mut screen, SIZE.height - 5.0, -900.0);
    assert_eq!(model.top(&mut screen, 0), Some(0.0));
}

#[test]
fn short_and_empty_lists_do_not_scroll() {
    let mut model = Model::new([0]);
    let mut screen = Screen::new(SIZE);
    for key in [Named::End, Named::PageDown, Named::PageUp] {
        screen.key(model.view(), key);
        assert_eq!(model.top(&mut screen, 0), Some(0.0));
    }
    model.keys.clear();
    for key in [Named::End, Named::PageDown, Named::Home] {
        screen.key(model.view(), key);
    }
}
