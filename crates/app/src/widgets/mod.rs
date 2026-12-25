//! Pieces the views are built from.

use cosmic::iced::core::renderer::Quad;
use cosmic::iced::core::widget::operation::{Focusable, Operation, Outcome, focusable};
use cosmic::iced::runtime::{Action, task};
use cosmic::iced::{Border, Rectangle};

use cosmic::prelude::*;
use cosmic::widget::Id;

use crate::theme::colours;

mod avatar;
mod long_list;
mod note_text;
mod panel;
mod person;
mod tabs;
#[cfg(test)]
pub mod testing;
mod toolbar;

pub use avatar::{Whose, avatar};
pub use long_list::{LongList, Scroll};
pub use note_text::NoteText;
pub use panel::{card, panel};
pub use person::{Person, author, long_text, one_line, person_row, profile_header, quiet_button};
pub use tabs::{filled, tabs};
pub use toolbar::{account_button, toolbar, toolbar_width};

/// The outline of something that has the keyboard focus.
fn focus_ring(bounds: Rectangle, theme: &cosmic::Theme) -> Quad {
    Quad {
        bounds,
        border: Border {
            color: colours(theme).selected_text,
            width: 2.0,
            radius: 6.0.into(),
        },
        ..Quad::default()
    }
}

/// Moves the keyboard focus to `target`, or to `otherwise` if that is not in the window.
pub fn focus_or<Message: 'static>(target: Id, otherwise: Id) -> Task<Message> {
    task::effect(Action::Widget(Box::new(focus_operation(target, otherwise))))
}

/// What [`focus_or`] runs.
pub fn focus_operation(target: Id, otherwise: Id) -> impl Operation + 'static {
    FocusOr {
        target,
        otherwise,
        found: false,
    }
}

struct FocusOr {
    target: Id,
    otherwise: Id,
    found: bool,
}

impl Operation for FocusOr {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn focusable(&mut self, id: Option<&Id>, _bounds: Rectangle, _state: &mut dyn Focusable) {
        self.found |= id == Some(&self.target);
    }

    fn finish(&self) -> Outcome<()> {
        let id = if self.found {
            &self.target
        } else {
            &self.otherwise
        };
        Outcome::Chain(Box::new(focusable::focus(id.clone())))
    }
}
