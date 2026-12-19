//! The out-of-office (automatic replies) setting, shared by ActiveSync, EWS and SMTP delivery.
//! Stored per account under the config key `oof`. Like Exchange's OOF assistant, saving the setting maintains up to
//! three OOF rules (internal senders, known external senders, all external senders; `oof.rules`) whose ids key the
//! OOF history (`crate::oof_history`, kept as `PidTagOofHistory` in the mailbox's "Freebusy Data" folder).

use crate::common::Body;
use crate::oof_history::OofHistory;
use chrono::{DateTime, Utc};
use ex_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const KEY: &str = "oof";
/// The OOF rules the setting generated (`RuleGenerator`).
pub const RULES_KEY: &str = "oof.rules";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OofState {
    #[default]
    Disabled,
    Enabled,
    Scheduled,
}

impl OofState {
    pub fn ews_name(self) -> &'static str {
        match self {
            Self::Disabled => "Disabled",
            Self::Enabled => "Enabled",
            Self::Scheduled => "Scheduled",
        }
    }
    pub fn from_ews(s: &str) -> Option<Self> {
        [Self::Disabled, Self::Enabled, Self::Scheduled].into_iter().find(|v| v.ews_name().eq_ignore_ascii_case(s.trim()))
    }
    /// EAS `OofState`: 0 disabled, 1 global, 2 time based.
    pub fn eas(self) -> i64 {
        self as i64
    }
    pub fn from_eas(v: i64) -> Self {
        match v {
            1 => Self::Enabled,
            2 => Self::Scheduled,
            _ => Self::Disabled,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Audience {
    None,
    /// External senders who are in the user's Contacts.
    Known,
    #[default]
    All,
}

impl Audience {
    pub fn ews_name(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Known => "Known",
            Self::All => "All",
        }
    }
    pub fn from_ews(s: &str) -> Option<Self> {
        [Self::None, Self::Known, Self::All].into_iter().find(|v| v.ews_name().eq_ignore_ascii_case(s.trim()))
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Oof {
    pub state: OofState,
    pub start: Option<DateTime<Utc>>,
    pub end: Option<DateTime<Utc>>,
    pub internal_reply: String,
    pub external_reply: String,
    pub external_audience: Audience,
    /// When the setting was switched to `Enabled` (identifies the reply period of an unscheduled OOF).
    pub activated_at: Option<DateTime<Utc>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Oof {
    pub fn to_props(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| serde_json::json!({}))
    }
    pub fn from_props(v: &Value) -> Self {
        crate::tolerant(v)
    }

    /// The mailbox policy on saving: `ExternalOofOptions` `InternalOnly` forces the external audience to `None`.
    pub fn apply_policy(&mut self, allow_external: bool) {
        if !allow_external && self.external_audience != Audience::None {
            self.external_audience = Audience::None;
        }
    }

    /// Whether automatic replies are being sent at `now`.
    pub fn is_active(&self, now: DateTime<Utc>) -> bool {
        match self.state {
            OofState::Disabled => false,
            OofState::Enabled => true,
            OofState::Scheduled => match (self.start, self.end) {
                (Some(s), Some(e)) => s <= now && now < e,
                _ => false,
            },
        }
    }

    /// The text to send to a sender, or `None` when the settings say not to reply.
    /// `internal`: the sender is in one of our accepted domains; `known`: external sender in the contacts.
    pub fn reply_text(&self, internal: bool, known: bool) -> Option<&str> {
        let text = if internal {
            &self.internal_reply
        } else {
            match self.external_audience {
                Audience::None => return None,
                Audience::Known if !known => return None,
                _ => &self.external_reply,
            }
        };
        (!reply_is_empty(text)).then_some(text.as_str())
    }

    pub async fn load(store: &Store, account_id: i64) -> ex_store::Result<Oof> {
        Ok(store.get_config(account_id, KEY).await?.map(|v| Oof::from_props(&v)).unwrap_or_default())
    }

    /// Saves the setting; switching to `Enabled` starts a new reply period.
    pub async fn save(&mut self, store: &Store, account_id: i64) -> ex_store::Result<()> {
        let before = Oof::load(store, account_id).await?;
        if self.state == OofState::Enabled {
            self.activated_at = if before.state == OofState::Enabled { before.activated_at.or_else(|| Some(Utc::now())) } else { Some(Utc::now()) };
        }
        store.set_config(account_id, KEY, Some(&self.to_props())).await?;
        self.write_settings_message(store, account_id).await?;
        OofRules::sync(store, account_id, self).await
    }

    /// Whether the OOF rule of `kind` exists for these settings: the sender group is enabled and its reply has content.
    pub fn rule_enabled(&self, kind: RuleKind) -> bool {
        if self.state == OofState::Disabled || reply_is_empty(self.reply_of(kind)) {
            return false;
        }
        match kind {
            RuleKind::Internal => true,
            RuleKind::KnownExternal => self.external_audience == Audience::Known,
            RuleKind::AllExternal => self.external_audience == Audience::All,
        }
    }

    /// The reply body the rule of `kind` sends.
    pub fn reply_of(&self, kind: RuleKind) -> &str {
        match kind {
            RuleKind::Internal => &self.internal_reply,
            RuleKind::KnownExternal | RuleKind::AllExternal => &self.external_reply,
        }
    }

    /// The OOF rules that fire for a message, in execution sequence (the internal rule 8, the external ones 9).
    /// `known`: the sender is one of the mailbox's contacts.
    pub fn fired_rules(&self, known: bool) -> Vec<RuleKind> {
        RuleKind::ALL.into_iter().filter(|k| self.rule_enabled(*k) && (*k != RuleKind::KnownExternal || known)).collect()
    }
}

/// The class of the message that keeps the settings (`UserOofSettingsStorage.settingsStorageHandler`).
pub const SETTINGS_CLASS: &str = "IPM.Microsoft.OOF.UserOofSettings";

/// The class of the message that logs the OOF rule changes (`OofRulesLog.LogMessageClass`).
pub const OOF_RULES_LOG_CLASS: &str = "IPM.Microsoft.OOFRules.Log";

fn xml_escape(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '&' => "&amp;".to_owned(),
            '<' => "&lt;".to_owned(),
            '>' => "&gt;".to_owned(),
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => format!("&#x{:X};", c as u32),
            c => c.to_string(),
        })
        .collect()
}

impl Oof {
    /// The XML `UserOofSettingsStorage.SaveUserOofSettings` writes into the message body (`UserOofSettingsSerializer` through
    /// `XmlSerializer`: elements in declaration order, the `Duration` children in the EWS types namespace, a null
    /// `UserChangeTime` as `xsi:nil`). A setting that is not scheduled has the window `LoadUserOofSettings` gives it: the
    /// current hour to the same hour of the next day.
    pub fn settings_xml(&self, now: DateTime<Utc>) -> String {
        use chrono::{Duration, Timelike};
        const TYPES: &str = "http://schemas.microsoft.com/exchange/services/2006/types";
        let hour = now.with_minute(0).and_then(|t| t.with_second(0)).and_then(|t| t.with_nanosecond(0)).unwrap_or(now);
        let (start, end) = match (self.state, self.start, self.end) {
            (OofState::Scheduled, Some(s), Some(e)) => (s, e),
            _ => (hour, hour + Duration::days(1)),
        };
        let stamp = |t: DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let reply = |name: &str, message: &str| format!("<{name}><Message>{}</Message></{name}>", xml_escape(message));
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-16\"?><UserOofSettings xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\">\
             <Duration><StartTime xmlns=\"{TYPES}\">{}</StartTime><EndTime xmlns=\"{TYPES}\">{}</EndTime></Duration>\
             <OofState>{}</OofState><DeclineEventsForScheduledOOF>false</DeclineEventsForScheduledOOF><DeclineAllEventsForScheduledOOF>false</DeclineAllEventsForScheduledOOF>\
             <CreateOOFEvent>false</CreateOOFEvent><AutoDeclineFutureRequestsWhenOOF>false</AutoDeclineFutureRequestsWhenOOF>\
             <ExternalAudience>{}</ExternalAudience>{}{}{}<SetByLegacyClient>false</SetByLegacyClient><UserChangeTime xsi:nil=\"true\" /></UserOofSettings>",
            stamp(start),
            stamp(end),
            self.state.ews_name(),
            self.external_audience.ews_name(),
            reply("InternalReply", &self.internal_reply),
            reply("ExternalReply", &self.external_reply),
            reply("DeclineMeetingReply", ""),
        )
    }

    /// Keeps the `IPM.Microsoft.OOF.UserOofSettings` message of the mailbox root in step with the setting
    /// (`UserOofSettingsStorage.SaveUserOofSettings` -> `SingleInstanceItemHandler.SetItemContent` in `DefaultFolderType.Configuration`).
    /// The setting in the account config stays the source of truth.
    async fn write_settings_message(&self, store: &Store, account_id: i64) -> ex_store::Result<()> {
        let root = store.folder_by_role(account_id, ex_store::FolderRole::Root).await?;
        store.set_single_instance_message(account_id, root.id, SETTINGS_CLASS, &self.settings_xml(Utc::now())).await?;
        let entry = format!("{} : \n ClientInfo: exmail\n", Utc::now().format("%-m/%-d/%Y %-I:%M:%S %p"));
        store.append_quick_log(account_id, root.id, OOF_RULES_LOG_CLASS, &entry, 40).await?;
        Ok(())
    }
}

/// `RuleGenerator.IsEmptyString`: a reply is empty when its HTML has no text.
pub fn reply_is_empty(message: &str) -> bool {
    Body::html(message).as_plain().trim().is_empty()
}

/// The three OOF rules `RuleGenerator` maintains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleKind {
    /// `Microsoft.Exchange.OOF.InternalSenders.Global`, template class `IPM.Note.Rules.OofTemplate.Microsoft`.
    Internal,
    /// `Microsoft.Exchange.OOF.KnownExternalSenders.Global`, template class `IPM.Note.Rules.ExternalOofTemplate.Microsoft`.
    KnownExternal,
    /// `Microsoft.Exchange.OOF.AllExternalSenders.Global`, template class `IPM.Note.Rules.ExternalOofTemplate.Microsoft`.
    AllExternal,
}

impl RuleKind {
    pub const ALL: [RuleKind; 3] = [RuleKind::Internal, RuleKind::KnownExternal, RuleKind::AllExternal];

    pub fn rule_name(self) -> &'static str {
        match self {
            Self::Internal => "Microsoft.Exchange.OOF.InternalSenders.Global",
            Self::KnownExternal => "Microsoft.Exchange.OOF.KnownExternalSenders.Global",
            Self::AllExternal => "Microsoft.Exchange.OOF.AllExternalSenders.Global",
        }
    }

    pub fn template_class(self) -> &'static str {
        match self {
            Self::Internal => "IPM.Note.Rules.OofTemplate.Microsoft",
            Self::KnownExternal | Self::AllExternal => "IPM.Note.Rules.ExternalOofTemplate.Microsoft",
        }
    }

    /// Whether the reply of this rule reaches a sender: the transport drops the external reply to an internal
    /// recipient and (with the default remote domain) the internal reply to an external one.
    pub fn reaches(self, internal_sender: bool) -> bool {
        (self == Self::Internal) == internal_sender
    }
}

/// What an OOF rule was generated from; a change of the reply text or the schedule clears the rule's history.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
struct RuleState {
    /// The global id of the rule (22 bytes, hex).
    id: String,
    /// Plain text of the reply the rule was generated with.
    text: String,
    start: Option<i64>,
    end: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct OofRules {
    internal: Option<RuleState>,
    known: Option<RuleState>,
    all: Option<RuleState>,
}

impl OofRules {
    fn slot(&mut self, kind: RuleKind) -> &mut Option<RuleState> {
        match kind {
            RuleKind::Internal => &mut self.internal,
            RuleKind::KnownExternal => &mut self.known,
            RuleKind::AllExternal => &mut self.all,
        }
    }

    pub async fn load(store: &Store, account_id: i64) -> ex_store::Result<OofRules> {
        Ok(store.get_config(account_id, RULES_KEY).await?.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default())
    }

    /// The global id of the rule, as the OOF history stores it.
    pub fn rule_id(&self, kind: RuleKind) -> Option<Vec<u8>> {
        let s = match kind {
            RuleKind::Internal => &self.internal,
            RuleKind::KnownExternal => &self.known,
            RuleKind::AllExternal => &self.all,
        };
        s.as_ref().and_then(|s| unhex(&s.id))
    }

    /// Makes the rules match the settings, as the OOF assistant does when the settings are saved: creates a rule
    /// for each enabled sender group, drops those that are no longer wanted, and clears the history of a rule whose
    /// reply text or schedule changed (and all of it when OOF is turned off).
    pub async fn sync(store: &Store, account_id: i64, oof: &Oof) -> ex_store::Result<()> {
        let mut rules = OofRules::load(store, account_id).await?;
        let before = rules.clone();
        let mut history = OofHistory::load(store, account_id).await;
        let (start, end) = match oof.state {
            OofState::Scheduled => (oof.start.map(|d| d.timestamp()), oof.end.map(|d| d.timestamp())),
            _ => (None, None),
        };
        for kind in RuleKind::ALL {
            let wanted = oof.rule_enabled(kind);
            let text = Body::html(oof.reply_of(kind)).as_plain();
            let slot = rules.slot(kind);
            if !wanted {
                *slot = None;
                continue;
            }
            match slot {
                None => *slot = Some(RuleState { id: new_rule_id(), text, start, end }),
                Some(r) => {
                    if r.text != text || r.start != start || r.end != end {
                        if let (Some((h, _)), Some(id)) = (history.as_mut(), unhex(&r.id)) {
                            h.remove_rule(&id);
                        }
                        r.text = text;
                        r.start = start;
                        r.end = end;
                    }
                }
            }
        }
        if oof.state == OofState::Disabled
            && let Some((h, _)) = history.as_mut()
        {
            h.reset();
        }
        if rules != before {
            let v = serde_json::to_value(&rules).unwrap_or_default();
            store.set_config(account_id, RULES_KEY, Some(&v)).await?;
        }
        if let Some((h, folder)) = history.as_mut() {
            h.save(store, account_id, *folder).await?;
        }
        Ok(())
    }

    /// Creates the rules of settings that were stored without them (older data), without touching the history.
    pub async fn ensure(store: &Store, account_id: i64, oof: &Oof) -> ex_store::Result<OofRules> {
        let mut rules = OofRules::load(store, account_id).await?;
        let mut changed = false;
        for kind in RuleKind::ALL {
            if oof.rule_enabled(kind) && rules.slot(kind).is_none() {
                let (start, end) = match oof.state {
                    OofState::Scheduled => (oof.start.map(|d| d.timestamp()), oof.end.map(|d| d.timestamp())),
                    _ => (None, None),
                };
                *rules.slot(kind) = Some(RuleState { id: new_rule_id(), text: Body::html(oof.reply_of(kind)).as_plain(), start, end });
                changed = true;
            }
        }
        if changed {
            let v = serde_json::to_value(&rules).unwrap_or_default();
            store.set_config(account_id, RULES_KEY, Some(&v)).await?;
        }
        Ok(rules)
    }
}

fn new_rule_id() -> String {
    let (a, b) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let mut id = a.as_bytes().to_vec();
    id.extend_from_slice(&b.as_bytes()[..6]);
    id.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

