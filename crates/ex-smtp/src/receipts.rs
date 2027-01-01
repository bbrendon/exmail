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
//! `Disposition-Notification-To`; analysis/live/dsn-lab.txt); the multipart/alternative text part with a MAPI report
//! submission and an EWS read on the lab.

use crate::{delivery, mime};
use ex_cal::imip::encode_header_text;
use ex_http::AppState;
use ex_rules::props::{PropTag, PropValue, Style};
use ex_store::{Flags, Item, PropBlob};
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
    state.store.clear_receipt_flags(account, item.id, Flags::READ_RECEIPT_PENDING.with(Flags::NOT_READ_RECEIPT_PENDING)).await?;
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
    let report = report_of(&user.display_name, &user.primary_address, &to, &raw, not_read, chrono::Utc::now());
    let msg = report_message(&report);
    crate::delivery::submit_with_history(state, user, &msg, std::slice::from_ref(&to), Vec::new(), crate::delivery::Forwarding { agent, item_props: report.item_props(), ..Default::default() })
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

/// A disposition report: the server's own receipt, or one a client submitted (`REPORT.*.IPNRN` / `IPNNRN`).
/// The members are the report item's properties.
#[derive(Debug, Default)]
pub struct Report {
    /// The mailbox that reports (PidTagSentRepresenting*, the sender).
    pub reader_name: String,
    pub reader_addr: String,
    /// (display name, address) of who asked.
    pub to: Vec<(String, String)>,
    /// `IPNNRN`: deleted without being read.
    pub not_read: bool,
    /// PidTagSubject, prefix included, and the conversation topic.
    pub subject: String,
    pub topic: String,
    /// PidTagOriginalSubject, PidTagOriginalSubmitTime and PidTagReportTime.
    pub original_subject: String,
    pub sent: Option<chrono::DateTime<chrono::Utc>>,
    pub reported: Option<chrono::DateTime<chrono::Utc>>,
    /// PidTagConversationIndex, PidTagInReplyToId, PidTagInternetReferences, PidTagOriginalMessageId, PidTagParentKey.
    pub thread_index: Option<Vec<u8>>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    pub original_message_id: Option<String>,
    pub parent_key: Option<Vec<u8>>,
    /// The body the report item has; without one the text is generated.
    pub body: Option<String>,
}

/// Whether a class is a disposition report.
pub fn is_mdn_class(class: &str) -> bool {
    let c = class.to_ascii_uppercase();
    c.starts_with("REPORT.") && (c.ends_with(".IPNRN") || c.ends_with(".IPNNRN"))
}

/// Whether a message is a disposition report.
pub fn is_mdn(raw: &[u8]) -> bool {
    mime::header_value(raw, "content-type").is_some_and(|v| {
        let v = v.to_ascii_lowercase();
        v.trim_start().starts_with("multipart/report") && v.contains("disposition-notification")
    })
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
    report_message(&report_of(reader_name, reader_addr, to, original, not_read, now))
}

fn report_of(reader_name: &str, reader_addr: &str, to: &str, original: &[u8], not_read: bool, now: chrono::DateTime<chrono::Utc>) -> Report {
    let parsed = mail_parser::MessageParser::default().parse_headers(original);
    let subject = parsed.as_ref().and_then(|m| m.subject()).unwrap_or_default().to_owned();
    let prefix = if not_read { "Not read: " } else { "Read: " };
    Report {
        reader_name: reader_name.to_owned(),
        reader_addr: reader_addr.to_owned(),
        to: vec![(String::new(), to.to_owned())],
        not_read,
        subject: format!("{prefix}{subject}"),
        topic: subject.clone(),
        original_subject: subject,
        sent: mime::header_value(original, "date").and_then(|d| chrono::DateTime::parse_from_rfc2822(&d).ok()).map(|d| d.with_timezone(&chrono::Utc)),
        reported: Some(now),
        original_message_id: mime::header_value(original, "message-id"),
        parent_key: Some(uuid::Uuid::new_v4().as_bytes().to_vec()),
        ..Default::default()
    }
}

/// A header value on one line.
fn one_line(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().trim().to_owned()
}

fn mailbox(name: &str, addr: &str) -> String {
    let (name, addr) = (one_line(name), one_line(addr));
    if name.is_empty() || name.eq_ignore_ascii_case(&addr) {
        format!("<{addr}>")
    } else if !name.is_ascii() {
        format!("{} <{addr}>", encode_header_text(&name))
    } else if name.contains(['(', ')', '<', '>', '@', ',', ';', ':', '\\', '"', '.', '[', ']']) {
        format!("\"{}\" <{addr}>", name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        format!("{name} <{addr}>")
    }
}

impl Report {
    /// The properties of the report item the MIME does not carry as such.
    pub fn item_props(&self) -> Vec<PropBlob> {
        let time = |t: chrono::DateTime<chrono::Utc>| PropValue::SysTime(((t.timestamp() + 11_644_473_600).max(0) as u64) * 10_000_000);
        [
            (0x0025, self.parent_key.clone().map(PropValue::Binary)),
            (0x0032, self.reported.map(time)),
            (0x0049, Some(PropValue::Unicode(self.original_subject.clone()))),
            (0x004E, self.sent.map(time)),
            (0x0070, Some(PropValue::Unicode(self.topic.clone()))),
        ]
        .into_iter()
        .filter_map(|(id, v)| v.map(|v| blob(id, &v)))
        .collect()
    }
}

/// A property as the store's overlay holds it.
pub fn blob(id: u16, value: &PropValue) -> PropBlob {
    let mut w = ex_rules::wire::Writer::new();
    value.write(&mut w, Style::Nspi);
    PropBlob { tag: PropTag::new(id, value.ptype()).0, value: w.into_vec() }
}

/// The MIME of a disposition report.
// The disposition is always "automatic-action/MDN-sent-automatically", whatever
// PidNameReportDisposition mode the client wrote; the action comes from the class.
pub fn report_message(r: &Report) -> Vec<u8> {
    use base64::Engine;
    let b64 = &base64::engine::general_purpose::STANDARD;
    let domain = delivery::domain_of(&r.reader_addr);
    let display = if r.reader_name.is_empty() { &r.reader_addr } else { &r.reader_name };
    let msg_id = uuid::Uuid::new_v4().simple().to_string();
    let tail = format!("{msg_id}{}_", domain.replace(['.', '-'], ""));
    let (boundary, inner) = (format!("_000_{tail}"), format!("_002_{tail}"));
    let now = chrono::Utc::now();
    let text = r.body.clone().filter(|b| !b.trim().is_empty()).unwrap_or_else(|| {
        human(display, &r.original_subject, r.sent.unwrap_or(now), r.reported.unwrap_or(now), r.not_read)
    });
    let action = if r.not_read { "deleted" } else { "displayed" };
    let mut out = String::new();
    let to = r.to.iter().map(|(n, a)| mailbox(n, a)).collect::<Vec<_>>().join(", ");
    let _ = write!(
        out,
        "From: {}\r\nTo: {to}\r\nSubject: {}\r\nThread-Topic: {}\r\n",
        mailbox(&r.reader_name, &r.reader_addr),
        encode_header_text(&one_line(&r.subject)),
        encode_header_text(&one_line(&r.topic))
    );
    if let Some(i) = r.thread_index.as_ref().filter(|i| !i.is_empty()) {
        let _ = write!(out, "Thread-Index: {}\r\n", b64.encode(i));
    }
    let _ = write!(out, "Date: {}\r\nMessage-ID: <{msg_id}@{domain}>\r\n", now.format("%a, %-d %b %Y %H:%M:%S +0000"));
    for (name, v) in [("In-Reply-To", &r.in_reply_to), ("References", &r.references)] {
        if let Some(v) = v.as_deref().map(one_line).filter(|v| !v.is_empty()) {
            let _ = write!(out, "{name}: {v}\r\n");
        }
    }
    let _ = write!(
        out,
        "Accept-Language: en-US\r\nContent-Language: en-US\r\nX-MS-Has-Attach:\r\nX-MS-TNEF-Correlator:\r\n\
         Content-Type: multipart/report;\r\n\tboundary=\"{boundary}\";\r\n\treport-type=disposition-notification\r\nMIME-Version: 1.0\r\n\r\n\
         --{boundary}\r\nContent-Type: multipart/alternative;\r\n\tboundary=\"{inner}\"\r\n\r\n"
    );
    let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
    if text.is_ascii() {
        let _ = write!(out, "--{inner}\r\nContent-Type: text/plain; charset=\"us-ascii\"\r\n\r\n{text}\r\n");
    } else {
        let encoded = b64.encode(text.as_bytes());
        let lines: String = encoded.as_bytes().chunks(76).map(|c| format!("{}\r\n", String::from_utf8_lossy(c))).collect();
        let _ = write!(out, "--{inner}\r\nContent-Type: text/plain; charset=\"utf-8\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{lines}");
    }
    let body = html_text(&text);
    let _ = write!(
        out,
        "\r\n--{inner}\r\nContent-Type: text/html; charset=\"us-ascii\"\r\n\r\n\
         <html>\r\n<head>\r\n<meta http-equiv=\"Content-Type\" content=\"text/html; charset=us-ascii\">\r\n\
         <meta name=\"Generator\" content=\"Microsoft Exchange Server\">\r\n\
         <!-- converted from text --><style><!-- .EmailQuote {{ margin-left: 1pt; padding-left: 4pt; border-left: #800000 2px solid; }} --></style>\r\n\
         </head>\r\n<body>\r\n\
         <font size=\"2\"><span style=\"font-size:10pt;\">\r\n<div class=\"PlainText\">{body}</div>\r\n</span></font>\r\n</body>\r\n</html>\r\n\r\n\
         --{inner}--\r\n\r\n--{boundary}\r\nContent-Type: message/disposition-notification\r\n\r\n"
    );
    let _ = write!(out, "Final-recipient: RFC822; {}\r\nDisposition: automatic-action/MDN-sent-automatically; {action}\r\n", r.reader_addr);
    if let Some(k) = r.parent_key.as_ref().filter(|k| !k.is_empty()) {
        let _ = write!(out, "X-MSExch-Correlation-Key: {}\r\n", b64.encode(k));
    }
    if let Some(m) = r.original_message_id.as_deref().map(one_line).filter(|m| !m.is_empty()) {
        let _ = write!(out, "Original-Message-ID: {m}\r\n");
    }
    if !r.reader_name.is_empty() && r.reader_name != r.reader_addr {
        let _ = write!(out, "X-Display-Name: {}\r\n", encode_header_text(&r.reader_name));
    }
    let _ = write!(out, "\r\n\r\n--{boundary}--\r\n");
    out.into_bytes()
}
