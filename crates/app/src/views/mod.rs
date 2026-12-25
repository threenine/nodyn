//! What the window shows.

mod account;
mod home;
mod notes;
mod profile;
mod relays;
mod sign_in;

use account::account;
pub use home::{Home, Panel, View, home};
pub use notes::list_id;
use notes::notes;
use profile::profile;
pub use relays::{RelayEditor, relays};
pub use sign_in::{scan, sign_in, waiting};
