//! Message moderation settings of a recipient and the categorizer's moderation check.
//!
//! The settings are attributes of the mailbox or group (`ModerationEnabled`, `ModeratedBy`,
//! `BypassModerationFromSendersOrMembers`, `SendModerationNotifications`).

use crate::resolve::TargetRef;
use crate::snapshot::{Snapshot, Target};
use ex_store::Trustee;
use std::collections::BTreeMap;

pub const ENABLED: &str = "moderation_enabled";
/// Lines of `account:<id>` (moderators).
pub const MODERATED_BY: &str = "moderated_by";
/// Lines of `account:<id>` and `group:<id>` (`BypassModerationFrom` and `BypassModerationFromDLMembers`).
pub const BYPASS: &str = "bypass_moderation_from";
/// `Never`, `Internal` or `Always` (the default).
pub const NOTIFICATIONS: &str = "send_moderation_notifications";

/// The most moderators of one recipient (`SetMailEnabledRecipientObjectTask`: `ErrorTooManyModerators`).
pub const MAX_MODERATORS: usize = 25;

/// `TransportModerationNotificationFlags`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Notifications {
    Never,
    Internal,
    #[default]
    Always,
}

impl Notifications {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "never" => Some(Self::Never),
            "internal" => Some(Self::Internal),
            "always" => Some(Self::Always),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Never => "Never",
            Self::Internal => "Internal",
            Self::Always => "Always",
        }
    }
}

/// The moderation settings of one recipient.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Moderation {
    pub enabled: bool,
    pub moderated_by: Vec<Target>,
    pub bypass: Vec<Target>,
    pub notifications: Notifications,
}

pub fn parse_refs(v: Option<&String>) -> Vec<Target> {
    v.map(|s| s.lines().filter_map(TargetRef::parse).map(|r| r.0).collect()).unwrap_or_default()
}

pub fn format_refs(ts: &[Target]) -> String {
    ts.iter().map(|t| TargetRef(*t).to_string()).collect::<Vec<_>>().join("\n")
}

impl Moderation {
    pub fn from_attrs(attrs: &BTreeMap<String, String>) -> Self {
        Moderation {
            enabled: attrs.get(ENABLED).is_some_and(|v| v == "true"),
            moderated_by: parse_refs(attrs.get(MODERATED_BY)),
            bypass: parse_refs(attrs.get(BYPASS)),
            notifications: attrs.get(NOTIFICATIONS).and_then(|v| Notifications::parse(v)).unwrap_or_default(),
        }
    }
}

/// A recipient the sender may not mail without a moderator's approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moderated {
    /// The address the recipient was reached under.
    pub address: String,
    pub target: Target,
    /// Primary SMTP addresses of the moderators (`ModeratedBy`, for a group else its `ManagedBy`, at most 25).
    pub moderators: Vec<String>,
    pub notifications: Notifications,
}

impl Snapshot {
    /// The moderation settings of a mailbox or group.
    pub fn moderation(&self, t: Target) -> Moderation {
        match t {
            Target::Account(_) | Target::Group(_) => self.facts(t).map(|f| Moderation::from_attrs(&f.attrs)).unwrap_or_default(),
            _ => Moderation::default(),
        }
    }

    /// `ADRecipientRestriction.CheckModerationBypass`: is `sender` exempt from the moderation of `t`? The owners of a
    /// group (`ManagedBy`), the moderators and the bypass lists (individuals, members of groups) are.
    fn moderation_bypassed(&self, t: Target, m: &Moderation, sender: Option<i64>) -> bool {
        let Some(sender) = sender else { return false };
        let owners: Vec<Trustee> = match t {
            Target::Group(g) => self.group_owners(g).to_vec(),
            _ => Vec::new(),
        };
        if owners.iter().any(|o| self.covers_individual(*o, sender)) {
            return true;
        }
        if m.moderated_by.iter().any(|x| matches!(x, Target::Account(a) if *a == sender)) {
            return true;
        }
        m.bypass.iter().any(|x| match *x {
            Target::Account(a) => a == sender,
            Target::Group(g) => self.is_member(sender, g),
            _ => false,
        })
    }

    fn covers_individual(&self, t: Trustee, sender: i64) -> bool {
        matches!(t, Trustee::Account(a) if a == sender)
    }

    /// The categorizer's moderation check of one recipient. `Some` when the sender needs approval.
    pub fn moderation_check(&self, t: Target, address: &str, sender: Option<i64>) -> Option<Moderated> {
        let m = self.moderation(t);
        if !m.enabled || self.moderation_bypassed(t, &m, sender) {
            return None;
        }
        let mut targets: Vec<Target> = m.moderated_by.clone();
        if targets.is_empty()
            && let Target::Group(g) = t
        {
            targets = self.group_owners(g).iter().take(MAX_MODERATORS).filter_map(|o| match o {
                Trustee::Account(a) => Some(Target::Account(*a)),
                Trustee::Contact(c) => Some(Target::Contact(*c)),
                _ => None,
            }).collect();
        }
        let mut moderators: Vec<String> = Vec::new();
        for x in targets {
            if let Some(a) = self.facts(x).and_then(|f| f.primary.or(f.external)).filter(|a| a.contains('@'))
                && !moderators.iter().any(|e| e.eq_ignore_ascii_case(&a))
            {
                moderators.push(a);
            }
        }
        Some(Moderated { address: address.to_owned(), target: t, moderators, notifications: m.notifications })
    }
}
