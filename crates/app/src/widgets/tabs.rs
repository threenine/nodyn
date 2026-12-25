//! A row of choices, of which one is chosen.

use cosmic::iced::widget::container;
use cosmic::iced::{Background, Border, Color, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, Id, button};

use crate::app::Message;
use crate::theme::colours;

/// At each side of a name.
const PADDING: u16 = 14;
/// The same, where there is little room.
const TIGHT: u16 = 6;

/// One choice: its name, an ID for the keyboard focus, whether it is chosen, and what choosing it
/// does.
pub type Tab<'a> = (&'a str, Id, bool, Message);

/// `is_tight` is for the narrowest windows.
pub fn tabs<'a>(tabs: impl IntoIterator<Item = Tab<'a>>, is_tight: bool) -> Element<'a, Message> {
    let padding = if is_tight { TIGHT } else { PADDING };
    let mut row = widget::Row::new().spacing(2);
    for choice in tabs {
        row = row.push(tab(choice, padding));
    }
    widget::container(row)
        .padding(2)
        .class(filled(
            |theme| theme.cosmic().background(false).base.into(),
            10.0,
        ))
        .into()
}

fn tab((name, id, is_open, message): Tab<'_>, padding: u16) -> Element<'_, Message> {
    let mut text = widget::text::body(name);
    if is_open {
        text = text.font(cosmic::font::semibold());
    }
    let style = move |filled: bool| {
        move |focused: bool, theme: &cosmic::Theme| {
            let colours = colours(theme);
            let mut style = button::Style::new();
            style.border_radius = 8.0.into();
            style.background = filled.then_some(Background::Color(colours.selected_background));
            style.text_color = (!is_open).then_some(colours.secondary_text);
            if focused {
                style.border_width = 2.0;
                style.border_color = colours.selected_text;
            }
            style
        }
    };
    button::custom(widget::container(text).center_y(Length::Fill))
        .id(id)
        .padding([0, padding])
        .height(36)
        .class(cosmic::theme::Button::Custom {
            active: Box::new(style(is_open)),
            disabled: Box::new(move |theme| style(is_open)(false, theme)),
            hovered: Box::new(style(true)),
            pressed: Box::new(style(true)),
        })
        .on_press(message)
        .into()
}

/// An area in one colour, with rounded corners.
pub fn filled<'a>(
    colour: fn(&cosmic::Theme) -> Color,
    radius: f32,
) -> cosmic::theme::Container<'a> {
    cosmic::theme::Container::custom(move |theme| container::Style {
        background: Some(Background::Color(colour(theme))),
        border: Border {
            radius: radius.into(),
            ..Border::default()
        },
        ..container::Style::default()
    })
}
