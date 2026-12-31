//! Message tracking: the events the transport records, as Exchange's transport logs them
//! (`Microsoft.Exchange.Transport.Logging.MessageTrackingLog`, `MessageTrackingEvent`, `MessageTrackingSource`).
//!
//! - `RECEIVE` (source `SMTP`): a message was accepted on a receive connector.
//! - `SUBMIT` (source `STOREDRIVER`): a mailbox client (MAPI, EWS, ActiveSync) submitted a message.
//! - `DELIVER` (source `STOREDRIVER`): a message was put into a local mailbox.
//! - `SEND` (source `SMTP`): a recipient was handed to the next hop (a smart host or the recipient's MX).
//! - `FAIL`: a recipient failed permanently (the NDR follows); `DEFER`: a delivery attempt failed and will be retried.
//! - `DSN` (source `DSN`): a delivery status notification was generated.

use crate::mime;
use ex_directory::transport::tracking::{Event, Log};
use ex_http::AppState;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
};

/// The tracking log of the data directory of `state`. One writer per directory, so that rows of concurrent
/// deliveries do not interleave.
pub(crate) fn log(state: &AppState) -> Arc<Log> {
    static LOGS: OnceLock<Mutex<HashMap<PathBuf, Arc<Log>>>> = OnceLock::new();
    let dir = Log::default_dir(&state.config.data_dir);
    LOGS.get_or_init(Mutex::default).lock().unwrap_or_else(|p| p.into_inner()).entry(dir.clone()).or_insert_with(|| Arc::new(Log::new(dir))).clone()
}

/// The ids that tie the events of one message together (`internal-message-id`, `network-message-id`).
#[derive(Debug, Clone, Default)]
pub(crate) struct Ids {
    pub internal: i64,
    pub network: String,
    /// The mail item's `MailDirectionality`: submitted by a signed-in client, a mailbox or the server itself.
    pub originating: bool,
}

/// The next `internal-message-id`: the number of one mail item on this server, never used twice (the queue
/// database's `MsgId`). Seeded from the clock so a restart does not repeat one.
fn next_internal() -> u64 {
    static NEXT: OnceLock<AtomicU64> = OnceLock::new();
    NEXT.get_or_init(|| AtomicU64::new((chrono::Utc::now().timestamp().max(0) as u64) << 16)).fetch_add(1, Ordering::Relaxed)
}

impl Ids {
    /// The ids of a new mail item.
    pub fn next() -> Ids {
        Ids::new(next_internal())
    }

    pub fn new(internal: u64) -> Ids {
        Ids { internal: internal as i64, network: uuid::Uuid::new_v4().to_string(), originating: false }
    }

    /// Ids derived from the message itself, for a message that did not come in through a session.
    pub fn of(raw: &[u8]) -> Ids {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        mime::header_value(raw, "message-id").unwrap_or_default().hash(&mut h);
        raw.len().hash(&mut h);
        let a = h.finish();
        a.hash(&mut h);
        let b = h.finish();
        Ids { internal: (a % 9_000_000_000) as i64 + 1_000_000_000, network: uuid::Uuid::from_u128((u128::from(a) << 64) | u128::from(b)).to_string(), originating: false }
    }
}

tokio::task_local! {
    /// The ids of the message being received or submitted: the events of its delivery share them.
    pub(crate) static CURRENT: Ids;
}

/// The ids of the message being handled (see [`CURRENT`]), or derived from `raw`.
pub(crate) fn current(raw: &[u8]) -> Ids {
    CURRENT.try_with(Clone::clone).unwrap_or_else(|_| Ids::of(raw))
}

/// A row with the fields every event of a message shares.
pub(crate) fn base(state: &AppState, event_id: &str, source: &str, ids: &Ids, raw: &[u8]) -> Event {
    let mut e = Event::new(event_id, source);
    e.server_hostname = state.config.hostname.clone();
    e.internal_message_id = ids.internal.to_string();
    e.network_message_id = ids.network.clone();
    e.directionality = if ids.originating { "Originating" } else { "Incoming" }.into();
    e.message_id = mime::header_value(raw, "message-id").unwrap_or_default();
    e.message_subject = logged_subject(raw);
    e.total_bytes = Some(raw.len() as i64);
    e
}

/// `message-subject`: the decoded subject, at most 255 UTF-16 units of it.
fn logged_subject(raw: &[u8]) -> String {
    let parsed = mail_parser::MessageParser::new().parse_headers(raw);
    let subject = parsed.as_ref().and_then(|m| m.subject()).unwrap_or_default();
    let mut units = 0;
    subject.chars().take_while(|c| {
        units += c.len_utf16();
        units <= 255
    })
    .collect()
}

/// The `sender-address` of a message: the Sender header when there is one, else the From address.
pub(crate) fn p2_sender(raw: &[u8]) -> String {
    ["sender", "from"]
        .iter()
        .find_map(|h| mime::header_value(raw, h).and_then(|v| mime::addresses_in(&v).into_iter().next()))
        .unwrap_or_default()
}

/// Writes one event per recipient (the log has one row for each delivered, failed or deferred recipient).
pub(crate) fn per_recipient(state: &AppState, template: &Event, rcpts: &[(String, String)]) {
    let log = log(state);
    for (addr, status) in rcpts {
        let mut e = template.clone();
        e.recipients = vec![addr.clone()];
        e.recipient_status = if status.is_empty() { Vec::new() } else { vec![status.replace(['\r', '\n'], " ")] };
        e.recipient_count = Some(1);
        log.record(&e);
    }
}

/// `DELIVER` (source `STOREDRIVER`): the message was put into the mailbox of `account_id`, in `folder` (`None`: not
/// stored, a rule deleted it). Before it, the transport's `SEND` to the delivery service of this server.
pub(crate) async fn delivered(state: &AppState, ids: &Ids, raw: &[u8], sender: &str, account_id: i64, folder: Option<i64>) {
    store_driver(state, "DELIVER", ids, raw, sender, account_id, folder).await;
}

/// `DUPLICATEDELIVER`: the mailbox had the message already, so this copy was dropped. Written like [`delivered`].
pub(crate) async fn duplicate(state: &AppState, ids: &Ids, raw: &[u8], sender: &str, account_id: i64, folder: Option<i64>) {
    store_driver(state, "DUPLICATEDELIVER", ids, raw, sender, account_id, folder).await;
}

async fn store_driver(state: &AppState, event: &str, ids: &Ids, raw: &[u8], sender: &str, account_id: i64, folder: Option<i64>) {
    let Ok(acc) = state.store.account(account_id).await else { return };
    let status = match folder {
        Some(f) => match state.store.folder(account_id, f).await {
            Ok(f) => delivery_folder(&f),
            Err(_) => String::new(),
        },
        None => String::new(),
    };
    let from = p2_sender(raw);
    let mut send = base(state, "SEND", "SMTP", ids, raw);
    send.client_hostname = short_name(state);
    send.sender = from.clone();
    send.return_path = sender.to_owned();
    send.recipients = vec![acc.primary_address.clone()];
    send.recipient_status = vec!["250 2.1.5 Recipient OK".into()];
    send.recipient_count = Some(1);
    log(state).record(&send);
    let mut e = base(state, event, "STOREDRIVER", ids, raw);
    e.sender = from;
    e.return_path = sender.to_owned();
    e.recipients = vec![acc.primary_address];
    e.recipient_status = if status.is_empty() { Vec::new() } else { vec![status] };
    e.recipient_count = Some(1);
    log(state).record(&e);
}

fn delivery_folder(f: &ex_store::Folder) -> String {
    use ex_store::FolderRole as R;
    let kind = match f.role.0 {
        Some(R::Inbox) => return String::new(),
        Some(R::Drafts) => "Drafts",
        Some(R::SentItems) => "SentItems",
        Some(R::DeletedItems) => "DeletedItems",
        Some(R::JunkEmail) => "JunkEmail",
        Some(R::Outbox) => "Outbox",
        Some(R::Calendar) => "Calendar",
        Some(R::Contacts) => "Contacts",
        Some(R::Tasks) => "Tasks",
        Some(R::Notes) => "Notes",
        Some(R::Journal) => "Journal",
        _ => return f.display_name.clone(),
    };
    format!("DefaultFolderType:{kind}")
}

/// The host name without its domain, in capitals (`client-hostname` of a submission).
pub(crate) fn short_name(state: &AppState) -> String {
    state.config.hostname.split('.').next().unwrap_or_default().to_uppercase()
}

/// `recipient-status` of a `FAIL` / `DROP` raised inside the transport.
/// The categorizer's refusals are
/// held here by their enhanced code alone; `SmtpResponse` creates them with 550 (`RESOLVER.*`, `STOREDRV.Authentication*`), and the
/// full mailbox is 554 (`MailboxTransportExceptionMapping`).
pub(crate) fn last_error(response: &str) -> String {
    if response.starts_with("[{LED=") {
        return response.to_owned();
    }
    let first = response.split_whitespace().next().unwrap_or_default();
    let reply = match first.split('.').count() {
        3 if first == "5.2.2" => "554 ",
        3 if first.starts_with('5') => "550 ",
        _ => "",
    };
    format!("[{{LED={reply}{}}};{{MSG=}};{{FQDN=}};{{IP=}};{{LRT=}}]", response.replace(['\r', '\n'], " "))
}

/// `FAIL`: recipients that could not be delivered (the sender gets a non-delivery report).
pub(crate) fn failed(state: &AppState, ids: &Ids, raw: &[u8], source: &str, sender: &str, failed: &[(String, String)]) {
    let mut e = base(state, "FAIL", source, ids, raw);
    e.sender = p2_sender(raw);
    e.return_path = sender.to_owned();
    if source == "AGENT" {
        e.source_context = "Transport Rule Agent".into();
    }
    let failed: Vec<(String, String)> = failed.iter().map(|(a, s)| (a.clone(), last_error(s))).collect();
    per_recipient(state, &e, &failed);
}

/// A row about one recipient and a second address (`related-recipient-address`): `EXPAND` (the group, the members),
/// `RESOLVE` (the address used, the primary one), `REDIRECT` (the mailbox, the forwarding target).
#[allow(clippy::too_many_arguments)]
pub(crate) fn related(state: &AppState, event: &str, ids: &Ids, raw: &[u8], sender: &str, related: &str, recipients: &[String], status: &str) {
    let mut e = base(state, event, "ROUTING", ids, raw);
    e.sender = p2_sender(raw);
    e.return_path = sender.to_owned();
    e.related_recipient_address = related.to_owned();
    e.recipients = recipients.to_vec();
    e.recipient_count = Some(recipients.len() as i64);
    if !status.is_empty() {
        e.recipient_status = vec![status.to_owned(); recipients.len()];
    }
    if event == "REDIRECT" {
        e.custom_data = "S:RecipientIsRedirectTarget=true".into();
    }
    log(state).record(&e);
}

/// `RECEIVE` (source `AGENT`): the recipients a transport rule added, one row each, saying which header they were put in
/// (`Bcc`: a sender's delivery report does not show them).
pub(crate) fn recipients_added(state: &AppState, ids: &Ids, raw: &[u8], sender: &str, directionality: &str, added: &[(String, &str)]) {
    let log = log(state);
    for (address, kind) in added {
        let mut e = base(state, "RECEIVE", "AGENT", ids, raw);
        e.client_hostname = std::mem::take(&mut e.server_hostname);
        e.source_context = "Transport Rule Agent".into();
        e.sender = p2_sender(raw);
        e.return_path = sender.to_owned();
        e.recipients = vec![address.clone()];
        e.recipient_count = Some(1);
        e.custom_data = format!("S:RecipientType={kind}");
        e.directionality = directionality.to_owned();
        log.record(&e);
    }
}

/// `RECEIVE` (source `MAILBOXRULE`): the message an inbox rule forwarded, redirected or replied with. It has an id of
/// its own (the delivery service's), the recipient status is the header each recipient is in, and the rule's name is
/// given for a forward or a redirect. `message` still has its Bcc header.
pub(crate) fn mailbox_rule(state: &AppState, ids: &Ids, raw: &[u8], message: &[u8], sender: &str, recipients: &[String], rule: &crate::delivery::InboxRule) {
    let mail_item = Ids { internal: Ids::next().internal, network: ids.network.clone(), originating: true };
    let mut e = base(state, "RECEIVE", "MAILBOXRULE", &mail_item, raw);
    e.source_context = (rule.id as u64).to_string();
    e.server_ip = "127.0.0.1".into();
    e.sender = p2_sender(raw);
    e.return_path = sender.to_owned();
    e.recipients = recipients.to_vec();
    e.recipient_count = Some(recipients.len() as i64);
    e.recipient_status = header_kinds(message, recipients);
    if !rule.original_message_id.is_empty() {
        e.reference = vec![rule.original_message_id.clone()];
    }
    e.directionality = "Originating".into();
    if let Some(name) = &rule.forward_rule {
        e.custom_data = custom_data_member(&format!("S:MailBoxFwrdRule={name}"));
    }
    log(state).record(&e);
}

/// The transport's own `RECEIVE` of a redirected message, which the delivery service hands to it over SMTP.
pub(crate) fn rule_received(state: &AppState, ids: &Ids, raw: &[u8], sender: &str, recipients: &[String]) {
    let mut e = base(state, "RECEIVE", "SMTP", ids, raw);
    e.client_hostname = state.config.hostname.clone();
    e.sender = p2_sender(raw);
    e.return_path = sender.to_owned();
    e.recipients = recipients.to_vec();
    e.recipient_count = Some(recipients.len() as i64);
    e.directionality = "Originating".into();
    log(state).record(&e);
}

/// `recipient-status` of a `RECEIVE` that is not from SMTP: the header each recipient is in (`RecipientP2Type`).
fn header_kinds(message: &[u8], recipients: &[String]) -> Vec<String> {
    let headers: Vec<(&str, Vec<String>)> =
        ["To", "Cc", "Bcc"].into_iter().map(|name| (name, mime::header_values(message, name).iter().flat_map(|v| mime::addresses_in(v)).collect())).collect();
    let kind = |r: &String| headers.iter().find(|(_, list)| list.iter().any(|a| a.eq_ignore_ascii_case(r))).map_or("Unknown", |(name, _)| name).to_owned();
    recipients.iter().map(kind).collect()
}

/// One member of the `custom-data` list: quoted when it holds the list separator or a quote or a line break.
pub(crate) fn custom_data_member(value: &str) -> String {
    if !value.contains([';', '\'', '\r', '\n']) {
        return value.to_owned();
    }
    let body = value.replace('\'', "''").replace('\r', "\\r").replace('\n', "\\n");
    if value.contains([';', '\'']) { format!("'{body}'") } else { body }
}

/// A moderated message held for approval: `INITMESSAGECREATED` and the `DROP` of the original.
#[allow(clippy::too_many_arguments)]
pub(crate) fn moderation_started(state: &AppState, ids: &Ids, raw: &[u8], sender: &str, arbitration: &str, log_id: &str, init_id: &str, recipients: &[String]) {
    let mut e = base(state, "INITMESSAGECREATED", "ROUTING", ids, raw);
    e.sender = p2_sender(raw);
    e.return_path = sender.to_owned();
    e.source_context = arbitration.to_owned();
    e.reference = vec![log_id.to_owned(), init_id.to_owned()];
    e.recipients = recipients.to_vec();
    e.recipient_count = Some(recipients.len() as i64);
    e.server_hostname = String::new();
    log(state).record(&e);
    let mut d = base(state, "DROP", "ROUTING", ids, raw);
    d.client_hostname = std::mem::take(&mut d.server_hostname);
    d.sender = e.sender.clone();
    d.return_path = e.return_path.clone();
    let status = last_error("250 2.1.5 Resolver.MT.StartModeration; recipient is moderated");
    per_recipient(state, &d, &recipients.iter().map(|r| (r.clone(), status.clone())).collect::<Vec<_>>());
}

/// `MODERATORAPPROVE` / `MODERATORREJECT` (source `APPROVAL`): logged under the approval request's id (the first
/// reference of `INITMESSAGECREATED`), with the original's as reference and no mail item behind it. The sender's delivery
/// report does not show it: the lab's reports of approved and rejected messages stay `FailedGeneral` (the `DROP`).
pub(crate) fn moderator_decision(state: &AppState, approved: bool, log_id: &str, original_id: &str, requestor: &str, recipients: &[String]) {
    let mut e = Event::new(if approved { "MODERATORAPPROVE" } else { "MODERATORREJECT" }, "APPROVAL");
    e.message_id = log_id.to_owned();
    e.internal_message_id = "0".into();
    e.reference = vec![original_id.to_owned()];
    e.sender = requestor.to_owned();
    e.recipients = recipients.to_vec();
    e.recipient_count = Some(recipients.len() as i64);
    log(state).record(&e);
}

/// `RECEIVE` (source `APPROVAL`): the approved message is received again as a new mail item; the source context is who
/// approved it, the reference the approval request.
pub(crate) fn approval_release(state: &AppState, ids: &Ids, raw: &[u8], sender: &str, approver: &str, log_id: &str, recipients: &[String]) {
    let mut e = base(state, "RECEIVE", "APPROVAL", ids, raw);
    e.source_context = approver.to_owned();
    e.reference = vec![log_id.to_owned()];
    e.sender = p2_sender(raw);
    e.return_path = sender.to_owned();
    e.recipients = recipients.to_vec();
    e.recipient_count = Some(recipients.len() as i64);
    e.recipient_status = header_kinds(raw, recipients);
    e.directionality = "Originating".into();
    log(state).record(&e);
}

/// `BADMAIL` (source `DSN`): a report was due for these recipients but is not generated (the message is itself a
/// report, from the null reverse path, or an NDR), so the failure ends here. The reason is custom data
/// `BadmailReason`; there is no source context.
pub(crate) fn badmail(state: &AppState, raw: &[u8], recipients: &[String], reason: &str) {
    let ids = current(raw);
    let mut e = base(state, "BADMAIL", "DSN", &ids, raw);
    e.sender = p2_sender(raw);
    e.recipients = recipients.to_vec();
    e.recipient_count = Some(recipients.len() as i64);
    e.custom_data = custom_data_member(&format!("S:BadmailReason={reason}"));
    log(state).record(&e);
}
