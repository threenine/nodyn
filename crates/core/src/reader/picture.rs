//! Downloads the user's own picture when the recorder says which one is wanted.

use std::sync::Arc;

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{Notify, watch};

use super::recorder::Record;
use crate::picture::{Address, Network, Picture};

/// Downloads each picture that is wanted, until the recorder stops. A new address ends the
/// download of the old one. After a failure, `retry` is the only thing that tries again.
///
/// A task of its own, so that a slow host holds up nothing else.
pub(super) async fn download(
    network: Network,
    mut wanted: watch::Receiver<Option<Address>>,
    retry: Arc<Notify>,
    records: UnboundedSender<Record>,
) {
    loop {
        let address = wanted.borrow_and_update().clone();
        let mut has_failed = false;
        if let Some(address) = address {
            tokio::select! {
                changed = wanted.changed() => match changed {
                    Ok(()) => continue,
                    Err(_) => return,
                },
                picture = network.picture(&address, Picture::SIZE) => match picture {
                    Some(picture) => {
                        // Fails only once the app has stopped reading.
                        let _ = records.send(Record::Picture { address, picture });
                    }
                    None => has_failed = true,
                },
            }
        }
        tokio::select! {
            changed = wanted.changed() => if changed.is_err() {
                return;
            },
            () = retry.notified(), if has_failed => {}
        }
    }
}
