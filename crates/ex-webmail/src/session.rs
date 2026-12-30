//! Sign-in sessions of the web mail client, kept in `<data_dir>/webmail/sessions.db` (ex-webmail's own state, like
//! `eas/eas.db`; not the mailbox store), so a restart or deploy does not sign everyone out.
//!
//! Only a SHA-256 of the cookie value is stored (the cookie value itself never reaches the disk), with the account,
//! the CSRF token, the creation and last-seen times and the sign-in method. Rows expire ([`IDLE`], [`ABSOLUTE`]),
//! expired rows are pruned when a session is created, and the table is bounded ([`MAX_SESSIONS`], [`MAX_PER_ACCOUNT`]).
//!
//! Each session carries its own CSRF token, which the client reads from the sign-in answer (or
//! `GET /mail/api/v1/session`) and sends back in `X-CSRF-Token`.

use base64::Engine as _;
use sha2::{Digest, Sha256};
use sqlx::{
    Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The session cookie.
pub const COOKIE: &str = "exmail_webmail";
/// Inactivity after which a session ends (the default `PrivateTimeout` of OWA, 480 minutes).
pub const IDLE: Duration = Duration::from_secs(480 * 60);
/// A session ends this long after sign-in, used or not.
pub const ABSOLUTE: Duration = Duration::from_secs(24 * 3600);
pub const MAX_SESSIONS: usize = 20_000;
pub const MAX_PER_ACCOUNT: usize = 50;
/// Activity is written to the database at most this often per session (the idle limit is hours).
const TOUCH_EVERY: i64 = 60;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS session (
    token_hash   BLOB PRIMARY KEY,
    account_id   INTEGER NOT NULL,
    csrf         TEXT NOT NULL,
    password_tag BLOB NOT NULL,
    created      INTEGER NOT NULL,
    last_seen    INTEGER NOT NULL,
    method       TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS session_account ON session (account_id, last_seen);";

/// What a valid session says.
#[derive(Debug, Clone)]
pub struct Session {
    pub account_id: i64,
    pub csrf: String,
    pub password_tag: [u8; 32],
}

pub struct Sessions {
    pool: SqlitePool,
    ready: tokio::sync::OnceCell<bool>,
}

/// The session table of a mailbox database (keyed by data directory, so several stores in one process, as in the
/// tests, keep apart; `AppState` is built as a struct literal in many places and gets no new field).
pub fn sessions(data_dir: &Path) -> Arc<Sessions> {
    static ALL: OnceLock<Mutex<HashMap<PathBuf, Arc<Sessions>>>> = OnceLock::new();
    let mut m = ALL.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    m.entry(data_dir.to_path_buf()).or_insert_with(|| Arc::new(Sessions::open(data_dir))).clone()
}

/// Binds a session to the account's password: changing the password ends the sessions signed in with the old one
/// (as OWA's `password_tag` does for its cookies).
pub fn password_tag(version: Option<&str>) -> [u8; 32] {
    Sha256::digest(version.unwrap_or("").as_bytes()).into()
}

/// The [`password_tag`] of an account now. An AD user's changes at the first AD sync after a password change.
pub async fn current_tag(store: &ex_store::Store, account: &ex_store::Account) -> Result<[u8; 32], ex_store::Error> {
    Ok(password_tag(store.password_version(account).await?.as_deref()))
}

fn key(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

fn random_token() -> Option<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).ok()?;
    Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b))
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn expired(created: i64, last: i64, now: i64) -> bool {
    now - last >= IDLE.as_secs() as i64 || now - created >= ABSOLUTE.as_secs() as i64
}

impl Sessions {
    /// The session database under `data_dir/webmail/`. The file is created on first use; an unusable one makes
    /// every lookup fail (nobody is signed in) rather than panic.
    pub fn open(data_dir: &Path) -> Sessions {
        let dir = data_dir.join("webmail");
        let _ = std::fs::create_dir_all(&dir);
        let opts = SqliteConnectOptions::new()
            .filename(dir.join("sessions.db"))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_secs(5));
        Sessions { pool: SqlitePoolOptions::new().max_connections(4).connect_lazy_with(opts), ready: tokio::sync::OnceCell::new() }
    }

    async fn db(&self) -> Option<&SqlitePool> {
        let ok = *self
            .ready
            .get_or_init(|| async {
                match sqlx::raw_sql(SCHEMA).execute(&self.pool).await {
                    Ok(_) => true,
                    Err(e) => {
                        tracing::error!(error = %e, "web mail session database cannot be opened");
                        false
                    }
                }
            })
            .await;
        ok.then_some(&self.pool)
    }

    /// A new session: `(cookie value, CSRF token)`, or `None` when the system has no random numbers or the
    /// database is unusable.
    pub async fn create(&self, account_id: i64, password_tag: [u8; 32]) -> Option<(String, String)> {
        self.create_with(account_id, password_tag, "password").await
    }

    /// [`create`](Self::create) for a sign-in through the identity provider.
    pub async fn create_oidc(&self, account_id: i64, password_tag: [u8; 32]) -> Option<(String, String)> {
        self.create_with(account_id, password_tag, "oidc").await
    }

    /// True when the session of this cookie value was started by the identity provider.
    pub async fn is_oidc(&self, token: &str) -> bool {
        let Some(db) = self.db().await else { return false };
        sqlx::query_scalar::<_, String>("SELECT method FROM session WHERE token_hash = ?")
            .bind(key(token))
            .fetch_optional(db)
            .await
            .ok()
            .flatten()
            .is_some_and(|m| m == "oidc")
    }

    async fn create_with(&self, account_id: i64, password_tag: [u8; 32], method: &str) -> Option<(String, String)> {
        let (token, csrf) = (random_token()?, random_token()?);
        let db = self.db().await?;
        let t = now();
        let r: Result<(), sqlx::Error> = async {
            let mut tx = db.begin().await?;
            sqlx::query("DELETE FROM session WHERE ? - last_seen >= ? OR ? - created >= ?")
                .bind(t)
                .bind(IDLE.as_secs() as i64)
                .bind(t)
                .bind(ABSOLUTE.as_secs() as i64)
                .execute(&mut *tx)
                .await?;
            // Room for the new one: drop the account's least recently used, then the table's.
            sqlx::query("DELETE FROM session WHERE token_hash IN (SELECT token_hash FROM session WHERE account_id = ? ORDER BY last_seen DESC, created DESC LIMIT -1 OFFSET ?)")
                .bind(account_id)
                .bind(MAX_PER_ACCOUNT as i64 - 1)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM session WHERE token_hash IN (SELECT token_hash FROM session ORDER BY last_seen DESC, created DESC LIMIT -1 OFFSET ?)")
                .bind(MAX_SESSIONS as i64 - 1)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO session (token_hash, account_id, csrf, password_tag, created, last_seen, method) VALUES (?, ?, ?, ?, ?, ?, ?)")
                .bind(key(&token))
                .bind(account_id)
                .bind(&csrf)
                .bind(password_tag.to_vec())
                .bind(t)
                .bind(t)
                .bind(method)
                .execute(&mut *tx)
                .await?;
            tx.commit().await
        }
        .await;
        match r {
            Ok(()) => Some((token, csrf)),
            Err(e) => {
                tracing::error!(error = %e, "web mail session cannot be stored");
                None
            }
        }
    }

    async fn find(&self, token: &str, touch: bool) -> Option<Session> {
        let db = self.db().await?;
        let k = key(token);
        let row = sqlx::query("SELECT account_id, csrf, password_tag, created, last_seen FROM session WHERE token_hash = ?")
            .bind(&k)
            .fetch_optional(db)
            .await
            .ok()??;
        let (created, last): (i64, i64) = (row.get("created"), row.get("last_seen"));
        let t = now();
        if expired(created, last, t) {
            let _ = sqlx::query("DELETE FROM session WHERE token_hash = ?").bind(&k).execute(db).await;
            return None;
        }
        if touch && t - last >= TOUCH_EVERY {
            let _ = sqlx::query("UPDATE session SET last_seen = ? WHERE token_hash = ?").bind(t).bind(&k).execute(db).await;
        }
        let tag: Vec<u8> = row.get("password_tag");
        Some(Session { account_id: row.get("account_id"), csrf: row.get("csrf"), password_tag: tag.try_into().ok()? })
    }

    /// The live session of a cookie value; using it counts as activity.
    pub async fn lookup(&self, token: &str) -> Option<Session> {
        self.find(token, true).await
    }

    /// The live session of a cookie value, without counting as activity: an open event stream must not keep an
    /// otherwise idle session alive.
    pub async fn peek(&self, token: &str) -> Option<Session> {
        self.find(token, false).await
    }

    pub async fn remove(&self, token: &str) {
        if let Some(db) = self.db().await {
            let _ = sqlx::query("DELETE FROM session WHERE token_hash = ?").bind(key(token)).execute(db).await;
        }
    }

    #[cfg(test)]
    async fn count(&self) -> i64 {
        let db = self.db().await.unwrap();
        sqlx::query_scalar("SELECT COUNT(*) FROM session").fetch_one(db).await.unwrap()
    }

    #[cfg(test)]
    async fn age(&self, token: &str, created_ago: i64, last_ago: i64) {
        let db = self.db().await.unwrap();
        sqlx::query("UPDATE session SET created = created - ?, last_seen = last_seen - ? WHERE token_hash = ?")
            .bind(created_ago)
            .bind(last_ago)
            .bind(key(token))
            .execute(db)
            .await
            .unwrap();
    }
}

/// Constant-time comparison of two secrets (the length is not secret).
pub fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sessions_are_bounded_per_account_and_removable() {
        let dir = tempfile::tempdir().unwrap();
        let s = Sessions::open(dir.path());
        let tag = password_tag(Some("h"));
        let mut tokens = Vec::new();
        for _ in 0..MAX_PER_ACCOUNT + 5 {
            tokens.push(s.create(7, tag).await.unwrap().0);
        }
        assert_eq!(s.count().await, MAX_PER_ACCOUNT as i64);
        assert!(s.lookup(&tokens[0]).await.is_none(), "the oldest went first");
        let last = tokens.last().unwrap();
        assert_eq!(s.lookup(last).await.unwrap().account_id, 7);
        s.remove(last).await;
        assert!(s.lookup(last).await.is_none());
        assert!(s.lookup("not-a-token").await.is_none());
    }

    #[tokio::test]
    async fn a_session_survives_a_restart_and_is_not_stored_in_clear() {
        let dir = tempfile::tempdir().unwrap();
        let tag = password_tag(Some("h"));
        let (token, csrf) = {
            let first = Sessions::open(dir.path());
            first.create_oidc(3, tag).await.unwrap()
        };
        let second = Sessions::open(dir.path());
        let s = second.lookup(&token).await.expect("accepted by a second instance");
        assert_eq!((s.account_id, s.csrf.as_str(), s.password_tag), (3, csrf.as_str(), tag));
        assert!(second.is_oidc(&token).await);
        second.remove(&token).await;
        assert!(Sessions::open(dir.path()).lookup(&token).await.is_none(), "signed out ends it for every instance");
        // The token is not in the file (neither the database nor its write-ahead log).
        let (t2, _) = second.create(3, tag).await.unwrap();
        for f in std::fs::read_dir(dir.path().join("webmail")).unwrap() {
            let bytes = std::fs::read(f.unwrap().path()).unwrap();
            assert!(!bytes.windows(t2.len()).any(|w| w == t2.as_bytes()), "token in clear");
        }
    }

    #[tokio::test]
    async fn expired_sessions_are_refused_and_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let s = Sessions::open(dir.path());
        let tag = password_tag(None);
        let idle = s.create(1, tag).await.unwrap().0;
        let old = s.create(1, tag).await.unwrap().0;
        let fresh = s.create(1, tag).await.unwrap().0;
        s.age(&idle, 0, IDLE.as_secs() as i64 + 1).await;
        s.age(&old, ABSOLUTE.as_secs() as i64 + 1, 0).await;
        assert!(s.peek(&idle).await.is_none());
        assert!(s.lookup(&old).await.is_none());
        assert!(s.lookup(&fresh).await.is_some());
        assert_eq!(s.count().await, 1, "refused ones are deleted");
        // Pruned on create as well.
        let stale = s.create(2, tag).await.unwrap().0;
        s.age(&stale, 0, IDLE.as_secs() as i64 + 1).await;
        s.create(2, tag).await.unwrap();
        assert_eq!(s.count().await, 2);
    }

    #[test]
    fn secrets_compare() {
        assert!(same_secret("abc", "abc"));
        assert!(!same_secret("abc", "abd"));
        assert!(!same_secret("abc", "ab"));
    }
}
