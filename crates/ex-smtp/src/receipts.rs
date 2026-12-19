//! Read receipts and not-read notifications (MDN, MAPI class `REPORT.IPM.Note.IPNRN` / `IPNNRN`).
//!
//! A delivered message with `Disposition-Notification-To` is stored with [`Flags::READ_RECEIPT_PENDING`] and
//! [`Flags::NOT_READ_RECEIPT_PENDING`]. When the message becomes read, whatever the
//! protocol (MAPI SetReadFlags, EWS, IMAP `\Seen`, ActiveSync), the store sends the receipt to the address in
//! the header.
//! Every protocol ends in `Store::set_flags`, so one task watches the change events instead of each protocol
//! calling a hook. A read marked with MAPI `rfSuppressReceipt` clears the pending bits in the same write
//! (ex-mapi), so the watcher finds nothing to send.
//!
//! Layout and text compared with a live Exchange 15.2.2562.57 (IMAP `\Seen` on a message with
//! `Disposition-Notification-To`; analysis/live/dsn-lab.txt).

use crate::{delivery, mime};
use ex_http::AppState;
use ex_store::{Flags, Item};
use std::fmt::Write as _;

/// The flags a delivered message gets: both receipts pending when the sender asked for one.
pub fn delivery_flags(raw: &[u8]) -> Flags {
    match mime::header_value(raw, "disposition-notification-to") {
        Some(v) if !mime::addresses_in(&v).is_empty() => Flags::READ_RECEIPT_PENDING.with(Flags::NOT_READ_RECEIPT_PENDING),
        _ => Flags::default(),
    }
}

/// Watches the store for messages that became read while a receipt was pending. Runs until the process ends.
pub async fn watch(state: AppState) {
    let mut rx = state.store.subscribe();
    loop {
        match rx.recv().await {
            Ok(ev) => {
                if let Some(folder) = ev.folder_id {
                    scan(&state, ev.account_id, folder, ev.modseq - 1).await;
                }
            }
            // Missed events: messages read meanwhile keep their pending bit and are sent when touched again.
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        }
    }
}

async fn scan(state: &AppState, account: i64, folder: i64, since: i64) {
    let Ok(changes) = state.store.changes(account, folder, since).await else { return };
    for item in changes.changed {
        if item.flags.contains(Flags::SEEN)
            && item.flags.contains(Flags::READ_RECEIPT_PENDING)
            && !asks_user(&item)
            && let Err(e) = send_read_receipt(state, account, &item).await
        {
            tracing::warn!(error = %e, account, item = item.id, "read receipt failed");
        }
    }
}

/// Key in `Item::props` of a message the web mail client marked read while the user's read receipt option is "ask":
/// the receipt waits for the user's answer (Send / Don't send) instead of going out with the read mark.
pub const ASK_KEY: &str = "mdnAsk";

fn asks_user(item: &Item) -> bool {
    item.props.get(ASK_KEY).and_then(serde_json::Value::as_bool) == Some(true)
}

/// Sends the receipt for a read message and clears its pending bits (the message is answered once).
pub async fn send_read_receipt(state: &AppState, account: i64, item: &Item) -> anyhow::Result<()> {
    report(state, account, item, false).await
}

/// Sends the not-read notification for a message deleted unread. Call it where Exchange does:
/// `MapiFolder.DeleteMessages` with `sendNRN` and a move to the dumpster (`MapiMessage.SendNotReadReportIfNeeded`).
pub async fn send_not_read_report(state: &AppState, account: i64, item: &Item) -> anyhow::Result<()> {
    if item.flags.contains(Flags::NOT_READ_RECEIPT_PENDING) && !item.flags.contains(Flags::SEEN) {
        report(state, account, item, true).await?;
    }
    Ok(())
}

async fn report(state: &AppState, account: i64, item: &Item, not_read: bool) -> anyhow::Result<()> {
    // Cleared first: a failure to send never turns into a stream of receipts.
    let cleared = item.flags.without(Flags::READ_RECEIPT_PENDING).without(Flags::NOT_READ_RECEIPT_PENDING);
    state.store.set_flags(account, item.id, cleared, None).await?;
    let raw = state.store.item_content(item).await?;
    let user = state.store.account(account).await?;
    notify(state, &user, &raw, not_read, Default::default()).await
}

/// The not-read notification for a message a rule deleted before it was stored (`DeleteWorkItem`).
pub(crate) async fn send_not_read_for(state: &AppState, user: &ex_store::Account, raw: &[u8], agent: crate::agent_loop::AgentStamp) -> anyhow::Result<()> {
    notify(state, user, raw, true, agent).await
}

async fn notify(state: &AppState, user: &ex_store::Account, raw: &[u8], not_read: bool, agent: crate::agent_loop::AgentStamp) -> anyhow::Result<()> {
    let raw = raw.to_vec();
    // The read receipt address first, else the sender.
    let to = mime::header_value(&raw, "disposition-notification-to")
        .into_iter()
        .chain(mime::header_value(&raw, "sender"))
        .chain(mime::header_value(&raw, "from"))
        .find_map(|v| mime::addresses_in(&v).into_iter().next());
    let Some(to) = to else { return Ok(()) };
    let msg = build(&user.display_name, &user.primary_address, &to, &raw, not_read, chrono::Utc::now());
    crate::delivery::submit_with_history(state, user, &msg, std::slice::from_ref(&to), Vec::new(), crate::delivery::Forwarding { agent, ..Default::default() })
        .await
        .map_err(|e| anyhow::anyhow!("submitting the receipt: {e}"))?;
    Ok(())
}

fn long_time(t: chrono::DateTime<chrono::Utc>) -> String {
    // `{1:F} {2}`: full date and time pattern and the time zone display name.
    // TODO(live): the mailbox's own time zone (the lab shows "(UTC-08:00) Pacific Time (US & Canada)").
    format!("{} (UTC) Coordinated Universal Time", t.format("%A, %B %-d, %Y %-I:%M:%S %p"))
}

fn human(reader: &str, subject: &str, sent: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>, not_read: bool) -> String {
    let info = format!("\r\n\r\n   To: {reader}\r\n   Subject: {subject}\r\n   Sent: {}\r\n\r\n", long_time(sent));
    if not_read {
        format!("Your message {info} was deleted without being read on {}.", long_time(now))
    } else {
        format!("Your message {info} was read on {}.", long_time(now))
    }
}

fn html_text(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => {}
            '\n' => out.push_str("<br>\r\n"),
            c if c.is_ascii() => out.push(c),
            c => {
                let _ = write!(out, "&#{};", c as u32);
            }
        }
    }
    out.replace("<br>\r\n   ", "<br>\r\n&nbsp;&nbsp; ").replace("\r\n ", "\r\n&nbsp;")
}

/// The receipt message `reader` (a mailbox) sends to `to` for `original`.
pub fn build(
    reader_name: &str,
    reader_addr: &str,
    to: &str,
    original: &[u8],
    not_read: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<u8> {
    use base64::Engine;
    let domain = delivery::domain_of(reader_addr);
    let subject = mime::header_value(original, "subject").unwrap_or_default();
    let sent = mime::header_value(original, "date")
        .and_then(|d| chrono::DateTime::parse_from_rfc2822(&d).ok())
        .map_or(now, |d| d.with_timezone(&chrono::Utc));
    let display = if reader_name.is_empty() { reader_addr } else { reader_name };
    let msg_id = uuid::Uuid::new_v4().simple().to_string();
    let boundary = format!("_000_{msg_id}{}_", domain.replace(['.', '-'], ""));
    let key = base64::engine::general_purpose::STANDARD.encode(uuid::Uuid::new_v4().as_bytes());
    let body = html_text(&human(display, &subject, sent, now, not_read));
    let prefix = if not_read { "Not read: " } else { "Read: " };
    let action = if not_read { "deleted" } else { "displayed" };
    let mut out = String::new();
    let from = if reader_name.is_empty() { format!("<{reader_addr}>") } else { format!("{reader_name} <{reader_addr}>") };
    let _ = write!(
        out,
        "From: {from}\r\nTo: <{to}>\r\nSubject: {prefix}{subject}\r\nThread-Topic: {subject}\r\nDate: {}\r\n\
         Message-ID: <{msg_id}@{domain}>\r\nAccept-Language: en-US\r\nContent-Language: en-US\r\nX-MS-Has-Attach:\r\nX-MS-TNEF-Correlator:\r\n\
         Content-Type: multipart/report;\r\n\tboundary=\"{boundary}\";\r\n\treport-type=disposition-notification\r\nMIME-Version: 1.0\r\n\r\n",
        delivery::rfc2822_now()
    );
    let _ = write!(
        out,
        "--{boundary}\r\nContent-Type: text/html; charset=\"us-ascii\"\r\n\r\n\
         <html>\r\n<head>\r\n<meta http-equiv=\"Content-Type\" content=\"text/html; charset=us-ascii\">\r\n\
         <meta name=\"Generator\" content=\"Microsoft Exchange Server\">\r\n</head>\r\n<body>\r\n\
         <font size=\"2\"><span style=\"font-size:10pt;\">\r\n<div class=\"PlainText\">{body}</div>\r\n</span></font>\r\n</body>\r\n</html>\r\n\r\n"
    );
    let _ = write!(out, "--{boundary}\r\nContent-Type: message/disposition-notification\r\n\r\n");
    let _ = write!(out, "Final-recipient: RFC822; {reader_addr}\r\nDisposition: automatic-action/MDN-sent-automatically; {action}\r\n");
    let _ = write!(out, "X-MSExch-Correlation-Key: {key}\r\n");
    if let Some(m) = mime::header_value(original, "message-id") {
        let _ = write!(out, "Original-Message-ID: {m}\r\n");
    }
    if !reader_name.is_empty() {
        let _ = write!(out, "X-Display-Name: {reader_name}\r\n");
    }
    let _ = write!(out, "\r\n\r\n--{boundary}--\r\n");
    out.into_bytes()
}
