//! The journal agent: a copy of every message a journal rule selects goes to the rule's journal address, wrapped in an
//! envelope journal report (the original attached as `message/rfc822`).
//!
//! Trace: analysis/100-journaling-trace.md.

use crate::delivery::{self, Inbound, Rcpt};
use crate::mime;
use ex_directory::HistoryType;
use ex_directory::transport::journal::{self as rules, Facts};
use ex_directory::{Recipient, Snapshot};
use ex_http::AppState;
use std::fmt::Write as _;

/// What the journal agent remembers of a message while it moves through `deliver` (Exchange keeps it in mail-item
/// properties and `X-MS-Exchange-Organization-*` headers, which the header firewall strips from what enters `deliver`).
#[derive(Debug, Clone, Default)]
pub struct State {
    /// `Microsoft.Exchange.Journaling.OriginalRecipientInfo`, set by the submitted stage (`ProcessedOnSubmitted`): the
    /// recipients as submitted, lower case, sorted.
    pub original: Option<Vec<String>>,
    /// Never journal this message: a journal report (`TransportMailItem.IsJournalReport`), the NDR mailbox's own mail
    /// (`IsDestinationJournalNdrDC`), an NDR of a report, a moderation message (`Do-Not-Journal`).
    pub skip: bool,
    /// An earlier pass of this message (before a redirection resubmitted it) was evaluated: only new recipients journal again
    /// (`Processed-By-Journaling` header and `CheckRecipientsChanged`).
    pub done: bool,
    /// This message is a journal report: it is exempt from the size and recipient limits (`IsJournalReport`).
    pub report: bool,
}

impl State {
    pub fn skip_limits(&self) -> bool {
        self.report
    }
}

/// A recipient after routing (`ProcessForJournaling` sees the resolved list): the address and how it got on the list.
pub struct Routed {
    pub addr: String,
    pub history: Option<(HistoryType, String)>,
}

/// `JournalReport` recipient type (`RecipientP2Type`): the bucket of a line of the report.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    To,
    Cc,
    Bcc,
    Recipient,
}

fn ndr_to(cfg: &ex_directory::transport::config::TransportConfig) -> Option<&str> {
    cfg.journaling_report_ndr_to.as_deref()
}

/// `Utils.IsNdr`: the null reverse path and a `multipart/report` root.
fn is_ndr(sender: &str, raw: &[u8]) -> bool {
    sender.is_empty() && mime::header_value(raw, "content-type").is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("multipart/report"))
}

/// The submitted stage: what `OnSubmitEvent` decides before the transport rules run. `Some(inbound)` replaces `inb` for the
/// rest of `deliver`; `None` leaves it alone (no journaling configured, or already done). Also tells whether the sender
/// becomes the null reverse path (`IsDestinationJournalNdrDC`).
pub async fn submitted(state: &AppState, inb: &Inbound, sender: &str, rcpts: &[Rcpt], raw: &[u8]) -> Option<(Inbound, bool)> {
    let j = &inb.forwarding.journal;
    if j.original.is_some() || j.skip {
        return None;
    }
    let all = rules::load_all(&state.store).await.ok()?;
    if !all.iter().any(|r| r.enabled) && rules::db_recipient(&state.store).await.ok().flatten().is_none() {
        return None;
    }
    let cfg = ex_directory::transport::config::load(&state.store).await.ok()?;
    let ndr = ndr_to(&cfg).map(str::to_owned);
    let mut original: Vec<String> = rcpts.iter().map(|r| r.addr.to_ascii_lowercase()).collect();
    original.sort();
    original.dedup();
    let mut next = inb.clone();
    next.forwarding.journal.original = Some(original);
    // One recipient, the journal NDR mailbox: the sender becomes `<>` and the
    // message is never journaled. An NDR of a journal report (to that mailbox) is not journaled either (`ShouldSkipJournaling`).
    let mut null_sender = false;
    if let Some(n) = ndr.as_deref() {
        let single = rcpts.len() == 1 && rcpts[0].addr.eq_ignore_ascii_case(n);
        if single {
            let snap = crate::route::directory(state).snapshot().await.ok()?;
            if matches!(snap.resolve(n), Some(Recipient::Mailbox(_))) {
                next.forwarding.journal.skip = true;
                null_sender = !sender.is_empty();
            }
        }
        if is_ndr(sender, raw) && rcpts.iter().any(|r| r.addr.eq_ignore_ascii_case(n)) {
            next.forwarding.journal.skip = true;
        }
    }
    Some((next, null_sender))
}

fn in_org(state: &AppState, snap: &Snapshot, addr: &str) -> bool {
    state.accepted_domains().is_internal(delivery::domain_of(addr)) || matches!(snap.resolve(addr), Some(r) if !matches!(r, Recipient::Contact { .. }))
}

/// The address of the From / Sender header (`PureMimeMessage.Sender`: the Sender header, else From).
fn header_sender(raw: &[u8]) -> (Option<String>, Option<String>) {
    let first = |name: &str| mime::header_value(raw, name).and_then(|v| mime::addresses_in(&v).into_iter().next());
    (first("sender"), first("from"))
}

/// The routed stage: the report for the rules that fire. Called with the recipients that go on after the categorizer.
/// `original` is what the report attaches.
pub async fn report(state: &AppState, inb: &Inbound, snap: &Snapshot, sender: &str, raw: &[u8], original: &[u8], routed: &[Routed]) {
    let j = &inb.forwarding.journal;
    if j.skip || routed.is_empty() {
        return;
    }
    // ProcessForJournaling: not the first hop and no recipient is new (`CheckRecipientsChanged`): journaled already.
    let Some(first) = &j.original else { return };
    if j.done && routed.iter().all(|r| first.binary_search(&r.addr.to_ascii_lowercase()).is_ok()) {
        return;
    }
    let Ok(all) = rules::load_all(&state.store).await else { return };
    let Ok(cfg) = ex_directory::transport::config::load(&state.store).await else { return };
    let ndr = ndr_to(&cfg);
    // A quarantined message and a Do-Not-Journal one are not journaled.
    if inb.quarantine {
        return;
    }
    // An NDR of a journal report: an envelope recipient is the NDR mailbox (`ShouldSkipJournaling`).
    if let Some(n) = ndr && is_ndr(sender, raw) && routed.iter().any(|r| r.addr.eq_ignore_ascii_case(n)) {
        return;
    }
    let (sender_hdr, from_hdr) = header_sender(raw);
    let rule_sender = sender_hdr.clone().or_else(|| from_hdr.clone()).unwrap_or_default();
    // SetMailItemScope: External = the sender is outside or any recipient is; Internal = the sender is inside and any recipient is.
    let p1 = if sender.is_empty() { rule_sender.as_str() } else { sender };
    let sender_internal = !p1.is_empty() && in_org(state, snap, p1);
    let addrs: Vec<String> = routed.iter().map(|r| r.addr.clone()).collect();
    let any_internal = addrs.iter().any(|a| in_org(state, snap, a));
    let any_external = addrs.iter().any(|a| !in_org(state, snap, a));
    let facts = Facts { sender: &rule_sender, rcpts: &addrs, internal: sender_internal && any_internal, external: !sender_internal || any_external };
    let mut targets = rules::targets(&all, snap, &facts);
    // There is one database here: any mailbox sender or recipient selects it.
    if let Ok(Some(db)) = rules::db_recipient(&state.store).await
        && (snap.account_for_address(sender).is_some() || addrs.iter().any(|a| snap.account_for_address(a).is_some()))
    {
        rules::add_sorted(&mut targets, &db);
    }
    if targets.is_empty() {
        return;
    }
    let body = build(state, inb, sender_hdr.as_deref(), from_hdr.as_deref(), raw, original, routed);
    let from = ndr.unwrap_or_default().to_owned();
    let from_account = if from.is_empty() { None } else { snap.account_for_address(&from) };
    let rcpts: Vec<Rcpt> = targets.iter().map(|t| Rcpt::new(t)).collect();
    let mut sys = system_inbound(state);
    sys.forwarding.journal.skip = true;
    sys.forwarding.journal.report = true;
    // The report carries the From of the journaled message, so it is only as much ours as that message is.
    sys.forwarding.own = delivery::originates(snap, inb, raw);
    tracing::info!(targets = targets.len(), recipients = routed.len(), "journal report");
    if let Err(e) = Box::pin(delivery::deliver(state, &sys, &from, from_account, &rcpts, &body)).await {
        tracing::warn!(error = %e, "delivering a journal report failed");
    }
}

/// The report is the transport's own message: no receive connector, internal and authenticated.
fn system_inbound(state: &AppState) -> Inbound {
    let loopback = Some(std::net::IpAddr::from([127, 0, 0, 1]));
    Inbound {
        helo: state.config.hostname.clone(),
        peer: loopback,
        local: loopback,
        tls: None,
        auth_as: Some(format!("MicrosoftExchange329e71ec88ae4615bbc36ab6ce41109e@{}", state.default_domain().unwrap_or_else(|| state.config.hostname.clone()))),
        stamps: String::new(),
        refused: vec![],
        quarantine: false,
        dsn: crate::dsn::Envelope::new(crate::dsn::Ret::Default, None, &state.config.hostname),
        arrived: Some(std::time::Instant::now()),
        client_proxied: false,
        store_submit: false,
        submission_hop: false,
        system: true,
        rule_history: vec![],
        forwarding: delivery::Forwarding { rules_executed: true, ..Default::default() },
    }
}

/// The recipient bucket (`RecipientP2Type`): by the To and Cc headers for a submission that carries them (the store, an
/// authenticated SMTP client: Bcc for the rest); a message that arrived any other way has no type (`Recipient`).
fn kind_of(inb: &Inbound, to: &[String], cc: &[String], addr: &str, via: Option<&str>) -> Kind {
    if !(inb.store_submit || inb.submission_hop) {
        return Kind::Recipient;
    }
    let find = |l: &[String], a: &str| l.iter().any(|x| x.eq_ignore_ascii_case(a));
    for a in std::iter::once(addr).chain(via) {
        if find(to, a) {
            return Kind::To;
        }
        if find(cc, a) {
            return Kind::Cc;
        }
    }
    Kind::Bcc
}

fn is_ascii_line(s: &str) -> bool {
    s.is_ascii()
}

/// `JournalReport.CreateMessage` and `WriteTo`.
fn build(state: &AppState, inb: &Inbound, sender: Option<&str>, from: Option<&str>, raw: &[u8], original: &[u8], routed: &[Routed]) -> Vec<u8> {
    let domain = state.default_domain().unwrap_or_else(|| state.config.hostname.clone());
    let parsed = mail_parser::MessageParser::default().parse(raw);
    let subject = parsed.as_ref().and_then(|m| m.subject()).unwrap_or_default().to_owned();
    let message_id = mime::header_value(raw, "message-id").filter(|v| !v.trim().is_empty());
    let to = mime::header_value(raw, "to").map(|v| mime::addresses_in(&v)).unwrap_or_default();
    let cc = mime::header_value(raw, "cc").map(|v| mime::addresses_in(&v)).unwrap_or_default();
    // The report text. A line that would break the format (a CR or LF in a value) is cut at the break.
    let one = |s: &str| s.split(['\r', '\n']).next().unwrap_or_default().to_owned();
    let mut text = String::new();
    let sender_line = sender.or(from).map(one).filter(|s| !s.is_empty()).unwrap_or_else(|| "Unspecified Address".into());
    let _ = write!(text, "Sender: {sender_line}\r\n");
    if let (Some(s), Some(f)) = (sender, from) && !s.eq_ignore_ascii_case(f) {
        let _ = write!(text, "On-Behalf-Of: {}\r\n", one(f));
    }
    let _ = write!(text, "Subject: {}\r\n", one(&subject));
    let _ = write!(text, "Message-Id: {}\r\n", message_id.as_deref().map_or_else(|| "Unknown Message-ID".to_owned(), one));
    let mut bcc: Vec<&str> = vec![];
    for kind in [Kind::To, Kind::Cc, Kind::Bcc, Kind::Recipient] {
        for r in routed {
            let via = r.history.as_ref().map(|(_, a)| a.as_str());
            if kind_of(inb, &to, &cc, &r.addr, via) != kind {
                continue;
            }
            let label = match kind {
                Kind::To => "To",
                Kind::Cc => "Cc",
                Kind::Bcc => {
                    bcc.push(&r.addr);
                    "Bcc"
                }
                Kind::Recipient => "Recipient",
            };
            let _ = write!(text, "{label}: {}", one(&r.addr));
            if let Some((h, a)) = &r.history {
                let how = if *h == HistoryType::Expanded { "Expanded" } else { "Forwarded" };
                let _ = write!(text, ", {how}: {}", one(a));
            }
            text.push_str("\r\n");
        }
    }
    // The text part: us-ascii 7bit, else Latin-1 quoted-printable, else UTF-8 base64 (`OutboundCodePageDetector`).
    let (charset, cte, text_bytes): (&str, &str, Vec<u8>) = if is_ascii_line(&text) {
        ("us-ascii", "7bit", text.into_bytes())
    } else if text.chars().all(|c| (c as u32) < 256) {
        let latin1: Vec<u8> = text.chars().map(|c| c as u8).collect();
        ("iso-8859-1", "quoted-printable", crate::eight_to_seven::qp_body(&latin1))
    } else {
        use base64::Engine;
        let enc = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
        let mut b = String::new();
        for c in enc.as_bytes().chunks(76) {
            b.push_str(std::str::from_utf8(c).unwrap_or_default());
            b.push_str("\r\n");
        }
        ("utf-8", "base64", b.into_bytes())
    };
    // The attached original gets its Bcc recipients back (`X-MS-Exchange-Organization-BCC`).
    let mut attached = original.to_vec();
    if !bcc.is_empty() {
        let (end, _) = mime::header_block(&attached);
        let line = format!("BCC: {}\r\n", bcc.iter().map(|a| format!("<{a}>")).collect::<Vec<_>>().join(", "));
        attached.splice(end..end, line.into_bytes());
    }
    let cte_root = if attached.iter().any(|b| *b >= 0x80) { "8bit" } else { "binary" };
    let boundary = format!("_{}_", uuid::Uuid::new_v4());
    let mut out = Vec::with_capacity(attached.len() + 2048);
    let mut head = String::new();
    let _ = write!(head, "Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n");
    // `InsertAfter(null)`: the copies of From, To, Cc come out in the reverse order after the Subject.
    let _ = write!(head, "Subject: {}\r\n", one(&mime::header_value(raw, "subject").unwrap_or_default()));
    for name in ["cc", "to", "from"] {
        if let Some(v) = mime::header_value(raw, name) {
            let _ = write!(head, "{}: {}\r\n", if name == "cc" { "CC" } else if name == "to" { "To" } else { "From" }, one(&v));
        }
    }
    let _ = write!(head, "Sender: <MicrosoftExchange329e71ec88ae4615bbc36ab6ce41109e@{domain}>\r\n");
    let _ = write!(head, "Message-ID: <{}@journal.report.generator>\r\n", uuid::Uuid::new_v4());
    let _ = write!(head, "Date: {}\r\n", chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S +0000"));
    let _ = write!(head, "Content-Transfer-Encoding: {cte_root}\r\n");
    head.push_str("X-MS-Journal-Report:\r\n");
    if let Some(id) = &message_id {
        let _ = write!(head, "X-MS-Exchange-Parent-Message-Id: {}\r\n", one(id));
    }
    head.push_str("Auto-Submitted: auto-generated\r\nX-MS-Exchange-Generated-Message-Source: Journal Agent\r\nMIME-Version: 1.0\r\n\r\n");
    out.extend_from_slice(head.as_bytes());
    out.extend_from_slice(format!("--{boundary}\r\nContent-Type: text/plain; charset=\"{charset}\"\r\nContent-Transfer-Encoding: {cte}\r\n\r\n").as_bytes());
    out.extend_from_slice(&text_bytes);
    if !text_bytes.ends_with(b"\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}\r\nContent-Type: message/rfc822\r\nContent-Transfer-Encoding: {cte_root}\r\n\r\n").as_bytes());
    out.extend_from_slice(&attached);
    if !attached.ends_with(b"\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}\r\nContent-Type: text/plain; charset=\"us-ascii\"\r\n\r\n\r\n--{boundary}--\r\n").as_bytes());
    out
}
