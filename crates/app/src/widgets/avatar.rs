//! What stands for a person: a pattern of dots, or the user's own picture. Nothing is downloaded to
//! draw either.

use cosmic::iced::core::image::{Handle, Image, Renderer as _};
use cosmic::iced::core::layout::{self, Layout};
use cosmic::iced::core::renderer::{self, Quad, Renderer as _};
use cosmic::iced::core::widget::Tree;
use cosmic::iced::core::{Border, Widget};
use cosmic::iced::{Length, Point, Rectangle, Size, mouse};
use cosmic::prelude::*;
use nodyn_core::picture::Picture;
use nodyn_core::profile::{Avatar, DotSize, PersonKey};

use crate::theme::avatar_colours;

/// These are all parts of the avatar's width.
const CORNER: f32 = Picture::CORNER;
const FIRST_DOT: f32 = 0.24;
const DOT_SPACING: f32 = 0.26;

/// Whose avatar it is. Only the user's own can have a picture.
#[derive(Debug, Clone, Copy)]
pub enum Whose<'a> {
    /// The signed-in user's, with their picture if there is one. Its corners are round already.
    User(Option<&'a Handle>),
    SomeoneElse,
}

/// Someone's avatar, `size` pixels wide. The user's own has its own colours.
pub fn avatar<'a, Message: 'a>(
    person: PersonKey,
    size: f32,
    whose: Whose<'_>,
) -> Element<'a, Message> {
    let (own, picture) = match whose {
        Whose::User(picture) => (true, picture.cloned()),
        Whose::SomeoneElse => (false, None),
    };
    Element::new(Dots {
        avatar: person.avatar(),
        size,
        own,
        picture,
    })
}

struct Dots {
    avatar: Avatar,
    size: f32,
    own: bool,
    picture: Option<Handle>,
}

fn radius(dot: DotSize) -> f32 {
    match dot {
        DotSize::Small => 0.07,
        DotSize::Medium => 0.09,
        DotSize::Large => 0.12,
    }
}

impl<Message> Widget<Message, cosmic::Theme, cosmic::Renderer> for Dots {
    fn size(&self) -> Size<Length> {
        Size::new(self.size.into(), self.size.into())
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &cosmic::Renderer,
        _limits: &layout::Limits,
    ) -> layout::Node {
        // Keeps its shape however little room there is.
        layout::Node::new(Size::new(self.size, self.size))
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut cosmic::Renderer,
        theme: &cosmic::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        if !bounds.intersects(viewport) {
            return;
        }
        // Until the picture can be drawn, the dots show rather than nothing.
        if let Some(picture) = &self.picture
            && renderer.measure_image(picture).is_some()
        {
            renderer.draw_image(Image::new(picture), bounds, bounds);
            return;
        }
        let colours = avatar_colours(theme, self.own);
        let mut fill = |bounds: Rectangle, radius: f32, colour| {
            let quad = Quad {
                bounds,
                border: Border {
                    radius: radius.into(),
                    ..Border::default()
                },
                // Rounding each dot to whole pixels would make them uneven.
                snap: false,
                ..Quad::default()
            };
            renderer.fill_quad(quad, colour);
        };
        fill(bounds, CORNER * self.size, colours.tile);

        let places = [0.0, 1.0, 2.0].map(|n| (FIRST_DOT + n * DOT_SPACING) * self.size);
        let centres = places
            .iter()
            .flat_map(|y| places.iter().map(move |x| (x, y)));
        for (index, (dot, (x, y))) in self.avatar.dots.into_iter().zip(centres).enumerate() {
            let radius = radius(dot) * self.size;
            let corner = Point::new(bounds.x + x - radius, bounds.y + y - radius);
            let colour = if index == self.avatar.highlighted {
                colours.highlighted
            } else {
                colours.dot
            };
            let dot = Rectangle::new(corner, Size::new(2.0 * radius, 2.0 * radius));
            fill(dot, radius, colour);
        }
    }
}
