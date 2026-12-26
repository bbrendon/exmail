//! The ActiveSync device access settings: the organization object (`Get-/Set-ActiveSyncOrganizationSettings`), the
//! device access rules (`New-/Get-/Set-/Remove-ActiveSyncDeviceAccessRule`) and the per-mailbox lists and switch of
//! `Get-/Set-CASMailbox` (`ActiveSyncAllowedDeviceIDs`, `ActiveSyncBlockedDeviceIDs`, `ActiveSyncDebugLogging`).
//! The cmdlets write them; `ex-eas` reads them on every request and decides the access state of the device.
//!
//!
//! Storage: the organization object and the rules are JSON documents in the directory settings (`dir_meta`); the
//! mailbox lists are the account setting `casmailbox.activesync` (`account_config`).

use ex_store::{Loaded, Shape};
use ex_store::Store;
use serde::{Deserialize, Serialize};

const ORG_KEY: &str = "activesync.org";
const RULES_KEY: &str = "activesync.rules";
const USER_KEY: &str = "casmailbox.activesync";

/// `DeviceAccessLevel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AccessLevel {
    #[default]
    Allow,
    Block,
    Quarantine,
}

impl AccessLevel {
    pub const NAMES: [&'static str; 3] = ["Allow", "Block", "Quarantine"];
    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize]
    }
    pub fn parse(s: &str) -> Option<AccessLevel> {
        [
            AccessLevel::Allow,
            AccessLevel::Block,
            AccessLevel::Quarantine,
        ]
        .into_iter()
        .find(|l| l.name().eq_ignore_ascii_case(s.trim()))
    }
}

/// `DeviceAccessCharacteristic`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Characteristic {
    DeviceType,
    DeviceModel,
    DeviceOS,
    UserAgent,
}

impl Characteristic {
    pub const NAMES: [&'static str; 4] = ["DeviceType", "DeviceModel", "DeviceOS", "UserAgent"];
    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize]
    }
    pub fn parse(s: &str) -> Option<Characteristic> {
        [
            Characteristic::DeviceType,
            Characteristic::DeviceModel,
            Characteristic::DeviceOS,
            Characteristic::UserAgent,
        ]
        .into_iter()
        .find(|c| c.name().eq_ignore_ascii_case(s.trim()))
    }
}

/// `DeviceAccessState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessState {
    Unknown,
    Allowed,
    Blocked,
    Quarantined,
    DeviceDiscovery,
}

impl AccessState {
    pub fn name(self) -> &'static str {
        [
            "Unknown",
            "Allowed",
            "Blocked",
            "Quarantined",
            "DeviceDiscovery",
        ][self as usize]
    }
    pub fn parse(s: &str) -> AccessState {
        [
            AccessState::Allowed,
            AccessState::Blocked,
            AccessState::Quarantined,
            AccessState::DeviceDiscovery,
        ]
        .into_iter()
        .find(|a| a.name().eq_ignore_ascii_case(s))
        .unwrap_or(AccessState::Unknown)
    }
}

/// `DeviceAccessStateReason` (the values this server produces).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessReason {
    Unknown,
    Global,
    Individual,
    DeviceRule,
    Policy,
}

impl AccessReason {
    pub fn name(self) -> &'static str {
        ["Unknown", "Global", "Individual", "DeviceRule", "Policy"][self as usize]
    }
    pub fn parse(s: &str) -> AccessReason {
        [
            AccessReason::Global,
            AccessReason::Individual,
            AccessReason::DeviceRule,
            AccessReason::Policy,
        ]
        .into_iter()
        .find(|a| a.name().eq_ignore_ascii_case(s))
        .unwrap_or(AccessReason::Unknown)
    }
}

/// The object `Get-ActiveSyncOrganizationSettings` returns (`Mobile Mailbox Settings`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OrgSettings {
    pub default_access_level: AccessLevel,
    pub user_mail_insert: String,
    pub allow_access_for_unsupported_platform: bool,
    pub allow_rms_support_for_unenlightened_apps: bool,
    pub admin_mail_recipients: Vec<String>,
    pub ota_notification_mail_insert: String,
    /// Fixed when the object is first written: the identity of the object.
    pub guid: String,
}

impl Default for OrgSettings {
    fn default() -> Self {
        OrgSettings {
            default_access_level: AccessLevel::Allow,
            user_mail_insert: String::new(),
            allow_access_for_unsupported_platform: false,
            allow_rms_support_for_unenlightened_apps: false,
            admin_mail_recipients: Vec::new(),
            ota_notification_mail_insert: String::new(),
            // the object of the lab's `Get-ActiveSyncOrganizationSettings` is created by setup; this one is the stable id here
            guid: "265f2984-3308-441c-9201-d39146b62e67".into(),
        }
    }
}

/// One `ActiveSyncDeviceAccessRule`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    /// `<QueryString> (<Characteristic>)`
    pub name: String,
    pub guid: String,
    pub characteristic: Characteristic,
    pub query_string: String,
    pub access_level: AccessLevel,
    pub created: String,
}

/// The ActiveSync switches of one mailbox.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserSettings {
    pub allowed_device_ids: Vec<String>,
    pub blocked_device_ids: Vec<String>,
    /// `ActiveSyncDebugLogging`: the device's requests are logged in the mailbox log.
    pub debug_logging: bool,
    /// `ActiveSyncMailboxPolicy`: the GUID of the assigned mobile device mailbox policy (none: the default policy).
    pub mobile_policy: Option<String>,
}

pub async fn load_org(store: &Store) -> Result<OrgSettings, ex_store::Error> {
    Ok(store
        .dir_meta(ORG_KEY)
        .await?
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default())
}

/// The organization settings, to be changed and given to [`save_org`].
pub async fn edit_org(store: &Store) -> Result<Loaded<OrgSettings>, ex_store::Error> {
    Ok(Loaded::read(load_org(store).await?))
}

pub async fn save_org(store: &Store, o: &Loaded<OrgSettings>) -> Result<(), ex_store::Error> {
    store.save_dir_meta(ORG_KEY, o, Shape::Record(&[]), None).await.map(drop)
}

/// The rules, oldest first.
pub async fn load_rules(store: &Store) -> Result<Vec<Rule>, ex_store::Error> {
    Ok(store
        .dir_meta(RULES_KEY)
        .await?
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default())
}

/// The rules, to be changed and given to [`save_rules`].
pub async fn edit_rules(store: &Store) -> Result<Loaded<Vec<Rule>>, ex_store::Error> {
    Ok(Loaded::read(load_rules(store).await?))
}

pub async fn save_rules(store: &Store, rules: &Loaded<Vec<Rule>>) -> Result<(), ex_store::Error> {
    let shape = Shape::Objects { id: "guid", name: Some("name"), item: &Shape::Record(&[]) };
    store.save_dir_meta(RULES_KEY, rules, shape, Some(&Vec::new())).await.map(drop)
}

pub async fn load_user(store: &Store, account_id: i64) -> Result<UserSettings, ex_store::Error> {
    Ok(store
        .get_config(account_id, USER_KEY)
        .await?
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

/// A mailbox's settings, to be changed and given to [`save_user`].
pub async fn edit_user(store: &Store, account_id: i64) -> Result<Loaded<UserSettings>, ex_store::Error> {
    Ok(Loaded::read(load_user(store, account_id).await?))
}

pub async fn save_user(
    store: &Store,
    account_id: i64,
    u: &Loaded<UserSettings>,
) -> Result<(), ex_store::Error> {
    store.save_config(account_id, USER_KEY, u, Shape::Record(&[]), Some(&UserSettings::default())).await
}

/// What a device presents to the access rules.
#[derive(Debug, Clone, Copy)]
pub struct DeviceFacts<'a> {
    pub device_id: &'a str,
    pub device_type: &'a str,
    pub model: &'a str,
    pub os: Option<&'a str>,
    pub user_agent: Option<&'a str>,
}

/// The access state of a device and what decided it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub state: AccessState,
    pub reason: AccessReason,
    /// The name of the rule that decided it (`DeviceAccessControlRule`).
    pub rule: Option<String>,
}

impl Verdict {
    fn of(state: AccessState, reason: AccessReason) -> Verdict {
        Verdict {
            state,
            reason,
            rule: None,
        }
    }
}

fn level_state(l: AccessLevel) -> AccessState {
    match l {
        AccessLevel::Allow => AccessState::Allowed,
        AccessLevel::Block => AccessState::Blocked,
        AccessLevel::Quarantine => AccessState::Quarantined,
    }
}

/// The first rule of the characteristic whose query string equals the value, ignoring case.
fn evaluate<'r>(
    rules: &'r [Rule],
    characteristic: Characteristic,
    value: &str,
) -> Option<&'r Rule> {
    rules
        .iter()
        .find(|r| r.characteristic == characteristic && r.query_string.eq_ignore_ascii_case(value))
}

/// The rules, then the organization's default access level.
pub fn evaluate_rules(org: &OrgSettings, rules: &[Rule], f: &DeviceFacts<'_>) -> Verdict {
    let hit = |r: &Rule| Verdict {
        state: level_state(r.access_level),
        reason: AccessReason::DeviceRule,
        rule: Some(r.name.clone()),
    };
    if !rules.is_empty() {
        if let Some(ua) = f.user_agent.filter(|s| !s.is_empty())
            && let Some(r) = evaluate(rules, Characteristic::UserAgent, ua)
        {
            return hit(r);
        }
        if let Some(os) = f.os.filter(|s| !s.is_empty())
            && let Some(r) = evaluate(rules, Characteristic::DeviceOS, os)
        {
            return hit(r);
        }
        if let Some(r) = evaluate(rules, Characteristic::DeviceModel, f.model) {
            return hit(r);
        }
        if let Some(r) = evaluate(rules, Characteristic::DeviceType, f.device_type) {
            return hit(r);
        }
    }
    Verdict::of(level_state(org.default_access_level), AccessReason::Global)
}

/// How long a device that has not sent its device information is in `DeviceDiscovery` (minutes).
pub const DEVICE_DISCOVERY_MINUTES: i64 = 14;

/// The access state of a device for one request.
///
/// `info_received`: the device sent its device information (`GlobalInfo.DeviceInformationReceived`);
/// `age_minutes`: how long ago its partnership was created (`SyncStateStorage.CreationTime`).
pub fn determine(
    org: &OrgSettings,
    rules: &[Rule],
    user: &UserSettings,
    f: &DeviceFacts<'_>,
    info_received: bool,
    age_minutes: i64,
) -> Verdict {
    let listed = |l: &[String]| l.iter().any(|d| d.eq_ignore_ascii_case(f.device_id));
    if listed(&user.blocked_device_ids) {
        return Verdict::of(AccessState::Blocked, AccessReason::Individual);
    }
    if listed(&user.allowed_device_ids) {
        return Verdict::of(AccessState::Allowed, AccessReason::Individual);
    }
    if !rules.is_empty() && !info_received && age_minutes <= DEVICE_DISCOVERY_MINUTES {
        return Verdict::of(AccessState::DeviceDiscovery, AccessReason::DeviceRule);
    }
    let v = evaluate_rules(org, rules, f);
    if v.rule.is_none()
        && v.reason == AccessReason::Global
        && v.state == AccessState::Quarantined
        && !info_received
        && age_minutes <= DEVICE_DISCOVERY_MINUTES
    {
        return Verdict::of(AccessState::DeviceDiscovery, AccessReason::Global);
    }
    v
}
