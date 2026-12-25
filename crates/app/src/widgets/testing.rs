//! Uses widgets over several views, without a display. `Simulator` keeps to one view, and
//! cannot move the keyboard focus.

use cosmic::iced::core::renderer::{Headless, Style};
use cosmic::iced::core::widget::operation::{Operation, Outcome, black_box};
use cosmic::iced::core::{Settings, clipboard, keyboard::key::Named, time::Instant, window};
use cosmic::iced::{
    Color, Point, Rectangle, Size, event::Event, futures::executor::block_on, mouse,
};
use cosmic::prelude::*;
use cosmic::widget::Id;
use iced_test::runtime::{UserInterface, user_interface::Cache};
use iced_test::selector::{self, Selector};
use iced_test::simulator::tap_key;

use crate::theme;

pub fn settings() -> Settings {
    Settings {
        fonts: theme::FONTS.map(Into::into).to_vec(),
        default_font: cosmic::iced::Font::with_name(theme::FONT_FAMILY),
        ..Settings::default()
    }
}

/// Finds text by what it says. A plain `&str` also asks text fields for their value, which
/// libcosmic's cannot answer.
pub fn label(text: &str) -> impl Selector<Output = selector::Target> + Send + use<> {
    let text = text.to_owned();
    move |candidate: selector::Candidate<'_>| match candidate {
        selector::Candidate::Text { content, .. } if content == text => {
            Some(selector::Target::from(candidate))
        }
        _ => None,
    }
}

/// A window that can be shown a new view, as the app does after each update.
pub struct Screen {
    pub size: Size,
    pub cursor: mouse::Cursor,
    renderer: cosmic::Renderer,
    cache: Cache,
}

impl Screen {
    pub fn new(size: Size) -> Self {
        let Settings {
            fonts,
            default_font,
            default_text_size,
            ..
        } = settings();
        // Without them, text is as wide as in whatever font the computer has instead.
        let system = iced_test::renderer::graphics::text::font_system();
        for font in fonts {
            system.write().unwrap().load_font(font);
        }
        let renderer = block_on(<cosmic::Renderer as Headless>::new(
            default_font,
            default_text_size,
            None,
        ));
        Self {
            size,
            cursor: mouse::Cursor::Unavailable,
            renderer: renderer.unwrap(),
            cache: Cache::default(),
        }
    }

    pub fn with<'a, M: 'a, T>(
        &mut self,
        view: impl Into<Element<'a, M>>,
        use_it: impl FnOnce(
            &mut UserInterface<'a, M, cosmic::Theme, cosmic::Renderer>,
            &mut cosmic::Renderer,
        ) -> T,
    ) -> T {
        let cache = std::mem::take(&mut self.cache);
        let mut ui = UserInterface::build(view, self.size, cache, &mut self.renderer);
        let result = use_it(&mut ui, &mut self.renderer);
        self.cache = ui.into_cache();
        result
    }

    /// Handles events, then a redraw, and returns the messages.
    pub fn events<'a, M: 'a>(
        &mut self,
        view: impl Into<Element<'a, M>>,
        events: impl IntoIterator<Item = Event>,
    ) -> Vec<M> {
        let cursor = self.cursor;
        let redraw = Event::Window(window::Event::RedrawRequested(Instant::now()));
        let events: Vec<_> = events.into_iter().chain([redraw]).collect();
        self.with(view, |ui, renderer| {
            let mut messages = Vec::new();
            let _ = ui.update(
                &events,
                cursor,
                renderer,
                &mut clipboard::Null,
                &mut messages,
            );
            messages
        })
    }

    pub fn key<'a, M: 'a>(&mut self, view: impl Into<Element<'a, M>>, key: Named) -> Vec<M> {
        self.events(view, tap_key(key, None))
    }

    /// Turns the wheel over the middle of the window. Positive goes down.
    pub fn wheel<'a, M: 'a>(&mut self, view: impl Into<Element<'a, M>>, distance: f32) -> Vec<M> {
        self.cursor =
            mouse::Cursor::Available(Point::new(self.size.width / 2.0, self.size.height / 2.0));
        let delta = mouse::ScrollDelta::Pixels {
            x: 0.0,
            y: -distance,
        };
        self.events(view, [Event::Mouse(mouse::Event::WheelScrolled { delta })])
    }

    /// Draws it in the dark theme, and counts the pixels of one colour.
    pub fn count_pixels<'a, M: 'a>(
        &mut self,
        view: impl Into<Element<'a, M>>,
        colour: [u8; 3],
    ) -> usize {
        let theme = theme::brand(true);
        // Whole, because the tests use whole sizes.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let size = Size::new(self.size.width as u32, self.size.height as u32);
        self.with(view, |ui, renderer| {
            let redraw = Event::Window(window::Event::RedrawRequested(Instant::now()));
            let cursor = mouse::Cursor::Unavailable;
            let _ = ui.update(
                &[redraw],
                cursor,
                renderer,
                &mut clipboard::Null,
                &mut Vec::new(),
            );
            let style = Style {
                text_color: Color::WHITE,
                icon_color: Color::WHITE,
                scale_factor: 1.0,
            };
            ui.draw(renderer, &theme, &style, cursor);
            let pixels = renderer.screenshot(size, 1.0, Color::BLACK);
            pixels
                .chunks(4)
                .filter(|pixel| pixel[..3] == colour)
                .count()
        })
    }

    /// Runs an operation, and any that follow from it, then redraws, as the app would.
    pub fn operate<'a, M: 'a>(
        &mut self,
        view: impl Into<Element<'a, M>>,
        operation: impl Operation<()> + 'static,
    ) {
        self.with(view, |ui, renderer| {
            let mut next: Option<Box<dyn Operation<()>>> = Some(Box::new(operation));
            while let Some(mut operation) = next.take() {
                ui.operate(renderer, operation.as_mut());
                if let Outcome::Chain(chained) = operation.finish() {
                    next = Some(chained);
                }
            }
            let redraw = Event::Window(window::Event::RedrawRequested(Instant::now()));
            let _ = ui.update(
                &[redraw],
                mouse::Cursor::Unavailable,
                renderer,
                &mut clipboard::Null,
                &mut Vec::new(),
            );
        });
    }

    pub fn find<'a, M: 'a, S>(
        &mut self,
        view: impl Into<Element<'a, M>>,
        selector: S,
    ) -> Option<S::Output>
    where
        S: Selector + Send,
        S::Output: Clone + Send,
    {
        self.with(view, |ui, renderer| {
            let mut find = selector.find();
            ui.operate(renderer, &mut black_box(&mut find));
            match find.finish() {
                Outcome::Some(found) => found,
                _ => None,
            }
        })
    }

    /// Where some text is.
    pub fn text<'a, M: 'a>(
        &mut self,
        view: impl Into<Element<'a, M>>,
        text: &str,
    ) -> Option<Rectangle> {
        self.find(view, label(text))
            .map(|found| selector::Bounded::bounds(&found))
    }

    /// What has the keyboard focus, and where it is.
    pub fn focused<'a, M: 'a>(
        &mut self,
        view: impl Into<Element<'a, M>>,
    ) -> Option<(Id, Rectangle)> {
        match self.find(view, selector::is_focused())? {
            selector::Target::Focusable { id, bounds, .. } => Some((id?, bounds)),
            _ => None,
        }
    }
}
