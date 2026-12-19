//! The follow-up flag of a message (`PidTagFlagStatus`): not flagged (0), complete (1) or flagged (2).
//!
//! Exchange keeps the state in MAPI properties of the message (`Item.SetFlagInternal`, `Item.CompleteFlagInternal` and
//! `Item.ClearFlag` in `Microsoft.Exchange.Data.Storage`): `FlagStatus`, `FlagCompleteTime`, `ToDoItemFlags`,
//! `FollowupIcon`, `MessageStatus` and the task properties (`PidLidTaskStatus`, `PidLidPercentComplete`,
//! `PidLidTaskComplete`, `PidLidTaskDateCompleted`, the flag's start and due dates, `PidLidFlagRequest`, ...). IMAP4 shows
//! `\Flagged` only for `FlagStatus.Flagged`.
//!
//! exmail keeps the state in two places that [`Store::set_flags`] keeps in step: the index bits [`Flags::FLAGGED`]
//! (status 2) and [`Flags::FLAG_COMPLETE`] (status 1), which every list reads, and the MAPI overlay with the properties
//! above, which MAPI reads and EWS / EAS take the times from. A writer that only knows the bits (IMAP, ActiveSync) gets
//! the default properties; [`Store::set_follow_up`] takes the dates too.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::error::Result;
use crate::mapi::{NamedPropKey, PropBlob};
use crate::model::{Flags, Item};
use crate::store::Store;
use ex_rules::props::{PropValue, Style};

/// `PidTagFlagStatus` values (`FlagStatus`).
pub const NOT_FLAGGED: i32 = 0;
pub const COMPLETE: i32 = 1;
pub const FLAGGED: i32 = 2;

const TAG_FLAG_STATUS: u16 = 0x1090;
const TAG_FLAG_COMPLETE_TIME: u16 = 0x1091;
const TAG_FOLLOWUP_ICON: u16 = 0x1095;
const TAG_MESSAGE_STATUS: u16 = 0x0E17;
const TAG_TODO_ITEM_FLAGS: u16 = 0x0E2B;
/// `PSETID_Common` and `PSETID_Task` (MS-OXPROPS 1.3.2).
const PSETID_COMMON: Uuid = Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046);
const PSETID_TASK: Uuid = Uuid::from_u128(0x0006_2003_0000_0000_c000_0000_0000_0046);

fn common(lid: u32) -> NamedPropKey {
    NamedPropKey::Lid { guid: PSETID_COMMON, lid }
}
fn task(lid: u32) -> NamedPropKey {
    NamedPropKey::Lid { guid: PSETID_TASK, lid }
}
/// `PidLidFlagRequest`, `PidLidToDoTitle`, `PidLidToDoOrdinalDate`, the flag's start and due date.
fn flag_request() -> NamedPropKey {
    common(0x8530)
}
fn todo_title() -> NamedPropKey {
    common(0x85A4)
}
fn todo_ordinal() -> NamedPropKey {
    common(0x85BF)
}
fn start_date() -> NamedPropKey {
    common(0x8516)
}
fn due_date() -> NamedPropKey {
    common(0x8517)
}
/// `PidLidTaskStatus`, `PidLidPercentComplete`, `PidLidTaskDateCompleted`, `PidLidTaskComplete`.
fn task_status() -> NamedPropKey {
    task(0x8101)
}
fn percent_complete() -> NamedPropKey {
    task(0x8102)
}
fn date_completed() -> NamedPropKey {
    task(0x810F)
}
fn task_complete() -> NamedPropKey {
    task(0x811C)
}

/// 100 ns ticks between 1601-01-01 and 1970-01-01.
const FILETIME_UNIX_EPOCH: i64 = 116_444_736_000_000_000;

fn filetime(t: DateTime<Utc>) -> u64 {
    (t.timestamp() * 10_000_000 + i64::from(t.timestamp_subsec_nanos()) / 100 + FILETIME_UNIX_EPOCH) as u64
}

fn from_filetime(ft: u64) -> Option<DateTime<Utc>> {
    let ticks = (ft as i64).checked_sub(FILETIME_UNIX_EPOCH)?;
    DateTime::from_timestamp(ticks.div_euclid(10_000_000), (ticks.rem_euclid(10_000_000) * 100) as u32)
}

fn blob(id: u16, v: PropValue) -> PropBlob {
    let mut w = ex_rules::wire::Writer::new();
    v.write(&mut w, Style::Nspi);
    PropBlob { tag: (u32::from(id) << 16) | u32::from(v.ptype()), value: w.into_vec() }
}

/// The follow-up state to store.
#[derive(Debug, Clone, PartialEq)]
pub enum FollowUp {
    /// `Item.ClearFlag`.
    Clear,
    /// `Item.SetFlag`: the flag with its optional start and due dates.
    Flagged { start: Option<DateTime<Utc>>, due: Option<DateTime<Utc>> },
    /// `Item.CompleteFlag`: completed at `time` (now when `None`).
    Complete { time: Option<DateTime<Utc>> },
}

/// What a message's follow-up flag holds (EWS `Flag`, ActiveSync `Flag`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FollowUpInfo {
    pub status: i32,
    pub start: Option<DateTime<Utc>>,
    pub due: Option<DateTime<Utc>>,
    /// `PidTagFlagCompleteTime`.
    pub complete_time: Option<DateTime<Utc>>,
    /// `PidLidTaskDateCompleted` (the date of the completion).
    pub complete_date: Option<DateTime<Utc>>,
    /// `PidLidFlagRequest` (the flag's text, e.g. "Flag for follow up"), when the message has one.
    pub request: Option<String>,
}

impl Flags {
    /// `PidTagFlagStatus` of these index flags.
    pub fn follow_up_status(self) -> i32 {
        if self.contains(Flags::FLAGGED) {
            FLAGGED
        } else if self.contains(Flags::FLAG_COMPLETE) {
            COMPLETE
        } else {
            NOT_FLAGGED
        }
    }

    /// These flags with the follow-up state `status` (the other bits stay). Setting one state clears the other bit.
    pub fn with_follow_up(self, status: i32) -> Flags {
        let base = self.without(Flags::FLAGGED).without(Flags::FLAG_COMPLETE);
        match status {
            FLAGGED => base.with(Flags::FLAGGED),
            COMPLETE => base.with(Flags::FLAG_COMPLETE),
            _ => base,
        }
    }

    /// Both follow-up bits cannot be set: the flagged state wins (an IMAP `+FLAGS \Flagged` on a complete message).
    pub fn normalized(self) -> Flags {
        if self.contains(Flags::FLAGGED) { self.without(Flags::FLAG_COMPLETE) } else { self }
    }
}

/// Property sets of the three states, as in `write_mail_props` of the migration (`Item.SetFlagInternal`,
/// `CompleteFlagInternal`, `ClearFlag`).
struct Props {
    set_fixed: Vec<(u16, PropValue)>,
    set_named: Vec<(NamedPropKey, PropValue)>,
    del_fixed: Vec<u16>,
    del_named: Vec<NamedPropKey>,
}

fn props_for(item: &Item, f: &FollowUp, now: DateTime<Utc>) -> Props {
    let draft = item.flags.contains(Flags::DRAFT);
    let mut p = Props { set_fixed: vec![], set_named: vec![], del_fixed: vec![], del_named: vec![] };
    match f {
        FollowUp::Flagged { start, due } => {
            p.set_fixed.push((TAG_FLAG_STATUS, PropValue::I32(FLAGGED)));
            p.set_fixed.push((TAG_MESSAGE_STATUS, PropValue::I32(2)));
            p.set_fixed.push((TAG_TODO_ITEM_FLAGS, PropValue::I32(if draft { 8 } else { 1 })));
            if !draft {
                // ItemColor.Red; a draft gets IsFlagSetForRecipient instead.
                p.set_fixed.push((TAG_FOLLOWUP_ICON, PropValue::I32(6)));
            }
            p.set_named.push((flag_request(), PropValue::Unicode("Flag for follow up".into())));
            p.set_named.push((todo_title(), PropValue::Unicode(item.subject.clone())));
            p.set_named.push((task_status(), PropValue::I32(0)));
            p.set_named.push((percent_complete(), PropValue::F64(0.0)));
            p.set_named.push((task_complete(), PropValue::Bool(false)));
            match start {
                Some(s) => p.set_named.push((start_date(), PropValue::SysTime(filetime(*s)))),
                None => p.del_named.push(start_date()),
            }
            match due {
                Some(d) => p.set_named.push((due_date(), PropValue::SysTime(filetime(*d)))),
                None => p.del_named.push(due_date()),
            }
            p.set_named.push((todo_ordinal(), PropValue::SysTime(filetime(item.received_at))));
            p.del_fixed.push(TAG_FLAG_COMPLETE_TIME);
            p.del_named.push(date_completed());
        }
        FollowUp::Complete { time } => {
            let c = time.unwrap_or(now);
            p.set_fixed.push((TAG_FLAG_STATUS, PropValue::I32(COMPLETE)));
            p.set_fixed.push((TAG_MESSAGE_STATUS, PropValue::I32(2)));
            p.set_fixed.push((TAG_TODO_ITEM_FLAGS, PropValue::I32(if draft { 8 } else { 1 })));
            p.del_fixed.push(TAG_FOLLOWUP_ICON);
            p.set_named.push((task_complete(), PropValue::Bool(true)));
            p.set_named.push((percent_complete(), PropValue::F64(1.0)));
            p.set_fixed.push((TAG_FLAG_COMPLETE_TIME, PropValue::SysTime(filetime(c))));
            // `CompleteFlagInternal` stores `CompleteDate` as the date of the completion; the full time is FlagCompleteTime.
            let date = c.date_naive().and_hms_opt(0, 0, 0).map_or(c, |n| n.and_utc());
            p.set_named.push((date_completed(), PropValue::SysTime(filetime(date))));
        }
        FollowUp::Clear => {
            p.del_fixed.extend([TAG_FLAG_STATUS, TAG_FLAG_COMPLETE_TIME, TAG_FOLLOWUP_ICON, TAG_MESSAGE_STATUS, TAG_TODO_ITEM_FLAGS]);
            p.del_named.extend([
                flag_request(),
                todo_title(),
                todo_ordinal(),
                start_date(),
                due_date(),
                task_status(),
                percent_complete(),
                task_complete(),
                date_completed(),
            ]);
        }
    }
    p
}

fn state_of(f: &FollowUp) -> i32 {
    match f {
        FollowUp::Clear => NOT_FLAGGED,
        FollowUp::Flagged { .. } => FLAGGED,
        FollowUp::Complete { .. } => COMPLETE,
    }
}

impl Store {
    /// Stores the follow-up state of a message: the index bits and the properties Exchange writes
    /// (`Item.SetFlag` / `CompleteFlag` / `ClearFlag`). Returns the updated item.
    pub async fn set_follow_up(&self, account_id: i64, item_id: i64, f: FollowUp) -> Result<Item> {
        let item = self.item(account_id, item_id).await?;
        let flags = item.flags.with_follow_up(state_of(&f));
        // The bits first without the default properties (`set_flags` writes them only on a state change), then the
        // properties of this call.
        self.set_flags_raw(account_id, item_id, flags, None).await?;
        self.write_follow_up_props(account_id, &item, &f).await
    }

    /// A reminder on a message (Outlook "Add reminder" of a flagged mail): `PidLidReminderSet` (0x8503), `PidLidReminderTime`
    /// (0x8502) and `PidLidReminderSignalTime` (0x8560) of `PSETID_Common`. `None` removes the reminder.
    pub async fn set_message_reminder(&self, account_id: i64, item_id: i64, at: Option<DateTime<Utc>>) -> Result<Item> {
        let keys = [common(0x8503), common(0x8502), common(0x8560)];
        let ids = self.named_property_ids(account_id, &keys, at.is_some()).await?;
        let mut set = Vec::new();
        let mut delete = Vec::new();
        match at {
            Some(t) => {
                for (id, v) in ids.iter().zip([PropValue::Bool(true), PropValue::SysTime(filetime(t)), PropValue::SysTime(filetime(t))]) {
                    if let Some(id) = id {
                        set.push(blob(*id, v));
                    }
                }
            }
            None => {
                let old = self.item_overlay(account_id, item_id).await?;
                delete.extend(ids.iter().flatten().copied().filter(|id| old.iter().any(|b| (b.tag >> 16) as u16 == *id)));
            }
        }
        if set.is_empty() && delete.is_empty() {
            return self.item(account_id, item_id).await;
        }
        self.set_item_overlay(account_id, item_id, &set, &delete).await
    }

    /// The overlay writes of a state change; the item is the one before the change.
    pub(crate) async fn write_follow_up_props(&self, account_id: i64, item: &Item, f: &FollowUp) -> Result<Item> {
        let p = props_for(item, f, Utc::now());
        let named_set: Vec<NamedPropKey> = p.set_named.iter().map(|(k, _)| k.clone()).collect();
        let ids = if named_set.is_empty() { vec![] } else { self.named_property_ids(account_id, &named_set, true).await? };
        let mut set: Vec<PropBlob> = p.set_fixed.into_iter().map(|(id, v)| blob(id, v)).collect();
        for ((_, v), id) in p.set_named.into_iter().zip(ids) {
            if let Some(id) = id {
                set.push(blob(id, v));
            }
        }
        let mut delete: Vec<u16> = p.del_fixed;
        if !p.del_named.is_empty() {
            delete.extend(self.named_property_ids(account_id, &p.del_named, false).await?.into_iter().flatten());
        }
        // Only what is there is deleted, so an item without a flag is not rewritten.
        let old = self.item_overlay(account_id, item.id).await?;
        let has = |id: u16| old.iter().any(|b| (b.tag >> 16) as u16 == id);
        delete.retain(|id| has(*id));
        set.retain(|b| !old.contains(b));
        if set.is_empty() && delete.is_empty() {
            return self.item(account_id, item.id).await;
        }
        self.set_item_overlay(account_id, item.id, &set, &delete).await
    }

    /// What the flag of a message holds. The status comes from the index bits; the times from the overlay.
    pub async fn follow_up_info(&self, account_id: i64, item: &Item) -> FollowUpInfo {
        let mut info = FollowUpInfo { status: item.flags.follow_up_status(), ..Default::default() };
        if info.status == NOT_FLAGGED {
            return info;
        }
        let Ok(overlay) = self.item_overlay(account_id, item.id).await else { return info };
        let keys = [start_date(), due_date(), date_completed(), flag_request()];
        let ids = self.named_property_ids(account_id, &keys, false).await.unwrap_or_default();
        let time_of = |id: Option<u16>| -> Option<DateTime<Utc>> {
            let id = id?;
            let b = overlay.iter().find(|b| (b.tag >> 16) as u16 == id && (b.tag & 0xFFFF) == 0x40)?;
            from_filetime(u64::from_le_bytes(b.value.get(..8)?.try_into().ok()?))
        };
        info.complete_time = time_of(Some(TAG_FLAG_COMPLETE_TIME));
        if let [s, d, c, r] = ids[..] {
            info.start = time_of(s);
            info.due = time_of(d);
            info.complete_date = time_of(c);
            info.request = r.and_then(|id| overlay.iter().find(|b| (b.tag >> 16) as u16 == id && (b.tag & 0xFFFF) == 0x1F)).and_then(|b| {
                let u: Vec<u16> = b.value.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|c| *c != 0).collect();
                String::from_utf16(&u).ok()
            });
        }
        info
    }

    /// The default properties of a state change made through the index bits only (IMAP, ActiveSync, a list action):
    /// called by `set_flags` after the bits changed from `old` to `new`.
    pub async fn follow_up_changed(&self, account_id: i64, before: &Item, new: Flags) -> Result<()> {
        let f = match new.follow_up_status() {
            FLAGGED => FollowUp::Flagged { start: None, due: None },
            COMPLETE => FollowUp::Complete { time: None },
            _ => FollowUp::Clear,
        };
        self.write_follow_up_props(account_id, before, &f).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_of_the_bits() {
        assert_eq!(Flags::default().follow_up_status(), NOT_FLAGGED);
        assert_eq!(Flags::FLAGGED.follow_up_status(), FLAGGED);
        assert_eq!(Flags::FLAG_COMPLETE.follow_up_status(), COMPLETE);
        let f = Flags::SEEN.with(Flags::FLAGGED).with_follow_up(COMPLETE);
        assert!(f.contains(Flags::SEEN) && f.contains(Flags::FLAG_COMPLETE) && !f.contains(Flags::FLAGGED));
        assert_eq!(Flags::FLAGGED.with(Flags::FLAG_COMPLETE).normalized(), Flags::FLAGGED);
    }
}
