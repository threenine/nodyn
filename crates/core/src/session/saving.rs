//! Saving the session again after the signer has moved to other relays, in the background.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::Mutex;

use super::{Session, SessionStore};
use crate::signer::SignInError;

/// Keeps a session that is being saved from coming back after the user signs out. One for each
/// sign-in.
#[derive(Debug, Clone, Default)]
pub struct Saving {
    is_over: Arc<AtomicBool>,
    /// Held while saving.
    in_progress: Arc<Mutex<()>>,
}

impl Saving {
    /// Saves the session, unless the user has signed out.
    ///
    /// # Errors
    ///
    /// Returns an error if the store cannot be written.
    pub async fn save(
        &self,
        store: &impl SessionStore,
        session: &Session,
    ) -> Result<(), SignInError> {
        let _saving = self.in_progress.lock().await;
        if self.is_over.load(Ordering::SeqCst) {
            return Ok(());
        }
        store.save(session).await
    }

    /// Ends this sign-in: nothing more is saved. Wait for what this returns before deleting the
    /// session, because one may be half saved.
    pub fn end(&mut self) -> impl Future<Output = ()> + use<> {
        let ended = std::mem::take(self);
        ended.is_over.store(true, Ordering::SeqCst);
        async move { drop(ended.in_progress.lock().await) }
    }
}

#[cfg(test)]
mod tests {
    use futures::{FutureExt, pin_mut};
    use tokio::sync::oneshot::{Receiver, Sender, channel};

    use super::*;
    use crate::session::MemoryStore;

    /// A keyring that finishes saving when it is told to.
    struct Slow {
        store: MemoryStore,
        go: Mutex<Option<Receiver<()>>>,
    }

    impl Slow {
        fn new() -> (Sender<()>, Self) {
            let (send, go) = channel();
            let (store, go) = (MemoryStore::default(), Mutex::new(Some(go)));
            (send, Self { store, go })
        }
    }

    impl SessionStore for Slow {
        async fn load(&self) -> Result<Option<Session>, SignInError> {
            self.store.load().await
        }

        async fn save(&self, session: &Session) -> Result<(), SignInError> {
            let go = self.go.lock().await.take();
            go.unwrap().await.unwrap();
            self.store.save(session).await
        }

        async fn clear(&self) -> Result<(), SignInError> {
            self.store.clear().await
        }
    }

    fn session() -> Session {
        Session {
            client_secret_key: String::new(),
            bunker_uri: String::new(),
            user_public_key: String::new(),
            sign_in_relays: None,
        }
    }

    #[tokio::test]
    async fn signing_out_waits_for_a_save_in_progress() {
        let (go, store) = Slow::new();
        let mut saving = Saving::default();
        let (session, earlier) = (session(), saving.clone());
        let save = earlier.save(&store, &session);
        pin_mut!(save);
        assert!(save.as_mut().now_or_never().is_none());

        let ended = saving.end();
        pin_mut!(ended);
        assert!(ended.as_mut().now_or_never().is_none());
        go.send(()).unwrap();
        save.await.unwrap();
        ended.await;
        // Only now is it deleted, so it is gone.
        assert!(store.load().await.unwrap().is_some());
        store.clear().await.unwrap();
    }

    #[tokio::test]
    async fn nothing_is_saved_after_signing_out() {
        let store = MemoryStore::default();
        let mut saving = Saving::default();
        let late = saving.clone();
        saving.end().await;
        late.save(&store, &session()).await.unwrap();
        assert!(store.load().await.unwrap().is_none());
        // The next sign-in is not held back.
        saving.save(&store, &session()).await.unwrap();
        assert!(store.load().await.unwrap().is_some());
    }
}
