//! The write transaction, and in debug builds the guard against asking for the writer while holding it.
//!
//! All writes of a process queue for one connection, so a task that asks for it again inside its own transaction
//! waits for itself. That panics at once here, naming both places. A task is told apart from others, not the futures
//! it drives itself: two writers run side by side in one task (`join!`) are wrapped in [`apart`] each. A transaction
//! that waits for another task, which in turn writes, is not seen.

use sqlx::{Sqlite, SqliteConnection, Transaction};
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

tokio::task_local! {
    static LANE: u64;
}

/// Runs `f` as a writer of its own although it shares its task with others (`join!`).
#[doc(hidden)]
pub async fn apart<F: Future>(f: F) -> F::Output {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    LANE.scope(NEXT.fetch_add(1, Ordering::Relaxed), f).await
}

/// Who holds a transaction: the task, or the thread where there is none (`block_on`), and the lane of [`apart`].
type Key = (Option<tokio::task::Id>, Option<std::thread::ThreadId>, Option<u64>);

fn current() -> Key {
    let task = tokio::task::try_id();
    let thread = task.is_none().then(|| std::thread::current().id());
    (task, thread, LANE.try_with(|l| *l).ok())
}

/// The holder of a store's write transaction (kept in debug builds only).
#[derive(Clone, Debug, Default)]
pub(crate) struct Holder(Arc<Mutex<Option<(Key, &'static Location<'static>)>>>);

impl Holder {
    pub(crate) fn check(&self, caller: &'static Location<'static>) {
        if !cfg!(debug_assertions) {
            return;
        }
        let held = *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, at)) = held.filter(|(key, _)| *key == current()) {
            panic!("the writer was asked for at {caller} by the task that holds the write transaction begun at {at}");
        }
    }

    fn hold(&self, at: &'static Location<'static>) -> Held {
        if cfg!(debug_assertions) {
            *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some((current(), at));
        }
        Held(self.clone())
    }
}

struct Held(Holder);

impl Drop for Held {
    fn drop(&mut self) {
        *self.0.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// A transaction on the write connection, used like the connection itself.
pub(crate) struct WriteTx {
    tx: Transaction<'static, Sqlite>,
    held: Held,
}

impl WriteTx {
    pub(crate) fn new(tx: Transaction<'static, Sqlite>, holder: &Holder, at: &'static Location<'static>) -> Self {
        Self { tx, held: holder.hold(at) }
    }

    pub(crate) async fn commit(self) -> Result<(), sqlx::Error> {
        let Self { tx, held } = self;
        let done = tx.commit().await;
        drop(held);
        done
    }
}

impl Deref for WriteTx {
    type Target = SqliteConnection;
    fn deref(&self) -> &SqliteConnection {
        &self.tx
    }
}

impl DerefMut for WriteTx {
    fn deref_mut(&mut self) -> &mut SqliteConnection {
        &mut self.tx
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use crate::Store;

    #[tokio::test]
    #[should_panic(expected = "by the task that holds the write transaction begun at")]
    async fn asking_for_the_writer_inside_a_transaction_panics() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let _tx = store.begin_write().await.unwrap();
        store.writer();
    }

    #[tokio::test(flavor = "multi_thread")]
    #[should_panic(expected = "by the task that holds the write transaction begun at")]
    async fn a_second_transaction_in_the_same_task_panics() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let _tx = store.begin_write().await.unwrap();
        let _ = store.begin_write().await;
    }

    #[tokio::test]
    async fn another_task_waits_its_turn_and_so_does_a_writer_apart() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let tx = store.begin_write().await.unwrap();
        let other = store.clone();
        let waiting = tokio::spawn(async move { other.begin_write().await.unwrap().commit().await });
        tokio::task::yield_now().await;
        tx.commit().await.unwrap();
        waiting.await.unwrap().unwrap();
        let write = || async { super::apart(async { store.begin_write().await.unwrap().commit().await }).await.unwrap() };
        tokio::join!(write(), write(), write());
        // Ended without a commit: the next one is let in.
        drop(store.begin_write().await.unwrap());
        store.begin_write().await.unwrap().commit().await.unwrap();
    }
}
