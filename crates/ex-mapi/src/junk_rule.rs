//! The hidden `Junk E-mail Rule` of the Inbox: the extended rule message Outlook's "Junk E-mail Options" read and write.
//!
//! `Save` writes it (state `Enabled | ExitAfterExecution | SkipIfSCLIsSafe`, level 0, sequence 0, provider data
//! `Rule.ProviderData`, the condition of `BuildJunkEmailRestrictionTemplate` with the lists in it, the actions "move to the Junk
//! Email folder" and "tag `junkemailmovestamp`", and the extra properties `PidTagReportTime`, `PidTagJunkIncludeContacts` and,
//! when the safe-lists-only mode was touched, `PidTagJunkThreshold`); `GetRuleFromServer` reads it back (`Enabled`, the
//! two junk properties, the lists by `SetRestrictionReferences`). `JunkEmailOptionsAssistant.EnsureJunkEmailRule` creates it
//! with the defaults when it is missing (`JunkEmailStatus.None`): enabled, empty lists.
//!
//! What this server delivers by is the account config `junk_email` (`ex_smtp::antispam::junk`, also read and written by
//! `Get-` / `Set-MailboxJunkEmailConfiguration`). So the message is generated from the config (`ensure`) and what
//! Outlook saves into it goes back into the config (`saved`): delivery follows Outlook's settings, and a cmdlet change shows in
//! Outlook. The properties Outlook keeps on the message for itself (`PidTagJunkPermanentlyDelete`,
//! `PidTagJunkAddRecipientsToSafeSendersList`, `PidTagJunkPhishingEnableLinks`) are plain message properties and stay as written.
//!
//! Deviations, on purpose:
//! - `Set-MailboxJunkEmailConfiguration` writes the rule at once (`JunkEmailRule.Save`): [`watch`] follows the config of every mailbox
//!   (the CLI is another process) and calls [`sync_account`]; [`ensure`] on the first read of the table remains.
//! - `JunkEmailOptionsAssistant` creates the rule when the mailbox gets its Inbox and Junk Email folder; here it is created
//!   the first time a client opens the Inbox's associated contents (Outlook does at start-up), which is all a client can tell.
//! - The trusted contacts cache (`resTrustedContactsEmails`, refreshed by the assistant every 7 days) is filled from the
//!   Contacts folder when the message is generated; delivery reads the Contacts folder itself.

use crate::env::Env;
use crate::props::{PropTag, PropValue, Style, pt};
use crate::pv;
use crate::wire::{Reader, Writer};
use ex_rules::restrict::Restriction;
use ex_rules::rule::{self, ActionData, RuleAction, op};
use ex_smtp::antispam::junk::{JunkConfig, KEY as CONFIG_KEY};
use ex_store::{Flags, FolderRole, Item, MessageUpdate, NamedPropKey, NewMessage, PropBlob};
use std::sync::Arc;
use uuid::Uuid;

pub const CLASS: &str = "IPM.ExtendedRule.Message";
pub const NAME: &str = "Junk E-mail Rule";
pub const PROVIDER: &str = "JunkEmailRule";
const STAMP_NAME: &str = "http://schemas.microsoft.com/exchange/junkemailmovestamp";
const PS_PUBLIC_STRINGS: Uuid = Uuid::from_u128(0x0002032900000000c000000000000046);
/// The config the message was last made from or read into: the next `ensure` regenerates the message only when the config
/// moved on from it (a cmdlet change), never over what a client saved.
const MARKER_KEY: &str = "junk_email_fai";

mod id {
    pub const REPORT_TIME: u16 = 0x0032;
    pub const STATE: u16 = 0x65E9;
    pub const USER_FLAGS: u16 = 0x65EA;
    pub const PROVIDER: u16 = 0x65EB;
    pub const NAME: u16 = 0x65EC;
    pub const LEVEL: u16 = 0x65ED;
    pub const PROVIDER_DATA: u16 = 0x65EE;
    pub const SEQUENCE: u16 = 0x65F3;
    pub const EXT_ACTIONS: u16 = 0x0E99;
    pub const EXT_CONDITION: u16 = 0x0E9A;
    pub const JUNK_INCLUDE_CONTACTS: u16 = 0x6100;
    pub const JUNK_THRESHOLD: u16 = 0x6101;
}

/// `RuleStateFlags`.
const ENABLED: i32 = 0x01;
const EXIT_AFTER_EXECUTION: i32 = 0x10;
const SKIP_IF_SCL_IS_SAFE: i32 = 0x20;
const THRESHOLD_TRUSTED_ONLY: i32 = i32::MIN;
const THRESHOLD_LOW: i32 = 6;
/// Entries of the contacts cache (the whole condition is bounded by `ExtendedRuleSizeLimit`, 522240 bytes).
const MAX_CONTACTS: usize = 2000;

const SENDER_EMAIL: PropTag = PropTag::new(0x0C1F, pt::UNICODE);
const RECIPIENT_EMAIL: PropTag = PropTag::new(0x3003, pt::UNICODE);
const SENDER_ADDRESS_TYPE: PropTag = PropTag::new(0x0C1E, pt::UNICODE);
const SPAM_LEVEL: PropTag = PropTag::new(0x4076, pt::LONG);
/// `PidTagMessageRecipients` as a sub-restriction object (`Restriction.RecipientRestriction`).
const RECIPIENTS_OBJECT: u32 = 0x0E12_000D;
/// `ContentFlags.IgnoreCase` and `SubString`.
const IGNORE_CASE: u32 = 0x0001_0000;
const SUBSTRING: u32 = 0x0000_0001;

// ------------------------------------------------------------------------------------------------ the rule and its lists

/// The lists of the rule as `JunkEmailRule` holds them (`JunkEmailCollection`s): addresses and domains (`@domain`) apart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lists {
    pub blocked_emails: Vec<String>,
    pub blocked_domains: Vec<String>,
    pub trusted_sender_emails: Vec<String>,
    pub trusted_sender_domains: Vec<String>,
    pub trusted_recipient_emails: Vec<String>,
    pub trusted_recipient_domains: Vec<String>,
    pub contacts: Vec<String>,
    /// `JunkEmailRule.TrustedListsOnly`.
    pub trusted_lists_only: bool,
}

/// Splits a config list: an entry with an `@` that does not start with it is an address, any other a domain, kept as
/// `@domain`.
fn split(list: &[String]) -> (Vec<String>, Vec<String>) {
    let (mut emails, mut domains) = (Vec::new(), Vec::new());
    for e in list {
        let e = e.trim();
        if e.is_empty() {
            continue;
        }
        if e.contains('@') && !e.starts_with('@') {
            emails.push(e.to_owned());
        } else {
            domains.push(format!("@{}", e.trim_start_matches('@')));
        }
    }
    (emails, domains)
}

/// The config form of the two lists: addresses, then domains without the `@` (the form `Set-MailboxJunkEmailConfiguration` keeps).
fn join(emails: &[String], domains: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in emails.iter().chain(domains) {
        let e = if domains.contains(e) { e.trim_start_matches('@') } else { e.as_str() }.trim();
        if !e.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(e)) {
            out.push(e.to_owned());
        }
    }
    out
}

impl Lists {
    pub fn from_config(c: &JunkConfig, contacts: Vec<String>) -> Self {
        let (blocked_emails, blocked_domains) = split(&c.blocked_senders_and_domains);
        let (trusted_sender_emails, trusted_sender_domains) = split(&c.trusted_senders_and_domains);
        let (trusted_recipient_emails, trusted_recipient_domains) = split(&c.trusted_recipients_and_domains);
        Self {
            blocked_emails,
            blocked_domains,
            trusted_sender_emails,
            trusted_sender_domains,
            trusted_recipient_emails,
            trusted_recipient_domains,
            contacts: if c.contacts_trusted { contacts } else { Vec::new() },
            trusted_lists_only: c.trusted_lists_only,
        }
    }

    /// `config` with the lists replaced.
    pub fn into_config(self, mut config: JunkConfig) -> JunkConfig {
        config.blocked_senders_and_domains = join(&self.blocked_emails, &self.blocked_domains);
        config.trusted_senders_and_domains = join(&self.trusted_sender_emails, &self.trusted_sender_domains);
        config.trusted_recipients_and_domains = join(&self.trusted_recipient_emails, &self.trusted_recipient_domains);
        config.trusted_lists_only = self.trusted_lists_only;
        config
    }

    /// Addresses match the whole string, domains as a substring, both ignoring case.
    pub fn condition(&self) -> Restriction {
        let list = |tag: PropTag, flags: u32, v: &[String]| Restriction::Or(v.iter().map(|s| Restriction::Content { fuzzy: flags, tag, value: PropValue::Unicode(s.clone()) }).collect());
        let by_scl = if self.trusted_lists_only {
            Restriction::And(vec![
                Restriction::Exist(SENDER_ADDRESS_TYPE),
                Restriction::Content { fuzzy: IGNORE_CASE, tag: SENDER_ADDRESS_TYPE, value: PropValue::Unicode("SMTP".into()) },
            ])
        } else {
            Restriction::And(vec![Restriction::Exist(SPAM_LEVEL), Restriction::Property { op: 2, tag: SPAM_LEVEL, value: PropValue::I32(-1) }])
        };
        let recipient = |r: Restriction| Restriction::Sub { object: RECIPIENTS_OBJECT, inner: Box::new(r) };
        Restriction::And(vec![
            Restriction::Or(vec![
                list(SENDER_EMAIL, IGNORE_CASE, &self.blocked_emails),
                Restriction::And(vec![
                    Restriction::Or(vec![by_scl, list(SENDER_EMAIL, IGNORE_CASE | SUBSTRING, &self.blocked_domains)]),
                    Restriction::Not(Box::new(Restriction::Or(vec![
                        list(SENDER_EMAIL, IGNORE_CASE | SUBSTRING, &self.trusted_sender_domains),
                        recipient(list(RECIPIENT_EMAIL, IGNORE_CASE | SUBSTRING, &self.trusted_recipient_domains)),
                    ]))),
                ]),
            ]),
            Restriction::Not(Box::new(Restriction::Or(vec![
                list(SENDER_EMAIL, IGNORE_CASE, &self.trusted_sender_emails),
                recipient(list(RECIPIENT_EMAIL, IGNORE_CASE, &self.trusted_recipient_emails)),
                list(SENDER_EMAIL, IGNORE_CASE, &self.contacts),
            ]))),
        ])
    }

    /// A condition of another shape is refused, never read
    /// in part (`FixJunkRestriction` rebuilds from what the paths still find; a client that rewrote the shape has no lists
    /// for this server to follow).
    pub fn from_condition(cond: &Restriction) -> Result<Self, String> {
        let root = Some(cond);
        let first = nth(root, 0);
        let and0 = nth(first, 1);
        let not0 = inner(nth(and0, 1));
        let not1 = inner(nth(root, 1));
        let (Some(be), Some(bd), Some(sd), Some(rd), Some(se), Some(re)) = (
            strings_of(nth(first, 0)),
            strings_of(nth(nth(and0, 0), 1)),
            strings_of(nth(not0, 0)),
            strings_of(inner(nth(not0, 1))),
            strings_of(nth(not1, 0)),
            strings_of(inner(nth(not1, 1))),
        ) else {
            return Err("the condition does not have the shape of the junk e-mail rule".into());
        };
        let contacts = strings_of(nth(not1, 2)).unwrap_or_default();
        // PidTagSenderAddressType: "trusted lists only"; PidTagContentFilterSpamConfidenceLevel otherwise.
        let trusted_lists_only = matches!(nth(nth(nth(and0, 0), 0), 0), Some(Restriction::Exist(t)) if t.id() == SENDER_ADDRESS_TYPE.id());
        Ok(Self {
            blocked_emails: be,
            blocked_domains: bd,
            trusted_sender_emails: se,
            trusted_sender_domains: sd,
            trusted_recipient_emails: re,
            trusted_recipient_domains: rd,
            contacts,
            trusted_lists_only,
        })
    }
}

impl Lists {
    /// The flag is false when the trusted contacts were wanted and their path is missing
    /// (`isContactsTrusted` is turned off, then). Also the lists of a complete template, when the caller needs no verdict.
    pub fn recover(cond: &Restriction) -> Self {
        let root = Some(cond);
        let first = nth(root, 0);
        let and0 = nth(first, 1);
        let not0 = inner(nth(and0, 1));
        let not1 = inner(nth(root, 1));
        let list = |r: Option<&Restriction>| strings_of(r).unwrap_or_default();
        Self {
            blocked_emails: list(nth(first, 0)),
            blocked_domains: list(nth(nth(and0, 0), 1)),
            trusted_sender_emails: list(nth(not1, 0)),
            trusted_sender_domains: list(nth(not0, 0)),
            trusted_recipient_emails: list(inner(nth(not1, 1))),
            trusted_recipient_domains: list(inner(nth(not0, 1))),
            contacts: list(nth(not1, 2)),
            trusted_lists_only: false,
        }
    }

    /// Whether the trusted contacts list has its place in the condition (`FixJunkRestriction` turns the trust off when not).
    fn has_contacts_path(cond: &Restriction) -> bool {
        strings_of(nth(inner(nth(Some(cond), 1)), 2)).is_some()
    }

    /// An address of the
    /// mailbox itself in an address list, and an accepted domain (as `domain` or `@domain`) in a domain list, are left out,
    /// both ways, case-insensitively.
    pub fn exclude(&mut self, own: &[String], accepted: &[String]) {
        let is_own = |s: &String| own.iter().any(|o| o.eq_ignore_ascii_case(s));
        let is_accepted = |s: &String| accepted.iter().any(|d| d.eq_ignore_ascii_case(s) || format!("@{d}").eq_ignore_ascii_case(s));
        for l in [&mut self.blocked_emails, &mut self.trusted_sender_emails, &mut self.trusted_recipient_emails, &mut self.contacts] {
            l.retain(|s| !is_own(s));
        }
        for l in [&mut self.blocked_domains, &mut self.trusted_sender_domains, &mut self.trusted_recipient_domains] {
            l.retain(|s| !is_accepted(s));
        }
    }
}

fn strings_of(r: Option<&Restriction>) -> Option<Vec<String>> {
    let Some(Restriction::Or(list)) = r else { return None };
    Some(
        list.iter()
            .filter_map(|c| match c {
                Restriction::Content { value: PropValue::Unicode(s), .. } => Some(s.clone()),
                Restriction::Content { value: PropValue::Str8(b), .. } => Some(String::from_utf8_lossy(b).into_owned()),
                _ => None,
            })
            .collect(),
    )
}

fn nth(r: Option<&Restriction>, i: usize) -> Option<&Restriction> {
    match r? {
        Restriction::And(v) | Restriction::Or(v) => v.get(i),
        _ => None,
    }
}

fn inner(r: Option<&Restriction>) -> Option<&Restriction> {
    match r? {
        Restriction::Not(b) => Some(b.as_ref()),
        Restriction::Sub { inner, .. } => Some(inner.as_ref()),
        _ => None,
    }
}

// ------------------------------------------------------------------------------------------------ the blobs

/// `PidTagExtendedRuleMessageCondition`: the named property header (a u16 count, here 0: the junk lists use well-known
/// properties only), then the restriction in the MS-OXCDATA types with 32-bit And/Or counts (as the lab's own rule holds it).
pub fn encode_condition(r: &Restriction) -> Vec<u8> {
    let mut w = Writer::new();
    w.u16(0);
    write_restriction(&mut w, r);
    w.into_vec()
}

/// The restriction of a `PidTagExtendedRuleMessageCondition`; cut short or with bytes left over is an error.
pub fn decode_condition(b: &[u8]) -> Result<Restriction, String> {
    let mut r = Reader::new(b);
    let n = r.u16().map_err(|e| format!("condition: {e}"))?;
    if n != 0 {
        // A client that names properties in the junk condition is not using the template.
        return Err("condition: named properties".into());
    }
    let res = read_restriction(&mut r, 0)?;
    if !r.is_empty() {
        return Err("condition: trailing bytes".into());
    }
    Ok(res)
}

fn write_restriction(w: &mut Writer, r: &Restriction) {
    let tagged = |w: &mut Writer, tag: PropTag, v: &PropValue| {
        w.u32(tag.0);
        v.write(w, Style::Rop);
    };
    match r {
        Restriction::And(v) | Restriction::Or(v) => {
            w.u8(u8::from(matches!(r, Restriction::Or(_)))).u32(v.len() as u32);
            v.iter().for_each(|c| write_restriction(w, c));
        }
        Restriction::Not(c) => {
            w.u8(2);
            write_restriction(w, c);
        }
        Restriction::Content { fuzzy, tag, value } => {
            w.u8(3).u32(*fuzzy).u32(tag.0);
            tagged(w, *tag, value);
        }
        Restriction::Property { op, tag, value } => {
            w.u8(4).u8(*op).u32(tag.0);
            tagged(w, *tag, value);
        }
        Restriction::Exist(t) => {
            w.u8(8).u32(t.0);
        }
        Restriction::Sub { object, inner } => {
            w.u8(9).u32(*object);
            write_restriction(w, inner);
        }
        // Not part of the junk rule: an always-false empty Or.
        _ => {
            w.u8(1).u32(0);
        }
    }
}

const MAX_DEPTH: usize = ex_rules::restrict::MAX_DEPTH;
/// Children of one And/Or (a safe-senders list can be long; the size of the blob bounds it as well).
const MAX_CHILDREN: usize = 70_000;

/// The inverse of [`write_restriction`] for every restriction type (a client may write others; they are read, and refused by
/// the shape check).
fn read_restriction(r: &mut Reader<'_>, depth: usize) -> Result<Restriction, String> {
    let e = |e: ex_rules::wire::WireError| format!("restriction: {e}");
    if depth > MAX_DEPTH {
        return Err("restriction: nested too deeply".into());
    }
    let tagged = |r: &mut Reader<'_>| PropValue::read_tagged(r, Style::Rop).map_err(|e| format!("restriction: {e}"));
    Ok(match r.u8().map_err(e)? {
        kind @ (0 | 1) => {
            let n = r.u32().map_err(e)? as usize;
            if n > MAX_CHILDREN {
                return Err("restriction: too many children".into());
            }
            // Every child needs at least its type byte.
            r.check_count(n, 1).map_err(e)?;
            let mut v = Vec::with_capacity(n);
            for _ in 0..n {
                v.push(read_restriction(r, depth + 1)?);
            }
            if kind == 0 { Restriction::And(v) } else { Restriction::Or(v) }
        }
        2 => Restriction::Not(Box::new(read_restriction(r, depth + 1)?)),
        3 => {
            let fuzzy = r.u32().map_err(e)?;
            let tag = PropTag(r.u32().map_err(e)?);
            Restriction::Content { fuzzy, tag, value: tagged(r)?.1 }
        }
        4 => {
            let op = r.u8().map_err(e)?;
            let tag = PropTag(r.u32().map_err(e)?);
            Restriction::Property { op, tag, value: tagged(r)?.1 }
        }
        5 => Restriction::CompareProps { op: r.u8().map_err(e)?, a: PropTag(r.u32().map_err(e)?), b: PropTag(r.u32().map_err(e)?) },
        6 => Restriction::Bitmask { nez: r.u8().map_err(e)? != 0, tag: PropTag(r.u32().map_err(e)?), mask: r.u32().map_err(e)? },
        7 => Restriction::Size { op: r.u8().map_err(e)?, tag: PropTag(r.u32().map_err(e)?), size: r.u32().map_err(e)? },
        8 => Restriction::Exist(PropTag(r.u32().map_err(e)?)),
        9 => {
            let object = r.u32().map_err(e)?;
            Restriction::Sub { object, inner: Box::new(read_restriction(r, depth + 1)?) }
        }
        0x0A => {
            let n = r.u8().map_err(e)? as usize;
            for _ in 0..n {
                tagged(r)?;
            }
            let inner = if r.u8().map_err(e)? != 0 { Some(Box::new(read_restriction(r, depth + 1)?)) } else { None };
            Restriction::Comment { inner }
        }
        0x0B => {
            let count = r.u32().map_err(e)?;
            Restriction::Count { count, inner: Box::new(read_restriction(r, depth + 1)?) }
        }
        other => return Err(format!("restriction: unknown type {other:#x}")),
    })
}

/// `PidTagExtendedRuleMessageActions`: the named property header with the `junkemailmovestamp` name, a u32 version (1), a
/// u32 action count and per action a u32 length and the block (type u8, flavor u32, flags u32, data). The bytes are the
/// lab's: the move names the mailbox by its 16-byte GUID and the folder by its 46-byte entry id (`ScrubMoveCopyActions`), the tag
/// is an Integer64.
pub fn encode_actions(stamp_id: u16, mailbox_guid: &Uuid, junk_folder_eid: &[u8], stamp: u32) -> Vec<u8> {
    let mut w = Writer::new();
    // NamedPropertyInformation: count, property ids, the size of the entries, then per name: kind 1 (string), set GUID, the
    // length in bytes (u8) and the UTF-16 name with its NUL.
    let name: Vec<u8> = STAMP_NAME.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
    let mut entries = Writer::new();
    entries.u8(1).guid(&PS_PUBLIC_STRINGS).u8(name.len().min(254) as u8).bytes(&name[..name.len().min(254)]);
    w.u16(1).u16(stamp_id).u32(entries.len() as u32).bytes(entries.as_slice());
    w.u32(1).u32(2);
    let mut mv = Writer::new();
    mv.u8(op::MOVE).u32(0).u32(0).u32(16).guid(mailbox_guid).u32(junk_folder_eid.len() as u32).bytes(junk_folder_eid);
    w.u32(mv.len() as u32).bytes(mv.as_slice());
    let tag = RuleAction { kind: op::TAG, flavor: 0, flags: 0, data: ActionData::Tag(PropTag::new(stamp_id, pt::I8), PropValue::I64(i64::from(stamp))) };
    let mut b = Writer::new();
    rule::write_action(&mut b, &tag);
    let body = &b.as_slice()[2..];
    w.u32(body.len() as u32).bytes(body);
    w.into_vec()
}

/// `Rule.ProviderData.ToByteArray`: version 1, search key 0, the time stamp (a FILETIME).
fn provider_data(now: chrono::DateTime<chrono::Utc>) -> Vec<u8> {
    let mut w = Writer::new();
    w.u32(1).u32(0).u64(pv::filetime(now));
    w.into_vec()
}

fn move_stamp(junk_folder_eid: &[u8]) -> u32 {
    crate::view::compute_crc(0, junk_folder_eid)
}

// ------------------------------------------------------------------------------------------------ the message

fn prop_i32(m: &pv::PropMap, id: u16) -> Option<i32> {
    match m.get(&id)? {
        PropValue::I32(v) => Some(*v),
        _ => None,
    }
}

fn prop_text(m: &pv::PropMap, id: u16) -> Option<String> {
    match m.get(&id)? {
        PropValue::Unicode(s) => Some(s.clone()),
        PropValue::Str8(b) => Some(String::from_utf8_lossy(b).into_owned()),
        _ => None,
    }
}

/// The junk rule message in the Inbox, if there is one.
async fn find(env: &Env, inbox: i64) -> Option<(Item, pv::PropMap)> {
    let items = env.store().items_filtered(env.account(), inbox, Some(true)).await.ok()?;
    for it in items.into_iter().filter(|i| i.item_class.eq_ignore_ascii_case(CLASS)) {
        let overlay = pv::from_blobs(&env.store().item_overlay(env.account(), it.id).await.ok()?);
        // The extended rule named "Junk E-mail Rule".
        if prop_text(&overlay, id::NAME).as_deref() == Some(NAME) {
            return Some((it, overlay));
        }
    }
    None
}

async fn load_config(env: &Env) -> (JunkConfig, Option<serde_json::Value>) {
    let value = env.store().get_config(env.account(), CONFIG_KEY).await.ok().flatten();
    let config = value.clone().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    (config, value)
}

async fn contacts_of(env: &Env) -> Vec<String> {
    let store = env.store();
    let Ok(folder) = store.folder_by_role(env.account(), FolderRole::Contacts).await else { return Vec::new() };
    let Ok(items) = store.items(env.account(), folder.id).await else { return Vec::new() };
    let mut out: Vec<String> = Vec::new();
    for it in items {
        for a in ex_pim::Contact::from_props(&it.props).email_addresses() {
            if out.len() < MAX_CONTACTS && !a.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(&a)) {
                out.push(a);
            }
        }
    }
    out
}

/// The addresses of the mailbox and the accepted domains (`GetUserProxyAddressCollection`, `GetAcceptedDomainsCollection`).
async fn own_and_accepted(env: &Env) -> (Vec<String>, Vec<String>) {
    let mut own = vec![env.identity.address.clone()];
    own.extend(env.store().addresses(env.account()).await.unwrap_or_default());
    (own, env.state.accepted_domains().names())
}

/// The properties of the message for `config`. `previous` is the message being replaced (its junk threshold is kept unless the
/// mode changed).
async fn blobs(env: &Env, config: &JunkConfig, previous_threshold: Option<i32>) -> Option<Vec<PropBlob>> {
    let store = env.store();
    let junk_row = env.folders.role(FolderRole::JunkEmail)?;
    let junk_eid = env.folder_entry_id(junk_row);
    let stamp_id = store.named_property_ids(env.account(), &[NamedPropKey::Name { guid: PS_PUBLIC_STRINGS, name: STAMP_NAME.to_owned() }], true).await.ok()?.first().copied().flatten()?;
    let contacts = if config.contacts_trusted { contacts_of(env).await } else { Vec::new() };
    let mut lists = Lists::from_config(config, contacts);
    let (own, accepted) = own_and_accepted(env).await;
    lists.exclude(&own, &accepted);
    let now = chrono::Utc::now();
    let state = (if config.enabled { ENABLED } else { 0 }) | EXIT_AFTER_EXECUTION | SKIP_IF_SCL_IS_SAFE;
    let mut out = vec![
        pv::to_blob(id::STATE, &PropValue::I32(state)),
        pv::to_blob(id::USER_FLAGS, &PropValue::I32(0)),
        pv::to_blob(id::PROVIDER, &PropValue::Unicode(PROVIDER.into())),
        pv::to_blob(id::NAME, &PropValue::Unicode(NAME.into())),
        pv::to_blob(id::LEVEL, &PropValue::I32(0)),
        pv::to_blob(id::PROVIDER_DATA, &PropValue::Binary(provider_data(now))),
        pv::to_blob(id::SEQUENCE, &PropValue::I32(0)),
        pv::to_blob(id::EXT_CONDITION, &PropValue::Binary(encode_condition(&lists.condition()))),
        pv::to_blob(id::EXT_ACTIONS, &PropValue::Binary(encode_actions(stamp_id, &env.identity.mailbox_guid, &junk_eid, move_stamp(&junk_eid)))),
        // `lastContactsUpdate` is `ExDateTime.MinValue` until the contacts were read.
        pv::to_blob(id::REPORT_TIME, &PropValue::SysTime(if config.contacts_trusted { pv::filetime(now) } else { 0 })),
        pv::to_blob(id::JUNK_INCLUDE_CONTACTS, &PropValue::I32(i32::from(config.contacts_trusted))),
    ];
    // `PidTagJunkThreshold` is written only when the safe-lists-only mode was touched (`safeListsOnlyDirty`): the mode itself,
    // else the level the mailbox had (6, low, by default).
    let threshold = if config.trusted_lists_only {
        Some(THRESHOLD_TRUSTED_ONLY)
    } else {
        previous_threshold.map(|t| if t == THRESHOLD_TRUSTED_ONLY { THRESHOLD_LOW } else { t })
    };
    if let Some(t) = threshold {
        out.push(pv::to_blob(id::JUNK_THRESHOLD, &PropValue::I32(t)));
    }
    Some(out)
}

async fn set_marker(env: &Env, config: &JunkConfig) {
    let v = serde_json::to_value(config).unwrap_or_default();
    if let Err(e) = env.store().set_config(env.account(), MARKER_KEY, Some(&v)).await {
        tracing::warn!(error = %e, "junk e-mail rule marker not saved");
    }
}

/// Makes the message exist and follow the config: the equivalent of `JunkEmailOptionsAssistant.EnsureJunkEmailRule` (create it,
/// enabled, with empty lists, when the mailbox has none and never had one) and of `JunkEmailRule.Save` after a change of the
/// lists by `Set-MailboxJunkEmailConfiguration` (the message is regenerated when the config differs from what it was made from).
/// Failures are logged: a client that cannot get the message still works.
pub async fn ensure(env: &Env) {
    if env.public {
        return;
    }
    let Some(inbox) = env.folders.role(FolderRole::Inbox) else { return };
    let (config, stored) = load_config(env).await;
    let marker = env.store().get_config(env.account(), MARKER_KEY).await.ok().flatten();
    let found = find(env, inbox).await;
    let changed = marker.as_ref() != Some(&serde_json::to_value(&config).unwrap_or_default());
    match (&found, &marker) {
        // Present and made from (or read into) this config.
        (Some(_), Some(_)) if !changed => return,
        // Gone, and the config has not moved since: a client deleted it (`JunkEmailRule.Clear`); it stays gone.
        (None, Some(_)) if !changed => return,
        _ => {}
    }
    let previous = found.as_ref().and_then(|(_, o)| prop_i32(o, id::JUNK_THRESHOLD));
    let Some(props) = blobs(env, &config, previous).await else {
        tracing::warn!("junk e-mail rule not generated: the Junk Email folder is missing");
        return;
    };
    // The message already holds this config (a client saved it a moment ago): nothing to write.
    if let Some((_, o)) = &found {
        let new = pv::from_blobs(&props);
        if [id::STATE, id::EXT_CONDITION, id::JUNK_INCLUDE_CONTACTS, id::JUNK_THRESHOLD].iter().all(|t| new.get(t) == o.get(t)) {
            set_marker(env, &config).await;
            return;
        }
    }
    let result = match found {
        Some((it, _)) => {
            // Keep what Outlook keeps on the message itself (the three client-side junk options, anything it added).
            let overlay_delete = if previous.is_some() && props.iter().all(|b| (b.tag >> 16) as u16 != id::JUNK_THRESHOLD) { vec![id::JUNK_THRESHOLD] } else { Vec::new() };
            env.store().update_message(env.account(), it.id, MessageUpdate { overlay_set: props, overlay_delete, ..Default::default() }).await
        }
        None => env.store().create_message(env.account(), inbox, NewMessage { item_class: CLASS.into(), associated: true, props: serde_json::json!({}), overlay: props, ..Default::default() }).await,
    };
    if let Err(e) = result {
        tracing::warn!(error = %e, "junk e-mail rule not saved");
        return;
    }
    // A config that was never saved is the default one: the marker records what the message holds, not that a config exists.
    let _ = stored;
    set_marker(env, &config).await;
}

/// The environment a background write to the mailbox works in (what a logon of the owner would build).
async fn owner_env(state: &ex_http::AppState, account: i64) -> Option<Env> {
    let acct = state.store.account(account).await.ok()?;
    let identity = Arc::new(crate::ids::MailboxIdentity::new(account, &acct.primary_address, &acct.display_name, &state.config.hostname));
    let named = crate::named::NamedMap::default();
    named.load(&state.store, account).await;
    let folders = crate::env::Folders::load(&state.store, account).await.ok()?;
    let access = crate::rights::Access::owner(account, acct.display_name.clone(), identity.address_book_entry_id());
    Some(Env { state: state.clone(), identity, named: Arc::new(named), folders: Arc::new(folders), cpid: 1252, access: Arc::new(access), public: false })
}

/// Writes the rule message of `account` from its config now.
pub async fn sync_account(state: &ex_http::AppState, account: i64) {
    if let Some(env) = owner_env(state, account).await {
        ensure(&env).await;
    }
}

/// How often the config is looked at for a change made by another writer (the admin CLI is another process; OWA, EWS and
/// the shell write the config in this one). Same cadence as the accepted domains.
const WATCH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// Follows the junk config of every mailbox: when it changed since the last look, the rule message is written
/// ([`sync_account`]). The first pass looks at every mailbox, so a change made while the
/// server was down is not lost. Runs until the process ends.
pub async fn watch(state: ex_http::AppState) {
    let mut seen: std::collections::HashMap<i64, i64> = std::collections::HashMap::new();
    let mut tick = tokio::time::interval(WATCH_INTERVAL);
    loop {
        tick.tick().await;
        let rows = match state.store.config_modseqs(CONFIG_KEY).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "junk e-mail configuration watch failed");
                continue;
            }
        };
        for (account, modseq) in rows {
            // The first pass also looks at every mailbox: a change made while the server was down or restarting (the admin CLI
            // writes the database directly) is not lost; `ensure` writes nothing when the message already follows the config.
            if seen.insert(account, modseq) != Some(modseq) {
                sync_account(&state, account).await;
            }
        }
    }
}

/// Whether a saved message is the junk rule: an associated message of the extended rule class in the Inbox.
pub fn is_candidate(env: &Env, item: &Item) -> bool {
    env.folders.role(FolderRole::Inbox) == Some(item.folder_id) && item.flags.contains(Flags::ASSOCIATED) && item.item_class.eq_ignore_ascii_case(CLASS)
}

/// Outlook saved the message: what it holds is the config.
pub async fn saved(env: &Env, item: &Item) {
    if !is_candidate(env, item) {
        return;
    }
    let overlay = match env.store().item_overlay(env.account(), item.id).await {
        Ok(b) => pv::from_blobs(&b),
        Err(_) => return,
    };
    if prop_text(&overlay, id::NAME).as_deref() != Some(NAME) {
        return;
    }
    let (mut config, _) = load_config(env).await;
    if let Some(s) = prop_i32(&overlay, id::STATE) {
        config.enabled = s & ENABLED != 0;
    }
    if let Some(c) = prop_i32(&overlay, id::JUNK_INCLUDE_CONTACTS) {
        config.contacts_trusted = c > 0;
    }
    let by_threshold = prop_i32(&overlay, id::JUNK_THRESHOLD).map(|t| t == THRESHOLD_TRUSTED_ONLY);
    let parsed = match overlay.get(&id::EXT_CONDITION) {
        Some(PropValue::Binary(b)) => decode_condition(b).and_then(|r| Lists::from_condition(&r)),
        _ => Err("the rule message has no condition".into()),
    };
    let (own, accepted) = own_and_accepted(env).await;
    match parsed {
        Ok(mut lists) => {
            lists.exclude(&own, &accepted);
            config = lists.into_config(config);
        }
        Err(e) => {
            // Not the template's shape: each list from its own path (empty when it is missing),
            // the mode from `PidTagJunkThreshold` alone, the contacts trust off when their path is gone.
            tracing::warn!(error = %e, "junk e-mail rule: not the template's shape, the lists are read by path");
            match overlay.get(&id::EXT_CONDITION).and_then(|v| if let PropValue::Binary(b) = v { decode_condition(b).ok() } else { None }) {
                Some(cond) => {
                    let mut lists = Lists::recover(&cond);
                    lists.exclude(&own, &accepted);
                    lists.trusted_lists_only = by_threshold.unwrap_or(false);
                    if config.contacts_trusted && !Lists::has_contacts_path(&cond) {
                        config.contacts_trusted = false;
                    }
                    config = lists.into_config(config);
                }
                // A condition that cannot be read at all: nothing of it can be taken, what the server holds stays.
                None => {
                    if let Some(only) = by_threshold {
                        config.trusted_lists_only = only;
                    }
                }
            }
        }
    }
    let value = serde_json::to_value(&config).unwrap_or_default();
    if let Err(e) = env.store().set_config(env.account(), CONFIG_KEY, Some(&value)).await {
        tracing::warn!(error = %e, "junk e-mail configuration not saved");
        return;
    }
    set_marker(env, &config).await;
}

/// Outlook deleted the message. Delivery here follows the
/// config, so the config is the default with the filter off, and the message is not made again until the config changes.
pub async fn removed(env: &Env, item: &Item) {
    if !is_candidate(env, item) {
        return;
    }
    let config = JunkConfig { enabled: false, ..JunkConfig::default() };
    let value = serde_json::to_value(&config).unwrap_or_default();
    if let Err(e) = env.store().set_config(env.account(), CONFIG_KEY, Some(&value)).await {
        tracing::warn!(error = %e, "junk e-mail configuration not saved");
        return;
    }
    set_marker(env, &config).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD as B64};

    /// `PidTagExtendedRuleMessageCondition` of the lab's own `Junk E-mail Rule` (Exchange SE 15.2.2562.57, empty lists).
    const LAB_JUNK_CONDITION: &str = "AAAAAgAAAAECAAAAAQAAAAAAAgAAAAECAAAAAAIAAAAIAwB2QAQCAwB2QAMAdkD/////AQAAAAACAQIAAAABAAAAAAkNABIOAQAAAAACAQMAAAABAAAAAAkNABIOAQAAAAABAAAAAA==";
    /// `PidTagExtendedRuleMessageActions` of the same message: a move to the Junk Email folder and the move stamp (id 0x8323).
    const LAB_JUNK_ACTIONS: &str = "AQAjg4QAAAABKQMCAAAAAADAAAAAAAAARnJoAHQAdABwADoALwAvAHMAYwBoAGUAbQBhAHMALgBtAGkAYwByAG8AcwBvAGYAdAAuAGMAbwBtAC8AZQB4AGMAaABhAG4AZwBlAC8AagB1AG4AawBlAG0AYQBpAGwAbQBvAHYAZQBzAHQAYQBtAHAAAAABAAAAAgAAAE8AAAABAAAAAAAAAAAQAAAAagfvYkkxIEm4DEw+4c8mmC4AAAAAAAAA9icoSNaHCkuB2XAPM0LsOAEAYHunY5vDTUmnbtte2HDBNQAAAAABIgAAFQAAAAkAAAAAAAAAABQAI4PO22ydAAAAAA==";

    #[test]
    fn the_empty_template_is_the_labs_condition_byte_for_byte() {
        let lab = B64.decode(LAB_JUNK_CONDITION).unwrap();
        let mine = encode_condition(&Lists::default().condition());
        assert_eq!(mine, lab);
        // And the lab's bytes read back as the template with empty lists.
        let l = Lists::from_condition(&decode_condition(&lab).unwrap()).unwrap();
        assert_eq!(l, Lists::default());
    }

    #[test]
    fn the_actions_are_the_labs_byte_for_byte() {
        let lab = B64.decode(LAB_JUNK_ACTIONS).unwrap();
        // The lab's mailbox GUID, junk folder entry id and move stamp, taken out of its own bytes: the named property header is
        // 140 bytes, then version, count, the length of the move block (4 each), its type, flavor and flags (9) and the GUID's length.
        assert_eq!(&lab[161..165], &[16, 0, 0, 0]);
        let guid = Reader::new(&lab[165..181]).guid().unwrap();
        assert_eq!(&lab[181..185], &[46, 0, 0, 0]);
        let folder = lab[185..231].to_vec();
        let stamp = u32::from_le_bytes(lab[lab.len() - 8..lab.len() - 4].try_into().unwrap());
        assert_eq!(stamp, 0x9d6c_dbce);
        assert_eq!(encode_actions(0x8323, &guid, &folder, stamp), lab);
    }

    #[test]
    fn lists_round_trip_through_the_condition() {
        let config = JunkConfig {
            enabled: true,
            trusted_lists_only: false,
            contacts_trusted: false,
            trusted_senders_and_domains: vec!["friend@good.test".into(), "good.test".into()],
            blocked_senders_and_domains: vec!["spam@bad.test".into(), "evil.test".into()],
            trusted_recipients_and_domains: vec!["list@good.test".into(), "lists.test".into()],
        };
        let lists = Lists::from_config(&config, vec![]);
        // Domains are written as "@domain" and matched as a substring, addresses as the whole string; both ignore case.
        assert_eq!(lists.blocked_domains, ["@evil.test"]);
        let blob = encode_condition(&lists.condition());
        let back = Lists::from_condition(&decode_condition(&blob).unwrap()).unwrap();
        assert_eq!(back, lists);
        assert_eq!(back.into_config(JunkConfig::default()).blocked_senders_and_domains, ["spam@bad.test", "evil.test"]);
        // Safe lists only: the sender address type replaces the spam confidence level in the condition.
        let only = Lists { trusted_lists_only: true, ..Lists::default() };
        assert!(Lists::from_condition(&decode_condition(&encode_condition(&only.condition())).unwrap()).unwrap().trusted_lists_only);
        // Anything that is not the template is refused, and cut-off blobs never panic.
        assert!(Lists::from_condition(&Restriction::Exist(SPAM_LEVEL)).is_err());
        for n in 0..blob.len() {
            assert!(decode_condition(&blob[..n]).is_err());
        }
    }
}
