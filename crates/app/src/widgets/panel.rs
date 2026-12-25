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

/// A card with a title and content that scrolls. It has a Close button if there is something to
/// go back to.
pub fn panel<'a, Message: Clone + 'static>(
    title: &'a str,
    on_close: Option<Message>,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    let header = widget::Row::new()
        .align_y(Alignment::Center)
        // As tall without the button.
        .height(44)
        .padding([12, 12, 0, 24])
        .push(
            widget::text::heading(title)
                .class(theme::SECONDARY_TEXT)
                .width(Length::Fill),
        )
        .push_maybe(on_close.map(|on_close| widget::button::text("Close").on_press(on_close)));
    let content = widget::scrollable(
        widget::container(content)
            .padding([12, 24, 24, 24])
            .width(Length::Fill),
    )
    .height(Length::Fill);
    card(widget::Column::new().push(header).push(content))
}
