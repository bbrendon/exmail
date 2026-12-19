//! The cached directory handle used by protocol code.

use crate::access::{BookingStanding, FolderAccess, MailboxAccess};
use crate::resolve::{Delivery, Recipient};
use crate::snapshot::Snapshot;
use ex_store::{FolderRole, Store};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Store(#[from] ex_store::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// How often the store's change counter is checked for changes made by other processes. Changes made
    /// through the same `Store` handle invalidate the cache at once through its events.
    pub poll_interval: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(2),
        }
    }
}

struct Inner {
    store: Store,
    options: Options,
    current: RwLock<Option<Arc<Snapshot>>>,
    last_check: Mutex<Option<Instant>>,
    stale: AtomicBool,
    events: Mutex<tokio::sync::broadcast::Receiver<ex_store::DirectoryEvent>>,
    rebuild: tokio::sync::Mutex<()>,
    rebuilds: AtomicU64,
}

/// The directory: an in-memory, indexed copy of the store's directory tables, kept fresh by change events
/// (same process) and by polling the store's change counter (other processes, e.g. `exmail New-Mailbox`).
/// Cloning is cheap. If the store cannot be read, the last good snapshot keeps being served.
#[derive(Clone)]
pub struct Directory {
    inner: Arc<Inner>,
}

impl Directory {
    pub fn new(store: Store) -> Self {
        Self::with_options(store, Options::default())
    }

    pub fn with_options(store: Store, options: Options) -> Self {
        let events = Mutex::new(store.subscribe_directory());
        let inner = Arc::new(Inner {
            store,
            options,
            current: RwLock::new(None),
            last_check: Mutex::new(None),
            stale: AtomicBool::new(true),
            events,
            rebuild: tokio::sync::Mutex::new(()),
            rebuilds: AtomicU64::new(0),
        });
        Self { inner }
    }

    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    /// Marks the cache stale: the next query reloads.
    pub fn invalidate(&self) {
        self.inner.stale.store(true, Ordering::Release);
    }

    /// How many times the directory has been (re)loaded from the store.
    pub fn reloads(&self) -> u64 {
        self.inner.rebuilds.load(Ordering::Relaxed)
    }

    /// The current snapshot, reloaded first when it is out of date.
    pub async fn snapshot(&self) -> Result<Arc<Snapshot>> {
        let i = &*self.inner;
        if let Some(s) = self.fresh() {
            return Ok(s);
        }
        let _one_at_a_time = i.rebuild.lock().await;
        if let Some(s) = self.fresh() {
            return Ok(s);
        }
        let cur = i.current.read().unwrap().clone();
        let stale = i.stale.swap(false, Ordering::AcqRel);
        let generation = match i.store.directory_generation().await {
            Ok(g) => g,
            Err(e) => return self.keep_or_fail(cur, stale, e),
        };
        if let Some(c) = &cur
            && !stale
            && c.generation == generation
        {
            *i.last_check.lock().unwrap() = Some(Instant::now());
            return Ok(c.clone());
        }
        match i.store.directory_dump().await {
            Ok(dump) => {
                let snap = Arc::new(Snapshot::build(dump));
                *i.current.write().unwrap() = Some(snap.clone());
                *i.last_check.lock().unwrap() = Some(Instant::now());
                i.rebuilds.fetch_add(1, Ordering::Relaxed);
                Ok(snap)
            }
            Err(e) => self.keep_or_fail(cur, stale, e),
        }
    }

    fn keep_or_fail(
        &self,
        cur: Option<Arc<Snapshot>>,
        was_stale: bool,
        e: ex_store::Error,
    ) -> Result<Arc<Snapshot>> {
        if was_stale {
            self.inner.stale.store(true, Ordering::Release);
        }
        match cur {
            Some(c) => {
                tracing::warn!(error = %e, "directory reload failed; serving the previous snapshot");
                Ok(c)
            }
            None => Err(e.into()),
        }
    }

    /// Consumes pending store events: any of them (or a lagged receiver) means "reload".
    fn drain_events(&self) {
        use tokio::sync::broadcast::error::TryRecvError;
        let mut rx = self.inner.events.lock().unwrap();
        while let Ok(_) | Err(TryRecvError::Lagged(_)) = rx.try_recv() {
            self.inner.stale.store(true, Ordering::Release);
        }
    }

    /// The snapshot if it is current without asking the store.
    fn fresh(&self) -> Option<Arc<Snapshot>> {
        self.drain_events();
        let i = &*self.inner;
        if i.stale.load(Ordering::Acquire) {
            return None;
        }
        let cur = i.current.read().unwrap().clone()?;
        let checked = (*i.last_check.lock().unwrap())?;
        (checked.elapsed() < i.options.poll_interval).then_some(cur)
    }

    // ------------------------------------------------------------------ conveniences over the snapshot

    pub async fn resolve(&self, address: &str) -> Result<Option<Recipient>> {
        Ok(self.snapshot().await?.resolve(address))
    }

    pub async fn route<S: AsRef<str>>(&self, addresses: &[S]) -> Result<Delivery> {
        Ok(self.snapshot().await?.route(addresses))
    }

    pub async fn mailbox_access(&self, user: i64, mailbox: i64) -> Result<MailboxAccess> {
        Ok(self.snapshot().await?.mailbox_access(user, mailbox))
    }

    pub async fn can_send_as(&self, user: i64, mailbox: i64) -> Result<bool> {
        Ok(self.snapshot().await?.can_send_as(user, mailbox))
    }

    pub async fn can_send_on_behalf(&self, user: i64, mailbox: i64) -> Result<bool> {
        Ok(self.snapshot().await?.can_send_on_behalf(user, mailbox))
    }

    /// Effective rights on a folder; looks the folder up in the store to learn its mailbox and role.
    pub async fn folder_access(&self, user: Option<i64>, folder_id: i64) -> Result<FolderAccess> {
        let mailbox = self.inner.store.folder_account_id(folder_id).await?;
        let role = self.inner.store.folder(mailbox, folder_id).await?.role();
        Ok(self
            .snapshot()
            .await?
            .folder_access(user, mailbox, folder_id, role))
    }

    /// Like [`Directory::folder_access`] for a caller that already knows the mailbox and the folder's role.
    pub async fn folder_access_in(
        &self,
        user: Option<i64>,
        mailbox: i64,
        folder_id: i64,
        role: Option<FolderRole>,
    ) -> Result<FolderAccess> {
        Ok(self
            .snapshot()
            .await?
            .folder_access(user, mailbox, folder_id, role))
    }

    pub async fn booking_standing(
        &self,
        requester: Option<i64>,
        resource: i64,
    ) -> Result<BookingStanding> {
        Ok(self.snapshot().await?.booking_standing(requester, resource))
    }
}
