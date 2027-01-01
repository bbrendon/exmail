//! Accepting a message: header stamping, delivery to local mailboxes and hand-off to the outbound queue.

use crate::{antispam::junk, dsn::{self, DsnRcpt, Envelope, Kind, RcptDsn, Report}, mime, queue};
use ex_http::AppState;
use ex_directory::{SendPermission, SenderContext, RestrictionSender};
pub use ex_directory::transport::remotedomain::MsgType;
use ex_store::{Account, DuplicateScope, Flags, FolderRole};
use std::{collections::BTreeMap, net::IpAddr};

/// Exchange build we imitate in `Received` headers.
pub const TRANSPORT_VERSION: &str = "15.2.2562.57";

/// How the store driver opens the mailbox for this message. Only mail
/// from inside the organisation (`MultilevelAuth.IsInternalMail`, the `AuthAs: Internal` stamp) gets the special
/// treatment: `IPM.Note.StorageQuotaWarning*` is a quota message, a DSN (`ObjectClass.IsDsn`: `REPORT.*.DR`/`.NDR`,
/// the `delivery-status` report type) a report message.
pub(crate) fn delivery_kind(stamped: &[u8]) -> ex_store::quota::DeliveryKind {
    use ex_store::quota::DeliveryKind;
    let internal = mime::header_value(stamped, "x-ms-exchange-organization-authas").is_some_and(|v| v.trim().eq_ignore_ascii_case("internal"));
    if !internal {
        return DeliveryKind::Normal;
    }
    if mime::header_value(stamped, "x-ms-exchange-organization-storagequota").is_some() {
        return DeliveryKind::Quota;
    }
    let ct = mime::header_value(stamped, "content-type").unwrap_or_default().to_ascii_lowercase();
    if ct.contains("report-type=delivery-status") { DeliveryKind::Report } else { DeliveryKind::Normal }
}

/// TLS parameters of the inbound session (for the `Received` header).
#[derive(Debug, Clone)]
pub struct TlsInfo {
    pub version: String,
    pub cipher: String,
}

/// What we know about how the message arrived.
#[derive(Debug, Clone)]
pub struct Inbound {
    pub helo: String,
    pub peer: Option<IpAddr>,
    pub local: Option<IpAddr>,
    pub tls: Option<TlsInfo>,
    /// Authenticated account address, if any.
    pub auth_as: Option<String>,
    /// Headers the anti-spam agents stamped (Sender ID, SCL, PCL ...), `\r\n`-terminated; for the local copy.
    pub stamps: String,
    /// Recipients the agents refused individually (address, `"<code> <text>"`): the sender gets a report.
    pub refused: Vec<(String, String)>,
    /// The copy is for the quarantine mailbox: the Junk E-mail rule does not apply.
    pub quarantine: bool,
    /// RET / ENVID of the message and when it arrived, for the reports.
    pub dsn: Envelope,
    /// When the message reached this server (`OriginalArrivalTime`): the end-to-end latency stamp counts from here.
    pub arrived: Option<std::time::Instant>,
    /// An SMTP client session submitted it: the hub stamps
    /// `X-ClientProxiedBy`. Mail the mailbox itself submits (MAPI, EWS, OWA) has no such session.
    pub client_proxied: bool,
    /// The mailbox itself submitted it through the store driver (MAPI, EWS, OWA, a rule's forward or reply), not an
    /// SMTP client session: AuthMechanism 04, no `X-ClientProxiedBy`, and the SCL -1 of a store submission.
    pub store_submit: bool,
    /// The Mailbox Transport Submission service took it from the mailbox (`SubmissionItemBase`): the message carries
    /// the `with mapi` hop of that service below the hub's. Set for what a client submits through the store.
    pub submission_hop: bool,
    /// A system message the transport generated itself (a delivery report): it never passed a receive connector, so
    /// it has no SMTP hop, keeps its own organization headers and is stamped as `SecureInternalSubmit` (05).
    pub system: bool,
    /// PidTagRuleTriggerHistory of the message when a mailbox rule generated it (see `inbox_rules`); only passed on
    /// in-process, as the history is a store property that never leaves the server.
    pub rule_history: Vec<u8>,
    /// What the Redirection Agent and the resolver passed on to a copy they resubmitted (mailbox forwarding).
    pub forwarding: Forwarding,
}

/// The state a copy carries when the Redirection Agent forwarded it for a mailbox's `ForwardingSmtpAddress` and
/// resubmitted it to the categorizer. Only passed on in-process: Exchange keeps the resolver part in
/// `X-MS-Exchange-Organization-*` headers, which our header firewall strips from what enters `deliver`.
#[derive(Debug, Clone, Default)]
pub struct Forwarding {
    /// The transport rules ran over this message (`X-MS-Exchange-Organization-RulesExecuted`): they run once.
    pub rules_executed: bool,
    /// `X-MS-Exchange-Inbox-Rules-Loop` values the agent added, in order (the forwarding mailboxes).
    pub loop_addresses: Vec<String>,
    /// `Resent-From` the agent prepended (a target outside the organization).
    pub resent_from: Option<String>,
    /// The `Network-Message-Id` of the message the copy was forked from: it stays the same.
    pub network_message_id: Option<String>,
    /// Message history and RedirectHandled of the resubmitted copy.
    pub state: ex_directory::MessageState,
    /// The agent marked the copy auto-forwarded (`X-MS-Exchange-Organization-AutoForwarded: true`), or an inbox rule
    /// forwarded or redirected it (`ForwardWorkItem`: `IsAutoForwarded`): the remote domain's AutoForwardEnabled
    /// decides whether it may leave the organization.
    pub auto_forwarded: bool,
    /// The message type the categorizer's restrictions see (`ResolverMessage.GetMessageType`): an inbox rule's reply
    /// (class `IPM.Note.Rules.ReplyTemplate.*`) is an `AutoReply`, a report is `Dr` / `Ndr`, an out-of-office reply
    /// one of the OOF types. The remote domain of an external recipient decides whether the message may go
    /// (`MsgTypeRestriction`, `OofRestriction`).
    pub msg_type: Option<MsgType>,
    /// The stamps of a message the Mailbox Rules Agent generated (see [`crate::agent_loop`]).
    pub agent: crate::agent_loop::AgentStamp,
    /// The voting properties of a reply a MAPI client submitted (see [`Vote`]); only the arbitration branch reads them.
    pub vote: Option<Vote>,
    /// The properties of a report item that its MIME does not carry: the delivered copy in a mailbox of the
    /// organisation gets them. Exchange keeps the item's properties between its own mailboxes; like [`Vote`] they travel
    /// next to the MIME.
    pub item_props: Vec<ex_store::PropBlob>,
    /// The journal agent's memory of the message ([`crate::journal`]).
    pub journal: crate::journal::State,
    /// The message is one an inbox rule generated (tracking: `RECEIVE` of source `MAILBOXRULE` instead of `SUBMIT`).
    pub rule: Option<InboxRule>,
    /// The content is this server's own: a mailbox submitted it and its From was checked, or the server wrote it itself.
    /// `store_submit`, `system` and `auth_as` do not say that: a rule's redirect of outside mail and the release of a moderated
    /// message have them too. Only what is set here (or passes the check of [`originates`]) may be DKIM-signed.
    pub own: bool,
}

/// What the message tracking row of a rule-generated message says about the rule.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboxRule {
    pub id: i64,
    pub forward_rule: Option<String>,
    pub original_message_id: String,
}

/// `PidLidVerbResponse` and `PidTagReportTag` of a message submitted through MAPI.
// exmail submits and delivers in one
// process: the properties travel next to the MIME instead of in a TNEF part (a store property never leaves the server).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Vote {
    pub response: String,
    pub report_tag: Vec<u8>,
}

impl Inbound {
    /// The stamp of mail the mailbox submits through the store: SCL -1, "do not filter". Mail an SMTP client submits
    /// carries no SCL (the lab's IMAP/POP/EWS captures of SMTP-submitted mail have none).
    // The SMTP receive path stamps SCL only through the content filter.
    pub fn authenticated_stamps() -> String {
        "X-MS-Exchange-Organization-SCL: -1\r\n".into()
    }
}

/// A recipient as given by the client; resolved (groups expanded, restrictions applied) at delivery.
#[derive(Debug, Clone)]
pub struct Rcpt {
    pub addr: String,
    /// NOTIFY / ORCPT of this recipient.
    pub dsn: RcptDsn,
}

impl Rcpt {
    pub fn new(addr: &str) -> Self {
        Self { addr: addr.to_owned(), dsn: RcptDsn::default() }
    }
}

/// The DSN request recorded for an address (compared without regard to case).
pub fn request_for<'a>(req: &'a [(String, RcptDsn)], addr: &str) -> Option<&'a RcptDsn> {
    req.iter().find(|(a, _)| a.eq_ignore_ascii_case(addr)).map(|(_, d)| d)
}

pub fn rfc2822_now() -> String {
    chrono::Local::now().format("%a, %-d %b %Y %H:%M:%S %z").to_string()
}

fn ip_text(ip: Option<IpAddr>) -> String {
    match ip {
        Some(IpAddr::V4(a)) => a.to_string(),
        Some(IpAddr::V6(a)) => format!("[{a}]"),
        None => "127.0.0.1".into(),
    }
}

/// Folds a header at spaces so lines stay under 78 columns (Exchange folds its own headers this way).
fn fold(line: &str) -> String {
    let mut out = String::new();
    let mut cur = 0usize;
    for (i, w) in line.split(' ').enumerate() {
        if i > 0 {
            if cur + 1 + w.len() > 78 {
                out.push_str("\r\n ");
                cur = 1;
            } else {
                out.push(' ');
                cur += 1;
            }
        }
        out.push_str(w);
        cur += w.len();
    }
    out.push_str("\r\n");
    out
}

/// TLS parameters of the hop between the transport services of this server (hub to Mailbox Transport) when the
/// client's session had none: Exchange's own services always talk TLS 1.2 with this suite (live capture).
const INTERNAL_HOP_TLS: (&str, &str) = ("TLS1_2", "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384");

/// Date of a `Received` hop in the local zone, from Unix seconds.
fn received_date(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map_or_else(rfc2822_now, |d| d.with_timezone(&chrono::Local).format("%a, %-d %b %Y %H:%M:%S %z").to_string())
}

/// When the message arrived (the date of the first hops): the envelope's arrival second, else now.
fn arrival_date(inb: &Inbound) -> String {
    if inb.dsn.arrival > 0 { received_date(inb.dsn.arrival) } else { rfc2822_now() }
}

/// One `Received:` header, clause order from, by, with, id, via, date.
/// `tls` is `Util.FormatReceivedHeaderWithClause`: the version and cipher of the hop's session, nothing when plain.
fn hop(from: (&str, String), by: (&str, String), tls: Option<(&str, &str)>, via: Option<&str>, date: &str) -> String {
    let tls = tls.map(|(v, c)| format!(" (version={v}, cipher={c})")).unwrap_or_default();
    let via = via.map(|v| format!(" via {v}")).unwrap_or_default();
    fold(&format!(
        "Received: from {} ({}) by {} ({}) with Microsoft SMTP Server{tls} id {TRANSPORT_VERSION}{via}; {date}",
        from.0, from.1, by.0, by.1
    ))
}

fn tls_pair(t: &TlsInfo) -> (&str, &str) {
    (&t.version, &t.cipher)
}

/// The hop of the session with the client, as the transport service that terminates it writes it (live capture,
/// 15.2.2562.57).
pub fn received_header(state: &AppState, inb: &Inbound) -> String {
    hop(
        (&inb.helo, ip_text(inb.peer)),
        (&state.config.hostname, ip_text(inb.local)),
        inb.tls.as_ref().map(tls_pair),
        None,
        &arrival_date(inb),
    )
}

/// The `Received:` header the Mailbox Transport Submission service puts on a message it takes from a mailbox, the
/// lowest hop: `from <mailbox server> (<its address>) by <this server> (<its address>) with mapi id <file version>`.
/// One process is both servers.
// Lab (analysis/live/owa-list-diff.txt): `from <fqdn> ([fe80::..]) by <fqdn> ([fe80::..%8]) with mapi id 15.02.2562.057`
// below the hub's hop. Exchange writes the host's first DNS address (an IPv6 link-local one there, with a scope id on the
// `by` side); exmail writes the address of its own connection like the other hops.
fn submission_hop(state: &AppState, inb: &Inbound) -> String {
    let ip = ip_text(inb.local);
    let h = &state.config.hostname;
    fold(&format!("Received: from {h} ({ip}) by {h} ({ip}) with mapi id 15.02.2562.057; {}", rfc2822_now()))
}

/// Anonymous mail (port 25) passes three services: Front End Transport takes the client's connection (its hop says
/// `via Frontend Transport` and carries the client's TLS), the hub receives it from the front end over TLS, the
/// Mailbox Transport service delivers it. The hub's hop sits above the front end's.
fn frontend_hops(state: &AppState, inb: &Inbound) -> String {
    let host = &state.config.hostname;
    let ip = ip_text(inb.local);
    let date = arrival_date(inb);
    let internal = internal_tls(inb);
    let mut out = hop((host, ip.clone()), (host, ip.clone()), Some(tls_pair(&internal)), None, &date);
    out.push_str(&hop(
        (&inb.helo, ip_text(inb.peer)),
        (host, ip),
        inb.tls.as_ref().map(tls_pair),
        Some("Frontend Transport"),
        &date,
    ));
    out
}

/// TLS of the hub / Mailbox Transport hops: the negotiated session when the client had TLS, else the internal one.
fn internal_tls(inb: &Inbound) -> TlsInfo {
    inb.tls.clone().unwrap_or(TlsInfo { version: INTERNAL_HOP_TLS.0.into(), cipher: INTERNAL_HOP_TLS.1.into() })
}

/// The `Received:` header of the Mailbox Transport Delivery hop, the topmost header of a delivered message.
/// The hub reaches the mailbox transport service
/// over TLS with its own FQDN as the hello name (live capture, 15.2.2562.57: imap-993-messages.txt); the session
/// parameters are those of the TLS session the message came in on.
pub fn mailbox_received_header(state: &AppState, inb: &Inbound) -> String {
    let ip = ip_text(inb.local);
    let h = &state.config.hostname;
    let tls = internal_tls(inb);
    hop((h, ip.clone()), (h, ip), Some(tls_pair(&tls)), Some("Mailbox Transport"), &rfc2822_now())
}

/// `TimeSpan.ToString()` (the "c" format): `[d.]hh:mm:ss[.fffffff]`.
pub(crate) fn timespan(d: std::time::Duration) -> String {
    let secs = d.as_secs();
    let (days, h, m, s) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    let ticks = d.subsec_nanos() / 100;
    let mut out = if days > 0 { format!("{days}.{h:02}:{m:02}:{s:02}") } else { format!("{h:02}:{m:02}:{s:02}") };
    if ticks > 0 {
        out.push_str(&format!(".{ticks:07}"));
    }
    out
}

/// Header fields of a block, each with its folded continuation lines.
pub(crate) fn split_fields(head: &[u8]) -> Vec<&[u8]> {
    let mut out: Vec<&[u8]> = vec![];
    let (mut start, mut pos) = (0, 0);
    for line in head.split_inclusive(|&b| b == b'\n') {
        if pos > start && !matches!(line.first(), Some(b' ' | b'\t')) {
            out.push(&head[start..pos]);
            start = pos;
        }
        pos += line.len();
    }
    if pos > start {
        out.push(&head[start..pos]);
    }
    out
}

fn field_is(f: &[u8], name: &str) -> bool {
    f.len() > name.len() && f[..name.len()].eq_ignore_ascii_case(name.as_bytes()) && f[name.len()] == b':'
}

/// Builds the bytes to store/queue: our headers around the client's message.
/// Live captures: imap-993-messages.txt (authenticated),
/// owa-list-diff.txt (anonymous). `local` is the stored copy; the queued copy only gets the `Received` hop.
/// `net_id` is the `X-MS-Exchange-Organization-Network-Message-Id` of the stored copy; `p2` the
/// `X-MS-Exchange-Organization-Recipient-P2-Type` of a copy the resolver forwarded (see `deliver`).
pub fn stamp(state: &AppState, inb: &Inbound, sender: &str, raw: &[u8], local: bool, net_id: &str, p2: Option<&str>) -> Vec<u8> {
    if inb.system {
        return stamp_system(state, inb, sender, raw, local, net_id, p2);
    }
    let raw = header_firewall(raw);
    let (end, _) = mime::header_block(&raw);
    let (head, rest) = raw.split_at(end);
    let mut fields = split_fields(head);
    // The stored copy writes MIME-Version first (live capture), ahead of every `Received`.
    let mut mime_version = None;
    if local && let Some(i) = fields.iter().position(|f| field_is(f, "mime-version")) {
        mime_version = Some(fields.remove(i));
    }
    let anonymous = inb.auth_as.is_none();
    let mut prefix = String::new();
    let resent_from = inb.forwarding.resent_from.as_deref().map(|a| format!("Resent-From: <{a}>\r\n")).unwrap_or_default();
    if local {
        prefix.push_str(&mailbox_received_header(state, inb));
        prefix.push_str(&resent_from);
        prefix.push_str(&if anonymous { frontend_hops(state, inb) } else { received_header(state, inb) });
    } else {
        prefix.push_str(&resent_from);
        prefix.push_str(&received_header(state, inb));
    }
    if inb.submission_hop {
        prefix.push_str(&submission_hop(state, inb));
    }
    let loop_lines: String = inb
        .forwarding
        .loop_addresses
        .iter()
        .map(|a| format!("{}: {a}\r\n", crate::autoreply::LOOP_HEADER))
        .collect();
    let has = |names: &[&str]| fields.iter().any(|f| names.iter().any(|n| field_is(f, n)));
    let mut tail = String::new();
    if !has(&["message-id"]) {
        tail.push_str(&format!("Message-ID: <{}@{}>\r\n", uuid::Uuid::new_v4().simple(), state.config.hostname));
    }
    if !has(&["from", "sender", "resent-sender", "resent-from", "resent-reply-to", "reply-to", "return-receipt-to", "errors-to"])
        && !sender.is_empty()
    {
        tail.push_str(&format!("From: {sender}\r\n"));
    }
    if !has(&["to", "resent-to", "cc", "resent-cc", "bcc", "resent-bcc", "apparently-to"]) {
        tail.push_str("To: Undisclosed recipients:;\r\n");
    }
    let return_path = format!("Return-Path: {}\r\n", if sender.is_empty() { "<>" } else { sender });
    let mut replaced = false;
    let mut kept: Vec<std::borrow::Cow<[u8]>> = vec![];
    for f in &fields {
        if !inb.forwarding.agent.headers.is_empty() && field_is(f, "x-ms-exchange-generated-message-source") {
            continue;
        }
        if local && field_is(f, "return-path") {
            // One Return-Path only: the first is rewritten where it stands, the others go.
            if !replaced {
                kept.push(std::borrow::Cow::Owned(return_path.clone().into_bytes()));
            }
            replaced = true;
        } else {
            kept.push(std::borrow::Cow::Borrowed(f));
        }
    }
    if local && !replaced {
        tail.push_str(&return_path);
    }
    if !has(&["date"]) {
        tail.push_str(&format!("Date: {}\r\n", rfc2822_now()));
    }
    if local {
        let host = &state.config.hostname;
        tail.push_str(&format!("X-MS-Exchange-Organization-Network-Message-Id: {net_id}\r\n"));
        tail.push_str(&inb.forwarding.agent.headers);
        tail.push_str(&inb.stamps);
        tail.push_str(&format!("X-MS-Exchange-Organization-AuthSource: {host}\r\n"));
        if anonymous {
            // `WriteAnonymousHeaders`: no AuthMechanism, and no X-Originating-IP (not a mail client's submission).
            tail.push_str("X-MS-Exchange-Organization-AuthAs: Anonymous\r\n");
        } else {
            // Mechanism 07: the hub sees every client-proxied session as `Login` whatever the client used
            // (`XProxySmtpInCommand`: `SmtpIdentityFactory.FromAuthCommand(Login, MultilevelAuthMechanism.Login, ..)`).
            // Mechanism 04 (`MultilevelAuthMechanism.SecureMapiSubmit`, the store driver's submission): mail the
            // mailbox submitted through MAPI, EWS or OWA (lab capture owa-list-diff.txt).
            let mechanism = if inb.store_submit { "04" } else { "07" };
            tail.push_str(&format!("X-MS-Exchange-Organization-AuthAs: Internal\r\nX-MS-Exchange-Organization-AuthMechanism: {mechanism}\r\n"));
            if let Some(ip) = inb.peer {
                tail.push_str(&format!("X-Originating-IP: [{ip}]\r\n"));
            }
            if inb.client_proxied && !inb.store_submit {
                let ip = ip_text(inb.local);
                tail.push_str(&fold(&format!("X-ClientProxiedBy: {host} ({ip}) To {host} ({ip})")));
            }
        }
        // Not copied from the capture: X-MS-Exchange-Organization-AVStamp-Enterprise, which claims an
        // antivirus scan this server does not do.
        // History lines themselves do not reach the stored copy (lab capture smtp-forwarding-lab.txt, T4).
        if let Some(p2) = p2 {
            tail.push_str(&format!("X-MS-Exchange-Organization-Recipient-P2-Type: {p2}\r\n"));
        }
        tail.push_str(&loop_lines);
        if let Some(t) = inb.arrived {
            tail.push_str(&format!("X-MS-Exchange-Transport-EndToEndLatency: {}\r\n", timespan(t.elapsed())));
        }
        tail.push_str("X-MS-Exchange-Processed-By-BccFoldering: 15.02.2562.057\r\n");
    } else {
        tail.push_str(&inb.forwarding.agent.headers);
        tail.push_str(&loop_lines);
    }
    let mut out = Vec::with_capacity(raw.len() + prefix.len() + tail.len() + 64);
    if let Some(m) = mime_version {
        out.extend_from_slice(m);
    }
    out.extend_from_slice(prefix.as_bytes());
    for f in &kept {
        out.extend_from_slice(f);
    }
    // A header block that ends without a line break (no body at all) gets one before ours.
    if !out.ends_with(b"\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(tail.as_bytes());
    out.extend_from_slice(rest);
    out
}

/// [`stamp`] for a system message (see [`Inbound::system`]). The stored copy has only the Mailbox Transport hop and the
/// organization headers ahead of the report's own last header, `MIME-Version`: AuthSource, AuthAs Internal,
/// AuthMechanism 05, Network-Message-Id, `Return-Path: <>`, the latency and BccFoldering stamps (lab capture
/// analysis/live/dsn-lab.txt, the stored "Delivered:" report). The queued copy gets no hop: no receive connector took it.
fn stamp_system(state: &AppState, inb: &Inbound, sender: &str, raw: &[u8], local: bool, net_id: &str, p2: Option<&str>) -> Vec<u8> {
    let (end, _) = mime::header_block(raw);
    let (head, rest) = raw.split_at(end);
    let fields: Vec<&[u8]> = split_fields(head).into_iter().filter(|f| !(local && field_is(f, "return-path"))).collect();
    let loop_lines: String = inb.forwarding.loop_addresses.iter().map(|a| format!("{}: {a}\r\n", crate::autoreply::LOOP_HEADER)).collect();
    let mut tail = String::new();
    if local {
        let host = &state.config.hostname;
        tail.push_str(&format!(
            "X-MS-Exchange-Organization-AuthSource: {host}\r\nX-MS-Exchange-Organization-AuthAs: Internal\r\n\
             X-MS-Exchange-Organization-AuthMechanism: 05\r\nX-MS-Exchange-Organization-Network-Message-Id: {net_id}\r\n"
        ));
        if let Some(p2) = p2 {
            tail.push_str(&format!("X-MS-Exchange-Organization-Recipient-P2-Type: {p2}\r\n"));
        }
        tail.push_str(&loop_lines);
        // A journal report is sent from the JournalingReportNdrTo address (lab: `Return-Path: <address>`, no angle brackets).
        if inb.forwarding.journal.report && !sender.is_empty() {
            tail.push_str(&format!("Return-Path: {sender}\r\n"));
        } else {
            tail.push_str("Return-Path: <>\r\n");
        }
        if let Some(t) = inb.arrived {
            tail.push_str(&format!("X-MS-Exchange-Transport-EndToEndLatency: {}\r\n", timespan(t.elapsed())));
        }
        tail.push_str("X-MS-Exchange-Processed-By-BccFoldering: 15.02.2562.057\r\n");
    } else {
        tail.push_str(&loop_lines);
    }
    let at = fields.iter().rposition(|f| field_is(f, "mime-version")).unwrap_or(fields.len());
    let mut out = Vec::with_capacity(raw.len() + tail.len() + 256);
    if local {
        out.extend_from_slice(mailbox_received_header(state, inb).as_bytes());
    }
    for f in &fields[..at] {
        out.extend_from_slice(f);
    }
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(tail.as_bytes());
    for f in &fields[at..] {
        out.extend_from_slice(f);
    }
    if !out.ends_with(b"\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(rest);
    out
}

/// Appends a raw message to the account's folder with this role, whether or not the mailbox had it before.
pub async fn deliver_item(state: &AppState, account_id: i64, role: FolderRole, raw: &[u8]) -> ex_store::Result<ex_store::Item> {
    let folder = state.store.folder_by_role(account_id, role).await?;
    // A read receipt asked for in the message waits for the message to be read (see `receipts`).
    state.store.append_delivered(account_id, folder.id, raw, crate::receipts::delivery_flags(raw)).await
}

/// Puts a message the Junk E-mail rule caught in Junk Email, or in the Inbox if the mailbox has no such folder; returns the
/// folder.
async fn deliver_junk(state: &AppState, account_id: i64, raw: &[u8]) -> ex_store::Result<i64> {
    let folder = match state.store.folder_by_role(account_id, FolderRole::JunkEmail).await {
        Ok(f) => f,
        Err(_) => state.store.folder_by_role(account_id, FolderRole::Inbox).await?,
    };
    let flags = crate::receipts::delivery_flags(raw);
    state.store.deliver_message(account_id, folder.id, raw, flags, &[], false, DuplicateScope::Mailbox).await?;
    Ok(folder.id)
}

/// Stores the message where the Inbox rules put it, plus the copies the rules asked for.
async fn deliver_planned(state: &AppState, account_id: i64, plan: &crate::inbox_rules::Plan) -> ex_store::Result<ex_store::Item> {
    let flags = crate::receipts::delivery_flags(&plan.raw).with(plan.flags);
    let inbox = state.store.folder_by_role(account_id, FolderRole::Inbox).await.is_ok_and(|f| f.id == plan.folder);
    let other = inbox && crate::focused::is_other(state, account_id, &plan.raw).await;
    let item = state.store.deliver_message(account_id, plan.folder, &plan.raw, flags, &plan.keywords, other, DuplicateScope::Mailbox).await?;
    crate::inbox_rules::save_history(state, account_id, item.id, &plan.history).await;
    // A rule's flag action (`TagWorkItem`) sets the follow-up state like `Item.SetFlag` / `CompleteFlag`: the detail properties too.
    if item.flags.follow_up_status() != ex_store::followup::NOT_FLAGGED {
        let mut before = item.clone();
        before.flags = before.flags.with_follow_up(ex_store::followup::NOT_FLAGGED);
        if let Err(e) = state.store.follow_up_changed(account_id, &before, item.flags).await {
            tracing::warn!(error = %e, account = account_id, "writing the follow-up properties of a rule-flagged message failed");
        }
    }
    for &copy in &plan.copies {
        if copy != plan.folder {
            // A copy is stored unread.
            let mut cf = crate::receipts::delivery_flags(&plan.raw);
            if plan.flags.contains(Flags::SEEN) {
                cf = cf.with(Flags::SEEN);
            }
            let copied = state.store.append_rule_copy(account_id, &item, copy, &plan.raw, cf, &plan.keywords).await?;
            crate::inbox_rules::save_history(state, account_id, copied.id, &plan.history).await;
        }
    }
    Ok(item)
}

/// The conversation action of the message's conversation, if the mailbox has one: the folder it moves the message to and the
/// categories it adds (`ConversationActionItem.TargetFolderId`, `GetCategoriesForItem`).
async fn apply_conversation_action(state: &AppState, account_id: i64, plan: &mut crate::inbox_rules::Plan) {
    let subject = mail_parser::MessageParser::new().parse_headers(&plan.raw).and_then(|m| m.subject().map(str::to_owned)).unwrap_or_default();
    let conv = ex_store::conversation::id(&subject);
    match state.store.conversation_delivery_action(account_id, &conv).await {
        Ok(Some(a)) => {
            if let Some(f) = a.folder {
                plan.folder = f;
            }
            for c in a.categories {
                if !plan.keywords.iter().any(|k| k.eq_ignore_ascii_case(&c)) {
                    plan.keywords.push(c);
                }
            }
        }
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %e, account = account_id, "reading the conversation action failed"),
    }
}

/// Looks up an address; tries the address as given, then lower-cased.
pub async fn lookup_account(state: &AppState, addr: &str) -> ex_store::Result<Option<Account>> {
    if let Some(a) = state.store.account_by_address(addr).await? {
        return Ok(Some(a));
    }
    let lower = addr.to_ascii_lowercase();
    if lower != addr {
        return state.store.account_by_address(&lower).await;
    }
    Ok(None)
}

/// Primary address plus aliases.
pub async fn account_addresses(state: &AppState, account: &Account) -> ex_store::Result<Vec<String>> {
    let mut v = vec![account.primary_address.clone()];
    v.extend(state.store.addresses(account.id).await?);
    Ok(v)
}

/// Header firewall (as Exchange's): removes headers that only this organization's servers may set, so a
/// sender cannot pass a message off as internal (`X-MS-Exchange-Organization-AuthAs: Internal`) or hand us
/// an anti-spam verdict (`X-MS-Exchange-Organization-SCL: -1`, `...-SenderIdResult: Pass`). Applied to every
/// message we accept; our own stamps are added in front afterwards.
pub fn header_firewall(raw: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    const PREFIXES: [&[u8]; 3] = [b"x-ms-exchange-organization-", b"x-ms-exchange-forest-", b"x-ms-exchange-crosspremises-"];
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 2)
        .or_else(|| raw.windows(2).position(|w| w == b"\n\n").map(|i| i + 1))
        .unwrap_or(raw.len());
    let banned = |line: &[u8]| PREFIXES.iter().any(|p| line.len() >= p.len() && line[..p.len()].eq_ignore_ascii_case(p));
    let head = &raw[..end];
    // Split into lines keeping terminators; a folded continuation belongs to the header before it.
    let mut lines = vec![];
    let mut start = 0;
    for (i, b) in head.iter().enumerate() {
        if *b == b'\n' {
            lines.push(&head[start..=i]);
            start = i + 1;
        }
    }
    if start < head.len() {
        lines.push(&head[start..]);
    }
    if !lines.iter().any(|l| banned(l)) {
        return std::borrow::Cow::Borrowed(raw);
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut dropping = false;
    for l in lines {
        let continuation = matches!(l.first(), Some(b' ' | b'\t'));
        if !continuation {
            dropping = banned(l);
        }
        if !dropping {
            out.extend_from_slice(l);
        }
    }
    out.extend_from_slice(&raw[end..]);
    std::borrow::Cow::Owned(out)
}

pub fn domain_of(addr: &str) -> &str {
    addr.rsplit_once('@').map_or("", |(_, d)| d)
}

/// Does the message originate here, so that the domain of its From may vouch for it (DKIM)? True for what
/// [`Forwarding::own`] marks, and for what an authenticated SMTP client sent with a From it may use. False for everything
/// else, first of all outside mail that is only passed on (forwarding, groups, contacts, relay domains), whatever its From says.
///
/// The receive connector's check ([`crate::route::verify_client`]) is not enough: it judges the Sender header when there is
/// one, and as in Exchange lets a meeting request, or a From that is no object of ours, pass with somebody else's From. The
/// permission is that of the client (`auth_as`), not of the sender account, which forwarding replaces with the mailbox.
pub(crate) fn originates(snap: &ex_directory::Snapshot, inb: &Inbound, raw: &[u8]) -> bool {
    if inb.forwarding.own {
        return true;
    }
    if inb.system || inb.store_submit {
        return false;
    }
    let Some(client) = inb.auth_as.as_deref().and_then(|a| snap.account_for_address(a)) else { return false };
    crate::dkim::from_address(raw).is_some_and(|from| snap.send_permission(client, &from) != SendPermission::Denied)
}

/// Resolves the recipients like the transport categorizer, delivers one copy to every local mailbox and
/// mail-enabled public folder, queues the remote addresses (contacts and non-local domains) and sends the sender
/// an NDR for the recipients that were refused (group restrictions, folder permission, unknown address of one of
/// our domains). `sender_account` is the authenticated sender, used for non-delivery reports.
pub async fn deliver(
    state: &AppState,
    inb: &Inbound,
    sender: &str,
    sender_account: Option<i64>,
    rcpts: &[Rcpt],
    raw: &[u8],
) -> anyhow::Result<()> {
    let mut ids = crate::track::current(raw);
    // A copy resubmitted outside its session (a moderator's release) keeps the direction of its submission.
    ids.originating |= inb.auth_as.is_some() || inb.store_submit || inb.system;
    let snap = crate::route::directory(state).snapshot().await?;
    // Mail to the arbitration mailbox is a moderator's
    // decision (only from internal, authenticated senders); it is consumed here, never stored.
    if rcpts.iter().any(|r| crate::moderation::is_arbitration(state, &r.addr)) {
        let (arb, rest): (Vec<&Rcpt>, Vec<&Rcpt>) = rcpts.iter().partition(|r| crate::moderation::is_arbitration(state, &r.addr));
        // `MultilevelAuth.IsInternalMail`: a mailbox's own submission, or the transport's own report.
        let internal = inb.auth_as.is_some() && (sender_account.is_some() || inb.system);
        let incoming = crate::moderation::Incoming { vote: inb.forwarding.vote.as_ref(), msg_type: inb.forwarding.msg_type };
        if let crate::moderation::Verdict::Refused(response) = crate::moderation::decision(state, &snap, sender, internal, &incoming, raw).await {
            let failed: Vec<(String, String)> = arb.iter().map(|r| (r.addr.clone(), response.to_owned())).collect();
            if inb.dsn.no_reports {
                crate::track::failed(state, &ids, raw, "ROUTING", sender, &failed);
            }
            queue::send_failure_ndr(state, sender, sender_account, &failed, raw, &inb.dsn, &[]).await;
        }
        if rest.is_empty() {
            return Ok(());
        }
        let rest: Vec<Rcpt> = rest.into_iter().cloned().collect();
        return Box::pin(deliver(state, inb, sender, sender_account, &rest, raw)).await;
    }
    let journal_inb;
    let (mut inb, mut sender, mut sender_account) = (inb, sender, sender_account);
    if let Some((next, null_sender)) = crate::journal::submitted(state, inb, sender, rcpts, raw).await {
        journal_inb = next;
        inb = &journal_inb;
        if null_sender {
            sender = "";
            sender_account = None;
        }
    }
    if let Some(plan) = crate::transport_rules::run(state, inb, sender, sender_account, rcpts, raw, &snap).await {
        for (copy_rcpts, copy_raw, stamps) in plan.copies {
            let mut copy = inb.clone();
            copy.stamps = stamps;
            copy.forwarding.rules_executed = true;
            Box::pin(deliver(state, &copy, sender, sender_account, &copy_rcpts, &copy_raw)).await?;
        }
        return Ok(());
    }
    let authenticated = inb.auth_as.is_some();
    let ctx = SenderContext {
        account: if sender.is_empty() { None } else { snap.account_for_address(sender) },
        authenticated,
        check: restriction_sender(state, &snap, inb, authenticated, raw).await,
    };
    let addrs: Vec<&str> = rcpts.iter().map(|r| r.addr.as_str()).collect();
    let mut cat = snap.categorize_with(ctx, &addrs, &inb.forwarding.state);
    // An external-audience out-of-office reply of an internal sender is
    // not delivered to an internal recipient.
    if let Some(reason) = ex_directory::transport::remotedomain::internal_block(inb.forwarding.msg_type, sender_account.is_some()) {
        if !cat.delivery.accounts.is_empty() || !cat.delivery.folders.is_empty() {
            tracing::info!(reason, "out-of-office reply to internal recipients dropped");
        }
        cat.delivery.accounts.clear();
        cat.delivery.folders.clear();
        cat.redirects.clear();
    }
    // A moderated recipient is held; the moderators get the request
    // (`250 2.1.5 Resolver.MT.StartModeration`, no report), or the recipient fails.
    let mut moderation_failed: Vec<(String, String)> = vec![];
    for m in &cat.moderated {
        if let Err(response) = crate::moderation::start(state, &snap, m, sender, raw, originates(&snap, inb, raw), inb.dsn.no_reports).await {
            // A loop fails the recipient with DsnRequested Never.
            if response == crate::moderation::LOOP {
                tracing::info!(recipient = %m.address, "moderation loop: recipient failed without a report");
                continue;
            }
            moderation_failed.push((m.address.clone(), response.to_owned()));
        }
    }
    // Message tracking: the resolver's rows.
    for (&account, used) in &cat.emails {
        if let Some(primary) = snap.account(account).map(|a| a.address.clone()).filter(|p| !p.eq_ignore_ascii_case(used) && rcpts.iter().any(|r| r.addr.eq_ignore_ascii_case(used))) {
            crate::track::related(state, "RESOLVE", &ids, raw, sender, used, &[primary], "");
        }
    }
    for (group, members) in &cat.expansions {
        crate::track::related(state, "EXPAND", &ids, raw, sender, group, members, "250 2.1.5 RESOLVER.GRP.Expanded; distribution list expanded");
    }
    for rd in &cat.redirects {
        crate::track::related(state, "REDIRECT", &ids, raw, sender, &rd.original, std::slice::from_ref(&rd.target), "");
        if rd.deliver_and_forward {
            crate::track::related(state, "REDIRECT", &ids, raw, sender, &rd.original, std::slice::from_ref(&rd.original), "");
        }
    }
    // One Network-Message-Id for every copy of this message, the forwarded ones included (lab capture).
    let net_id = inb.forwarding.network_message_id.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    // The DSN request of every recipient (a contact is queued under the address of the contact).
    let mut req: Vec<(String, RcptDsn)> = rcpts.iter().map(|r| (r.addr.clone(), r.dsn.clone())).collect();
    for r in rcpts {
        if let Some(ex_directory::Recipient::Contact { address, .. }) = snap.resolve(&r.addr) {
            req.push((address, r.dsn.clone()));
        }
    }
    // The target of a mailbox's ForwardingAddress inherits the mailbox's DSN request; the ORCPT names the mailbox
    // unless the mailbox keeps its own copy.
    // GetChildExpansion (`orcpt = Recipient.ORcpt ?? "rfc822;" + Recipient.Email` for a plain forward only).
    for rd in &cat.redirects {
        if let Some(d) = request_for(&req, &rd.original).cloned() {
            let orcpt = if rd.deliver_and_forward { None } else { Some(d.orcpt.clone().unwrap_or_else(|| format!("rfc822;{}", rd.original))) };
            req.push((rd.target.clone(), RcptDsn { notify: d.notify, orcpt }));
        }
    }
    let redirects = redirection_agent(&snap, &cat, inb, raw, rcpts);
    // Size and recipient limits (the categorizer's). A limit on the whole message refuses every recipient with one report.
    // The sender's size limit is asked of every message but journal reports and the transport's own, the null reverse
    // path included; the others of a message with a sender only.
    let sized = !inb.system && !inb.forwarding.journal.skip_limits();
    let limited = !sender.is_empty() && !inb.forwarding.journal.skip_limits();
    let own = ctx.account.map(|id| snap.mailbox_limits(id)).unwrap_or_default();
    // A recipient mailbox with its own `MaxReceiveSize` is judged by it, the others by the organization's.
    let own_receive = cat.delivery.accounts.iter().any(|&id| snap.mailbox_limits(id).max_receive.is_some());
    let checks = Checks { recipients: limited.then_some(rcpts.len()), sender: sized, receive: limited && !own_receive };
    // A message submitted from a mailbox is measured as the store holds it, one received over SMTP as it came.
    let size = if inb.store_submit { store_size(raw) } else { raw.len() };
    if let Some(reason) = Box::pin(message_limit(state, own, authenticated, size, checks)).await {
        Box::pin(refuse_all(state, inb, sender, sender_account, rcpts, raw, reason, &req)).await;
        return Ok(());
    }
    let mut too_large: Vec<(String, String)> = vec![];
    if limited && own_receive {
        let org = ex_directory::transport::config::load(&state.store).await?.max_receive_size;
        let over = |max: Option<u64>| max.is_some_and(|max| (size as u64).div_ceil(1024) > max / 1024);
        cat.delivery.accounts.retain(|&id| {
            let refused = over(snap.mailbox_limits(id).max_receive.or(org));
            if refused {
                too_large.push((snap.account(id).map(|a| a.address.clone()).unwrap_or_default(), format!("550 {RECIPIENT_TOO_LARGE}")));
            }
            !refused
        });
        // Recipients outside the organization and public folders have no limit of their own.
        if over(org) {
            too_large.extend(cat.delivery.external.drain(..).map(|a| (a, format!("550 {RECIPIENT_TOO_LARGE}"))));
        }
    }
    let mut failed_accounts: Vec<i64> = vec![];
    let mut failed: Vec<(String, String)> = cat
        .failures
        .iter()
        .map(|f| {
            let (code, text) = crate::route::refusal(f.reason);
            (f.address.clone(), format!("{code} {text}"))
        })
        .collect();
    // Recipients the anti-spam agents refused one by one are reported with the rest.
    failed.extend(inb.refused.iter().cloned());
    failed.extend(moderation_failed);
    failed.extend(too_large);
    let mut remote: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut add_remote = |a: &str| {
        let list = remote.entry(domain_of(a).to_ascii_lowercase()).or_default();
        if !list.iter().any(|x| x.eq_ignore_ascii_case(a)) {
            list.push(a.to_owned());
        }
    };
    // A message of a restricted type (report, automatic reply, out-of-office reply) or an auto-forwarded copy reaches
    // an external recipient only where the recipient's remote domain allows it; the others are dropped without a
    // report ("250 2.1.5 RESOLVER.MSGTYPE.AF; handled AutoForward addressed to external recipient", lab capture T6).
    let domains = if inb.forwarding.auto_forwarded || inb.forwarding.msg_type.is_some() {
        Some(ex_directory::transport::remotedomain::load_all(&state.store).await.unwrap_or_else(|_| vec![ex_directory::transport::remotedomain::RemoteDomain::default()]))
    } else {
        None
    };
    // `ExternalOofOptions` of the sender (Sender.AllowExternalOofs: External, the default, or InternalOnly).
    let allow_external_oofs = ctx.account.and_then(|id| snap.account(id)).is_none_or(|a| a.allow_external_oofs());
    let block = |a: &str| -> Option<&'static str> {
        let all = domains.as_ref()?;
        let entry = ex_directory::transport::remotedomain::best_match(all, domain_of(a));
        ex_directory::transport::remotedomain::external_block(entry, inb.forwarding.msg_type, inb.forwarding.auto_forwarded, allow_external_oofs)
    };
    let mut dropped: Vec<(&str, &str)> = vec![];
    for a in &cat.delivery.external {
        if let Some(reason) = block(a) {
            dropped.push((a, reason));
            continue;
        }
        add_remote(a);
    }
    for a in &cat.unresolved {
        if state.accepted_domains().is_authoritative(domain_of(a)) {
            failed.push((a.clone(), format!("{} {}", crate::route::NOT_FOUND.0, crate::route::NOT_FOUND.1)));
        } else if let Some(reason) = block(a) {
            dropped.push((a, reason));
        } else {
            add_remote(a);
        }
    }
    for (a, reason) in &dropped {
        tracing::info!(recipient = %a, reason, "message to an external recipient dropped by the remote domain");
    }
    // The recipients that go on are journaled.
    {
        let mut routed: Vec<crate::journal::Routed> = vec![];
        let hist = |id: i64| cat.histories.get(&id).and_then(|h| h.first()).map(|r| (r.kind, r.address.clone()));
        for &id in &cat.delivery.accounts {
            if let Some(a) = snap.account(id) {
                routed.push(crate::journal::Routed { addr: cat.emails.get(&id).cloned().unwrap_or_else(|| a.address.clone()), history: hist(id) });
            }
        }
        let skip: Vec<&str> = dropped.iter().map(|(a, _)| *a).collect();
        for a in cat.delivery.external.iter().chain(cat.unresolved.iter().filter(|a| !state.accepted_domains().is_authoritative(domain_of(a)))) {
            if !skip.contains(&a.as_str()) {
                routed.push(crate::journal::Routed { addr: a.clone(), history: None });
            }
        }
        for r in rcpts {
            if matches!(snap.resolve(&r.addr), Some(ex_directory::Recipient::PublicFolder { .. })) {
                routed.push(crate::journal::Routed { addr: r.addr.clone(), history: None });
            }
        }
        if !routed.is_empty() && inb.forwarding.journal.original.is_some() {
            let original = stamp(state, inb, sender, raw, false, &net_id, None);
            crate::journal::report(state, inb, &snap, sender, raw, &original, &routed).await;
        }
    }
    // Queue remote mail first: it is the durable step; a retried SMTP transaction can then at worst
    // duplicate a local copy, never lose a remote one.
    if !remote.is_empty() {
        let out = stamp(state, inb, sender, raw, false, &net_id, None);
        let own = originates(&snap, inb, &out);
        for (domain, addrs) in remote {
            queue::enqueue_dsn(state, sender, sender_account, &domain, addrs, &out, &inb.dsn, &req, own).await?;
        }
    }
    // Mailboxes the Redirection Agent forwards are delivered (if at all) by the resubmitted copy.
    let locals: Vec<i64> = cat.delivery.accounts.iter().copied().filter(|id| !redirects.iter().any(|r| r.account == *id)).collect();
    // The mailboxes and public folders that had the message already.
    let (mut duplicates, mut duplicate_folders): (Vec<i64>, Vec<i64>) = (vec![], vec![]);
    if !locals.is_empty() || !cat.delivery.folders.is_empty() {
        let copy = stamp(state, inb, sender, raw, true, &net_id, None);
        let mut p2_copies: Vec<(&'static str, Vec<u8>)> = vec![];
        // The store driver's Junk E-mail rule (`JunkEmailRule`): SCL, sender and recipients against the mailbox's lists.
        let (scl, junk_sender, p2) = (junk::scl_of(&copy), junk::sender_of(raw, sender), junk::p2_recipients(raw));
        let threshold = state.config.antispam.scl_junk_threshold;
        let multiple_from = mime::multiple_from_without_sender(raw);
        for &id in &locals {
            // The copy of a recipient the resolver forwarded carries the recipient type of the mailbox it came from.
            let copy = match recipient_p2_type(&cat, id, raw) {
                Some(p2) => {
                    if !p2_copies.iter().any(|(t, _)| *t == p2) {
                        p2_copies.push((p2, stamp(state, inb, sender, raw, true, &net_id, Some(p2))));
                    }
                    p2_copies.iter().find(|(t, _)| *t == p2).map(|(_, c)| c.clone()).unwrap_or_else(|| copy.clone())
                }
                None => copy.clone(),
            };
            if multiple_from {
                failed_accounts.push(id);
                failed.push((state.store.account(id).await.map(|a| a.primary_address).unwrap_or_default(), crate::route::MULTIPLE_FROM.to_owned()));
                continue;
            }
            // The store driver maps the exception to a permanent 5.2.2 (MailboxTransportExceptionMapping).
            if matches!(state.store.check_deliver_quota(id, delivery_kind(&copy)).await, Err(ex_store::Error::QuotaExceeded(_))) {
                let addr = state.store.account(id).await.map(|a| a.primary_address).unwrap_or_default();
                failed_accounts.push(id);
                failed.push((addr, format!("{} {}", crate::route::MAILBOX_FULL.0, crate::route::MAILBOX_FULL.1)));
                continue;
            }
            if !inb.quarantine && junk::load(state, id).await.moves_to_junk(scl, threshold, &junk_sender, &p2) {
                // A message the user will not look at gets no automatic reply either.
                match deliver_junk(state, id, &copy).await {
                    Ok(folder) => crate::track::delivered(state, &ids, raw, sender, id, Some(folder)).await,
                    Err(ex_store::Error::DuplicateDelivery) => {
                        duplicates.push(id);
                        let junk_folder = state.store.folder_by_role(id, FolderRole::JunkEmail).await.ok().map(|f| f.id);
                        crate::track::duplicate(state, &ids, raw, sender, id, junk_folder).await;
                    }
                    Err(e) => return Err(e.into()),
                }
                continue;
            }
            // The Inbox rules of the mailbox. choose the folder and what else happens.
            let account = state.store.account(id).await?;
            let mut plan = crate::inbox_rules::plan(state, &account, sender, &copy, &inb.rule_history).await;
            // A redirect passes the message on as it is; it stays this server's own only if it was before.
            plan.own = !plan.jobs.is_empty() && originates(&snap, inb, raw);
            if let Some(code) = plan.bounce {
                let (smtp, text) = match code {
                    13 => ("552 5.2.3", "Message too large"),
                    _ => ("550 5.7.1", "Delivery not authorized, message refused"),
                };
                failed_accounts.push(id);
                failed.push((account.primary_address.clone(), format!("{smtp} {text}")));
                continue;
            }
            if plan.dropped {
                crate::track::delivered(state, &ids, raw, sender, id, None).await;
                Box::pin(crate::inbox_rules::execute(state, &account, sender, &copy, &plan, &inb.forwarding.agent.chain)).await;
                continue;
            }
            // The conversation's action item (ignore,
            // always move, always categorize) overrides where the message is stored (`ShouldSkipMoveRule`).
            apply_conversation_action(state, id, &mut plan).await;
            // One save: the message is created and new, not also modified (lab).
            let stored = ex_store::events::one_save(async {
                let item = deliver_planned(state, id, &plan).await?;
                match inb.forwarding.item_props.is_empty() {
                    true => Ok(item),
                    false => state.store.set_item_overlay(id, item.id, &inb.forwarding.item_props, &[]).await,
                }
            });
            let item = match stored.await {
                // The mailbox has this message already: the copy is dropped, for the sender a success. No rule action, meeting
                // processing or automatic reply runs again.
                Err(ex_store::Error::DuplicateDelivery) => {
                    duplicates.push(id);
                    crate::track::duplicate(state, &ids, raw, sender, id, Some(plan.folder)).await;
                    continue;
                }
                other => other?,
            };
            crate::track::delivered(state, &ids, raw, sender, id, Some(plan.folder)).await;
            Box::pin(crate::inbox_rules::execute(state, &account, sender, &copy, &plan, &inb.forwarding.agent.chain)).await;
            // Calendar Attendant for meeting messages; Resource Booking Attendant for room and equipment mailboxes
            // (The store driver's MeetingMessageProcessing and the Resource Booking Assistant).
            Box::pin(crate::assist::delivered(state, &snap, id, item, &copy, inb.auth_as.is_some())).await;
            // Never lets a failing auto-reply fail the delivery that already succeeded.
            if let Err(e) = Box::pin(crate::autoreply::maybe_reply(state, id, raw, &copy, &inb.forwarding.agent.chain)).await {
                tracing::warn!(error = %e, account = id, "automatic reply failed");
            }
        }
        // Mail-enabled public folders: the sender's permission was checked when the recipients were resolved.
        if multiple_from {
            // A mail-enabled public folder is delivered to by the same service.
            failed.extend(rcpts.iter().filter(|r| matches!(snap.resolve(&r.addr), Some(ex_directory::Recipient::PublicFolder { .. }))).map(|r| (r.addr.clone(), crate::route::MULTIPLE_FROM.to_owned())));
        } else if let Some(public) = snap.public_account_id() {
            for &folder in &cat.delivery.folders {
                match state.store.deliver_message(public, folder, &copy, Flags::default(), &[], false, DuplicateScope::Folder).await {
                    Err(ex_store::Error::DuplicateDelivery) => duplicate_folders.push(folder),
                    Err(ex_store::Error::QuotaExceeded(kind)) => {
                        let (code, text) = if kind == ex_store::QuotaKind::PublicFolderItemSize {
                            ("5.2.0", "STOREDRV.Deliver.Exception:MessageSubmissionExceededException; Failed to process message due to a permanent exception with message The message exceeds the maximum size of the public folder")
                        } else {
                            ("5.2.2", "mailbox full; STOREDRV.Deliver.Exception:QuotaExceededException.MapiExceptionQuotaExceeded; Failed to process message due to a permanent exception with message The public folder is over its quota")
                        };
                        for r in rcpts {
                            if matches!(snap.resolve(&r.addr), Some(ex_directory::Recipient::PublicFolder { folder_id, .. }) if folder_id == folder) {
                                failed.push((r.addr.clone(), format!("{code} {text}")));
                            }
                        }
                    }
                    other => {
                        other?;
                    }
                }
            }
        }
    }
    // Success reports for the recipients that asked for them (NOTIFY=SUCCESS) and were delivered here.
    // A mailbox forwarded without its own copy is acknowledged without a report (`AckStatus.SuccessNoDsn`,
    // RESOLVER.FWD.Forwarded); its target reports instead, under the ORCPT of the mailbox. A recipient the
    // Redirection Agent replaced is removed without a report (`RecipientExpansionInfo`, no DSN).
    let forwarded_away = |addr: &str| {
        cat.redirects.iter().any(|rd| !rd.deliver_and_forward && rd.original.eq_ignore_ascii_case(addr))
            || redirects.iter().any(|rd| rd.email.eq_ignore_ascii_case(addr))
    };
    let mut wanted: Vec<Rcpt> = rcpts.iter().filter(|r| !forwarded_away(&r.addr) && !cat.moderated.iter().any(|m| m.address.eq_ignore_ascii_case(&r.addr))).cloned().collect();
    for rd in &cat.redirects {
        if !forwarded_away(&rd.target) && let Some(d) = request_for(&req, &rd.target) {
            wanted.push(Rcpt { addr: rd.target.clone(), dsn: d.clone() });
        }
    }
    let (mut delivered, mut expanded) = (vec![], vec![]);
    for r in wanted.iter().filter(|r| r.dsn.notify.wants_success()) {
        if failed.iter().any(|(a, _)| a.eq_ignore_ascii_case(&r.addr)) {
            continue;
        }
        let list = match snap.resolve(&r.addr) {
            Some(ex_directory::Recipient::Mailbox(a)) if !failed_accounts.contains(&a.id) && !duplicates.contains(&a.id) && locals.contains(&a.id) => &mut delivered,
            Some(ex_directory::Recipient::PublicFolder { folder_id, .. }) if !duplicate_folders.contains(&folder_id) => &mut delivered,
            Some(ex_directory::Recipient::Group(_)) => &mut expanded,
            _ => continue,
        };
        // The response the store driver gives a delivered recipient (live capture).
        list.push(DsnRcpt::new(&r.addr, r.dsn.orcpt.clone(), "250 2.1.5 Recipient OK"));
    }
    for (kind, list) in [(Kind::Delivered, delivered), (Kind::Expanded, expanded)] {
        if !list.is_empty() && !sender.is_empty() {
            let report = Report { kind, to: sender, env: &inb.dsn, rcpts: &list, original: raw, remote_mta: Some(&state.config.hostname), expiry: None };
            dsn::send(state, sender_account, &report).await;
        }
    }
    if !failed.is_empty() {
        crate::track::failed(state, &ids, raw, "ROUTING", sender, &failed);
        queue::send_failure_ndr(state, sender, sender_account, &failed, raw, &inb.dsn, &req).await;
    }
    // The copies the Redirection Agent forked: each goes back to the categorizer with the forwarding target (and the
    // mailbox itself with DeliverToMailboxAndForward) as its only recipients.
    for rd in redirects {
        let mut forwarding = inb.forwarding.clone();
        forwarding.loop_addresses.push(rd.email.clone());
        forwarding.auto_forwarded = true;
        forwarding.journal.done = forwarding.journal.original.is_some();
        forwarding.network_message_id = Some(net_id.clone());
        // Lab T7: Exchange's resolver forwards the kept mailbox again on the resubmitted copy and the store driver
        // drops the second copy (DUPLICATEDELIVER); marking the copy handled gives the same single copy here.
        forwarding.state = ex_directory::MessageState {
            history: cat.histories.get(&rd.account).cloned().unwrap_or_default(),
            redirect_handled: inb.forwarding.state.redirect_handled || cat.redirect_handled.contains(&rd.account),
            approved: inb.forwarding.state.approved.clone(),
        };
        let (mut next_sender, mut next_account) = (sender.to_owned(), sender_account);
        if rewrites_sender(state, &forwarding, raw, &rd.target) {
            // The mailbox becomes the envelope sender (not of a report).
            if !sender.is_empty() {
                next_sender = rd.email.clone();
                next_account = Some(rd.account);
            }
            forwarding.resent_from = Some(rd.email.clone());
        }
        let next = Inbound { refused: vec![], forwarding, ..inb.clone() };
        crate::track::related(state, "REDIRECT", &ids, raw, sender, &rd.email, std::slice::from_ref(&rd.target), "");
        if rd.deliver_and_forward {
            crate::track::related(state, "REDIRECT", &ids, raw, sender, &rd.email, std::slice::from_ref(&rd.email), "");
        }
        let mut to = vec![Rcpt::new(&rd.target)];
        if rd.deliver_and_forward {
            to.push(Rcpt::new(&rd.email));
        }
        tracing::info!(mailbox = %rd.email, target = %rd.target, "mailbox forwarded by ForwardingSmtpAddress");
        Box::pin(deliver(state, &next, &next_sender, next_account, &to, raw)).await?;
    }
    Ok(())
}

/// A mailbox whose `ForwardingSmtpAddress` the Redirection Agent applies to this message.
struct AgentRedirect {
    account: i64,
    /// The address the mailbox was reached under (the loop header names it).
    email: String,
    target: String,
    deliver_and_forward: bool,
}

/// The Redirection Agent's choice, after the categorizer, of the mailboxes it forwards: a valid
/// `ForwardingSmtpAddress`, no loop (the mailbox is not in the message's `X-MS-Exchange-Inbox-Rules-Loop` headers,
/// fewer than three of them, none of 1000 characters or more: the inbox rules' own test), and a target that is not a
/// recipient of the message already. A directory address is replaced by the primary address of its owner.
// On-premises the
// agent handles ForwardingSmtpAddress: RedirectionAgentFactory enables it exactly when the resolver's own handling
// (`MessageLoopTrackerConfigurationExternalForwardingAddress`, a datacenter flight) is off (lab capture
// smtp-forwarding-lab.txt: REDIRECT / RESUBMIT by AGENT, "Recipient address expanded by Redirection Agent").
fn redirection_agent(
    snap: &ex_directory::Snapshot,
    cat: &ex_directory::Categorized,
    inb: &Inbound,
    raw: &[u8],
    rcpts: &[Rcpt],
) -> Vec<AgentRedirect> {
    let mut loops = mime::header_values(raw, crate::autoreply::LOOP_HEADER);
    loops.extend(inb.forwarding.loop_addresses.iter().cloned());
    let mut present: Vec<String> = rcpts.iter().map(|r| r.addr.clone()).collect();
    present.extend(cat.emails.values().cloned());
    present.extend(cat.delivery.external.iter().cloned());
    present.extend(cat.unresolved.iter().cloned());
    present.extend(cat.redirects.iter().map(|r| r.target.clone()));
    let mut out = vec![];
    for &id in &cat.delivery.accounts {
        let Some(a) = snap.account(id) else { continue };
        let Some(fsa) = a.forwarding_smtp_address() else { continue };
        // An InvalidProxyAddress is logged and the mailbox gets its mail.
        if !fsa.contains('@') || fsa.len() > 320 {
            tracing::warn!(mailbox = %a.address, "invalid ForwardingSmtpAddress ignored");
            continue;
        }
        let email = cat.emails.get(&id).cloned().unwrap_or_else(|| a.address.clone());
        if ex_rules::eval::is_loop(&loops, &email) {
            continue;
        }
        let target = match snap.resolve(fsa) {
            Some(ex_directory::Recipient::Mailbox(t)) => t.address,
            Some(ex_directory::Recipient::Group(g)) => g.address.unwrap_or_else(|| fsa.to_owned()),
            Some(ex_directory::Recipient::Contact { address, .. }) => address,
            Some(ex_directory::Recipient::PublicFolder { address, .. }) => address,
            None => fsa.to_owned(),
        };
        if present.iter().any(|p| p.eq_ignore_ascii_case(&target)) {
            continue;
        }
        out.push(AgentRedirect { account: id, email, target, deliver_and_forward: a.deliver_to_mailbox_and_forward() });
    }
    out
}

/// Does forwarding to `target` take a `Resent-From` and the mailbox as envelope sender? Only for a target outside
/// the organization, when the purported responsible address (RFC 4407: Resent-Sender, Resent-From, Sender, From) is
/// not one of ours.
fn rewrites_sender(state: &AppState, forwarding: &Forwarding, raw: &[u8], target: &str) -> bool {
    let ours = |a: &str| state.accepted_domains().is_internal(domain_of(a));
    if ours(target) {
        return false;
    }
    let first = |name: &str| mime::header_value(raw, name).and_then(|v| mime::addresses_in(&v).into_iter().next());
    let pra = forwarding
        .resent_from
        .clone()
        .or_else(|| first("Resent-Sender"))
        .or_else(|| first("Resent-From"))
        .or_else(|| first("Sender"))
        .or_else(|| first("From"));
    !pra.is_some_and(|p| p.contains('@') && ours(&p))
}

/// `X-MS-Exchange-Organization-Recipient-P2-Type` of the copy of a mailbox the resolver forwarded to: the type of
/// the recipient the chain started with (To or Cc, by the message's headers).
// TODO(live): a Bcc recipient's type (Bcc or Unknown, which writes nothing); a group member's copy.
fn recipient_p2_type(cat: &ex_directory::Categorized, account: i64, raw: &[u8]) -> Option<&'static str> {
    let history = cat.histories.get(&account)?;
    if !history.iter().any(|h| h.kind != ex_directory::HistoryType::Expanded) {
        return None;
    }
    let first = &history.first()?.address;
    let listed = |h: &str| mime::header_values(raw, h).iter().flat_map(|v| mime::addresses_in(v)).any(|a| a.eq_ignore_ascii_case(first));
    if listed("to") {
        Some("To")
    } else if listed("cc") {
        Some("Cc")
    } else {
        Some("Bcc")
    }
}

#[allow(clippy::too_many_arguments)]
async fn refuse_all(state: &AppState, inb: &Inbound, sender: &str, sender_account: Option<i64>, rcpts: &[Rcpt], raw: &[u8], reason: &str, req: &[(String, RcptDsn)]) {
    let ids = crate::track::current(raw);
    let mut failed: Vec<(String, String)> = rcpts.iter().map(|r| (r.addr.clone(), reason.to_owned())).collect();
    failed.extend(inb.refused.iter().cloned());
    crate::track::failed(state, &ids, raw, "ROUTING", sender, &failed);
    queue::send_failure_ndr(state, sender, sender_account, &failed, raw, &inb.dsn, req).await;
}

/// Whom the delivery restrictions of the recipients judge: the P2 sender (`Sender`, else `From`), looked up by any of its
/// addresses. A journal report is exempt, and so is an authenticated message of the Exchange recipient or of a postmaster
/// address (`ResolverTenantConfiguration.GetPrivilegedSenders`).
async fn restriction_sender(state: &AppState, snap: &ex_directory::Snapshot, inb: &Inbound, authenticated: bool, raw: &[u8]) -> RestrictionSender {
    if inb.forwarding.journal.report {
        return RestrictionSender::Exempt;
    }
    let Some(from) = crate::autoreply::message_sender(raw) else {
        return RestrictionSender::Resolved(None);
    };
    if authenticated {
        let (local, domain) = (from.split('@').next().unwrap_or_default(), domain_of(&from));
        let ours = state.accepted_domains().is_internal(domain);
        let postmaster = local.eq_ignore_ascii_case("postmaster") && state.default_domain().is_some_and(|d| d.eq_ignore_ascii_case(domain));
        let external = match ex_directory::transport::config::load(&state.store).await {
            Ok(c) => c.external_postmaster_address.is_some_and(|a| a.eq_ignore_ascii_case(&from)),
            Err(_) => false,
        };
        if postmaster || external || (ours && local.eq_ignore_ascii_case(crate::dsn::SYSTEM_MAILBOX)) {
            return RestrictionSender::Exempt;
        }
    }
    RestrictionSender::Resolved(snap.recipient_of(&from))
}

const RECIPIENT_TOO_LARGE: &str = "5.2.3 RESOLVER.RST.RecipSizeLimit; message too large for this recipient";

/// Which of the limits on a whole message apply.
struct Checks {
    /// The number of recipients of the envelope.
    recipients: Option<usize>,
    sender: bool,
    receive: bool,
}

/// The limits on a whole message: `"<enhanced> <text>"` of the refusal. The categorizer checks them after the message
/// was accepted, so the sender gets a report, not an SMTP reply.
/// Sizes are rounded up to KB against the limit in KB.
async fn message_limit(state: &AppState, sender: ex_directory::mailboxlimits::MailboxLimits, authenticated: bool, size: usize, checks: Checks) -> Option<&'static str> {
    let c = match ex_directory::transport::config::load(&state.store).await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "transport config unreadable, no organization limits");
            ex_directory::transport::config::TransportConfig { max_recipient_envelope_limit: None, max_receive_size: None, max_send_size: None, ..Default::default() }
        }
    };
    if checks.recipients.is_some_and(|n| sender.recipients.or(c.max_recipient_envelope_limit).is_some_and(|m| n as u64 > u64::from(m))) {
        return Some("5.5.3 RESOLVER.ADR.RecipLimit; too many recipients");
    }
    let over = |max: Option<u64>| max.is_some_and(|max| (size as u64).div_ceil(1024) > max / 1024);
    if checks.sender {
        match sender.max_send.filter(|_| authenticated) {
            Some(own) if over(Some(own)) => return Some("5.2.11 RESOLVER.RST.SendSizeLimit.Sender; message too large for this sender"),
            None if over(c.max_send_size) => return Some("5.2.12 RESOLVER.RST.SendSizeLimit.Org; message too large for this organization"),
            _ => {}
        }
    }
    if checks.receive && over(c.max_receive_size) {
        return Some(RECIPIENT_TOO_LARGE);
    }
    None
}

/// Why [`submit`] refused or failed to send a message. Each variant maps to the SMTP reply the same
/// submission would have received on port 587 ([`SubmitError::code`], [`SubmitError::enhanced`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitError {
    /// The From address does not belong to the account (`550 5.7.60`).
    SendAsDenied,
    /// No recipients in the arguments or the To/Cc/Bcc headers (`554 5.5.1`).
    NoRecipients,
    /// A recipient address is not a valid address (`501 5.1.3`).
    InvalidRecipient(String),
    /// The message has no usable header block or From header (`554 5.6.0`).
    InvalidMessage(String),
    /// Bigger than the maximum message size (`552 5.3.4`).
    MessageTooLarge,
    /// Storage or queue trouble, worth retrying (`451 4.3.0`).
    Temporary(String),
}

impl SubmitError {
    pub fn code(&self) -> u16 {
        match self {
            Self::SendAsDenied => 550,
            Self::NoRecipients | Self::InvalidMessage(_) => 554,
            Self::InvalidRecipient(_) => 501,
            Self::MessageTooLarge => 552,
            Self::Temporary(_) => 451,
        }
    }
    pub fn enhanced(&self) -> &'static str {
        match self {
            Self::SendAsDenied => "5.7.60",
            Self::NoRecipients => "5.5.1",
            Self::InvalidMessage(_) => "5.6.0",
            Self::InvalidRecipient(_) => "5.1.3",
            Self::MessageTooLarge => "5.3.4",
            Self::Temporary(_) => "4.3.0",
        }
    }
    /// Whether retrying the same message could succeed.
    pub fn is_temporary(&self) -> bool {
        matches!(self, Self::Temporary(_))
    }
}

impl std::fmt::Display for SubmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {} ", self.code(), self.enhanced())?;
        match self {
            Self::SendAsDenied => write!(f, "SMTP; Client does not have permissions to send as this sender"),
            Self::NoRecipients => write!(f, "No valid recipients"),
            Self::InvalidRecipient(a) => write!(f, "Invalid address: {a}"),
            Self::InvalidMessage(why) => write!(f, "Invalid message content; {why}"),
            Self::MessageTooLarge => write!(f, "Message size exceeds fixed maximum message size"),
            Self::Temporary(why) => write!(f, "Temporary failure: {why}"),
        }
    }
}

impl std::error::Error for SubmitError {}

impl From<ex_store::Error> for SubmitError {
    fn from(e: ex_store::Error) -> Self {
        Self::Temporary(e.to_string())
    }
}

impl From<std::io::Error> for SubmitError {
    fn from(e: std::io::Error) -> Self {
        Self::Temporary(e.to_string())
    }
}

/// The size a submitted message has in the store, what the limits of a submission from a mailbox are about: attached
/// files are kept as their bytes, not as the base64 of the MIME.
pub fn store_size(raw: &[u8]) -> usize {
    let Some(message) = mail_parser::MessageParser::new().parse(raw) else { return raw.len() };
    let saved: usize = message
        .parts()
        .filter(|p| p.encoding() == mail_parser::Encoding::Base64)
        .map(|p| p.raw_body().len().saturating_sub(p.decoded_len()))
        .fold(0, usize::saturating_add);
    raw.len().saturating_sub(saved)
}

/// Sends a message on behalf of an authenticated account, as if submitted on port 587 (used by
/// ActiveSync SendMail and EWS CreateItem/SendItem).
///
/// The From address must belong to `account`; a missing From, Date or Message-ID header is added. When
/// `recipients` is empty they are taken from the To, Cc and Bcc headers. The Bcc header is stripped before
/// delivery in either case. Returns the message as it should be kept in Sent Items: the same conversion
/// (`outbound::render`, Exchange's ItemToMimeConverter) that produced the delivered message, so From/To carry
/// directory display names and Message-ID, Thread-Index and boundaries are identical, but with the Bcc header
/// (after Cc) kept. Callers save that copy themselves.
pub async fn submit(state: &AppState, account: &Account, raw: &[u8], recipients: &[String]) -> Result<Vec<u8>, SubmitError> {
    submit_with_history(state, account, raw, recipients, Vec::new(), Forwarding::default()).await
}

/// The conversation index of the calendar item a meeting request, response or cancellation is about: the message
/// carries the index its calendar item has (looked up by the iCalendar UID in the sender's Calendar folder).
async fn meeting_conversation_index(state: &AppState, account: i64, raw: &[u8]) -> Option<Vec<u8>> {
    let uid = meeting_uid(raw)?;
    let calendar = state.store.folder_by_role(account, FolderRole::Calendar).await.ok()?;
    let items = state.store.items(account, calendar.id).await.ok()?;
    items.into_iter().find(|i| i.props.get("uid").and_then(|u| u.as_str()) == Some(uid.as_str())).and_then(|i| i.conv_index).filter(|c| ex_store::conversation::is_valid(c))
}

/// The UID of the iCalendar part of a meeting message (METHOD REQUEST, CANCEL or REPLY).
fn meeting_uid(raw: &[u8]) -> Option<String> {
    if !crate::route::is_calendar_message(raw) {
        return None;
    }
    let m = mail_parser::MessageParser::default().parse(raw)?;
    for part in m.parts() {
        let ct = part.content_type()?;
        if !(ct.ctype().eq_ignore_ascii_case("text") && ct.subtype().is_some_and(|s| s.eq_ignore_ascii_case("calendar"))) {
            continue;
        }
        let method = ct.attribute("method").unwrap_or_default().to_ascii_uppercase();
        let Some(body) = part.text().map(|t| t.into_owned()) else { continue };
        let method = if method.is_empty() { body.lines().find_map(|l| l.trim().strip_prefix("METHOD:").map(|v| v.trim().to_ascii_uppercase()))? } else { method };
        if !matches!(method.as_str(), "REQUEST" | "CANCEL" | "REPLY") {
            return None;
        }
        // Unfold, then the first UID property (parameters allowed).
        let unfolded = body.replace("\r\n ", "").replace("\r\n\t", "").replace("\n ", "");
        return unfolded.lines().find_map(|l| {
            let (name, value) = l.split_once(':')?;
            (name.split(';').next()?.eq_ignore_ascii_case("UID")).then(|| value.trim().to_owned())
        });
    }
    None
}

/// [`submit`] for a message a mailbox rule generated: it carries the rule history (PidTagRuleTriggerHistory) to the
/// delivery of its local recipients, whose rules then do not fire on it again, and the message type the categorizer's
/// restrictions see (`forwarding.auto_forwarded` / `auto_reply`).
pub async fn submit_with_history(
    state: &AppState,
    account: &Account,
    raw: &[u8],
    recipients: &[String],
    rule_history: Vec<u8>,
    forwarding: Forwarding,
) -> Result<Vec<u8>, SubmitError> {
    // The submission limit is the mailbox's `MaxSendSize`, else `TransportConfig.MaxSendSize` (10 MB unless
    // changed): `Directory.cs` of the managed store, `DeliveryRestriction.CheckSenderSizeRestriction`.
    let own = crate::route::directory(state).snapshot().await.map_err(|e| SubmitError::Temporary(e.to_string()))?.mailbox_limits(account.id).max_send;
    let max_send = match own {
        Some(n) => Some(n),
        None => ex_directory::transport::config::load(&state.store).await.ok().and_then(|c| c.max_send_size),
    };
    let max_send = max_send.unwrap_or(u64::MAX).min(ex_directory::mailboxlimits::STORE_MAX_MESSAGE_SIZE);
    if store_size(raw) as u64 > max_send {
        return Err(SubmitError::MessageTooLarge);
    }
    let (head_end, _) = mime::header_block(raw);
    if !String::from_utf8_lossy(&raw[..head_end]).lines().next().is_some_and(|l| l.contains(':') && !l.starts_with([' ', '\t'])) {
        return Err(SubmitError::InvalidMessage("no header block".into()));
    }
    // The one From of the message: what the client's From header names; with no From header, its Sender header;
    // else the account. The client's Sender header is not carried: the store writes its own or none.
    // Lab (2026-12-24, EWS CreateItem with MimeContent): a Sender naming another user is dropped;
    // alone, without a From, it is refused (ErrorSendAsDenied); of two From headers the last is taken; of two
    // addresses in one From the first.
    let originator = match crate::outbound::originators(raw) {
        (Some(from), _) => from,
        (None, sender) if mime::header_value(raw, "from").is_none() => sender.unwrap_or_else(|| (Some(account.display_name.clone()), account.primary_address.clone())),
        _ => return Err(SubmitError::InvalidMessage("no valid From address".into())),
    };
    let mut add = String::new();
    if mime::header_value(raw, "date").is_none() {
        add.push_str(&format!("Date: {}\r\n", rfc2822_now()));
    }
    if mime::header_value(raw, "message-id").is_none() {
        // The store names a submitted item `<32 hex digits@domain of the sender>`.
        add.push_str(&format!("Message-ID: <{}@{}>\r\n", uuid::Uuid::new_v4().simple(), domain_of(&account.primary_address)));
    }
    let mut full = crate::outbound::with_originator(&[add.as_bytes(), raw].concat(), &originator);
    let from = originator.1;
    // Who may be the From, as the store decides at submit time: an own address, SendAs (From unchanged) or, failing
    // that, SendOnBehalf (the Sender header names the submitting user).
    let snap = crate::route::directory(state).snapshot().await.map_err(|e| SubmitError::Temporary(e.to_string()))?;
    let mut on_behalf = false;
    let mut represented: Vec<(i64, bool)> = Vec::new();
    match snap.send_permission(account.id, &from) {
        SendPermission::Own => {}
        SendPermission::SendAs => represented.extend(snap.account_for_address(&from).map(|a| (a, false))),
        SendPermission::SendOnBehalf => {
            on_behalf = true;
            represented.extend(snap.account_for_address(&from).map(|a| (a, true)));
        }
        SendPermission::Denied => return Err(SubmitError::SendAsDenied),
    }
    if on_behalf {
        let name = account.display_name.replace(['"', '\\', '\r', '\n'], "");
        let sender_header = format!("Sender: \"{name}\" <{}>\r\n", account.primary_address);
        full.splice(0..0, sender_header.into_bytes());
    }
    let raw = full.as_slice();
    // The envelope sender: the represented mailbox for SendAs, the user for SendOnBehalf.
    let sender = if on_behalf { account.primary_address.clone() } else { from.clone() };
    // A disposition report goes out with the null reverse path: nothing answers it (lab: no Return-Path of a sender).
    let sender = if crate::receipts::is_mdn(raw) { String::new() } else { sender };
    let mut addrs: Vec<String> = recipients.iter().map(|r| r.trim().to_owned()).filter(|r| !r.is_empty()).collect();
    if addrs.is_empty() {
        for h in ["to", "cc", "bcc"] {
            for v in mime::header_values(raw, h) {
                addrs.extend(mime::addresses_in(&v));
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    addrs.retain(|a| seen.insert(a.to_ascii_lowercase()));
    if addrs.is_empty() {
        return Err(SubmitError::NoRecipients);
    }
    let mut rcpts = Vec::new();
    for a in addrs {
        if !crate::session::valid_address(&a) {
            return Err(SubmitError::InvalidRecipient(a));
        }
        rcpts.push(Rcpt::new(&a));
    }
    // What goes out is not the client's MIME but what Exchange's converter makes of it (see `outbound`).
    let representing = if on_behalf { 2 } else if represented.is_empty() { 0 } else { 1 };
    let names = |a: &str| {
        let n = match snap.resolve(a)? {
            ex_directory::Recipient::Mailbox(m) => m.display_name,
            ex_directory::Recipient::Group(g) => g.display_name,
            ex_directory::Recipient::Contact { display_name, .. } => display_name,
            ex_directory::Recipient::PublicFolder { .. } => return None,
        };
        (!n.trim().is_empty()).then_some(n)
    };
    // One conversion: the Sent Items copy keeps Bcc, what is delivered does not (the converted item
    // with `DemoteBcc` for the stored copy, ItemToMimeConverter.WriteMimeHeaders).
    let copy = {
        let conversation_index = meeting_conversation_index(state, account.id, raw).await;
        // The mailbox's culture is the account setting `owa.culture` (exmail's `msExchUserCulture`, set on the OWA language page).
        let languages: Vec<String> = state
            .store
            .get_config(account.id, "owa.culture")
            .await
            .ok()
            .flatten()
            .and_then(|v| v.as_str().map(str::to_owned))
            .into_iter()
            .collect();
        let ctx = crate::outbound::Ctx { display_name: &names, sender_domain: domain_of(&account.primary_address), representing, conversation_index, languages };
        let rendered = crate::outbound::render(raw, &ctx);
        // Nobody else writes results in this server's name, a mailbox client neither (see `Session::finish` for SMTP).
        // With a policy that is not known they are removed, which is the safe side, and the message goes on.
        let remove = state.store.anti_phish_policy().await.map_or(true, |p| p.enabled);
        if remove { crate::email_auth::remove_own_results(rendered, &state.config.hostname) } else { rendered }
    };
    let cleaned = mime::remove_header(&copy, "bcc");
    let rule = forwarding.rule.clone();
    let inb = Inbound {
        helo: state.config.hostname.clone(),
        peer: Some(IpAddr::from([127, 0, 0, 1])),
        local: Some(IpAddr::from([127, 0, 0, 1])),
        tls: None,
        auth_as: Some(account.primary_address.clone()),
        stamps: Inbound::authenticated_stamps(),
        refused: vec![],
        quarantine: false,
        dsn: Envelope::new(dsn::Ret::Default, None, &state.config.hostname),
        arrived: Some(std::time::Instant::now()),
        client_proxied: false,
        store_submit: true,
        submission_hop: true,
        system: false,
        rule_history,
        // The From was checked above and `render` wrote it.
        forwarding: Forwarding { own: true, ..forwarding },
    };
    // Message tracking: a mailbox client submitted the message.
    // The store driver hands the message to the transport over SMTP, which logs its `RECEIVE` under the new mail
    // item's id; the `SUBMIT` row has none.
    // A rule's message has no `SUBMIT`: the delivery service that generated it logs `RECEIVE` (source `MAILBOXRULE`).
    let ids = crate::track::Ids { originating: true, ..crate::track::Ids::next() };
    if let Some(rule) = &rule {
        let rcpts: Vec<String> = rcpts.iter().map(|r| r.addr.clone()).collect();
        crate::track::mailbox_rule(state, &ids, &cleaned, &copy, &sender, &rcpts, rule);
    }
    {
        let mut r = crate::track::base(state, "RECEIVE", "SMTP", &ids, &cleaned);
        r.client_hostname = state.config.hostname.clone();
        r.sender = crate::track::p2_sender(&cleaned);
        r.return_path = sender.clone();
        r.recipients = rcpts.iter().map(|r| r.addr.clone()).collect();
        r.recipient_count = Some(r.recipients.len() as i64);
        r.directionality = "Originating".into();
        crate::track::log(state).record(&r);
        if rule.is_none() {
            let mut e = crate::track::base(state, "SUBMIT", "STOREDRIVER", &ids, &cleaned);
            e.internal_message_id = String::new();
            e.client_hostname = crate::track::short_name(state);
            // `TrackClientSubmission` has no return path.
            e.sender = crate::track::p2_sender(&cleaned);
            // `SetPurportedSender`: the From, when the message was sent on somebody's behalf.
            if !from.eq_ignore_ascii_case(&e.sender) {
                e.custom_data = crate::track::custom_data_member(&format!("S:PurportedSender={from}"));
            }
            e.recipients = rcpts.iter().map(|r| r.addr.clone()).collect();
            e.recipient_count = Some(e.recipients.len() as i64);
            e.directionality = "Originating".into();
            crate::track::log(state).record(&e);
        }
    }
    crate::track::CURRENT
        .scope(ids, deliver(state, &inb, &sender, Some(account.id), &rcpts, &cleaned))
        .await
        .map_err(|e| SubmitError::Temporary(e.to_string()))?;
    // A copy in the Sent Items of a shared mailbox the message was sent as / on behalf of, when that mailbox is
    // set up for it (both default to off) and the message is an ordinary note.
    if !crate::route::is_calendar_message(&full) {
        for (mailbox, on_behalf) in represented {
            let Some(info) = snap.account(mailbox).filter(|a| a.kind == ex_store::AccountKind::Shared) else { continue };
            let attr = if on_behalf { ex_directory::MESSAGE_COPY_FOR_SEND_ON_BEHALF } else { ex_directory::MESSAGE_COPY_FOR_SENT_AS };
            if info.attr(attr) != Some("true") {
                continue;
            }
            let copy = async {
                let folder = state.store.folder_by_role(mailbox, FolderRole::SentItems).await?;
                state.store.append_message(mailbox, folder.id, &copy, Flags::SEEN, &[], None).await
            };
            if let Err(e) = copy.await {
                tracing::warn!(error = %e, mailbox, "copy to the shared mailbox's Sent Items failed");
            }
        }
    }
    Ok(copy)
}
