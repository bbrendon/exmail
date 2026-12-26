//! Journal rules (`New-JournalRule`, ...): which messages the journal agent reports, and where the report goes.
//!
//! The rule collection `JournalingVersioned` of the transport settings. `JournalRuleObject.Serialize` turns a rule
//! into the condition: the scope (`Message.ExtendedProperties:Microsoft.Exchange.Journaling.Internal` / `.External` = 1)
//! and the recipient (`isMemberOf` or `isSameUser` of the sender or of an envelope recipient), joined by AND. The one
//! action is `Journal` (`JournalBase.OnExecute`: the address is added to the sorted, case-insensitive unique target list).

use crate::snapshot::Snapshot;
use ex_store::{Loaded, Shape};
use ex_store::Store;
use serde::{Deserialize, Serialize};

const KEY: &str = "journal_rules";
/// More rules than an administrator makes; bounds what is loaded and evaluated per message.
pub const MAX_RULES: usize = 1000;

/// `JournalRuleScope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    Global,
    Internal,
    External,
}

impl Scope {
    pub const NAMES: &'static [&'static str] = &["Global", "Internal", "External"];
    pub fn name(self) -> &'static str {
        match self {
            Scope::Global => "Global",
            Scope::Internal => "Internal",
            Scope::External => "External",
        }
    }
    pub fn parse(s: &str) -> Option<Scope> {
        match s.to_ascii_lowercase().as_str() {
            "global" => Some(Scope::Global),
            "internal" => Some(Scope::Internal),
            "external" => Some(Scope::External),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalRule {
    pub guid: String,
    pub name: String,
    pub enabled: bool,
    /// `Recipient`: an SMTP address; `None` is every message.
    pub recipient: Option<String>,
    /// `JournalEmailAddress`: where the report goes.
    pub address: String,
    pub scope: Scope,
    /// Unix seconds.
    pub changed: i64,
}

/// The rules in creation order.
pub async fn load_all(store: &Store) -> ex_store::Result<Vec<JournalRule>> {
    match store.dir_meta(KEY).await? {
        Some(json) => serde_json::from_str(&json).map_err(|e| ex_store::Error::Invalid(format!("journal rules: {e}"))),
        None => Ok(vec![]),
    }
}

/// The rules, to be changed and given to [`save_all`].
pub async fn edit_all(store: &Store) -> ex_store::Result<Loaded<Vec<JournalRule>>> {
    Ok(Loaded::read(load_all(store).await?))
}

pub async fn save_all(store: &Store, all: &Loaded<Vec<JournalRule>>) -> ex_store::Result<()> {
    let shape = Shape::Objects { id: "guid", name: Some("name"), item: &Shape::Record(&[]) };
    let check = |current: Option<&Vec<JournalRule>>, merged: &mut Vec<JournalRule>| {
        crate::within(current.map_or(0, Vec::len), merged.len(), MAX_RULES, || "The number of rules exceeds the maximum number of rules allowed.".into())
    };
    store.save_dir_meta_checked(KEY, all, shape, None, check).await.map(drop)
}

/// The message as the rules see it (`JournalingRules` reads the same three things).
pub struct Facts<'a> {
    /// `Message.Sender`: the Sender header, else From, else the envelope sender.
    pub sender: &'a str,
    /// `Message.EnvelopeRecipients`.
    pub rcpts: &'a [String],
    /// `SetMailItemScope`: `Microsoft.Exchange.Journaling.Internal` / `.External`.
    pub internal: bool,
    pub external: bool,
}

/// `isSameUser(addr, rule)` or `isMemberOf(addr, rule)`: the address is the rule's address, or a member of the group at it.
fn same_or_member(snap: &Snapshot, addr: &str, rule_addr: &str) -> bool {
    if addr.eq_ignore_ascii_case(rule_addr) {
        return true;
    }
    // The address may be an alias of the rule's mailbox, or a mailbox in the group the rule names.
    let (Some(a), Some(r)) = (snap.resolve(addr), snap.resolve(rule_addr)) else {
        return false;
    };
    use crate::Recipient;
    match (a, r) {
        (Recipient::Mailbox(a), Recipient::Mailbox(r)) => a.id == r.id,
        (Recipient::Mailbox(a), Recipient::Group(g)) => snap.is_member(a.id, g.id),
        (Recipient::Group(a), Recipient::Group(g)) => a.id == g.id || snap.expand_group(g.id).groups.contains(&a.id),
        _ => false,
    }
}

/// Does the rule fire for the message (`RulesEvaluator`: a disabled rule never does)?
pub fn matches(rule: &JournalRule, snap: &Snapshot, f: &Facts<'_>) -> bool {
    if !rule.enabled {
        return false;
    }
    let scope_ok = match rule.scope {
        Scope::Global => true,
        Scope::Internal => f.internal,
        Scope::External => f.external,
    };
    if !scope_ok {
        return false;
    }
    match &rule.recipient {
        None => true,
        Some(r) => same_or_member(snap, f.sender, r) || f.rcpts.iter().any(|a| same_or_member(snap, a, r)),
    }
}

/// `Utils.AddRecipSortedToList`: sorted, case-insensitive unique.
pub fn add_sorted(list: &mut Vec<String>, addr: &str) {
    let pos = list.binary_search_by(|x| x.to_ascii_lowercase().cmp(&addr.to_ascii_lowercase()));
    if let Err(i) = pos {
        list.insert(i, addr.to_owned());
    }
}

/// The addresses to journal to: every matching rule's address.
pub fn targets(rules: &[JournalRule], snap: &Snapshot, f: &Facts<'_>) -> Vec<String> {
    let mut v = Vec::new();
    for r in rules.iter().take(MAX_RULES) {
        if matches(r, snap, f) {
            add_sorted(&mut v, &r.address);
        }
    }
    v
}


const DB_KEY: &str = "database_journal_recipient";

/// `MailboxDatabase.JournalRecipient` (premium journaling), as the primary SMTP address of the recipient; `None` is unset.
/// There is one mailbox database.
pub async fn db_recipient(store: &Store) -> ex_store::Result<Option<String>> {
    Ok(store.dir_meta(DB_KEY).await?.filter(|s| !s.is_empty()))
}

pub async fn set_db_recipient(store: &Store, address: Option<&str>) -> ex_store::Result<()> {
    store.set_dir_meta(DB_KEY, address).await
}
