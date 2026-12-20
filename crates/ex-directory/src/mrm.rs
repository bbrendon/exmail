//! The Managed Folder Assistant: applies a mailbox's retention policy.
//!
//! One pass over a mailbox (`ElcTagSubAssistant.InvokeInternal`): provisions the `MRM` configuration the clients read
//! (`TagProvisioner`, `MrmFaiFormatter.Serialize`), stamps the retention properties on folders
//! (`FolderPropertySynchronizer`) and items (`ItemPropertySynchronizer`, start dates by `ItemStartDateCalculator`) and
//! enforces the Delete actions (`ExpirationTagEnforcer`, `TagExpirationExecutor`: `DeleteAndAllowRecovery` is a soft
//! delete into Recoverable Items, `PermanentlyDelete` a hard delete). `MoveToArchive` tags are provisioned and stamped but
//! never executed: exmail has no archive mailboxes.

use chrono::{DateTime, Duration, TimeZone, Utc};
use ex_store::mrm::{MrmConfig, RetentionProps, StoreContent, StoreTag, flags};
use ex_store::{Folder, FolderRole, Item, Store};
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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub config_written: bool,
    pub folders_tagged: usize,
    pub items_updated: usize,
    pub items_soft_deleted: usize,
    pub items_hard_deleted: usize,
    /// Items the pass could not process (quota, vanished).
    pub items_skipped: usize,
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

/// What the assistant makes of one item: the retention properties it should carry.
fn synchronize_item(
    item: &Item,
    cur: &RetentionProps,
    folder: &RetentionProps,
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
    let val_known = val.is_some();
    if val_known {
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
        // `UpdateContentSettingProperties`: the retention period of the tag and the date it expires.
        let g = val.unwrap_or_default();
        let period = match pt.by_id(g) {
            Some(t) if t.kind != "All" => pt.setting(g).map_or(0, |s| s.0),
            _ => default_days,
        };
        let start = sd.and_then(|s| s.1);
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
        new.start_date_etc = cur.start_date_etc;
        if cur.flags.is_some() {
            new.flags = Some(0);
        }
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

/// `TagProvisioner`: the `MRM` configuration of a mailbox from its policy.
fn build_config(policy: &Policy, tags: &[Tag], prev: Option<&MrmConfig>) -> MrmConfig {
    let mut cfg = prev.cloned().unwrap_or_default();
    let mut out = Vec::new();
    for name in &policy.links {
        let Some(t) = tags.iter().find(|t| t.name.eq_ignore_ascii_case(name)) else { continue };
        // The default archive tag is not part of the list a client shows.
        let p = prev.and_then(|c| c.tags.iter().find(|x| x.retention_id == t.retention_uuid()));
        out.push(store_tag(t, p));
    }
    // Tags a user opted in to that the policy does not link are no longer offered: the assistant drops them.
    cfg.tags = out;
    cfg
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
            match want.and_then(|g| pt.setting(g)) {
                Some((days, _)) => {
                    new.period = Some(days);
                    new.flags = Some(cur.flags.unwrap_or(0) | flags::EXPLICIT_TAG);
                }
                None => {
                    new.period = None;
                    new.flags = cur.flags.map(|f| f & !flags::EXPLICIT_TAG);
                }
            }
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
    if new != cur {
        store.set_folder_retention(account_id, f.id, &new).await?;
        stats.folders_tagged += 1;
    }
    Ok(new)
}

/// One pass of the Managed Folder Assistant over a mailbox.
pub async fn run_mailbox(store: &Store, account_id: i64, now: DateTime<Utc>) -> ex_store::Result<Stats> {
    let mut stats = Stats::default();
    // `ElcTagSubAssistant.CheckForPolicy`: a mailbox without a policy has no `MRM` configuration.
    let Some(policy) = retention::mailbox_policy(store, account_id).await? else {
        stats.config_written = store.clear_mrm_config(account_id).await?;
        return Ok(stats);
    };
    let all = retention::load_tags(store).await?;
    let pt = policy_tags(&policy, &all);
    // Provision the tag list.
    let prev = store.mrm_config(account_id).await?;
    let cfg = build_config(&policy, &all, prev.as_ref());
    stats.config_written = store.set_mrm_config(account_id, &cfg).await?;

    let folders = pass_folders(store, account_id).await?;
    let mut folder_props: std::collections::HashMap<i64, RetentionProps> = std::collections::HashMap::new();
    // Parents before children: folder ids grow with creation, a parent exists before its subfolders.
    let mut ordered: Vec<&Folder> = folders.iter().collect();
    ordered.sort_by_key(|f| f.id);
    for f in &ordered {
        let parent = f.parent_id.and_then(|p| folder_props.get(&p));
        let props = synchronize_folder(store, account_id, f, parent, &pt, &mut stats).await?;
        folder_props.insert(f.id, props);
    }

    // Items: tag, then collect what has expired.
    let day_start = day_floor(now);
    let mut soft: Vec<i64> = Vec::new();
    let mut hard: Vec<i64> = Vec::new();
    for f in &ordered {
        let fprops = folder_props.get(&f.id).cloned().unwrap_or_default();
        let items = store.items(account_id, f.id).await?;
        for item in items.into_iter().take(MAX_ITEMS_PER_FOLDER) {
            if !retainable(&item.item_class) {
                continue;
            }
            let overlay = store.item_overlay(account_id, item.id).await?;
            let cur = RetentionProps::from_overlay(&overlay);
            let new = synchronize_item(&item, &cur, &fprops, f.role.0, &pt, now);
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
    // `litigation hold` keeps what a hard delete would destroy (the item goes to Recoverable Items, which the hold keeps).
    let held = store.attrs(account_id).await?.iter().any(|a| a.name == ex_store::quota::attrs::LITIGATION_HOLD && a.value == "1");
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
            let r = if held { store.delete_item(account_id, *id).await } else { store.purge_item(account_id, *id).await };
            match r {
                Ok(()) if held => stats.items_soft_deleted += 1,
                Ok(()) => stats.items_hard_deleted += 1,
                Err(_) => stats.items_skipped += 1,
            }
        }
    }
    Ok(stats)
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
    /// The mailbox has no tag list, or the tag is not in it (`ErrorInvalidRetentionTagNone`).
    UnknownTag,
    /// The tag is not visible to users (`ErrorInvalidRetentionTagInvisible`).
    Invisible,
    /// An archive tag where a delete tag is meant (`ErrorInvalidRetentionTagTypeMismatch`).
    TypeMismatch,
    Store(ex_store::Error),
}

impl From<ex_store::Error> for AssignError {
    fn from(e: ex_store::Error) -> Self {
        Self::Store(e)
    }
}

/// `RetentionTagPropertyBase.SetProperty`: the tag a user may apply for deletion is in the mailbox's tag list
/// (`MailboxSession.GetPolicyTagList`), visible, and not an archive tag.
async fn user_tag(store: &Store, account_id: i64, id: Uuid) -> Result<StoreTag, AssignError> {
    let cfg = store.mrm_config(account_id).await?.ok_or(AssignError::UnknownTag)?;
    let t = cfg.tags.into_iter().find(|t| t.retention_id == id).ok_or(AssignError::UnknownTag)?;
    if t.is_archive {
        return Err(AssignError::TypeMismatch);
    }
    if !t.is_visible {
        return Err(AssignError::Invisible);
    }
    Ok(t)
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
            let t = user_tag(store, account_id, id).await?;
            // `HasNoRetentionAction`: a tag that does nothing leaves the item as it is.
            if t.content.is_empty() {
                return Ok(());
            }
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
            let t = user_tag(store, account_id, id).await?;
            new.policy_tag = Some(id);
            new.period = Some(tag_days(&t));
            new.flags = Some(cur.flags.unwrap_or(0) | flags::EXPLICIT_TAG | flags::PERSONAL_TAG);
        }
    }
    store.set_folder_retention(account_id, folder_id, &new).await?;
    Ok(())
}
