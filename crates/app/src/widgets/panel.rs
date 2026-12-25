//! The rounded cards the window is made of, and the panel that opens on one.

use cosmic::cosmic_theme::Layer;
use cosmic::iced::widget::container;
use cosmic::iced::{Alignment, Border, Length};
use cosmic::prelude::*;
use cosmic::widget;

use crate::theme;

const RADIUS: f32 = 16.0;

/// A raised, rounded area that fills the space it is given.
pub fn card<'a, Message: 'static>(
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    widget::layer_container(content)
        .layer(Layer::Primary)
        .class(cosmic::theme::Container::custom(|theme| container::Style {
            border: Border {
                radius: RADIUS.into(),
                ..Border::default()
            },
            ..cosmic::theme::Container::primary(theme.cosmic(), theme.transparent)
        }))
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// A card with a title, a Close button and content that scrolls.
pub fn panel<'a, Message: Clone + 'static>(
    title: &'a str,
    on_close: Message,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    let header = widget::Row::new()
        .align_y(Alignment::Center)
        .padding([12, 12, 0, 24])
        .push(
            widget::text::heading(title)
                .class(theme::SECONDARY_TEXT)
                .width(Length::Fill),
        )
        .push(widget::button::text("Close").on_press(on_close));
    let content = widget::scrollable(
        widget::container(content)
            .padding([12, 24, 24, 24])
            .width(Length::Fill),
    )
    .height(Length::Fill);
    card(widget::Column::new().push(header).push(content))
}
