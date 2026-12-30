//! The Managed Folder Assistant: applies a mailbox's retention policy.
//!
//! One pass over a mailbox (`ElcTagSubAssistant.InvokeInternal`): provisions the `MRM` configuration the clients read
//! (`TagProvisioner`, `MrmFaiFormatter.Serialize`), stamps the retention properties on folders
//! (`FolderPropertySynchronizer`) and items (`ItemPropertySynchronizer`, start dates by `ItemStartDateCalculator`) and
//! enforces the Delete actions (`ExpirationTagEnforcer`, `TagExpirationExecutor`: `DeleteAndAllowRecovery` is a soft
//! delete into Recoverable Items, `PermanentlyDelete` a hard delete). Archive tags move items into the mailbox's In-Place
//! Archive: an item with a personal archive tag (its own, or the one of its folder) on its `ArchiveDate`
//! (`CollectItemsMarkedForMove`), every other item by the default archive tag's age (`CollectItemsToMoveByDefault`,
//! `LocalArchiveProcessor.MoveToArchive`). A mailbox without an archive keeps everything; its items are stamped all the same.

use chrono::{DateTime, Duration, TimeZone, Utc};
use ex_store::mrm::{MrmConfig, RetentionProps, StoreContent, StoreTag, flags};
use ex_store::{Folder, FolderRole, Item, Store};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::retention::{self, ALL_CONTENT, Policy, Tag, VOICE_MAIL};

/// `ExpirationExecutor` works in batches of 100.
const BATCH: usize = 100;
/// Items read per folder; the original pages its query, a mailbox folder here is read whole, so cap what one pass takes.
const MAX_ITEMS_PER_FOLDER: usize = 1_000_000;
/// The account attribute holding the time of the last pass (`MailboxData.ProcessedTime`).
pub const LAST_RUN_ATTR: &str = "retention.mrm_last_run";
/// The work cycle of the assistant: every mailbox once a day (`ELCAssistant` `WorkCycle` 1 day).
pub const WORK_CYCLE: Duration = Duration::days(1);

/// What one pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    pub config_written: bool,
    pub folders_tagged: usize,
    pub items_updated: usize,
    pub items_soft_deleted: usize,
    pub items_hard_deleted: usize,
    /// Items the pass could not process (quota, vanished).
    pub items_skipped: usize,
    /// Items moved to the In-Place Archive.
    pub items_archived: usize,
    /// What the pass did in the archive mailbox.
    pub archive: Option<Box<Stats>>,
}

/// The tags of a mailbox's policy, resolved.
struct PolicyTags {
    tags: Vec<Tag>,
}

impl PolicyTags {
    fn by_id(&self, id: Uuid) -> Option<&Tag> {
        self.tags.iter().find(|t| t.retention_uuid() == id)
    }

    /// `ElcUserTagInformation.GetRetentionEnabledSettingForTag`: the age in days and the action of a tag whose content
    /// setting is enabled and has an age.
    fn setting(&self, id: Uuid) -> Option<(i32, &str)> {
        let t = self.by_id(id)?;
        let secs = t.age_secs.filter(|_| t.retention_enabled)?;
        Some(((secs / 86_400).min(i64::from(i32::MAX)) as i32, t.action.as_str()))
    }

    /// The days after which an item with this archive tag moves; 0 for "never" (`ItemPropertySynchronizer.GetRetentionPeriod`).
    fn archive_days(&self, id: Uuid) -> i32 {
        match self.setting(id) {
            Some((days, "MoveToArchive")) => days,
            _ => 0,
        }
    }

    /// `ElcUserTagInformation.DefaultAdTag` / `DefaultVmAdTag`: the default (type All) tag that deletes, for a message class.
    fn default_delete_tag(&self, voicemail: bool) -> Option<&Tag> {
        let pick = |class: &str| {
            self.tags.iter().find(|t| {
                t.kind == "All" && t.retention_enabled && t.action != "MoveToArchive" && t.message_class.eq_ignore_ascii_case(class)
            })
        };
        if voicemail && let Some(t) = pick(VOICE_MAIL) {
            return Some(t);
        }
        pick(ALL_CONTENT)
    }

    /// `ElcUserTagInformation.MinDefaultMovePeriod`: the age (days) of the default archive tag (a type All tag with an enabled
    /// MoveToArchive setting) for all content.
    fn default_archive_age_days(&self) -> Option<i32> {
        self.tags
            .iter()
            .filter(|t| t.kind == "All" && t.retention_enabled && t.action == "MoveToArchive" && t.message_class == ALL_CONTENT)
            .filter_map(|t| t.age_secs)
            .map(|s| (s / 86_400).min(i64::from(i32::MAX)) as i32)
            .min()
    }

    /// The tag of a system folder type (`FolderPropertySynchronizer.GetAdTagGuidForSystemFolder`).
    fn folder_type_tag(&self, kind: &str) -> Option<&Tag> {
        self.tags.iter().find(|t| t.kind == kind && !t.is_archive())
    }
}

/// `ElcMailboxHelper.DefaultFolderTypeList` / `ElcFolderTypeList` for the folders exmail has.
fn elc_type(role: Option<FolderRole>) -> Option<&'static str> {
    Some(match role? {
        FolderRole::Inbox => "Inbox",
        FolderRole::Drafts => "Drafts",
        FolderRole::SentItems => "SentItems",
        FolderRole::DeletedItems => "DeletedItems",
        FolderRole::JunkEmail => "JunkEmail",
        FolderRole::Outbox => "Outbox",
        FolderRole::Calendar => "Calendar",
        FolderRole::Contacts => "Contacts",
        FolderRole::Tasks => "Tasks",
        FolderRole::Notes => "Notes",
        FolderRole::Journal => "Journal",
        FolderRole::ConversationHistory => "ConversationHistory",
        _ => return None,
    })
}

/// `TagAssistantHelper.IsRetainableItem`: contacts, distribution lists and documents/files are not retained.
fn retainable(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    !(c.starts_with("ipm.contact")
        || c.starts_with("ipm.distlist")
        || c.starts_with("ipm.document")
        || c.starts_with("ipm.file")
        // `IsRuleMessageItem`
        || c == "ipm.rule.message"
        || c == "ipm.rule.version2.message"
        || c == "ipm.extendedrule.message")
}

fn conflictable(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    c.starts_with("ipm.appointment") || c.starts_with("ipm.task") || c.starts_with("ipm.schedule.meeting")
}

/// `TagAssistantHelper.DateSlushyEquals`: dates within a day of each other are equal.
fn slushy_equal(a: Option<DateTime<Utc>>, b: Option<DateTime<Utc>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => (a - b).num_seconds().abs() < 86_400,
        (None, None) => true,
        _ => false,
    }
}

/// `TagAssistantHelper.GetRetentionDate`.
fn retention_date(start: Option<DateTime<Utc>>, days: i32) -> Option<DateTime<Utc>> {
    let start = start?;
    if days == 0 {
        return None;
    }
    start.checked_add_signed(Duration::days(i64::from(days)))
}

fn day_floor(t: DateTime<Utc>) -> DateTime<Utc> {
    Utc.from_utc_datetime(&t.date_naive().and_hms_opt(0, 0, 0).unwrap_or_default())
}

/// `ItemStartDateCalculator.GetStartDate`: the date the retention period counts from.
fn start_date(item: &Item, folder_role: Option<FolderRole>, existing: Option<Option<DateTime<Utc>>>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if folder_role == Some(FolderRole::DeletedItems) {
        // `GetStartDateForTag`: in Deleted Items an item that has no start date yet starts now.
        return match existing {
            Some(d) => d,
            None => Some(now),
        };
    }
    let class = item.item_class.to_ascii_lowercase();
    if class.starts_with("ipm.appointment") {
        let c = ex_pim::CalendarItem::from_props(&item.props);
        let Some(rec) = &c.recurrence else { return c.end.or(c.start) };
        return match rec.range {
            // A series without an end never expires.
            ex_pim::RecurrenceRange::NoEnd => None,
            _ => {
                let start = c.start?;
                let series = ex_cal::Series::from_item(&c).ok()?;
                let far = start.checked_add_signed(Duration::days(365 * 100))?;
                series.occurrences_limited(start, far, 20_000).into_iter().map(|o| o.end).max()
            }
        };
    }
    if class.starts_with("ipm.task") {
        let t = ex_pim::Task::from_props(&item.props);
        if let Some(rec) = &t.recurrence {
            // A regenerating task is skipped, a series without an end never expires; the others have no end date model here.
            let _ = rec;
            return None;
        }
    }
    // `GetStartDateFromCreationDate`: the received time (the creation time is the same instant here).
    Some(item.received_at)
}

/// The effective tag of an item's folder: its own, else the default tag (`GetEffectiveParentTag`).
fn parent_tag(folder: &RetentionProps, pt: &PolicyTags, class: &str) -> Option<Uuid> {
    if let Some(g) = folder.policy_tag {
        return Some(g);
    }
    pt.default_delete_tag(class.to_ascii_lowercase().starts_with("ipm.note.microsoft.voicemail")).map(Tag::retention_uuid)
}

/// `ItemPropertySynchronizer.UpdateArchiveTag`: which archive tag an item carries. A tag set on the item (it has an
/// `ArchivePeriod`) stays as long as it exists; otherwise the folder's tag is put on it, and a tag no folder gives goes.
/// Returns whether the tag changed.
fn synchronize_archive_tag(cur: &RetentionProps, new: &mut RetentionProps, inherited: Option<Uuid>, pt: &PolicyTags) -> bool {
    let flag = cur.archive_tag.is_some();
    let own = cur.archive_period.is_some();
    let known = cur.archive_tag.is_some_and(|g| pt.by_id(g).is_some());
    if known && own {
        return false;
    }
    match inherited {
        Some(g) if !flag || !own || !known => new.archive_tag = Some(g),
        _ if flag => new.archive_tag = None,
        _ => {}
    }
    new.archive_tag != cur.archive_tag
}

/// What the assistant makes of one item: the retention properties it should carry.
fn synchronize_item(
    item: &Item,
    cur: &RetentionProps,
    folder: &RetentionProps,
    folder_archive: Option<Uuid>,
    folder_role: Option<FolderRole>,
    pt: &PolicyTags,
    now: DateTime<Utc>,
) -> RetentionProps {
    let class = item.item_class.to_ascii_lowercase();
    let mut new = cur.clone();
    let g0 = cur.policy_tag;
    let known = |g: Option<Uuid>| g.is_some_and(|g| pt.by_id(g).is_some());
    // `TagAssistantHelper.IsTagImplicit`: no retention period, or the auto-tag flag.
    let autotag = cur.flags.is_some_and(|f| f & flags::AUTOTAG != 0);
    let implicit = cur.period.is_none() || autotag;
    let effective = parent_tag(folder, pt, &class);
    let mut val = g0;
    let mut tag_changed = false;
    if implicit || (cur.period.is_some() && !known(g0)) {
        if effective != g0 {
            // `ShouldSkipImplicitItem`: a default tag without a content setting leaves the item alone.
            let eff_tag = effective.and_then(|g| pt.by_id(g));
            let skip = match eff_tag {
                Some(t) if t.kind == "All" && pt.setting(t.retention_uuid()).is_none() => g0.is_none() || effective != g0,
                _ => false,
            } || (eff_tag.is_none_or(|t| t.kind != "Personal") && autotag && known(g0));
            if !skip {
                tag_changed = true;
                val = effective;
                new.policy_tag = effective;
                new.period = None;
            }
        } else if autotag {
            new.period = None;
        }
    }
    let archive_changed = synchronize_archive_tag(cur, &mut new, folder_archive, pt);
    let archive = new.archive_tag;
    let val_known = val.is_some();
    // The date the retention and archive periods count from.
    let mut start = None;
    if val_known || archive.is_some() {
        // `UpdateStartDateEtc`.
        let existing = cur.start_date_etc;
        let mut sd = existing;
        let start_needed = existing.is_none();
        let recompute = conflictable(&class) && folder_role != Some(FolderRole::DeletedItems);
        if start_needed || recompute {
            let s = start_date(item, folder_role, existing.map(|e| e.1), now);
            if start_needed || existing.map(|e| e.1) != Some(s) {
                sd = Some((existing.map_or(0, |e| e.0), s));
            }
        }
        // `UpdateDefaultRetentionPeriod`: the default content setting's age.
        let default_days = pt
            .default_delete_tag(class.starts_with("ipm.note.microsoft.voicemail"))
            .and_then(|t| pt.setting(t.retention_uuid()))
            .map_or(0, |s| s.0);
        if let Some(s) = sd.as_mut() {
            s.0 = default_days;
        }
        new.start_date_etc = sd;
        start = sd.and_then(|s| s.1);
    }
    if val_known {
        let default_days = new.start_date_etc.map_or(0, |s| s.0);
        // `UpdateContentSettingProperties`: the retention period of the tag and the date it expires.
        let g = val.unwrap_or_default();
        let period = match pt.by_id(g) {
            Some(t) if t.kind != "All" => pt.setting(g).map_or(0, |s| s.0),
            _ => default_days,
        };
        let date = retention_date(start, period);
        if cur.period.is_some() && new.period.is_some() && cur.period != Some(period) {
            new.period = Some(period);
        }
        if !slushy_equal(date, cur.retention_date) {
            new.retention_date = date;
        }
    } else if tag_changed {
        // The tag went away: so do its date and period (`UpdateContentSettingProperties` with an empty tag).
        new.retention_date = None;
        new.period = None;
        if cur.flags.is_some() {
            // `UpdateRetentionFlags`: with an archive tag the property goes, else it is cleared.
            new.flags = if archive.is_some() { None } else { Some(0) };
        }
    }
    // `UpdateArchiveContentSettingProperties`.
    if let Some(g) = archive {
        let days = pt.archive_days(g);
        let date = retention_date(start, days);
        if cur.archive_period.is_some() && cur.archive_period != Some(days) {
            new.archive_period = Some(days);
        }
        if !slushy_equal(date, cur.archive_date) {
            new.archive_date = date;
        }
    } else if archive_changed {
        new.archive_period = None;
        new.archive_date = None;
    }
    // `UpdateRetentionFlags`: a personal parent tag clears the auto-tag flag.
    if let Some(f) = new.flags
        && f & flags::AUTOTAG != 0
        && effective.and_then(|g| pt.by_id(g)).is_some_and(|t| t.kind == "Personal")
    {
        new.flags = Some(f & !flags::AUTOTAG);
    }
    new
}

fn store_tag(t: &Tag, prev: Option<&StoreTag>) -> StoreTag {
    let archive = t.is_archive();
    // `StoreTagData(AdTagData)`: personal tags are visible, the user opts in to the others that are optional.
    StoreTag {
        object_guid: Uuid::parse_str(&t.guid).unwrap_or_default(),
        retention_id: t.retention_uuid(),
        name: t.name.clone(),
        comment: t.comment.clone(),
        kind: t.kind.clone(),
        is_archive: archive,
        default_archive: archive && t.kind == "All",
        must_display_comment: t.must_display_comment,
        is_visible: prev.map_or(t.kind == "Personal", |p| p.is_visible),
        opted_into: prev.is_some_and(|p| p.opted_into),
        localized_names: t.localized_names.clone(),
        localized_comments: t.localized_comments.clone(),
        content: match t.effective_age_days() {
            Some(days) => vec![StoreContent {
                guid: Uuid::new_v5(&Uuid::parse_str(&t.guid).unwrap_or_default(), b"content"),
                age_days: days,
                message_class: t.message_class.clone(),
                action: t.action.clone(),
            }],
            None => vec![],
        },
    }
}

/// `TagProvisioner`: the `MRM` configuration of a mailbox from its policy and the personal tags its user opted in to.
fn build_config(policy: &Policy, tags: &[Tag], prev: Option<&MrmConfig>, opted: &[OptIn]) -> MrmConfig {
    let mut cfg = prev.cloned().unwrap_or_default();
    let mut out: Vec<StoreTag> = Vec::new();
    let previous = |id: Uuid| prev.and_then(|c| c.tags.iter().find(|x| x.retention_id == id));
    let linked = policy_tags(policy, tags).tags;
    for t in &linked {
        let t = honoured(t, opted);
        // The default archive tag is not part of the list a client shows.
        let mut st = store_tag(&t, previous(t.retention_uuid()));
        if opted.iter().any(|o| o.visible && o.is(st.retention_id)) {
            st.is_visible = true;
        }
        out.push(st);
    }
    // `ADChangeDetector.UpdateStoreTags`: a personal tag the user opted in to stays, hidden once he opted out. Any other
    // tag that the policy does not link is dropped (an `OptedInto` that some other writer put there does not count).
    for o in opted {
        if linked.iter().any(|t| o.is(t.retention_uuid())) {
            continue;
        }
        let Some(t) = tags.iter().find(|t| o.is(t.retention_uuid()) && t.kind == "Personal") else { continue };
        let t = honoured(t, opted);
        let mut st = store_tag(&t, previous(t.retention_uuid()));
        st.is_visible = o.visible;
        st.opted_into = true;
        out.push(st);
    }
    // `ADChangeDetector.UpdateStoreTags`: a personal tag that was listed and is no longer linked stays, not visible,
    // while the tag exists (lab: GetUserRetentionPolicyTags lists it with IsVisible false).
    for p in prev.map(|c| c.tags.as_slice()).unwrap_or_default() {
        if p.kind != "Personal" || out.iter().any(|t| t.retention_id == p.retention_id) || opted.iter().any(|o| o.is(p.retention_id)) {
            continue;
        }
        let Some(t) = tags.iter().find(|t| t.retention_uuid() == p.retention_id && t.kind == "Personal") else { continue };
        let mut st = store_tag(&honoured(t, opted), Some(p));
        st.is_visible = false;
        st.opted_into = false;
        out.push(st);
    }
    cfg.tags = out;
    cfg
}

/// The personal tags a user opted in to (`Set-RetentionPolicyTag -Mailbox -OptionalInMailbox`), a mailbox setting that only
/// that task writes: what some other writer put into the `MRM` configuration is not taken for a choice of the user.
pub const OPTED_IN_KEY: &str = "retention.opted_in";
/// Records kept for one mailbox (the hidden ones included).
const MAX_OPTED_IN: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptIn {
    /// The tag's `RetentionId`, hyphenated.
    pub retention_id: String,
    pub name: String,
    /// `StoreTagData.IsVisible`: false once the user opted out. The items he tagged keep the tag and its setting.
    pub visible: bool,
    /// The tag deleted nothing when the user chose it. It then never deletes in this mailbox, whatever the administrator
    /// does with the tag later (changes it, or removes it).
    pub never_delete: bool,
}

impl OptIn {
    pub fn is(&self, id: Uuid) -> bool {
        Uuid::parse_str(&self.retention_id).is_ok_and(|x| x == id)
    }
}

/// Whether the tag's content setting deletes.
fn deletes(t: &Tag) -> bool {
    t.retention_enabled && t.age_secs.is_some() && matches!(t.action.as_str(), "DeleteAndAllowRecovery" | "PermanentlyDelete")
}

/// `t` as this mailbox takes it: a tag chosen as one that deletes nothing stays so.
fn honoured(t: &Tag, opted: &[OptIn]) -> Tag {
    let mut t = t.clone();
    if deletes(&t) && opted.iter().any(|o| o.never_delete && o.is(t.retention_uuid())) {
        t.age_secs = None;
    }
    t
}

/// The stored records. One that cannot be read is an error, never an empty list: without its `never_delete` records mail
/// the user asked to keep could be deleted.
fn records(stored: Option<serde_json::Value>) -> ex_store::Result<Vec<OptIn>> {
    Ok(stored.map(serde_json::from_value).transpose()?.unwrap_or_default())
}

/// The opted-in records of a mailbox.
pub async fn opted_in(store: &Store, account_id: i64) -> ex_store::Result<Vec<OptIn>> {
    records(store.get_config(account_id, OPTED_IN_KEY).await?)
}

/// `SetRetentionPolicyTag.ProcessOptionalTags`: `requested` (personal tags) is the whole list of tags the user is opted
/// into afterwards; an earlier choice that is not in it is hidden. A tag the policy links is offered anyway and gets no
/// record. Then writes the `MRM` configuration (`StoreRetentionPolicyTagHelper.Save`).
pub async fn set_opted_in(store: &Store, account_id: i64, policy: &Policy, requested: &[Tag]) -> ex_store::Result<()> {
    let all = retention::load_tags(store).await?;
    let linked: Vec<Uuid> = policy_tags(policy, &all).tags.iter().map(Tag::retention_uuid).collect();
    store
        .update_config_strict(account_id, OPTED_IN_KEY, |current| {
            let mut records = self::records(current)?;
            // A record of a removed tag is only of use where it keeps the items from being deleted.
            records.retain(|o| o.never_delete || all.iter().any(|t| o.is(t.retention_uuid())));
            for o in &mut records {
                o.visible = false;
            }
            for t in requested {
                let id = t.retention_uuid();
                if let Some(o) = records.iter_mut().find(|o| o.is(id)) {
                    o.visible = true;
                    o.name.clone_from(&t.name);
                } else if !linked.contains(&id) {
                    records.push(OptIn { retention_id: id.to_string(), name: t.name.clone(), visible: true, never_delete: !deletes(t) });
                }
            }
            if records.len() > MAX_OPTED_IN {
                return Err(ex_store::Error::Refused("Too many retention tags.".into()));
            }
            Ok(Some(Some(serde_json::json!(records))))
        })
        .await?;
    let stored = opted_in(store, account_id).await?;
    let prev = store.mrm_config(account_id).await?;
    store.set_mrm_config(account_id, &build_config(policy, &all, prev.as_ref(), &stored)).await?;
    Ok(())
}

/// The tags whose settings are enforced in a mailbox: the policy's and those its user opted in to.
fn mailbox_tags(policy: &Policy, all: &[Tag], opted: &[OptIn]) -> PolicyTags {
    let mut tags: Vec<Tag> = policy_tags(policy, all).tags.iter().map(|t| honoured(t, opted)).collect();
    for o in opted {
        let found = all.iter().find(|t| o.is(t.retention_uuid()));
        let listed = tags.iter().any(|t| o.is(t.retention_uuid()));
        match found {
            Some(t) if t.kind == "Personal" => {
                if !listed {
                    tags.push(honoured(t, opted));
                }
            }
            // Removed, or no personal tag any more: the items the user chose "never delete" for keep a tag that does
            // nothing, instead of falling back to the folder's or the default tag.
            _ if o.never_delete => {
                tags.retain(|t| !o.is(t.retention_uuid()));
                let mut t = Tag::new(&o.name);
                t.retention_id.clone_from(&o.retention_id);
                t.action = "DeleteAndAllowRecovery".into();
                tags.push(t);
            }
            _ => {}
        }
    }
    PolicyTags { tags }
}

/// The tags of a policy (the ones that exist).
fn policy_tags(policy: &Policy, all: &[Tag]) -> PolicyTags {
    PolicyTags {
        tags: policy.links.iter().filter_map(|n| all.iter().find(|t| t.name.eq_ignore_ascii_case(n)).cloned()).collect(),
    }
}

/// The folders a pass processes: the visible ones (the internal folders, Recoverable Items among them, are not listed).
async fn pass_folders(store: &Store, account_id: i64) -> ex_store::Result<Vec<Folder>> {
    Ok(store
        .folders(account_id)
        .await?
        .into_iter()
        // The root of the mailbox and the hidden folders carry no retention.
        .filter(|f| !f.hidden && f.role.0 != Some(FolderRole::Root) && f.role.0 != Some(FolderRole::MsgFolderRoot) && f.role.0 != Some(FolderRole::Outbox))
        .collect())
}

/// Stamps the folder properties (`FolderPropertySynchronizer.UpdateSystemFolder` / `UpdatePersonalFolder`). Returns the
/// folder's properties afterwards.
async fn synchronize_folder(
    store: &Store,
    account_id: i64,
    f: &Folder,
    parent: Option<&RetentionProps>,
    pt: &PolicyTags,
    stats: &mut Stats,
) -> ex_store::Result<RetentionProps> {
    let cur = store.folder_retention(account_id, f.id).await?;
    let mut new = cur.clone();
    if let Some(kind) = elc_type(f.role.0) {
        // A system folder takes the policy's tag of its type, or none.
        let want = pt.folder_type_tag(kind).map(Tag::retention_uuid);
        if want != cur.policy_tag {
            new.policy_tag = want;
            new.period = want.and_then(|g| pt.setting(g)).map(|s| s.0);
            // `UpdateSystemFolder`: `SetTagProperties(tag, explicitBit: true)`, with or without a content setting.
            new.flags = match want {
                Some(_) => Some(cur.flags.unwrap_or(0) | flags::EXPLICIT_TAG),
                None => cur.flags.map(|f| f & !flags::EXPLICIT_TAG),
            };
        }
    } else {
        let explicit = cur.flags.is_some_and(|f| f & flags::EXPLICIT_TAG != 0);
        let known = cur.policy_tag.is_some_and(|g| pt.by_id(g).is_some());
        if !(explicit && known) {
            // Inherits a personal tag of the parent folder.
            let inherited = parent.and_then(|p| p.policy_tag).filter(|g| pt.by_id(*g).is_some_and(|t| t.kind == "Personal"));
            if inherited != cur.policy_tag {
                new.policy_tag = inherited;
                new.period = None;
                new.flags = cur.flags.map(|f| f & !flags::EXPLICIT_TAG);
            }
        }
    }
    // `FolderPropertySynchronizer.UpdateArchiveSettings`: a folder carries only an archive tag set on it; its subfolders
    // and items take it from there. A tag that no longer exists is removed.
    match cur.archive_tag.filter(|g| pt.by_id(*g).is_some()) {
        Some(g) => {
            if let Some((days, "MoveToArchive")) = pt.setting(g) {
                new.archive_period = Some(days);
            }
        }
        None => {
            if cur.archive_tag.is_some() {
                new.archive_tag = None;
                new.archive_period = None;
            }
            new.flags = new.flags.map(|f| f & !(flags::EXPLICIT_ARCHIVE_TAG | flags::KEEP_IN_PLACE));
        }
    }
    if new != cur {
        store.set_folder_retention(account_id, f.id, &new).await?;
        stats.folders_tagged += 1;
    }
    Ok(new)
}

/// The tags of a folder as the archive's folder of the same path gets them (`FolderTuple.AssignTagPropsToFolder`: the
/// source's `PolicyTag`, `RetentionPeriod`, `RetentionFlags`, `ArchiveTag` and `ArchivePeriod` are set, those it lacks are
/// deleted).
fn archive_folder_tags(source: &Folder, props: &RetentionProps, target: &RetentionProps) -> RetentionProps {
    let mut new = target.clone();
    new.policy_tag = props.policy_tag;
    new.period = props.period;
    new.flags = props.flags;
    // A system folder's tag is explicit, so that the archive's plain folder of that name keeps it (folders stamped by an
    // earlier build lack the bit).
    if props.policy_tag.is_some() && elc_type(source.role.0).is_some() {
        new.flags = Some(new.flags.unwrap_or(0) | flags::EXPLICIT_TAG);
    }
    new.archive_tag = props.archive_tag;
    new.archive_period = props.archive_period;
    new
}

/// `FolderArchiver.SyncHierarchies` / `FolderHelper.SyncFolders`, on every pass over a mailbox with an archive: from the IPM
/// root down, each archive folder whose path matches a folder of the primary by name (`LooseStringComparer`) takes that
/// folder's tags, also when that removes a tag set in the archive. Other archive folders keep their own.
async fn sync_archive_folders(
    store: &Store,
    account_id: i64,
    archive_id: i64,
    ordered: &[&Folder],
    props: &std::collections::HashMap<i64, RetentionProps>,
) -> ex_store::Result<()> {
    let root = store.folder_by_role(account_id, FolderRole::MsgFolderRoot).await?;
    let archive_root = store.folder_by_role(archive_id, FolderRole::MsgFolderRoot).await?;
    let targets = store.folders(archive_id).await?;
    let mut matched: std::collections::HashMap<i64, i64> = std::collections::HashMap::from([(root.id, archive_root.id)]);
    for f in ordered {
        let Some(parent) = f.parent_id.and_then(|p| matched.get(&p).copied()) else { continue };
        let Some(t) = targets.iter().find(|t| t.parent_id == Some(parent) && !t.hidden && loose_eq(&t.display_name, &f.display_name)) else { continue };
        matched.insert(f.id, t.id);
        let cur = store.folder_retention(archive_id, t.id).await?;
        let new = archive_folder_tags(f, &props.get(&f.id).cloned().unwrap_or_default(), &cur);
        if new != cur {
            store.set_folder_retention(archive_id, t.id, &new).await?;
        }
    }
    Ok(())
}

/// The retention hold of a mailbox now: whether it suspends expiry and moves, its comment and URL.
async fn retention_hold(store: &Store, account_id: i64, now: DateTime<Utc>) -> ex_store::Result<(bool, String, String)> {
    let attrs = store.attrs(account_id).await?;
    let get = |n: &str| attrs.iter().find(|a| a.name == n).map(|a| a.value.as_str());
    let date = |n: &str| get(n).and_then(|v| DateTime::parse_from_rfc3339(v).ok()).map(|d| d.with_timezone(&Utc));
    let held = get(retention::HOLD_ATTR) == Some("true")
        && date(retention::HOLD_START_ATTR).is_none_or(|d| now >= d)
        && date(retention::HOLD_END_ATTR).is_none_or(|d| now <= d);
    let text = |n: &str| get(n).unwrap_or_default().to_owned();
    Ok((held, text(retention::COMMENT_ATTR), text(retention::URL_ATTR)))
}

/// One run of the Managed Folder Assistant over a user's mailbox and then over his archive.
// ELCAssistantType (`MailboxType.Archive` is a mailbox of its own, processed with the owner's AD settings).
pub async fn run_mailbox(store: &Store, account_id: i64, now: DateTime<Utc>) -> ex_store::Result<Stats> {
    // An archive is processed with its owner. A disabled archive and the archive of a disconnected mailbox are not
    // reached from any mailbox.
    if store.archive_owner(account_id).await?.is_some() {
        return Ok(Stats::default());
    }
    let mut stats = run_pass(store, account_id, account_id, now).await?;
    if let Some(link) = store.archive_of(account_id).await? {
        stats.archive = Some(Box::new(run_pass(store, link.archive_id, account_id, now).await?));
    }
    Ok(stats)
}

/// One pass over one mailbox: `owner` is `account_id` itself, or the user whose archive `account_id` is. The policy, the
/// opted-in tags and the holds are the owner's.
async fn run_pass(store: &Store, account_id: i64, owner: i64, now: DateTime<Utc>) -> ex_store::Result<Stats> {
    let mut stats = Stats::default();
    // `ElcTagSubAssistant.CheckForPolicy`: a mailbox without a policy has no `MRM` configuration.
    let Some(policy) = retention::mailbox_policy(store, owner).await? else {
        stats.config_written = store.clear_mrm_config(account_id).await?;
        return Ok(stats);
    };
    let all = retention::load_tags(store).await?;
    let opted = match opted_in(store, owner).await {
        Ok(o) => o,
        Err(e) => {
            // Nothing of the mailbox is stamped or expired in this pass.
            let mailbox = store.account(account_id).await.map(|a| a.primary_address).unwrap_or_else(|_| account_id.to_string());
            tracing::warn!(%mailbox, "retention: the mailbox is skipped, its opted-in tags cannot be read: {e}");
            return Err(e);
        }
    };
    let mut pt = mailbox_tags(&policy, &all, &opted);
    // `PropertySynchronizerBase.AddAdriftTagToFai` (`ItemPropertySynchronizer`, `FolderPropertySynchronizer`): a tag of
    // the directory set on an item or folder stays in force with its own period, although the mailbox's policy does not
    // link it (any more); it is not replaced by the default tag (lab: "1 Week", "6 Month" and "Never Delete" unlinked).
    let adrift: Vec<Tag> = all
        .iter()
        .filter(|t| t.kind == "Personal" && pt.by_id(t.retention_uuid()).is_none())
        .cloned()
        .collect();
    pt.tags.extend(adrift);
    // Provision the tag list.
    let prev = store.mrm_config(account_id).await?;
    let mut cfg = build_config(&policy, &all, prev.as_ref(), &opted);
    // `ElcUserTagInformation.SaveConfigItem`: `RetentionHoldData(SuspendExpiration, RetentionComment, RetentionUrl)`.
    let (suspended, comment, url) = retention_hold(store, owner, now).await?;
    (cfg.hold_enabled, cfg.hold_comment, cfg.hold_url) = (suspended, comment, url);
    stats.config_written = store.set_mrm_config(account_id, &cfg).await?;

    let folders = pass_folders(store, account_id).await?;
    let mut folder_props: std::collections::HashMap<i64, RetentionProps> = std::collections::HashMap::new();
    // Parents before children (a folder may have been moved below a newer one).
    let by_id: std::collections::HashMap<i64, &Folder> = folders.iter().map(|f| (f.id, f)).collect();
    let mut ordered: Vec<&Folder> = folders.iter().collect();
    ordered.sort_by_cached_key(|f| (ancestors(f, &by_id).count(), f.id));
    for f in &ordered {
        let parent = f.parent_id.and_then(|p| folder_props.get(&p));
        let props = synchronize_folder(store, account_id, f, parent, &pt, &mut stats).await?;
        folder_props.insert(f.id, props);
    }

    // Items: tag, then collect what has expired.
    let day_start = day_floor(now);
    let mut soft: Vec<i64> = Vec::new();
    let mut hard: Vec<i64> = Vec::new();
    // `ExpirationTagEnforcer`: archiving runs only when the mailbox has an archive (and is not one).
    let archive = store.archive_of(account_id).await?;
    // `ElcTagSubAssistant.MapPolicyForArchive`, before anything expires or moves.
    if let Some(link) = &archive {
        sync_archive_folders(store, account_id, link.archive_id, &ordered, &folder_props).await?;
    }
    let default_archive = pt.default_archive_age_days();
    let mut to_archive: Vec<(i64, i64)> = Vec::new();
    for f in &ordered {
        let fprops = folder_props.get(&f.id).cloned().unwrap_or_default();
        // `FolderPropertySynchronizer.GetArchiveGuid`: the folder's own archive tag, else the nearest parent's.
        let farchive = ancestors(f, &by_id).find_map(|x| folder_props.get(&x.id).and_then(|p| p.archive_tag));
        let items = store.items(account_id, f.id).await?;
        for item in items.into_iter().take(MAX_ITEMS_PER_FOLDER) {
            if !retainable(&item.item_class) {
                continue;
            }
            let overlay = store.item_overlay(account_id, item.id).await?;
            let cur = RetentionProps::from_overlay(&overlay);
            let new = synchronize_item(&item, &cur, &fprops, farchive, f.role.0, &pt, now);
            if new != cur {
                match store.set_item_retention(account_id, item.id, &new).await {
                    Ok(()) => stats.items_updated += 1,
                    Err(ex_store::Error::NotFound) => {
                        stats.items_skipped += 1;
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            }
            // `ExpirationTagEnforcer.IsEnabled`: under a retention hold nothing expires and nothing moves.
            if suspended {
                continue;
            }
            let expired = new.retention_date.is_some_and(|d| d <= day_start) && new.policy_tag.is_some();
            // `CollectItemsMarkedForMove` (the item's `ArchiveDate` is today or earlier) and `CollectItemsToMoveByDefault`
            // (no archive tag, older than the default archive tag's age); an item whose retention date has passed expires
            // instead. Calendar items and tasks stay but in Deleted Items (`IsConflictableItem`).
            let movable = archive.is_some()
                && !expired
                && item.size < i64::from(i32::MAX)
                && (!conflictable(&item.item_class) || f.role.0 == Some(FolderRole::DeletedItems));
            let due = movable
                && match new.archive_tag {
                    Some(g) => new.archive_date.is_some_and(|d| d <= day_start) && pt.archive_days(g) > 0,
                    None => default_archive.is_some_and(|days| now - item.received_at > Duration::days(i64::from(days))),
                };
            if due {
                to_archive.push((item.id, f.id));
            }
            // `ExpirationTagEnforcer.EnlistItem`: a tagged item whose retention date is today or earlier, and a tag with an
            // enabled content setting.
            let (Some(g), Some(date)) = (new.policy_tag, new.retention_date) else { continue };
            // `ComparisonFilter(LessThanOrEqual, RetentionDate, UtcNow.Date)`: the date is compared with today's midnight.
            if date > day_start {
                continue;
            }
            match pt.setting(g) {
                Some((_, "DeleteAndAllowRecovery")) => soft.push(item.id),
                Some((_, "PermanentlyDelete")) => hard.push(item.id),
                // MoveToArchive needs an archive mailbox; the other actions are not enforced on tagged items.
                _ => {}
            }
        }
    }
    if let Some(link) = archive {
        move_to_archive(store, account_id, link.archive_id, &by_id, &folder_props, &to_archive, &mut stats).await?;
    }
    // Under a hold `purge_item` keeps what a permanent delete would destroy, in Recoverable Items\\Purges.
    let held = store.hold(account_id).await?.any();
    for batch in soft.chunks(BATCH) {
        for id in batch {
            match store.delete_item(account_id, *id).await {
                Ok(()) => stats.items_soft_deleted += 1,
                Err(_) => stats.items_skipped += 1,
            }
        }
    }
    for batch in hard.chunks(BATCH) {
        for id in batch {
            let r = store.purge_item(account_id, *id).await;
            match r {
                Ok(()) if held => stats.items_soft_deleted += 1,
                Ok(()) => stats.items_hard_deleted += 1,
                Err(_) => stats.items_skipped += 1,
            }
        }
    }
    Ok(stats)
}

/// A folder and its parents, itself first.
fn ancestors<'a>(f: &'a Folder, by_id: &'a std::collections::HashMap<i64, &'a Folder>) -> impl Iterator<Item = &'a Folder> {
    std::iter::successors(Some(f), |x| x.parent_id.and_then(|p| by_id.get(&p).copied())).take(256)
}

/// `LocalArchiveProcessor.MoveToArchive`: the source folder's path below the IPM root is looked up in the archive's IPM root by
/// display name (`FolderHelper.GetTargetFolder`, `LooseStringComparer`), missing folders are created as plain folders
/// (`CreateAndUpdateFolderInArchive`), the item is copied (`CopyItems`: a new item with the same content) and then hard
/// deleted from the source (`DeleteItemFlags.HardDelete`: no Deleted Items, no dumpster). A failed copy keeps the source.
/// A hold does not keep a copy in the source: the original deletes with `COWSession.Settings.TemporaryDisableHold`, the
/// item is in the archive, which the hold covers.
async fn move_to_archive(
    store: &Store,
    _account_id: i64,
    archive_id: i64,
    by_id: &std::collections::HashMap<i64, &Folder>,
    props: &std::collections::HashMap<i64, RetentionProps>,
    items: &[(i64, i64)],
    stats: &mut Stats,
) -> ex_store::Result<()> {
    let ipm = store.folder_by_role(archive_id, FolderRole::MsgFolderRoot).await?;
    let mut targets: std::collections::HashMap<i64, i64> = std::collections::HashMap::new();
    for batch in items.chunks(BATCH) {
        for (item_id, folder_id) in batch {
            let target = match targets.get(folder_id) {
                Some(t) => *t,
                None => {
                    let t = archive_folder_for(store, archive_id, ipm.id, *folder_id, by_id, props).await?;
                    targets.insert(*folder_id, t);
                    t
                }
            };
            match store.copy_item_across(_account_id, *item_id, archive_id, target).await {
                Ok(_) => match store.destroy_item(_account_id, *item_id).await {
                    Ok(()) => stats.items_archived += 1,
                    Err(_) => stats.items_skipped += 1,
                },
                Err(_) => stats.items_skipped += 1,
            }
        }
    }
    Ok(())
}

/// `FolderHelper.LooseStringComparer`: case, accents, symbols and kana width are ignored (here: case and symbols).
fn loose_eq(a: &str, b: &str) -> bool {
    let key = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    a == b || key(a) == key(b)
}

async fn archive_folder_for(
    store: &Store,
    archive_id: i64,
    ipm_id: i64,
    source: i64,
    by_id: &std::collections::HashMap<i64, &Folder>,
    props: &std::collections::HashMap<i64, RetentionProps>,
) -> ex_store::Result<i64> {
    // The names from the folder up to (not including) the IPM root.
    let mut path: Vec<&Folder> = Vec::new();
    let mut cur = by_id.get(&source).copied();
    while let Some(f) = cur {
        if f.role.0 == Some(FolderRole::MsgFolderRoot) || f.role.0 == Some(FolderRole::Root) || path.len() > 64 {
            break;
        }
        path.push(f);
        cur = f.parent_id.and_then(|p| by_id.get(&p).copied());
    }
    path.reverse();
    let mut parent = ipm_id;
    for src in path {
        let existing = store.folders(archive_id).await?;
        let found = existing.iter().find(|c| c.parent_id == Some(parent) && !c.hidden && loose_eq(&c.display_name, &src.display_name));
        parent = match found {
            Some(c) => c.id,
            // A created folder is a plain folder; the container class is copied from the source.
            None => {
                let id = store.create_folder(archive_id, parent, &src.display_name, &src.folder_class).await?.id;
                // `LocalArchiveProcessor.CreateAndUpdateFolderInArchive`: with the source's tags.
                let cur = store.folder_retention(archive_id, id).await?;
                let new = archive_folder_tags(src, &props.get(&src.id).cloned().unwrap_or_default(), &cur);
                if new != cur {
                    store.set_folder_retention(archive_id, id, &new).await?;
                }
                id
            }
        };
    }
    Ok(parent)
}

/// Marks the pass in the mailbox's attributes (the work cycle bookkeeping).
pub async fn mark_run(store: &Store, account_id: i64, now: DateTime<Utc>) -> ex_store::Result<()> {
    store.set_attr(account_id, LAST_RUN_ATTR, &now.timestamp().to_string(), ex_store::Source::Local).await
}

/// One work cycle: every mailbox with a policy whose last pass is older than a day (`force`: all of them).
pub async fn run_due(store: &Store, now: DateTime<Utc>, force: bool) -> Vec<(i64, ex_store::Result<Stats>)> {
    let mut out = Vec::new();
    let Ok(accounts) = store.accounts().await else { return out };
    for a in accounts {
        if !force {
            let last = store
                .attrs(a.id)
                .await
                .ok()
                .and_then(|attrs| attrs.iter().find(|x| x.name == LAST_RUN_ATTR).and_then(|x| x.value.parse::<i64>().ok()));
            if last.is_some_and(|t| now.timestamp() - t < WORK_CYCLE.num_seconds()) {
                continue;
            }
        }
        let has_policy = matches!(retention::mailbox_policy(store, a.id).await, Ok(Some(_)));
        let has_config = !has_policy && matches!(store.mrm_config(a.id).await, Ok(Some(_)));
        if !has_policy && !has_config {
            continue;
        }
        let r = run_mailbox(store, a.id, now).await;
        if r.is_ok() {
            let _ = mark_run(store, a.id, now).await;
        }
        out.push((a.id, r));
    }
    out
}

// ---- a user applies a personal tag ("Assign policy") ----

/// Why a tag could not be assigned (the EWS `ErrorInvalidRetentionTag*` family of `RetentionTagPropertyBase.SetProperty`).
#[derive(Debug)]
pub enum AssignError {
    /// The mailbox has no tag list (`ErrorInvalidRetentionTagNone`).
    UnknownTag,
    /// The tag is not visible to users (`ErrorInvalidRetentionTagInvisible`).
    Invisible,
    /// The tag is not among the list's delete tags: unknown, or an archive tag (`ErrorInvalidRetentionTagTypeMismatch`).
    TypeMismatch,
    Store(ex_store::Error),
}

impl From<ex_store::Error> for AssignError {
    fn from(e: ex_store::Error) -> Self {
        Self::Store(e)
    }
}

/// `RetentionTagPropertyBase.SetProperty`: the tag a user may apply is in the mailbox's tag list for that use
/// (`MailboxSession.GetPolicyTagList`: the delete tags, or with `archive` the archive tags) and visible.
async fn user_tag(store: &Store, account_id: i64, id: Uuid, archive: bool) -> Result<StoreTag, AssignError> {
    let cfg = store.mrm_config(account_id).await?.ok_or(AssignError::UnknownTag)?;
    // A list without the tag answers as a tag of the other kind does (`GetPolicyTagList(action).TryGetValue`; lab).
    let t = cfg.tags.into_iter().find(|t| t.retention_id == id).ok_or(AssignError::TypeMismatch)?;
    if t.is_archive != archive {
        return Err(AssignError::TypeMismatch);
    }
    if !t.is_visible {
        return Err(AssignError::Invisible);
    }
    Ok(t)
}

/// Whether a user may apply the tag `id` for deletion in this mailbox (checked before a request changes anything).
pub async fn check_delete_tag(store: &Store, account_id: i64, id: Uuid) -> Result<(), AssignError> {
    user_tag(store, account_id, id, false).await.map(|_| ())
}

/// Whether a user may apply the tag `id` for archiving in this mailbox.
pub async fn check_archive_tag(store: &Store, account_id: i64, id: Uuid) -> Result<(), AssignError> {
    user_tag(store, account_id, id, true).await.map(|_| ())
}

/// `TimeSpanForRetention` of a tag: the age of its content setting, in whole days.
fn tag_days(t: &StoreTag) -> i32 {
    t.content.first().map_or(0, |c| c.age_days.clamp(0.0, f64::from(i32::MAX)) as i32)
}

/// `RetentionAndArchiveFlags.EventProcessed` (`FlagsMan.ClearEventProcessedFlag`).
const EVENT_PROCESSED: i32 = 0x800;

/// Applies the tag `tag` to an item, or `None` for "Use parent folder policy" (clears it).
pub async fn assign_item_tag(store: &Store, account_id: i64, item_id: i64, tag: Option<Uuid>) -> Result<(), AssignError> {
    let item = store.item(account_id, item_id).await?;
    let cur = store.item_retention(account_id, item_id).await?;
    let mut new = cur.clone();
    match tag {
        None => {
            new.policy_tag = None;
            new.period = None;
            new.retention_date = None;
            new.flags = cur.flags.map(|f| f & !EVENT_PROCESSED);
        }
        Some(id) => {
            let t = user_tag(store, account_id, id, false).await?;
            // A tag that deletes nothing (retention disabled) is put on the item like any other, with a period of 0, which
            // holds against the folder's and the default tag. (`SetPolicyTagForDeleteOnItem` skips `HasNoRetentionAction`
            // only, which a compliance label of the unified policy has, not a tag of a retention policy.)
            let days = tag_days(&t);
            new.policy_tag = Some(id);
            // The start date and its default period stay when the item has them; else the received time and the tag's days.
            let start = match new.start_date_etc {
                Some((_, s)) => s,
                None => {
                    new.start_date_etc = Some((days, Some(item.received_at)));
                    Some(item.received_at)
                }
            };
            new.period = Some(days);
            new.flags = cur.flags.map(|f| f & !EVENT_PROCESSED);
            new.retention_date = start.map(|s| s + Duration::days(i64::from(days)));
        }
    }
    store.set_item_retention(account_id, item_id, &new).await?;
    Ok(())
}

/// Applies the tag `tag` to a folder, or `None` for "Use parent folder policy".
pub async fn assign_folder_tag(store: &Store, account_id: i64, folder_id: i64, tag: Option<Uuid>) -> Result<(), AssignError> {
    let cur = store.folder_retention(account_id, folder_id).await?;
    let mut new = cur.clone();
    match tag {
        None => {
            new.policy_tag = None;
            new.period = None;
            new.flags = cur.flags.map(|f| f & !(flags::EXPLICIT_TAG | flags::PERSONAL_TAG));
        }
        Some(id) => {
            let t = user_tag(store, account_id, id, false).await?;
            new.policy_tag = Some(id);
            new.period = Some(tag_days(&t));
            new.flags = Some(cur.flags.unwrap_or(0) | flags::EXPLICIT_TAG | flags::PERSONAL_TAG);
        }
    }
    store.set_folder_retention(account_id, folder_id, &new).await?;
    Ok(())
}

/// Applies the personal archive tag `tag` to an item, or `None` for "Use parent folder policy".
// The original writes no `ArchivePeriod` for a tag without an
// age ("never move"), and its assistant then takes the tag off again (lab): here it gets a period of 0, as the delete tags
// do, so that the choice holds: the owner's decision, a deliberate difference from Exchange.
pub async fn assign_item_archive_tag(store: &Store, account_id: i64, item_id: i64, tag: Option<Uuid>) -> Result<(), AssignError> {
    let item = store.item(account_id, item_id).await?;
    let cur = store.item_retention(account_id, item_id).await?;
    let mut new = cur.clone();
    match tag {
        None => {
            new.archive_tag = None;
            new.archive_period = None;
            new.archive_date = None;
            new.flags = cur.flags.map(|f| f & !flags::KEEP_IN_PLACE);
        }
        Some(id) => {
            let t = user_tag(store, account_id, id, true).await?;
            let days = tag_days(&t);
            new.archive_tag = Some(id);
            new.flags = Some(cur.flags.map_or(0, |f| f & !flags::KEEP_IN_PLACE));
            let start = match new.start_date_etc {
                Some((_, s)) => s,
                None => {
                    new.start_date_etc = Some((days, Some(item.received_at)));
                    Some(item.received_at)
                }
            };
            new.archive_period = Some(days);
            new.archive_date = retention_date(start, days);
        }
    }
    store.set_item_retention(account_id, item_id, &new).await?;
    Ok(())
}

/// Applies the personal archive tag `tag` to a folder, or `None` for "Use parent folder policy".
pub async fn assign_folder_archive_tag(store: &Store, account_id: i64, folder_id: i64, tag: Option<Uuid>) -> Result<(), AssignError> {
    let cur = store.folder_retention(account_id, folder_id).await?;
    let mut new = cur.clone();
    match tag {
        None => {
            new.archive_tag = None;
            new.archive_period = None;
            new.flags = cur.flags.map(|f| f & !flags::EXPLICIT_ARCHIVE_TAG);
        }
        Some(id) => {
            let t = user_tag(store, account_id, id, true).await?;
            new.archive_tag = Some(id);
            new.archive_period = Some(tag_days(&t));
            new.flags = Some(cur.flags.unwrap_or(0) | flags::EXPLICIT_ARCHIVE_TAG);
        }
    }
    store.set_folder_retention(account_id, folder_id, &new).await?;
    Ok(())
}
