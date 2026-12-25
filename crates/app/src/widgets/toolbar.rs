//! The column of buttons on the left: one for each view, then Refresh and Account.

use cosmic::iced::core::image::Handle;
use cosmic::iced::{Alignment, Background, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, Id, button};

use nodyn_core::profile::PersonKey;

use super::{Whose, avatar, card};
use crate::app::Message;
use crate::theme::colours;
use crate::views::{Home, Panel, View};

const PADDING: f32 = 8.0;
const SPACING: f32 = 4.0;
const ITEM_HEIGHT: f32 = 60.0;
/// So that every item fits the smallest window.
const SHORT_ITEM_HEIGHT: f32 = 56.0;

/// The six items, with the gaps between them and around the space that pushes the last two to
/// the bottom.
const fn items_height(item: f32) -> f32 {
    6.0 * item + 6.0 * SPACING + 2.0 * PADDING
}

/// The Account button. Focus returns here when a panel closes.
pub fn account_button() -> Id {
    Id::new("toolbar-account")
}

/// How wide the toolbar is, by whether there is a right column.
pub fn toolbar_width(wide: bool) -> f32 {
    if wide { 88.0 } else { 76.0 }
}

/// `height` is the space available. The items scroll if they need more.
/// `picture` is the user's, if they have one.
pub fn toolbar<'a>(
    home: Home,
    user: PersonKey,
    picture: Option<&Handle>,
    wide: bool,
    height: f32,
) -> Element<'a, Message> {
    // Less at the sides when narrow, or the focus ring touches the longest labels.
    let sides = if wide { PADDING } else { 4.0 };
    let item_height = if height < items_height(ITEM_HEIGHT) {
        SHORT_ITEM_HEIGHT
    } else {
        ITEM_HEIGHT
    };
    let item = |label, id, picture, current, on_press| {
        item(label, id, picture, current, on_press, item_height)
    };
    let view = |view: View, id, svg| {
        // A profile opens from the view, which is still where the user is.
        let current = home.panel != Some(Panel::Account) && home.view == view;
        item(view.name(), id, icon(svg), current, Message::Show(view))
    };
    let items = widget::Column::new()
        .spacing(SPACING)
        .padding([PADDING, sides])
        .push(view(
            View::Feed,
            Id::new("toolbar-feed"),
            include_bytes!("../../../../resources/icons/toolbar/feed.svg"),
        ))
        .push(view(
            View::Notes,
            Id::new("toolbar-notes"),
            include_bytes!("../../../../resources/icons/toolbar/notes.svg"),
        ))
        .push(view(
            View::Following,
            Id::new("toolbar-following"),
            include_bytes!("../../../../resources/icons/toolbar/following.svg"),
        ))
        .push(view(
            View::Followers,
            Id::new("toolbar-followers"),
            include_bytes!("../../../../resources/icons/toolbar/followers.svg"),
        ))
        // Not `Length::Fill`, which has no meaning inside something that scrolls.
        .push(widget::Space::new().height((height - items_height(item_height)).max(0.0)))
        .push(item(
            "Refresh",
            Id::new("toolbar-refresh"),
            icon(include_bytes!(
                "../../../../resources/icons/toolbar/refresh.svg"
            )),
            false,
            Message::Refresh,
        ))
        .push(item(
            "Account",
            account_button(),
            avatar(user, 32.0, Whose::User(picture)),
            home.panel == Some(Panel::Account),
            Message::OpenAccount,
        ));
    widget::container(card(widget::scrollable(items).height(Length::Fill)))
        .width(toolbar_width(wide))
        .into()
}

fn icon<'a>(svg: &'static [u8]) -> Element<'a, Message> {
    // Symbolic, so it takes the button's colour.
    let icon = widget::icon::from_svg_bytes(svg).symbolic(true);
    icon.icon().size(20).into()
}

fn item<'a>(
    label: &'a str,
    id: Id,
    picture: Element<'a, Message>,
    current: bool,
    on_press: Message,
    height: f32,
) -> Element<'a, Message> {
    let mut text = widget::text::caption(label);
    if current {
        text = text.font(cosmic::font::bold());
    }
    let content = widget::Column::new()
        .spacing(4)
        .align_x(Alignment::Center)
        .push(picture)
        .push(text);
    button::custom(
        widget::container(content)
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    )
    .id(id)
    .padding(0)
    .width(Length::Fill)
    .height(height)
    .class(class(current))
    .on_press(on_press)
    .into()
}

fn class(current: bool) -> cosmic::theme::Button {
    cosmic::theme::Button::Custom {
        active: Box::new(move |focused, theme| style(theme, current, current, focused)),
        disabled: Box::new(move |theme| style(theme, current, current, false)),
        hovered: Box::new(move |focused, theme| style(theme, current, true, focused)),
        pressed: Box::new(move |focused, theme| style(theme, current, true, focused)),
    }
}

fn style(theme: &cosmic::Theme, current: bool, filled: bool, focused: bool) -> button::Style {
    let colours = colours(theme);
    let text = if current {
        colours.selected_text
    } else {
        colours.secondary_text
    };
    let mut style = button::Style::new();
    style.border_radius = 10.0.into();
    style.background = filled.then_some(Background::Color(colours.selected_background));
    style.text_color = Some(text);
    style.icon_color = Some(text);
    if focused {
        // Drawn inside the button, so scrolling never cuts it off.
        style.border_width = 2.0;
        style.border_color = colours.selected_text;
    }
    style
}
