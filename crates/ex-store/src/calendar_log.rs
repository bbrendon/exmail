//! Calendar Logging: copies of the previous versions of meeting items in Recoverable Items\Calendar Logging.
//!
//!
//! What the original does, and what is ported:
//! - Operations: an update (save) of an item, and the group operations Move, MoveToDeletedItems, SoftDelete and HardDelete.
//!   Create and Copy are not copied; a read-flag flip is not a save.
//! - Item classes (`CalendarLoggingHelper.IsCalendarItem`): appointments, recurrence exceptions, appointment series,
//!   meeting messages (`IPM.Schedule.Meeting*`, `IPM.Notification.Meeting*`), meeting inquiries, meeting message series
//!   and parked meeting messages.
//! - An update of a calendar item that is not a meeting is not copied (`CalendarLoggingIncludeAppointments` is a
//!   consumer-only variant, off on premises) but still stamped. The group operations have no such exclusion.
//! - Only items of the IPM subtree are logged. A hard delete from another Recoverable Items folder is copied as it is;
//!   nothing in Calendar Logging itself is ever logged again.
//! - Quotas: no copy while Calendar Logging is larger than `CalendarLoggingQuota` (the mailbox's, 6 GB by default), nor while
//!   Recoverable Items is larger than `RecoverableItemsWarningQuota`. An update is stamped all the same.
//! - A mailbox with `CalendarVersionStoreDisabled` is not logged at all.
//! - The live item is stamped with `CalendarLoggingHelper.AddMetadata` (original folder, creation time, entry id, version
//!   plus one) and `COWSettings.AddMetadata` (who and what client, the trigger action, the time); the copy is the stored
//!   previous version and so carries the stamp of the save that made it. An item that was never stamped is logged as if
//!   created: trigger `Create`, `ItemVersion` 1.
//!
//! The copies live in `rcalendarlogging`, a folder of the dumpster tree: they are outside every folder count and the
//! mailbox size, and inside the Recoverable Items size.

use crate::mapi::{NamedPropKey, Table, set_overlay_tx};
use crate::store::{next_modseq, take_uid};
use crate::{FolderRole, Item, Limit, PropBlob, Result, Store};
use chrono::Utc;
use ex_rules::ids::{MailboxIdentity, fid_for_folder_row, mid_for_item_row};
use ex_rules::props::{PropValue, Style};
use ex_rules::wire::Writer;

use uuid::Uuid;

const CALENDAR_ASSISTANT: Uuid = Uuid::from_u128(0x11000E07_B51B_40D6_AF21_CAA85EDAB1D0);
/// Calendar Logging is kept for 31 days (`CalendarLogExpirationEnforcer.DefaultAgeLimit`, `DefaultAgeLimitForCalendarItems`).
pub const RETENTION_DAYS: i64 = 31;
/// The mailbox's `CalendarLoggingQuota` (`unlimited` or bytes); unset: the 6 GB default.
pub const ATTR_QUOTA: &str = "quota.calendar_logging";
/// `CalendarVersionStoreDisabled` (`true`): the mailbox is not logged, and what is in Calendar Logging expires at once
/// (`CalendarLogExpirationEnforcer.AgeLimit` is zero then).
pub const ATTR_DISABLED: &str = "calendar_logging.version_store_disabled";
const MIDDLE_TIER_PROCESS: &str = "exmail";
const BUILD: &str = "15.2.2562.57";
const SERVER_BUILD: &str = "Version 15.2 (Build 2562.57)";

// `InternalSchema` named properties of `WellKnownPropertySet.CalendarAssistant`, by LID.
const LID_CHANGE_LIST: u32 = 5;
const LID_TRIGGER_ACTION: u32 = 6;
const LID_ORIGINAL_FOLDER_ID: u32 = 7;
const LID_ORIGINAL_CREATION_TIME: u32 = 8;
const LID_ORIGINAL_LAST_MODIFIED: u32 = 9;
const LID_RESPONSIBLE_USER: u32 = 10;
const LID_CLIENT_INFO: u32 = 11;
const LID_CLIENT_PROCESS: u32 = 12;
const LID_CLIENT_MACHINE: u32 = 13;
const LID_CLIENT_BUILD: u32 = 14;
const LID_MIDDLE_TIER_PROCESS: u32 = 15;
const LID_MIDDLE_TIER_SERVER: u32 = 16;
const LID_MIDDLE_TIER_BUILD: u32 = 17;
const LID_SERVER_NAME: u32 = 18;
const LID_SERVER_BUILD: u32 = 19;
const LID_DATABASE_NAME: u32 = 20;
const LID_CLIENT_INTENT: u32 = 21;
const LID_ITEM_VERSION: u32 = 22;
const LID_ORIGINAL_ENTRY_ID: u32 = 23;
const LIDS: [u32; 19] = [
    5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
];

/// `PidTagBody`, `PidTagRtfCompressed`, `PidTagHtml`: not copied (`CoreCalendarItemVersion.ItemBodyAndAttachmentProperties`).
const BODY_PROP_IDS: [u16; 3] = [0x1000, 0x1009, 0x1013];

/// The trigger actions of `COWTriggerAction` that Calendar Logging reacts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Trigger {
    Update,
    Move,
    MoveToDeletedItems,
    HardDelete,
}

impl Trigger {
    /// `COWTriggerAction.ToString()`, the value of `CalendarLogTriggerAction`.
    fn name(self) -> &'static str {
        match self {
            Self::Update => "Update",
            Self::Move => "Move",
            Self::MoveToDeletedItems => "MoveToDeletedItems",
            Self::HardDelete => "HardDelete",
        }
    }
}

/// Who is writing: what `COWSettings.BuildUpdateStampMetadata` reads from the session. The store has no session, so a
/// protocol layer that knows it wraps its work in [`CalendarLogClient::scope`]; without it the values are empty, as
/// Exchange writes them for a session without them.
#[derive(Debug, Clone, Default)]
pub struct CalendarLogClient {
    /// `session.UserLegacyDN`.
    pub responsible_user: String,
    /// `session.ClientInfoString`, e.g. `Client=OWA;Action=ViewPrivateCalendar`.
    pub client_info: String,
    pub client_process: String,
    pub client_machine: String,
    pub client_build: String,
}

tokio::task_local! {
    static CLIENT: CalendarLogClient;
}

impl CalendarLogClient {
    /// Runs `fut` with this client as the author of the calendar changes it makes.
    pub async fn scope<F: std::future::Future>(self, fut: F) -> F::Output {
        CLIENT.scope(self, fut).await
    }
    fn current() -> CalendarLogClient {
        CLIENT.try_with(Clone::clone).unwrap_or_default()
    }
}

/// `ObjectClass.IsOfClass`: the class itself or a derived class (`IPM.Appointment.Foo`), case-insensitive.
fn is_of_class(class: &str, base: &str) -> bool {
    class.len() >= base.len()
        && class.as_bytes()[..base.len()].eq_ignore_ascii_case(base.as_bytes())
        && (class.len() == base.len() || class.as_bytes()[base.len()] == b'.')
}

/// `CalendarLoggingHelper.IsCalendarItem(ICoreItem)`: the cheap test that every non-calendar item fails at its first
/// letters.
pub(crate) fn is_calendar_class(class: &str) -> bool {
    if class.len() < 5 || !class.as_bytes()[..4].eq_ignore_ascii_case(b"IPM.") {
        return false;
    }
    is_calendar_item_class(class)
        || [
            "IPM.Schedule.Meeting",
            "IPM.Notification.Meeting",
            "IPM.Schedule.Inquiry",
            "IPM.MeetingMessageSeries",
            "IPM.Parked.MeetingMessage",
        ]
        .iter()
        .any(|b| is_of_class(class, b))
}

/// An item of a calendar folder rather than a message about one: `IsCalendarItem`, `IsRecurrenceException`,
/// `IsCalendarItemSeries`.
fn is_calendar_item_class(class: &str) -> bool {
    is_of_class(class, "IPM.Appointment")
        || is_of_class(
            class,
            "IPM.OLE.CLASS.{00061055-0000-0000-C000-000000000046}",
        )
}

/// `PidLidAppointmentStateFlags` meeting bit as the store keeps it (`CalendarItem.is_meeting`).
fn is_meeting(props: &serde_json::Value) -> bool {
    props
        .get("is_meeting")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

fn unicode(s: &str) -> Vec<u8> {
    blob_value(&PropValue::Unicode(s.to_owned()))
}

fn blob_value(v: &PropValue) -> Vec<u8> {
    let mut w = Writer::new();
    v.write(&mut w, Style::Nspi);
    w.into_vec()
}

/// 100 ns ticks since 1601 of a Unix time in milliseconds.
fn filetime_ms(ms: i64) -> u64 {
    ((ms.max(-11_644_473_600_000) + 11_644_473_600_000) as u64) * 10_000
}

/// What the stamp of a version says.
#[derive(Debug, Clone)]
struct Stamp {
    trigger: String,
    version: i32,
    intent: Option<i32>,
}

/// The decision to log an operation on one item, with what the copy and the stamp need.
pub(crate) struct Plan {
    log_folder: i64,
    /// Property ids of the `CalendarAssistant` names, indexed like [`LIDS`].
    ids: [Option<u16>; 19],
    /// Whether a version is copied (quotas and the meeting rule allow it) or only the stamp is written.
    copy: bool,
    trigger: Trigger,
    /// The item is in a dumpster folder: copied as it is, no stamp.
    in_dumpster: bool,
    /// A hold applies (`COWSettings.HoldEnabled`): a hard delete is not copied again after the stamp.
    hold: bool,
    identity: MailboxIdentity,
    created_ms: i64,
}

impl Plan {
    fn id(&self, lid: u32) -> Option<u16> {
        LIDS.iter()
            .position(|l| *l == lid)
            .and_then(|i| self.ids[i])
    }
    fn blob(&self, lid: u32, ptype: u16, value: Vec<u8>) -> Option<PropBlob> {
        self.id(lid).map(|id| PropBlob {
            tag: (id as u32) << 16 | ptype as u32,
            value,
        })
    }
}

impl Store {
    /// Whether and how to log an operation on `item`, decided before the write transaction opens. `None` for everything that
    /// is not logged, at the price of one string comparison for items that are not calendar items.
    ///
    /// `new_props` are the props of an [`Trigger::Update`] being saved (the meeting rule reads the item being saved).
    async fn calendar_log_plan_inner(
        &self,
        item: &Item,
        trigger: Trigger,
        new_props: Option<&serde_json::Value>,
    ) -> Result<Option<Plan>> {
        if !is_calendar_class(&item.item_class) || item.flags.contains(crate::Flags::ASSOCIATED) {
            return Ok(None);
        }
        let account_id = item.account_id;
        let Some(log) = self
            .special_folder_opt(account_id, "rcalendarlogging")
            .await?
        else {
            return Ok(None);
        };
        let in_dumpster = self.is_dumpster_folder(item.folder_id).await?;
        if in_dumpster {
            // `SkipGroupOperation`: only a hard delete from a dumpster folder other than Calendar Logging, never an update.
            if trigger != Trigger::HardDelete || item.folder_id == log.id {
                return Ok(None);
            }
        } else if !self.folder_in_ipm_subtree(item.folder_id).await? {
            // `COWSettings.IsCurrentFolderEnabled`: `FolderIPM` folders only.
            return Ok(None);
        }
        let attrs = self.attrs(account_id).await?;
        let attr = |n: &str| attrs.iter().find(|a| a.name == n).map(|a| a.value.as_str());
        // `COWSettings.IsCalendarLoggingEnabled`: `!mailbox.CalendarVersionStoreDisabled`.
        if attr(ATTR_DISABLED) == Some("true") {
            return Ok(None);
        }
        // `COWCalendarLogging.ItemOperation`: an updated calendar item that is not a meeting is only stamped.
        let mut copy = !(trigger == Trigger::Update
            && is_calendar_item_class(&item.item_class)
            && !is_meeting(new_props.unwrap_or(&item.props)));
        if copy && self.calendar_log_over_quota(account_id).await? {
            copy = false;
        }
        // A group operation that is not copied does nothing, an update is still stamped.
        if !copy && trigger != Trigger::Update {
            return Ok(None);
        }
        let identity = {
            let a = self.account(account_id).await?;
            MailboxIdentity::new(account_id, &a.primary_address, &a.display_name, "")
        };
        let keys: Vec<NamedPropKey> = LIDS
            .iter()
            .map(|l| NamedPropKey::Lid {
                guid: CALENDAR_ASSISTANT,
                lid: *l,
            })
            .collect();
        let mut ids = [None; 19];
        for (slot, id) in ids
            .iter_mut()
            .zip(self.named_property_ids(account_id, &keys, true).await?)
        {
            *slot = id;
        }
        let created_ms: i64 = sqlx::query_scalar("SELECT created_ms FROM item WHERE id = ?")
            .bind(item.id)
            .fetch_one(self.pool())
            .await?;
        // `COWSession.HoldEnabled`: a litigation hold as much as Single Item Recovery.
        let hold = self.hold(account_id).await?.any();
        Ok(Some(Plan {
            log_folder: log.id,
            ids,
            copy,
            trigger,
            in_dumpster,
            hold,
            identity,
            created_ms,
        }))
    }

    /// `CalendarLoggingQuota` in force: the mailbox's, 6 GB when unset; an `unlimited` mailbox value is 20% of its
    /// `RecoverableItemsQuota` (`COWSettings.GetDumpsterSessionInfoFromAD`).
    pub async fn calendar_logging_quota(&self, account_id: i64) -> Result<Limit> {
        let a = self.attrs(account_id).await?;
        let Some(v) = a
            .iter()
            .find(|x| x.name == ATTR_QUOTA)
            .and_then(|x| Limit::from_attr(&x.value))
        else {
            return Ok(Limit::bytes(crate::quota::CALENDAR_LOGGING_QUOTA));
        };
        if v.is_unlimited() {
            return Ok(self
                .effective_quotas(account_id)
                .await?
                .recoverable_items
                .0
                .map_or(Limit::UNLIMITED, |r| Limit::bytes(r / 5)));
        }
        Ok(v)
    }

    /// `IsDumpsterOverCalendarLoggingQuota` (Calendar Logging larger than the quota) or `IsDumpsterOverWarningQuota`
    /// (Recoverable Items larger than its warning quota).
    async fn calendar_log_over_quota(&self, account_id: i64) -> Result<bool> {
        if let Some(max) = self.calendar_logging_quota(account_id).await?.0 {
            let size: i64 = sqlx::query_scalar(
                "SELECT COALESCE(SUM(i.size), 0) FROM item i JOIN folder g ON g.id = i.folder_id WHERE g.account_id = ? AND g.special = 'rcalendarlogging'",
            )
            .bind(account_id)
            .fetch_one(self.pool())
            .await?;
            if size.max(0) as u64 > max {
                tracing::info!(
                    account_id,
                    "calendar logging stopped: Calendar Logging is over CalendarLoggingQuota"
                );
                return Ok(true);
            }
        }
        if let Some(warning) = self
            .effective_quotas(account_id)
            .await?
            .recoverable_items_warning
            .0
            && self.usage(account_id).await?.deleted_size > warning
        {
            return Ok(true);
        }
        Ok(false)
    }

    /// Whether the folder is in the IPM subtree (`StoreFolderFlags.FolderIPM`).
    async fn folder_in_ipm_subtree(&self, folder_id: i64) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "WITH RECURSIVE up(id, parent_id, role, n) AS (SELECT id, parent_id, role, 0 FROM folder WHERE id = ?1 \
             UNION ALL SELECT f.id, f.parent_id, f.role, up.n + 1 FROM folder f JOIN up ON f.id = up.parent_id WHERE up.n < 64) \
             SELECT EXISTS(SELECT 1 FROM up WHERE role = ?2)",
        )
        .bind(folder_id)
        .bind(FolderRole::MsgFolderRoot.as_str())
        .fetch_one(self.pool())
        .await?)
    }

    /// The trigger, `ItemVersion` and `ClientIntent` the item's last logged save left on it; `None` when never stamped.
    async fn calendar_log_old_stamp(
        tx: &mut sqlx::SqliteConnection,
        item_id: i64,
        plan: &Plan,
    ) -> Result<Option<Stamp>> {
        let rows: Vec<(i64, Vec<u8>)> =
            sqlx::query_as("SELECT tag, value FROM item_prop WHERE item_id = ?")
                .bind(item_id)
                .fetch_all(&mut *tx)
                .await?;
        let read = |lid: u32, ptype: u16| {
            let id = plan.id(lid)?;
            let (_, v) = rows.iter().find(|(t, _)| (*t >> 16) as u16 == id)?;
            PropValue::read(&mut ex_rules::wire::Reader::new(v), ptype, Style::Nspi).ok()
        };
        let Some(PropValue::I32(version)) = read(LID_ITEM_VERSION, 0x0003) else {
            return Ok(None);
        };
        let trigger = match read(LID_TRIGGER_ACTION, 0x001F) {
            Some(PropValue::Unicode(s)) => s,
            _ => String::new(),
        };
        let intent = match read(LID_CLIENT_INTENT, 0x0003) {
            Some(PropValue::I32(v)) => Some(v),
            _ => None,
        };
        Ok(Some(Stamp {
            trigger,
            version,
            intent,
        }))
    }

    /// `CalendarLoggingHelper.AddMetadata` + `COWSettings.AddMetadata`: the properties a save leaves on the item. The item's
    /// folder is `OriginalFolderId` (the stamp is made before the move).
    fn calendar_log_stamp(
        plan: &Plan,
        item: &Item,
        trigger: &str,
        version: i32,
        old: Option<&Stamp>,
    ) -> Vec<PropBlob> {
        let c = CalendarLogClient::current();
        let mut out = Vec::with_capacity(19);
        let mut put = |lid: u32, ptype: u16, v: Vec<u8>| out.extend(plan.blob(lid, ptype, v));
        // `GetClientIntentFromFolderChangeOperationFlags` (the delete family only). The flags of the request are not known to
        // the store, so only the carry-over of the previous intent remains: kept when the previous action was an update.
        if matches!(
            plan.trigger,
            Trigger::MoveToDeletedItems | Trigger::HardDelete
        ) {
            let carry = old
                .filter(|o| o.trigger == "Update")
                .and_then(|o| o.intent)
                .unwrap_or(0);
            put(
                LID_CLIENT_INTENT,
                0x0003,
                blob_value(&PropValue::I32(carry)),
            );
        }
        let time = |ms: i64| blob_value(&PropValue::SysTime(filetime_ms(ms)));
        let folder = fid_for_folder_row(item.folder_id);
        put(
            LID_ORIGINAL_FOLDER_ID,
            0x0102,
            blob_value(&PropValue::Binary(plan.identity.folder_entry_id(folder))),
        );
        put(LID_ORIGINAL_CREATION_TIME, 0x0040, time(plan.created_ms));
        put(
            LID_ORIGINAL_ENTRY_ID,
            0x0102,
            blob_value(&PropValue::Binary(
                plan.identity
                    .message_entry_id(folder, mid_for_item_row(item.id)),
            )),
        );
        put(
            LID_ITEM_VERSION,
            0x0003,
            blob_value(&PropValue::I32(version)),
        );
        // `COWSettings.BuildUpdateStampMetadata`.
        put(LID_CLIENT_PROCESS, 0x001F, unicode(&c.client_process));
        put(LID_CLIENT_MACHINE, 0x001F, unicode(&c.client_machine));
        put(LID_CLIENT_BUILD, 0x001F, unicode(&c.client_build));
        put(
            LID_MIDDLE_TIER_PROCESS,
            0x001F,
            unicode(MIDDLE_TIER_PROCESS),
        );
        put(LID_MIDDLE_TIER_SERVER, 0x001F, unicode(""));
        put(LID_MIDDLE_TIER_BUILD, 0x001F, unicode(BUILD));
        put(LID_CLIENT_INFO, 0x001F, unicode(&c.client_info));
        put(LID_RESPONSIBLE_USER, 0x001F, unicode(&c.responsible_user));
        put(LID_SERVER_NAME, 0x001F, unicode(""));
        put(LID_SERVER_BUILD, 0x001F, unicode(SERVER_BUILD));
        put(LID_DATABASE_NAME, 0x001F, unicode(""));
        // `COWSettings.GetActionMetadata`.
        put(LID_TRIGGER_ACTION, 0x001F, unicode(trigger));
        put(
            LID_ORIGINAL_LAST_MODIFIED,
            0x0040,
            time(Utc::now().timestamp_millis()),
        );
        // `ChangeList` (the item's change buffer) has no counterpart here.
        let _ = LID_CHANGE_LIST;
        out
    }

    /// Before the write: copies the stored version of the item into Calendar Logging (`CoreCalendarItemVersion.CreateVersion`)
    /// and stamps the live item for the save that follows. Same modseq as the write, no event of its own.
    async fn calendar_log_before_inner(
        tx: &mut sqlx::SqliteConnection,
        item: &Item,
        plan: &Plan,
        modseq: i64,
    ) -> Result<()> {
        if plan.in_dumpster {
            // A hard delete from Recoverable Items: copied as it is (`PerformCowAsNeeded`).
            return Self::calendar_log_copy_tx(tx, item, plan, modseq, None).await;
        }
        let old = Self::calendar_log_old_stamp(tx, item.id, plan).await?;
        if plan.copy {
            // The stored version carries the stamp of the save that made it; one that was never stamped is a created item.
            let created = old
                .is_none()
                .then(|| Self::calendar_log_stamp(plan, item, "Create", 1, None));
            Self::calendar_log_copy_tx(tx, item, plan, modseq, created.as_deref()).await?;
        }
        let stamp = Self::calendar_log_stamp(
            plan,
            item,
            plan.trigger.name(),
            old.as_ref().map_or(1, |o| o.version).saturating_add(1),
            old.as_ref(),
        );
        set_overlay_tx(tx, Table::Item, item.id, &stamp, &[]).await
    }

    /// After a hard delete from the mailbox: the item, now in Recoverable Items and stamped, is copied once more unless a
    /// hold applies (`PerformFolderCopyOnWrite(copyAfterSave: !HoldEnabled)`).
    async fn calendar_log_after_inner(
        tx: &mut sqlx::SqliteConnection,
        item: &Item,
        plan: &Plan,
        modseq: i64,
    ) -> Result<()> {
        if plan.copy && !plan.hold && !plan.in_dumpster {
            Self::calendar_log_copy_tx(tx, item, plan, modseq, None).await?;
        }
        Ok(())
    }

    /// The copy: every property but the bodies and the attachments, marked read, in Calendar Logging. `stamp` replaces the
    /// stamp properties of the source (an item that never had one).
    async fn calendar_log_copy_tx(
        tx: &mut sqlx::SqliteConnection,
        item: &Item,
        plan: &Plan,
        modseq: i64,
        stamp: Option<&[PropBlob]>,
    ) -> Result<()> {
        let props: String = sqlx::query_scalar("SELECT props FROM item WHERE id = ?")
            .bind(item.id)
            .fetch_one(&mut *tx)
            .await?;
        let mut v: serde_json::Value =
            serde_json::from_str(&props).unwrap_or(serde_json::Value::Null);
        if let Some(o) = v.as_object_mut() {
            o.remove("body");
            o.remove("attachments");
        }
        let props = v.to_string();
        let uid = take_uid(tx, plan.log_folder).await?;
        let msg_size = crate::msgsize::props_base(&item.subject, &v);
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO item (account_id, folder_id, uid, item_class, subject, from_addr, to_addrs, message_id, sent_at, received_at, size, flags, \
             keywords, blob, props, modseq, created_modseq, conv_id, conv_index, msg_size) \
             SELECT account_id, ?1, ?2, item_class, subject, from_addr, to_addrs, message_id, sent_at, received_at, \
             CASE WHEN blob IS NULL THEN ?5 ELSE size END, flags | 1, keywords, blob, ?6, ?3, ?3, conv_id, conv_index, \
             CASE WHEN blob IS NULL THEN ?7 ELSE msg_size END FROM item WHERE id = ?4 RETURNING id",
        )
        .bind(plan.log_folder)
        .bind(uid)
        .bind(modseq)
        .bind(item.id)
        .bind(props.len() as i64)
        .bind(&props)
        .bind(msg_size)
        .fetch_one(&mut *tx)
        .await?;
        let rows: Vec<(i64, Vec<u8>)> =
            sqlx::query_as("SELECT tag, value FROM item_prop WHERE item_id = ?")
                .bind(item.id)
                .fetch_all(&mut *tx)
                .await?;
        let replaced: Vec<u16> = if stamp.is_some() {
            LIDS.iter().filter_map(|l| plan.id(*l)).collect()
        } else {
            Vec::new()
        };
        for (tag, value) in rows {
            let pid = (tag >> 16) as u16;
            if BODY_PROP_IDS.contains(&pid) || replaced.contains(&pid) {
                continue;
            }
            sqlx::query("INSERT INTO item_prop (item_id, tag, value) VALUES (?, ?, ?)")
                .bind(id)
                .bind(tag)
                .bind(value)
                .execute(&mut *tx)
                .await?;
        }
        for b in stamp.unwrap_or_default() {
            sqlx::query("INSERT OR REPLACE INTO item_prop (item_id, tag, value) VALUES (?, ?, ?)")
                .bind(id)
                .bind(b.tag as i64)
                .bind(&b.value)
                .execute(&mut *tx)
                .await?;
        }
        Ok(())
    }

    /// `CalendarLogExpirationEnforcer`: Calendar Logging items older than 31 days (`LastModifiedTime`) are destroyed, all of
    /// them when the mailbox is not logged. Returns how many.
    pub async fn purge_expired_calendar_logs(&self, now: chrono::DateTime<Utc>) -> Result<u64> {
        let cutoff = (now - chrono::Duration::days(RETENTION_DAYS)).timestamp_millis();
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT i.account_id, i.id FROM item i JOIN folder g ON g.id = i.folder_id WHERE g.special = 'rcalendarlogging' AND (i.modified_ms <= ?1 \
             OR EXISTS (SELECT 1 FROM account_attr a WHERE a.account_id = i.account_id AND a.name = ?2 AND a.value = 'true')) ORDER BY i.account_id, i.id",
        )
        .bind(cutoff)
        .bind(ATTR_DISABLED)
        .fetch_all(self.pool())
        .await?;
        let mut purged = 0;
        let mut at = 0;
        while at < rows.len() {
            let account_id = rows[at].0;
            let end = at + rows[at..].iter().take_while(|r| r.0 == account_id).count();
            let mut tx = self.begin_write().await?;
            let modseq = next_modseq(&mut tx, account_id).await?;
            for (_, id) in &rows[at..end] {
                let Some(item): Option<Item> = sqlx::query_as(concat!(
                    "SELECT ",
                    item_columns!(),
                    " FROM item WHERE account_id = ? AND id = ?"
                ))
                .bind(account_id)
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                else {
                    continue;
                };
                crate::store::add_tombstone(&mut tx, &item, modseq).await?;
                crate::store::orphan_candidates(&mut tx, "id", *id).await?;
                sqlx::query("DELETE FROM item WHERE id = ?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                purged += 1;
            }
            tx.commit().await?;
            at = end;
        }
        Ok(purged)
    }
}

// The write paths call these through a box: their futures are large in a debug build and the calendar calls run on small stacks.
impl Store {
    pub(crate) async fn calendar_log_plan(
        &self,
        item: &Item,
        trigger: Trigger,
        new_props: Option<&serde_json::Value>,
    ) -> Result<Option<Plan>> {
        Box::pin(self.calendar_log_plan_inner(item, trigger, new_props)).await
    }
    pub(crate) async fn calendar_log_before_tx(
        tx: &mut sqlx::SqliteConnection,
        item: &Item,
        plan: &Plan,
        modseq: i64,
    ) -> Result<()> {
        Box::pin(Self::calendar_log_before_inner(tx, item, plan, modseq)).await
    }
    pub(crate) async fn calendar_log_after_tx(
        tx: &mut sqlx::SqliteConnection,
        item: &Item,
        plan: &Plan,
        modseq: i64,
    ) -> Result<()> {
        Box::pin(Self::calendar_log_after_inner(tx, item, plan, modseq)).await
    }
}
