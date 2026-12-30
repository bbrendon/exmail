//! `GET /mail/api/v1/events`: Server-Sent Events of the session's mailbox, fed by `Store::subscribe()` (the source
//! IMAP IDLE, ActiveSync Ping and OWA's notifications wait on).
//!
//! Events (`event:` name, JSON `data:`):
//! * `ready` `{}` once the stream is subscribed;
//! * `change` `{"folderIds":["12",..]}`: the contents of these folders changed (a burst is coalesced);
//!   `{"folderIds":[],"hierarchy":true}` when the folder tree changed. When calendar, contact or task folders are
//!   among them, `"types":["calendar","contacts",..]` says which kinds (mail folders are not named), so a view reloads
//!   only for its own kind;
//! * `resync` `{}`: events were lost (a slow reader), the client reloads what it shows;
//! * `signedOut` `{}`: the session ended (sign-out, expiry or a new password) or web access was turned off
//!   ([`crate::access`]); the stream then ends.
//!
//! A comment line goes out every [`KEEPALIVE`] so proxies keep the connection, and each one rechecks the session
//! without counting as activity. At most [`MAX_PER_ACCOUNT`] streams per account are open at a time (429 above).

use crate::api::{error, unauthenticated};
use crate::session;
use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use ex_http::AppState;
use ex_store::Account;
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tokio::sync::broadcast::error::{RecvError, TryRecvError};

pub const KEEPALIVE: Duration = Duration::from_secs(25);
pub const MAX_PER_ACCOUNT: usize = 8;
/// Events taken in one coalesced `change` at most (a bulk operation sends one per item).
const COALESCE: usize = 512;

/// Open streams by mailbox database and account (several stores in one process, as in the tests, keep apart).
type Key = (PathBuf, i64);

fn open_streams() -> &'static Mutex<HashMap<Key, usize>> {
    static M: OnceLock<Mutex<HashMap<Key, usize>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

/// One open stream of an account; dropping it (the client went away, the stream ended) frees the slot.
struct Slot(Key);

impl Slot {
    fn take(data_dir: &Path, account_id: i64) -> Option<Self> {
        let key = (data_dir.to_path_buf(), account_id);
        let mut m = open_streams().lock().unwrap_or_else(|e| e.into_inner());
        let n = m.entry(key.clone()).or_default();
        if *n >= MAX_PER_ACCOUNT {
            return None;
        }
        *n += 1;
        Some(Slot(key))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut m = open_streams().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = m.get_mut(&self.0) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                m.remove(&self.0);
            }
        }
    }
}

struct Stream {
    state: AppState,
    /// The signed-in user.
    actor_id: i64,
    /// The mailbox the events are about.
    account_id: i64,
    password_tag: [u8; 32],
    token: String,
    rx: tokio::sync::broadcast::Receiver<ex_store::ChangeEvent>,
    keepalive: tokio::time::Interval,
    started: bool,
    done: bool,
    /// The kind of each folder of the mailbox (by `folder_class`), refreshed when an unknown folder shows up.
    kinds: HashMap<i64, &'static str>,
    _slot: Slot,
}

/// The kind of a folder for the `types` hint: `mail` for every folder that is not a calendar, contacts, tasks or notes.
fn kind_of(f: &ex_store::Folder) -> &'static str {
    let c = f.folder_class.to_ascii_lowercase();
    if c.starts_with("ipf.appointment") {
        "calendar"
    } else if c.starts_with("ipf.contact") {
        "contacts"
    } else if c.starts_with("ipf.task") {
        "tasks"
    } else if c.starts_with("ipf.stickynote") {
        "notes"
    } else {
        "mail"
    }
}

fn frame(event: &str, data: &str) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

impl Stream {
    /// Kinds of `folders` other than mail.
    async fn types(&mut self, folders: &BTreeSet<i64>, hierarchy: bool) -> BTreeSet<&'static str> {
        if (hierarchy || folders.iter().any(|f| !self.kinds.contains_key(f)))
            && let Ok(all) = self.state.store.folders(self.account_id).await
        {
            self.kinds = all.iter().map(|f| (f.id, kind_of(f))).collect();
        }
        folders.iter().filter_map(|f| self.kinds.get(f).copied()).filter(|k| *k != "mail").collect()
    }

    async fn still_signed_in(&self) -> bool {
        let Some(s) = session::sessions(&self.state.config.data_dir).peek(&self.token).await else { return false };
        if s.account_id != self.actor_id || !crate::mailboxes::may_open(&self.state, self.actor_id, self.account_id).await {
            return false;
        }
        // Disabled or gone in AD; a passing store error is not a sign-out.
        if self.state.store.account_sign_in_refused(self.actor_id).await.unwrap_or(false) {
            return false;
        }
        match self.state.store.account(self.actor_id).await {
            Ok(a) => session::current_tag(&self.state.store, &a).await.map_or(true, |t| t == self.password_tag),
            Err(ex_store::Error::NotFound) => false,
            // A passing store error is not a sign-out.
            Err(_) => true,
        }
    }

    /// Web access of the signed-in user and of the mailbox watched; a switch that cannot be read is a no.
    async fn web_access(&self) -> bool {
        matches!(crate::access::allowed(&self.state, self.actor_id).await, Ok(true))
            && (self.account_id == self.actor_id || matches!(crate::access::allowed(&self.state, self.account_id).await, Ok(true)))
    }

    /// The end of a stream whose user may not read on: the client asks for its session and learns why.
    fn sign_out(&mut self) -> Option<String> {
        self.done = true;
        Some(frame("signedOut", "{}"))
    }

    /// The next chunk of the stream, or `None` at its end.
    async fn next(&mut self) -> Option<String> {
        if self.done {
            return None;
        }
        if !self.started {
            self.started = true;
            // `retry`: how long the browser waits before it reconnects on its own.
            return Some(format!("retry: 5000\n{}", frame("ready", "{}")));
        }
        loop {
            tokio::select! {
                ev = self.rx.recv() => match ev {
                    Ok(ev) => {
                        let mut folders = BTreeSet::new();
                        let mut hierarchy = false;
                        let mut lagged = false;
                        let own = self.account_id;
                        let mut take = |ev: ex_store::ChangeEvent, folders: &mut BTreeSet<i64>| {
                            if ev.account_id == own {
                                match ev.folder_id {
                                    Some(f) => { folders.insert(f); }
                                    None => hierarchy = true,
                                }
                            }
                        };
                        take(ev, &mut folders);
                        for _ in 0..COALESCE {
                            match self.rx.try_recv() {
                                Ok(ev) => take(ev, &mut folders),
                                Err(TryRecvError::Lagged(_)) => { lagged = true; break; }
                                Err(_) => break,
                            }
                        }
                        if !lagged && folders.is_empty() && !hierarchy {
                            continue;
                        }
                        if !self.web_access().await {
                            return self.sign_out();
                        }
                        if lagged {
                            return Some(frame("resync", "{}"));
                        }
                        let ids: Vec<String> = folders.iter().map(i64::to_string).collect();
                        let mut data = if hierarchy {
                            serde_json::json!({ "folderIds": ids, "hierarchy": true })
                        } else {
                            serde_json::json!({ "folderIds": ids })
                        };
                        let types = self.types(&folders, hierarchy).await;
                        if !types.is_empty() {
                            data["types"] = serde_json::json!(types);
                        }
                        return Some(frame("change", &data.to_string()));
                    }
                    Err(RecvError::Lagged(_)) => return if self.web_access().await { Some(frame("resync", "{}")) } else { self.sign_out() },
                    Err(RecvError::Closed) => {
                        self.done = true;
                        return None;
                    }
                },
                _ = self.keepalive.tick() => {
                    if !self.still_signed_in().await || !self.web_access().await {
                        return self.sign_out();
                    }
                    return Some(": keepalive\n\n".to_owned());
                }
            }
        }
    }
}

/// `GET /mail/api/v1/events` for a signed-in session of `actor` (`token`: its cookie value); `account` is the mailbox.
pub async fn stream(state: &AppState, actor: &Account, account: &Account, token: String) -> Response {
    let Some(slot) = Slot::take(&state.config.data_dir, actor.id) else {
        let mut r = error(StatusCode::TOO_MANY_REQUESTS, "TooManyRequests", "Too many open event streams for this mailbox.");
        r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("30"));
        return r;
    };
    let Some(s) = session::sessions(&state.config.data_dir).peek(&token).await else {
        return unauthenticated();
    };
    let mut keepalive = tokio::time::interval_at(tokio::time::Instant::now() + KEEPALIVE, KEEPALIVE);
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let st = Stream {
        state: state.clone(),
        actor_id: actor.id,
        account_id: account.id,
        password_tag: s.password_tag,
        token,
        // Subscribed before the answer goes out: nothing after `ready` is missed.
        rx: state.store.subscribe(),
        keepalive,
        started: false,
        done: false,
        kinds: HashMap::new(),
        _slot: slot,
    };
    let body = futures_util::stream::unfold(st, |mut st| async move { st.next().await.map(|chunk| (Ok::<_, std::convert::Infallible>(chunk), st)) });
    let mut r = Response::new(Body::from_stream(body));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream; charset=utf-8"));
    // Reverse proxies (nginx) must pass each event on at once.
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    r
}
