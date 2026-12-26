//! `Get-MailboxAutoReplyConfiguration` and `Set-MailboxAutoReplyConfiguration`.
//!
//! Here that is `ex_pim::Oof` (config key `oof`);
//! the fields EWS does not know are kept in its `extra` map, which EWS writes back unchanged.

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::lookup::{self, Many, Miss, Scope};
use super::{Ctx, Error, Out};
use crate::snapshot::{Snapshot, Target};
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use ex_pim::{Audience, Oof, OofState};
use serde_json::{Value, json};

const MAX_MESSAGE: usize = 128_000;
const MAX_EVENTS_TO_DELETE: usize = 1000;

const MESSAGES: [(&str, &str); 2] = [
    ("DeclineMeetingMessage", "decline_meeting_message"),
    ("OOFEventSubject", "oof_event_subject"),
];
const FLAGS: [(&str, &str); 4] = [
    (
        "AutoDeclineFutureRequestsWhenOOF",
        "auto_decline_future_requests_when_oof",
    ),
    ("CreateOOFEvent", "create_oof_event"),
    (
        "DeclineAllEventsForScheduledOOF",
        "decline_all_events_for_scheduled_oof",
    ),
    (
        "DeclineEventsForScheduledOOF",
        "decline_events_for_scheduled_oof",
    ),
];

fn mailbox_of(ctx: &Ctx<'_>, snap: &Snapshot, ident: &str) -> Result<i64, Error> {
    match lookup::find_one(
        ctx,
        snap,
        ident,
        Scope::Mailbox,
        Miss::Object,
        Many::Entries,
    )? {
        Target::Account(id) => Ok(id),
        _ => Err(lookup::miss_error(ctx, ident, Miss::Object)),
    }
}

/// `DateTime.MinValue`, which a mailbox without a scheduled duration shows.
const MIN_VALUE: &str = "1/1/0001 12:00:00 AM";

fn show_time(t: Option<DateTime<Utc>>) -> Cell {
    // The shell's culture is en-US: `M/d/yyyy h:mm:ss tt`.
    Cell::text(t.map_or_else(
        || MIN_VALUE.to_owned(),
        |t| t.format("%-m/%-d/%Y %-I:%M:%S %p").to_string(),
    ))
}

/// Parses a `System.DateTime` argument. The server has no time zone of its own, so local time is UTC.
fn parse_time(param: &str, v: &str) -> Result<DateTime<Utc>, Error> {
    let t = v.trim();
    if let Ok(d) = DateTime::parse_from_rfc3339(t) {
        return Ok(d.with_timezone(&Utc));
    }
    for f in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M",
        "%m/%d/%Y %H:%M:%S",
        "%m/%d/%Y %H:%M",
        "%m/%d/%Y %I:%M:%S %p",
        "%m/%d/%Y %I:%M %p",
    ] {
        if let Ok(n) = NaiveDateTime::parse_from_str(t, f) {
            return Ok(n.and_utc());
        }
    }
    for f in ["%Y-%m-%d", "%m/%d/%Y"] {
        if let Ok(d) = NaiveDate::parse_from_str(t, f) {
            return Ok(d.and_time(NaiveTime::MIN).and_utc());
        }
    }
    Err(Error::new(format!(
        "Cannot process argument transformation on parameter '{param}'. Cannot convert value \"{v}\" to type \"System.DateTime\". Error: \"{}\"",
        super::args::date_reason(v)
    )))
}

fn extra_str(o: &Oof, key: &str) -> String {
    o.extra
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}
fn extra_bool(o: &Oof, key: &str) -> bool {
    o.extra.get(key).and_then(Value::as_bool).unwrap_or(false)
}
fn events(o: &Oof) -> Vec<String> {
    o.extra
        .get("events_to_delete_ids")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn too_long(param: &str, len: usize) -> Error {
    Error::new(format!(
        "The value of property '{param}' is too long. The maximum length is {MAX_MESSAGE} characters, the supplied value is {len} characters long."
    ))
}

pub(crate) async fn get_mailbox_auto_reply_configuration(
    ctx: &mut Ctx<'_>,
    b: Bound,
) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = mailbox_of(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    let o = Oof::load(ctx.store, id).await?;
    let name = snap
        .account(id)
        .map(|a| a.name().to_owned())
        .unwrap_or_default();
    let identity = ctx.env.identity(&name);
    let obj = Obj::new()
        .with(
            "AutoDeclineFutureRequestsWhenOOF",
            Cell::Bool(extra_bool(&o, "auto_decline_future_requests_when_oof")),
        )
        .with("AutoReplyState", Cell::text(o.state.ews_name()))
        .with(
            "CreateOOFEvent",
            Cell::Bool(extra_bool(&o, "create_oof_event")),
        )
        .with(
            "DeclineAllEventsForScheduledOOF",
            Cell::Bool(extra_bool(&o, "decline_all_events_for_scheduled_oof")),
        )
        .with(
            "DeclineEventsForScheduledOOF",
            Cell::Bool(extra_bool(&o, "decline_events_for_scheduled_oof")),
        )
        .with("EventsToDeleteIDs", Cell::multi(events(&o)))
        .with("EndTime", show_time(o.end))
        .with(
            "ExternalAudience",
            Cell::text(o.external_audience.ews_name()),
        )
        .with("ExternalMessage", Cell::text(o.external_reply.clone()))
        .with("InternalMessage", Cell::text(o.internal_reply.clone()))
        .with(
            "DeclineMeetingMessage",
            Cell::text(extra_str(&o, "decline_meeting_message")),
        )
        .with(
            "OOFEventSubject",
            Cell::text(extra_str(&o, "oof_event_subject")),
        )
        .with("StartTime", show_time(o.start))
        .with("MailboxOwnerId", Cell::text(&identity))
        .with("Identity", Cell::text(&identity))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"));
    Ok(Out::list(vec![obj]))
}

pub(crate) async fn set_mailbox_auto_reply_configuration(
    ctx: &mut Ctx<'_>,
    b: Bound,
) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = mailbox_of(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    let mut o = Oof::load(ctx.store, id).await?;
    // The values the data provider applies (InternalSave); the ones not given stay as stored.
    if let Some(s) = b.str("AutoReplyState") {
        o.state = OofState::from_ews(s).unwrap_or_default();
    }
    if let Some(s) = b.str("ExternalAudience") {
        o.external_audience = Audience::from_ews(s).unwrap_or_default();
    }
    if b.has("StartTime") {
        o.start = b
            .str("StartTime")
            .map(|v| parse_time("StartTime", v))
            .transpose()?;
    }
    if b.has("EndTime") {
        o.end = b
            .str("EndTime")
            .map(|v| parse_time("EndTime", v))
            .transpose()?;
    }
    for param in ["InternalMessage", "ExternalMessage"] {
        if b.has(param) {
            let text = b.str(param).unwrap_or_default().to_owned();
            if text.chars().count() > MAX_MESSAGE {
                return Err(too_long(param, text.chars().count()));
            }
            if param == "InternalMessage" {
                o.internal_reply = text;
            } else {
                o.external_reply = text;
            }
        }
    }
    for (param, key) in MESSAGES {
        if b.has(param) {
            let text = b.str(param).unwrap_or_default();
            if text.chars().count() > MAX_MESSAGE {
                return Err(too_long(param, text.chars().count()));
            }
            o.extra.insert(key.to_owned(), json!(text));
        }
    }
    for (param, key) in FLAGS {
        if let Some(v) = b.bool(param) {
            o.extra.insert(key.to_owned(), json!(v));
        }
    }
    if b.has("EventsToDeleteIDs") {
        o.extra.insert(
            "events_to_delete_ids".to_owned(),
            json!(b.list("EventsToDeleteIDs")),
        );
    }
    if o.state == OofState::Scheduled {
        let (start, end) = (
            o.start.unwrap_or(DateTime::<Utc>::MIN_UTC),
            o.end.unwrap_or(DateTime::<Utc>::MIN_UTC),
        );
        if start >= end {
            return Err(Error::new(
                "The end time that you entered occurs before the start time. The start time must occur before the end time.",
            )
            .with_param("EndTime"));
        }
        if end <= Utc::now() {
            return Err(Error::new(
                "The end time that you entered occurs before the current time.",
            )
            .with_param("EndTime"));
        }
        if events(&o).len() >= MAX_EVENTS_TO_DELETE {
            return Err(Error::new(format!(
                "The number of events to decline is more than {MAX_EVENTS_TO_DELETE}, please decline fewer events."
            ))
            .with_param("EventsToDeleteIDs"));
        }
    } else {
        if extra_bool(&o, "create_oof_event") {
            return Err(Error::new(
                "Before you can create a new event for your time away, you need to schedule an automatic reply message.",
            ));
        }
        if extra_bool(&o, "decline_events_for_scheduled_oof") {
            return Err(Error::new(
                "Before you can automatically decline existing events during your time away, you need to schedule an automatic reply message.",
            ));
        }
    }
    o.save(ctx.store, id).await?;
    Ok(Out::none())
}
