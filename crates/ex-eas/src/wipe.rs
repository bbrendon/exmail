//! Remote wipe and the device statistics: what `Clear-MobileDevice`, `Remove-MobileDevice`, `Get-MobileDevice` and
//! `Get-MobileDeviceStatistics` read and change (the shell reaches it through [`EasDevices`]), and what the ActiveSync
//! commands read and write on the way (Provision hands out the wipe and takes the acknowledgement).
//!
//! The administration runs in the CLI process while the server answers the devices, so every change here is one
//! conditional UPDATE (never read-modify-write) and a row count tells what happened.

use crate::db::{Dev, EasDb, Result};
use chrono::{DateTime, Utc};
use ex_directory::shell::{BoxFut, LogMailed, MobileDeviceInfo, MobileDevices, WipeCancel, WipeStart};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::path::PathBuf;

/// A time as stored: fixed width, so the text order is the time order.
pub(crate) fn stamp() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
}

fn parse(s: &Option<String>) -> Option<DateTime<Utc>> {
    s.as_deref().and_then(|t| DateTime::parse_from_rfc3339(t).ok()).map(|t| t.with_timezone(&Utc))
}

/// The wipe times of a device (`GlobalInfo.RemoteWipeRequestedTime` and the others).
#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct WipeState {
    pub wipe_request: Option<String>,
    pub wipe_ack: Option<String>,
    pub ao_wipe_request: Option<String>,
    pub ao_wipe_ack: Option<String>,
    pub wipe_addresses: Option<String>,
}

fn required(request: &Option<String>, ack: &Option<String>) -> bool {
    // Requested and not acknowledged since.
    match (request, ack) {
        (Some(_), None) => true,
        (Some(r), Some(a)) => a < r,
        _ => false,
    }
}

impl WipeState {
    pub fn wipe_required(&self) -> bool {
        required(&self.wipe_request, &self.wipe_ack)
    }
    pub fn account_only_required(&self) -> bool {
        required(&self.ao_wipe_request, &self.ao_wipe_ack)
    }
    /// `GlobalInfo.RemoteWipeRequestedTime.HasValue || AccountOnlyRemoteWipeRequestedTime.HasValue`: a device that was
    /// asked to wipe stays refused, acknowledged or not, until its partnership is removed.
    pub fn requested(&self) -> bool {
        self.wipe_request.is_some() || self.ao_wipe_request.is_some()
    }
    /// The confirmation addresses (`GlobalInfo.RemoteWipeConfirmationAddresses`); `None` when the wipe was not started
    /// from the shell.
    pub fn addresses(&self) -> Option<Vec<String>> {
        self.wipe_addresses.as_ref().map(|a| a.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect())
    }
}

impl Dev {
    pub async fn wipe_state(&self) -> Result<WipeState> {
        sqlx::query_as(
            "SELECT wipe_request, wipe_ack, ao_wipe_request, ao_wipe_ack, wipe_addresses \
             FROM device WHERE account_id = ? AND device_id = ?",
        )
        .bind(self.account_id)
        .bind(&self.device_id)
        .fetch_one(self.pool())
        .await
    }

    /// `RemoteWipeSentTime = UtcNow` when the wipe was not sent since it was requested.
    pub async fn mark_wipe_sent(&self, account_only: bool) -> Result<()> {
        let sql = if account_only {
            "UPDATE device SET ao_wipe_sent = ?3 WHERE account_id = ?1 AND device_id = ?2 AND ao_wipe_request IS NOT NULL \
             AND (ao_wipe_sent IS NULL OR ao_wipe_sent < ao_wipe_request)"
        } else {
            "UPDATE device SET wipe_sent = ?3 WHERE account_id = ?1 AND device_id = ?2 AND wipe_request IS NOT NULL \
             AND (wipe_sent IS NULL OR wipe_sent < wipe_request)"
        };
        sqlx::query(sql).bind(self.account_id).bind(&self.device_id).bind(stamp()).execute(self.pool()).await?;
        Ok(())
    }

    /// `RemoteWipeAckTime = UtcNow`; false when no wipe of that kind was waiting for one.
    pub async fn ack_wipe(&self, account_only: bool) -> Result<bool> {
        let sql = if account_only {
            "UPDATE device SET ao_wipe_ack = ?3 WHERE account_id = ?1 AND device_id = ?2 AND ao_wipe_request IS NOT NULL \
             AND (ao_wipe_ack IS NULL OR ao_wipe_ack < ao_wipe_request)"
        } else {
            "UPDATE device SET wipe_ack = ?3 WHERE account_id = ?1 AND device_id = ?2 AND wipe_request IS NOT NULL \
             AND (wipe_ack IS NULL OR wipe_ack < wipe_request)"
        };
        Ok(sqlx::query(sql).bind(self.account_id).bind(&self.device_id).bind(stamp()).execute(self.pool()).await?.rows_affected() > 0)
    }

    /// The last Sync of the device: `LastSyncAttemptTime`, and `LastSyncSuccessTime` when it did not fail.
    pub async fn note_sync(&self, success: bool) -> Result<()> {
        let at = stamp();
        sqlx::query(
            "UPDATE device SET last_sync_attempt = ?3, last_sync_success = CASE WHEN ?4 THEN ?3 ELSE last_sync_success END \
             WHERE account_id = ?1 AND device_id = ?2",
        )
        .bind(self.account_id)
        .bind(&self.device_id)
        .bind(at)
        .bind(success)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// `GlobalInfo.ProvisionSupported = true` (the device speaks Provision).
    pub async fn set_provision_supported(&self) -> Result<()> {
        sqlx::query("UPDATE device SET provision_supported = 1 WHERE account_id = ? AND device_id = ?").bind(self.account_id).bind(&self.device_id).execute(self.pool()).await?;
        Ok(())
    }

    /// `DevicePolicyApplicationStatus` (0 Unknown, 1 NotApplied, 2 AppliedInFull, 3 PartiallyApplied, 4 ExternallyManaged).
    pub async fn set_policy_status(&self, status: i64) -> Result<()> {
        sqlx::query("UPDATE device SET policy_status = ? WHERE account_id = ? AND device_id = ?").bind(status).bind(self.account_id).bind(&self.device_id).execute(self.pool()).await?;
        Ok(())
    }

    /// `GlobalInfo.LastPolicyTime = UtcNow` (a policy was acknowledged).
    pub async fn set_last_policy_time(&self) -> Result<()> {
        sqlx::query("UPDATE device SET last_policy_time = ? WHERE account_id = ? AND device_id = ?").bind(stamp()).bind(self.account_id).bind(&self.device_id).execute(self.pool()).await?;
        Ok(())
    }
}

/// The ActiveSync device state as the shell's device cmdlets see it.
pub struct EasDevices {
    data_dir: PathBuf,
    /// Its own database handle instead of the one the server shares (tests: another process).
    own: tokio::sync::OnceCell<EasDb>,
    isolated: bool,
    /// What mails the mailbox logs (`Get-MobileDeviceStatistics -GetMailboxLog`); without it that command cannot send.
    state: Option<ex_http::AppState>,
}

impl EasDevices {
    pub fn new(data_dir: PathBuf) -> EasDevices {
        EasDevices { data_dir, own: Default::default(), isolated: false, state: None }
    }

    /// Like [`EasDevices::new`], but with a database handle of its own that shares nothing with the server in this
    /// process, as the CLI process does: the server learns of its changes only through the database.
    #[doc(hidden)]
    pub fn new_isolated(data_dir: PathBuf) -> EasDevices {
        EasDevices { data_dir, own: Default::default(), isolated: true, state: None }
    }

    /// The application state the mailbox log mail is submitted with.
    pub fn with_state(mut self, state: ex_http::AppState) -> EasDevices {
        self.state = Some(state);
        self
    }

    async fn db(&self) -> std::result::Result<EasDb, String> {
        let opened = if self.isolated {
            self.own.get_or_try_init(|| EasDb::open(self.data_dir.join("eas"))).await.cloned()
        } else {
            EasDb::for_data_dir(&self.data_dir).await
        };
        opened.map_err(|e| format!("The ActiveSync state database can't be opened: {e}"))
    }
}

const POLICY_STATUS: [&str; 5] = ["Unknown", "NotApplied", "AppliedInFull", "PartiallyApplied", "ExternallyManaged"];

fn row_to_info(r: &sqlx::sqlite::SqliteRow, folders: i64) -> (i64, MobileDeviceInfo) {
    let s = |c: &str| r.try_get::<Option<String>, _>(c).ok().flatten();
    let t = |c: &str| parse(&s(c));
    let account: i64 = r.try_get("account_id").unwrap_or_default();
    let device_id: String = r.try_get("device_id").unwrap_or_default();
    let device_type: String = r.try_get("device_type").unwrap_or_default();
    let version = s("client_version");
    // The partnership's object GUID; here a stable id of (mailbox, type, device).
    let digest = Sha256::digest(format!("{account}\u{a7}{device_type}\u{a7}{}", device_id.to_ascii_lowercase()));
    let h = &digest[..16];
    let guid = format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        h[0], h[1], h[2], h[3], h[4], h[5], h[6] & 0x0f | 0x40, h[7], h[8] & 0x3f | 0x80, h[9], h[10], h[11], h[12], h[13], h[14], h[15]
    );
    let supported = version.as_deref().and_then(|v| v.parse::<f64>().ok()).is_some_and(|v| v >= 14.0) || r.try_get::<i64, _>("provision_supported").unwrap_or(0) != 0;
    let info = MobileDeviceInfo {
        device_id,
        device_type,
        guid,
        user_agent: s("user_agent"),
        model: s("model"),
        imei: s("imei"),
        friendly_name: s("friendly_name"),
        os: s("os"),
        os_language: s("os_language"),
        phone_number: s("phone_number"),
        mobile_operator: s("mobile_operator"),
        outbound_sms: r.try_get::<Option<i64>, _>("outbound_sms").ok().flatten().unwrap_or(0) != 0,
        first_sync: t("first_seen"),
        last_policy_update: t("last_policy_time"),
        last_sync_attempt: t("last_sync_attempt"),
        last_sync_success: t("last_sync_success"),
        wipe_sent: t("wipe_sent"),
        wipe_request: t("wipe_request"),
        wipe_ack: t("wipe_ack"),
        account_only_wipe_sent: t("ao_wipe_sent"),
        account_only_wipe_request: t("ao_wipe_request"),
        account_only_wipe_ack: t("ao_wipe_ack"),
        wipe_requestor: s("wipe_requestor"),
        account_only_wipe_requestor: s("ao_wipe_requestor"),
        last_ping_heartbeat: r.try_get::<Option<i64>, _>("ping_hbi").ok().flatten(),
        client_version: version,
        remote_wipe_supported: supported,
        policy_application_status: POLICY_STATUS[usize::try_from(r.try_get::<i64, _>("policy_status").unwrap_or(1)).unwrap_or(0).min(4)].to_owned(),
        policy_applied: s("policy_applied"),
        folders_synced: folders,
        access_state: s("access_state").unwrap_or_default(),
        access_state_reason: s("access_reason").unwrap_or_default(),
        access_control_rule: s("access_rule"),
        device_information_received: r.try_get::<i64, _>("info_received").unwrap_or(0) != 0 || s("model").is_some(),
    };
    (account, info)
}

fn err(e: sqlx::Error) -> String {
    format!("The ActiveSync state database failed: {e}")
}

impl MobileDevices for EasDevices {
    fn list(&self, account_id: Option<i64>) -> BoxFut<'_, std::result::Result<Vec<(i64, MobileDeviceInfo)>, String>> {
        Box::pin(async move {
            let db = self.db().await?;
            // Named columns, not `*`: a statement prepared before a migration added columns would read past the row.
            let rows = sqlx::query("SELECT account_id, device_id, device_type, first_seen, friendly_name, imei, model, os, os_language, phone_number, mobile_operator, user_agent, outbound_sms, ping_hbi, client_version, policy_status, policy_applied, provision_supported, last_policy_time, last_sync_attempt, last_sync_success, wipe_request, wipe_sent, wipe_ack, wipe_requestor, ao_wipe_request, ao_wipe_sent, ao_wipe_ack, ao_wipe_requestor, access_state, access_reason, access_rule, info_received FROM device WHERE (?1 IS NULL OR account_id = ?1) ORDER BY first_seen, account_id, device_id")
                .bind(account_id)
                .fetch_all(&db.pool)
                .await
                .map_err(err)?;
            let mut out = Vec::with_capacity(rows.len());
            for r in &rows {
                let (a, d): (i64, String) = (r.try_get("account_id").unwrap_or_default(), r.try_get("device_id").unwrap_or_default());
                // The folders the device knows
                let folders: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM folder_map WHERE account_id = ? AND device_id = ? AND known_at IS NOT NULL AND gone_at IS NULL")
                    .bind(a)
                    .bind(&d)
                    .fetch_one(&db.pool)
                    .await
                    .map_err(err)?;
                out.push(row_to_info(r, folders));
            }
            Ok(out)
        })
    }

    fn start_wipe(&self, account_id: i64, device_id: String, account_only: bool, requestor: Option<String>, addresses: Vec<String>) -> BoxFut<'_, std::result::Result<WipeStart, String>> {
        Box::pin(async move {
            let db = self.db().await?;
            let sql = if account_only {
                "UPDATE device SET ao_wipe_request = ?3, ao_wipe_sent = NULL, ao_wipe_ack = NULL, ao_wipe_requestor = ?4, wipe_addresses = ?5 \
                 WHERE account_id = ?1 AND device_id = ?2 AND NOT (wipe_request IS NOT NULL AND (wipe_ack IS NULL OR wipe_request > wipe_ack))"
            } else {
                "UPDATE device SET wipe_request = ?3, wipe_sent = NULL, wipe_ack = NULL, wipe_requestor = ?4, wipe_addresses = ?5 \
                 WHERE account_id = ?1 AND device_id = ?2 AND NOT (ao_wipe_request IS NOT NULL AND (ao_wipe_ack IS NULL OR ao_wipe_request > ao_wipe_ack))"
            };
            let n = sqlx::query(sql)
                .bind(account_id)
                .bind(&device_id)
                .bind(stamp())
                .bind(requestor)
                .bind(addresses.join("\n"))
                .execute(&db.pool)
                .await
                .map_err(err)?
                .rows_affected();
            if n > 0 {
                db.signal_wake(account_id).await.map_err(err)?;
                return Ok(WipeStart::Started);
            }
            let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM device WHERE account_id = ? AND device_id = ?").bind(account_id).bind(&device_id).fetch_one(&db.pool).await.map_err(err)?;
            Ok(if exists > 0 { WipeStart::Conflict } else { WipeStart::NoDevice })
        })
    }

    fn cancel_wipe(&self, account_id: i64, device_id: String) -> BoxFut<'_, std::result::Result<WipeCancel, String>> {
        Box::pin(async move {
            let db = self.db().await?;
            // Nothing is cancelled once either wipe was sent or acknowledged.
            let n = sqlx::query(
                "UPDATE device SET wipe_request = NULL, ao_wipe_request = NULL WHERE account_id = ? AND device_id = ? \
                 AND wipe_sent IS NULL AND wipe_ack IS NULL AND ao_wipe_sent IS NULL AND ao_wipe_ack IS NULL",
            )
            .bind(account_id)
            .bind(&device_id)
            .execute(&db.pool)
            .await
            .map_err(err)?
            .rows_affected();
            if n > 0 {
                return Ok(WipeCancel::Canceled);
            }
            let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM device WHERE account_id = ? AND device_id = ?").bind(account_id).bind(&device_id).fetch_one(&db.pool).await.map_err(err)?;
            Ok(if exists > 0 { WipeCancel::TooLate } else { WipeCancel::NoDevice })
        })
    }

    fn remove(&self, account_id: i64, device_id: String) -> BoxFut<'_, std::result::Result<bool, String>> {
        Box::pin(async move {
            let db = self.db().await?;
            // The device's whole sync state goes; its next request is a new partnership.
            let mut tx = db.begin_write().await.map_err(err)?;
            let n = sqlx::query("DELETE FROM device WHERE account_id = ? AND device_id = ?").bind(account_id).bind(&device_id).execute(&mut *tx).await.map_err(err)?.rows_affected();
            for sql in [
                "DELETE FROM folder_map WHERE account_id = ? AND device_id = ?",
                "DELETE FROM collection WHERE account_id = ? AND device_id = ?",
                "DELETE FROM item_map WHERE account_id = ? AND device_id = ?",
                "DELETE FROM sent_mail WHERE account_id = ? AND device_id = ?",
            ] {
                sqlx::query(sql).bind(account_id).bind(&device_id).execute(&mut *tx).await.map_err(err)?;
            }
            tx.commit().await.map_err(err)?;
            if n > 0 {
                db.signal_wake(account_id).await.map_err(err)?;
            }
            Ok(n > 0)
        })
    }
    fn mailbox_log(&self, account_id: i64, device_id: String) -> BoxFut<'_, std::result::Result<Option<String>, String>> {
        Box::pin(async move {
            let db = self.db().await?;
            log_report(&db, account_id, &device_id).await.map_err(err)
        })
    }

    fn send_mailbox_log(&self, account_id: i64, user_name: String, device_ids: Vec<String>, addresses: Vec<String>) -> BoxFut<'_, std::result::Result<LogMailed, String>> {
        Box::pin(async move {
            let db = self.db().await?;
            // One attachment per device that has logs
            let mut attachments: Vec<(String, Vec<u8>, String, String)> = Vec::new();
            for id in &device_ids {
                let Some(report) = log_report(&db, account_id, id).await.map_err(err)? else { continue };
                let ty: String = sqlx::query_scalar("SELECT device_type FROM device WHERE account_id = ? AND device_id = ?").bind(account_id).bind(id).fetch_optional(&db.pool).await.map_err(err)?.unwrap_or_default();
                let (mut name, mut data) = (format!("EASMailboxLog_{user_name}_{ty}_{id}.txt"), report.into_bytes());
                if data.len() > 5_242_880 {
                    name = format!("EASMailboxLog_{user_name}_{ty}_{id}.gz");
                    data = gzip(&data).map_err(|e| e.to_string())?;
                }
                attachments.push((name, data, ty, id.clone()));
            }
            if attachments.is_empty() {
                return Ok(LogMailed::NoLogs);
            }
            if addresses.is_empty() {
                return Ok(LogMailed::NotSent);
            }
            let Some(state) = &self.state else { return Err("the mail system is not available in this process".into()) };
            let account = state.store.account(account_id).await.map_err(|e| e.to_string())?;
            let mime = log_mail(&account.primary_address, &user_name, &addresses, &attachments);
            match ex_smtp::submit(state, &account, mime.as_bytes(), &[]).await {
                Ok(_) => Ok(LogMailed::Sent),
                Err(e) => {
                    tracing::warn!(error = %e, "the ActiveSync mailbox log mail was not sent");
                    Ok(LogMailed::NotSent)
                }
            }
        })
    }
}

/// The log entries of a device as one text, `None` when it has none.
async fn log_report(db: &EasDb, account_id: i64, device_id: &str) -> std::result::Result<Option<String>, sqlx::Error> {
    let rows: Vec<String> = sqlx::query_scalar("SELECT entry FROM mailbox_log WHERE account_id = ? AND device_id = ? ORDER BY id").bind(account_id).bind(device_id).fetch_all(&db.pool).await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut out = String::new();
    for (n, e) in rows.iter().enumerate() {
        out.push_str(&format!("\r\n-----------------\r\n Log Entry: {n}\r\n-----------------\r\n\r\n"));
        out.push_str(e);
    }
    Ok(Some(out))
}

fn gzip(data: &[u8]) -> std::io::Result<Vec<u8>> {
    use std::io::Write;
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data)?;
    enc.finish()
}

/// The message `DeviceInfo.SendMailboxLog` sends: an HTML note and the logs as attachments.
fn log_mail(from: &str, user: &str, to: &[String], attachments: &[(String, Vec<u8>, String, String)]) -> String {
    use base64::Engine as _;
    let html = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let subject = format!("Exchange ActiveSync Mailbox Logs - {user}");
    let date = html(&format!("Date: {}", chrono::Local::now().format("%-m/%-d/%Y %-I:%M:%S %p")));
    let mut devices = String::new();
    for (_, _, ty, id) in attachments {
        devices.push_str(&format!("{}<br>{}<br><br>", html(&format!("Device type: {ty}")), html(&format!("Device ID: {id}"))));
    }
    let body = format!(
        "<html><style>body{{font-family:Tahoma;background-color:rgb(255,255,255);color:#000000;font-size:x-small;width:600px}}p{{margin:0in}}\
         h1{{font-family:Arial;color:#000066;margin:0in;font-size:medium;font-weight:bold}}</style><body><h1>{}</h1><p><br>{date}<br><br>{}<br><br>{devices}</p>\
         <font color=\"red\">{}</font></body></html>",
        html(&subject),
        html(&format!("User name: {user}")),
        html("Exchange ActiveSync mailbox logs are attached."),
    );
    let boundary = format!("=_exmail_{:x}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default());
    let mut m = format!(
        "From: {from}\r\nTo: {}\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n--{boundary}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{body}\r\n",
        to.join(", ")
    );
    for (name, data, _, _) in attachments {
        let ct = if name.ends_with(".gz") { "application/x-gzip" } else { "text/plain; charset=utf-8" };
        m.push_str(&format!("--{boundary}\r\nContent-Type: {ct}; name=\"{name}\"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"{name}\"\r\n\r\n"));
        let enc = base64::engine::general_purpose::STANDARD.encode(data);
        for chunk in enc.as_bytes().chunks(76) {
            m.push_str(std::str::from_utf8(chunk).unwrap_or_default());
            m.push_str("\r\n");
        }
    }
    m.push_str(&format!("--{boundary}--\r\n"));
    m
}
