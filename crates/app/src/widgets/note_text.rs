//! Wrapped text in which people and links can be pressed, by mouse or keyboard.
//!
//! iced's own rich text has links, but Tab skips them.

use std::fmt::Write as _;

use cosmic::iced::core::keyboard::{self, key::Named};
use cosmic::iced::core::text::{
    self, Affinity, Alignment, Difference, LineHeight, Paragraph as _, Shaping, Span, Text,
    Wrapping,
};
use cosmic::iced::core::widget::operation::Operation;
use cosmic::iced::core::widget::tree::{self, Tree};
use cosmic::iced::core::{
    Clipboard, Event, Layout, Length, Rectangle, Renderer as _, Shell, Size, Widget, alignment,
    layout, mouse, renderer,
};
use cosmic::iced::{Background, Color, Font, Point, Vector};
use cosmic::prelude::*;
use cosmic::widget::Id;

use super::focus_ring;
use super::long_list::Focus;

const SIZE: f32 = 15.0;
const LINE_HEIGHT: f32 = 24.0;

type Paragraph = <cosmic::Renderer as text::Renderer>::Paragraph;

/// See the [module](self). Built up from left to right.
pub struct NoteText<Message> {
    /// Starts the ID of each part that can be pressed. Its number among them follows.
    id: String,
    text: String,
    spans: Vec<Span<'static, (), Font>>,
    targets: Vec<Target<Message>>,
}

/// A part that can be pressed.
struct Target<Message> {
    id: Id,
    /// Which line of the text it is on, before wrapping, and its bytes there.
    line: usize,
    start: usize,
    end: usize,
    underlined: bool,
    on_press: Message,
}

impl<Message> NoteText<Message> {
    /// `id` must be different for each text.
    pub fn new(id: String) -> Self {
        Self {
            id,
            text: String::new(),
            spans: Vec::new(),
            targets: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Text that cannot be pressed.
    pub fn plain(&mut self, text: &str) {
        self.text.push_str(text);
        self.spans.push(Span::new(text.to_owned()));
    }

    /// Someone's name, in the accent colour. Pressing it sends what `on_press` makes from the
    /// ID that focus should return to.
    pub fn person(&mut self, name: &str, colour: Color, on_press: impl FnOnce(Id) -> Message) {
        let span = Span::new(name.to_owned())
            .font(cosmic::font::semibold())
            .color(colour);
        self.target(name, span, false, on_press);
    }

    pub fn link(&mut self, address: &str, on_press: Message) {
        self.target(address, Span::new(address.to_owned()), true, |_| on_press);
    }

    /// `text` must be on one line.
    fn target(
        &mut self,
        text: &str,
        span: Span<'static, (), Font>,
        underlined: bool,
        on_press: impl FnOnce(Id) -> Message,
    ) {
        let mut id = self.id.clone();
        let _ = write!(id, "-{}", self.targets.len());
        let id = Id::new(id);
        let line_start = self.text.rfind('\n').map_or(0, |at| at + 1);
        let start = self.text.len() - line_start;
        self.targets.push(Target {
            id: id.clone(),
            line: self.text.matches('\n').count(),
            start,
            end: start + text.len(),
            underlined,
            on_press: on_press(id),
        });
        self.text.push_str(text);
        self.spans.push(span);
    }
}

#[derive(Default)]
struct State {
    paragraph: Paragraph,
    spans: Vec<Span<'static, (), Font>>,
    /// Where each target is. One that wraps is in several places.
    regions: Vec<Vec<Rectangle>>,
    focused: Vec<bool>,
    pressed: Option<usize>,
}

impl State {
    /// The target under the mouse.
    fn target_at(&self, layout: Layout<'_>, cursor: mouse::Cursor) -> Option<usize> {
        let position = cursor.position_in(layout.bounds())?;
        self.regions
            .iter()
            .position(|regions| regions.iter().any(|region| region.contains(position)))
    }
}

/// The smallest rectangle around all of `regions`.
fn around(regions: &[Rectangle]) -> Rectangle {
    regions
        .iter()
        .copied()
        .reduce(|a, b| a.union(&b))
        .unwrap_or_default()
}

impl<Message: Clone> Widget<Message, cosmic::Theme, cosmic::Renderer> for NoteText<Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &cosmic::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let state = tree.state.downcast_mut::<State>();
        layout::sized(limits, Length::Fill, Length::Shrink, |limits| {
            let text = Text {
                content: self.spans.as_slice(),
                bounds: limits.max(),
                size: SIZE.into(),
                line_height: LineHeight::Absolute(LINE_HEIGHT.into()),
                font: text::Renderer::default_font(renderer),
                align_x: Alignment::Default,
                align_y: alignment::Vertical::Top,
                shaping: Shaping::Advanced,
                wrapping: Wrapping::WordOrGlyph,
                ellipsize: text::Ellipsize::None,
            };
            let difference = if state.spans == self.spans {
                state.paragraph.compare(text.with_content(()))
            } else {
                state.spans.clone_from(&self.spans);
                Difference::Shape
            };
            match difference {
                Difference::None => {}
                Difference::Bounds => state.paragraph.resize(text.bounds),
                Difference::Shape => state.paragraph = Paragraph::with_spans(text),
            }
            if !matches!(difference, Difference::None) {
                let paragraph = &state.paragraph;
                state.regions = self
                    .targets
                    .iter()
                    .map(|target| {
                        paragraph.highlight(
                            target.line,
                            (target.start, Affinity::After),
                            (target.end, Affinity::Before),
                        )
                    })
                    .collect();
            }
            state.focused.resize(self.targets.len(), false);
            state.paragraph.min_bounds()
        })
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        _renderer: &cosmic::Renderer,
        operation: &mut dyn Operation,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let bounds = layout.bounds();
        operation.text(None, bounds, &self.text);
        let offset = bounds.position() - Point::ORIGIN;
        for ((target, regions), focused) in self
            .targets
            .iter()
            .zip(&state.regions)
            .zip(&mut state.focused)
        {
            operation.focusable(
                Some(&target.id),
                around(regions) + offset,
                &mut Focus(focused),
            );
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &cosmic::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if state.focused.contains(&true) {
                    state.focused.fill(false);
                    shell.request_redraw();
                }
                state.pressed = state.target_at(layout, cursor);
                if state.pressed.is_some() {
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if let Some(pressed) = state.pressed.take()
                    && state.target_at(layout, cursor) == Some(pressed)
                {
                    shell.publish(self.targets[pressed].on_press.clone());
                    shell.capture_event();
                }
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(Named::Enter),
                ..
            }) if !shell.is_event_captured() => {
                let focused = state.focused.iter().position(|focused| *focused);
                if let Some(target) = focused.and_then(|index| self.targets.get(index)) {
                    shell.publish(target.on_press.clone());
                    shell.capture_event();
                }
            }
            _ => {}
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut cosmic::Renderer,
        theme: &cosmic::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_ref::<State>();
        let bounds = layout.bounds();
        text::Renderer::fill_paragraph(
            renderer,
            &state.paragraph,
            bounds.position(),
            style.text_color,
            *viewport,
        );
        let offset = bounds.position() - Point::ORIGIN;
        for ((target, regions), focused) in
            self.targets.iter().zip(&state.regions).zip(&state.focused)
        {
            for region in regions {
                let region = *region + offset;
                if target.underlined {
                    // Just below the letters.
                    let line =
                        region.position() + Vector::new(0.0, f32::midpoint(LINE_HEIGHT, SIZE));
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle::new(line, Size::new(region.width, 1.0)),
                            ..renderer::Quad::default()
                        },
                        Background::Color(style.text_color),
                    );
                }
                if *focused {
                    let ring = region.expand([0.0, 3.0]);
                    renderer.fill_quad(
                        focus_ring(ring, theme),
                        Background::Color(Color::TRANSPARENT),
                    );
                }
            }
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &cosmic::Renderer,
    ) -> mouse::Interaction {
        let state = tree.state.downcast_ref::<State>();
        match state.target_at(layout, cursor) {
            Some(_) => mouse::Interaction::Pointer,
            None => mouse::Interaction::None,
        }
    }
}

impl<'a, Message: Clone + 'a> From<NoteText<Message>> for Element<'a, Message> {
    fn from(text: NoteText<Message>) -> Self {
        Self::new(text)
    }
}
