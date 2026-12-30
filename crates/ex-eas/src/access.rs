//! Device access control (allow / block / quarantine) and the ActiveSync mailbox log.
//!
//! The quarantine mail is in `abq.rs`; the automatic blocking by request behaviour (`PerformAutoBlockCheck`) are not
//! implemented.

use crate::db::Dev;
use crate::{Cmd, Fail};
use axum::http::{HeaderMap, StatusCode};
use chrono::{DateTime, Utc};
use ex_directory::activesync::{self as acl, AccessReason, AccessState, DeviceFacts, UserSettings, Verdict};
use ex_http::AppState;
use ex_store::Account;
use sqlx::Row;

/// `StatusCode.DeviceIsBlockedForThisUser`
pub(crate) const DEVICE_BLOCKED: u16 = 129;

/// The device's access state for this request, and the mailbox's ActiveSync switches.
pub(crate) async fn decide(state: &AppState, account: &Account, dev: &Dev, device_type: &str, user_agent: Option<&str>) -> Result<(Verdict, UserSettings), Fail> {
    let store = &state.store;
    let (org, rules, user) = (acl::load_org(store).await, acl::load_rules(store).await, acl::load_user(store, account.id).await);
    let (Ok(org), Ok(rules), Ok(user)) = (org, rules, user) else {
        tracing::error!("cannot read the ActiveSync device access settings");
        return Err(Fail::SERVER_ERROR);
    };
    let row = sqlx::query("SELECT model, os, user_agent, info_received, first_seen FROM device WHERE account_id = ? AND device_id = ?")
        .bind(dev.account_id)
        .bind(&dev.device_id)
        .fetch_optional(dev.pool())
        .await?;
    let get = |c: &str| row.as_ref().and_then(|r| r.try_get::<Option<String>, _>(c).ok().flatten());
    let model = get("model");
    // A device without a model is known by its type
    let facts_model = model.clone().unwrap_or_else(|| device_type.to_owned());
    let (os, ua) = (get("os"), user_agent.map(str::to_owned).or_else(|| get("user_agent")));
    let received = model.is_some() || row.as_ref().and_then(|r| r.try_get::<i64, _>("info_received").ok()).unwrap_or(0) != 0;
    let age = get("first_seen").and_then(|t| DateTime::parse_from_rfc3339(&t).ok()).map_or(i64::MAX, |t| (Utc::now() - t.with_timezone(&Utc)).num_minutes());
    let facts = DeviceFacts { device_id: &dev.device_id, device_type, model: &facts_model, os: os.as_deref(), user_agent: ua.as_deref() };
    let verdict = acl::determine(&org, &rules, &user, &facts, received, age);
    Ok((verdict, user))
}

impl Dev {
    /// Stamps the state on the device when it changed.
    /// Returns the access state stored before (`PreviousAccessState`, `None` for a device never stamped).
    pub(crate) async fn stamp_access(&self, v: &Verdict) -> Result<Option<String>, Fail> {
        let previous: Option<String> = sqlx::query_scalar("SELECT access_state FROM device WHERE account_id = ? AND device_id = ?").bind(self.account_id).bind(&self.device_id).fetch_optional(self.pool()).await?.flatten();
        sqlx::query(
            "UPDATE device SET access_state = ?3, access_reason = ?4, access_rule = ?5 WHERE account_id = ?1 AND device_id = ?2 \
             AND (access_state IS NOT ?3 OR access_reason IS NOT ?4 OR access_rule IS NOT ?5)",
        )
        .bind(self.account_id)
        .bind(&self.device_id)
        .bind(v.state.name())
        .bind(v.reason.name())
        .bind(v.rule.as_deref())
        .execute(self.pool())
        .await?;
        Ok(previous)
    }

    /// The store id of the quarantine mail in the Inbox, the one item a device in quarantine may fetch.
    pub(crate) async fn abq_item(&self) -> Result<Option<i64>, Fail> {
        Ok(sqlx::query_scalar("SELECT abq_item FROM device WHERE account_id = ? AND device_id = ?").bind(self.account_id).bind(&self.device_id).fetch_optional(self.pool()).await?.flatten())
    }

    pub(crate) async fn set_abq_item(&self, item: i64) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE device SET abq_item = ? WHERE account_id = ? AND device_id = ?").bind(item).bind(self.account_id).bind(&self.device_id).execute(self.pool()).await?;
        Ok(())
    }

    /// Adds an entry to the mailbox log and drops the oldest ones beyond the limits.
    pub(crate) async fn log_entry(&self, entry: &str) {
        let r = async {
            sqlx::query("INSERT INTO mailbox_log (account_id, device_id, entry) VALUES (?, ?, ?)").bind(self.account_id).bind(&self.device_id).bind(entry).execute(self.pool()).await?;
            sqlx::query("DELETE FROM mailbox_log WHERE account_id = ?1 AND device_id = ?2 AND id <= (SELECT id FROM mailbox_log WHERE account_id = ?1 AND device_id = ?2 ORDER BY id DESC LIMIT 1 OFFSET 4999)")
                .bind(self.account_id)
                .bind(&self.device_id)
                .execute(self.pool())
                .await?;
            // oldest entries go until the rest fits in 10 MB
            sqlx::query(
                "DELETE FROM mailbox_log WHERE account_id = ?1 AND device_id = ?2 AND id <= COALESCE((SELECT MAX(id) FROM (SELECT id, SUM(LENGTH(entry)) OVER (ORDER BY id DESC) AS tot FROM mailbox_log \
                 WHERE account_id = ?1 AND device_id = ?2) WHERE tot > 10485760), 0)",
            )
            .bind(self.account_id)
            .bind(&self.device_id)
            .execute(self.pool())
            .await?;
            Ok::<(), sqlx::Error>(())
        }
        .await;
        if let Err(e) = r {
            tracing::warn!(error = %e, "cannot write the ActiveSync mailbox log");
        }
    }
}

/// What a command answers a device in quarantine instead of running; `None`: it runs (Sync and the other reading commands
/// run but get no server changes, see `Ctx::quarantined`).
pub(crate) fn quarantine_refusal(cmd: Cmd) -> Option<Fail> {
    use axum::http::StatusCode as S;
    match cmd {
        // FolderCommand / CollectionCommand: Sync_ClientServerConversion
        Cmd::FolderCreate | Cmd::FolderUpdate | Cmd::FolderDelete => Some(Fail::new(S::OK, 6)),
        // ResolveRecipients: Status 6; ValidateCert: Status 17
        Cmd::ResolveRecipients => Some(Fail::new(S::OK, 6)),
        Cmd::ValidateCert => Some(Fail::new(S::OK, 17)),
        // MoveItems: validation error (Status 5); Find: ServerError; MeetingResponse: ProtocolError; SearchCommand: Store status 3
        Cmd::MoveItems | Cmd::Find => Some(Fail::new(S::OK, 5)),
        Cmd::MeetingResponse => Some(Fail::new(S::OK, 2)),
        Cmd::Search => Some(Fail::new(S::OK, 3)),
        // SendMailBase: HTTP 500, MailSubmissionFailed (122); GetAttachment: HTTP 500, ServerError (110)
        Cmd::SendMail | Cmd::SmartReply | Cmd::SmartForward => Some(Fail::new(S::INTERNAL_SERVER_ERROR, 122)),
        Cmd::GetAttachment => Some(Fail::new(S::INTERNAL_SERVER_ERROR, 110)),
        _ => None,
    }
}

/// The text of one request in the mailbox log. The `Authorization` header is masked, as `AirSyncRequest.GetHeadersAsString` does.
pub(crate) fn headers_text(first_line: &str, headers: &HeaderMap) -> String {
    let mut out = format!("{first_line}\r\n");
    for (k, v) in headers {
        // header names reach the handler lower-cased; Exchange logs them as the client sent them (usually Title-Case)
        let name: String = k.as_str().split('-').map(|w| { let mut c = w.chars(); c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect()) }).collect::<Vec<_>>().join("-");
        out.push_str(&name);
        out.push_str(": ");
        let secret = matches!(k.as_str(), "authorization" | "proxy-authorization" | "cookie");
        out.push_str(&if secret { "********".to_owned() } else { String::from_utf8_lossy(v.as_bytes()).into_owned() });
        out.push_str("\r\n");
    }
    out
}

/// A body kept to what a mailbox log may hold.
fn clip(s: &str) -> String {
    const MAX: usize = 64 * 1024;
    if s.len() <= MAX {
        return s.to_owned();
    }
    let mut end = MAX;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}... [{} bytes cut]", &s[..end], s.len() - end)
}

/// One log entry: `Name : \r\nvalue\r\n\r\n` per item.
pub(crate) struct LogEntry {
    pub request_time: String,
    pub request_header: String,
    pub request_body: String,
    pub status: StatusCode,
    pub response_header: String,
    pub response_body: String,
    pub access: Option<(AccessState, AccessReason)>,
}

impl LogEntry {
    pub(crate) fn text(&self, server: &str, id: u32) -> String {
        let mut out = String::new();
        let mut put = |name: &str, v: &str| {
            out.push_str(name);
            out.push_str(" : \n");
            out.push_str(v);
            out.push_str("\n\n");
        };
        put("RequestTime", &self.request_time);
        put("ServerName", server);
        put("AssemblyVersion", "15.02.2562.057");
        put("Identifier", &format!("{id:X}"));
        put("RequestHeader", &self.request_header);
        put("RequestBody", &clip(&self.request_body));
        put("ResponseHeader", &self.response_header);
        put("ResponseBody", &if self.response_body.is_empty() { "[No XmlResponse]".to_owned() } else { clip(&self.response_body) });
        if let Some((s, r)) = self.access {
            put("AccessState", s.name());
            put("AccessStateReason", r.name());
        }
        put("ResponseTime", &chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.6f%:z").to_string());
        out
    }
}

/// Writes the entry of this request to the device's mailbox log.
pub(crate) async fn write_log(dev: &Dev, host: &str, entry: Option<LogEntry>, response: (StatusCode, HeaderMap), body: String) {
    let Some(mut e) = entry else { return };
    e.status = response.0;
    e.response_header = headers_text(&format!("HTTP/1.1 {}", response.0), &response.1);
    e.response_body = body;
    let id = chrono::Utc::now().timestamp_subsec_nanos();
    dev.log_entry(&e.text(host, id)).await;
}
