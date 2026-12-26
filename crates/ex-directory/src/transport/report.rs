//! Delivery reports: the event tree of one message built from the tracking log, and the translation of its events
//! into what `Get-MessageTrackingReport` shows (single server, single organization).
//!
//! Cross-site, cross-forest, partner
//! and legacy-server hand-offs, read receipts and the queue viewer's diagnostics have no server to apply to here.

use super::tracking::Event;
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

pub const MAX_NAME_LOOKUPS: usize = 256;
/// Bound on a report id a client sends (the parts are a Message-Id, a host name, a number, a GUID and a domain).
const MAX_ID: usize = 2048;

// ------------------------------------------------------------------------------------------------- report id

#[derive(Debug, Clone, PartialEq)]
pub struct ReportId {
    pub message_id: String,
    pub server: String,
    pub internal_id: i64,
    pub user: Uuid,
    /// `Sender=` (the sender's report) or `Recipient=`.
    pub is_sender: bool,
    pub domain: String,
}

fn escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if matches!(c, '=' | ',' | '+') {
            out.push_str(&format!("+{:02x}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

fn unescape(s: &str) -> Option<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut out: Option<String> = None;
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '+' {
            if i + 2 >= chars.len() {
                return None;
            }
            if out.is_none() {
                // `NumberStyles.HexNumber`: white space around the digits is allowed.
                let pair: String = chars[i + 1..i + 3].iter().collect();
                let digits = pair.trim();
                if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
                    return None;
                }
                let mut text: String = chars[..i].iter().collect();
                text.push(char::from(u8::from_str_radix(digits, 16).ok()?));
                out = Some(text);
                i += 3;
                continue;
            }
        }
        if let Some(text) = &mut out {
            text.push(chars[i]);
        }
        i += 1;
    }
    Some(out.unwrap_or_else(|| s.to_owned()))
}

impl ReportId {
    pub fn format(&self) -> String {
        format!(
            "Message-Id={},Server={},Internal-Id={},{}={},Domain={}",
            escape(&self.message_id),
            escape(&self.server),
            self.internal_id,
            if self.is_sender { "Sender" } else { "Recipient" },
            self.user,
            escape(&self.domain)
        )
    }

    pub fn parse(s: &str) -> Option<ReportId> {
        if s.is_empty() || s.len() > MAX_ID {
            return None;
        }
        let (mut message_id, mut server, mut internal, mut user, mut domain) = (None, None, None, None, String::new());
        for part in s.split(',') {
            let mut kv = part.split('=');
            let (tag, value) = (kv.next()?, kv.next()?);
            if kv.next().is_some() || tag.is_empty() || value.is_empty() {
                return None;
            }
            let value = unescape(value)?;
            match tag {
                "Message-Id" => message_id = Some(value),
                "Server" => server = Some(value),
                "Internal-Id" => internal = Some(value.parse::<i64>().ok()?),
                "Sender" => user = Some((Uuid::parse_str(&value).ok()?, true)),
                "Recipient" => user = Some((Uuid::parse_str(&value).ok()?, false)),
                "Domain" => domain = value,
                _ => return None,
            }
        }
        let (user, is_sender) = user?;
        Some(ReportId { message_id: message_id?, server: server?, internal_id: internal?, user, is_sender, domain })
    }
}

// ------------------------------------------------------------------------------------------------ vocabulary

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Desc {
    Submitted = 0,
    Resolved = 2,
    Expanded = 3,
    Delivered = 4,
    MovedToFolderByInboxRule = 5,
    RulesCc = 6,
    FailedGeneral = 7,
    FailedModeration = 8,
    FailedTransportRules = 9,
    SmtpSend = 10,
    SmtpReceive = 13,
    Forwarded = 14,
    Pending = 15,
    PendingModeration = 16,
    ApprovedModeration = 17,
    MessageDefer = 20,
    TransferredToForeignOrg = 21,
    ForwardedToDelegateAndDeleted = 27,
    ExpiredWithNoModerationDecision = 28,
}

impl Desc {
    /// The enum name, as `RecipientTrackingEvent.ToString` prints it.
    pub fn name(self) -> &'static str {
        match self {
            Desc::Submitted => "Submitted",
            Desc::Resolved => "Resolved",
            Desc::Expanded => "Expanded",
            Desc::Delivered => "Delivered",
            Desc::MovedToFolderByInboxRule => "MovedToFolderByInboxRule",
            Desc::RulesCc => "RulesCc",
            Desc::FailedGeneral => "FailedGeneral",
            Desc::FailedModeration => "FailedModeration",
            Desc::FailedTransportRules => "FailedTransportRules",
            Desc::SmtpSend => "SmtpSend",
            Desc::SmtpReceive => "SmtpReceive",
            Desc::Forwarded => "Forwarded",
            Desc::Pending => "Pending",
            Desc::PendingModeration => "PendingModeration",
            Desc::ApprovedModeration => "ApprovedModeration",
            Desc::MessageDefer => "MessageDefer",
            Desc::TransferredToForeignOrg => "TransferredToForeignOrg",
            Desc::ForwardedToDelegateAndDeleted => "ForwardedToDelegateAndDeleted",
            Desc::ExpiredWithNoModerationDecision => "ExpiredWithNoModerationDecision",
        }
    }

    pub fn event_type(self) -> EventType {
        match self {
            Desc::Submitted => EventType::Submit,
            Desc::Expanded => EventType::Expand,
            Desc::Delivered | Desc::MovedToFolderByInboxRule | Desc::ForwardedToDelegateAndDeleted => EventType::Deliver,
            Desc::FailedGeneral | Desc::FailedModeration | Desc::FailedTransportRules | Desc::ExpiredWithNoModerationDecision => EventType::Fail,
            Desc::TransferredToForeignOrg => EventType::Transferred,
            _ => EventType::Pending,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventType {
    Submit,
    Expand,
    Deliver,
    Fail,
    Pending,
    Transferred,
}

impl EventType {
    pub fn name(self) -> &'static str {
        match self {
            EventType::Submit => "Submit",
            EventType::Expand => "Expand",
            EventType::Deliver => "Deliver",
            EventType::Fail => "Fail",
            EventType::Pending => "Pending",
            EventType::Transferred => "Transferred",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Unsuccessful,
    Pending,
    Delivered,
    Transferred,
    /// Only asked for (`-Status Read`): no event of a report carries it (a read message stays `Delivered`).
    Read,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Status::Unsuccessful => "Unsuccessful",
            Status::Pending => "Pending",
            Status::Delivered => "Delivered",
            Status::Transferred => "Transferred",
            Status::Read => "Read",
        }
    }
}

/// One event of a recipient, as the report shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct RecipientEvent {
    pub recipient: String,
    pub display_name: String,
    pub status: Status,
    pub desc: Desc,
    pub data: Vec<String>,
    pub server: String,
    pub date: DateTime<Utc>,
    pub internal_id: i64,
    pub hidden: bool,
    pub bcc: bool,
    pub root: String,
}

// ------------------------------------------------------------------------------------------------- the tree

#[derive(Debug, Clone)]
struct Node {
    key: String,
    parent: Option<usize>,
    event: usize,
    bcc: Option<bool>,
    hidden: bool,
    root: String,
    status: String,
}

#[derive(Default)]
struct Tree {
    nodes: Vec<Node>,
    /// Leaves by recipient (lower case), in insertion order.
    leaves: Vec<(String, Vec<usize>)>,
    /// Where each recipient with leaves is in `leaves`.
    slots: HashMap<String, usize>,
    dropped: HashSet<String>,
    root: Option<usize>,
}

fn is_delivery(id: &str) -> bool {
    matches!(id, "DELIVER" | "DUPLICATEDELIVER")
}

fn internal(e: &Event) -> i64 {
    e.internal_message_id.parse().unwrap_or(0)
}

fn priority(id: &str) -> i32 {
    match id {
        "DELIVER" | "DUPLICATEDELIVER" | "SENDEXTERNAL" => 0,
        "MODERATORAPPROVE" => 1,
        "MODERATORREJECT" => 2,
        "FAIL" | "DROP" => 3,
        "PROCESS" => 4,
        "SEND" => 5,
        "HAREDIRECT" => 6,
        _ => i32::MAX,
    }
}

impl Tree {
    fn secondary(&self, n: usize, for_path: bool) -> i32 {
        let node = &self.nodes[n];
        let mut p = 0;
        if node.bcc.unwrap_or(true) {
            p += 1;
        }
        if node.hidden {
            p += 2;
        }
        if for_path && !node.key.eq_ignore_ascii_case(&node.root) {
            p += 4;
        }
        p
    }

    fn leaves_of(&self, key: &str) -> Option<&Vec<usize>> {
        let k = key.to_ascii_lowercase();
        self.slots.get(&k).map(|&i| &self.leaves[i].1)
    }

    fn remove_key(&mut self, key: &str) {
        if let Some(i) = self.slots.remove(&key.to_ascii_lowercase()) {
            self.leaves[i].1 = Vec::new();
        }
    }

    fn remove_leaf(&mut self, n: usize) {
        let k = self.nodes[n].key.to_ascii_lowercase();
        if let Some(&i) = self.slots.get(&k) {
            self.leaves[i].1.retain(|&x| x != n);
            if self.leaves[i].1.is_empty() {
                self.slots.remove(&k);
            }
        }
    }

    fn add_leaf(&mut self, n: usize) {
        let k = self.nodes[n].key.to_ascii_lowercase();
        match self.slots.get(&k) {
            Some(&i) => self.leaves[i].1.push(n),
            None => {
                self.slots.insert(k.clone(), self.leaves.len());
                self.leaves.push((k, vec![n]));
            }
        }
    }

    fn matching(&self, events: &[Event], child: usize, possible: &[usize], same_item: Option<i64>, types: Option<(&[&str], bool)>) -> Option<usize> {
        let mut best: Option<usize> = None;
        for &p in possible {
            let pe = &events[self.nodes[p].event];
            if self.nodes[p].event == child {
                continue;
            }
            if same_item.is_some_and(|id| internal(pe) != id) {
                continue;
            }
            if let Some((types, must)) = types
                && types.contains(&pe.event_id.as_str()) != must
            {
                continue;
            }
            if best.is_none_or(|b| self.secondary(b, false) >= self.secondary(p, false)) {
                best = Some(p);
            }
        }
        best
    }

    fn disambiguate(&self, events: &[Event], child: usize, possible: &[usize]) -> Option<usize> {
        if possible.is_empty() {
            return None;
        }
        let e = &events[child];
        match e.event_id.as_str() {
            "MODERATORAPPROVE" | "MODERATORREJECT" => self.matching(events, child, possible, None, Some((&["INITMESSAGECREATED"], true))),
            "DUPLICATEDELIVER" => self.matching(events, child, possible, Some(internal(e)), Some((&["DELIVER", "DUPLICATEDELIVER"], false))),
            "FAIL" => self.matching(events, child, possible, Some(internal(e)), Some((&["INITMESSAGECREATED"], false))),
            "RECEIVE" => self.matching(events, child, possible, None, Some((&["MODERATORAPPROVE", "SEND", "SUBMIT"], true))),
            "REDIRECT" if e.recipients.is_empty() => None,
            // A candidate that redirected to another address than itself.
            "REDIRECT" => possible
                .iter()
                .copied()
                .find(|&p| {
                    let pe = &events[self.nodes[p].event];
                    pe.event_id == "REDIRECT" && pe.recipients.first().is_some_and(|r| *r != pe.related_recipient_address)
                })
                .or_else(|| self.matching(events, child, possible, None, Some((&["REDIRECT"], false)))),
            "HAREDIRECT" => None,
            _ => self.matching(events, child, possible, Some(internal(e)), None),
        }
    }

    fn root_child(e: &Event) -> bool {
        match e.event_id.as_str() {
            "SUBMIT" | "RECEIVE" | "REDIRECT" | "HAREDIRECT" | "HARECEIVE" => true,
            "FAIL" => e.source == "SMTP",
            "MODERATORAPPROVE" | "MODERATORREJECT" => e.source == "APPROVAL",
            id => is_delivery(id),
        }
    }

    /// The parent and whether it is the root.
    fn find_parent(&mut self, events: &[Event], parent_key: &str, child: usize) -> Option<(usize, bool)> {
        let root = match self.root {
            Some(r) => r,
            None => {
                self.nodes.push(Node { key: String::new(), parent: None, event: child, bcc: None, hidden: false, root: String::new(), status: String::new() });
                let r = self.nodes.len() - 1;
                self.root = Some(r);
                r
            }
        };
        let possible = self.leaves_of(parent_key).cloned().unwrap_or_default();
        match self.disambiguate(events, child, &possible) {
            Some(p) => Some((p, false)),
            None => Self::root_child(&events[child]).then_some((root, true)),
        }
    }

    /// The root address, hidden and Bcc marks are inherited.
    fn attach(&mut self, parent: usize, mut node: Node) {
        if Some(parent) == self.root {
            node.root = node.key.clone();
        } else {
            let p = &self.nodes[parent];
            node.root = p.root.clone();
            node.hidden |= p.hidden;
            if node.bcc.is_none() {
                node.bcc = p.bcc;
            }
        }
        node.parent = Some(parent);
        self.nodes.push(node);
        self.add_leaf(self.nodes.len() - 1);
    }

    fn insert(&mut self, events: &[Event], parent_key: &str, node: Node) {
        if let Some((p, is_root)) = self.find_parent(events, parent_key, node.event) {
            self.attach(p, node);
            if !is_root {
                self.remove_leaf(p);
            }
        }
    }

    /// False when there is no parent for them.
    fn insert_all(&mut self, events: &[Event], parent_key: &str, nodes: Vec<Node>) -> bool {
        let Some(first) = nodes.first().map(|n| n.event) else {
            self.remove_key(parent_key);
            return true;
        };
        let Some((p, is_root)) = self.find_parent(events, parent_key, first) else {
            return false;
        };
        for n in nodes {
            self.attach(p, n);
        }
        if !is_root {
            self.remove_leaf(p);
        }
        true
    }

    /// The lowest priority, then secondary; a later one wins a tie.
    fn best_leaf(&self, events: &[Event], key: &str) -> Option<usize> {
        let leaves = self.leaves_of(key)?;
        if leaves.len() == 1 {
            return Some(leaves[0]);
        }
        let mut best = None;
        let mut score = (i32::MAX, i32::MAX);
        for &n in leaves {
            let s = (priority(&events[self.nodes[n].event].event_id), self.secondary(n, true));
            if s.0 < score.0 || (s.0 == score.0 && s.1 <= score.1) {
                (best, score) = (Some(n), s);
            }
        }
        best
    }

    fn path(&self, events: &[Event], key: &str) -> Vec<usize> {
        if self.dropped.contains(&key.to_ascii_lowercase()) {
            return vec![];
        }
        let mut out = vec![];
        let mut at = self.best_leaf(events, key);
        while let Some(n) = at {
            if Some(n) == self.root {
                break;
            }
            out.push(n);
            at = self.nodes[n].parent;
        }
        out.reverse();
        out
    }

    fn all_leaves(&self, events: &[Event]) -> Vec<usize> {
        self.leaves
            .iter()
            .filter(|(k, v)| !k.is_empty() && !v.is_empty() && !self.dropped.contains(k))
            .filter_map(|(k, _)| self.best_leaf(events, k))
            .collect()
    }
}

fn order(a: &Event, b: &Event) -> std::cmp::Ordering {
    let submit = |e: &Event| e.event_id == "SUBMIT";
    let terminal = |e: &Event| matches!(e.event_id.as_str(), "DELIVER" | "DUPLICATEDELIVER" | "PROCESS" | "DROP");
    let rank = |e: &Event| if submit(e) { 0 } else if terminal(e) { 2 } else { 1 };
    rank(a).cmp(&rank(b)).then_with(|| match (a.event_id.as_str(), b.event_id.as_str()) {
        ("TRANSFER", "EXPAND") => std::cmp::Ordering::Greater,
        ("EXPAND", "TRANSFER") => std::cmp::Ordering::Less,
        _ => a.timestamp.cmp(&b.timestamp),
    })
}

/// `(hidden, bcc)` of a recipient a transport agent added: hidden from the sender unless the row says it is in `To`,
/// `Cc` or a redirection.
fn agent_marks(e: &Event) -> (bool, Option<bool>) {
    if e.event_id != "RECEIVE" || e.source != "AGENT" {
        return (false, None);
    }
    let kind = e.custom_data.split(';').find_map(|p| {
        let (name, value) = p.strip_prefix("S:")?.split_once('=')?;
        name.eq_ignore_ascii_case("RecipientType").then_some(value)
    });
    let is = |k: &str| kind.is_some_and(|v| v.eq_ignore_ascii_case(k));
    (!(is("To") || is("Cc") || is("Redirect")), Some(is("Bcc") || is("Unknown")))
}

/// Inserts the events `set` (indices into `events`); returns the terminal
/// `SUBMIT`s.
fn process(tree: &mut Tree, events: &[Event], mut set: Vec<usize>, done: &mut HashSet<usize>) -> Vec<usize> {
    set.sort_by(|&a, &b| order(&events[a], &events[b]));
    let mut terminal = vec![];
    for i in set {
        let e = &events[i];
        if !done.insert(i) {
            continue;
        }
        if (e.event_id == "SETROUTE" || (e.event_id == "REDIRECT" && e.source == "AGENT")) && !e.related_recipient_address.contains('@') {
            continue;
        }
        let mut recipients = e.recipients.clone();
        if e.event_id == "SUBMIT" {
            if recipients.is_empty() {
                recipients = vec![String::new()];
            }
            if tree.root.is_some() {
                terminal.push(i);
                return terminal;
            }
        }
        let (hidden, bcc) = agent_marks(e);
        let node = |key: &str, status: String| Node {
            key: key.to_owned(),
            parent: None,
            event: i,
            bcc,
            hidden,
            root: String::new(),
            status,
        };
        if matches!(e.event_id.as_str(), "EXPAND" | "RESOLVE") {
            let related = e.related_recipient_address.clone();
            if recipients.is_empty() {
                tree.remove_key(&related);
                continue;
            }
            let nodes = recipients.iter().enumerate().map(|(n, r)| node(r, e.recipient_status.get(n).cloned().unwrap_or_default())).collect();
            if tree.insert_all(events, &related, nodes) && e.event_id == "EXPAND" {
                tree.dropped.insert(related.to_ascii_lowercase());
            }
        } else {
            if recipients.is_empty() {
                continue;
            }
            let mut seen = HashSet::new();
            for (n, r) in recipients.iter().enumerate() {
                if e.event_id == "RECEIVE" && !seen.insert(r.to_ascii_lowercase()) {
                    continue;
                }
                let target = e.custom_data.contains("RecipientIsRedirectTarget=true");
                let key = if e.event_id == "REDIRECT" && !target { e.related_recipient_address.as_str() } else { r.as_str() };
                let status = e.recipient_status.get(n).cloned().unwrap_or_default();
                tree.insert(events, r, node(key, status));
            }
        }
        if matches!(e.event_id.as_str(), "SUBMIT") {
            terminal.push(i);
        }
    }
    terminal
}

/// The tree of a message: the events of `events` (all those with its Message-Id), starting where the report id says.
struct Built {
    events: Vec<Event>,
    tree: Tree,
}

fn build(log: Vec<Event>, internal_id: i64) -> Built {
    let events: Vec<Event> = log
        .into_iter()
        .filter(|e| {
            !((e.event_id == "RECEIVE" && e.source == "STOREDRIVER")
                || (e.event_id == "HADISCARD" && e.source == "SMTP")
                || (e.event_id == "AGENTINFO" && e.source == "AGENT"))
        })
        .collect();
    let mut start: Vec<usize> = (0..events.len()).filter(|&i| internal_id == 0 || internal(&events[i]) == internal_id).collect();
    if internal_id == 0 && start.len() > 1 {
        let moderator = start.iter().copied().find(|&i| matches!(events[i].event_id.as_str(), "MODERATORAPPROVE" | "MODERATORREJECT" | "MODERATIONEXPIRE"));
        start = moderator.or_else(|| start.iter().copied().find(|&i| events[i].event_id == "SUBMIT")).into_iter().collect();
    }
    let mut tree = Tree::default();
    let mut done = HashSet::new();
    let submits = process(&mut tree, &events, start, &mut done);
    for s in submits {
        if !events[s].internal_message_id.is_empty() {
            let set = legacy_rows(&events, s);
            process(&mut tree, &events, set, &mut done);
            continue;
        }
        let server = events[s].server_hostname.clone();
        let next = events
            .iter()
            .find(|e| e.event_id == "RECEIVE" && e.source == "SMTP" && e.server_hostname.eq_ignore_ascii_case(&server))
            .map(internal);
        if let Some(id) = next.filter(|id| *id != 0) {
            let set = (0..events.len()).filter(|&i| internal(&events[i]) == id).collect();
            process(&mut tree, &events, set, &mut done);
        }
    }
    Built { events, tree }
}

/// The rows that follow a `SUBMIT` written before the `RECEIVE` of the submission hop was logged (our own logs of
/// builds up to 2026-12-24; `SUBMIT` carries no internal id since): that `SUBMIT` and its delivery rows share ids
/// derived from the Message-Id and the length. Two messages equal in both cannot be told apart, so with a second
/// such `SUBMIT` nothing is linked; rows older than the `SUBMIT` belong to another message.
fn legacy_rows(events: &[Event], submit: usize) -> Vec<usize> {
    let s = &events[submit];
    let same = |e: &Event| e.network_message_id == s.network_message_id;
    if s.network_message_id.is_empty() || events.iter().filter(|e| e.event_id == "SUBMIT" && same(e)).count() != 1 {
        return vec![];
    }
    (0..events.len())
        .filter(|&i| i != submit && same(&events[i]) && events[i].internal_message_id == s.internal_message_id && events[i].timestamp >= s.timestamp)
        .collect()
}

// ------------------------------------------------------------------------------------------------ translation

/// What the builder knows about the organization.
pub struct Context<'a> {
    /// The server's name: a `SEND` to it stays inside the organization.
    pub server: &'a str,
    /// The SMTP address and display name of a recipient address, when the directory knows it.
    pub resolve: &'a dyn Fn(&str) -> Option<(String, String)>,
}

fn info(e: &Event, status: &str, server: &str) -> Option<(Status, Desc)> {
    let rule = e.source == "AGENT" && e.source_context == "Transport Rule Agent";
    Some(match e.event_id.as_str() {
        "BADMAIL" | "DSN" | "POISONMESSAGE" => (Status::Unsuccessful, Desc::FailedGeneral),
        "FAIL" if rule => (Status::Unsuccessful, Desc::FailedTransportRules),
        "FAIL" => (Status::Unsuccessful, Desc::FailedGeneral),
        "DELIVER" | "DUPLICATEDELIVER" => (Status::Delivered, Desc::Delivered),
        "INITMESSAGECREATED" => (Status::Pending, Desc::PendingModeration),
        "MODERATORAPPROVE" => (Status::Pending, Desc::ApprovedModeration),
        "MODERATORREJECT" => (Status::Unsuccessful, Desc::FailedModeration),
        "MODERATIONEXPIRE" => (Status::Unsuccessful, Desc::ExpiredWithNoModerationDecision),
        "REDIRECT" => (Status::Pending, Desc::Forwarded),
        "RESOLVE" => (Status::Pending, Desc::Resolved),
        "RESUBMIT" => (Status::Pending, Desc::Submitted),
        "DEFER" => (Status::Pending, Desc::MessageDefer),
        "SUBMIT" => (Status::Pending, Desc::Submitted),
        "HAREDIRECT" => (Status::Pending, Desc::SmtpSend),
        "EXPAND" => (Status::Pending, Desc::Expanded),
        "PROCESS" => return processed(status),
        "DROP" if rule => (Status::Unsuccessful, Desc::FailedTransportRules),
        "DROP" if e.source == "STOREDRIVER" => return processed(status),
        "DROP" => (Status::Unsuccessful, Desc::FailedGeneral),
        "RECEIVE" if e.source == "SMTP" => (Status::Pending, Desc::SmtpReceive),
        "RECEIVE" if e.source == "STOREDRIVER" => (Status::Pending, Desc::Submitted),
        "RECEIVE" if e.source == "AGENT" => (Status::Pending, Desc::RulesCc),
        "SEND" | "SENDEXTERNAL" if e.source == "SMTP" => {
            if e.server_hostname.eq_ignore_ascii_case(server) {
                (Status::Pending, Desc::SmtpSend)
            } else {
                (Status::Transferred, Desc::TransferredToForeignOrg)
            }
        }
        "SEND" | "SENDEXTERNAL" if e.source == "GATEWAY" => (Status::Transferred, Desc::TransferredToForeignOrg),
        _ => return None,
    })
}

fn processed(status: &str) -> Option<(Status, Desc)> {
    // The recipient's own status, whatever its case.
    let status = status.to_ascii_lowercase();
    (status.contains("approval processing agent") || status.contains("mailbox rules agent")).then_some((Status::Delivered, Desc::Delivered))
}

fn event_data(ctx: &Context, e: &Event, recipient: &str, status: &str, desc: Desc) -> Vec<String> {
    let client = || if e.client_hostname.is_empty() { e.client_ip.clone() } else { e.client_hostname.clone() };
    match desc {
        Desc::Resolved if !e.related_recipient_address.is_empty() => vec![e.related_recipient_address.clone(), recipient.to_owned()],
        Desc::Expanded => {
            let (address, name) = (ctx.resolve)(&e.related_recipient_address).unwrap_or_else(|| (e.related_recipient_address.clone(), e.related_recipient_address.clone()));
            vec![address, name]
        }
        Desc::SmtpReceive => vec![ctx.server.to_owned(), client()],
        Desc::TransferredToForeignOrg => vec![recipient.rsplit_once('@').map(|(_, d)| d.to_owned()).unwrap_or_default()],
        // The row's `server-hostname` is the next hop of a `SEND`.
        Desc::SmtpSend => vec![ctx.server.to_owned(), if e.server_hostname.is_empty() { e.server_ip.clone() } else { e.server_hostname.clone() }],
        Desc::FailedGeneral if !status.is_empty() => {
            if e.source == "SMTP" && e.source_context == "Content Filter Agent" {
                vec![status.to_owned(), e.source_context.clone()]
            } else {
                vec![status.to_owned()]
            }
        }
        Desc::Submitted => vec![ctx.server.to_owned()],
        _ => vec![],
    }
}

/// A node as the builder's `RecipientTrackingEvent`; `generic` turns an untranslatable event into `Pending` (the
/// summary report does; a recipient path drops it).
fn recipient_event(ctx: &Context, b: &Built, n: usize, generic: bool) -> Option<RecipientEvent> {
    let node = &b.tree.nodes[n];
    let e = &b.events[node.event];
    let (status, desc) = match info(e, &node.status, ctx.server) {
        Some(i) => i,
        None if generic => (Status::Pending, Desc::Pending),
        None => return None,
    };
    if e.recipients.is_empty() {
        return None;
    }
    // A submission is shown under the submitting client's name, any other event
    // under the server whose log was read (`MessageTrackingLogEntry.Server`; a row's `server-hostname` is the next hop).
    let server = match e.event_id.as_str() {
        "SUBMIT" if e.client_hostname.is_empty() => e.client_ip.as_str(),
        "SUBMIT" => e.client_hostname.as_str(),
        _ => ctx.server,
    };
    Some(RecipientEvent {
        recipient: node.key.clone(),
        display_name: node.key.clone(),
        status,
        desc,
        data: event_data(ctx, e, &node.key, &node.status, desc),
        server: server.to_owned(),
        date: e.timestamp,
        internal_id: internal(e),
        hidden: node.hidden,
        bcc: node.bcc.unwrap_or(true),
        root: node.root.clone(),
    })
}

/// The builder's report: what the log says, before the cmdlet's filters.
pub struct Report {
    pub subject: String,
    pub from: String,
    pub submitted: DateTime<Utc>,
    /// The recipients the message was submitted to (the summary report only).
    pub recipients: Vec<String>,
    pub events: Vec<RecipientEvent>,
}

pub fn report(ctx: &Context, log: Vec<Event>, internal_id: i64, path_of: Option<&str>) -> Option<Report> {
    let b = build(log, internal_id);
    let root = b.tree.root.map(|r| b.events[b.tree.nodes[r].event].clone())?;
    let nodes = match path_of {
        Some(r) => b.tree.path(&b.events, r),
        None => b.tree.all_leaves(&b.events),
    };
    let mut events: Vec<RecipientEvent> = nodes.iter().filter_map(|&n| recipient_event(ctx, &b, n, path_of.is_none())).collect();
    if path_of.is_some()
        && let Some(&last) = nodes.last()
    {
        let e = &b.events[b.tree.nodes[last].event];
        let folder = b.tree.nodes[last].status.clone();
        if e.event_id == "DELIVER" && !folder.is_empty()
            && let Some(mut extra) = recipient_event(ctx, &b, last, false)
        {
            extra.desc = Desc::MovedToFolderByInboxRule;
            extra.status = Status::Delivered;
            extra.data = vec![folder];
            events.push(extra);
        }
        if matches!(e.event_id.as_str(), "PROCESS" | "DROP")
            && b.tree.nodes[last].status == "Mailbox Rules Agent.DelegateAccess"
            && let Some(mut extra) = recipient_event(ctx, &b, last, false)
        {
            extra.desc = Desc::ForwardedToDelegateAndDeleted;
            events.push(extra);
        }
    }
    if events.is_empty() {
        return None;
    }
    let recipients = if path_of.is_none() && root.event_id == "SUBMIT" { root.recipients.clone() } else { vec![] };
    Some(Report { subject: root.message_subject.clone(), from: root.sender.clone(), submitted: root.timestamp, recipients, events })
}

// -------------------------------------------------------------------------------- the cmdlet-side filtering

const NORMAL_DELAY: i64 = 5 * 60;
const EXCESSIVE_DELAY: i64 = 30 * 60;
const HANDSHAKE_SKEW: i64 = 15 * 60;

/// The line a recipient path ends with while nothing has
/// happened for a while.
fn explanation(events: &[RecipientEvent], now: DateTime<Utc>) -> Option<RecipientEvent> {
    let (first, last) = (events.first()?, events.last()?);
    let text = if last.desc == Desc::SmtpSend {
        (now - last.date).num_seconds().gt(&HANDSHAKE_SKEW).then_some("No further information is available about this message because the logs are no longer available.")?
    } else if last.status == Status::Pending {
        if last.desc == Desc::PendingModeration {
            return None;
        }
        let age = (now - first.date).num_seconds();
        if age < NORMAL_DELAY {
            "This message is traveling normally. For an update, check back in a few minutes."
        } else if age >= EXCESSIVE_DELAY {
            "Message delivery is taking longer than expected. There may be system delays.  For more information, contact your email admin."
        } else {
            return None;
        }
    } else {
        return None;
    };
    Some(RecipientEvent { desc: Desc::Pending, status: Status::Pending, data: vec![text.to_owned()], date: now, ..last.clone() })
}

/// One line of the report as the caller sees it.
#[derive(Debug, Clone)]
pub struct Shown {
    pub event: RecipientEvent,
    pub description: String,
}

/// Which events are listed and with which text. `verbose` is the help desk
/// view, `as_sender` the sender's report, `summary` the Summary template.
pub fn shown(mut events: Vec<RecipientEvent>, summary: bool, verbose: bool, as_sender: bool, now: DateTime<Utc>) -> Vec<Shown> {
    let hide = |e: &RecipientEvent| e.hidden && as_sender && !verbose;
    let mut out: Vec<Shown> = vec![];
    if summary {
        let mut by: HashMap<String, usize> = HashMap::new();
        for e in events {
            if hide(&e) {
                continue;
            }
            let shown = match describe(&e, verbose) {
                Some(description) => Shown { event: e, description },
                None => {
                    let e = RecipientEvent { desc: Desc::Pending, status: Status::Pending, data: vec![], ..e };
                    Shown { description: describe(&e, verbose).unwrap_or_default(), event: e }
                }
            };
            let key = shown.event.recipient.to_ascii_lowercase();
            match by.get(&key) {
                Some(&i) if out[i].event.status == Status::Delivered => {}
                Some(&i) => out[i] = shown,
                None => {
                    by.insert(key, out.len());
                    out.push(shown);
                }
            }
        }
    } else {
        let explain = explanation(&events, now);
        let mut failed = false;
        let n = events.len();
        let next_fail: Vec<bool> = (0..n).map(|i| events.get(i + 1).is_some_and(|e| matches!(e.desc, Desc::FailedTransportRules | Desc::FailedGeneral))).collect();
        for (i, e) in std::mem::take(&mut events).into_iter().enumerate() {
            let last = i + 1 == n;
            if hide(&e)
                || (failed && e.desc == Desc::FailedGeneral)
                || (e.desc == Desc::TransferredToForeignOrg && !last)
                || (e.desc == Desc::FailedTransportRules && !verbose && (failed || next_fail[i]))
            {
                continue;
            }
            let Some(description) = describe(&e, verbose) else { continue };
            failed |= matches!(e.desc, Desc::FailedTransportRules | Desc::FailedGeneral);
            out.push(Shown { event: e, description });
        }
        if !out.is_empty()
            && let Some(e) = explain
        {
            let description = e.data.first().cloned().unwrap_or_default();
            out.push(Shown { event: RecipientEvent { data: vec![], ..e }, description });
        }
    }
    // The user view carries no server and no data but a group's; the
    // verbose path names no server after the delivery.
    let mut delivered = false;
    for s in &mut out {
        if !verbose {
            if s.event.desc != Desc::Expanded {
                s.event.data.clear();
            }
            s.event.server.clear();
        } else if !summary {
            if s.event.desc == Desc::Delivered {
                delivered = true;
            } else if delivered {
                s.event.server.clear();
            }
        }
    }
    out
}

/// `filtered`: the Content Filter Agent's refusal.
/// Not ported: the texts an organization sets for a code (`New-SystemMessage`).
fn failure_text(status: &str, filtered: bool) -> Option<&'static str> {
    let response = match status.split_once("{LED=") {
        Some((_, rest)) => rest.split('}').next().unwrap_or_default(),
        None => status,
    };
    let mut words = response.split_whitespace();
    let (reply, code) = (words.next()?, words.next()?);
    // (`SmtpResponseType.PermanentError`.)
    if filtered && reply.starts_with('5') {
        return Some("The message was rejected because it was detected as spam.");
    }
    super::dsn_short::explanation(code)
}

fn describe(e: &RecipientEvent, verbose: bool) -> Option<String> {
    let a = |i: usize| e.data.get(i).map(String::as_str);
    let text = |s: &str| Some(s.to_owned());
    match e.desc {
        Desc::Submitted => match a(0).filter(|_| verbose) {
            Some(s) => Some(format!("The message was submitted to {s}.")),
            None => text("The message was submitted."),
        },
        Desc::Resolved if verbose => match (a(0), a(1)) {
            (Some(from), Some(to)) => Some(format!("The e-mail address for recipient \"{from}\" was updated to the e-mail address \"{to}\". The message is in the process of being delivered.")),
            _ => text("The e-mail address for this recipient was found in Active Directory and the message is in the process of being delivered."),
        },
        Desc::Resolved => None,
        Desc::Expanded => a(1).map(|g| format!("The list of members of the group \"{g}\" was expanded so that the message can be delivered to each recipient.")),
        Desc::Delivered => text("The message was successfully delivered."),
        Desc::MovedToFolderByInboxRule => a(0).map(|f| {
            if verbose {
                format!("The message was moved to the '{f}' folder in the user's mailbox.")
            } else {
                format!("The message was moved to folder '{f}' by your Inbox rule.")
            }
        }),
        Desc::RulesCc => text("This message was sent to the recipient due to a rule set by your organization."),
        Desc::FailedGeneral => {
            let filtered = a(1) == Some("Content Filter Agent");
            Some(a(0).and_then(|v| failure_text(v, filtered)).unwrap_or("The message couldn't be delivered.").to_owned())
        }
        Desc::FailedModeration if verbose => text("The moderator has rejected this message."),
        Desc::FailedModeration => text("The message wasn't delivered because the moderator rejected it."),
        Desc::FailedTransportRules if verbose => text("The message was rejected by a rule set at the organization level. For more information, check your organization's Transport rules."),
        Desc::FailedTransportRules => text("This message wasn't delivered because it conflicts with an organization policy."),
        Desc::SmtpSend if verbose => Some(format!("The message has been transferred from {} to {}.", a(0)?, a(1)?)),
        Desc::SmtpReceive if verbose => Some(format!("Message was received by {} from {}.", a(0)?, a(1)?)),
        Desc::SmtpSend | Desc::SmtpReceive => None,
        Desc::Forwarded => text("This message was redirected to another email address."),
        Desc::Pending => text("The recipient is pending."),
        Desc::PendingModeration if verbose => text("The message was sent to a moderator. Messages sent to this address must be approved by a moderator before delivery."),
        Desc::PendingModeration => text("The message was sent to the moderator."),
        Desc::ApprovedModeration if verbose => text("The message was approved by the moderator."),
        Desc::ApprovedModeration => text("The message was approved by the moderator. Delivery of the message is still pending."),
        Desc::MessageDefer if verbose => text("Delivery for this message is delayed.  The system will continue trying to deliver the message."),
        Desc::MessageDefer => None,
        Desc::TransferredToForeignOrg => text("The message was successfully handed off to a different email system. This is as far as we can track it."),
        Desc::ForwardedToDelegateAndDeleted => text("The message was removed from your mailbox and redirected to the delegate that you selected in your Delegate Access settings."),
        Desc::ExpiredWithNoModerationDecision => text("The message has expired because no moderator responded to it."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_ids_round_trip_and_reject() {
        let id = ReportId {
            message_id: "<a=b@x.test>".into(),
            server: "mail.x.test".into(),
            internal_id: 0,
            user: Uuid::from_u128(1),
            is_sender: true,
            domain: "x.test".into(),
        };
        let text = id.format();
        assert!(text.starts_with("Message-Id=<a+3db@x.test>,Server=mail.x.test,Internal-Id=0,Sender="), "{text}");
        assert_eq!(ReportId::parse(&text), Some(id.clone()));
        // Only the first escape of a value is decoded; a short or broken one fails.
        let two = ReportId { message_id: "<a=b,c@x>".into(), ..id };
        assert_eq!(ReportId::parse(&two.format()).unwrap().message_id, "<a=b+2cc@x>");
        for short in ["a+", "a+1", "a+zz"] {
            assert_eq!(ReportId::parse(&text.replace("<a+3db@x.test>", short)), None, "{short}");
        }
        for bad in [
            "",
            "garbage",
            "Message-Id=<x>,Server=s,Internal-Id=0",
            "Message-Id=<x>,Server=s,Internal-Id=zz,Sender=00000000-0000-0000-0000-000000000001",
            "Message-Id=<x>,Server=s,Internal-Id=0,Sender=nope",
            "Message-Id=<x>,Server=s,Internal-Id=0,Sender=00000000-0000-0000-0000-000000000001,Extra=1",
            "Message-Id=<x>=y,Server=s,Internal-Id=0,Sender=00000000-0000-0000-0000-000000000001",
        ] {
            assert_eq!(ReportId::parse(bad), None, "{bad}");
        }
        assert_eq!(ReportId::parse(&"Message-Id=x,".repeat(1000)), None);
    }

    fn row(event: &str, related: &str, recipient: &str) -> Event {
        let mut e = Event::new(event, "ROUTING");
        e.related_recipient_address = related.into();
        e.recipients = vec![recipient.into()];
        e
    }

    #[test]
    fn a_redirect_goes_under_the_candidate_that_redirected_elsewhere() {
        // The candidates: one that redirected to itself, one that redirected to another address; then the new row.
        let events = [row("REDIRECT", "a@x", "a@x"), row("REDIRECT", "b@x", "c@x"), row("REDIRECT", "b@x", "d@x")];
        let mut tree = Tree::default();
        for i in 0..2 {
            tree.nodes.push(Node { key: "k".into(), parent: None, event: i, bcc: None, hidden: false, root: String::new(), status: String::new() });
        }
        assert_eq!(tree.disambiguate(&events, 2, &[0, 1]), Some(1));
    }

    #[test]
    fn a_processed_row_counts_by_the_recipients_own_status_in_any_case() {
        assert_eq!(processed("x; MAILBOX RULES AGENT"), Some((Status::Delivered, Desc::Delivered)));
        assert_eq!(processed(""), None);
        let mut e = row("PROCESS", "", "a@x");
        e.recipient_status = vec!["Mailbox Rules Agent".into()];
        assert_eq!(info(&e, "other recipient's status", "mail.x"), None);
    }

    #[test]
    fn failure_texts_are_those_of_the_enhanced_status_code() {
        assert_eq!(failure_text("550 5.1.6 gone", false), Some("This recipient's mailbox is undergoing maintenance and can't accept messages now."));
        assert_eq!(failure_text("[{LED=550 5.2.2 full};{MSG=}]", false), Some("The recipient's mailbox is full."));
        assert_eq!(failure_text("550 5.7.1 spam", true), Some("The message was rejected because it was detected as spam."));
        assert_eq!(failure_text("550 9.9.9 unknown", false), None);
        assert_eq!(failure_text("", false), None);
    }

    /// The rows of builds that logged no submission hop: `SUBMIT` and `DELIVER` with the same ids.
    #[test]
    fn a_submit_of_an_older_build_reaches_its_delivery_and_no_other_messages() {
        let old = |event: &str, internal: &str, network: &str, to: &str, at: i64| {
            let mut e = row(event, "", to);
            e.source = "STOREDRIVER".into();
            (e.internal_message_id, e.network_message_id) = (internal.into(), network.into());
            e.timestamp = DateTime::from_timestamp(1_000 + at, 0).unwrap();
            e
        };
        let statuses = |log: Vec<Event>| {
            let ctx = Context { server: "mail.x", resolve: &|_| None };
            let r = report(&ctx, log, 0, None).unwrap();
            r.events.iter().map(|e| (e.recipient.clone(), e.status)).collect::<Vec<_>>()
        };
        let submit = || old("SUBMIT", "7", "n", "b@x", 0);
        assert_eq!(statuses(vec![submit(), old("DELIVER", "7", "n", "b@x", 1)]), [("b@x".to_owned(), Status::Delivered)]);
        let pending = [("b@x".to_owned(), Status::Pending)];
        // Another message of the same Message-Id has other ids.
        assert_eq!(statuses(vec![submit(), old("DELIVER", "8", "m", "b@x", 1)]), pending);
        // Same Message-Id and length, submitted twice: whose delivery it is cannot be told.
        assert_eq!(statuses(vec![submit(), old("SUBMIT", "7", "n", "b@x", 2), old("DELIVER", "7", "n", "b@x", 3)]), pending);
        // A row from before the submission (its own `SUBMIT` has left the log).
        assert_eq!(statuses(vec![old("DELIVER", "7", "n", "b@x", -9), submit()]), pending);
        // A later message's submission hop is not the old `SUBMIT`'s.
        let mut hop = old("RECEIVE", "9", "m", "b@x", 5);
        hop.source = "SMTP".into();
        hop.server_hostname = submit().server_hostname;
        assert_eq!(statuses(vec![submit(), hop, old("DELIVER", "9", "m", "b@x", 6)]), pending);
    }
}
