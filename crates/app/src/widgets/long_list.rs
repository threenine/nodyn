//! A list of any length that lays out only the rows in view, and a few either side.
//!
//! The position is kept as one row and where it is in the view, not as a distance from the top.
//! So whatever happens above that row, such as a new row, or a guessed height turning out to be
//! wrong, what the user is reading stays still. Heights not measured yet are only guessed to
//! draw the scroll bar.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::Hash;
use std::ops::Range;

use cosmic::iced::core::keyboard::{self, key::Named};
use cosmic::iced::core::widget::operation::{Focusable, Operation};
use cosmic::iced::core::widget::tree::{self, Tree};
use cosmic::iced::core::{
    Clipboard, Event, Layout, Length, Rectangle, Renderer as _, Shell, Size, Widget, layout, mouse,
    renderer, touch, window,
};
use cosmic::iced::{Background, Border, Point};
use cosmic::prelude::*;
use cosmic::widget::Id;

use crate::theme::colours;

/// Rows laid out beyond each end of the view. Each needs something that takes focus, so that
/// Tab always has somewhere to go next.
const SPARE: usize = 2;
/// The height of a row, before any has been measured.
const GUESS: f32 = 100.0;
/// How far one step of a mouse wheel goes. The same as other scrolling areas.
const WHEEL_STEP: f32 = 60.0;
/// What stays in view after Page Up and Page Down.
const PAGE_OVERLAP: f32 = 48.0;
/// Space kept around something that was scrolled to.
const MARGIN: f32 = 8.0;
const BAR_WIDTH: f32 = 6.0;
/// The part of the right edge that takes the mouse for the scroll bar.
const BAR_AREA: f32 = 14.0;
const SHORTEST_BAR: f32 = 32.0;

/// Where a list is scrolled to. Keep it with the app's own state, so that the list can be taken
/// away and shown again.
pub struct Scroll<K>(RefCell<Position<K>>);

struct Position<K> {
    /// `None` at the top, where new rows push the others down.
    anchor: Option<Anchor<K>>,
    /// Row heights at `width`, or at an earlier width if not measured since.
    heights: HashMap<K, f32>,
    width: f32,
    /// A row to bring into view.
    reveal: Option<K>,
}

/// A row that stays where it is.
#[derive(Clone)]
struct Anchor<K> {
    key: K,
    /// Where it was in the list.
    index: usize,
    /// Its top edge, from the top of the view. Often negative.
    y: f32,
    /// The rows after it and their top edges, nearest first, in case it is taken away.
    next: Vec<(K, f32)>,
}

impl<K> Default for Scroll<K> {
    fn default() -> Self {
        Self(RefCell::new(Position {
            anchor: None,
            heights: HashMap::new(),
            width: 0.0,
            reveal: None,
        }))
    }
}

impl<K> Scroll<K> {
    pub fn to_top(&self) {
        let mut position = self.0.borrow_mut();
        position.anchor = None;
        position.reveal = None;
    }

    pub fn is_at_top(&self) -> bool {
        self.0.borrow().anchor.is_none()
    }

    /// Scrolls to a row the next time the list is laid out, unless it is in view.
    pub fn reveal(&self, key: K) {
        self.0.borrow_mut().reveal = Some(key);
    }
}

/// See the [module](self).
pub struct LongList<'a, K, Message> {
    id: Id,
    scroll: &'a Scroll<K>,
    length: usize,
    key: Box<dyn Fn(usize) -> K + 'a>,
    view: Box<dyn Fn(usize) -> Element<'a, Message> + 'a>,
    is_heading: Box<dyn Fn(usize) -> bool + 'a>,
    on_view: Option<Box<dyn Fn(Range<usize>) -> Message + 'a>>,
    page_keys: bool,
    /// The rows laid out, in order.
    rows: Vec<Row<'a, K, Message>>,
}

struct Row<'a, K, Message> {
    index: usize,
    key: K,
    element: Element<'a, Message>,
}

impl<'a, K: Clone + Eq + Hash + 'static, Message> LongList<'a, K, Message> {
    /// `key` tells rows apart, and stays the same when rows are added around them. `id` is
    /// for giving the list the keyboard focus.
    pub fn new(
        id: Id,
        scroll: &'a Scroll<K>,
        length: usize,
        key: impl Fn(usize) -> K + 'a,
        view: impl Fn(usize) -> Element<'a, Message> + 'a,
    ) -> Self {
        Self {
            id,
            scroll,
            length,
            key: Box::new(key),
            view: Box::new(view),
            is_heading: Box::new(|_| false),
            on_view: None,
            page_keys: true,
            rows: Vec::new(),
        }
    }

    /// Rows that belong to the one below. A new row can come between them, so these are never
    /// what stays still.
    pub fn headings(mut self, is_heading: impl Fn(usize) -> bool + 'a) -> Self {
        self.is_heading = Box::new(is_heading);
        self
    }

    /// Sent with the rows in view, whenever those or the length change. Never with none.
    pub fn on_view(mut self, on_view: impl Fn(Range<usize>) -> Message + 'a) -> Self {
        self.on_view = Some(Box::new(on_view));
        self
    }

    /// Leaves Page Up, Page Down, Home and End to another list in the same window.
    pub fn without_page_keys(mut self) -> Self {
        self.page_keys = false;
        self
    }
}

/// What the list remembers between views.
struct State<K> {
    /// The state of each row laid out.
    trees: HashMap<K, Tree>,
    focused: bool,
    /// Which row has the focus inside it, and how many things that take focus come before it
    /// there.
    focus_inside: Option<(K, usize)>,
    /// Focus may have moved, by Tab for example.
    check_focus: bool,
    /// What was last sent.
    sent: Option<Sent>,
    /// The rows in view.
    in_view: Range<usize>,
    bar: Option<Bar>,
    /// How far down the bar it was taken hold of.
    dragging: Option<f32>,
    finger: Option<(touch::Finger, Point)>,
}

/// What the app has been told is in view.
#[derive(PartialEq)]
struct Sent {
    rows: Range<usize>,
    length: usize,
    /// Tells one list from another shown later in the same place.
    list: usize,
}

#[derive(Clone, Copy)]
struct Bar {
    y: f32,
    height: f32,
}

/// Where a row being laid out goes.
struct Placed {
    node: layout::Node,
    height: f32,
}

/// Lays out rows as they are needed.
struct Rows<'r, 'a, K, Message> {
    list: &'r mut LongList<'a, K, Message>,
    old: Vec<Row<'a, K, Message>>,
    trees: &'r mut HashMap<K, Tree>,
    heights: &'r mut HashMap<K, f32>,
    renderer: &'r cosmic::Renderer,
    limits: layout::Limits,
    placed: HashMap<usize, Placed>,
}

impl<K: Clone + Eq + Hash + 'static, Message> Rows<'_, '_, K, Message> {
    fn height(&mut self, index: usize) -> f32 {
        if let Some(placed) = self.placed.get(&index) {
            return placed.height;
        }
        let key = (self.list.key)(index);
        // Kept if only the scrolling has changed.
        let old = self
            .old
            .iter()
            .position(|row| row.index == index && row.key == key);
        let mut element = match old {
            Some(old) => self.old.swap_remove(old).element,
            None => (self.list.view)(index),
        };
        let tree = self
            .trees
            .entry(key.clone())
            .or_insert_with(|| Tree::new(element.as_widget()));
        if old.is_none() {
            tree.diff(element.as_widget_mut());
        }
        let node = element
            .as_widget_mut()
            .layout(tree, self.renderer, &self.limits);
        // Whole pixels, so that text stays sharp while scrolling.
        let height = node.size().height.ceil();
        self.heights.insert(key.clone(), height);
        self.placed.insert(index, Placed { node, height });
        self.list.rows.push(Row {
            index,
            key,
            element,
        });
        height
    }

    /// Finds the row that crosses the top of the view, given that the top edge of `index` is
    /// at `y`, and where its own top edge is.
    fn first(&mut self, mut index: usize, mut y: f32) -> (usize, f32) {
        while y > 0.0 && index > 0 {
            index -= 1;
            y -= self.height(index);
        }
        while index + 1 < self.list.length && y + self.height(index) <= 0.0 {
            y += self.height(index);
            index += 1;
        }
        (index, y)
    }

    /// The first row after the view, and the top edge it would have.
    fn end(&mut self, (mut index, mut y): (usize, f32), height: f32) -> (usize, f32) {
        while y < height && index < self.list.length {
            y += self.height(index);
            index += 1;
        }
        (index, y)
    }
}

impl<K: Clone + Eq + Hash + 'static, Message> LongList<'_, K, Message> {
    /// Where a row is now. It is usually close to where it was.
    fn find(&self, key: &K, near: usize) -> Option<usize> {
        let is_it = |index: &usize| (self.key)(*index) == *key;
        let near = near.min(self.length);
        let around = near.saturating_sub(20)..(near + 20).min(self.length);
        around
            .clone()
            .find(is_it)
            .or_else(|| (0..self.length).find(is_it))
    }

    /// The row that should stay still, and its top edge.
    fn anchored(&self, position: &Position<K>) -> (usize, f32) {
        let Some(anchor) = &position.anchor else {
            return (0, 0.0);
        };
        if let Some(index) = self.find(&anchor.key, anchor.index) {
            return (index, anchor.y);
        }
        // It has gone, so the one after it stays still instead.
        let next = anchor
            .next
            .iter()
            .find_map(|(key, y)| Some((self.find(key, anchor.index)?, *y)));
        next.unwrap_or((anchor.index.min(self.length - 1), 0.0))
    }

    /// The heights of all rows, guessed where they are not known, as each row's top edge from
    /// the top of the list. The last is the height of the list.
    fn tops(&self, heights: &HashMap<K, f32>) -> Vec<f32> {
        let known: f32 = heights.values().sum();
        #[allow(clippy::cast_precision_loss)]
        let guess = if heights.is_empty() {
            GUESS
        } else {
            known / heights.len() as f32
        };
        let mut top = 0.0;
        let mut tops = Vec::with_capacity(self.length + 1);
        tops.push(top);
        for index in 0..self.length {
            top += heights.get(&(self.key)(index)).copied().unwrap_or(guess);
            tops.push(top);
        }
        tops
    }

    /// Moves the view down by `distance`, or up if it is negative.
    fn scroll_by(&self, distance: f32) {
        let mut position = self.scroll.0.borrow_mut();
        let anchor = position.anchor.take().or_else(|| {
            (self.length > 0).then(|| Anchor {
                key: (self.key)(0),
                index: 0,
                y: 0.0,
                next: Vec::new(),
            })
        });
        position.anchor = anchor.map(|anchor| Anchor {
            y: (anchor.y - distance).round(),
            ..anchor
        });
    }

    /// Puts the top edge of a row at `y` in the view.
    fn scroll_to(&self, index: usize, y: f32) {
        if index < self.length {
            self.scroll.0.borrow_mut().anchor = Some(Anchor {
                key: (self.key)(index),
                index,
                y: y.round(),
                next: Vec::new(),
            });
        }
    }

    /// Scrolls so that the bar's top edge is at `y` in the view.
    fn drag_to(&self, y: f32, bar: Bar, height: f32) {
        let tops = self.tops(&self.scroll.0.borrow().heights);
        let part = (y / (height - bar.height).max(1.0)).clamp(0.0, 1.0);
        if part <= 0.0 {
            self.scroll.to_top();
            return;
        }
        let top = part * (tops[self.length] - height).max(0.0);
        let index = tops.partition_point(|t| *t <= top).saturating_sub(1);
        self.scroll_to(index, tops[index] - top);
    }
}

impl<K: Clone + Eq + Hash + 'static, Message> LongList<'_, K, Message> {
    /// What has the focus inside a row, as in [`State::focus_inside`], and where it is.
    fn find_focused(
        &mut self,
        state: &mut State<K>,
        layout: Layout<'_>,
        renderer: &cosmic::Renderer,
    ) -> Option<((K, usize), Rectangle)> {
        self.rows
            .iter_mut()
            .zip(layout.children())
            .find_map(|(row, layout)| {
                let tree = state.trees.get_mut(&row.key)?;
                let mut find = FindFocused::default();
                let widget = row.element.as_widget_mut();
                widget.operate(tree, layout, renderer, &mut find);
                let (number, bounds) = find.found?;
                Some(((row.key.clone(), number), bounds))
            })
    }

    /// Lays the list out again after it was scrolled.
    fn scrolled(
        &mut self,
        state: &mut State<K>,
        layout: Layout<'_>,
        renderer: &cosmic::Renderer,
        shell: &mut Shell<'_, Message>,
    ) {
        // A click elsewhere may have moved the focus without the list hearing of it.
        let focused = self.find_focused(state, layout, renderer);
        state.focus_inside = focused.map(|(focus, _)| focus);
        shell.invalidate_layout();
        shell.request_redraw();
        shell.capture_event();
    }
}

impl<K: Clone + Eq + Hash + 'static, Message> Widget<Message, cosmic::Theme, cosmic::Renderer>
    for LongList<'_, K, Message>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State<K>>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::<K> {
            trees: HashMap::new(),
            focused: false,
            focus_inside: None,
            check_focus: false,
            sent: None,
            in_view: 0..0,
            bar: None,
            dragging: None,
            finger: None,
        })
    }

    // The rows are compared with their earlier state as they are laid out.
    fn diff(&mut self, _tree: &mut Tree) {}

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    #[allow(clippy::too_many_lines)]
    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &cosmic::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let state = tree.state.downcast_mut::<State<K>>();
        let size = limits.max();
        let old = std::mem::take(&mut self.rows);
        if self.length == 0 {
            state.trees.clear();
            state.bar = None;
            return layout::Node::new(size);
        }
        let scroll = self.scroll;
        let mut position = scroll.0.borrow_mut();
        let position = &mut *position;
        let (mut index, mut y) = self.anchored(position);

        #[allow(clippy::float_cmp)]
        let resized = position.width != size.width;
        position.width = size.width;
        let before = position.heights.get(&(self.key)(index)).copied();
        let reveal = position
            .reveal
            .take()
            .and_then(|key| self.find(&key, index));
        let length = self.length;
        let mut rows = Rows {
            list: self,
            old,
            trees: &mut state.trees,
            heights: &mut position.heights,
            renderer,
            limits: layout::Limits::new(Size::ZERO, Size::new(size.width, f32::INFINITY)),
            placed: HashMap::new(),
        };
        // In the middle of a long row that has been wrapped again, stay at the same words.
        if resized
            && y < 0.0
            && let Some(before) = before
        {
            y = (y * rows.height(index) / before.max(1.0)).round();
        }

        (index, y) = rows.first(index, y);
        if let Some(reveal) = reveal {
            let (end, bottom) = rows.end((index, y), size.height);
            let is_whole = (index < reveal || index == reveal && y >= 0.0)
                && (reveal + 1 < end || reveal + 1 == end && bottom <= size.height);
            if !is_whole {
                (index, y) = rows.first(reveal, MARGIN);
            }
        }
        let (_, bottom) = rows.end((index, y), size.height);
        if bottom < size.height {
            // Past the end of the list.
            (index, y) = rows.first(index, y + size.height - bottom);
        }
        if index == 0 && y > 0.0 {
            y = 0.0;
        }

        let (end, _) = rows.end((index, y), size.height);
        let start = index.saturating_sub(SPARE);
        let after = (end + SPARE).min(length);
        let mut top = y;
        for row in (start..index).rev() {
            top -= rows.height(row);
        }
        for row in end..after {
            rows.height(row);
        }
        let mut placed = rows.placed;
        self.rows.retain(|row| (start..after).contains(&row.index));
        self.rows.sort_unstable_by_key(|row| row.index);

        let mut nodes = Vec::with_capacity(self.rows.len());
        let mut kept: Vec<(usize, f32)> = Vec::new();
        for row in &self.rows {
            let Some(Placed { node, height }) = placed.remove(&row.index) else {
                continue;
            };
            nodes.push(node.move_to(Point::new(0.0, top)));
            let in_view = top + height > 0.0 && top < size.height;
            if in_view && !(self.is_heading)(row.index) {
                kept.push((row.index, top));
            }
            top += height;
        }
        #[allow(clippy::float_cmp)]
        let at_top = index == 0 && y == 0.0;
        if kept.is_empty() {
            // A heading can fill a very short view.
            kept.push((index, y));
        }
        position.anchor = (!at_top).then(|| Anchor {
            key: (self.key)(kept[0].0),
            index: kept[0].0,
            y: kept[0].1,
            next: kept[1..]
                .iter()
                .map(|(index, y)| ((self.key)(*index), *y))
                .collect(),
        });

        let rows = &self.rows;
        state
            .trees
            .retain(|key, _| rows.iter().any(|row| row.key == *key));
        if let Some((key, _)) = &state.focus_inside
            && !state.trees.contains_key(key)
        {
            // Scrolled out of view. Tab then goes on from here, not from the start of the
            // window.
            state.focus_inside = None;
            state.focused = true;
        }
        state.in_view = index..end;

        let tops = self.tops(&position.heights);
        let whole = tops[length];
        state.bar = (whole > size.height && size.height > SHORTEST_BAR).then(|| {
            let height = (size.height * size.height / whole).max(SHORTEST_BAR);
            // The end is certain, whatever has been guessed above it.
            let part = if end == length && top <= size.height {
                1.0
            } else {
                ((tops[index] - y) / (whole - size.height)).clamp(0.0, 1.0)
            };
            Bar {
                y: part * (size.height - height),
                height,
            }
        });
        layout::Node::with_children(size, nodes)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &cosmic::Renderer,
        operation: &mut dyn Operation,
    ) {
        let state = tree.state.downcast_mut::<State<K>>();
        operation.container(Some(&self.id), layout.bounds());
        operation.focusable(
            Some(&self.id),
            layout.bounds(),
            &mut Focus(&mut state.focused),
        );
        operation.traverse(&mut |operation| {
            for (row, layout) in self.rows.iter_mut().zip(layout.children()) {
                if let Some(tree) = state.trees.get_mut(&row.key) {
                    row.element
                        .as_widget_mut()
                        .operate(tree, layout, renderer, operation);
                }
            }
        });
        state.check_focus = true;
    }

    #[allow(clippy::too_many_lines)]
    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &cosmic::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State<K>>();
        let bounds = layout.bounds();

        if std::mem::take(&mut state.check_focus) {
            let moved = self.find_focused(state, layout, renderer);
            let is_new = moved.as_ref().map(|(focus, _)| focus) != state.focus_inside.as_ref();
            if is_new && let Some((_, target)) = &moved {
                let above = target.y - bounds.y - MARGIN;
                let below = target.y + target.height + MARGIN - bounds.y - bounds.height;
                let distance = if above < 0.0 {
                    above
                } else {
                    // Its start matters more, if it does not fit.
                    below.clamp(0.0, above.max(0.0))
                };
                if distance != 0.0 {
                    self.scroll_by(distance);
                    shell.invalidate_layout();
                    shell.request_redraw();
                }
            }
            state.focus_inside = moved.map(|(focus, _)| focus);
        }

        if let Event::Window(window::Event::RedrawRequested(_)) = event
            && let Some(on_view) = &self.on_view
            && self.length > 0
            && !state.in_view.is_empty()
        {
            let sent = Sent {
                rows: state.in_view.clone(),
                length: self.length,
                list: std::ptr::from_ref(self.scroll).addr(),
            };
            if state.sent.as_ref() != Some(&sent) {
                shell.publish(on_view(sent.rows.clone()));
                state.sent = Some(sent);
            }
        }

        // The bar comes first, as it is drawn over the rows.
        let on_bar = cursor
            .position_in(bounds)
            .filter(|position| state.bar.is_some() && position.x >= bounds.width - BAR_AREA);
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if state.focused {
                    state.focused = false;
                    shell.request_redraw();
                }
                if let (Some(position), Some(bar)) = (on_bar, state.bar) {
                    let held = position.y - bar.y;
                    let held = if (0.0..=bar.height).contains(&held) {
                        held
                    } else {
                        bar.height / 2.0
                    };
                    state.dragging = Some(held);
                    self.drag_to(position.y - held, bar, bounds.height);
                    self.scrolled(state, layout, renderer, shell);
                    return;
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let (Some(held), Some(bar)) = (state.dragging, state.bar) {
                    self.drag_to(position.y - bounds.y - held, bar, bounds.height);
                    self.scrolled(state, layout, renderer, shell);
                    return;
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
                if state.dragging.take().is_some() =>
            {
                shell.request_redraw();
                shell.capture_event();
                return;
            }
            _ => {}
        }

        let inner = if cursor.is_over(bounds) && on_bar.is_none() {
            cursor
        } else {
            cursor.levitate()
        };
        for (row, layout) in self.rows.iter_mut().zip(layout.children()) {
            if let Some(tree) = state.trees.get_mut(&row.key) {
                row.element.as_widget_mut().update(
                    tree, event, layout, inner, renderer, clipboard, shell, &bounds,
                );
            }
        }
        if shell.is_event_captured() {
            return;
        }

        match event {
            Event::Mouse(mouse::Event::WheelScrolled { delta }) if cursor.is_over(bounds) => {
                let distance = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => -y * WHEEL_STEP,
                    mouse::ScrollDelta::Pixels { y, .. } => -y,
                };
                self.scroll_by(distance);
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(key),
                ..
            }) => {
                let page = (bounds.height - PAGE_OVERLAP).max(bounds.height / 2.0);
                match key {
                    Named::PageDown | Named::PageUp | Named::Home | Named::End
                        if !self.page_keys =>
                    {
                        return;
                    }
                    Named::PageDown => self.scroll_by(page),
                    Named::PageUp => self.scroll_by(-page),
                    Named::ArrowDown if state.focused => self.scroll_by(WHEEL_STEP),
                    Named::ArrowUp if state.focused => self.scroll_by(-WHEEL_STEP),
                    Named::Home => self.scroll.to_top(),
                    Named::End if self.length > 0 => {
                        // Further than it can go, so it stops at the end.
                        self.scroll_to(self.length - 1, 0.0);
                    }
                    _ => return,
                }
            }
            Event::Touch(touch::Event::FingerPressed { id, position })
                if bounds.contains(*position) =>
            {
                state.finger = Some((*id, *position));
                return;
            }
            Event::Touch(touch::Event::FingerMoved { id, position }) => {
                let Some((finger, from)) = state.finger.filter(|(finger, _)| finger == id) else {
                    return;
                };
                state.finger = Some((finger, *position));
                self.scroll_by(from.y - position.y);
            }
            Event::Touch(touch::Event::FingerLifted { .. } | touch::Event::FingerLost { .. }) => {
                state.finger = None;
                return;
            }
            _ => return,
        }
        self.scrolled(state, layout, renderer, shell);
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut cosmic::Renderer,
        theme: &cosmic::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_ref::<State<K>>();
        let bounds = layout.bounds();
        let Some(visible) = bounds.intersection(viewport) else {
            return;
        };
        let inner = if cursor.is_over(bounds) {
            cursor
        } else {
            cursor.levitate()
        };
        renderer.with_layer(visible, |renderer| {
            for (row, layout) in self.rows.iter().zip(layout.children()) {
                if let Some(tree) = state.trees.get(&row.key)
                    && layout.bounds().intersects(&visible)
                {
                    row.element
                        .as_widget()
                        .draw(tree, renderer, theme, style, layout, inner, &visible);
                }
            }
        });
        renderer.with_layer(visible, |renderer| {
            let colours = colours(theme);
            if let Some(bar) = state.bar {
                let is_used = state.dragging.is_some()
                    || cursor
                        .position_in(bounds)
                        .is_some_and(|position| position.x >= bounds.width - BAR_AREA);
                let bar = Rectangle::new(
                    Point::new(
                        bounds.x + bounds.width - f32::midpoint(BAR_AREA, BAR_WIDTH),
                        bounds.y + bar.y,
                    ),
                    Size::new(BAR_WIDTH, bar.height),
                );
                let colour = colours.secondary_text;
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: bar,
                        border: Border {
                            radius: (BAR_WIDTH / 2.0).into(),
                            ..Border::default()
                        },
                        ..renderer::Quad::default()
                    },
                    Background::Color(if is_used {
                        colour
                    } else {
                        colour.scale_alpha(0.5)
                    }),
                );
            }
            if state.focused {
                renderer.fill_quad(
                    super::focus_ring(bounds, theme),
                    Background::Color(cosmic::iced::Color::TRANSPARENT),
                );
            }
        });
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        renderer: &cosmic::Renderer,
    ) -> mouse::Interaction {
        let state = tree.state.downcast_ref::<State<K>>();
        let bounds = layout.bounds();
        let on_bar = |position: Point| position.x >= bounds.width - BAR_AREA;
        if state.dragging.is_some()
            || !cursor.is_over(bounds)
            || state.bar.is_some() && cursor.position_in(bounds).is_some_and(on_bar)
        {
            return mouse::Interaction::None;
        }
        self.rows
            .iter()
            .zip(layout.children())
            .filter_map(|(row, layout)| {
                let tree = state.trees.get(&row.key)?;
                Some(
                    row.element
                        .as_widget()
                        .mouse_interaction(tree, layout, cursor, &bounds, renderer),
                )
            })
            .max()
            .unwrap_or_default()
    }
}

impl<'a, K: Clone + Eq + Hash + 'static, Message: 'a> From<LongList<'a, K, Message>>
    for Element<'a, Message>
{
    fn from(list: LongList<'a, K, Message>) -> Self {
        Self::new(list)
    }
}

/// Lets an operation change whether something has the keyboard focus.
pub struct Focus<'a>(pub &'a mut bool);

impl Focusable for Focus<'_> {
    fn is_focused(&self) -> bool {
        *self.0
    }

    fn focus(&mut self) {
        *self.0 = true;
    }

    fn unfocus(&mut self) {
        *self.0 = false;
    }
}

/// Finds what has the focus: how many things that take focus come before it, and where it is.
#[derive(Default)]
struct FindFocused {
    count: usize,
    found: Option<(usize, Rectangle)>,
}

impl Operation for FindFocused {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn focusable(&mut self, _id: Option<&Id>, bounds: Rectangle, state: &mut dyn Focusable) {
        if state.is_focused() && self.found.is_none() {
            self.found = Some((self.count, bounds));
        }
        self.count += 1;
    }
}

#[cfg(test)]
mod tests;
