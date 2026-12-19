//! One-time move of exmail's older option copies to where Exchange keeps them (`owa_user_options.rs`):
//!
//! - `owa.message_options` (members of `MailboxMessageConfiguration`) into the `OWA.UserOptions` dictionary;
//! - the working-hours members of `owa.calendar_options` (`WorkDays`, `WorkingHoursStartTime`, `WorkingHoursEndTime`,
//!   `WorkingHoursTimeZone`) into a new `IPM.Configuration.WorkHours` message of the Calendar.
//!
//! - the other members of `owa.calendar_options` into `OWA.UserOptions` entries (`weekstartday`, `hourincrement`, ...) and
//!   `DefaultReminderTime` into the `piRemindDefault` entry of the Calendar folder's `Calendar` configuration
//!   (`owa_calendar_options.rs`); this part has its own marker ([`CALENDAR_MARKER_KEY`]), as it came later.
//!
//! Rules: a value already in the new place is never overwritten (a dictionary entry with the same key, or any WorkHours
//! message); the old settings are left as they are (no longer read); a mailbox is marked when done ([`MARKER_KEY`]) so
//! a later start does not copy again (also not after the new copy was deleted on purpose). A mailbox that fails is
//! logged and not marked, the others go on; the server starts in any case.

use crate::options_mail::{CALENDAR_KEY, MESSAGE_KEY, WORKING_HOURS_MEMBERS};
use crate::owa_calendar_options::{CALENDAR_CONFIG, CALENDAR_OPTIONS, REMINDER_KEY};
use crate::owa_user_options::{DEFAULT_WORK_DAYS, DEFAULT_WORK_END, DEFAULT_WORK_START, Kind, MESSAGE_OPTIONS, stored_form, typed, work_hours_zone};
use ex_http::AppState;
use ex_store::{Account, FolderRole, WorkingHours};
use serde_json::{Value, json};
use tracing::{info, warn};

/// Account setting set once a mailbox's older option copies were looked at.
pub const MARKER_KEY: &str = "owa.options_migrated";

/// Account setting set once a mailbox's older calendar options (the members that are not working hours) were looked at.
pub const CALENDAR_MARKER_KEY: &str = "owa.calendar_options_migrated";

/// What [`migrate_legacy_options`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MigrationSummary {
    /// Mailboxes looked at in this run (not yet marked).
    pub checked: usize,
    /// Mailboxes that had something copied.
    pub migrated: usize,
    /// Mailboxes whose message options gained at least one dictionary entry.
    pub message_options: usize,
    /// Mailboxes that got a WorkHours message.
    pub working_hours: usize,
    /// Older values not copied because the new place already had another value (kept).
    pub conflicts: usize,
    /// Mailboxes that failed (not marked; tried again at the next start).
    pub failed: usize,
    /// Mailboxes whose calendar options were looked at in this run (not yet marked).
    pub calendar_checked: usize,
    /// Mailboxes that gained at least one calendar option entry.
    pub calendar_options: usize,
}

#[derive(Default)]
struct One {
    messages: bool,
    hours: bool,
    conflicts: usize,
    /// The dictionary keys of the conflicts (names only, no values: they may hold signatures).
    conflict_keys: Vec<&'static str>,
}

/// Runs the migration for every mailbox not yet marked and logs the counts.
pub async fn migrate_legacy_options(state: &AppState) -> MigrationSummary {
    let mut sum = MigrationSummary::default();
    let accounts = match state.store.accounts().await {
        Ok(a) => a,
        Err(e) => {
            warn!(error = %e, "OWA options migration: listing the mailboxes failed");
            return sum;
        }
    };
    for acct in &accounts {
        match state.store.get_config(acct.id, MARKER_KEY).await {
            Ok(Some(_)) => continue,
            Ok(None) => {}
            Err(e) => {
                warn!(account = %acct.primary_address, error = %e, "OWA options migration: reading the marker failed");
                sum.failed += 1;
                continue;
            }
        }
        sum.checked += 1;
        match migrate_one(state, acct).await {
            Ok(one) => {
                sum.migrated += usize::from(one.messages || one.hours);
                sum.message_options += usize::from(one.messages);
                sum.working_hours += usize::from(one.hours);
                sum.conflicts += one.conflicts;
                if one.conflicts > 0 {
                    info!(account = %acct.primary_address, kept = one.conflicts, keys = %one.conflict_keys.join(","), "OWA options migration: older message options differ from the OWA.UserOptions entries, which were kept");
                }
            }
            Err(e) => {
                warn!(account = %acct.primary_address, error = %e, "OWA options migration failed for this mailbox");
                sum.failed += 1;
            }
        }
    }
    migrate_calendar_options(state, &accounts, &mut sum).await;
    if sum.checked > 0 || sum.failed > 0 || sum.calendar_checked > 0 {
        info!(
            checked = sum.checked,
            message_options = sum.message_options,
            working_hours = sum.working_hours,
            calendar_options = sum.calendar_options,
            conflicts_kept = sum.conflicts,
            failed = sum.failed,
            "OWA options migration: {} mailbox(es) migrated",
            sum.migrated
        );
    }
    sum
}

async fn migrate_one(state: &AppState, acct: &Account) -> ex_store::Result<One> {
    let mut one = One::default();
    // Message options: each older member whose dictionary key is not there yet.
    if let Some(Value::Object(old)) = state.store.get_config(acct.id, MESSAGE_KEY).await? {
        let dict = ex_ews::mailbox_option_entries(&state.store, acct.id).await?;
        let mut add: Vec<(&str, &str, String)> = Vec::new();
        for (member, key, kind) in MESSAGE_OPTIONS {
            let Some(v) = old.get(*member) else { continue };
            let Some((ty, text)) = stored_form(*kind, v) else { continue };
            match dict.iter().find(|(k, _)| k == key) {
                Some((_, e)) => {
                    if typed(*kind, key, e).as_ref() != Some(v) {
                        one.conflicts += 1;
                        one.conflict_keys.push(key);
                    }
                }
                None => add.push((key, ty, text)),
            }
        }
        if !add.is_empty() {
            let borrowed: Vec<(&str, &str, &str)> = add.iter().map(|(k, t, v)| (*k, *t, v.as_str())).collect();
            ex_ews::set_mailbox_options(&state.store, acct.id, &borrowed).await?;
            one.messages = true;
        }
    }
    // Working hours: only when the older copy has them and the Calendar has no WorkHours message.
    if let Some(Value::Object(old)) = state.store.get_config(acct.id, CALENDAR_KEY).await?
        && WORKING_HOURS_MEMBERS.iter().any(|k| old.contains_key(*k))
        && !state.store.has_working_hours_message(acct.id).await?
    {
        let int = |k: &str, d: u16, lo: i64, hi: i64| old.get(k).and_then(Value::as_i64).filter(|n| (lo..=hi).contains(n)).map_or(d, |n| n as u16);
        let (start, end) = (int("WorkingHoursStartTime", DEFAULT_WORK_START, 0, 1439), int("WorkingHoursEndTime", DEFAULT_WORK_END, 0, 1439));
        let (start, end) = if start > end { (DEFAULT_WORK_START, DEFAULT_WORK_END) } else { (start, end) };
        // The zone the user saw: the stored one, else the mailbox's own (what exmail's OWA showed without one).
        let stored_zone = old.get("WorkingHoursTimeZone").and_then(|z| z["TimeZoneId"].as_str()).filter(|z| crate::regional::valid_time_zone(z)).map(str::to_owned);
        let zone = match stored_zone {
            Some(z) => z,
            None => crate::regional::load(state, acct).await.time_zone.filter(|z| crate::regional::valid_time_zone(z)).unwrap_or_else(|| "UTC".to_owned()),
        };
        let w = WorkingHours {
            days: old.get("WorkDays").and_then(Value::as_u64).filter(|d| *d <= 0x7F).map_or(DEFAULT_WORK_DAYS, |d| d as u8),
            start_minutes: start,
            end_minutes: end,
            time_zone: work_hours_zone(&zone),
            is_default: false,
        };
        state.store.set_working_hours(acct.id, &w).await?;
        one.hours = true;
    }
    state.store.set_config(acct.id, MARKER_KEY, Some(&json!({"version": 1, "at": chrono::Utc::now().to_rfc3339()}))).await?;
    Ok(one)
}

/// The calendar options pass: the members of the older `owa.calendar_options` that are not working hours.
async fn migrate_calendar_options(state: &AppState, accounts: &[Account], sum: &mut MigrationSummary) {
    for acct in accounts {
        match state.store.get_config(acct.id, CALENDAR_MARKER_KEY).await {
            Ok(Some(_)) => continue,
            Ok(None) => {}
            Err(e) => {
                warn!(account = %acct.primary_address, error = %e, "OWA options migration: reading the calendar marker failed");
                sum.failed += 1;
                continue;
            }
        }
        sum.calendar_checked += 1;
        match migrate_calendar_one(state, acct).await {
            Ok((copied, conflicts)) => {
                sum.calendar_options += usize::from(copied);
                sum.conflicts += conflicts.len();
                if !conflicts.is_empty() {
                    info!(account = %acct.primary_address, kept = conflicts.len(), keys = %conflicts.join(","), "OWA options migration: older calendar options differ from the OWA.UserOptions entries, which were kept");
                }
            }
            Err(e) => {
                warn!(account = %acct.primary_address, error = %e, "OWA options migration of the calendar options failed for this mailbox");
                sum.failed += 1;
            }
        }
    }
}

/// Copies one mailbox's older calendar options; `(something copied, the keys of the conflicts)`.
async fn migrate_calendar_one(state: &AppState, acct: &Account) -> ex_store::Result<(bool, Vec<&'static str>)> {
    let mut copied = false;
    let mut conflicts: Vec<&'static str> = Vec::new();
    if let Some(Value::Object(old)) = state.store.get_config(acct.id, CALENDAR_KEY).await? {
        let dict = ex_ews::mailbox_option_entries(&state.store, acct.id).await?;
        let mut add: Vec<(&str, &str, String)> = Vec::new();
        for (member, key, kind) in CALENDAR_OPTIONS {
            let Some(v) = old.get(*member) else { continue };
            let Some((ty, text)) = stored_form(*kind, v) else { continue };
            match dict.iter().find(|(k, _)| k == key) {
                // The entry that is there wins; it only counts as a conflict when it reads differently.
                Some((_, e)) => {
                    if typed(*kind, key, e).as_ref() != Some(v) {
                        conflicts.push(key);
                    }
                }
                None => add.push((key, ty, text)),
            }
        }
        if !add.is_empty() {
            let borrowed: Vec<(&str, &str, &str)> = add.iter().map(|(k, t, v)| (*k, *t, v.as_str())).collect();
            ex_ews::set_mailbox_options(&state.store, acct.id, &borrowed).await?;
            copied = true;
        }
        // `DefaultReminderTime`: whole minutes in the Calendar folder's `Calendar` configuration.
        if let Some(m) = old.get("DefaultReminderTime").and_then(Value::as_i64).filter(|m| (0..=i64::from(i32::MAX)).contains(m)) {
            let cal = ex_ews::folder_config_entries(&state.store, acct.id, FolderRole::Calendar, CALENDAR_CONFIG).await?;
            match cal.iter().find(|(k, _)| k == REMINDER_KEY) {
                Some((_, e)) => {
                    if typed(Kind::Int, REMINDER_KEY, e) != Some(json!(m)) {
                        conflicts.push(REMINDER_KEY);
                    }
                }
                None => {
                    ex_ews::set_folder_config_entries(&state.store, acct.id, FolderRole::Calendar, CALENDAR_CONFIG, &[(REMINDER_KEY, "Integer32", &m.to_string())]).await?;
                    copied = true;
                }
            }
        }
    }
    state.store.set_config(acct.id, CALENDAR_MARKER_KEY, Some(&json!({"version": 1, "at": chrono::Utc::now().to_rfc3339()}))).await?;
    Ok((copied, conflicts))
}
