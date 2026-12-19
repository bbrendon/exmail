//! The one-time move of exmail's older option copies (`owa.message_options`, `owa.calendar_options`) into `OWA.UserOptions`, the
//! Calendar's `Calendar` configuration and the WorkHours message (`options_migration.rs`).

use super::*;
use crate::options_migration::{MARKER_KEY, MigrationSummary, migrate_legacy_options};

async fn acct(e: &Env, addr: &str) -> ex_store::Account {
    e.state.store.account_by_address(addr).await.unwrap().unwrap()
}

async fn entry(e: &Env, id: i64, key: &str) -> Option<Value> {
    ex_ews::mailbox_option_entries(&e.state.store, id).await.unwrap().into_iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

#[tokio::test]
async fn older_copies_are_moved_once_without_overwriting_or_deleting() {
    let e = env().await;
    let st = &e.state.store;
    let (alice, bob, carol) = (acct(&e, "alice@example.test").await, acct(&e, "bob@example.test").await, acct(&e, "carol@example.test").await);
    // Alice: message options (one of them already set in the dictionary, differently) and working hours with a zone.
    let old_msg = json!({"DefaultFontName": "Arial", "SignatureHtml": "<div>Alice</div>", "AutoAddSignature": true, "PreviewMarkAsReadBehavior": 0,
        "DefaultFontSize": "not a number", "Unknown": 1});
    st.set_config(alice.id, crate::options_mail::MESSAGE_KEY, Some(&old_msg)).await.unwrap();
    ex_ews::set_mailbox_options(st, alice.id, &[("composefontname", "String", "Calibri")]).await.unwrap();
    let old_cal = json!({"WorkDays": 30, "WorkingHoursStartTime": 450, "WorkingHoursEndTime": 960,
        "WorkingHoursTimeZone": {"DisplayName": "(UTC+01:00) Amsterdam", "TimeZoneId": "W. Europe Standard Time"}, "ShowWeekNumbers": true});
    st.set_config(alice.id, crate::options_mail::CALENDAR_KEY, Some(&old_cal)).await.unwrap();
    // Bob: working hours in the older copy, but a WorkHours message already (kept); no zone stored.
    st.set_config(bob.id, crate::options_mail::CALENDAR_KEY, Some(&json!({"WorkDays": 2, "WorkingHoursStartTime": 60}))).await.unwrap();
    let bobs = ex_store::WorkingHours { days: 64, start_minutes: 300, end_minutes: 400, time_zone: crate::owa_user_options::work_hours_zone("UTC"), is_default: false };
    st.set_working_hours(bob.id, &bobs).await.unwrap();
    // Carol: calendar options without working hours (no message is made), no time zone chosen.
    st.set_config(carol.id, crate::options_mail::CALENDAR_KEY, Some(&json!({"ShowWeekNumbers": true}))).await.unwrap();

    let sum = migrate_legacy_options(&e.state).await;
    // Alice and Carol had calendar options besides the hours (Bob's older copy holds hours only).
    assert_eq!(sum, MigrationSummary { checked: 3, migrated: 1, message_options: 1, working_hours: 1, conflicts: 1, failed: 0, calendar_checked: 3, calendar_options: 2 });
    assert_eq!(entry(&e, alice.id, "showweeknumbers").await, Some(json!({"type": "Boolean", "values": ["true"]})));
    assert_eq!(entry(&e, carol.id, "showweeknumbers").await, Some(json!({"type": "Boolean", "values": ["true"]})));
    assert_eq!(entry(&e, bob.id, "showweeknumbers").await, None);

    // Moved, typed as Exchange stores them; the dictionary's own value won.
    assert_eq!(entry(&e, alice.id, "signaturehtml").await, Some(json!({"type": "String", "values": ["<div>Alice</div>"]})));
    assert_eq!(entry(&e, alice.id, "autoaddsignature").await, Some(json!({"type": "Boolean", "values": ["true"]})));
    assert_eq!(entry(&e, alice.id, "previewmarkasread").await, Some(json!({"type": "Integer32", "values": ["0"]})));
    assert_eq!(entry(&e, alice.id, "composefontname").await, Some(json!({"type": "String", "values": ["Calibri"]})));
    assert_eq!(entry(&e, alice.id, "composefontsize").await, None);
    let w = st.working_hours(alice.id).await.unwrap();
    assert_eq!((w.days, w.start_minutes, w.end_minutes, w.time_zone.name.as_str(), w.time_zone.bias), (30, 450, 960, "W. Europe Standard Time", -60));
    assert_eq!(st.working_hours(bob.id).await.unwrap(), bobs);
    assert!(!st.has_working_hours_message(carol.id).await.unwrap());
    // The older copies are untouched; every mailbox is marked.
    assert_eq!(st.get_config(alice.id, crate::options_mail::MESSAGE_KEY).await.unwrap(), Some(old_msg));
    assert_eq!(st.get_config(alice.id, crate::options_mail::CALENDAR_KEY).await.unwrap(), Some(old_cal));
    for a in [&alice, &bob, &carol] {
        assert!(st.get_config(a.id, MARKER_KEY).await.unwrap().is_some());
        assert!(st.get_config(a.id, crate::options_migration::CALENDAR_MARKER_KEY).await.unwrap().is_some());
    }

    // OWA reads the new places.
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let o = service(&e, &cookies, &canary, "GetMailboxMessageConfiguration", &json!({})).await.json()["Options"].clone();
    assert_eq!((o["DefaultFontName"].clone(), o["AutoAddSignature"].clone(), o["SignatureHtml"].clone()), (json!("Calibri"), json!(true), json!("<div>Alice</div>")));
    let o = service(&e, &cookies, &canary, "GetMailboxCalendarConfiguration", &json!({})).await.json()["Options"].clone();
    assert_eq!((o["WorkDays"].clone(), o["WorkingHoursStartTime"].clone(), o["WorkingHoursTimeZone"]["TimeZoneId"].clone(), o["ShowWeekNumbers"].clone()), (json!(30), json!(450), json!("W. Europe Standard Time"), json!(true)));

    // Idempotent: a second start does nothing, also after the new copies were removed on purpose.
    ex_ews::set_mailbox_options(st, alice.id, &[("signaturehtml", "String", "")]).await.unwrap();
    let ns = "xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\" xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\"";
    let del = format!("<m:DeleteUserConfiguration {ns}><m:UserConfigurationName Name=\"WorkHours\"><t:DistinguishedFolderId Id=\"calendar\"/></m:UserConfigurationName></m:DeleteUserConfiguration>");
    let out = ex_ews::run_operation(e.state.clone(), alice.clone(), "Exchange2016", del.as_bytes()).await.unwrap();
    assert!(out.contains("NoError"), "{out}");
    assert_eq!(migrate_legacy_options(&e.state).await, MigrationSummary::default());
    assert_eq!(entry(&e, alice.id, "signaturehtml").await, Some(json!({"type": "String", "values": [""]})));
    assert!(!st.has_working_hours_message(alice.id).await.unwrap());
}

/// A mailbox whose move fails is logged and left unmarked (tried again at the next start); the others are moved.
#[tokio::test]
async fn one_failing_mailbox_does_not_stop_the_others() {
    let e = env().await;
    let st = &e.state.store;
    let (alice, bob) = (acct(&e, "alice@example.test").await, acct(&e, "bob@example.test").await);
    for a in [&alice, &bob] {
        st.set_config(a.id, crate::options_mail::CALENDAR_KEY, Some(&json!({"WorkDays": 4}))).await.unwrap();
        st.set_config(a.id, crate::options_mail::MESSAGE_KEY, Some(&json!({"AlwaysShowBcc": true}))).await.unwrap();
    }
    // Alice's Calendar loses its role: the WorkHours message cannot be written.
    let url = format!("sqlite://{}", e.dir.path().join("store.db").display());
    let pool = sqlx::SqlitePool::connect(&url).await.unwrap();
    sqlx::query("UPDATE folder SET role = NULL WHERE account_id = ? AND role = 'calendar'").bind(alice.id).execute(&pool).await.unwrap();
    pool.close().await;

    let sum = migrate_legacy_options(&e.state).await;
    assert_eq!((sum.failed, sum.migrated, sum.working_hours), (1, 1, 1), "{sum:?}");
    assert!(st.get_config(alice.id, MARKER_KEY).await.unwrap().is_none());
    assert!(st.get_config(bob.id, MARKER_KEY).await.unwrap().is_some());
    assert_eq!(st.working_hours(bob.id).await.unwrap().days, 4);
    // Alice is tried again at the next start (her message options went in already and are not written twice).
    let again = migrate_legacy_options(&e.state).await;
    assert_eq!((again.checked, again.failed, again.message_options), (1, 1, 0), "{again:?}");
}

/// No zone stored with the hours: the mailbox's time zone. A null member of the older copy writes no entry.
#[tokio::test]
async fn hours_without_a_zone_take_the_mailbox_zone_and_null_members_are_skipped() {
    let e = env().await;
    let st = &e.state.store;
    let alice = acct(&e, "alice@example.test").await;
    crate::regional::save(&e.state, &alice, "en-US", "Tokyo Standard Time", false).await.unwrap();
    st.set_config(alice.id, crate::options_mail::CALENDAR_KEY, Some(&json!({"WorkDays": 4}))).await.unwrap();
    st.set_config(alice.id, crate::options_mail::MESSAGE_KEY, Some(&json!({"AlwaysShowBcc": null, "AlwaysShowFrom": true}))).await.unwrap();
    let sum = migrate_legacy_options(&e.state).await;
    assert_eq!((sum.migrated, sum.working_hours, sum.message_options, sum.failed), (1, 1, 1, 0), "{sum:?}");
    let w = st.working_hours(alice.id).await.unwrap();
    assert_eq!((w.days, w.start_minutes, w.end_minutes, w.time_zone.name.as_str(), w.time_zone.bias), (4, 480, 1020, "Tokyo Standard Time", -540));
    assert_eq!(entry(&e, alice.id, "alwaysshowbcc").await, None);
    assert_eq!(entry(&e, alice.id, "alwaysshowfrom").await, Some(json!({"type": "Boolean", "values": ["true"]})));
}

/// The calendar options: typed entries, the reminder in the Calendar's `Calendar` configuration; an entry that is there wins
/// (a conflict is only logged), a second start copies nothing, also after the entries were removed on purpose; mailboxes the
/// first pass already marked still get this one.
#[tokio::test]
async fn calendar_options_are_moved_once_and_an_existing_entry_wins() {
    let e = env().await;
    let st = &e.state.store;
    let (alice, bob) = (acct(&e, "alice@example.test").await, acct(&e, "bob@example.test").await);
    let old = json!({"WeekStartDay": 1, "TimeIncrement": 15, "ShowWeekNumbers": true, "DefaultReminderTime": 10, "DefaultMeetingDuration": 90,
        "CalendarFeedsRootPageId": "r", "WeatherLocations": [], "LocalEventsLocation": null, "RemindersEnabled": "yes", "WorkDays": 4});
    st.set_config(alice.id, crate::options_mail::CALENDAR_KEY, Some(&old)).await.unwrap();
    st.set_config(bob.id, crate::options_mail::CALENDAR_KEY, Some(&json!({"DefaultReminderTime": 30}))).await.unwrap();
    // The first pass ran for Bob before (his marker is set): he still gets the calendar pass.
    st.set_config(bob.id, MARKER_KEY, Some(&json!({"version": 1}))).await.unwrap();
    // Alice already has a week start (another value) and a reminder time (the same).
    ex_ews::set_mailbox_options(st, alice.id, &[("weekstartday", "Integer32", "6")]).await.unwrap();
    ex_ews::set_folder_config_entries(st, alice.id, ex_store::FolderRole::Calendar, "Calendar", &[("piRemindDefault", "Integer32", "10")]).await.unwrap();

    let sum = migrate_legacy_options(&e.state).await;
    assert_eq!((sum.calendar_checked, sum.calendar_options, sum.conflicts, sum.failed), (3, 2, 1, 0), "{sum:?}");
    assert_eq!(entry(&e, alice.id, "weekstartday").await, Some(json!({"type": "Integer32", "values": ["6"]})));
    for (k, ty, v) in [("hourincrement", "Integer32", "15"), ("showweeknumbers", "Boolean", "true"), ("DefaultMeetingDuration", "Integer32", "90"), ("CalendarFeedsRootPageId", "String", "r")] {
        assert_eq!(entry(&e, alice.id, k).await, Some(json!({"type": ty, "values": [v]})), "{k}");
    }
    // Not copied: wrong type, arrays, nulls, working hours.
    for k in ["enablereminders", "WeatherLocations", "LocalEventsLocation", "WorkDays"] {
        assert_eq!(entry(&e, alice.id, k).await, None, "{k}");
    }
    let mine = crate::owa_calendar_options::calendar_options(&e.state, &alice).await;
    assert_eq!((mine["WeekStartDay"].clone(), mine["DefaultReminderTime"].clone()), (json!(6), json!(10)));
    assert_eq!(crate::owa_calendar_options::calendar_options(&e.state, &bob).await["DefaultReminderTime"], json!(30));
    // The older copies stay.
    assert_eq!(st.get_config(alice.id, crate::options_mail::CALENDAR_KEY).await.unwrap(), Some(old));

    // Idempotent, also after an entry was removed on purpose (set to another value here).
    ex_ews::set_mailbox_options(st, alice.id, &[("hourincrement", "Integer32", "30")]).await.unwrap();
    let again = migrate_legacy_options(&e.state).await;
    assert_eq!((again.calendar_checked, again.calendar_options), (0, 0), "{again:?}");
    assert_eq!(entry(&e, alice.id, "hourincrement").await, Some(json!({"type": "Integer32", "values": ["30"]})));
}
