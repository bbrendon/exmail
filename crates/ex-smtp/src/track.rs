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
    sync::{Arc, Mutex, OnceLock},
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
}

impl Ids {
    pub fn new(internal: u64) -> Ids {
        Ids { internal: internal as i64, network: uuid::Uuid::new_v4().to_string() }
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
        Ids { internal: (a % 9_000_000_000) as i64 + 1_000_000_000, network: uuid::Uuid::from_u128((u128::from(a) << 64) | u128::from(b)).to_string() }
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
    e.message_id = mime::header_value(raw, "message-id").unwrap_or_default();
    e.message_subject = mime::header_value(raw, "subject").unwrap_or_default();
    e.total_bytes = Some(raw.len() as i64);
    e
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

/// `DELIVER` (source `STOREDRIVER`): the message was put into the mailbox of `account_id`.
pub(crate) async fn delivered(state: &AppState, ids: &Ids, raw: &[u8], sender: &str, account_id: i64) {
    let Ok(acc) = state.store.account(account_id).await else { return };
    let mut e = base(state, "DELIVER", "STOREDRIVER", ids, raw);
    e.sender = if sender.is_empty() { p2_sender(raw) } else { sender.to_owned() };
    e.return_path = sender.to_owned();
    e.recipients = vec![acc.primary_address];
    e.recipient_count = Some(1);
    e.directionality = "Incoming".into();
    log(state).record(&e);
}

/// `FAIL`: recipients that could not be delivered (the sender gets a non-delivery report).
pub(crate) fn failed(state: &AppState, ids: &Ids, raw: &[u8], source: &str, sender: &str, failed: &[(String, String)]) {
    let mut e = base(state, "FAIL", source, ids, raw);
    e.sender = if sender.is_empty() { p2_sender(raw) } else { sender.to_owned() };
    e.return_path = sender.to_owned();
    per_recipient(state, &e, failed);
}

/// `BADMAIL` (source `DSN`): a report was due for these recipients but is not generated (the message is itself a
/// report, from the null reverse path, or an NDR), so the failure ends here.
pub(crate) fn badmail(state: &AppState, raw: &[u8], recipients: &[String], reason: &str) {
    let ids = current(raw);
    let mut e = base(state, "BADMAIL", "DSN", &ids, raw);
    e.sender = p2_sender(raw);
    e.recipients = recipients.to_vec();
    e.recipient_count = Some(recipients.len() as i64);
    e.source_context = reason.to_owned();
    log(state).record(&e);
}
