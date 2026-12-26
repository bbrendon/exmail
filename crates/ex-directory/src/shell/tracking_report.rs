//! `Search-MessageTrackingReport` and `Get-MessageTrackingReport` (delivery reports), for one server and organization.
//!
//!
//! The report id and every parameter come from the client. Without `BypassDelegateChecking` (which only the admin roles
//! give) the caller must own the tracked mailbox or have full access to it.

use super::{Bound, Cell, Ctx, Error, Obj, Out, lookup};
use crate::snapshot::{Snapshot, Target};
use crate::transport::report::{self, Context, Desc, ReportId, Shown, Status};
use crate::transport::tracking::{Event, Log, Query};
use chrono::{DateTime, Utc};
use base64::Engine;
use unicode_normalization::UnicodeNormalization;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};

const SEARCH_DEFAULT: usize = 50;
const SEARCH_MAX: usize = 4096;
const REPORT_DEFAULT: usize = 1000;
/// Recipient filters and subject tokens a request may carry.
const MAX_FILTERS: usize = 100;

const NOT_AUTHORIZED: &str = "You aren't authorized to perform the search. You need to have permissions to search for the sender of the message or for every recipient specified.";
const BAD_ID: &str = "Cannot bind argument to parameter 'Identity' because it is null.";
const UNKNOWN_USER: &str = "The specified identity parameter is invalid.";
const GONE: &str = "Delivery report information for this message is no longer available.";
const NOT_FOUND: &str = "Delivery report information for this message isn't available.";

const BAD_MESSAGE_ID: &str = "The specified message identity is invalid.";
const TRACKING_ERROR: &str = "Can't track this message because of an error. Please contact your email admin for assistance.";
const BAD_SENDER: &str = "The specified sender is invalid.";
const BAD_CLASS: &str = "Delivery Reports don't support tracking messages of this type.";
const TOO_EARLY: &str = "Delivery report information for this message currently isn't available. Please wait a few minutes and try again.";
const LOGGING_LATENCY_SECS: i64 = 300;
/// The longest `MessageEntryId` read (an item's entry id is 70 bytes).
const MAX_ENTRY_ID_TEXT: usize = 1024;
/// How much of a message is read for its `Sender` header.
const HEADER_PREFIX: usize = 64 * 1024;

const TRACKABLE: &[&str] = &[
    "IPM.Note",
    "IPM.Schedule.Meeting.Canceled",
    "IPM.Schedule.Meeting.Request",
    "IPM.Schedule.Meeting.Resp.Pos",
    "IPM.Schedule.Meeting.Resp.Tent",
    "IPM.Schedule.Meeting.Resp.Neg",
    "IPM.Note.Microsoft.Approval.Reply.Approve",
    "IPM.Note.Microsoft.Approval.Reply.Reject",
    "IPM.Note.SMIME",
    "IPM.Note.MultipartSigned",
    "IPM.Note.SMIME.MultipartSigned",
    "IPM.Note.Secure",
    "IPM.Note.Sign",
    "IPM.TaskRequest",
    "IPM.TaskRequest.Accept",
    "IPM.TaskRequest.Decline",
    "IPM.TaskRequest.Update",
];

/// The mailbox `-Identity` of a search names.
fn searched_mailbox(ctx: &Ctx<'_>, snap: &Snapshot, identity: &str) -> Result<Target, Error> {
    match lookup::find_all(ctx, snap, identity, lookup::Scope::Recipient).as_slice() {
        [] => Err(Error::new(format!("The operation couldn't be performed because '{identity}' couldn't be found."))),
        [one] => Ok(*one),
        _ => Err(Error::new(format!("The operation couldn't be performed because '{identity}' matches multiple entries."))),
    }
}

/// The address of the first mailbox in a header or a stored sender (`Name <a@b>` or `a@b`).
fn address_of(value: &str) -> &str {
    let v = value.trim();
    match v.rfind('<') {
        Some(i) => v[i + 1..].split('>').next().unwrap_or("").trim(),
        None => v,
    }
}

/// The `Sender` header of a message (`PR_SENDER_EMAIL_ADDRESS`; without one the sender is the author).
fn sender_header(mime: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(mime);
    let mut found: Option<String> = None;
    for line in text.lines() {
        if line.is_empty() {
            break;
        }
        match &mut found {
            Some(v) if line.starts_with([' ', '\t']) => v.push_str(line),
            Some(_) => break,
            None => {
                if line.get(..7).is_some_and(|h| h.eq_ignore_ascii_case("sender:")) {
                    found = Some(line[7..].to_owned());
                }
            }
        }
    }
    found.map(|v| address_of(&v).to_owned()).filter(|a| !a.is_empty())
}

/// What the searched message itself says, for the result and for a search that finds nothing.
struct Item {
    submitted: Option<DateTime<Utc>>,
    subject: String,
}

/// The jump-off from a message in Outlook. The entry id is
/// of an item of the searched mailbox; its Message-Id and sender become the search's.
///
/// Not like Exchange, which opens the mailbox before it checks access: the caller must be allowed to search the mailbox
/// before anything of it is read.
async fn jump_off(ctx: &Ctx<'_>, s: &mut Search, entry: &str) -> Result<Item, Error> {
    let snap = ctx.snapshot().await?;
    let Target::Account(account) = searched_mailbox(ctx, &snap, &s.identity)? else {
        return Err(Error::new("Delivery reports aren't supported for this sender."));
    };
    let user = Tracked::of(&snap, account).ok_or_else(|| Error::new(TRACKING_ERROR))?;
    if !s.bypass && !may_search(ctx, &snap, account) {
        return Err(Error::new(NOT_AUTHORIZED));
    }
    let bad = || Error::new(BAD_MESSAGE_ID);
    if entry.len() > MAX_ENTRY_ID_TEXT {
        return Err(bad());
    }
    // `Convert.FromBase64String` skips white space.
    let text: String = entry.chars().filter(|c| !matches!(c, ' ' | '\t' | '\r' | '\n')).collect();
    let bytes = base64::engine::general_purpose::STANDARD.decode(text).map_err(|_| bad())?;
    // A folder's entry id (46 bytes) or a message's (70 bytes). A
    // folder is not a message, and an id of another mailbox opens nothing here.
    let kind = bytes.get(20..22).map(|k| u16::from_le_bytes([k[0], k[1]]));
    match (bytes.len(), kind) {
        (70, Some(ex_rules::ids::ENTRYID_TYPE_PRIVATE_MESSAGE)) => {}
        (46, Some(ex_rules::ids::ENTRYID_TYPE_PRIVATE_FOLDER)) => return Err(Error::new(TRACKING_ERROR)),
        _ => return Err(bad()),
    }
    let gone = || Error::new(TRACKING_ERROR);
    let address = ctx.store.account(account).await?.primary_address;
    let identity = ex_rules::ids::MailboxIdentity::new(account, &address, "", &ctx.env.hostname);
    let any = ex_rules::ids::StoreId::new(ex_rules::ids::LOCAL_REPLID, 1);
    let own = identity.message_entry_id(any, any);
    if bytes[..22] != own[..22] || bytes[46..62] != own[46..62] {
        return Err(gone());
    }
    let globcnt = bytes[62..68].iter().fold(0u64, |a, b| (a << 8) | u64::from(*b));
    let mid = ex_rules::ids::StoreId::new(ex_rules::ids::LOCAL_REPLID, globcnt);
    let row = match ex_rules::ids::item_from_mid(mid) {
        Some(row) => row,
        None => {
            let key = ex_rules::ids::client_source_key(&identity.repl_guid, mid).ok_or_else(gone)?;
            ctx.store.item_by_source_key(account, &key).await?.ok_or_else(gone)?
        }
    };
    let item = ctx.store.item(account, row).await.map_err(|_| gone())?;
    if let Some(id) = &item.message_id {
        s.message_id = Some(id.clone());
    }
    let header = match &item.blob {
        Some(_) => sender_header(&ctx.store.item_content_prefix(&item, HEADER_PREFIX).await?),
        None => None,
    };
    let sender = header.unwrap_or_else(|| address_of(&item.from_addr).to_owned());
    if sender.is_empty() {
        return Err(Error::new(BAD_SENDER));
    }
    if !TRACKABLE.contains(&item.item_class.as_str()) {
        return Err(Error::new(BAD_CLASS));
    }
    let sender = smtp(&sender).ok_or_else(|| Error::new(BAD_SENDER))?;
    if !user.owns(sender) {
        s.sender = Some(sender.to_owned());
    }
    Ok(Item { submitted: item.sent_at, subject: item.subject })
}

fn nothing_found(submitted: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Error {
    Error::new(match submitted {
        Some(t) if t - now > chrono::TimeDelta::days(14) => GONE,
        Some(t) if now - t < chrono::TimeDelta::seconds(LOGGING_LATENCY_SECS) => TOO_EARLY,
        _ => NOT_FOUND,
    })
}

fn log(ctx: &Ctx<'_>) -> Log {
    Log::new(Log::default_dir(&ctx.env.data_dir))
}

/// The mailbox a tracked user is, with the SMTP addresses it is known by.
struct Tracked {
    account: i64,
    address: String,
    name: String,
    addresses: HashSet<String>,
}

impl Tracked {
    fn of(snap: &Snapshot, id: i64) -> Option<Tracked> {
        let f = snap.facts(Target::Account(id))?;
        let address = f.primary.clone()?;
        // The address of a user without a name.
        let name = if f.display_name.is_empty() { address.clone() } else { f.display_name };
        Some(Tracked { account: id, name, addresses: f.addresses.iter().map(|a| a.to_ascii_lowercase()).collect(), address })
    }

    fn by_guid(snap: &Snapshot, guid: uuid::Uuid) -> Option<Tracked> {
        snap.accounts()
            .filter(|a| a.kind != ex_store::AccountKind::Public)
            .find(|a| ex_core::ids::mailbox_guid(&a.address) == guid)
            .and_then(|a| Tracked::of(snap, a.id))
    }

    fn owns(&self, address: &str) -> bool {
        self.addresses.contains(&address.to_ascii_lowercase())
    }
}

/// The SMTP proxies of the recipient an address names, or the address alone.
fn proxies(snap: &Snapshot, address: &str) -> HashSet<String> {
    let mut out: HashSet<String> = [address.to_ascii_lowercase()].into();
    let target = match snap.resolve(address) {
        Some(crate::Recipient::Mailbox(a)) => Some(Target::Account(a.id)),
        Some(crate::Recipient::Group(g)) => Some(Target::Group(g.id)),
        Some(crate::Recipient::Contact { id, .. }) => Some(Target::Contact(id)),
        _ => None,
    };
    if let Some(f) = target.and_then(|t| snap.facts(t)) {
        out.extend(f.addresses.iter().map(|a| a.to_ascii_lowercase()));
    }
    out
}

/// `Utils.AccessCheck`: the caller is the mailbox or has full access to it. The local operator has no caller.
fn may_search(ctx: &Ctx<'_>, snap: &Snapshot, mailbox: i64) -> bool {
    ctx.caller.is_none_or(|c| snap.can_open(c.account, mailbox))
}

fn smtp(address: &str) -> Option<&str> {
    let a = address.trim();
    let (local, domain) = a.rsplit_once('@')?;
    (!local.is_empty() && !domain.is_empty() && a.len() <= 320 && !a.contains(char::is_whitespace)).then_some(a)
}

fn names(snap: &Snapshot) -> impl Fn(&str) -> Option<(String, String)> + '_ {
    |address: &str| {
        let (a, name) = match snap.resolve(address)? {
            crate::Recipient::Mailbox(a) => (a.address, a.display_name),
            crate::Recipient::Group(g) => (g.address.unwrap_or_else(|| address.to_owned()), g.display_name),
            crate::Recipient::Contact { address, display_name, .. } => (address, display_name),
            crate::Recipient::PublicFolder { .. } => return None,
        };
        (!name.trim().is_empty()).then_some((a, name))
    }
}

fn bare_id(m: &str) -> &str {
    m.trim().trim_start_matches('<').trim_end_matches('>')
}

/// Words and "quoted phrases"; a quote also ends the
/// word before it.
fn subject_tokens(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut current = String::new();
    let mut quoted = false;
    for c in s.chars().take(1000) {
        let ends = if c == '"' {
            quoted = !quoted;
            true
        } else {
            c.is_whitespace() && !quoted
        };
        if !ends {
            current.push(c);
        } else if !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Case and width folded (`CompareOptions.IgnoreCase | IgnoreWidth`): the full-width and half-width forms read as the
/// ordinary characters.
fn folded(s: &str) -> String {
    let wide = |c: char| matches!(c, '\u{3000}' | '\u{ff00}'..='\u{ffef}');
    s.chars().flat_map(|c| if wide(c) { std::iter::once(c).nfkc().collect::<Vec<_>>() } else { vec![c] }).nfc().collect::<String>().to_lowercase()
}

/// Every token is in the subject, whose quotes do not count.
fn subject_matches(subject: &str, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let subject = folded(&subject.replace('"', ""));
    !subject.is_empty() && tokens.iter().all(|t| subject.contains(t.as_str()))
}

/// The copies (`network-message-id`) of a message that are the caller's own: those `addresses` submitted (`is_sender`),
/// or those that name one of them as a recipient. Empty when there is none.
///
/// Not like a Message-Id is whatever the submitter wrote, so one id can stand for several messages, and
/// `LogDataAnalyzer.GetStartingMailItemEntries` starts from the first submission of the id whoever made it. A user who
/// reused another message's id would read that message's subject, recipients and events. Here a report is built only of
/// the caller's own copies (`network-message-id`).
fn own_copies(events: &[Event], addresses: &HashSet<String>, is_sender: bool) -> HashSet<String> {
    let mine = |a: &str| addresses.contains(&a.to_ascii_lowercase());
    let own = events.iter().filter(|e| if is_sender { e.event_id == "SUBMIT" && mine(&e.sender) } else { e.recipients.iter().any(|r| mine(r)) });
    own.map(|e| e.network_message_id.clone()).collect()
}

const QUERY_BUDGET: usize = 1_000_000;
const ALL_BUDGET: usize = 2_000_000;
static BUDGET_IN_USE: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, PartialEq)]
enum Over {
    Query,
    All,
}

/// What one query holds of the budget, returned when it is dropped.
#[derive(Default)]
struct Budget(usize);

impl Budget {
    fn charge(&mut self, e: &Event) -> Result<(), Over> {
        let n = e.recipients.len().max(1);
        if self.0 + n >= QUERY_BUDGET {
            return Err(Over::Query);
        }
        self.0 += n;
        if BUDGET_IN_USE.fetch_add(n, Ordering::Relaxed) + n > ALL_BUDGET {
            return Err(Over::All);
        }
        Ok(())
    }
}

impl Drop for Budget {
    fn drop(&mut self) {
        BUDGET_IN_USE.fetch_sub(self.0, Ordering::Relaxed);
    }
}

/// A report that cannot be read whole is an
/// error, never a shorter report.
fn over(o: Over, search: bool) -> Error {
    Error::new(match o {
        Over::Query if search => "Some messages can't be tracked because they were sent to too many recipients.",
        Over::Query => "This message can't be tracked because it  was sent to too many recipients.",
        Over::All => "Can't track this message right now because a high volume of delivery reports are currently being processed. Please try again in a few minutes.",
    })
}

/// Hands the rows `query` and `wanted` select to `each`, charging them to `budget`.
fn read(log: &Log, query: &Query, budget: &mut Budget, wanted: impl Fn(&Event) -> bool, mut each: impl FnMut(Event)) -> Result<(), Over> {
    let mut result = Ok(());
    log.scan(query, |e| {
        if !wanted(&e) {
            return true;
        }
        result = budget.charge(&e);
        if result.is_err() {
            return false;
        }
        each(e);
        true
    });
    result
}

/// The log is read on a thread of its own: it can be large.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, Error> {
    tokio::task::spawn_blocking(f).await.map_err(|_| Error::new(GONE))
}

/// One message a search found.
#[derive(Debug, Clone)]
pub struct Found {
    pub id: String,
    pub submitted: DateTime<Utc>,
    pub subject: String,
    pub from: String,
    pub from_name: String,
    pub recipients: Vec<String>,
    pub recipient_names: Vec<String>,
}

/// The parameters of a search.
#[derive(Debug, Default)]
pub struct Search {
    pub identity: String,
    pub sender: Option<String>,
    pub recipients: Vec<String>,
    pub subject: Option<String>,
    pub message_id: Option<String>,
    pub result_size: Option<usize>,
    pub bypass: bool,
    pub do_not_resolve: bool,
}

pub(crate) async fn search(ctx: &Ctx<'_>, s: &Search) -> Result<Vec<Found>, Error> {
    let snap = ctx.snapshot().await?;
    let target = searched_mailbox(ctx, &snap, &s.identity)?;
    // The sender and recipients must be SMTP addresses.
    let sender = s.sender.as_deref().map(|a| smtp(a).map(str::to_owned).ok_or_else(|| Error::new(BAD_SENDER))).transpose()?;
    if s.recipients.len() > MAX_FILTERS {
        return Err(Error::new(NOT_AUTHORIZED));
    }
    if sender.as_deref().is_some_and(|a| matches!(snap.resolve(a), Some(crate::Recipient::Group(_) | crate::Recipient::PublicFolder { .. }))) {
        return Err(Error::new("Delivery reports aren't supported for this sender."));
    }
    for r in &s.recipients {
        smtp(r).ok_or_else(|| Error::new(format!("The recipient '{r}' is invalid.")))?;
    }
    let Target::Account(account) = target else {
        return Err(Error::new("Delivery reports aren't supported for this sender."));
    };
    let user = Tracked::of(&snap, account).ok_or_else(|| Error::new("The primary SMTP address, external e-mail address, or proxy address for the mailbox being searched isn't specified or is corrupted."))?;
    if !s.bypass && !may_search(ctx, &snap, account) {
        return Err(Error::new(NOT_AUTHORIZED));
    }
    let log = log(ctx);
    let message_id = s.message_id.as_deref().map(bare_id).filter(|m| !m.is_empty());
    let as_recipient = sender.is_some();
    // The messages: every submission by the sender; for an external sender, what the server received from them.
    let sender_set = match &sender {
        Some(a) => proxies(&snap, a),
        None => user.addresses.clone(),
    };
    let internal_sender = sender.as_deref().is_none_or(|a| matches!(snap.resolve(a), Some(crate::Recipient::Mailbox(_))));
    let (from, mine, wanted_id) = (sender_set.clone(), user.addresses.clone(), message_id.map(str::to_owned));
    let (latest, mut budget) = blocking(move || {
        let mut budget = Budget::default();
        let mut latest: HashMap<String, Event> = HashMap::new();
        let root = |e: &Event| {
            let kind = if internal_sender {
                e.event_id == "SUBMIT" && e.source == "STOREDRIVER"
            } else {
                as_recipient && matches!(e.event_id.as_str(), "RECEIVE" | "FAIL") && e.source == "SMTP" && e.recipients.iter().any(|r| mine.contains(&r.to_ascii_lowercase()))
            };
            // (The log writes the id in angle brackets, so the query's own comparison is not used.)
            kind && from.contains(&e.sender.to_ascii_lowercase()) && wanted_id.as_deref().is_none_or(|m| bare_id(&e.message_id).eq_ignore_ascii_case(m))
        };
        read(&log, &Query::default(), &mut budget, root, |e| {
            if latest.get(&e.message_id).is_none_or(|old| old.timestamp <= e.timestamp) {
                latest.insert(e.message_id.clone(), e);
            }
        })
        .map(|()| (latest, budget))
    })
    .await?
    .map_err(|o| over(o, true))?;
    let mut roots: Vec<Event> = latest.into_values().collect();
    roots.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then_with(|| a.message_id.cmp(&b.message_id)));
    let tokens: Vec<String> = s.subject.as_deref().map(|v| subject_tokens(v).iter().map(|t| folded(t)).collect()).unwrap_or_default();
    let filters: Vec<HashSet<String>> = s.recipients.iter().map(|r| proxies(&snap, r)).collect();
    let resolve = names(&snap);
    let server = ctx.env.hostname.clone();
    let limit = s.result_size.unwrap_or(SEARCH_DEFAULT).min(SEARCH_MAX);
    roots.retain(|root| {
        subject_matches(&root.message_subject, &tokens) && (filters.is_empty() || root.recipients.iter().any(|r| filters.iter().any(|f| f.contains(&r.to_ascii_lowercase()))))
    });
    if !as_recipient {
        roots.truncate(limit);
    }
    // The other rows of the candidates, read once and indexed by Message-Id.
    let mut of_message: HashMap<String, Vec<Event>> = HashMap::new();
    // (What was read stays charged until the answer is built.)
    let mut _held = None;
    if as_recipient && !roots.is_empty() {
        let ids: HashSet<String> = roots.iter().map(|r| r.message_id.clone()).collect();
        let log = self::log(ctx);
        let (read_events, held) = blocking(move || {
            let mut found: HashMap<String, Vec<Event>> = HashMap::new();
            read(&log, &Query::default(), &mut budget, |e| ids.contains(&e.message_id), |e| found.entry(e.message_id.clone()).or_default().push(e)).map(|()| (found, budget))
        })
        .await?
        .map_err(|o| over(o, true))?;
        of_message = read_events;
        _held = Some(held);
    }
    let mut out = vec![];
    for root in roots {
        if out.len() >= limit {
            break;
        }
        let internal = if internal_sender { 0 } else { root.internal_message_id.parse().unwrap_or(0) };
        let recipients = if as_recipient {
            // Only messages that reached the mailbox (also through a group).
            let mut events = of_message.remove(&root.message_id).unwrap_or_default();
            events.sort_by_key(|e| e.timestamp);
            let own = if internal_sender { own_copies(&events, &sender_set, true) } else { own_copies(&events, &user.addresses, false) };
            events.retain(|e| own.contains(&e.network_message_id));
            let context = Context { server: &server, resolve: &resolve };
            let reached = report::report(&context, events, internal, None).is_some_and(|r| r.events.iter().any(|e| user.owns(&e.recipient)));
            if !reached {
                continue;
            }
            vec![user.address.clone()]
        } else {
            root.recipients.clone()
        };
        let name = |a: &str| resolve(a).map_or_else(|| a.to_owned(), |(_, n)| n);
        let id = ReportId {
            message_id: root.message_id.clone(),
            server: server.clone(),
            internal_id: internal,
            user: ex_core::ids::mailbox_guid(&user.address),
            is_sender: !as_recipient,
            domain: ctx.env.default_domain().to_owned(),
        };
        out.push(Found {
            id: id.format(),
            submitted: root.timestamp,
            subject: root.message_subject.clone(),
            from: root.sender.clone(),
            from_name: name(&root.sender),
            recipient_names: if as_recipient { vec![user.name.clone()] } else { recipients.iter().map(|a| name(a)).collect() },
            recipients,
        });
    }
    Ok(out)
}

/// The parameters of a report.
#[derive(Debug, Default)]
pub struct Get {
    pub identity: String,
    pub path_filter: Option<String>,
    pub recipients: Vec<String>,
    pub result_size: Option<usize>,
    pub verbose: bool,
    pub path: bool,
    pub status: Option<Status>,
    pub bypass: bool,
    pub do_not_resolve: bool,
}

/// A delivery report as the caller sees it.
#[derive(Debug, Clone)]
pub struct DeliveryReport {
    pub id: String,
    pub submitted: DateTime<Utc>,
    pub subject: String,
    pub from: String,
    pub from_name: String,
    pub recipients: Vec<String>,
    pub recipient_names: Vec<String>,
    pub delivered: usize,
    pub pending: usize,
    pub unsuccessful: usize,
    pub transferred: usize,
    pub events: Vec<Shown>,
    /// The list was cut at `ResultSize` (path report).
    pub truncated: bool,
}

/// `Ok(None)`: a sender's report whose events the filters leave nothing of (Exchange writes no object and no error).
pub(crate) async fn get(ctx: &Ctx<'_>, g: &Get) -> Result<Option<DeliveryReport>, Error> {
    let id = ReportId::parse(&g.identity).ok_or_else(|| Error::new(BAD_ID).with_param("Identity"))?;
    let snap = ctx.snapshot().await?;
    let user = Tracked::by_guid(&snap, id.user).ok_or_else(|| Error::new(UNKNOWN_USER))?;
    let path_of = g.path_filter.as_deref().map(|a| smtp(a).map(str::to_owned).ok_or_else(|| Error::new("The recipient '' is invalid."))).transpose()?;
    let path_of = match (g.path, path_of) {
        (true, None) => {
            return Err(Error::new("A single recipient address must be specified using the RecipientFilter parameter in order for the RecipientPath template to be used by the sender."));
        }
        (true, Some(a)) => {
            if !id.is_sender && !user.owns(&a) {
                return Err(Error::new(format!("Only user '{}' is authorized to be a recipient for the RecipientPath parameter.", user.address)));
            }
            Some(a)
        }
        (false, _) => None,
    };
    if g.status.is_some() && g.path {
        return Err(Error::new("You can specify a status filter using the Status parameter only if you also set the ReportTemplate parameter to the value 'Summary'."));
    }
    if !g.bypass && !may_search(ctx, &snap, user.account) {
        return Err(Error::new(NOT_AUTHORIZED));
    }
    if g.recipients.len() > MAX_FILTERS {
        return Err(Error::new(NOT_AUTHORIZED));
    }
    let log = log(ctx);
    let query = Query { message_id: Some(id.message_id.clone()), ..Query::default() };
    let (mut events, _budget) = blocking(move || {
        let mut budget = Budget::default();
        let mut events = Vec::new();
        read(&log, &query, &mut budget, |_| true, |e| events.push(e)).map(|()| (events, budget))
    })
    .await?
    .map_err(|o| over(o, false))?;
    events.sort_by_key(|e| e.timestamp);
    // A sender's report is only of a message the mailbox sent (see `own_events`). An administrator's search of a mailbox
    // that has no copy of the message sees all of it.
    if id.is_sender && !g.bypass && !events.iter().any(|e| e.event_id == "SUBMIT" && user.owns(&e.sender)) {
        return Err(Error::new(GONE));
    }
    let own = own_copies(&events, &user.addresses, id.is_sender);
    if !own.is_empty() {
        events.retain(|e| own.contains(&e.network_message_id));
    } else if !g.bypass && !events.is_empty() {
        return Err(Error::new(if id.is_sender { GONE } else { NOT_FOUND }));
    }
    let resolve = names(&snap);
    let server = ctx.env.hostname.clone();
    let context = Context { server: &server, resolve: &resolve };
    let built = report::report(&context, events, id.internal_id, path_of.as_deref()).ok_or_else(|| Error::new(GONE))?;
    let now = Utc::now();
    let events_built = built.events.len();
    let listed = report::shown(built.events, !g.path, g.verbose, id.is_sender, now);
    if listed.is_empty() {
        return Err(Error::new(NOT_FOUND));
    }

    let filters: Vec<HashSet<String>> = g.recipients.iter().map(|r| proxies(&snap, r)).collect();
    let limit = g.result_size.unwrap_or(REPORT_DEFAULT);
    let mut counts = [0usize; 4];
    let mut kept: Vec<Shown> = vec![];
    let (mut any, mut truncated, mut full) = (false, false, false);
    for mut s in listed {
        let e = &mut s.event;
        if !g.path {
            if !id.is_sender && !user.owns(&e.recipient) {
                continue;
            }
            if id.is_sender && !g.recipients.is_empty() {
                let lower = e.recipient.to_ascii_lowercase();
                if !g.recipients.iter().any(|r| lower.contains(&r.to_ascii_lowercase())) && !filters.iter().any(|f| f.contains(&lower)) {
                    continue;
                }
            }
            if g.status.is_some_and(|st| st != e.status) {
                continue;
            }
            counts[match e.status {
                Status::Delivered | Status::Read => 0,
                Status::Pending => 1,
                Status::Unsuccessful => 2,
                Status::Transferred => 3,
            }] += 1;
        } else if id.is_sender {
            if matches!(e.desc, Desc::MovedToFolderByInboxRule | Desc::ForwardedToDelegateAndDeleted) && !g.bypass {
                continue;
            }
        } else if e.bcc {
            if e.desc == Desc::Expanded && !g.bypass {
                continue;
            }
            if !e.recipient.eq_ignore_ascii_case(&user.address) {
                if matches!(e.desc, Desc::PendingModeration | Desc::ApprovedModeration | Desc::FailedModeration) && !g.bypass {
                    continue;
                }
                e.recipient = user.address.clone();
                e.display_name = user.name.clone();
            }
        }
        if full {
            continue;
        }
        if any && kept.len() >= limit {
            full = true;
            truncated = g.path;
            continue;
        }
        any = true;
        if limit != 0 {
            kept.push(s);
        }
        if !id.is_sender && !g.path {
            full = true;
        }
    }
    if !any {
        // A recipient who has no events of their own in the message learns nothing about it.
        return if id.is_sender { Ok(None) } else { Err(Error::new(NOT_FOUND)) };
    }

    // The events' names unless the report has too many events; the report's own
    // names (`FillDisplayNames`) in the summary report only, whatever `DoNotResolve` says.
    let name = |a: &str| resolve(a).map_or_else(|| a.to_owned(), |(_, n)| n);
    let lookups = !g.do_not_resolve && events_built <= report::MAX_NAME_LOOKUPS;
    for s in &mut kept {
        s.event.display_name = if lookups { name(&s.event.recipient) } else { s.event.recipient.clone() };
    }
    let recipients = if id.is_sender { built.recipients } else { vec![user.address.clone()] };
    let recipient_names = match (id.is_sender, g.path) {
        (false, _) => vec![user.name.clone()],
        (true, false) => recipients.iter().map(|a| name(a)).collect(),
        (true, true) => Vec::new(),
    };
    Ok(Some(DeliveryReport {
        id: id.format(),
        submitted: built.submitted,
        subject: built.subject,
        from_name: if g.path { String::new() } else { name(&built.from) },
        from: built.from,
        recipients,
        recipient_names,
        delivered: counts[0],
        pending: counts[1],
        unsuccessful: counts[2],
        transferred: counts[3],
        events: kept,
        truncated,
    }))
}

fn date(t: DateTime<Utc>) -> Cell {
    Cell::text(t.with_timezone(&chrono::Local).format("%-m/%-d/%Y %-I:%M:%S %p").to_string())
}

/// `RecipientTrackingEvent.ToString`.
fn event_line(s: &Shown) -> String {
    let e = &s.event;
    let mut out = format!("{},{},{},{}", e.recipient, e.desc.name(), e.server, format_args!("{}0Z", e.date.format("%Y-%m-%dT%H:%M:%S%.6f")));
    if !e.data.is_empty() {
        out.push_str(",Data=");
        out.push_str(&e.data.join(";"));
    }
    out
}

fn result_size(b: &Bound) -> Option<usize> {
    match b.int("ResultSize") {
        Some(n) if n >= 0 => Some(n as usize),
        Some(_) => Some(usize::MAX),
        None => None,
    }
}

pub(crate) async fn search_cmdlet(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let own = |k: &str| b.str(k).map(str::to_owned);
    let mut wanted = Search {
        identity: own("Identity").unwrap_or_default(),
        sender: own("Sender"),
        recipients: b.list("Recipients"),
        subject: own("Subject"),
        message_id: own("MessageId"),
        result_size: result_size(&b),
        bypass: b.switch("BypassDelegateChecking"),
        do_not_resolve: b.switch("DoNotResolve"),
    };
    let item = match b.str("MessageEntryId").filter(|e| !e.is_empty()) {
        Some(entry) => Some(jump_off(ctx, &mut wanted, entry).await?),
        None => None,
    };
    let mut found = search(ctx, &wanted).await?;
    if let Some(item) = item {
        if found.is_empty() {
            return Err(nothing_found(item.submitted, Utc::now()));
        }
        // The one message a recipient jumped off from has the item's subject and time.
        if wanted.sender.is_some() && found.len() == 1 {
            found[0].subject = item.subject;
            found[0].submitted = item.submitted.unwrap_or_default();
        }
    }
    hand_over(|| Typed::Search(found.clone()));
    let objs = found
        .into_iter()
        .map(|f| {
            Obj::new()
                .with("MessageTrackingReportId", Cell::text(f.id))
                .with("SubmittedDateTime", date(f.submitted))
                .with("Subject", Cell::text(f.subject))
                .with("FromAddress", Cell::text(f.from))
                .with("FromDisplayName", Cell::text(f.from_name))
                .with("RecipientAddresses", Cell::multi(f.recipients))
                .with("RecipientDisplayNames", Cell::multi(f.recipient_names))
        })
        .collect();
    Ok(Out::table(objs, &["SubmittedDateTime", "Subject", "FromAddress", "RecipientAddresses"]))
}

pub(crate) async fn get_cmdlet(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let own = |k: &str| b.str(k).map(str::to_owned);
    let status = own("Status").and_then(|s| {
        match s.to_ascii_lowercase().as_str() {
            "delivered" => Some(Status::Delivered),
            "read" => Some(Status::Read),
            "pending" => Some(Status::Pending),
            "transferred" => Some(Status::Transferred),
            "unsuccessful" => Some(Status::Unsuccessful),
            _ => None,
        }
    });
    let is = |k: &str, v: &str| b.str(k).is_some_and(|x| x.eq_ignore_ascii_case(v));
    let found = get(
        ctx,
        &Get {
            identity: own("Identity").unwrap_or_default(),
            path_filter: own("RecipientPathFilter"),
            recipients: b.list("Recipients"),
            result_size: result_size(&b),
            verbose: is("DetailLevel", "Verbose"),
            path: is("ReportTemplate", "RecipientPath"),
            status,
            bypass: b.switch("BypassDelegateChecking"),
            do_not_resolve: b.switch("DoNotResolve"),
        },
    )
    .await?;
    let Some(r) = found else { return Ok(Out::list(vec![])) };
    hand_over(|| Typed::Report(Box::new(r.clone())));
    if r.truncated {
        ctx.warn("Not all the detailed delivery information can be shown because the list of results exceeded the maximum.");
    }
    let n = |v: usize| Cell::Int(v as i64);
    let lines: Vec<String> = r.events.iter().map(event_line).collect();
    Ok(Out::list(vec![
        Obj::new()
            .with("MessageTrackingReportId", Cell::text(r.id))
            .with("SubmittedDateTime", date(r.submitted))
            .with("Subject", Cell::text(r.subject))
            .with("FromAddress", Cell::text(r.from))
            .with("FromDisplayName", Cell::text(r.from_name))
            .with("RecipientAddresses", Cell::multi(r.recipients))
            .with("RecipientDisplayNames", Cell::multi(r.recipient_names))
            .with("DeliveredCount", n(r.delivered))
            .with("PendingCount", n(r.pending))
            .with("UnsuccessfulCount", n(r.unsuccessful))
            .with("TransferredCount", n(r.transferred))
            .with("RecipientTrackingEvents", Cell::multi(lines)),
    ]))
}

/// The typed results of a delivery report cmdlet: the control panel reads the event list, which the cmdlet's formatted
/// output does not carry.
pub enum Typed {
    Search(Vec<Found>),
    Report(Box<DeliveryReport>),
}

tokio::task_local! {
    static TYPED: std::sync::Mutex<Option<Typed>>;
}

/// Runs `run` (the cmdlet, through [`crate::shell::invoke::invoke_as`] with its role checks) and also answers what it
/// found, so that the query runs once.
pub async fn typed<T>(run: impl std::future::Future<Output = T>) -> (T, Option<Typed>) {
    TYPED
        .scope(Default::default(), async {
            let out = run.await;
            let found = TYPED.with(|s| s.lock().unwrap_or_else(|p| p.into_inner()).take());
            (out, found)
        })
        .await
}

fn hand_over(t: impl FnOnce() -> Typed) {
    let _ = TYPED.try_with(|s| *s.lock().unwrap_or_else(|p| p.into_inner()) = Some(t()));
}
