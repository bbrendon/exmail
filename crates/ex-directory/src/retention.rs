//! Retention policies and retention policy tags (messaging records management).
//!
//! The default objects are the ones of
//! the lab Exchange SE (`Get-RetentionPolicyTag -IncludeSystemTags`, `Get-RetentionPolicy`;
//! analysis/live/mrm-retention-lab.txt). The engine that applies them to mailboxes is in [`crate::mrm`].

use crate::{single_default, within};
use ex_store::{Loaded, Shape, Store};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const TAG_KEY: &str = "retention_tags";
const POLICY_KEY: &str = "retention_policies";
/// `ElcMessageClass.AllMailboxContent` and `ElcMessageClass.VoiceMail`.
pub const ALL_CONTENT: &str = "*";
pub const VOICE_MAIL: &str = "IPM.Note.Microsoft.Voicemail*";
/// Limits a client cannot exceed (Exchange has `TenantTagLimit` 500 / `TenantPolicyLimit` 100 in the datacenter).
pub const MAX_TAGS: usize = 500;
pub const MAX_POLICIES: usize = 100;
/// `ElcContentSettingsSchema.AgeLimitForRetention`: 1 day to `int.MaxValue` seconds.
pub const MIN_AGE_SECS: i64 = 86_400;
pub const MAX_AGE_SECS: i64 = 2_147_483_647;

/// `ElcFolderType` names, in the enumeration's order.
pub const FOLDER_TYPES: &[&str] = &[
    "Calendar",
    "Contacts",
    "DeletedItems",
    "Drafts",
    "Inbox",
    "JunkEmail",
    "Journal",
    "Notes",
    "Outbox",
    "SentItems",
    "Tasks",
    "All",
    "ManagedCustomFolder",
    "RssSubscriptions",
    "SyncIssues",
    "ConversationHistory",
    "Personal",
    "RecoverableItems",
    "NonIpmRoot",
    "LegacyArchiveJournals",
    "Clutter",
    "Archive",
];
/// `RetentionActionType` names.
pub const ACTIONS: &[&str] = &[
    "MoveToDeletedItems",
    "MoveToFolder",
    "DeleteAndAllowRecovery",
    "PermanentlyDelete",
    "MarkAsPastRetentionLimit",
    "MoveToArchive",
];

/// A retention policy tag with its content setting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tag {
    pub name: String,
    pub guid: String,
    /// `RetentionId`: what items carry in `PidTagPolicyTag`.
    pub retention_id: String,
    /// `ElcFolderType`.
    pub kind: String,
    /// `PolicyTagFlags` bit 1.
    pub system_tag: bool,
    pub default_auto_group: bool,
    pub default_moderated: bool,
    pub must_display_comment: bool,
    pub comment: String,
    pub localized_names: Vec<String>,
    pub localized_comments: Vec<String>,
    pub legacy_managed_folder: Option<String>,
    // The content setting.
    pub retention_enabled: bool,
    /// `RetentionActionType`.
    pub action: String,
    pub age_secs: Option<i64>,
    pub message_class: String,
    pub created: i64,
    pub changed: i64,
}

impl Tag {
    pub fn new(name: &str) -> Tag {
        let now = chrono::Utc::now().timestamp();
        Tag {
            name: name.to_owned(),
            guid: Uuid::new_v4().to_string(),
            retention_id: Uuid::new_v4().to_string(),
            kind: "Personal".into(),
            system_tag: false,
            default_auto_group: false,
            default_moderated: false,
            must_display_comment: false,
            comment: String::new(),
            localized_names: Vec::new(),
            localized_comments: Vec::new(),
            legacy_managed_folder: None,
            retention_enabled: true,
            action: "DeleteAndAllowRecovery".into(),
            age_secs: None,
            message_class: ALL_CONTENT.into(),
            created: now,
            changed: now,
        }
    }

    pub fn retention_uuid(&self) -> Uuid {
        Uuid::parse_str(&self.retention_id).unwrap_or_default()
    }

    /// `PolicyTagFlags`.
    pub fn flags(&self) -> i32 {
        i32::from(self.system_tag)
            | (i32::from(self.must_display_comment) << 1)
            | (i32::from(self.default_auto_group) << 3)
            | (i32::from(self.default_moderated) << 4)
    }

    /// `ElcContentSettings.RetentionEnabled` with a usable age: the content setting `MrmFaiFormatter` writes.
    pub fn effective_age_days(&self) -> Option<f64> {
        self.age_secs.filter(|_| self.retention_enabled).map(|s| s as f64 / 86_400.0)
    }

    /// Whether the action moves to the archive (the tag is an `ArchiveTag` in the FAI: `ElcMailboxHelper.IsArchiveTag`).
    pub fn is_archive(&self) -> bool {
        // `IsArchiveTag(tag, enabledOnly: false)`: by the action alone, so "never move to archive" is one (lab).
        self.action == "MoveToArchive"
    }
}

/// A retention policy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    pub name: String,
    pub guid: String,
    pub retention_id: String,
    /// Names of the linked tags (`RetentionPolicyTagLinks`).
    pub links: Vec<String>,
    pub is_default: bool,
    pub is_default_arbitration: bool,
    pub created: i64,
    pub changed: i64,
}

impl Policy {
    pub fn new(name: &str) -> Policy {
        let now = chrono::Utc::now().timestamp();
        let guid = Uuid::new_v4().to_string();
        Policy {
            name: name.to_owned(),
            retention_id: guid.clone(),
            guid,
            links: Vec::new(),
            is_default: false,
            is_default_arbitration: false,
            created: now,
            changed: now,
        }
    }
}

fn seed_tag(name: &str, retention_id: &str, kind: &str, action: &str, days: Option<i64>, system: bool) -> Tag {
    let mut t = Tag::new(name);
    t.retention_id = retention_id.to_owned();
    t.kind = kind.to_owned();
    t.action = action.to_owned();
    t.age_secs = days.map(|d| d * 86_400);
    t.retention_enabled = days.is_some();
    t.system_tag = system;
    t
}

/// The tags of a new organization (`RetentionPolicyTagConstant`; types, actions and ages as the lab shows them).
pub fn default_tags() -> Vec<Tag> {
    let del = "DeleteAndAllowRecovery";
    let arch = "MoveToArchive";
    vec![
        seed_tag("AutoGroup", "ccc2afb9-a91b-41ad-b4a4-f7b7752faf0b", "Personal", del, Some(30), true),
        seed_tag("ModeratedRecipients", "4a329da1-7757-4adb-bfb4-3b4a252311d9", "Personal", del, Some(2), true),
        seed_tag("AsyncOperationNotification", "df1429a2-cd71-4ff4-97da-aafe42b19237", "Personal", del, Some(30), true),
        seed_tag("Personal 1 year move to archive", "66904d6f-bf73-4460-9abe-8ebfad894a0f", "Personal", arch, Some(365), false),
        seed_tag("Default 2 year move to archive", "9acbb441-faf8-40dd-b967-b3867bdf399c", "All", arch, Some(730), false),
        seed_tag("Personal 5 year move to archive", "790300f2-2ffd-4380-95d8-962daadc05c8", "Personal", arch, Some(1825), false),
        seed_tag("Personal never move to archive", "c6c9ad12-9e46-4b29-a053-e1ea189ab0cc", "Personal", arch, None, false),
        seed_tag("1 Week Delete", "2d26745c-8566-4dc3-85b7-a88f56443b7b", "Personal", del, Some(7), false),
        seed_tag("1 Month Delete", "fc92a703-51e3-411f-b850-4966668ee49c", "Personal", del, Some(30), false),
        seed_tag("6 Month Delete", "d94993b5-e987-4275-8707-072057cfb2b8", "Personal", del, Some(180), false),
        seed_tag("1 Year Delete", "9a3c36dd-c0eb-424a-a3ec-fd08bd17f855", "Personal", del, Some(365), false),
        seed_tag("5 Year Delete", "1d128b50-14f2-4417-87a4-dbcb7d015fd7", "Personal", del, Some(1825), false),
        seed_tag("Never Delete", "414c6a14-3ed5-432e-9edb-c6620a8278f0", "Personal", del, None, false),
        seed_tag("Recoverable Items 14 days move to archive", "80feb2e9-8e6f-4f67-a006-c806ae585982", "RecoverableItems", arch, Some(14), false),
    ]
}

/// The policies of a new organization.
pub fn default_policies() -> Vec<Policy> {
    let mut mrm = Policy::new("Default MRM Policy");
    mrm.retention_id = "cbf01373-d46e-4801-a550-bc338d6b007a".into();
    mrm.guid = mrm.retention_id.clone();
    mrm.links = [
        "Recoverable Items 14 days move to archive",
        "Never Delete",
        "5 Year Delete",
        "1 Year Delete",
        "6 Month Delete",
        "1 Month Delete",
        "1 Week Delete",
        "Personal never move to archive",
        "Personal 5 year move to archive",
        "Default 2 year move to archive",
        "Personal 1 year move to archive",
    ]
    .map(String::from)
    .to_vec();
    let mut arb = Policy::new("ArbitrationMailbox");
    arb.retention_id = "06ade35f-7646-4ea6-bc4d-5aa76d8db874".into();
    arb.guid = arb.retention_id.clone();
    arb.links = ["Never Delete", "AsyncOperationNotification", "ModeratedRecipients", "AutoGroup"].map(String::from).to_vec();
    vec![mrm, arb]
}

/// The list under `key`; a new organization gets `default`, written once so later changes (and removals) stick.
async fn seeded<T: Serialize + serde::de::DeserializeOwned>(store: &Store, key: &str, what: &str, default: fn() -> Vec<T>) -> ex_store::Result<Vec<T>> {
    let json = match store.dir_meta(key).await? {
        Some(json) => json,
        None => store.seed_dir_meta(key, serde_json::to_string(&default())?).await?,
    };
    serde_json::from_str(&json).map_err(|e| ex_store::Error::Invalid(format!("{what}: {e}")))
}

pub async fn load_tags(store: &Store) -> ex_store::Result<Vec<Tag>> {
    seeded(store, TAG_KEY, "retention tags", default_tags).await
}

/// The tags, to be changed and given to [`save_tags`].
pub async fn edit_tags(store: &Store) -> ex_store::Result<Loaded<Vec<Tag>>> {
    Ok(Loaded::read(load_tags(store).await?))
}

pub async fn save_tags(store: &Store, all: &Loaded<Vec<Tag>>) -> ex_store::Result<()> {
    let check = |current: Option<&Vec<Tag>>, merged: &mut Vec<Tag>| within(current.map_or(0, Vec::len), merged.len(), MAX_TAGS, too_many_tags);
    store.save_dir_meta_checked(TAG_KEY, all, OBJECTS, None, check).await.map(drop)
}

pub(crate) fn too_many_tags() -> String {
    format!("The retention policy tag can't be created because the maximum number of tags ({MAX_TAGS}) already exists.")
}

pub(crate) fn too_many_policies() -> String {
    format!("The retention policy can't be created because the maximum number of policies ({MAX_POLICIES}) already exists.")
}

pub(crate) fn default_stays(name: &str) -> String {
    format!("The default role assignment policy, {name}, can't be removed. You need to set another policy as the default to be able to remove this policy.")
}

pub async fn load_policies(store: &Store) -> ex_store::Result<Vec<Policy>> {
    seeded(store, POLICY_KEY, "retention policies", default_policies).await
}

/// The policies, to be changed and given to [`save_policies`].
pub async fn edit_policies(store: &Store) -> ex_store::Result<Loaded<Vec<Policy>>> {
    Ok(Loaded::read(load_policies(store).await?))
}

pub async fn save_policies(store: &Store, all: &Loaded<Vec<Policy>>) -> ex_store::Result<()> {
    let check = |current: Option<&Vec<Policy>>, merged: &mut Vec<Policy>| {
        let Some(current) = current else { return Ok(()) };
        within(current.len(), merged.len(), MAX_POLICIES, too_many_policies)?;
        // Made the default by another administrator after this one read it.
        if let Some(gone) = current.iter().find(|c| (c.is_default || c.is_default_arbitration) && !merged.iter().any(|p| p.guid == c.guid)) {
            return Err(ex_store::Error::Refused(default_stays(&gone.name)));
        }
        single_default(merged, all.iter().filter(|p| p.is_default).map(|p| p.guid.as_str()).next(), |p| &p.guid, |p| &mut p.is_default);
        single_default(merged, all.iter().filter(|p| p.is_default_arbitration).map(|p| p.guid.as_str()).next(), |p| &p.guid, |p| &mut p.is_default_arbitration);
        Ok(())
    };
    store.save_dir_meta_checked(POLICY_KEY, all, OBJECTS, None, check).await.map(drop)
}

/// Tags and policies are objects of their own, with unique names.
const OBJECTS: Shape = Shape::Objects { id: "guid", name: Some("name"), item: &Shape::Record(&[]) };

/// The account attribute that names a mailbox's retention policy (`ADUser.RetentionPolicy`), by the policy's guid.
pub const POLICY_ATTR: &str = "retention.policy";
/// The policy's name next to its guid, for `Get-Mailbox` (kept in step by `Set-RetentionPolicy -Name`).
pub const POLICY_NAME_ATTR: &str = "retention.policy_name";
/// `RetentionHoldEnabled`, `StartDateForRetentionHold` and `EndDateForRetentionHold` of a mailbox (dates: RFC 3339).
pub(crate) const HOLD_ATTR: &str = "retention.hold";
pub(crate) const HOLD_START_ATTR: &str = "retention.hold_start";
pub(crate) const HOLD_END_ATTR: &str = "retention.hold_end";
/// `RetentionComment` and `RetentionUrl` of a mailbox.
pub(crate) const COMMENT_ATTR: &str = "retention.comment";
pub(crate) const URL_ATTR: &str = "retention.url";

/// The retention policy of a mailbox (`None`: no policy).
pub async fn mailbox_policy(store: &Store, account_id: i64) -> ex_store::Result<Option<Policy>> {
    let attrs = store.attrs(account_id).await?;
    let Some(guid) = attrs.iter().find(|a| a.name == POLICY_ATTR).map(|a| a.value.clone()) else { return Ok(None) };
    Ok(load_policies(store).await?.into_iter().find(|p| p.guid.eq_ignore_ascii_case(&guid)))
}

/// `RetentionPolicyTagIdParameter` / `ADIdParameter`: the name (wildcards `*` and `?`, case-insensitive) or the guid.
pub fn name_matches(pattern: &str, name: &str) -> bool {
    fn go(p: &[char], n: &[char]) -> bool {
        match p.first() {
            None => n.is_empty(),
            Some('*') => (0..=n.len()).any(|i| go(&p[1..], &n[i..])),
            Some('?') => !n.is_empty() && go(&p[1..], &n[1..]),
            Some(c) => n.first().is_some_and(|x| x.to_lowercase().eq(c.to_lowercase())) && go(&p[1..], &n[1..]),
        }
    }
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().take(256).collect(), name.chars().take(256).collect());
    go(&p, &n)
}

pub fn find_tags<'a>(all: &'a [Tag], ident: &str) -> Vec<&'a Tag> {
    all.iter()
        .filter(|t| name_matches(ident, &t.name) || t.guid.eq_ignore_ascii_case(ident) || t.retention_id.eq_ignore_ascii_case(ident))
        .collect()
}

/// `RetentionPolicyValidator.ValicateDefaultTags` / `ValidateSystemFolderTags` on the tags a policy links.
pub fn validate_links(policy_name: &str, tags: &[&Tag]) -> Result<(), String> {
    // A default tag (type All) must have the message class `*` or `VoiceMail`; no two with the same class.
    let defaults: Vec<&&Tag> = tags.iter().filter(|t| t.kind == "All" && t.retention_enabled).collect();
    if defaults.iter().any(|t| t.message_class != ALL_CONTENT && !t.message_class.eq_ignore_ascii_case(VOICE_MAIL)) {
        return Err("A default tag linked to a policy must have message class of either '*' or 'VoiceMail'.".into());
    }
    for (i, a) in defaults.iter().enumerate() {
        // The default tags that delete and those that archive are checked apart: one of each is the usual policy.
        if let Some(b) = defaults[..i].iter().find(|b| b.is_archive() == a.is_archive() && b.message_class.eq_ignore_ascii_case(&a.message_class)) {
            return Err(format!(
                "RetentionPolicy '{policy_name}' has a conflicting MessageClass '{}' for linked default RetentionPolicyTags. Please correct and retry.",
                b.message_class
            ));
        }
    }
    // One tag per system folder type (not Personal, All, ManagedCustomFolder).
    let mut seen: Vec<&str> = Vec::new();
    for t in tags {
        if matches!(t.kind.as_str(), "All" | "Personal" | "ManagedCustomFolder") {
            continue;
        }
        if seen.contains(&t.kind.as_str()) {
            return Err(format!(
                "RetentionPolicy '{policy_name}' has multiple tags with Type '{}'. Only a single tag is allowed for a specific system folder type.",
                t.kind
            ));
        }
        seen.push(&t.kind);
    }
    Ok(())
}

/// `EnhancedTimeSpan` as `d.hh:mm:ss`.
pub fn fmt_age(secs: i64) -> String {
    let (d, r) = (secs / 86_400, secs % 86_400);
    let hms = format!("{:02}:{:02}:{:02}", r / 3600, r / 60 % 60, r % 60);
    if d > 0 { format!("{d}.{hms}") } else { hms }
}

/// The class a `MessageClass` argument stands for (`NewRetentionPolicyTag.MessageClassNameMaps`).
pub fn map_message_class(v: &str) -> Option<&'static str> {
    match v.to_ascii_lowercase().as_str() {
        "*" | "allmailboxcontent" => Some(ALL_CONTENT),
        "voicemail" => Some(VOICE_MAIL),
        s if s == VOICE_MAIL.to_ascii_lowercase() => Some(VOICE_MAIL),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_lab() {
        let t = default_tags();
        assert_eq!(t.len(), 14);
        assert_eq!(t.iter().filter(|t| t.system_tag).count(), 3);
        let never = t.iter().find(|t| t.name == "Never Delete").unwrap();
        assert!(!never.retention_enabled && never.age_secs.is_none());
        assert_eq!(default_policies()[0].links.len(), 11);
        assert_eq!(fmt_age(1825 * 86_400), "1825.00:00:00");
    }

    #[test]
    fn link_validation() {
        let all = default_tags();
        let pick = |n: &[&str]| -> Vec<&Tag> { n.iter().map(|n| all.iter().find(|t| t.name == *n).unwrap()).collect() };
        assert!(validate_links("p", &pick(&["Default 2 year move to archive", "1 Week Delete"])).is_ok());
        let mut dup = all.iter().find(|t| t.kind == "RecoverableItems").unwrap().clone();
        dup.name = "other".into();
        let first = all.iter().find(|t| t.kind == "RecoverableItems").unwrap();
        let e = validate_links("p", &[first, &dup]).unwrap_err();
        assert!(e.contains("multiple tags with Type 'RecoverableItems'"), "{e}");
    }
}
