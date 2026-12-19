//! MAPI/HTTP session contexts (MS-OXCMAPIHTTP 3.2.1, 3.2.5): created by Connect/Bind, identified by the
//! `MapiContext` cookie, protected by a rolling `MapiSequence` cookie (one request at a time per session),
//! bound to the authenticated account and expired after an idle period.

use crate::{nspi::NspiSession, rop::EmsmdbSession};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// How long a session survives without requests (reported to clients as `X-ExpirationInfo`).
pub const SESSION_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Sessions one account may hold at the same time (all endpoints together).
// The unit tests run in one process with one store each, all with the same account ids, over the one `SESSIONS` table:
// the quota would evict the session of a test that is still running (ecContextNotFound).
pub const MAX_SESSIONS_PER_ACCOUNT: usize = if cfg!(test) { 1 << 30 } else { 64 };

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Endpoint {
    Emsmdb,
    Nspi,
}

impl Endpoint {
    /// The URL path (and cookie path) of the endpoint.
    pub fn path(self) -> &'static str {
        match self {
            Endpoint::Emsmdb => "/mapi/emsmdb",
            Endpoint::Nspi => "/mapi/nspi",
        }
    }
}

/// Why a session could not be used, mapped to `X-ResponseCode` by the HTTP layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionError {
    /// The session cookie is unknown, expired, for another endpoint or for another user (10).
    ContextNotFound,
    /// The sequence cookie is stale, wrong, or another request is in flight (15).
    InvalidSequence,
}

#[derive(Debug)]
struct Inner {
    last_active: Instant,
    busy: bool,
    next_seq: String,
    #[allow(dead_code)]
    prev_seq: String,
}

pub struct Session {
    pub id: String,
    /// Value of the `sid` cookie (a stable identifier of the session for load balancers and logs).
    pub sid: String,
    pub endpoint: Endpoint,
    pub account_id: i64,
    inner: Mutex<Inner>,
    pub emsmdb: tokio::sync::Mutex<EmsmdbSession>,
    /// Wakes NotificationWait without taking the EMSMDB lock.
    pub notify: Arc<crate::notify::NotifyShared>,
    pub nspi: tokio::sync::Mutex<NspiSession>,
}

fn new_cookie() -> String {
    Uuid::new_v4().simple().to_string()
}

impl Session {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The sequence cookie the client has to present next.
    pub fn next_sequence(&self) -> String {
        self.lock().next_seq.clone()
    }

    /// Starts a sequenced request. Fails if another request is running or the cookie is not the current one.
    /// Returns the cookie to put in the response (the one the client presents next time).
    pub fn begin_sequence(&self, presented: &str) -> Result<String, SessionError> {
        let mut g = self.lock();
        if g.busy || !presented.eq_ignore_ascii_case(&g.next_seq) {
            return Err(SessionError::InvalidSequence);
        }
        g.busy = true;
        g.prev_seq = std::mem::replace(&mut g.next_seq, new_cookie());
        g.last_active = Instant::now();
        Ok(g.next_seq.clone())
    }

    /// Ends a sequenced request.
    pub fn end_sequence(&self) {
        let mut g = self.lock();
        g.busy = false;
        g.last_active = Instant::now();
    }

    pub fn touch(&self) {
        self.lock().last_active = Instant::now();
    }

    fn expired(&self, now: Instant) -> bool {
        let g = self.lock();
        !g.busy && now.duration_since(g.last_active) > SESSION_TIMEOUT
    }
}

/// All live sessions of the process.
#[derive(Default)]
pub struct SessionStore {
    map: Mutex<HashMap<String, Arc<Session>>>,
}

/// The process-wide session table (`ex_mapi::handle` receives no place to keep state).
pub static SESSIONS: LazyLock<SessionStore> = LazyLock::new(SessionStore::default);

impl SessionStore {
    fn map(&self) -> MutexGuard<'_, HashMap<String, Arc<Session>>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Creates a session. An account may hold at most [`MAX_SESSIONS_PER_ACCOUNT`]; the least recently
    /// active one is dropped to make room (clients that lost their session simply reconnect).
    pub fn create(&self, endpoint: Endpoint, account_id: i64, emsmdb: EmsmdbSession) -> Arc<Session> {
        {
            let mut map = self.map();
            let mut mine: Vec<(Instant, String)> =
                map.values().filter(|s| s.account_id == account_id).map(|s| (s.lock().last_active, s.id.clone())).collect();
            if mine.len() >= MAX_SESSIONS_PER_ACCOUNT {
                mine.sort();
                for (_, id) in mine.iter().take(mine.len() + 1 - MAX_SESSIONS_PER_ACCOUNT) {
                    map.remove(id);
                }
            }
        }
        let s = Arc::new(Session {
            id: new_cookie(),
            sid: Uuid::new_v4().to_string(),
            endpoint,
            account_id,
            inner: Mutex::new(Inner { last_active: Instant::now(), busy: false, next_seq: new_cookie(), prev_seq: String::new() }),
            notify: emsmdb.notify.clone(),
            emsmdb: tokio::sync::Mutex::new(emsmdb),
            nspi: tokio::sync::Mutex::new(NspiSession::default()),
        });
        self.map().insert(s.id.clone(), s.clone());
        s
    }

    /// Finds a live session for this endpoint and account.
    pub fn lookup(&self, id: &str, endpoint: Endpoint, account_id: i64) -> Result<Arc<Session>, SessionError> {
        let s = self.map().get(id).cloned().ok_or(SessionError::ContextNotFound)?;
        if s.endpoint != endpoint || s.account_id != account_id || s.expired(Instant::now()) {
            return Err(SessionError::ContextNotFound);
        }
        Ok(s)
    }

    /// The notification state of every EMSMDB session of a mailbox (the advisors a store event reaches).
    pub fn notifiers(&self, account_id: i64) -> Vec<Arc<crate::notify::NotifyShared>> {
        self.map().values().filter(|s| s.account_id == account_id && s.endpoint == Endpoint::Emsmdb).map(|s| s.notify.clone()).collect()
    }

    pub fn destroy(&self, id: &str) {
        self.map().remove(id);
    }

    /// Drops sessions idle for longer than [`SESSION_TIMEOUT`]. Called on every request.
    pub fn sweep(&self) {
        let now = Instant::now();
        self.map().retain(|_, s| !s.expired(now));
    }

    pub fn len(&self) -> usize {
        self.map().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Test hook: pretends the session has been idle for `by`.
    #[cfg(test)]
    pub fn age(&self, id: &str, by: Duration) {
        if let Some(s) = self.map().get(id) {
            let mut g = s.lock();
            g.last_active = g.last_active.checked_sub(by).unwrap_or(g.last_active);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::MailboxIdentity;

    fn sess(store: &SessionStore, account: i64) -> Arc<Session> {
        store.create(Endpoint::Emsmdb, account, EmsmdbSession::new(MailboxIdentity::new(account, "a@example.test", "A", "mail.example.test"), 1252))
    }

    #[test]
    fn sequence_cookie_rolls_and_rejects_reuse() {
        let store = SessionStore::default();
        let s = sess(&store, 1);
        let c0 = s.next_sequence();
        let c1 = s.begin_sequence(&c0).unwrap();
        assert_ne!(c0, c1);
        // A second request while the first runs is a sequencing violation.
        assert_eq!(s.begin_sequence(&c1), Err(SessionError::InvalidSequence));
        s.end_sequence();
        // The old cookie no longer works, the new one does.
        assert_eq!(s.begin_sequence(&c0), Err(SessionError::InvalidSequence));
        assert!(s.begin_sequence(&c1).is_ok());
        assert_eq!(s.begin_sequence("garbage"), Err(SessionError::InvalidSequence));
    }

    #[test]
    fn lookup_checks_endpoint_and_account() {
        let store = SessionStore::default();
        let s = sess(&store, 7);
        assert!(store.lookup(&s.id, Endpoint::Emsmdb, 7).is_ok());
        assert_eq!(store.lookup(&s.id, Endpoint::Nspi, 7).err(), Some(SessionError::ContextNotFound));
        assert_eq!(store.lookup(&s.id, Endpoint::Emsmdb, 8).err(), Some(SessionError::ContextNotFound));
        assert_eq!(store.lookup("nope", Endpoint::Emsmdb, 7).err(), Some(SessionError::ContextNotFound));
        store.destroy(&s.id);
        assert_eq!(store.lookup(&s.id, Endpoint::Emsmdb, 7).err(), Some(SessionError::ContextNotFound));
    }

    #[test]
    fn idle_sessions_expire_but_busy_ones_do_not() {
        let store = SessionStore::default();
        let a = sess(&store, 1);
        let b = sess(&store, 1);
        let seq = b.next_sequence();
        b.begin_sequence(&seq).unwrap();
        store.age(&a.id, SESSION_TIMEOUT + Duration::from_secs(1));
        store.age(&b.id, SESSION_TIMEOUT + Duration::from_secs(1));
        assert_eq!(store.lookup(&a.id, Endpoint::Emsmdb, 1).err(), Some(SessionError::ContextNotFound));
        store.sweep();
        assert_eq!(store.len(), 1);
        assert!(store.lookup(&b.id, Endpoint::Emsmdb, 1).is_ok());
    }
}
