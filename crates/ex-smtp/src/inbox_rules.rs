//! Inbox rules at delivery: the store driver's mailbox rules agent.
//!
//! The rules of the Inbox (and of every folder a rule moves the message to) are evaluated against the message
//! before it is stored; the outcome picks the folder, the flags and categories, and lists copies, forwards and replies.
//! See `ex_rules::eval`.
//!
//! Out of scope, and deliberately not faked: an out-of-store move or copy and `OP_DEFER_ACTION` ask for a
//! deferred action message (Exchange's DAM/DEM, `DeferredActionWorkItem`, `UpdateDeferredActionMessages`),
//! which needs a MAPI client to run it; `ex_rules::eval` counts them as deferred and delivery leaves the
//! message where it is. A `MemberOfDL` condition (an "in address list" rule condition for a distribution
//! list) needs AD entry-id resolution (`RuleUtil.IsMemberOf`); the rule's group entry id cannot be resolved
//! against the local directory, so it evaluates false rather than guessing.

use crate::agent_loop::AgentStamp;
use crate::{delivery, mime, rule_message};
use base64::Engine as _;
use chrono::Utc;
use ex_http::AppState;
use ex_rules::eval::{self, EvalContext, Fate, Job, MessageFacts, RuleExtras, RuleInput};
use ex_rules::ids::{MailboxIdentity, fid_for_folder_row};
use ex_rules::limits::{self, RuleErrorRecord};
use ex_rules::props::{PropTag, PropValue, pt};
use ex_rules::restrict::{AddressDirectory, MapSource, PropSource};
use ex_rules::rule::{self, ActionData, FWD_AS_ATTACHMENT, FWD_PRESERVE_SENDER, REPLY_DO_NOT_SEND_TO_ORIGINATOR};
use ex_store::{Account, Flags, FolderRole};
use std::collections::HashSet;

/// What delivery does with the message after the rules ran.
#[derive(Debug)]
pub struct Plan {
    /// The folder the message is stored in (a folder row).
    pub folder: i64,
    pub raw: Vec<u8>,
    pub flags: Flags,
    pub keywords: Vec<String>,
    /// More copies, as folder rows.
    pub copies: Vec<i64>,
    /// OP_DELETE: the message is not stored.
    pub dropped: bool,
    /// OP_BOUNCE with this code.
    pub bounce: Option<u32>,
    pub jobs: Vec<Job>,
    pub replies: Vec<Job>,
    /// OP_DELETE of a message that asked for a read receipt: a not-read notification goes to its sender.
    pub send_nrn: bool,
    /// PidTagRuleTriggerHistory of the message as it arrived (kept on the stored copies).
    pub history: Vec<u8>,
    /// The message originates here (`delivery::originates`): a redirect passes this on.
    pub own: bool,
}

/// A message seen as MAPI properties.
struct Msg {
    props: Vec<(PropTag, PropValue)>,
    recipients: Vec<Vec<(PropTag, PropValue)>>,
    attachments: Vec<Vec<(PropTag, PropValue)>>,
    /// Properties the conditions read by name; their ids are the mailbox's (`attach_named`).
    named: Vec<(NamedProp, PropValue)>,
}

/// The named properties a rule condition reads.
#[derive(Clone, Copy)]
enum NamedProp {
    Keywords,
    FlagRequest,
    IsSigned,
    IsReadReceipt,
}

impl NamedProp {
    fn key(self) -> ex_store::NamedPropKey {
        const PS_COMMON: uuid::Uuid = uuid::Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046);
        const PS_MESSAGING: uuid::Uuid = uuid::Uuid::from_u128(0x41f2_8f13_83f4_4114_a584_eedb_5a6b_0bff);
        match self {
            Self::Keywords => ex_store::NamedPropKey::Name { guid: PS_PUBLIC_STRINGS, name: NAMED_KEYWORDS.into() },
            Self::FlagRequest => ex_store::NamedPropKey::Lid { guid: PS_COMMON, lid: 34096 },
            Self::IsSigned => ex_store::NamedPropKey::Name { guid: PS_MESSAGING, name: "IsSigned".into() },
            Self::IsReadReceipt => ex_store::NamedPropKey::Name { guid: PS_MESSAGING, name: "IsReadReceipt".into() },
        }
    }
}

/// Gives the by-name properties the ids they have in this mailbox. A name the mailbox never registered is used by no
/// rule (the rule writers register what they read), so it is left out.
async fn attach_named(state: &AppState, account: i64, msg: &mut Msg) {
    if msg.named.is_empty() {
        return;
    }
    let keys: Vec<_> = msg.named.iter().map(|(n, _)| n.key()).collect();
    let Ok(ids) = state.store.named_property_ids(account, &keys, false).await else { return };
    for ((_, v), id) in std::mem::take(&mut msg.named).into_iter().zip(ids) {
        if let Some(id) = id {
            msg.props.push((PropTag::new(id, v.ptype()), v));
        }
    }
}

struct Owned(Vec<(PropTag, PropValue)>);

impl PropSource for Owned {
    fn get(&self, tag: PropTag) -> Option<PropValue> {
        MapSource(&self.0).get(tag)
    }
}

impl PropSource for Msg {
    fn get(&self, tag: PropTag) -> Option<PropValue> {
        MapSource(&self.props).get(tag)
    }
    fn sub_objects(&self, object: u32) -> Vec<Box<dyn PropSource>> {
        let rows = match object {
            0x0E12 => &self.recipients,
            0x0E13 => &self.attachments,
            _ => return Vec::new(),
        };
        rows.iter().map(|r| Box::new(Owned(r.clone())) as Box<dyn PropSource>).collect()
    }
}

fn u(id: u16, s: &str) -> (PropTag, PropValue) {
    (PropTag::new(id, pt::UNICODE), PropValue::Unicode(s.to_owned()))
}

fn search_key(addr: &str) -> Vec<u8> {
    format!("SMTP:{addr}\0").chars().map(|c| if c.is_ascii() { c.to_ascii_uppercase() as u8 } else { b'?' }).collect()
}

/// FILETIME of a Unix time.
fn filetime(secs: i64) -> u64 {
    (secs.max(0) as u64) * 10_000_000 + 116_444_736_000_000_000
}

/// The message as the rule restrictions see it (the properties Outlook's and OWA's rules use).
fn message_props(raw: &[u8], mine: &[String]) -> Msg {
    let parsed = mail_parser::MessageParser::default().parse(raw);
    let mut props = Vec::new();
    let mut recipients = Vec::new();
    let mut attachments = Vec::new();
    let mut named: Vec<(NamedProp, PropValue)> = Vec::new();
    let head_end = mime::header_block(raw).0;
    props.push(u(0x007D, &String::from_utf8_lossy(&raw[..head_end.min(raw.len())])));
    props.push((PropTag::new(0x0E08, pt::LONG), PropValue::I32(raw.len().min(i32::MAX as usize) as i32)));
    props.push((PropTag::new(0x0E06, pt::SYSTIME), PropValue::SysTime(filetime(Utc::now().timestamp()))));
    // A message without importance is normal, without sensitivity 0.
    props.push((PropTag::new(0x0017, pt::LONG), PropValue::I32(rule_message::importance(raw))));
    props.push((PropTag::new(0x0036, pt::LONG), PropValue::I32(rule_message::sensitivity(raw))));
    if let Some(scl) = mime::header_value(raw, "x-ms-exchange-organization-scl").and_then(|v| v.trim().parse::<i32>().ok()) {
        props.push((PropTag::new(0x4076, pt::LONG), PropValue::I32(scl)));
    }
    let Some(m) = parsed else {
        props.push(u(0x001A, "IPM.Note"));
        return Msg { props, recipients, attachments, named };
    };
    props.push(u(0x0037, m.subject().unwrap_or_default()));
    if let Some(body) = m.body_text(0) {
        props.push(u(0x1000, &body));
    }
    if let Some(d) = m.date() {
        props.push((PropTag::new(0x0039, pt::SYSTIME), PropValue::SysTime(filetime(d.to_timestamp()))));
    }
    // Sender header, the Sender (PidTagSender*) too; `RuleUtil.SearchKeyFromParticipant` makes the search keys.
    let first = |l: Option<mail_parser::AddressList<'_>>| l.and_then(|l| l.mailboxes().next().map(|a| (a.address().unwrap_or_default().to_owned(), a.name().filter(|n| !n.is_empty()).map(str::to_owned))));
    let from = first(m.from());
    let sender = first(m.sender()).or_else(|| from.clone());
    for (who, [n, e, s, k, t]) in [(sender, [0x0C1A, 0x0C1F, 0x5D01, 0x0C1D, 0x0C1E]), (from, [0x0042, 0x0065, 0x5D02, 0x003B, 0x0064])] {
        let Some((addr, name)) = who else { continue };
        props.push(u(n, name.as_deref().unwrap_or(&addr)));
        props.push(u(e, &addr));
        props.push(u(s, &addr));
        props.push(u(t, "SMTP"));
        props.push((PropTag::new(k, pt::BINARY), PropValue::Binary(search_key(&addr))));
    }
    // The first recipient (in header order) the mailbox owner
    // is; a report counts as addressed to the owner (To). ToMe is type To, CcMe type Cc, RecipMe any known type (Bcc too).
    let mut recipient_type = 0;
    let (mut display_to, mut display_cc, mut display_bcc) = (Vec::new(), Vec::new(), Vec::new());
    for h in m.headers().iter() {
        let kind = match h.raw_name().to_ascii_lowercase().as_str() {
            "to" => 1,
            "cc" => 2,
            "bcc" => 3,
            _ => continue,
        };
        let Some(list) = h.value().as_address() else { continue };
        for a in list.mailboxes() {
            let addr = a.address().unwrap_or_default();
            let name = a.name().filter(|n| !n.is_empty()).unwrap_or(addr).to_owned();
            if recipient_type == 0 && mine.iter().any(|x| x.eq_ignore_ascii_case(addr)) {
                recipient_type = kind;
            }
            recipients.push(vec![
                u(0x3001, &name),
                u(0x39FE, addr),
                u(0x3003, addr),
                u(0x3002, "SMTP"),
                (PropTag::new(0x300B, pt::BINARY), PropValue::Binary(search_key(addr))),
                (PropTag::new(0x0C15, pt::LONG), PropValue::I32(kind)),
            ]);
            match kind {
                1 => display_to.push(name),
                2 => display_cc.push(name),
                _ => display_bcc.push(name),
            }
        }
    }
    let class = rule_message::message_class(raw, &m);
    if class.to_ascii_uppercase().starts_with("REPORT.") {
        recipient_type = 1;
    }
    let (to_me, cc_me, recip_me) = (recipient_type == 1, recipient_type == 2, recipient_type != 0);
    props.push(u(0x0E04, &display_to.join("; ")));
    props.push(u(0x0E03, &display_cc.join("; ")));
    props.push(u(0x0E02, &display_bcc.join("; ")));
    let b = |v| PropValue::Bool(v);
    props.push((PropTag::new(0x0057, pt::BOOLEAN), b(to_me)));
    props.push((PropTag::new(0x0058, pt::BOOLEAN), b(cc_me)));
    props.push((PropTag::new(0x0059, pt::BOOLEAN), b(recip_me)));
    if mime::header_value(raw, "disposition-notification-to").is_some_and(|v| !mime::addresses_in(&v).is_empty()) {
        props.push((PropTag::new(0x0029, pt::BOOLEAN), b(true)));
    }
    if mime::header_value(raw, "return-receipt-to").is_some_and(|v| !mime::addresses_in(&v).is_empty()) {
        props.push((PropTag::new(0x0023, pt::BOOLEAN), b(true)));
    }
    // The flag status (flagged) and the flag request text (a named property).
    if let Some(flag) = mime::header_value(raw, "x-message-flag") {
        props.push((PropTag::new(0x1090, pt::LONG), PropValue::I32(2)));
        named.push((NamedProp::FlagRequest, PropValue::Unicode(flag)));
    }
    let words = rule_message::keywords(raw);
    if !words.is_empty() {
        named.push((NamedProp::Keywords, PropValue::MvUnicode(words)));
    }
    named.push((NamedProp::IsSigned, PropValue::Bool(rule_message::is_signed(&class))));
    named.push((NamedProp::IsReadReceipt, PropValue::Bool(rule_message::is_read_receipt(&class))));
    let has_att = m.attachments().len() > 0;
    props.push((PropTag::new(0x0E1B, pt::BOOLEAN), b(has_att)));
    props.push((PropTag::new(0x0E07, pt::LONG), PropValue::I32(if has_att { 0x10 } else { 0 })));
    for part in m.attachments() {
        let name = part.attachment_name().unwrap_or_default();
        attachments.push(vec![u(0x3707, name), u(0x3001, name), (PropTag::new(0x0E20, pt::LONG), PropValue::I32(part.raw_body().len() as i32))]);
    }
    props.push(u(0x001A, &class));
    Msg { props, recipients, attachments, named }
}

/// What the directory knows about the message's sender and recipients (`RuleUtil.IsSameUser`: the `legacyExchangeDN`
/// and the proxy addresses of the recipient an address resolves to). Outlook writes the `EX:` search key of an address
/// book entry into a "from" or "sent to" condition; the delivery stamps the `SMTP:` key of the address.
async fn address_directory(state: &AppState, msg: &Msg) -> AddressDirectory {
    let mut dir = AddressDirectory::default();
    let keys = msg.props.iter().filter(|(t, _)| t.id() == 0x0C1D).chain(msg.recipients.iter().flatten().filter(|(t, _)| t.id() == 0x300B));
    let mut seen = HashSet::new();
    for (_, v) in keys.take(64) {
        let PropValue::Binary(key) = v else { continue };
        let text = String::from_utf8_lossy(key);
        let Some(addr) = text.trim_end_matches('\0').strip_prefix("SMTP:") else { continue };
        if !seen.insert(addr.to_ascii_lowercase()) {
            continue;
        }
        let Ok(Some(who)) = delivery::lookup_account(state, addr).await else { continue };
        let Ok(mut ids) = delivery::account_addresses(state, &who).await else { continue };
        let dn = ex_core::ids::legacy_dn(&who.primary_address);
        ids.push(dn.clone());
        dir.insert(addr, ids);
        dir.set_legacy_dn(addr, &dn);
    }
    dir
}

/// The address book entry ids of the internal sender and recipients (`PidTagSenderEntryId`,
/// `PidTagSentRepresentingEntryId`, the recipient's `PidTagEntryId`). An external address has a one-off SMTP entry id,
/// which is a member of no list (`RuleUtil.GetLegacyProxyAddress` takes only `EX` addresses), so none is supplied.
fn add_entry_ids(msg: &mut Msg, dir: &AddressDirectory) {
    let entry = |addr: &str| dir.legacy_dn(addr).map(|dn| PropValue::Binary(ex_rules::ids::address_book_entry_id(dn)));
    let sender = msg.props.iter().find_map(|(t, v)| match v {
        PropValue::Unicode(a) if t.id() == 0x0C1F => Some(a.clone()),
        _ => None,
    });
    if let Some(id) = sender.as_deref().and_then(entry) {
        for tag in [0x0C19, 0x0041] {
            msg.props.push((PropTag::new(tag, pt::BINARY), id.clone()));
        }
    }
    for row in &mut msg.recipients {
        let addr = row.iter().find_map(|(t, v)| match v {
            PropValue::Unicode(a) if t.id() == 0x39FE => Some(a.clone()),
            _ => None,
        });
        if let Some(id) = addr.as_deref().and_then(entry) {
            row.push((PropTag::new(0x0FFF, pt::BINARY), id));
        }
    }
}

/// The address of a group: its own, else its handle in the first domain (as the address book shows it).
fn group_address(g: &ex_store::Group, state: &AppState) -> String {
    g.address.clone().unwrap_or_else(|| format!("{}@{}", g.name, state.default_domain().as_deref().unwrap_or("localhost")))
}

/// Resolves the distribution lists the rules of a folder test membership of (`RELOP_MEMBER_OF_DL`): the list's legacy
/// DNs and the legacy DNs of everyone in it, nested lists included. A list the directory does not know stays unknown.
async fn add_groups(state: &AppState, dir: &mut AddressDirectory, rows: &[ex_store::RuleRow]) {
    let mut wanted: Vec<String> = Vec::new();
    for c in rows.iter().filter(|r| r.state & rule::state::ENABLED != 0).filter_map(|r| r.condition.as_deref()) {
        if let Ok(r) = ex_rules::restrict::Restriction::read(&mut ex_rules::wire::Reader::new(c)) {
            r.member_of_groups(&mut wanted);
        }
    }
    wanted.retain(|dn| !dir.has_group(dn));
    wanted.truncate(64);
    if wanted.is_empty() {
        return;
    }
    let Ok(snap) = crate::route::directory(state).snapshot().await else { return };
    for g in snap.groups() {
        let address = group_address(g, state);
        let dns: Vec<String> = std::iter::once(address.clone()).chain(snap.group_aliases(g.id).iter().cloned()).map(|a| ex_core::ids::legacy_dn(&a)).collect();
        if !dns.iter().any(|d| wanted.iter().any(|w| w.eq_ignore_ascii_case(d))) {
            continue;
        }
        let exp = snap.expand_group(g.id);
        let mut members: Vec<String> = Vec::new();
        for a in exp.accounts.iter().filter_map(|id| snap.account(*id)).filter(|a| a.kind != ex_store::AccountKind::Public) {
            members.extend(std::iter::once(&a.address).chain(a.aliases.iter()).map(|x| ex_core::ids::legacy_dn(x)));
        }
        // A member list is a member too (`IsMemberOf` compares the nested group's guid with the recipient's).
        for n in exp.groups.iter().filter(|n| **n != g.id).filter_map(|n| snap.group(*n)) {
            members.extend(std::iter::once(group_address(n, state)).chain(snap.group_aliases(n.id).iter().cloned()).map(|x| ex_core::ids::legacy_dn(&x)));
        }
        dir.insert_group(&dns, members);
    }
}

fn facts_of(raw: &[u8], class: &str, from_self: bool, looped: bool) -> MessageFacts {
    let suppress = mime::header_value(raw, "x-auto-response-suppress").map(|v| v.to_ascii_lowercase()).unwrap_or_default();
    MessageFacts {
        is_report: class.starts_with("REPORT."),
        is_private: mime::header_value(raw, "sensitivity").is_some_and(|v| v.trim().eq_ignore_ascii_case("private")),
        auto_reply_suppressed: suppress.contains("all") || suppress.contains("autoreply") || suppress.contains("oof"),
        from_self,
        looped,
        // The OOF bit alone (All sets every bit).
        oof_suppressed: suppress.split([',', ' ', ';', '\t']).any(|t| matches!(t, "all" | "oof" | "16" | "-1")),
        no_oof_class: [
            "IPM.NOTE.RULES.EXTERNALOOFTEMPLATE.MICROSOFT",
            "IPM.NOTE.RULES.OOFTEMPLATE.MICROSOFT",
            "IPM.OUTLOOK.RECALL",
            "IPM.RECALL.REPORT.FAILURE",
            "IPM.RECALL.REPORT.SUCCESS",
        ]
        .iter()
        .any(|c| is_of_class(class, c)),
        no_sender: sender_address(raw).is_none(),
    }
}

/// `ResolverMessage.GetMessageType`: a class that starts with `IPM.Note.Rules.ReplyTemplate.` is an automatic reply.
fn is_rule_reply_class(class: &str) -> bool {
    class.get(..29).is_some_and(|p| p.eq_ignore_ascii_case("IPM.Note.Rules.ReplyTemplate."))
}

/// `ObjectClass.IsOfClass`: the class or a subclass of it, ignoring case (`upper` is upper case).
fn is_of_class(class: &str, upper: &str) -> bool {
    let c = class.to_ascii_uppercase();
    c == upper || c.strip_prefix(upper).is_some_and(|r| r.starts_with('.'))
}

/// The address an automatic reply goes to: the Sender header, else From (never Reply-To or the envelope sender).
fn sender_address(raw: &[u8]) -> Option<String> {
    ["sender", "from"].into_iter().find_map(|h| mime::header_value(raw, h).and_then(|v| mime::addresses_in(&v).into_iter().next())).filter(|a| crate::session::valid_address(a))
}

/// Rewrites `raw` for an OP_TAG of importance or sensitivity (the headers the item is promoted from).
fn set_header(raw: &[u8], name: &str, value: &str) -> Vec<u8> {
    let mut out = format!("{name}: {value}\r\n").into_bytes();
    out.extend_from_slice(&mime::remove_header(raw, name));
    out
}

const NAMED_KEYWORDS: &str = "Keywords";
const PS_PUBLIC_STRINGS: uuid::Uuid = uuid::Uuid::from_u128(0x0002_0329_0000_0000_c000_0000_0000_0046);

/// Evaluates the rules for a message delivered to `account`; on any failure the message is simply delivered to the Inbox.
pub async fn plan(state: &AppState, account: &Account, envelope_sender: &str, raw: &[u8], history: &[u8]) -> Plan {
    let inbox = match state.store.folder_by_role(account.id, FolderRole::Inbox).await {
        Ok(f) => f.id,
        Err(_) => return Plan { folder: 0, raw: raw.to_vec(), flags: Flags::default(), keywords: vec![], copies: vec![], dropped: false, bounce: None, jobs: vec![], replies: vec![], send_nrn: false, history: history.to_vec(), own: false },
    };
    let mut plan = Plan { folder: inbox, raw: raw.to_vec(), flags: Flags::default(), keywords: vec![], copies: vec![], dropped: false, bounce: None, jobs: vec![], replies: vec![], send_nrn: false, history: history.to_vec(), own: false };
    if let Err(e) = evaluate(state, account, envelope_sender, raw, &mut plan).await {
        tracing::warn!(error = %e, account = account.id, "evaluating inbox rules failed; delivering to the Inbox");
        plan = Plan { folder: inbox, raw: raw.to_vec(), flags: Flags::default(), keywords: vec![], copies: vec![], dropped: false, bounce: None, jobs: vec![], replies: vec![], send_nrn: false, history: history.to_vec(), own: false };
    }
    plan
}

async fn evaluate(state: &AppState, account: &Account, envelope_sender: &str, raw: &[u8], plan: &mut Plan) -> ex_store::Result<()> {
    let mine = delivery::account_addresses(state, account).await?;
    let mut msg = message_props(raw, &mine);
    let sender = envelope_sender.trim().trim_matches(['<', '>']);
    let class = match msg.get(PropTag::new(0x001A, pt::UNICODE)) {
        Some(PropValue::Unicode(c)) => c,
        _ => "IPM.Note".into(),
    };
    let x_loop = mime::header_values(raw, crate::autoreply::LOOP_HEADER);
    let looped = eval::is_loop(&x_loop, &account.primary_address);
    let from_self = mine.iter().any(|a| a.eq_ignore_ascii_case(sender));
    let facts = facts_of(raw, &class, from_self, looped);
    let folders: HashSet<i64> = state.store.folders(account.id).await?.into_iter().map(|f| f.id).collect();
    let exists = |f: i64| folders.contains(&f);
    let scl = mime::header_value(raw, "x-ms-exchange-organization-scl").and_then(|v| v.trim().parse::<i32>().ok());
    let upper = class.to_ascii_uppercase();
    let mut ctx = EvalContext {
        deleted_items: state.store.folder_by_role(account.id, FolderRole::DeletedItems).await.ok().map(|f| f.id),
        is_dsn: Some(upper.starts_with("REPORT.") && (upper.ends_with(".NDR") || upper.ends_with(".DR") || upper.contains(".NDR."))),
        // X.400 `Alternate-Recipient: prohibited` is what promotes to PidTagRecipientReassignmentProhibited.
        reassignment_prohibited: mime::header_value(raw, "alternate-recipient").is_some_and(|v| v.trim().eq_ignore_ascii_case("prohibited")),
        approval_message: upper.starts_with("IPM.NOTE.MICROSOFT.APPROVAL"),
        x_loop_count: x_loop.len(),
        forwardee_limit: None,
        // `DeleteWorkItem` sends a not-read notification when the sender asked for a read receipt.
        nrn_possible: crate::receipts::delivery_flags(raw).contains(Flags::NOT_READ_RECEIPT_PENDING),
        junk_rules: vec![],
        safe_message: scl == Some(-1),
        // There is no per-mailbox transport-agent bypass setting here (`TransportAgentsSnapshot.BypassJunkMailRule`).
        bypass_junk: false,
    };
    let identity = MailboxIdentity::new(account.id, &account.primary_address, &account.display_name, &state.config.hostname);
    let is_oof = match state.store.get_config(account.id, ex_pim::OOF_KEY).await? {
        Some(v) => ex_pim::Oof::from_props(&v).is_active(Utc::now()),
        None => false,
    };
    let mut directory = address_directory(state, &msg).await;
    add_entry_ids(&mut msg, &directory);
    attach_named(state, account.id, &mut msg).await;
    let mut visited = HashSet::new();
    let mut folder = plan.folder;
    loop {
        visited.insert(folder);
        let rows = state.store.rules(account.id, folder).await?;
        if rows.is_empty() {
            break;
        }
        let inputs: Vec<RuleInput> = rows.iter().map(|r| RuleInput { id: r.id, name: r.name.clone(), state: r.state, condition: r.condition.clone(), actions: r.actions.clone() }).collect();
        add_groups(state, &mut directory, &rows).await;
        ctx.junk_rules = rows.iter().filter(|r| r.provider == "JunkEmailRule").map(|r| r.id).collect();
        // `ShouldSkipMoveRule` is set only by the meeting message and teamspace
        // delivery agents, which choose the folder; neither does here. `MessageContext.CompareSingleValue` compares
        // sender search keys as addresses through the directory (`RuleUtil.IsSameUser`).
        let extras = RuleExtras { mailbox_guid: Some(identity.mailbox_guid.to_bytes_le()), rule_history: plan.history.clone(), compare_addresses: true, directory: Some(directory.clone()), is_oof, ..Default::default() };
        let out = eval::evaluate_folder_full(folder, &inputs, &msg, &facts, &exists, &ctx, &extras);
        for (id, st) in &out.in_error {
            let _ = state.store.set_rule_state(account.id, folder, *id, *st).await;
        }
        for rec in &out.errors {
            let provider = rows.iter().find(|r| r.id == rec.rule_id).map(|r| r.provider.as_str()).unwrap_or_default();
            if let Err(e) = save_deferred_error(state, account.id, &identity, folder, provider, rec).await {
                tracing::warn!(error = %e, rule = rec.rule_id, account = account.id, "saving the deferred error message failed");
            }
        }
        for c in &out.copies {
            if !plan.copies.contains(c) {
                plan.copies.push(*c);
            }
        }
        plan.send_nrn |= out.send_nrn;
        plan.flags = if out.mark_read { plan.flags.with(Flags::SEEN) } else { plan.flags };
        for (tag, v) in &out.tags {
            apply_tag(state, account.id, plan, *tag, v).await;
        }
        plan.jobs.extend(out.forwards);
        plan.replies.extend(out.replies);
        match out.fate {
            Fate::Stay => break,
            Fate::Drop => {
                plan.dropped = true;
                break;
            }
            Fate::Bounce(c) => {
                plan.bounce = Some(c);
                break;
            }
            Fate::Move(t) => {
                plan.folder = t;
                // The rules of the new folder run too, unless the folder was visited before (loop).
                if visited.contains(&t) {
                    break;
                }
                folder = t;
            }
        }
    }
    let fin = plan.folder;
    plan.copies.retain(|c| *c != fin);
    Ok(())
}

/// A rule that went into error: the deferred error message in the Deferred Action folder.
async fn save_deferred_error(state: &AppState, account: i64, identity: &MailboxIdentity, folder: i64, provider: &str, rec: &RuleErrorRecord) -> ex_store::Result<()> {
    use ex_rules::props::Style;
    let folder_row = state.store.special_folder(account, "deferredaction").await?;
    let blob = |id: u16, v: PropValue| {
        let mut w = ex_rules::wire::Writer::new();
        v.write(&mut w, Style::Nspi);
        ex_store::PropBlob { tag: PropTag::new(id, v.ptype()).0, value: w.into_vec() }
    };
    let overlay = vec![
        blob(limits::PID_RULE_FOLDER_ENTRY_ID, PropValue::Binary(identity.folder_entry_id(fid_for_folder_row(folder)))),
        blob(rule::RULE_ID, PropValue::I64(rec.rule_id)),
        blob(limits::PID_RULE_ACTION_TYPE, PropValue::I32(i32::from(rec.action_type))),
        blob(limits::PID_RULE_ACTION_NUMBER, PropValue::I32(rec.action_index)),
        blob(limits::PID_RULE_ERROR, PropValue::I32(rec.error.code())),
        blob(rule::RULE_PROVIDER, PropValue::Unicode(provider.to_owned())),
    ];
    let new = ex_store::NewMessage { item_class: limits::DEFERRED_ERROR_CLASS.into(), props: serde_json::json!({}), overlay, ..Default::default() };
    state.store.create_message(account, folder_row.id, new).await.map(|_| ())
}

/// The rule history of the message. on its stored copy.
pub async fn save_history(state: &AppState, account: i64, item: i64, history: &[u8]) {
    if history.is_empty() {
        return;
    }
    let mut w = ex_rules::wire::Writer::new();
    PropValue::Binary(history.to_vec()).write(&mut w, ex_rules::props::Style::Nspi);
    let blob = ex_store::PropBlob { tag: PropTag::new(RULE_TRIGGER_HISTORY, pt::BINARY).0, value: w.into_vec() };
    if let Err(e) = state.store.set_item_overlay(account, item, &[blob], &[]).await {
        tracing::warn!(error = %e, account, "saving the rule history failed");
    }
}

/// PidTagRuleTriggerHistory (`ItemSchema.RuleTriggerHistory`).
const RULE_TRIGGER_HISTORY: u16 = 0x3FF2;

/// OP_TAG: importance, sensitivity, the flag and categories.
async fn apply_tag(state: &AppState, account: i64, plan: &mut Plan, tag: PropTag, v: &PropValue) {
    match (tag.id(), v) {
        (0x0017, PropValue::I32(n)) => {
            let h = match n {
                0 => "low",
                2 => "high",
                _ => "normal",
            };
            plan.raw = set_header(&plan.raw, "Importance", h);
        }
        (0x0036, PropValue::I32(n)) => {
            let h = match n {
                1 => "Personal",
                2 => "Private",
                3 => "Company-Confidential",
                _ => "Normal",
            };
            plan.raw = set_header(&plan.raw, "Sensitivity", h);
        }
        // PidTagFlagStatus: TagWorkItem assigns the value; 2 (Flagged) sets the flag, 0/1 clear it.
        (0x1090, PropValue::I32(n)) => plan.flags = plan.flags.with_follow_up(*n),
        (id, PropValue::MvUnicode(list)) if id >= 0x8000 => {
            let key = ex_store::NamedPropKey::Name { guid: PS_PUBLIC_STRINGS, name: NAMED_KEYWORDS.into() };
            if state.store.named_property_names(account, &[id]).await.ok().and_then(|n| n.into_iter().next().flatten()) == Some(key) {
                for c in list {
                    if !c.is_empty() && !plan.keywords.contains(c) {
                        plan.keywords.push(c.clone());
                    }
                }
            }
        }
        _ => {}
    }
}

/// The SMTP addresses a forward/delegate action names.
fn recipient_addresses(rows: &[rule::RuleRecipient]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for row in rows {
        let pick = |id: u16| {
            row.iter().find_map(|(t, v)| match v {
                PropValue::Unicode(s) if t.id() == id && s.contains('@') => Some(s.clone()),
                PropValue::Str8(b) if t.id() == id && b.contains(&b'@') => Some(String::from_utf8_lossy(b).into_owned()),
                _ => None,
            })
        };
        if let Some(a) = pick(0x39FE).or_else(|| pick(0x3003)).or_else(|| pick(0x6001))
            && crate::session::valid_address(&a)
            && !out.iter().any(|x| x.eq_ignore_ascii_case(&a))
        {
            out.push(a);
        }
    }
    out
}

/// Carries out the forwards and replies after the message is stored (the `OnDeliveredMessage` stage work items).
pub async fn execute(state: &AppState, account: &Account, envelope_sender: &str, raw: &[u8], plan: &Plan, chain: &[String]) {
    if !plan.send_nrn && plan.jobs.is_empty() && plan.replies.is_empty() {
        return;
    }
    // Every message the agent submits gets the same stamps.
    let Some(agent) = crate::agent_loop::rules_agent(raw, chain, account.id) else { return };
    if plan.send_nrn
        && let Err(e) = crate::receipts::send_not_read_for(state, account, raw, agent.clone()).await
    {
        tracing::warn!(error = %e, account = account.id, "not-read notification failed");
    }
    for job in &plan.jobs {
        if let Err(e) = forward(state, account, raw, job, &agent, plan.own).await {
            tracing::warn!(error = %e, rule = %job.rule_name, account = account.id, "inbox rule forward failed");
        }
    }
    for job in &plan.replies {
        let done = if job.action.kind == rule::op::OOF_REPLY { oof_reply(state, account, raw, job, &agent).await } else { reply(state, account, envelope_sender, raw, job, &agent).await };
        if let Err(e) = done {
            tracing::warn!(error = %e, rule = %job.rule_name, account = account.id, "inbox rule reply failed");
        }
    }
}

fn plain_body(raw: &[u8]) -> String {
    mail_parser::MessageParser::default().parse(raw).and_then(|m| m.body_text(0).map(|b| b.into_owned())).unwrap_or_default()
}

fn header_one_line(raw: &[u8], name: &str) -> String {
    mime::header_value(raw, name).unwrap_or_default().replace(['\r', '\n'], " ")
}

/// OP_FORWARD / OP_DELEGATE. `own`: the message originates here (a redirect keeps its content and its From).
async fn forward(state: &AppState, account: &Account, raw: &[u8], job: &Job, agent: &AgentStamp, own: bool) -> anyhow::Result<()> {
    let ActionData::Recipients(rows) = &job.action.data else { return Ok(()) };
    let mut to = recipient_addresses(rows);
    let snap = crate::route::directory(state).snapshot().await?;
    if job.action.kind != rule::op::DELEGATE {
        // Nothing goes back to the original sender, and a redirect does not go to who redirected the message here.
        let mut skip: Vec<String> = crate::autoreply::message_sender(raw).into_iter().collect();
        if let Some(sender) = skip.first().and_then(|a| snap.account_for_address(a)).and_then(|id| snap.account(id)) {
            skip.push(sender.address.clone());
            skip.extend(sender.aliases.iter().cloned());
        }
        if job.action.flavor & FWD_PRESERVE_SENDER != 0 {
            skip.extend(mime::header_value(raw, "resent-from").map(|v| mime::addresses_in(&v)).unwrap_or_default());
        }
        to.retain(|a| !skip.iter().any(|s| s.eq_ignore_ascii_case(a)));
    }
    if to.is_empty() {
        return Ok(());
    }
    let owner = &account.primary_address;
    let loop_line = format!("{}: {owner}\r\n", crate::autoreply::LOOP_HEADER);
    let preserve = job.action.flavor & FWD_PRESERVE_SENDER != 0 || job.action.kind == rule::op::DELEGATE;
    // A forward, a forward as attachment and a redirect are auto-forwarded (the remote domain's AutoForwardEnabled
    // applies); a delegate's copy is not.
    let stamp = rule_stamp(job, raw, job.action.kind != rule::op::DELEGATE);
    let forwarding = delivery::Forwarding { auto_forwarded: job.action.kind != rule::op::DELEGATE, agent: agent.clone(), rule: Some(stamp.clone()), ..Default::default() };
    if preserve {
        // A redirect keeps the message and its sender; the envelope sender is the mailbox and the recipients are the rule's.
        let mut msg = format!("Resent-From: {owner}\r\n{loop_line}").into_bytes();
        // Not like. Ours keeps the message as it came, and with it the sender's DKIM signature.
        msg.extend_from_slice(raw);
        let inb = delivery::Inbound {
            helo: state.config.hostname.clone(),
            peer: None,
            local: None,
            tls: None,
            auth_as: Some(owner.clone()),
            stamps: delivery::Inbound::authenticated_stamps(),
            refused: vec![],
            quarantine: false,
            dsn: crate::dsn::Envelope::new(crate::dsn::Ret::Default, None, &state.config.hostname),
            arrived: Some(std::time::Instant::now()),
            client_proxied: false,
            store_submit: true,
            submission_hop: false,
            system: false,
            rule_history: job.rule_history.clone(),
            forwarding: delivery::Forwarding { own, ..forwarding },
        };
        let rcpts: Vec<delivery::Rcpt> = to.iter().map(|a| delivery::Rcpt::new(a)).collect();
        // Its own mail item in the tracking log: the redirect is not part of the original sender's delivery report
        let ids = crate::track::Ids { originating: true, ..crate::track::Ids::next() };
        crate::track::mailbox_rule(state, &ids, &msg, &msg, owner, &to, &stamp);
        crate::track::rule_received(state, &ids, &msg, owner, &to);
        return crate::track::CURRENT.scope(ids, Box::pin(delivery::deliver(state, &inb, owner, Some(account.id), &rcpts, &msg))).await;
    }
    // A forward is a new message from the mailbox owner that carries the original.
    let zone = mailbox_zone(state, account.id).await;
    let names = |a: &str| {
        let n = match snap.resolve(a)? {
            ex_directory::Recipient::Mailbox(m) => m.display_name,
            ex_directory::Recipient::Group(g) => g.display_name,
            ex_directory::Recipient::Contact { display_name, .. } => display_name,
            ex_directory::Recipient::PublicFolder { .. } => return None,
        };
        (!n.trim().is_empty()).then_some(n)
    };
    let options = crate::forward::Options { from_name: &account.display_name, from_address: owner, to: &to, zone: &zone, display_name: &names, now: Utc::now() };
    let composed = if job.action.flavor & FWD_AS_ATTACHMENT != 0 { None } else { crate::forward::forward(raw, &options) };
    // A message that cannot be parsed still goes out whole, as an attachment.
    let message = composed.unwrap_or_else(|| crate::forward::forward_as_attachment(raw, &options));
    crate::delivery::submit_with_history(state, account, &message, &to, job.rule_history.clone(), forwarding).await.map(|_| ()).map_err(|e| anyhow::anyhow!("{e}"))
}

/// What the tracking log says about the rule that generated a message from `original`; `forwards`: the action is
/// `OP_FORWARD` (a forward or a redirect).
fn rule_stamp(job: &Job, original: &[u8], forwards: bool) -> delivery::InboxRule {
    delivery::InboxRule {
        id: job.rule_id,
        forward_rule: forwards.then(|| job.rule_name.clone()),
        original_message_id: mime::header_value(original, "message-id").unwrap_or_default(),
    }
}

/// The time zone of the mailbox: the one its OWA options name, else the server's.
// Not ported: the zone Outlook stored (`TryFindOutlookTimeZone`).
pub async fn mailbox_zone(state: &AppState, account: i64) -> ex_cal::Zone {
    let option = async {
        let root = state.store.folder_by_role(account, FolderRole::Root).await.ok()?;
        let v = state.store.get_config(account, &format!("userconfig.{}.OWA.UserOptions", root.id)).await.ok()??;
        let entry = v["dictionary"].as_array()?.iter().find(|e| e["key"]["values"][0] == "timezone")?;
        ex_cal::Zone::resolve(entry["value"]["values"][0].as_str()?)
    };
    if let Some(z) = option.await {
        return z;
    }
    let local = std::fs::canonicalize("/etc/localtime").ok().and_then(|p| p.to_str()?.split_once("zoneinfo/").map(|(_, n)| n.to_owned()));
    local.and_then(|n| ex_cal::Zone::iana(&n)).unwrap_or_else(ex_cal::Zone::utc)
}

/// One writer of an account's OOF history at a time (Exchange locks the property stream, `OofHistory.TryInitialize`).
fn history_lock(account_id: i64) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    static LOCKS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<i64, std::sync::Arc<tokio::sync::Mutex<()>>>>> = std::sync::OnceLock::new();
    let mut m = LOCKS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    m.entry(account_id).or_default().clone()
}

/// Replaces the body of a built message: `Content-Type` and `Content-Transfer-Encoding` of its header and its body.
fn set_body(msg: &[u8], subtype: &str, text: &str) -> Vec<u8> {
    let at = msg.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(msg.len());
    let head = String::from_utf8_lossy(&msg[..at]);
    let mut out: String = head.split("\r\n").filter(|l| !l.to_ascii_lowercase().starts_with("content-type:") && !l.to_ascii_lowercase().starts_with("content-transfer-encoding:")).map(|l| format!("{l}\r\n")).collect();
    let crlf = text.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n");
    if crlf.is_ascii() && crlf.lines().all(|l| l.len() <= 900) {
        out.push_str(&format!("Content-Type: text/{subtype}; charset=utf-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\n{crlf}\r\n"));
    } else {
        let enc = base64::engine::general_purpose::STANDARD.encode(crlf.as_bytes());
        let wrapped: Vec<&str> = enc.as_bytes().chunks(76).map(|c| std::str::from_utf8(c).unwrap_or("")).collect();
        out.push_str(&format!("Content-Type: text/{subtype}; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n", wrapped.join("\r\n")));
    }
    out.into_bytes()
}

/// OP_OOF_REPLY: the template is sent to the sender, once per sender while the mailbox is out of office when the rule
/// keeps the OOF history.
/// Not ported: `LimitChecker.DoesExceedAutoReplyLimit` (the user's RecipientRateLimit throttling policy; exmail has no
/// such policy) and the template's item class / `OofReplyType` (they travel only in the MAPI message, not in MIME).
async fn oof_reply(state: &AppState, account: &Account, raw: &[u8], job: &Job, agent: &AgentStamp) -> anyhow::Result<()> {
    let ActionData::Reply { message, .. } = &job.action.data else { return Ok(()) };
    // `DetectLoop`: a message with exactly one X-Loop header is still answered.
    let x_loop = mime::header_values(raw, crate::autoreply::LOOP_HEADER);
    let mine = delivery::account_addresses(state, account).await?;
    let detected = x_loop.len() >= 3 || x_loop.iter().any(|v| v.len() >= 1000 || mine.iter().any(|a| v.trim().eq_ignore_ascii_case(a)));
    if detected && x_loop.len() != 1 {
        return Ok(());
    }
    let Some(sender) = sender_address(raw) else { return Ok(()) };
    let Some(row) = ex_rules::ids::item_from_mid(*message) else { return Ok(()) };
    let lock = history_lock(account.id);
    let _guard = lock.lock().await;
    let mut history = None;
    let mut ids = None;
    if job.rule_state & rule::state::KEEP_OOF_HISTORY != 0
        && let Some((h, folder)) = ex_pim::OofHistory::load(&state.store, account.id).await
    {
        let guid = MailboxIdentity::new(account.id, &account.primary_address, &account.display_name, &state.config.hostname).mailbox_guid.to_bytes_le();
        ids = Some((ex_pim::oof_history::ascii(&sender), limits::rule_gid(&guid, job.rule_id).to_vec()));
        history = Some((h, folder));
    }
    if let (Some((h, _)), Some((who, rid))) = (history.as_mut(), &ids) {
        // A mailbox that is not out of office does not stop the reply (`IsMailboxOof` gates only `ShouldSendOofReply`).
        let oof = match state.store.get_config(account.id, ex_pim::OOF_KEY).await? {
            Some(v) => ex_pim::Oof::from_props(&v).is_active(Utc::now()),
            None => false,
        };
        let approval = mail_parser::MessageParser::default().parse(raw).is_some_and(|m| is_of_class(&rule_message::message_class(raw, &m), "IPM.NOTE.MICROSOFT.APPROVAL.REQUEST"));
        if oof && !h.should_send(who, rid) && !approval {
            return Ok(());
        }
    }
    let item = state.store.item(account.id, row).await?;
    let template = load_template(state, account.id, &item).await?;
    let now = Utc::now();
    let mut out = crate::autoreply::build_oof_reply(&account.display_name, &account.primary_address, &sender, raw, "", now);
    out = match &template.html {
        Some(html) => set_body(&out, "html", html),
        None => set_body(&out, "plain", &template.text),
    };
    // `ResolverMessage.GetMessageType`: `IPM.Note.Rules.OofTemplate.*` is an internal OOF (OofReplyType 2, the default;
    // the legacy type does not travel in MIME), `IPM.Note.Rules.ExternalOofTemplate.*` an external one.
    let class = item.item_class.to_ascii_lowercase();
    let msg_type = if class.starts_with("ipm.note.rules.externaloof") { Some(delivery::MsgType::ExternalOof) } else if class.starts_with("ipm.note.rules.ooftemplate.") { Some(delivery::MsgType::InternalOof) } else { None };
    let sent = crate::delivery::submit_with_history(state, account, &out, std::slice::from_ref(&sender), job.rule_history.clone(), delivery::Forwarding { msg_type, agent: agent.clone(), rule: Some(rule_stamp(job, raw, false)), ..Default::default() }).await.map(|_| ()).map_err(|e| anyhow::anyhow!("{e}"));
    if sent.is_ok()
        && let (Some((h, folder)), Some((who, rid))) = (history.as_mut(), &ids)
    {
        h.append(who, rid);
        h.save(&state.store, account.id, *folder).await?;
    }
    sent
}

/// OP_REPLY: the template message is sent to the sender.
async fn reply(state: &AppState, account: &Account, envelope_sender: &str, raw: &[u8], job: &Job, agent: &AgentStamp) -> anyhow::Result<()> {
    let ActionData::Reply { message, .. } = &job.action.data else { return Ok(()) };
    let sender = envelope_sender.trim().trim_matches(['<', '>']);
    let reply_to = mime::header_value(raw, "reply-to").and_then(|v| mime::addresses_in(&v).into_iter().next()).unwrap_or_else(|| sender.to_owned());
    if reply_to.is_empty() || !crate::session::valid_address(&reply_to) {
        return Ok(());
    }
    let Some(row) = ex_rules::ids::item_from_mid(*message) else { return Ok(()) };
    let item = state.store.item(account.id, row).await?;
    let template = load_template(state, account.id, &item).await?;
    let mut to = Vec::new();
    if job.action.flavor & REPLY_DO_NOT_SEND_TO_ORIGINATOR == 0 {
        to.push(reply_to);
    }
    to.extend(template.to.iter().cloned());
    let mut seen = HashSet::new();
    to.retain(|a| seen.insert(a.to_ascii_lowercase()));
    if to.is_empty() && template.cc.is_empty() && template.bcc.is_empty() {
        return Ok(());
    }
    let header_to = to.clone();
    let mut envelope = to.clone();
    envelope.extend(template.cc.iter().chain(&template.bcc).cloned());
    let first = envelope[0].clone();
    let mut out = crate::autoreply::build_reply(&account.display_name, &account.primary_address, &first, raw, &template.text);
    out = set_recipient_headers(&out, &header_to, &template.cc);
    // The reply carries the template's subject rather than "Automatic reply: ...".
    let text = String::from_utf8_lossy(&out).into_owned();
    if let Some(i) = text.find("Subject: ") {
        let end = text[i..].find("\r\n").map_or(text.len(), |e| i + e);
        let fixed = format!("{}Subject: {}{}", &text[..i], template.subject, &text[end..]);
        out = fixed.into_bytes();
    }
    if let Some(html) = &template.html {
        let text = String::from_utf8_lossy(&out).into_owned();
        if let Some(i) = text.find("Content-Type: text/plain") {
            let enc = base64::engine::general_purpose::STANDARD.encode(html.as_bytes());
            let wrapped: Vec<&str> = enc.as_bytes().chunks(76).map(|c| std::str::from_utf8(c).unwrap_or("")).collect();
            out = format!("{}Content-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n", &text[..i], wrapped.join("\r\n")).into_bytes();
        }
    }
    if !template.attachments.is_empty() {
        out = with_attachments(&out, &template.attachments);
    }
    // The reply takes the template's class (`RuleReplyCreation.UpdateNewItemProperties`); the categorizer treats an
    // `IPM.Note.Rules.ReplyTemplate.*` message as an automatic reply (`ResolverMessage.GetMessageType` -> AutoReply,
    // gated by the remote domain's AutoReplyEnabled). A stock reply's template is IPM.Note (`CreateStockReply`).
    let auto_reply = job.action.flavor & rule::REPLY_STOCK_TEMPLATE == 0 && is_rule_reply_class(&item.item_class);
    let forwarding = delivery::Forwarding { msg_type: auto_reply.then_some(delivery::MsgType::AutoReply), agent: agent.clone(), rule: Some(rule_stamp(job, raw, false)), ..Default::default() };
    crate::delivery::submit_with_history(state, account, &out, &envelope, job.rule_history.clone(), forwarding).await.map(|_| ()).map_err(|e| anyhow::anyhow!("{e}"))
}

/// Sets the To and Cc headers of a built message (Bcc recipients are in the envelope only).
fn set_recipient_headers(msg: &[u8], to: &[String], cc: &[String]) -> Vec<u8> {
    let at = msg.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(msg.len());
    let head = String::from_utf8_lossy(&msg[..at]).into_owned();
    let mut out = String::new();
    for l in head.split("\r\n") {
        if l.to_ascii_lowercase().starts_with("to:") {
            if !to.is_empty() {
                out.push_str(&format!("To: {}\r\n", to.iter().map(|a| format!("<{a}>")).collect::<Vec<_>>().join(", ")));
            }
            if !cc.is_empty() {
                out.push_str(&format!("Cc: {}\r\n", cc.iter().map(|a| format!("<{a}>")).collect::<Vec<_>>().join(", ")));
            }
        } else {
            out.push_str(l);
            out.push_str("\r\n");
        }
    }
    let mut bytes = out.into_bytes();
    bytes.truncate(bytes.len().saturating_sub(2));
    bytes.extend_from_slice(&msg[at.min(msg.len())..]);
    bytes
}

/// Wraps a single-part message and the attachments into multipart/mixed.
fn with_attachments(msg: &[u8], attachments: &[ex_store::AssociatedAttachment]) -> Vec<u8> {
    let at = msg.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(msg.len());
    let head = String::from_utf8_lossy(&msg[..at]).into_owned();
    let body = msg.get(at + 4..).unwrap_or_default();
    let boundary = format!("=_rule_{}", uuid::Uuid::new_v4().simple());
    let (mut top, mut part) = (String::new(), String::new());
    for l in head.split("\r\n") {
        let low = l.to_ascii_lowercase();
        if low.starts_with("content-type:") || low.starts_with("content-transfer-encoding:") || low.starts_with("mime-version:") {
            if !low.starts_with("mime-version:") {
                part.push_str(&format!("{l}\r\n"));
            }
        } else {
            top.push_str(&format!("{l}\r\n"));
        }
    }
    top.push_str(&format!("MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n--{boundary}\r\n{part}\r\n"));
    let mut out = top.into_bytes();
    out.extend_from_slice(body);
    for a in attachments {
        let name = a.file_name.replace(['"', '\\', '\r', '\n'], "");
        let ctype = if a.content_type.is_ascii() && !a.content_type.contains(['\r', '\n']) { a.content_type.as_str() } else { "application/octet-stream" };
        let enc = base64::engine::general_purpose::STANDARD.encode(&a.data);
        let wrapped: Vec<&str> = enc.as_bytes().chunks(76).map(|c| std::str::from_utf8(c).unwrap_or("")).collect();
        out.extend_from_slice(format!("\r\n--{boundary}\r\nContent-Type: {ctype}; name=\"{name}\"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"{name}\"\r\n\r\n{}", wrapped.join("\r\n")).as_bytes());
    }
    out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    out
}

/// What a reply template contributes to the reply.
struct Template {
    /// The subject as a header value (encoded when it is not ASCII).
    subject: String,
    text: String,
    html: Option<String>,
    to: Vec<String>,
    cc: Vec<String>,
    bcc: Vec<String>,
    attachments: Vec<ex_store::AssociatedAttachment>,
}

fn header_subject(s: &str) -> String {
    let clean: String = s.chars().filter(|c| !c.is_control()).collect();
    if clean.is_ascii() { clean } else { format!("=?utf-8?B?{}?=", base64::engine::general_purpose::STANDARD.encode(clean.as_bytes())) }
}

/// Reads the template message: its MIME when it has one (migrated templates), else the properties the MAPI client saved.
async fn load_template(state: &AppState, account_id: i64, item: &ex_store::Item) -> anyhow::Result<Template> {
    if item.blob.is_some() {
        let template = state.store.item_content(item).await?;
        let to = mime::header_value(&template, "to").map(|v| mime::addresses_in(&v)).unwrap_or_default();
        return Ok(Template { subject: header_one_line(&template, "subject"), text: plain_body(&template), html: None, to, cc: vec![], bcc: vec![], attachments: vec![] });
    }
    use ex_rules::props::{PropTag, PropValue, Style};
    let mut text = None;
    let mut html = None;
    let mut rtf = None;
    for b in state.store.item_overlay(account_id, item.id).await? {
        let tag = PropTag(b.tag);
        let Ok(v) = PropValue::read(&mut ex_rules::wire::Reader::new(&b.value), tag.ptype(), Style::Nspi) else { continue };
        match (tag.id(), v) {
            (0x1000, PropValue::Unicode(s)) => text = Some(s),
            (0x1000, PropValue::Str8(b)) => text = Some(b.iter().map(|c| char::from(*c)).collect()),
            (0x1013, PropValue::Binary(b)) => html = Some(crate::template_body::html_text(&b)),
            (0x1009, PropValue::Binary(b)) => rtf = crate::template_body::rtf_decompress(&b),
            _ => {}
        }
    }
    // The body in the format the message stores: HTML, else RTF (HTML when it encapsulates HTML), else plain text.
    let (mut text, mut html) = (text.unwrap_or_default(), html);
    if html.is_none()
        && let Some(rtf) = rtf
    {
        match crate::template_body::rtf_body(&rtf) {
            (true, h) => html = Some(h),
            (false, t) => text = t,
        }
    }
    if let Some(h) = &html
        && text.is_empty()
    {
        text = html_to_text(h);
    }
    let content = ex_store::associated_content(item);
    let of = |k: u8| content.recipients.iter().filter(|r| r.kind == k).map(|r| r.email.clone()).filter(|a| crate::session::valid_address(a)).collect::<Vec<_>>();
    Ok(Template { subject: header_subject(&item.subject), text, html, to: of(1), cc: of(2), bcc: of(3), attachments: content.attachments })
}

/// The text of an HTML body (tags dropped, entities of the usual few decoded), for the plain text of a reply.
fn html_to_text(h: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in h.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_properties_cover_what_rule_conditions_read() {
        let raw = b"From: \"Ann\" <ann@example.org>\r\nTo: me@example.test, you@example.test\r\nCc: cc@example.test\r\nSubject: Weekly Report\r\nImportance: high\r\nContent-Type: text/plain\r\n\r\nbody text\r\n";
        let m = message_props(raw, &["me@example.test".to_string()]);
        let b = |id| matches!(m.get(PropTag::new(id, pt::BOOLEAN)), Some(PropValue::Bool(true)));
        assert!(b(0x0057) && b(0x0059) && !b(0x0058) && !b(0x0E1B));
        assert_eq!(m.get(PropTag::new(0x0017, pt::LONG)), Some(PropValue::I32(2)));
        assert_eq!(m.get(PropTag::new(0x0C1F, pt::UNICODE)), Some(PropValue::Unicode("ann@example.org".into())));
        assert_eq!(m.get(PropTag::new(0x0C1D, pt::BINARY)), Some(PropValue::Binary(b"SMTP:ANN@EXAMPLE.ORG\0".to_vec())));
        assert_eq!(m.sub_objects(0x0E12).len(), 3);
        assert!(matches!(m.get(PropTag::new(0x1000, pt::UNICODE)), Some(PropValue::Unicode(s)) if s.contains("body text")));
    }

    fn props(raw: &str, mine: &[&str]) -> Msg {
        let mine: Vec<String> = mine.iter().map(|s| (*s).to_owned()).collect();
        message_props(raw.replace('\n', "\r\n").as_bytes(), &mine)
    }
    fn flag(m: &Msg, id: u16) -> Option<bool> {
        match m.get(PropTag::new(id, pt::BOOLEAN)) {
            Some(PropValue::Bool(b)) => Some(b),
            _ => None,
        }
    }

    #[test]
    fn to_me_cc_me_and_recipient_me_follow_the_first_recipient_the_owner_is() {
        let hdr = |to: &str, cc: &str, bcc: &str| format!("From: a@x.test\nTo: {to}\nCc: {cc}\nBcc: {bcc}\nSubject: s\n\nb\n");
        let kinds = |m: &Msg| (flag(m, 0x0057), flag(m, 0x0058), flag(m, 0x0059));
        let me = ["me@x.test"];
        assert_eq!(kinds(&props(&hdr("me@x.test", "o@x.test", "b@x.test"), &me)), (Some(true), Some(false), Some(true)));
        assert_eq!(kinds(&props(&hdr("o@x.test", "me@x.test", "b@x.test"), &me)), (Some(false), Some(true), Some(true)));
        // Both To and Cc: the first one in the collection decides (To), CcMe stays false.
        assert_eq!(kinds(&props(&hdr("me@x.test", "me@x.test", "b@x.test"), &me)), (Some(true), Some(false), Some(true)));
        // Bcc counts for RecipMe only.
        assert_eq!(kinds(&props(&hdr("o@x.test", "p@x.test", "me@x.test"), &me)), (Some(false), Some(false), Some(true)));
        // Not addressed at all (a list delivery): none.
        assert_eq!(kinds(&props(&hdr("o@x.test", "p@x.test", "b@x.test"), &me)), (Some(false), Some(false), Some(false)));
        // A report is always "to" the owner.
        let ndr = "Content-Type: multipart/report; report-type=delivery-status; boundary=b\nTo: o@x.test\n\n--b\nContent-Type: text/plain\n\nx\n--b\nContent-Type: message/delivery-status\n\nReporting-MTA: dns; x\n\nAction: failed\n\n--b--\n";
        assert_eq!(kinds(&props(ndr, &me)), (Some(true), Some(false), Some(true)));
    }

    /// "Sent only to me": ToMe, no other To name, no Cc (`Condition.SentOnlyToMeCondition`).
    #[test]
    fn display_to_and_cc_describe_the_other_recipients() {
        let m = props("From: a@x.test\nTo: me@x.test\nSubject: s\n\nb\n", &["me@x.test"]);
        assert_eq!(m.get(PropTag::new(0x0E04, pt::UNICODE)), Some(PropValue::Unicode("me@x.test".into())));
        assert_eq!(m.get(PropTag::new(0x0E03, pt::UNICODE)), Some(PropValue::Unicode(String::new())));
        let two = props("From: a@x.test\nTo: me@x.test, o@x.test\nSubject: s\n\nb\n", &["me@x.test"]);
        assert!(matches!(two.get(PropTag::new(0x0E04, pt::UNICODE)), Some(PropValue::Unicode(s)) if s.contains(';')));
    }

    #[test]
    fn a_sender_header_is_the_sender_and_from_is_the_sent_representing_address() {
        let m = props("From: Boss <boss@x.test>\nSender: Secretary <sec@x.test>\nSubject: s\n\nb\n", &[]);
        let key = |id| m.get(PropTag::new(id, pt::BINARY));
        assert_eq!(key(0x0C1D), Some(PropValue::Binary(b"SMTP:SEC@X.TEST\0".to_vec())));
        assert_eq!(key(0x003B), Some(PropValue::Binary(b"SMTP:BOSS@X.TEST\0".to_vec())));
        assert_eq!(m.get(PropTag::new(0x5D01, pt::UNICODE)), Some(PropValue::Unicode("sec@x.test".into())));
        // Without a Sender header both are the From address.
        let m = props("From: boss@x.test\nSubject: s\n\nb\n", &[]);
        assert_eq!(m.get(PropTag::new(0x0C1D, pt::BINARY)), m.get(PropTag::new(0x003B, pt::BINARY)));
    }

    #[test]
    fn flag_receipts_importance_sensitivity_size_and_class_are_promoted() {
        let m = props("From: a@x.test\nTo: me@x.test\nSubject: s\nX-Message-Flag: Follow up\nDisposition-Notification-To: a@x.test\nPriority: urgent\nSensitivity: Private\n\nb\n", &["me@x.test"]);
        assert_eq!(m.get(PropTag::new(0x1090, pt::LONG)), Some(PropValue::I32(2)));
        assert_eq!(flag(&m, 0x0029), Some(true));
        assert_eq!(m.get(PropTag::new(0x0017, pt::LONG)), Some(PropValue::I32(2)));
        assert_eq!(m.get(PropTag::new(0x0036, pt::LONG)), Some(PropValue::I32(2)));
        assert!(m.named.iter().any(|(n, v)| matches!((n, v), (NamedProp::FlagRequest, PropValue::Unicode(s)) if s == "Follow up")));
        assert!(m.named.iter().any(|(n, v)| matches!((n, v), (NamedProp::IsSigned, PropValue::Bool(false)))));
        let plain = props("From: a@x.test\nSubject: s\n\nb\n", &[]);
        assert_eq!(plain.get(PropTag::new(0x1090, pt::LONG)), None);
        assert_eq!(flag(&plain, 0x0029), None);
        assert_eq!(plain.get(PropTag::new(0x0017, pt::LONG)), Some(PropValue::I32(1)));
        // The size is that of the MIME message as delivered (`MessageContext`: `MimeSize`).
        assert_eq!(plain.get(PropTag::new(0x0E08, pt::LONG)), Some(PropValue::I32("From: a@x.test\r\nSubject: s\r\n\r\nb\r\n".len() as i32)));
    }
}
