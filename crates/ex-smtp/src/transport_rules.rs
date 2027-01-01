//! Transport rules in the categorizer: the rules of `Get-TransportRule` run over a message that reached `deliver`.
//!
//!
//! The rule collection supports bifurcation: the predicates of the recipient (`SentTo`, `SentToMemberOf`, `SentToScope`,
//! `RecipientAddress...`, `RecipientDomainIs`) pick the recipients a rule applies to, and the actions that change the
//! message act on a copy of it for those recipients (`BifurcationNeeded`). The same is done here with groups of
//! recipients, each with its own bytes: a rule splits a group into its matching recipients and the others.

use crate::delivery::{Inbound, Rcpt};
use crate::mime;
use ex_http::AppState;
use ex_directory::transport::rules::{self, Act, DisclaimerLocation, Fallback, Importance, Mode, Pred, Rule, Scope, SenderLocation};
use ex_directory::{Recipient, Snapshot};
use std::fmt::Write as _;

pub(crate) const SCL_HEADER: &str = "X-MS-Exchange-Organization-SCL";
const ORG_PREFIX: &str = "x-ms-exchange-organization-";
/// Parts of a message and levels of nesting the disclaimer looks at.
const MAX_PARTS: usize = 256;
const MAX_DEPTH: usize = 8;

/// A message as one rule evaluation sees it.
struct View {
    headers: Vec<(String, String)>,
    subject: String,
    body: String,
    /// `(file name, size)`.
    attachments: Vec<(String, usize)>,
    size: usize,
    sender: String,
    sender_in_org: bool,
    scl: i32,
    importance: i32,
}

/// Recipients that share one copy of the message.
#[derive(Clone)]
struct Group {
    rcpts: Vec<Rcpt>,
    raw: Vec<u8>,
    stamps: String,
    halted: bool,
    /// Hashes of the disclaimers this copy has (`X-MS-Exchange-Organization-Disclaimer-Hash`).
    disclaimers: Vec<String>,
}

/// What the rules left of a message: copies to deliver. `None` when no rule changed anything.
pub struct Plan {
    pub copies: Vec<(Vec<Rcpt>, Vec<u8>, String)>,
}

enum Outcome {
    Keep,
    /// `ModerateMessageByUser` / `ModerateMessageByManager`: held for these moderators (the message is dropped).
    Moderate(Vec<String>),
    Reject(String, String),
    Delete,
}

pub async fn run(state: &AppState, inb: &Inbound, sender: &str, sender_account: Option<i64>, rcpts: &[Rcpt], raw: &[u8], snap: &Snapshot) -> Option<Plan> {
    // `TransportRuleAgent`: system messages (delivery reports) and messages the collection already ran on are skipped.
    if inb.system || inb.forwarding.rules_executed || rcpts.is_empty() {
        return None;
    }
    let all = match rules::load_all(&state.store).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "transport rules unreadable, none applied");
            return None;
        }
    };
    let now = chrono::Utc::now().timestamp();
    let active: Vec<&Rule> = all.iter().filter(|r| r.is_active(now)).collect();
    if active.is_empty() {
        return None;
    }
    let in_org = sender_account.is_some() || inb.auth_as.is_some() || inb.store_submit;
    let mut groups = vec![Group {
        rcpts: rcpts.to_vec(),
        raw: raw.to_vec(),
        stamps: inb.stamps.clone(),
        halted: false,
        disclaimers: vec![],
    }];
    let mut changed = false;
    let mut done: Vec<Group> = vec![];
    let req: Vec<(String, crate::dsn::RcptDsn)> = rcpts.iter().map(|r| (r.addr.clone(), r.dsn.clone())).collect();
    for rule in active {
        let mut next: Vec<Group> = vec![];
        for g in groups {
            if g.halted {
                next.push(g);
                continue;
            }
            let view = view_of(state, inb, sender, in_org, &g);
            if !message_matches(rule, &view, &g, snap, state) {
                next.push(g);
                continue;
            }
            let (matched, rest): (Vec<Rcpt>, Vec<Rcpt>) = g.rcpts.iter().cloned().partition(|r| rcpt_matches(rule, &r.addr, &view, snap, state));
            if matched.is_empty() {
                next.push(g);
                continue;
            }
            if rule.mode != Mode::Enforce {
                tracing::info!(rule = %rule.name, mode = rule.mode.name(), "transport rule matched (audit only)");
                next.push(g);
                continue;
            }
            tracing::info!(rule = %rule.name, recipients = matched.len(), "transport rule matched");
            changed = true;
            // `AddEnvelopeRecipient` (BlindCopyTo) is
            // `NonRecipientRelated` and acts on the whole message; redirect, reject and delete are `RecipientRelated` and take
            // the matched recipients, while anything else the rule does still sees all of them.
            let forks = rule.actions.iter().any(|a| !matches!(a, Act::BlindCopyTo(_) | Act::RedirectMessageTo(_) | Act::RejectMessage { .. } | Act::DeleteMessage));
            let by_recipient = rule.actions.iter().any(|a| matches!(a, Act::RedirectMessageTo(_) | Act::RejectMessage { .. } | Act::DeleteMessage));
            let (matched, rest) = if forks || by_recipient { (matched, rest) } else { (g.rcpts.clone(), vec![]) };
            let others: Vec<String> = if forks { vec![] } else { rest.iter().map(|r| r.addr.clone()).collect() };
            if !rest.is_empty() {
                next.push(Group { rcpts: rest, ..g.clone() });
            }
            let mut mg = Group { rcpts: matched, ..g };
            let mut added = vec![];
            let outcome = apply_actions(state, rule, &mut mg, &view, snap, &others, &mut added);
            if !added.is_empty() {
                crate::track::recipients_added(state, &crate::track::current(raw), raw, sender, if inb.auth_as.is_some() { "Originating" } else { "Incoming" }, &added);
            }
            match outcome {
                Outcome::Keep => next.push(mg),
                Outcome::Moderate(moderators) => {
                    // The initiation takes the message of this copy; what it answers with the reject of a failure.
                    let to: Vec<String> = mg.rcpts.iter().map(|r| r.addr.clone()).collect();
                    if crate::moderation::start_rule(state, snap, &moderators, to, sender, &mg.raw, crate::delivery::originates(snap, inb, &mg.raw), inb.dsn.no_reports).await.is_err() {
                        let failed: Vec<(String, String)> = mg.rcpts.iter().map(|r| (r.addr.clone(), "554 5.6.0 Rules.MT.Content; invalid message content".to_owned())).collect();
                        if inb.dsn.no_reports {
                            crate::track::failed(state, &crate::track::current(raw), raw, "AGENT", sender, &failed);
                        }
                        crate::queue::send_failure_ndr(state, sender, sender_account, &failed, raw, &inb.dsn, &req).await;
                    }
                }
                Outcome::Delete => {
                    tracing::info!(rule = %rule.name, "message deleted by a transport rule");
                }
                Outcome::Reject(status, text) => {
                    let failed: Vec<(String, String)> = mg.rcpts.iter().map(|r| (r.addr.clone(), format!("550 {status} {text}"))).collect();
                    let ids = crate::track::current(raw);
                    crate::track::failed(state, &ids, raw, "AGENT", sender, &failed);
                    crate::queue::send_failure_ndr(state, sender, sender_account, &failed, raw, &inb.dsn, &req).await;
                }
            }
        }
        groups = next;
        if groups.iter().all(|g| g.halted) {
            break;
        }
    }
    done.append(&mut groups);
    if !changed {
        return None;
    }
    Some(Plan { copies: done.into_iter().map(|g| (g.rcpts, g.raw, g.stamps)).collect() })
}

// ------------------------------------------------------------------------------------------------ the message

fn view_of(state: &AppState, inb: &Inbound, envelope_sender: &str, in_org: bool, g: &Group) -> View {
    let raw = &g.raw;
    let parsed = mail_parser::MessageParser::default().parse(raw);
    let (mut body, mut attachments, mut subject) = (String::new(), vec![], String::new());
    if let Some(m) = &parsed {
        subject = m.subject().unwrap_or_default().to_owned();
        for t in m.text_bodies().take(32) {
            body.push_str(&t);
            body.push('\n');
        }
        if body.is_empty() {
            for h in m.html_bodies().take(32) {
                body.push_str(&strip_tags(&h));
                body.push('\n');
            }
        }
        for a in m.attachments().take(MAX_PARTS) {
            attachments.push((a.attachment_name().unwrap_or_default().to_owned(), a.raw().len()));
        }
    }
    let _ = state;
    let headers = mime::headers(raw);
    let from = mime::header_value(raw, "from").and_then(|v| mime::addresses_in(&v).into_iter().next());
    let sender = String::new();
    let _ = (inb, &sender);
    View {
        headers,
        subject,
        body,
        attachments,
        size: raw.len(),
        sender: from.unwrap_or_else(|| envelope_sender.to_owned()),
        sender_in_org: in_org,
        scl: scl_of_stamps(&g.stamps).or_else(|| crate::antispam::junk::scl_of(raw)).unwrap_or(0),
        importance: crate::rule_message::importance(raw),
    }
}

pub(crate) fn scl_of_stamps(stamps: &str) -> Option<i32> {
    stamps.lines().find_map(|l| l.strip_prefix(&format!("{SCL_HEADER}:")).and_then(|v| v.trim().parse::<i32>().ok()))
}

/// Text of an HTML body without its tags.
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut tag = false;
    for c in html.chars() {
        match c {
            '<' => tag = true,
            '>' if tag => {
                tag = false;
                out.push(' ');
            }
            _ if !tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&nbsp;", " ").replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">")
}

fn domain_of(a: &str) -> &str {
    a.rsplit_once('@').map_or("", |(_, d)| d)
}

fn in_organization(state: &AppState, snap: &Snapshot, addr: &str) -> bool {
    state.accepted_domains().is_internal(domain_of(addr)) || matches!(snap.resolve(addr), Some(r) if !matches!(r, Recipient::Contact { .. }))
}

fn scope_matches(scope: Scope, in_org: bool) -> bool {
    match scope {
        Scope::InOrganization => in_org,
        // No partner domain is configured here (`ExternalPartner` needs a TLS partner relationship): every outside
        // address is a non-partner.
        Scope::NotInOrganization | Scope::ExternalNonPartner => !in_org,
        Scope::ExternalPartner => false,
    }
}

fn group_id(snap: &Snapshot, addr: &str) -> Option<i64> {
    match snap.resolve(addr)? {
        Recipient::Group(g) => Some(g.id),
        _ => None,
    }
}

fn member_of(snap: &Snapshot, addr: &str, groups: &[String]) -> bool {
    match snap.resolve(addr) {
        Some(Recipient::Mailbox(a)) => groups.iter().filter_map(|g| group_id(snap, g)).any(|gid| snap.is_member(a.id, gid)),
        Some(Recipient::Group(g)) => groups.iter().filter_map(|a| group_id(snap, a)).any(|gid| gid == g.id),
        _ => false,
    }
}

fn is_one_of(list: &[String], addr: &str) -> bool {
    list.iter().any(|a| a.eq_ignore_ascii_case(addr))
}

fn domain_is(domains: &[String], addr: &str) -> bool {
    let d = domain_of(addr).to_ascii_lowercase();
    domains.iter().any(|w| {
        let w = w.to_ascii_lowercase();
        d == w || d.ends_with(&format!(".{w}"))
    })
}

/// A predicate about the recipient; `None` for the predicates of the message.
fn rcpt_pred(p: &Pred, addr: &str, snap: &Snapshot, state: &AppState) -> Option<bool> {
    Some(match p {
        Pred::SentTo(l) => is_one_of(l, addr),
        Pred::SentToMemberOf(l) => member_of(snap, addr, l),
        Pred::SentToScope(s) => scope_matches(*s, in_organization(state, snap, addr)),
        Pred::RecipientAddressContainsWords(w) => rules::contains_any_word(addr, w),
        Pred::RecipientAddressMatchesPatterns(pat) => rules::matches_any_pattern(addr, pat),
        Pred::RecipientDomainIs(d) => domain_is(d, addr),
        _ => return None,
    })
}

/// Do the predicates of the message hold (and no exception of it)? The recipient predicates are left to `rcpt_matches`.
fn message_matches(rule: &Rule, v: &View, g: &Group, snap: &Snapshot, state: &AppState) -> bool {
    let all: Vec<&str> = g.rcpts.iter().map(|r| r.addr.as_str()).collect();
    let holds = |p: &Pred| -> Option<bool> { msg_pred(p, v, &all, snap, state) };
    rule.conditions.iter().filter_map(holds).all(|b| b) && !rule.exceptions.iter().filter_map(holds).any(|b| b)
}

fn msg_pred(p: &Pred, v: &View, all: &[&str], snap: &Snapshot, state: &AppState) -> Option<bool> {
    let subject_or_body = || format!("{}\n{}", v.subject, v.body);
    Some(match p {
        Pred::From(l) => is_one_of(l, &v.sender),
        Pred::FromMemberOf(l) => member_of(snap, &v.sender, l),
        Pred::FromScope(s) => match s {
            Scope::InOrganization => v.sender_in_org,
            _ => !v.sender_in_org,
        },
        Pred::SubjectContainsWords(w) => rules::contains_any_word(&v.subject, w),
        Pred::SubjectOrBodyContainsWords(w) => rules::contains_any_word(&subject_or_body(), w),
        Pred::SubjectMatchesPatterns(pat) => rules::matches_any_pattern(&v.subject, pat),
        Pred::SubjectOrBodyMatchesPatterns(pat) => rules::matches_any_pattern(&subject_or_body(), pat),
        Pred::HeaderContains { header, words } => v.headers.iter().any(|(n, val)| n.eq_ignore_ascii_case(header) && rules::contains_any_word(val, words)),
        Pred::HeaderMatches { header, patterns } => v.headers.iter().any(|(n, val)| n.eq_ignore_ascii_case(header) && rules::matches_any_pattern(val, patterns)),
        Pred::FromAddressContainsWords(w) => rules::contains_any_word(&v.sender, w),
        Pred::FromAddressMatchesPatterns(pat) => rules::matches_any_pattern(&v.sender, pat),
        Pred::AnyOfRecipientAddressContainsWords(w) => all.iter().any(|a| rules::contains_any_word(a, w)),
        Pred::AnyOfRecipientAddressMatchesPatterns(pat) => all.iter().any(|a| rules::matches_any_pattern(a, pat)),
        Pred::SenderDomainIs(d) => domain_is(d, &v.sender),
        Pred::AttachmentNameMatchesPatterns(pat) => v.attachments.iter().any(|(n, _)| rules::matches_any_pattern(n, pat)),
        Pred::AttachmentExtensionMatchesWords(w) => v.attachments.iter().any(|(n, _)| n.rsplit_once('.').is_some_and(|(_, ext)| w.iter().any(|x| x.eq_ignore_ascii_case(ext)))),
        Pred::SclOver(n) => v.scl > *n,
        Pred::MessageSizeOver(n) => v.size as u64 > *n,
        Pred::AttachmentSizeOver(n) => v.attachments.iter().any(|(_, s)| *s as u64 > *n),
        Pred::WithImportance(i) => {
            v.importance
                == match i {
                    Importance::Low => 0,
                    Importance::Normal => 1,
                    Importance::High => 2,
                }
        }
        // The recipient predicates: see `rcpt_pred`.
        Pred::SentTo(_) | Pred::SentToMemberOf(_) | Pred::SentToScope(_) | Pred::RecipientAddressContainsWords(_) | Pred::RecipientAddressMatchesPatterns(_) | Pred::RecipientDomainIs(_) => {
            let _ = state;
            return None;
        }
    })
}

/// Does the rule apply to this recipient: every recipient condition holds and no recipient exception does.
fn rcpt_matches(rule: &Rule, addr: &str, _v: &View, snap: &Snapshot, state: &AppState) -> bool {
    rule.conditions.iter().filter_map(|p| rcpt_pred(p, addr, snap, state)).all(|b| b) && !rule.exceptions.iter().filter_map(|p| rcpt_pred(p, addr, snap, state)).any(|b| b)
}

// ------------------------------------------------------------------------------------------------ the actions

/// `added`: the recipients the rule put on the message, with their `RecipientP2Type`.
fn apply_actions(state: &AppState, rule: &Rule, g: &mut Group, v: &View, snap: &Snapshot, others: &[String], added: &mut Vec<(String, &'static str)>) -> Outcome {
    for act in &rule.actions {
        match act {
            Act::PrependSubject(prefix) => g.raw = prepend_subject(&g.raw, prefix),
            Act::ApplyHtmlDisclaimer { location, text, fallback } => {
                let sender_name = snap.account_for_address(&v.sender).and_then(|id| snap.account(id)).map(|a| a.display_name.clone()).unwrap_or_default();
                let text = expand_macros(text, &sender_name, &v.sender);
                let hash = fnv_hex(&text);
                if g.disclaimers.contains(&hash) {
                    continue;
                }
                match disclaimer(&g.raw, *location, &text) {
                    Some(out) => g.raw = out,
                    None => match fallback {
                        Fallback::Ignore => continue,
                        Fallback::Reject => return Outcome::Reject(rules::DEFAULT_REJECT_STATUS.to_owned(), rules::DEFAULT_REJECT_TEXT.to_owned()),
                        Fallback::Wrap => g.raw = wrap(&g.raw, &text),
                    },
                }
                g.disclaimers.push(hash.clone());
                set_stamp(&mut g.stamps, "X-MS-Exchange-Organization-Disclaimer-Hash", &hash);
            }
            Act::SetScl(n) => set_stamp(&mut g.stamps, SCL_HEADER, &n.to_string()),
            Act::SetHeader { name, value } => {
                if name.to_ascii_lowercase().starts_with(ORG_PREFIX) {
                    set_stamp(&mut g.stamps, name, value);
                } else {
                    g.raw = set_header(&g.raw, name, value);
                }
            }
            Act::RemoveHeader(name) => {
                g.raw = mime::remove_header(&g.raw, name);
                remove_stamp(&mut g.stamps, name);
            }
            Act::AddToRecipients(l) => added.extend(add_rcpts(snap, g, others, l, Some("To")).into_iter().map(|a| (a, "To"))),
            Act::CopyTo(l) => added.extend(add_rcpts(snap, g, others, l, Some("Cc")).into_iter().map(|a| (a, "Cc"))),
            Act::BlindCopyTo(l) => added.extend(add_rcpts(snap, g, others, l, None).into_iter().map(|a| (a, "Bcc"))),
            Act::RedirectMessageTo(l) => {
                // The recipients are replaced; the message is not changed.
                g.rcpts = l.iter().map(|a| Rcpt::new(a)).collect();
                added.extend(l.iter().map(|a| (a.clone(), "Redirect")));
            }
            // An empty moderator list does nothing; ModerateMessageByManager
            // takes the sender's manager (`TransportUtils.GetSenderManagerAddress`), none: nothing to do.
            Act::ModerateMessageByUser(l) => {
                if !l.is_empty() {
                    return Outcome::Moderate(l.clone());
                }
            }
            Act::ModerateMessageByManager => {
                let manager = snap.account_for_address(&v.sender).and_then(|id| snap.account(id)).and_then(|a| a.attr(ex_store::attrs::MANAGER)).map(str::to_owned).filter(|m| !m.is_empty());
                if let Some(m) = manager {
                    return Outcome::Moderate(vec![m]);
                }
            }
            Act::RejectMessage { status, text } => return Outcome::Reject(status.clone(), text.clone()),
            Act::DeleteMessage => return Outcome::Delete,
            // `Halt`: no rule runs after this one on this copy.
            Act::StopRuleProcessing => g.halted = true,
        }
    }
    let _ = state;
    Outcome::Keep
}

/// The address a recipient is known by once resolved: its primary SMTP address.
fn resolved(snap: &Snapshot, addr: &str) -> String {
    match snap.resolve(addr) {
        Some(Recipient::Mailbox(a)) => a.address,
        Some(Recipient::Group(g)) => g.address.unwrap_or_else(|| addr.to_owned()),
        Some(Recipient::Contact { address, .. }) => address,
        _ => addr.to_owned(),
    }
    .to_ascii_lowercase()
}

/// `others`: recipients of the same message that are not in this group (the rule did not fork).
fn add_rcpts(snap: &Snapshot, g: &mut Group, others: &[String], list: &[String], header: Option<&str>) -> Vec<String> {
    let mut have: Vec<String> = g.rcpts.iter().map(|r| r.addr.as_str()).chain(others.iter().map(String::as_str)).map(|a| resolved(snap, a)).collect();
    let new: Vec<String> = list
        .iter()
        .filter(|a| {
            let k = resolved(snap, a);
            let fresh = !have.contains(&k);
            have.push(k);
            fresh
        })
        .cloned()
        .collect();
    if new.is_empty() {
        return new;
    }
    if let Some(h) = header {
        g.raw = append_addresses(&g.raw, h, &new);
    }
    g.rcpts.extend(new.iter().map(|a| Rcpt::new(a)));
    new
}

fn fnv_hex(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Sets an organization header of the local copy (the header firewall strips them from the bytes).
pub(crate) fn set_stamp(stamps: &mut String, name: &str, value: &str) {
    remove_stamp(stamps, name);
    let _ = write!(stamps, "{name}: {}\r\n", value.replace(['\r', '\n'], " "));
}

fn remove_stamp(stamps: &mut String, name: &str) {
    let prefix = format!("{}:", name.to_ascii_lowercase());
    let kept: String = stamps.split_inclusive('\n').filter(|l| !l.to_ascii_lowercase().starts_with(&prefix)).collect();
    *stamps = kept;
}

/// Puts a header first in the header block, replacing the ones of that name (`SetHeader`).
fn set_header(raw: &[u8], name: &str, value: &str) -> Vec<u8> {
    let mut out = format!("{name}: {}\r\n", value.replace(['\r', '\n'], " ")).into_bytes();
    out.extend_from_slice(&mime::remove_header(raw, name));
    out
}

fn encode_word(s: &str) -> String {
    use base64::Engine;
    if s.is_ascii() && !s.contains(['\r', '\n']) {
        return s.to_owned();
    }
    format!("=?utf-8?B?{}?=", base64::engine::general_purpose::STANDARD.encode(s))
}

/// `PrependSubject`: the prefix goes in front of the (decoded) subject.
fn prepend_subject(raw: &[u8], prefix: &str) -> Vec<u8> {
    let old = mail_parser::MessageParser::default().parse(raw).and_then(|m| m.subject().map(str::to_owned)).unwrap_or_default();
    let new = format!("{prefix}{old}");
    replace_header_in_place(raw, "Subject", &encode_word(&new))
}

/// Replaces the first header of that name where it is (or adds one), dropping later ones.
fn replace_header_in_place(raw: &[u8], name: &str, value: &str) -> Vec<u8> {
    let (end, _) = mime::header_block(raw);
    let lower = format!("{}:", name.to_ascii_lowercase());
    let mut out: Vec<u8> = Vec::with_capacity(raw.len() + value.len());
    let (mut skipping, mut done) = (false, false);
    for line in raw[..end].split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b" ") || line.starts_with(b"\t") {
            if !skipping {
                out.extend_from_slice(line);
            }
            continue;
        }
        let head: Vec<u8> = line.iter().take(lower.len()).map(u8::to_ascii_lowercase).collect();
        skipping = head == lower.as_bytes();
        if skipping {
            if !done {
                out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
                done = true;
            }
        } else {
            out.extend_from_slice(line);
        }
    }
    if !done {
        out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    out.extend_from_slice(&raw[end..]);
    out
}

/// Adds addresses to the To or Cc header (`AddEnvelopeRecipient` with the P2 type).
fn append_addresses(raw: &[u8], header: &str, addrs: &[String]) -> Vec<u8> {
    let joined = addrs.join(", ");
    match mime::header_value(raw, header) {
        Some(old) if !old.trim().is_empty() => replace_header_in_place(raw, header, &format!("{old}, {joined}")),
        _ => replace_header_in_place(raw, header, &joined),
    }
}

// ------------------------------------------------------------------------------------------------ the disclaimer

fn expand_macros(text: &str, display_name: &str, address: &str) -> String {
    let mut out = String::new();
    for (i, seg) in text.split("%%").enumerate() {
        if i % 2 == 0 {
            out.push_str(seg);
            continue;
        }
        match seg.trim().to_ascii_lowercase().as_str() {
            "displayname" => out.push_str(display_name),
            "email" | "windowsemailaddress" => out.push_str(address),
            "userlogonname" | "userprincipalname" => out.push_str(address),
            // An attribute the sender has no value for is empty.
            _ => {}
        }
    }
    out
}

/// One part of a MIME message.
struct Part {
    head: Vec<u8>,
    body: Vec<u8>,
    kids: Vec<Part>,
    boundary: Option<String>,
}

fn param(value: &str, name: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    let at = lower.find(&format!("{name}="))?;
    let rest = &value[at + name.len() + 1..];
    let rest = rest.trim_start();
    Some(match rest.strip_prefix('"') {
        Some(q) => q.split('"').next()?.to_owned(),
        None => rest.split([';', ' ', '\t', '\r', '\n']).next()?.to_owned(),
    })
}

fn parse_part(data: &[u8], depth: usize, count: &mut usize) -> Option<Part> {
    *count += 1;
    if *count > MAX_PARTS || depth > MAX_DEPTH {
        return None;
    }
    let (end, body_at) = mime::header_block(data);
    let head = data[..end].to_vec();
    let body = data[body_at.min(data.len())..].to_vec();
    let ct = mime::header_value(&head, "content-type").unwrap_or_default();
    if ct.to_ascii_lowercase().starts_with("multipart/") {
        let boundary = param(&ct, "boundary")?;
        let marker = format!("--{boundary}");
        let mut kids = vec![];
        let mut cur: Option<Vec<u8>> = None;
        for line in body.split_inclusive(|&b| b == b'\n') {
            let t = String::from_utf8_lossy(line);
            let t = t.trim_end();
            if t == marker || t == format!("{marker}--") {
                if let Some(c) = cur.take() {
                    let c = c.strip_suffix(b"\r\n").or_else(|| c.strip_suffix(b"\n")).unwrap_or(&c).to_vec();
                    kids.push(parse_part(&c, depth + 1, count)?);
                }
                if t == marker {
                    cur = Some(vec![]);
                }
            } else if let Some(c) = cur.as_mut() {
                c.extend_from_slice(line);
            }
        }
        return Some(Part { head, body: vec![], kids, boundary: Some(boundary) });
    }
    Some(Part { head, body, kids: vec![], boundary: None })
}

fn write_part(p: &Part, out: &mut Vec<u8>) {
    out.extend_from_slice(&p.head);
    out.extend_from_slice(b"\r\n\r\n");
    match &p.boundary {
        Some(b) => {
            for k in &p.kids {
                out.extend_from_slice(format!("--{b}\r\n").as_bytes());
                write_part(k, out);
                out.extend_from_slice(b"\r\n");
            }
            out.extend_from_slice(format!("--{b}--\r\n").as_bytes());
        }
        None => out.extend_from_slice(&p.body),
    }
}

fn html_of(text: &str) -> String {
    let esc = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!("<div>{}</div>", esc.replace("\r\n", "<br>").replace('\n', "<br>"))
}

/// The disclaimer as the text body shows it.
fn text_of(text: &str) -> String {
    text.replace("</p>", "\r\n").replace("<br>", "\r\n").replace("<br/>", "\r\n").replace("</div>", "\r\n")
}

/// Rewrites a text leaf with the disclaimer; `false` when the leaf is not a text body.
fn disclaimer_leaf(p: &mut Part, location: DisclaimerLocation, text: &str, done: &mut (bool, bool)) {
    use base64::Engine;
    let ct = mime::header_value(&p.head, "content-type").unwrap_or_else(|| "text/plain".into()).to_ascii_lowercase();
    let disposition = mime::header_value(&p.head, "content-disposition").unwrap_or_default().to_ascii_lowercase();
    if disposition.starts_with("attachment") {
        return;
    }
    let html = ct.starts_with("text/html");
    if !(html || ct.starts_with("text/plain")) || (html && done.0) || (!html && done.1) {
        return;
    }
    let mut bytes = p.head.clone();
    bytes.extend_from_slice(b"\r\n\r\n");
    bytes.extend_from_slice(&p.body);
    let Some(m) = mail_parser::MessageParser::default().parse(&bytes) else { return };
    let old = if html { m.body_html(0) } else { m.body_text(0) }.map(|b| b.into_owned()).unwrap_or_default();
    let new = if html {
        let block = text.to_owned();
        match location {
            DisclaimerLocation::Append => match old.to_ascii_lowercase().rfind("</body>") {
                Some(i) => format!("{}{block}{}", &old[..i], &old[i..]),
                None => format!("{old}{block}"),
            },
            DisclaimerLocation::Prepend => {
                let lower = old.to_ascii_lowercase();
                match lower.find("<body").and_then(|i| lower[i..].find('>').map(|j| i + j + 1)) {
                    Some(i) => format!("{}{block}{}", &old[..i], &old[i..]),
                    None => format!("{block}{old}"),
                }
            }
        }
    } else {
        let block = strip_tags(&text_of(text));
        match location {
            DisclaimerLocation::Append => format!("{old}\r\n\r\n{block}"),
            DisclaimerLocation::Prepend => format!("{block}\r\n\r\n{old}"),
        }
    };
    let ctype = if html { "text/html" } else { "text/plain" };
    let mut head = mime::remove_header(&mime::remove_header(&p.head, "content-type"), "content-transfer-encoding");
    while head.ends_with(b"\r\n") || head.ends_with(b"\n") {
        head.pop();
    }
    if !head.is_empty() {
        head.extend_from_slice(b"\r\n");
    }
    head.extend_from_slice(format!("Content-Type: {ctype}; charset=\"utf-8\"\r\nContent-Transfer-Encoding: base64").as_bytes());
    let enc = base64::engine::general_purpose::STANDARD.encode(new.as_bytes());
    let mut body = String::new();
    for chunk in enc.as_bytes().chunks(76) {
        body.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        body.push_str("\r\n");
    }
    p.head = head;
    p.body = body.into_bytes();
    if html {
        done.0 = true;
    } else {
        done.1 = true;
    }
}

fn disclaimer_walk(p: &mut Part, location: DisclaimerLocation, text: &str, done: &mut (bool, bool)) {
    if p.boundary.is_some() {
        let ct = mime::header_value(&p.head, "content-type").unwrap_or_default().to_ascii_lowercase();
        // Signed and encrypted containers are not changed (the signature would break).
        if ct.contains("multipart/signed") || ct.contains("multipart/encrypted") || ct.contains("multipart/report") {
            return;
        }
        // Only the text and HTML bodies of the top: a message/rfc822 attachment or a nested mixed part stay as they are.
        for k in &mut p.kids {
            disclaimer_walk(k, location, text, done);
        }
    } else {
        disclaimer_leaf(p, location, text, done);
    }
}

/// Appends or prepends the disclaimer to the HTML (and text) body; `None` when the message has no body it can change.
fn disclaimer(raw: &[u8], location: DisclaimerLocation, text: &str) -> Option<Vec<u8>> {
    let mut count = 0;
    let mut root = parse_part(raw, 0, &mut count)?;
    let ct = mime::header_value(&root.head, "content-type").unwrap_or_default().to_ascii_lowercase();
    if ct.contains("multipart/signed") || ct.contains("multipart/encrypted") || ct.contains("application/") || ct.contains("message/") {
        return None;
    }
    let block = if text.contains('<') { text.to_owned() } else { html_of(text) };
    let mut done = (false, false);
    disclaimer_walk(&mut root, location, &block, &mut done);
    if !(done.0 || done.1) {
        return None;
    }
    let mut out = vec![];
    write_part(&root, &mut out);
    Some(out)
}

/// `Wrap`: a new message with the disclaimer and the original attached.
fn wrap(raw: &[u8], text: &str) -> Vec<u8> {
    use base64::Engine;
    let boundary = format!("_000_{}_", uuid::Uuid::new_v4().simple());
    let mut out = String::new();
    for name in ["Received", "From", "To", "Cc", "Subject", "Date", "Message-ID", "Reply-To"] {
        for v in mime::header_values(raw, name) {
            let _ = write!(out, "{name}: {v}\r\n");
        }
    }
    let block = if text.contains('<') { text.to_owned() } else { html_of(text) };
    let _ = write!(
        out,
        "MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n--{boundary}\r\nContent-Type: text/html; charset=\"utf-8\"\r\nContent-Transfer-Encoding: base64\r\n\r\n"
    );
    let enc = base64::engine::general_purpose::STANDARD.encode(block.as_bytes());
    for chunk in enc.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        out.push_str("\r\n");
    }
    let _ = write!(out, "--{boundary}\r\nContent-Type: message/rfc822\r\nContent-Disposition: attachment\r\n\r\n");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(raw);
    bytes.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    bytes
}

#[allow(dead_code)]
fn _unused(_: SenderLocation) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subject_prefix_keeps_the_rest() {
        let raw = b"From: a@b.c\r\nSubject: hello\r\nTo: x@y.z\r\n\r\nbody\r\n";
        let out = prepend_subject(raw, "[EXT] ");
        assert_eq!(String::from_utf8_lossy(&out), "From: a@b.c\r\nSubject: [EXT] hello\r\nTo: x@y.z\r\n\r\nbody\r\n");
    }

    #[test]
    fn disclaimer_goes_into_both_bodies_of_an_alternative() {
        let raw = b"Subject: s\r\nMIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/plain\r\n\r\nplain body\r\n--b1\r\nContent-Type: text/html\r\n\r\n<html><body><p>html body</p></body></html>\r\n--b1--\r\n";
        let out = disclaimer(raw, DisclaimerLocation::Append, "Confidential").expect("changed");
        let m = mail_parser::MessageParser::default().parse(&out).unwrap();
        assert!(m.body_text(0).unwrap().contains("plain body") && m.body_text(0).unwrap().contains("Confidential"));
        let html = m.body_html(0).unwrap();
        assert!(html.contains("html body") && html.contains("Confidential") && html.find("Confidential") > html.find("html body"), "{html}");
    }

    #[test]
    fn signed_messages_are_not_changed() {
        let raw = b"Content-Type: multipart/signed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nx\r\n--b--\r\n";
        assert!(disclaimer(raw, DisclaimerLocation::Append, "d").is_none());
    }

    #[test]
    fn stamps_are_replaced() {
        let mut s = "X-MS-Exchange-Organization-SCL: -1\r\nOther: 1\r\n".to_owned();
        set_stamp(&mut s, SCL_HEADER, "9");
        assert_eq!(scl_of_stamps(&s), Some(9));
        assert!(s.contains("Other: 1"));
    }
}
