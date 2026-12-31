//! What the window shows.

mod account;
mod checking;
mod feed;
mod home;
mod note;
mod notes;
mod people;
mod profile;
mod relays;
mod sign_in;

use account::account;
pub use account::{PictureSwitch, UserRelays};
use checking::{Below, Reach, Signer};
use feed::feed;
pub use feed::list_id as feed_list_id;
pub use home::{Home, Known, Panel, View, WIDE, home};
pub use notes::list_id as notes_list_id;
use notes::notes;
use people::{List, people, people_panel};
pub use people::{list_id as people_list_id, panel_row_id};
use profile::{profile, relation};
pub use relays::{RelayEditor, relays};
pub use sign_in::{left_behind, scan, sign_in, waiting};
