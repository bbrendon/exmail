//! The last logon and logoff times of a mailbox (`Get-MailboxStatistics` `LastLogonTime` / `LastLogoffTime`).
//!
//! Only a logon of a user client type counts (`MapiLogon.IsUserLogon`: not system or
//! admin rights, `ExecutionDiagnostics.IsUserClientType`: Outlook, EAS, OWA, IMAP, POP, EWS, REST, ...), so transport
//! deliveries and the admin tools never touch the values.
//!
//! * Logon: the logoff time is cleared; the logon time is written when it is empty or more than one minute old.
//! * Logoff: the logoff time is written when it is empty or more than one minute old.

use crate::error::Result;
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const INTERVAL_MS: i64 = 60_000;

/// A mailbox session of a request-based protocol that the server keeps open between requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionKind {
    /// EWS: the mailbox session of the lab is released about five minutes after the last request (lab:
    /// `LastLogoffTime` of a mailbox used by one EWS request appeared 5 min 19 s later).
    Ews,
    /// EAS: `MailboxSessionCache` keeps a session `GlobalSettings.MailboxSessionCacheTimeout` (default 15 minutes).
    ActiveSync,
    /// OWA: `UserContextManager.DefaultSessionTimeout` (15 minutes).
    Owa,
}

impl SessionKind {
    fn idle(self) -> Duration {
        match self {
            Self::Ews => Duration::from_secs(300),
            Self::ActiveSync | Self::Owa => Duration::from_secs(900),
        }
    }
}

/// The sessions that are open, with the time of their last request.
#[derive(Debug, Clone, Default)]
pub struct Sessions(std::sync::Arc<Mutex<HashMap<(i64, SessionKind), LastRequest>>>);

/// When the last request came (monotonic and wall clock) and the idle time that releases the session.
type LastRequest = (Instant, DateTime<Utc>, Duration);

/// `LastLogonTime` and `LastLogoffTime` of a mailbox; `None` until the first user logon / logoff.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MailboxActivity {
    pub last_logon: Option<DateTime<Utc>>,
    pub last_logoff: Option<DateTime<Utc>>,
}

impl crate::Store {
    /// A user logon to the mailbox (`MapiLogon.UpdateLastLogonTime`).
    pub async fn record_logon(&self, account_id: i64) -> Result<()> {
        self.record_logon_at(account_id, Utc::now()).await
    }

    /// [`Store::record_logon`] with the time given (tests).
    pub async fn record_logon_at(&self, account_id: i64, now: DateTime<Utc>) -> Result<()> {
        let now = now.timestamp_millis();
        sqlx::query(
            "INSERT INTO mailbox_activity (account_id, last_logon, last_logoff) VALUES (?1, ?2, NULL) \
             ON CONFLICT (account_id) DO UPDATE SET last_logoff = NULL, \
             last_logon = CASE WHEN last_logon IS NULL OR last_logon + ?3 < ?2 THEN ?2 ELSE last_logon END",
        )
        .bind(account_id)
        .bind(now)
        .bind(INTERVAL_MS)
        .execute(self.writer())
        .await?;
        Ok(())
    }

    /// A user session on the mailbox ends (`MapiLogon.OnRelease` -> `UpdateLastLogoffTime`).
    pub async fn record_logoff(&self, account_id: i64) -> Result<()> {
        self.record_logoff_at(account_id, Utc::now()).await
    }

    /// [`Store::record_logoff`] with the time given (tests).
    pub async fn record_logoff_at(&self, account_id: i64, now: DateTime<Utc>) -> Result<()> {
        let now = now.timestamp_millis();
        sqlx::query(
            "INSERT INTO mailbox_activity (account_id, last_logon, last_logoff) VALUES (?1, NULL, ?2) \
             ON CONFLICT (account_id) DO UPDATE SET \
             last_logoff = CASE WHEN last_logoff IS NULL OR last_logoff + ?3 < ?2 THEN ?2 ELSE last_logoff END",
        )
        .bind(account_id)
        .bind(now)
        .bind(INTERVAL_MS)
        .execute(self.writer())
        .await?;
        Ok(())
    }

    /// A request of EWS, EAS or OWA: opens the account's mailbox session (a logon) unless one is open, and keeps it
    /// open until the protocol's idle time after the last request has passed, then releases it (a logoff).
    pub async fn record_session(&self, account_id: i64, kind: SessionKind) {
        self.record_session_for(account_id, kind, kind.idle()).await;
    }

    /// [`Store::record_session`] with the idle time given (tests).
    pub async fn record_session_for(&self, account_id: i64, kind: SessionKind, idle: Duration) {
        self.release_idle_sessions().await;
        let opened = {
            let mut m = self.sessions.0.lock().unwrap_or_else(|e| e.into_inner());
            m.insert((account_id, kind), (Instant::now(), Utc::now(), idle)).is_none()
        };
        if opened {
            let _ = self.record_logon(account_id).await;
        }
    }

    /// Releases the sessions that have been idle for their protocol's time: the logoff time is the moment the session
    /// expired. Done when a session is touched and before the times are read (no timer task: a sleeping task would
    /// keep the shutdown waiting).
    pub async fn release_idle_sessions(&self) {
        let due: Vec<(i64, DateTime<Utc>)> = {
            let mut m = self.sessions.0.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let keys: Vec<_> = m.iter().filter(|(_, (t, _, idle))| now >= *t + *idle).map(|(k, _)| *k).collect();
            keys.into_iter()
                .filter_map(|k| m.remove(&k).map(|(_, at, idle)| (k.0, at + chrono::Duration::from_std(idle).unwrap_or_default())))
                .collect()
        };
        for (account, at) in due {
            let _ = self.record_logoff_at(account, at).await;
        }
    }

    /// The recorded logon and logoff times; both `None` for a mailbox nobody logged on to.
    pub async fn mailbox_activity(&self, account_id: i64) -> Result<MailboxActivity> {
        self.release_idle_sessions().await;
        let row: Option<(Option<i64>, Option<i64>)> = sqlx::query_as("SELECT last_logon, last_logoff FROM mailbox_activity WHERE account_id = ?")
            .bind(account_id)
            .fetch_optional(self.pool())
            .await?;
        let at = |v: Option<i64>| v.and_then(DateTime::from_timestamp_millis);
        Ok(row.map_or_else(MailboxActivity::default, |(a, b)| MailboxActivity { last_logon: at(a), last_logoff: at(b) }))
    }
}
