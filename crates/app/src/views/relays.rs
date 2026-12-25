//! Where the user chooses the relays for signing in with a QR code.

use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget;
use nodyn_core::sign_in_relays::{RelayError, SignInRelays};

use crate::app::{Message, Typed};

/// The user's choice while they are making it.
pub struct RelayEditor {
    pub relays: SignInRelays,
    pub input: Typed,
    pub error: Option<RelayError>,
    /// True the first time Nodyn runs, when there is no earlier choice to go back to.
    first_time: bool,
}

impl RelayEditor {
    /// Starts from the suggested relays.
    pub fn first_time() -> Self {
        Self {
            first_time: true,
            ..Self::change(SignInRelays::suggested())
        }
    }

    /// Starts from the relays the user chose before.
    pub fn change(relays: SignInRelays) -> Self {
        Self {
            relays,
            input: Typed::default(),
            error: None,
            first_time: false,
        }
    }

    /// Adds the typed relay and empties the field. On failure, keeps the reason and returns
    /// false.
    pub fn add_typed(&mut self) -> bool {
        self.error = self.relays.add(&self.input.0).err();
        // Do not keep a pasted private key in the field.
        if matches!(self.error, None | Some(RelayError::PrivateKey)) {
            self.input = Typed::default();
        }
        self.error.is_none()
    }
}

pub fn relays(editor: &RelayEditor) -> Element<'_, Message> {
    let mut list = widget::settings::section().title("Sign-in relays");
    for (index, relay) in editor.relays.iter().enumerate() {
        list = list.add(row(index, relay));
    }
    let input = widget::text_input("wss://relay.example.com", editor.input.0.as_str())
        .on_input(|text| Message::RelayInput(Typed(text)))
        .on_submit(|_| Message::AddRelay);
    list = list.add(
        widget::Row::new()
            .spacing(8)
            .align_y(Alignment::Center)
            .push(input)
            .push(widget::button::standard("Add").on_press(Message::AddRelay)),
    );

    let mut column = widget::Column::new()
        .spacing(16)
        .push(widget::text::title3("Choose your sign-in relays"))
        .push(widget::text::body(
            "Nodyn and your signer meet on these relays when you sign in with a QR code. \
             Nodyn also looks there for the relay list in your profile, and reads only from the \
             relays in that list.",
        ))
        .push(widget::text::body(
            "Choose relays that your signer can reach. A pasted connection link uses its own \
             relays.",
        ))
        .push(list);
    if let Some(error) = &editor.error {
        column = column.push(widget::text::body(error.to_string()));
    }
    column.push(actions(editor)).into()
}

fn row(index: usize, relay: &str) -> Element<'_, Message> {
    widget::Row::new()
        .spacing(8)
        .align_y(Alignment::Center)
        .push(
            widget::text::body(relay)
                .wrapping(cosmic::iced::core::text::Wrapping::WordOrGlyph)
                .width(Length::Fill),
        )
        .push(widget::button::standard("Remove").on_press(Message::RemoveRelay(index)))
        .into()
}

fn actions(editor: &RelayEditor) -> Element<'_, Message> {
    let ready = !editor.relays.is_empty() || !editor.input.0.trim().is_empty();
    let save = if editor.first_time {
        "Continue"
    } else {
        "Save"
    };
    let mut actions = widget::Row::new()
        .spacing(8)
        .push(widget::button::suggested(save).on_press_maybe(ready.then_some(Message::SaveRelays)));
    if !editor.first_time {
        actions = actions.push(widget::button::standard("Cancel").on_press(Message::CancelRelays));
    }
    actions.into()
}

#[cfg(test)]
mod tests {
    use cosmic::iced::Size;
    use cosmic::iced::core::Settings;
    use iced_test::simulator::Simulator;

    use super::*;

    /// The narrowest window, less libcosmic's borders and this page's padding.
    const NARROW: Size = Size::new(296.0, 900.0);

    // Not the whole page: libcosmic's text input cannot be searched in a test.
    fn click(view: Element<'_, Message>, text: &str) -> Vec<Message> {
        let settings = Settings {
            fonts: crate::theme::FONTS.map(Into::into).to_vec(),
            default_font: cosmic::iced::Font::with_name(crate::theme::FONT_FAMILY),
            ..Settings::default()
        };
        let mut ui: Simulator<'_, Message, cosmic::Theme, cosmic::Renderer> =
            Simulator::with_size(settings, NARROW, view);
        let bounds = ui.find(text).unwrap().bounds();
        assert!(bounds.x + bounds.width <= NARROW.width, "{text} is cut off");
        ui.click(text).unwrap();
        ui.into_messages().collect()
    }

    #[test]
    fn buttons_fit_and_work() {
        let editor = RelayEditor::first_time();
        assert!(matches!(
            click(row(1, "wss://relay.example.com"), "Remove")[..],
            [Message::RemoveRelay(1)]
        ));
        assert!(matches!(
            click(actions(&editor), "Continue")[..],
            [Message::SaveRelays]
        ));
        let editor = RelayEditor::change(SignInRelays::suggested());
        assert!(matches!(
            click(actions(&editor), "Save")[..],
            [Message::SaveRelays]
        ));
        assert!(matches!(
            click(actions(&editor), "Cancel")[..],
            [Message::CancelRelays]
        ));
    }

    #[test]
    fn cannot_continue_without_a_relay() {
        let editor = RelayEditor {
            first_time: true,
            ..RelayEditor::change(SignInRelays::default())
        };
        assert!(click(actions(&editor), "Continue").is_empty());
    }
}
