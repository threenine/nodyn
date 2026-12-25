//! Pieces the views are built from.

mod avatar;
mod panel;
mod person;
mod toolbar;

pub use avatar::avatar;
pub use panel::{card, panel};
#[allow(unused_imports)] // See `person_row`.
pub use person::person_row;
pub use person::{Person, long_text, profile_header};
pub use toolbar::{account_button, toolbar};
