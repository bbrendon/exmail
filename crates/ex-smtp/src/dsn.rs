//! Delivery status notifications: the DSN SMTP extension (RFC 3461 parameters) and the reports Exchange's
//! transport generates from them (failed, delayed, relayed, delivered, expanded).
//!
//! Layouts and texts were compared with a live Exchange 15.2.2562.57 (analysis/live/dsn-lab.txt).

use crate::{delivery, mime};
use ex_http::AppState;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

/// Longest ENVID value (raw, before xtext decoding).
pub const MAX_ENVID: usize = 100;
/// Longest ORCPT value without the long-address extension.
pub const MAX_ORCPT: usize = 500;

/// The local part of the system mailbox every Exchange 2013+ organization has; internal reports come from it.
pub const SYSTEM_MAILBOX: &str = "MicrosoftExchange329e71ec88ae4615bbc36ab6ce41109e";

pub const DELAY_NOTIFICATION_TIMEOUT_SECS: i64 = 4 * 3600;

/// `NOTIFY=` of one recipient. No NOTIFY at all (`Default`) means failure and delay reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Notify(pub u8);

impl Notify {
    pub const SUCCESS: u8 = 1;
    pub const FAILURE: u8 = 2;
    pub const DELAY: u8 = 4;
    pub const NEVER: u8 = 8;

    /// A failure report is wanted.
    pub fn wants_failure(self) -> bool {
        self.0 & Self::FAILURE != 0 || self.0 == 0
    }
    /// A delay report is wanted.
    pub fn wants_delay(self) -> bool {
        self.0 & Self::DELAY != 0 || self.0 == 0
    }
    /// A success (delivered / relayed / expanded) report is wanted.
    pub fn wants_success(self) -> bool {
        self.0 & Self::SUCCESS != 0
    }
    pub fn is_default(self) -> bool {
        self.0 == 0
    }
    /// The `NOTIFY=` argument for the next hop.
    pub fn smtp_arg(self) -> Option<String> {
        if self.is_default() {
            return None;
        }
        if self.0 & Self::NEVER != 0 {
            return Some("NOTIFY=NEVER".into());
        }
        let mut parts = vec![];
        for (bit, name) in [(Self::SUCCESS, "SUCCESS"), (Self::FAILURE, "FAILURE"), (Self::DELAY, "DELAY")] {
            if self.0 & bit != 0 {
                parts.push(name);
            }
        }
        Some(format!("NOTIFY={}", parts.join(",")))
    }
}

/// `RET=` of the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Ret {
    #[default]
    Default,
    Full,
    Hdrs,
}

/// What MAIL FROM and the session say about reports for this message.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Envelope {
    pub ret: Ret,
    /// Decoded `ENVID=`.
    pub envid: Option<String>,
    /// HELO/EHLO name of the sender (`Received-From-MTA`).
    pub helo: String,
    /// Unix seconds the message was accepted (`Arrival-Date`).
    pub arrival: i64,
    /// The envelope sender is probably forged (the message failed DMARC and goes to Junk Email): no report of any kind goes to
    /// him, whatever becomes of the message and of the copies made of it. The queue does not store this; its recipients get
    /// `NOTIFY=NEVER` instead ([`crate::queue::enqueue_dsn`]).
    #[serde(skip)]
    pub no_reports: bool,
}

impl Envelope {
    pub fn new(ret: Ret, envid: Option<String>, helo: &str) -> Self {
        Self { ret, envid, helo: helo.to_owned(), arrival: chrono::Utc::now().timestamp(), no_reports: false }
    }
}

/// The per-recipient DSN request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RcptDsn {
    pub notify: Notify,
    /// Decoded `ORCPT=` (`addr-type;address`).
    pub orcpt: Option<String>,
}

// ------------------------------------------------------------------------------------------ parameters

/// Decodes xtext (RFC 3461 section 4): `+HH` is a byte. `None` for a broken sequence or non-UTF-8 bytes.
pub fn xtext_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'+' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Encodes a value as xtext for the next hop.
pub fn xtext_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if (33..=126).contains(&b) && b != b'+' && b != b'=' {
            out.push(b as char);
        } else {
            let _ = write!(out, "+{b:02X}");
        }
    }
    out
}

/// `RET=FULL|HDRS` (case-insensitive).
pub fn parse_ret(v: &str) -> Option<Ret> {
    match v.to_ascii_lowercase().as_str() {
        "full" => Some(Ret::Full),
        "hdrs" => Some(Ret::Hdrs),
        _ => None,
    }
}

/// `ENVID=`: 1..=100 characters, valid xtext, not empty once decoded.
pub fn parse_envid(v: &str) -> Option<String> {
    if v.is_empty() || v.len() > MAX_ENVID {
        return None;
    }
    xtext_decode(v).filter(|s| !s.is_empty())
}

/// `NOTIFY=NEVER` or a comma list of SUCCESS, FAILURE, DELAY (no empty items, no mixing with NEVER).
pub fn parse_notify(v: &str) -> Option<Notify> {
    if v.eq_ignore_ascii_case("never") {
        return Some(Notify(Notify::NEVER));
    }
    let mut flags = 0;
    for item in v.split(',') {
        flags |= match item.to_ascii_lowercase().as_str() {
            "success" => Notify::SUCCESS,
            "failure" => Notify::FAILURE,
            "delay" => Notify::DELAY,
            _ => return None,
        };
    }
    Some(Notify(flags))
}

/// `ORCPT=addr-type;address`: at most 500 raw characters, a type before the `;` and an address after it.
pub fn parse_orcpt(v: &str) -> Option<String> {
    if v.len() > MAX_ORCPT {
        return None;
    }
    let decoded = xtext_decode(v)?;
    let semi = decoded.find(';')?;
    if semi == 0 || semi >= decoded.len() - 1 {
        return None;
    }
    Some(decoded)
}

// ------------------------------------------------------------------------------------------ reports

/// Which report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Failed,
    Delayed,
    Relayed,
    Delivered,
    Expanded,
}

impl Kind {
    fn action(self) -> &'static str {
        match self {
            Kind::Failed => "failed",
            Kind::Delayed => "delayed",
            Kind::Relayed => "relayed",
            Kind::Delivered => "delivered",
            Kind::Expanded => "expanded",
        }
    }
    fn default_status(self) -> &'static str {
        match self {
            Kind::Failed => "5.0.0",
            Kind::Delayed => "4.0.0",
            _ => "2.0.0",
        }
    }
    fn subject_prefix(self) -> &'static str {
        match self {
            Kind::Failed => "Undeliverable: ",
            Kind::Delayed => "Delivery delayed:",
            Kind::Relayed => "Relayed: ",
            Kind::Delivered => "Delivered: ",
            Kind::Expanded => "Expanded: ",
        }
    }
    fn top_text(self) -> &'static str {
        match self {
            Kind::Failed => "Delivery has failed to these recipients or groups:",
            Kind::Delayed => "Delivery is delayed to these recipients or groups:",
            Kind::Relayed => "Delivery to these recipients or groups is complete, but no delivery notification was sent by the destination server:",
            Kind::Delivered => "Your message has been delivered to the following recipients:",
            Kind::Expanded => "Your message has been delivered to the following groups:",
        }
    }
}

/// One recipient of a report.
#[derive(Debug, Clone)]
pub struct DsnRcpt {
    pub address: String,
    pub orcpt: Option<String>,
    /// Enhanced status code (`2.1.5`); empty uses the default of the kind.
    pub status: String,
    /// The SMTP response behind it (`250 2.1.5 Recipient OK`), for `Diagnostic-Code`.
    pub diagnostic: String,
    /// Explanation for the human readable part (failed reports).
    pub explanation: Option<String>,
    /// Delivery attempts so far (`DsnRecipientInfo.RetryCount`), shown as "Total retry attempts" when above 0.
    pub retry_count: u32,
    /// The last transient error (`DsnRecipientInfo.LastTransientErrorDetails`), in the diagnostics of a delay report.
    pub last_transient: String,
    /// The server the last attempt went to (`DsnRecipientInfo.ReceivingServerDetails`, "fqdn (ip)").
    pub receiving_server: String,
}

impl DsnRcpt {
    /// A recipient with the status taken from `response` (`"<code> <enhanced> text"` or `"<enhanced> text"`).
    pub fn new(address: &str, orcpt: Option<String>, response: &str) -> Self {
        let words: Vec<&str> = response.split(' ').collect();
        let enhanced = |w: &&&str| {
            let p: Vec<&str> = w.split('.').collect();
            p.len() == 3 && p.iter().all(|x| !x.is_empty() && x.chars().all(|c| c.is_ascii_digit()))
        };
        let status = words.iter().take(2).find(enhanced).map(|s| (*s).to_owned()).unwrap_or_default();
        Self { address: address.to_owned(), orcpt, status, diagnostic: response.to_owned(), explanation: None, retry_count: 0, last_transient: String::new(), receiving_server: String::new() }
    }
}

/// Everything a report needs.
#[derive(Clone, Copy)]
pub struct Report<'a> {
    pub kind: Kind,
    /// Whom it is addressed to (the envelope sender of the original).
    pub to: &'a str,
    pub env: &'a Envelope,
    pub rcpts: &'a [DsnRcpt],
    /// The original message as accepted.
    pub original: &'a [u8],
    /// `Remote-MTA` field (the server that took the message, or this one for a local mailbox).
    pub remote_mta: Option<&'a str>,
    /// Delay reports: when the server stops retrying (unix seconds).
    pub expiry: Option<i64>,
}

fn rfc2822_utc(secs: i64) -> String {
    use chrono::TimeZone;
    chrono::Utc.timestamp_opt(secs, 0).single().unwrap_or_default().format("%a, %-d %b %Y %H:%M:%S +0000").to_string()
}

fn qp(text: &str) -> String {
    let mut out = String::new();
    for line in text.split("\r\n") {
        let mut cur = 0usize;
        let bytes = line.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            let last = i + 1 == bytes.len();
            let plain = (33..=126).contains(&b) && b != b'=' || (b == b' ' || b == b'\t') && !last;
            let piece = if plain { (b as char).to_string() } else { format!("={b:02X}") };
            if cur + piece.len() > 75 - usize::from(!last) {
                out.push_str("=\r\n");
                cur = 0;
            }
            out.push_str(&piece);
            cur += piece.len();
        }
        out.push_str("\r\n");
    }
    out
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// "Delivery has failed ..." and the like; the plain text and HTML alternatives of the first part.
fn human_readable(state: &AppState, r: &Report<'_>, subject: &str, diagnostics: bool) -> (String, String) {
    let mut text = format!("{}\r\n\r\n", r.kind.top_text());
    let mut html = format!(
        "<html><head>\r\n<meta http-equiv=\"Content-Type\" content=\"text/html; charset=us-ascii\"></head><body>\r\n\
         <p><b><font color=\"#000066\" size=\"3\" face=\"Arial\">{}</font></b></p>\r\n\
         <font color=\"#000000\" size=\"2\" face=\"Tahoma\">",
        r.kind.top_text()
    );
    for c in r.rcpts {
        let a = &c.address;
        let _ = write!(text, "{a}<mailto:{a}>\r\n");
        let _ = write!(html, "<p><a href=\"mailto:{a}\">{a}</a>", a = html_escape(a));
        let expl = match (r.kind, &c.explanation) {
            (Kind::Failed, Some(e)) => Some(e.clone()),
            (Kind::Delayed, _) => Some("This message hasn't been delivered yet. Delivery will continue to be attempted.".to_owned()),
            _ => None,
        };
        if let Some(e) = expl {
            let e = e.replace("{server}", &state.config.hostname);
            let _ = write!(text, "{e}\r\n");
            let _ = write!(html, "<br>\r\n</font>\r\n<font color=\"#000000\" size=\"3\" face=\"Arial\">{}<br>\r\n</font>\r\n<font color=\"#000000\" size=\"2\" face=\"Tahoma\">", html_escape(&e));
        }
        text.push_str("\r\n");
        html.push_str("</p>\r\n");
    }
    if matches!(r.kind, Kind::Delivered | Kind::Relayed | Kind::Expanded | Kind::Delayed) {
        let _ = write!(text, "Subject: {subject}\r\n\r\n");
        let _ = write!(html, "<p>Subject: {}</p>\r\n", html_escape(subject));
    }
    if r.kind == Kind::Delayed
        && let Some(exp) = r.expiry
    {
        let left = exp - chrono::Utc::now().timestamp();
        if left > 0 {
            let (d, h, m) = (left / 86400, left % 86400 / 3600, left % 3600 / 60);
            let line = if d > 0 {
                format!("The server will keep trying to deliver this message for the next {d} days, {h} hours and {m} minutes. You'll be notified if the message can't be delivered by that time.")
            } else {
                format!("The server will keep trying to deliver this message for the next {h} hours and {m} minutes. You'll be notified if the message can't be delivered by that time.")
            };
            let _ = write!(text, "{line}\r\n\r\n");
            let _ = write!(html, "<p>{line}</p>\r\n");
        }
    }
    // `SimpleDsnHumanReadableWriter.GenerateHumanReadableContent`: failure, quarantine and delay reports carry the
    // diagnostics when `NDRDiagnosticInfoEnabled` of the sender's remote domain is on.
    if matches!(r.kind, Kind::Failed | Kind::Delayed) && diagnostics {
        // The generating server, then (first recipient) the receiving
        // server and the retry count, per recipient the last permanent and transient error, then the original headers
        // that `DsnGenerator.CreateFilteredHeaderList` kept.
        let host = &state.config.hostname;
        let first = r.rcpts.first();
        let mut extra_text = String::new();
        let mut extra_html = String::new();
        if let Some(c) = first {
            if !c.receiving_server.is_empty() {
                let _ = write!(extra_text, "Receiving server: {}\r\n", c.receiving_server);
                let _ = write!(extra_html, "Receiving server: {}<br>\r\n", html_escape(&c.receiving_server));
            }
            if c.retry_count > 0 {
                let _ = write!(extra_text, "Total retry attempts: {}\r\n", c.retry_count);
                let _ = write!(extra_html, "Total retry attempts: {}", c.retry_count);
            }
        }
        let _ = write!(text, "Diagnostic information for administrators:\r\n\r\nGenerating server: {host}\r\n{extra_text}\r\n");
        let _ = write!(html, "</font>\r\n<font color=\"#808080\" size=\"2\" face=\"Tahoma\"><p><b>Diagnostic information for administrators:</b></p>\r\n<p>Generating server: {host}<br>\r\n{extra_html}</p>\r\n");
        for c in r.rcpts {
            let _ = write!(text, "{}\r\n{host}\r\nRemote Server returned '{}'\r\n", c.address, c.diagnostic);
            let _ = write!(html, "<p>{}<br>\r\n{host}<br>\r\nRemote Server returned '{}'<br>\r\n", html_escape(&c.address), html_escape(&c.diagnostic));
            if !c.last_transient.is_empty() {
                let _ = write!(text, "{}\r\n", c.last_transient);
                let _ = write!(html, "{}", html_escape(&c.last_transient));
            }
            text.push_str("\r\n");
            html.push_str("</p>\r\n");
        }
        let kept = firewall(r.original, true, host);
        let (end, _) = mime::header_block(&kept);
        let headers = String::from_utf8_lossy(&kept[..end]).replace("\r\n", "\n").replace('\n', "\r\n");
        let _ = write!(text, "Original message headers:\r\n\r\n{headers}\r\n");
        let _ = write!(html, "<p>Original message headers:</p>\r\n<pre>{}</pre>\r\n", html_escape(&headers));
    }
    html.push_str("</font>\r\n</body>\r\n</html>");
    (text, html)
}

/// The original with the headers `HeaderFirewall` keeps out of a report removed from its root header block: the
/// `X-MS-Exchange-Organization-` and `X-MS-Exchange-Forest-` ones (`~RestrictedHeaderSet.MTA`), and also `Received` and
/// `Resent-*` when the sender's remote domain has `NDRDiagnosticInfoEnabled` off (`RestrictedHeaderSet.All`). Cross
/// premises headers (`X-MS-Exchange-CrossPremises-`) are always removed and replaced by one marker header.
fn firewall(original: &[u8], diagnostics: bool, host: &str) -> Vec<u8> {
    let (end, _) = mime::header_block(original);
    let mut out = Vec::with_capacity(original.len());
    let (mut skipping, mut cross) = (false, false);
    for line in original[..end].split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b" ") || line.starts_with(b"\t") {
            if !skipping {
                out.extend_from_slice(line);
            }
            continue;
        }
        let name: String = line.iter().take_while(|&&b| b != b':').map(|b| b.to_ascii_lowercase() as char).collect();
        let is_cross = name.starts_with("x-ms-exchange-crosspremises-");
        let blocked = name.starts_with("x-ms-exchange-organization-")
            || name.starts_with("x-ms-exchange-forest-")
            || (!diagnostics && (name == "received" || name.starts_with("resent-")));
        cross |= is_cross;
        skipping = blocked || is_cross;
        if !skipping {
            out.extend_from_slice(line);
        }
    }
    if cross {
        if !out.ends_with(b"\n") && !out.is_empty() {
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(format!("X-CrossPremisesHeadersFilteredByDsnGenerator: {host}\r\n").as_bytes());
    }
    out.extend_from_slice(&original[end..]);
    out
}

/// The original's header block as Exchange puts it in the report (`text/rfc822-headers`).
fn header_text(original: &[u8]) -> String {
    let (end, _) = mime::header_block(original);
    String::from_utf8_lossy(&original[..end]).replace("\r\n", "\n").replace('\n', "\r\n")
}

/// Whether the original message goes into the report whole.
fn full_body(kind: Kind, ret: Ret, size: usize, internal: bool) -> bool {
    let small = (size as u64) < 10 * 1024 * 1024;
    let allowed = (internal && kind == Kind::Delivered && small) || (kind == Kind::Failed && small);
    allowed && ret != Ret::Hdrs
}

/// Whether the address belongs to one of our accepted domains (the report is then addressed as the system
/// mailbox, otherwise as the postmaster).
pub fn is_internal(state: &AppState, addr: &str) -> bool {
    state.accepted_domains().is_internal(delivery::domain_of(addr))
}

/// Builds the report message.
pub fn build(state: &AppState, r: &Report<'_>, diagnostics: bool) -> Vec<u8> {
    let host = &state.config.hostname;
    let domain = state.default_domain().unwrap_or_else(|| host.clone());
    let internal = is_internal(state, r.to);
    let subject = mime::header_value(r.original, "subject").unwrap_or_default();
    let mid = mime::header_value(r.original, "message-id");
    let from = if internal {
        // The system mailbox every Exchange 2013+ organisation has.
        format!("Microsoft Outlook <{SYSTEM_MAILBOX}@{domain}>")
    } else {
        format!("Postmaster <postmaster@{domain}>")
    };
    let outer = uuid::Uuid::new_v4();
    let alt = uuid::Uuid::new_v4();
    let (text, html) = human_readable(state, r, &subject, diagnostics);

    let mut out = String::new();
    // No Return-Path: the store driver stamps `Return-Path: <>` on the stored copy (`delivery::stamp`).
    let _ = write!(out, "From: {from}\r\nTo: <{}>\r\nDate: {}\r\n", r.to, delivery::rfc2822_now());
    let _ = write!(out, "Content-Type: multipart/report; report-type=delivery-status;\r\n\tboundary=\"{outer}\"\r\n");
    out.push_str("X-MS-Exchange-Organization-SCL: -1\r\n");
    if r.kind == Kind::Failed {
        out.push_str("X-MS-Exchange-Message-Is-Ndr:\r\n");
    }
    let _ = write!(out, "Content-Language: en-US\r\nMessage-ID: <{}@{host}>\r\n", uuid::Uuid::new_v4());
    if let Some(m) = &mid {
        let refs = mime::header_value(r.original, "references")
            .or_else(|| mime::header_value(r.original, "in-reply-to"))
            .map(|v| format!("{v} {m}"))
            .unwrap_or_else(|| m.clone());
        let _ = write!(out, "In-Reply-To: {m}\r\nReferences: {refs}\r\n");
    }
    let _ = write!(out, "Subject: {}{subject}\r\nAuto-Submitted: auto-replied\r\nMIME-Version: 1.0\r\n\r\n", r.kind.subject_prefix());

    // Part 1: the human readable text.
    let _ = write!(out, "--{outer}\r\nContent-Type: multipart/alternative; differences=Content-Type;\r\n\tboundary=\"{alt}\"\r\n\r\n");
    let _ = write!(out, "--{alt}\r\nContent-Type: text/plain; charset=\"us-ascii\"\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n{}\r\n", qp(&text));
    let _ = write!(out, "--{alt}\r\nContent-Type: text/html; charset=\"us-ascii\"\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n{}\r\n", qp(&html));
    let _ = write!(out, "--{alt}--\r\n\r\n");

    // Part 2: message/delivery-status.
    let _ = write!(out, "--{outer}\r\nContent-Type: message/delivery-status\r\n\r\n");
    if let Some(e) = r.env.envid.as_deref().filter(|e| !e.is_empty()) {
        let _ = write!(out, "Original-Envelope-Id: {e}\r\n");
    }
    let _ = write!(out, "Reporting-MTA: dns;{host}\r\n");
    if !r.env.helo.is_empty() {
        let _ = write!(out, "Received-From-MTA: dns;{}\r\n", r.env.helo);
    }
    if r.env.arrival > 0 {
        let _ = write!(out, "Arrival-Date: {}\r\n", rfc2822_utc(r.env.arrival));
    }
    out.push_str("\r\n");
    for c in r.rcpts {
        if let Some(o) = &c.orcpt {
            let _ = write!(out, "Original-Recipient: {o}\r\n");
        }
        let status = if c.status.is_empty() { r.kind.default_status() } else { &c.status };
        let _ = write!(out, "Final-Recipient: rfc822;{}\r\nAction: {}\r\nStatus: {status}\r\n", c.address, r.kind.action());
        // The response, one Diagnostic-Code line (continuations start with a space).
        let mut lines = c.diagnostic.split("\r\n").filter(|l| !l.is_empty());
        if let Some(first) = lines.next() {
            let _ = write!(out, "Diagnostic-Code: smtp;{}\r\n", first.replace('\n', " "));
            for l in lines {
                let _ = write!(out, " {l}\r\n");
            }
        }
        if r.kind == Kind::Delayed
            && let Some(exp) = r.expiry
        {
            let _ = write!(out, "Will-Retry-Until: {}\r\n", rfc2822_utc(exp));
        }
        if let Some(m) = r.remote_mta.filter(|m| !m.is_empty()) {
            let _ = write!(out, "Remote-MTA: dns;{m}\r\n");
        }
        out.push_str("\r\n");
    }

    // Part 3: the original, whole or its headers.
    // `CreateHeaderFirewallFilter` downconverts 8bit and binary parts for both layouts.
    let original = crate::eight_to_seven::convert(&firewall(r.original, diagnostics, host));
    if full_body(r.kind, r.env.ret, r.original.len(), internal) {
        let body = String::from_utf8_lossy(&original).replace("\r\n", "\n").replace('\n', "\r\n");
        let _ = write!(out, "--{outer}\r\nContent-Type: message/rfc822\r\n\r\n{body}\r\n");
    } else {
        let _ = write!(out, "--{outer}\r\nContent-Type: text/rfc822-headers\r\n\r\n{}\r\n", header_text(&original));
    }
    let _ = write!(out, "--{outer}--\r\n");
    out.into_bytes()
}

/// The failure codes `DsnSpamFailureSuppressor` suppresses for a message classified as spam.
const SPAM_SUPPRESSED_CODES: [&str; 2] = ["5.1.10", "5.2.2"];

/// `DsnControlFlowMessageSuppressor.Check`: `ControlFlowHelper.IsControlFlowMessage`
/// (`X-MS-Exchange-Organization-TransportTrafficType` parses as `TransportTrafficTypes.ControlFlow`, 1) with
/// `ShouldSuppressControlFlowMessageDsn` (true outside the datacenter, Transport.settings.ini).
fn is_control_flow(original: &[u8]) -> bool {
    mime::header_value(original, "x-ms-exchange-organization-transporttraffictype")
        .is_some_and(|v| v.eq_ignore_ascii_case("ControlFlow") || v == "1")
}

/// `DsnSpamFailureSuppressor.IsSpamMail` with `ShouldSuppressFailureDsnSpam` (true) and the default `SpamSFVMap`
/// (`X-Forefront-AntiSpam-Report`, then `X-Forefront-AntiSpam-Report-Untrusted`, both `SFV:\s?(SPM)`); the first header
/// that is present decides (`AntiSpamHeaderAnalyzer.IsSpamMail`).
fn is_spam(original: &[u8]) -> bool {
    let sfv_spm = |v: &str| {
        v.match_indices("SFV:").any(|(i, m)| {
            let rest = &v[i + m.len()..];
            let rest = rest.strip_prefix(|c: char| c.is_whitespace()).unwrap_or(rest);
            rest.starts_with("SPM")
        })
    };
    for name in ["X-Forefront-AntiSpam-Report", "X-Forefront-AntiSpam-Report-Untrusted"] {
        let values = mime::header_values(original, name);
        if values.iter().any(|v| sfv_spm(v)) {
            return true;
        }
        if !values.is_empty() {
            break;
        }
    }
    false
}

/// Submits a report for delivery like any other message: from the null reverse path to its addressee, through the
/// categorizer, so mailbox forwarding, groups, inbox rules and the remote-domain restrictions apply to it. A report
/// that cannot be delivered gets no report of its own (null sender: `send_failure_ndr` and the queue drop it).
/// Lab capture smtp-forwarding-lab.txt T3: the report to a forwarding
/// mailbox is redirected (REDIRECT ROUTING), and its own failure is badmailed.
pub async fn send(state: &AppState, account_id: Option<i64>, r: &Report<'_>) {
    if r.to.is_empty() && account_id.is_none() {
        return;
    }
    let to = match (account_id, r.to.is_empty()) {
        (Some(id), true) => state.store.account(id).await.map(|a| a.primary_address).unwrap_or_default(),
        _ => r.to.to_owned(),
    };
    if to.is_empty() {
        return;
    }
    if r.env.no_reports {
        for c in r.rcpts {
            tracing::info!(sender = %to, recipient = %c.address, kind = ?r.kind, response = %c.diagnostic, "no report to the sender, because the message failed DMARC");
        }
        if r.kind == Kind::Failed {
            let rcpts: Vec<String> = r.rcpts.iter().map(|c| c.address.clone()).collect();
            crate::track::badmail(state, r.original, &rcpts, "DSN suppressed, orig message failed DMARC");
        }
        return;
    }
    if r.kind == Kind::Failed && mime::header_value(r.original, "x-ms-exchange-message-is-ndr").is_some() {
        let rcpts: Vec<String> = r.rcpts.iter().map(|c| c.address.clone()).collect();
        crate::track::badmail(state, r.original, &rcpts, "NDRing already generated NDR");
        return;
    }
    // The DSN suppressors that apply on premises, in `DsnSuppressorBuilder` order.
    let kept: Vec<DsnRcpt>;
    let r = if is_control_flow(r.original) {
        let rcpts: Vec<String> = r.rcpts.iter().map(|c| c.address.clone()).collect();
        crate::track::badmail(state, r.original, &rcpts, "DSN suppressed for Control Flow Message");
        return;
    } else if r.kind == Kind::Failed && is_spam(r.original) {
        // `DsnSpamFailureSuppressor.Suppress`: only the recipients whose failure has one of the listed codes.
        kept = r.rcpts.iter().filter(|c| !SPAM_SUPPRESSED_CODES.contains(&c.status.as_str())).cloned().collect();
        let dropped: Vec<String> = r.rcpts.iter().filter(|c| SPAM_SUPPRESSED_CODES.contains(&c.status.as_str())).map(|c| c.address.clone()).collect();
        if !dropped.is_empty() {
            crate::track::badmail(state, r.original, &dropped, "DSN Failure suppressed, orig message classified as Spam");
        }
        if kept.is_empty() {
            return;
        }
        Report { rcpts: &kept, ..*r }
    } else {
        Report { ..*r }
    };
    let r = Report { to: &to, ..r };
    // The NDR diagnostics follow the remote domain of the original's sender.
    let diagnostics = ex_directory::transport::remotedomain::load_all(&state.store)
        .await
        .map(|all| ex_directory::transport::remotedomain::best_match(&all, delivery::domain_of(&to)).is_none_or(|d| d.ndr_diagnostic_info_enabled))
        .unwrap_or(true);
    let bytes = build(state, &r, diagnostics);
    // The report is a message of its own: its events and its Network-Message-Id are its own.
    let ids = crate::track::Ids { originating: true, ..crate::track::Ids::of(&bytes) };
    // Message tracking: a delivery status notification was generated.
    {
        let mut e = crate::track::base(state, "DSN", "DSN", &ids, &bytes);
        e.recipients = vec![to.clone()];
        e.recipient_count = Some(1);
        e.sender = crate::track::p2_sender(&bytes);
        e.source_context = match r.kind {
            Kind::Failed => "Failure",
            Kind::Delayed => "Delay",
            Kind::Relayed => "Relay",
            Kind::Delivered => "Delivery",
            Kind::Expanded => "Expansion",
        }
        .into();
        e.reference = mime::header_value(r.original, "message-id").into_iter().collect();
        e.directionality = "Originating".into();
        e.message_info = r.rcpts.iter().take(500).map(|c| format!("<{}>:<{}>", c.address, c.diagnostic.replace(['\r', '\n'], " "))).collect::<Vec<_>>().join("|");
        crate::track::log(state).record(&e);
    }
    let domain = state.default_domain().unwrap_or_else(|| state.config.hostname.clone());
    let loopback = Some(std::net::IpAddr::from([127, 0, 0, 1]));
    let inb = delivery::Inbound {
        helo: state.config.hostname.clone(),
        peer: loopback,
        local: loopback,
        tls: None,
        // The DSN generator submits as the organization itself (authenticated, internal).
        auth_as: Some(format!("{SYSTEM_MAILBOX}@{domain}")),
        stamps: String::new(),
        refused: vec![],
        quarantine: false,
        dsn: Envelope::new(Ret::Default, None, &state.config.hostname),
        arrived: Some(std::time::Instant::now()),
        client_proxied: false,
        store_submit: false,
        submission_hop: false,
        system: true,
        rule_history: vec![],
        // `ResolverMessage.GetMessageType`: `report.*.dr` is a DR, `report.*.ndr` an NDR (the relayed, expanded and
        // delayed reports have types of their own that no remote domain restricts).
        forwarding: delivery::Forwarding {
            network_message_id: Some(ids.network.clone()),
            msg_type: match r.kind {
                Kind::Failed => Some(delivery::MsgType::Ndr),
                Kind::Delivered => Some(delivery::MsgType::Dr),
                _ => None,
            },
            own: true,
            ..Default::default()
        },
    };
    let rcpts = [delivery::Rcpt::new(&to)];
    // Null sender and no sender account: nothing reports about this report.
    let done = crate::track::CURRENT.scope(ids, Box::pin(delivery::deliver(state, &inb, "", None, &rcpts, &bytes))).await;
    if let Err(e) = done {
        tracing::error!(error = %e, kind = ?r.kind, "delivering report failed");
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn xtext_roundtrip() {
        assert_eq!(xtext_decode("dsn+2Dtest+3D1").as_deref(), Some("dsn-test=1"));
        assert_eq!(xtext_decode("a+ZZ"), None);
        assert_eq!(xtext_decode("a+2"), None);
        assert_eq!(xtext_encode("dsn-test=1 +"), "dsn-test+3D1+20+2B");
    }

    #[test]
    fn ret_values() {
        assert_eq!(parse_ret("FULL"), Some(Ret::Full));
        assert_eq!(parse_ret("Hdrs"), Some(Ret::Hdrs));
        assert_eq!(parse_ret("headers"), None);
        assert_eq!(parse_ret(""), None);
    }

    #[test]
    fn envid_values() {
        assert_eq!(parse_envid("a+2Bb").as_deref(), Some("a+b"));
        assert_eq!(parse_envid(&"x".repeat(MAX_ENVID)).map(|s| s.len()), Some(MAX_ENVID));
        assert!(parse_envid(&"x".repeat(MAX_ENVID + 1)).is_none());
        assert!(parse_envid("").is_none());
        assert!(parse_envid("+").is_none());
        assert!(parse_envid("+ZZ").is_none());
    }

    #[test]
    fn notify_values() {
        assert_eq!(parse_notify("never"), Some(Notify(Notify::NEVER)));
        assert_eq!(parse_notify("success,Delay"), Some(Notify(Notify::SUCCESS | Notify::DELAY)));
        assert_eq!(parse_notify("never,success"), None);
        assert_eq!(parse_notify("success,"), None);
        assert_eq!(parse_notify("foo"), None);
        assert_eq!(parse_notify(""), None);
    }

    #[test]
    fn who_gets_what() {
        let d = Notify::default();
        assert!(d.wants_failure() && d.wants_delay() && !d.wants_success());
        let n = Notify(Notify::SUCCESS);
        assert!(n.wants_success() && !n.wants_failure() && !n.wants_delay());
        let never = Notify(Notify::NEVER);
        assert!(!never.wants_success() && !never.wants_failure() && !never.wants_delay());
        // Parameters for the next hop.
        assert_eq!(Notify::default().smtp_arg(), None);
        assert_eq!(Notify(Notify::NEVER).smtp_arg().as_deref(), Some("NOTIFY=NEVER"));
        assert_eq!(Notify(Notify::SUCCESS | Notify::DELAY).smtp_arg().as_deref(), Some("NOTIFY=SUCCESS,DELAY"));
    }

    #[test]
    fn orcpt_validation() {
        assert_eq!(parse_orcpt("rfc822;a@b.test").as_deref(), Some("rfc822;a@b.test"));
        assert_eq!(parse_orcpt("rfc822;a+40b.test").as_deref(), Some("rfc822;a@b.test"));
        assert!(parse_orcpt("rfc822;").is_none());
        assert!(parse_orcpt(";a@b").is_none());
        assert!(parse_orcpt("nosemicolon").is_none());
        // Raw value at most 500 characters (the `!acceptLongAddresses && num2 > 500` check).
        assert!(parse_orcpt(&format!("rfc822;{}", "a".repeat(MAX_ORCPT - 7))).is_some());
        assert!(parse_orcpt(&format!("rfc822;{}", "a".repeat(MAX_ORCPT - 6))).is_none());
    }
}
