//! Shared PIM data model: the typed form of calendar items, contacts, tasks and notes (and the
//! out-of-office setting) that every protocol crate reads and writes.
//!
//! Items are stored in `item.props` as the JSON form of these structs (`to_props` / `from_props`).
//! `from_props` is tolerant: missing fields take defaults, fields of the wrong type are dropped, and
//! unknown fields end up in the struct's `extra` map and are written back unchanged, so a protocol that
//! knows fewer fields than another never loses data.

mod calendar;
mod common;
mod contact;
mod note;
mod oof;
pub mod oof_history;
mod task;

pub use calendar::{Attendee, AttendeeDetail, AttendeeKind, BusyStatus, CalendarException, CalendarItem, Person, PimAttachment, Recurrence, RecurrencePattern, RecurrenceRange, ResponseStatus, ZoneRule, ZoneRules, ZoneTransition};
pub use common::{Body, BodyKind, Importance, Sensitivity, Weekday, ALL_DAYS, WEEKDAYS, WEEKEND_DAYS};
pub use contact::{Contact, PostalAddress};
pub use note::Note;
pub use oof::{reply_is_empty, Audience, Oof, OofRules, OofState, RuleKind};
pub use oof::{KEY as OOF_KEY, RULES_KEY as OOF_RULES_KEY, SETTINGS_CLASS as OOF_SETTINGS_CLASS};
pub use oof_history::OofHistory;
pub use task::Task;

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

/// Deserializes `v` into `T`, dropping top-level fields that do not fit instead of failing.
pub(crate) fn tolerant<T: DeserializeOwned + Default>(v: &Value) -> T {
    let Some(obj) = v.as_object() else { return T::default() };
    if let Ok(t) = serde_json::from_value(v.clone()) {
        return t;
    }
    let mut good = Map::new();
    for (k, val) in obj {
        let mut trial = good.clone();
        trial.insert(k.clone(), val.clone());
        if serde_json::from_value::<T>(Value::Object(trial)).is_ok() {
            good.insert(k.clone(), val.clone());
        }
    }
    serde_json::from_value(Value::Object(good)).unwrap_or_default()
}

macro_rules! props_methods {
    ($t:ty) => {
        impl $t {
            /// The JSON stored in `item.props`.
            pub fn to_props(&self) -> serde_json::Value {
                serde_json::to_value(self).unwrap_or_else(|_| serde_json::json!({}))
            }
            /// Reads `item.props`; tolerant of missing, malformed and unknown fields.
            pub fn from_props(v: &serde_json::Value) -> Self {
                crate::tolerant(v)
            }
        }
    };
}
pub(crate) use props_methods;

/// Item class (`IPM.*`) used for each kind of item.
pub const CLASS_CONTACT: &str = "IPM.Contact";
pub const CLASS_APPOINTMENT: &str = "IPM.Appointment";
pub const CLASS_TASK: &str = "IPM.Task";
pub const CLASS_NOTE: &str = "IPM.StickyNote";

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use serde_json::json;

    #[test]
    fn calendar_round_trip_and_extra() {
        let mut c = CalendarItem {
            uid: "U1".into(),
            subject: "Lunch".into(),
            start: Some(Utc.with_ymd_and_hms(2026, 12, 4, 12, 0, 0).unwrap()),
            end: Some(Utc.with_ymd_and_hms(2026, 12, 4, 13, 0, 0).unwrap()),
            location: "Cafe".into(),
            body: Some(Body::html("<b>hi</b>")),
            organizer: Some(Person { name: "Al".into(), email: "al@x.test".into() }),
            attendees: vec![Attendee { name: "Bo".into(), email: "bo@x.test".into(), kind: AttendeeKind::Optional, response: ResponseStatus::Accepted }],
            reminder_minutes: Some(15),
            recurrence: Some(Recurrence {
                pattern: RecurrencePattern::Weekly { days: vec![Weekday::Monday, Weekday::Friday] },
                interval: 2,
                range: RecurrenceRange::Count { occurrences: 10 },
                first_day_of_week: Some(Weekday::Monday),
            }),
            timezone: Some("W. Europe Standard Time".into()),
            categories: vec!["Work".into()],
            ..Default::default()
        };
        c.extra.insert("eas_time_zone".into(), json!("AAAA"));
        let p = c.to_props();
        assert_eq!(p["start"], "2026-12-04T12:00:00Z");
        assert_eq!(p["eas_time_zone"], "AAAA");
        assert_eq!(CalendarItem::from_props(&p), c);
    }

    #[test]
    fn exceptions_deleted_occurrences_and_attachments_round_trip() {
        let day = |d| Utc.with_ymd_and_hms(2026, 12, d, 9, 0, 0).unwrap();
        let c = CalendarItem {
            uid: "U2".into(),
            subject: "Standup".into(),
            start: Some(day(1)),
            end: Some(day(1) + chrono::Duration::minutes(30)),
            recurrence: Some(Recurrence { pattern: RecurrencePattern::Daily, interval: 1, range: RecurrenceRange::Count { occurrences: 10 }, first_day_of_week: None }),
            exceptions: vec![CalendarException {
                original_start: Some(day(3)),
                start: Some(day(3) + chrono::Duration::hours(2)),
                end: Some(day(3) + chrono::Duration::hours(3)),
                subject: "Standup (moved)".into(),
                reminder_minutes: Some(10),
                attachments: vec![PimAttachment { name: "moved.txt".into(), content_type: "text/plain".into(), size: 2, data: "aGk=".into(), ..Default::default() }],
                ..Default::default()
            }],
            deleted_occurrences: vec![day(4)],
            global_object_id: Some("AAAA".into()),
            attachments: vec![PimAttachment { name: "a.txt".into(), content_type: "text/plain".into(), size: 2, data: "aGk=".into(), ..Default::default() }],
            ..Default::default()
        };
        let p = c.to_props();
        assert_eq!(p["exceptions"][0]["original_start"], "2026-12-03T09:00:00Z");
        assert_eq!(p["exceptions"][0]["attachments"][0]["name"], "moved.txt");
        assert_eq!(p["deleted_occurrences"][0], "2026-12-04T09:00:00Z");
        assert_eq!(CalendarItem::from_props(&p), c);
        // The occurrence shows its own attachment instead of the series' when it has one.
        let occ = c.exceptions[0].applied_to(&c);
        assert_eq!(occ.attachments.len(), 1);
        assert_eq!(occ.attachments[0].name, "moved.txt");
        // An occurrence without its own attachments shows the series'.
        let plain = CalendarException { original_start: Some(day(3)), ..Default::default() };
        assert_eq!(plain.applied_to(&c).attachments, c.attachments);
        // An edit that leaves the attachments alone does not repeat them.
        let same = CalendarItem { attachments: c.attachments.clone(), ..occ.clone() };
        assert!(c.exception_of(&same, day(3)).attachments.is_empty());
        assert_eq!(c.exception_of(&occ, day(3)).attachments[0].name, "moved.txt");
        // Items written before these fields existed read back with empty lists, and plain items do not grow.
        let old = CalendarItem::from_props(&json!({"subject": "old"}));
        assert!(old.exceptions.is_empty() && old.deleted_occurrences.is_empty() && old.attachments.is_empty());
        assert!(old.global_object_id.is_none());
        let p = old.to_props();
        assert!(p.get("exceptions").is_none() && p.get("attachments").is_none() && p.get("deleted_occurrences").is_none());
    }

    #[test]
    fn time_zone_fields_round_trip_and_old_items_load() {
        let c = CalendarItem {
            subject: "Zoned".into(),
            timezone: Some("Europe/Berlin".into()),
            end_timezone: Some("Europe/London".into()),
            time_zone_rules: Some(ZoneRules {
                name: "Custom".into(),
                rules: vec![ZoneRule {
                    bias: -60,
                    daylight_bias: -60,
                    standard_start: Some(ZoneTransition { month: 10, week: 5, weekday: Weekday::Sunday, hour: 3, minute: 0, second: 0, year: None, day: None }),
                    daylight_start: Some(ZoneTransition { month: 3, week: 5, weekday: Weekday::Sunday, hour: 2, minute: 0, second: 0, year: None, day: None }),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            attendee_details: vec![AttendeeDetail { email: "room@x.test".into(), cutype: Some("ROOM".into()), rsvp: Some(true), ..Default::default() }],
            ..Default::default()
        };
        let p = c.to_props();
        assert_eq!(p["end_timezone"], "Europe/London");
        assert_eq!(p["attendee_details"][0]["cutype"], "ROOM");
        assert_eq!(CalendarItem::from_props(&p), c);
        // Items stored before these fields existed still load, and do not grow the new keys.
        let old = CalendarItem::from_props(&json!({"subject": "old", "timezone": "W. Europe Standard Time", "attendees": [{"email": "a@x.test"}]}));
        assert!(old.end_timezone.is_none() && old.time_zone_rules.is_none() && old.attendee_details.is_empty());
        let p = old.to_props();
        assert!(p.get("end_timezone").is_none() && p.get("time_zone_rules").is_none() && p.get("attendee_details").is_none());
    }

    #[test]
    fn from_props_is_tolerant() {
        let p = json!({"subject": "x", "all_day": "maybe", "start": "not a date", "attendees": 5, "future_field": {"a": 1}, "reminder_minutes": 5});
        let c = CalendarItem::from_props(&p);
        assert_eq!(c.subject, "x");
        assert!(!c.all_day);
        assert!(c.start.is_none());
        assert_eq!(c.reminder_minutes, Some(5));
        assert_eq!(c.extra["future_field"], json!({"a": 1}));
        assert_eq!(CalendarItem::from_props(&json!(null)), CalendarItem::default());
        assert_eq!(CalendarItem::from_props(&json!([1, 2])), CalendarItem::default());
        // Round trip keeps unknown fields.
        assert_eq!(c.to_props()["future_field"], json!({"a": 1}));
    }

    #[test]
    fn contact_task_note_round_trip() {
        let mut ct = Contact { given_name: "Ann".into(), surname: "Lee".into(), ..Default::default() };
        ct.emails.insert("EmailAddress1".into(), "ann@x.test".into());
        ct.phones.insert("MobilePhone".into(), "+1 555".into());
        ct.addresses.insert("Home".into(), PostalAddress { city: "Oslo".into(), ..Default::default() });
        ct.extra.insert("yomi_first_name".into(), json!("A"));
        assert_eq!(Contact::from_props(&ct.to_props()), ct);
        assert_eq!(ct.display(), "Ann Lee");
        assert_eq!(ct.email_addresses(), vec!["ann@x.test"]);
        let t = Task { subject: "t".into(), importance: Importance::High, complete: true, ..Default::default() };
        assert_eq!(Task::from_props(&t.to_props()), t);
        let n = Note { subject: "n".into(), body: Some(Body::text("b")), ..Default::default() };
        assert_eq!(Note::from_props(&n.to_props()), n);
    }

    #[test]
    fn enums_convert() {
        assert_eq!(Weekday::mask(&[Weekday::Sunday, Weekday::Saturday]), 65);
        assert_eq!(Weekday::from_mask(62), WEEKDAYS.to_vec());
        assert_eq!(BusyStatus::from_eas(BusyStatus::OutOfOffice.eas()), BusyStatus::OutOfOffice);
        assert_eq!(BusyStatus::from_ews("OOF"), Some(BusyStatus::OutOfOffice));
        assert_eq!(ResponseStatus::from_ews("NoResponseReceived").eas(), 5);
        assert_eq!(Sensitivity::from_ews("Private"), Some(Sensitivity::Private));
        assert_eq!(Body::html("<p>a &amp; b</p><style>x{}</style>c").as_plain(), "a & b\nc");
    }

    #[tokio::test]
    async fn oof_state_periods_and_storage() {
        let now = Utc::now();
        let mut o = Oof { state: OofState::Scheduled, start: Some(now - chrono::Duration::hours(1)), end: Some(now + chrono::Duration::hours(1)), ..Default::default() };
        assert!(o.is_active(now));
        assert!(!o.is_active(now + chrono::Duration::hours(2)));
        o.state = OofState::Disabled;
        assert!(!o.is_active(now));
        o.internal_reply = "in".into();
        o.external_reply = "out".into();
        o.external_audience = Audience::Known;
        assert_eq!(o.reply_text(true, false), Some("in"));
        assert_eq!(o.reply_text(false, false), None);
        assert_eq!(o.reply_text(false, true), Some("out"));
        o.external_audience = Audience::None;
        assert_eq!(o.reply_text(false, true), None);

        let dir = tempfile::tempdir().unwrap();
        let store = ex_store::Store::open(dir.path()).await.unwrap();
        let acct = store.create_account("a@x.test", "A", None).await.unwrap();
        let mut o = Oof { state: OofState::Enabled, internal_reply: "away".into(), ..Default::default() };
        o.save(&store, acct.id).await.unwrap();
        let back = Oof::load(&store, acct.id).await.unwrap();
        assert_eq!(back.internal_reply, "away");
        assert!(back.activated_at.is_some());
        // Saving creates the internal rule; the history lives in the "Freebusy Data" folder.
        let rules = OofRules::load(&store, acct.id).await.unwrap();
        let id = rules.rule_id(RuleKind::Internal).unwrap();
        assert_eq!(id.len(), 22);
        assert!(rules.rule_id(RuleKind::AllExternal).is_none());
        let (mut h, folder) = OofHistory::load(&store, acct.id).await.unwrap();
        assert!(h.append(b"bob@y.test", &id));
        h.save(&store, acct.id, folder).await.unwrap();
        // Editing the text clears that rule's history; the rule keeps its id.
        let mut again = back.clone();
        again.internal_reply = "still away".into();
        again.save(&store, acct.id).await.unwrap();
        assert_eq!(OofRules::load(&store, acct.id).await.unwrap().rule_id(RuleKind::Internal), Some(id.clone()));
        let (mut h, folder) = OofHistory::load(&store, acct.id).await.unwrap();
        assert!(h.should_send(b"bob@y.test", &id));
        assert!(h.append(b"bob@y.test", &id));
        h.save(&store, acct.id, folder).await.unwrap();
        // Turning OOF off clears everything and drops the rules.
        let mut off = again.clone();
        off.state = OofState::Disabled;
        off.save(&store, acct.id).await.unwrap();
        assert!(OofRules::load(&store, acct.id).await.unwrap().rule_id(RuleKind::Internal).is_none());
        assert_eq!(OofHistory::load(&store, acct.id).await.unwrap().0.entry_count(), 0);
    }
}
