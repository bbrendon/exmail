//! Calendar and contact items: EWS elements <-> the shared model of `ex-pim`.
//!
//! The store keeps the JSON of the typed model (`ex_pim::CalendarItem`, `Contact`, `Task`, `Note`). EWS code
//! works on a *view* of it keyed by EWS element names (`Start`, `Location`, `GivenName`, ...): [`view`] builds
//! it from an item, `apply_element` / `delete_field` edit it, and [`merge_view`] folds it back into the typed
//! props (fields EWS does not know, such as ActiveSync-only ones, are preserved). Create, update (by FieldURI
//! local name), rendering and availability all share one table per item type.

use crate::xml::{NS_T, Node, Out};
use chrono::{DateTime, NaiveDateTime, Utc};
use ex_pim::{Attendee, AttendeeKind, Body, BodyKind, BusyStatus, CalendarItem, Contact, Importance, Note, Person, PostalAddress, Recurrence, RecurrencePattern, RecurrenceRange, ResponseStatus, Sensitivity, Task, Weekday};
use ex_store::Item;
use serde_json::{Map, Value, json};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum K {
    Str,
    Bool,
    Int,
    Dt,
    Person,
    Attendees,
    Recurrence,
    Dict,
    Tz,
    /// `EnhancedLocation`: exmail keeps the display name only (`Location`); see `write_prop`.
    EnhLoc,
}

pub const CAL: &[(&str, K)] = &[
    ("UID", K::Str),
    ("DateTimeStamp", K::Dt),
    ("Start", K::Dt),
    ("End", K::Dt),
    ("OriginalStart", K::Dt),
    ("IsAllDayEvent", K::Bool),
    ("LegacyFreeBusyStatus", K::Str),
    ("Location", K::Str),
    ("EnhancedLocation", K::EnhLoc),
    ("IsMeeting", K::Bool),
    ("IsCancelled", K::Bool),
    ("IsRecurring", K::Bool),
    ("MeetingRequestWasSent", K::Bool),
    ("IsResponseRequested", K::Bool),
    ("CalendarItemType", K::Str),
    ("MyResponseType", K::Str),
    ("Organizer", K::Person),
    ("RequiredAttendees", K::Attendees),
    ("OptionalAttendees", K::Attendees),
    ("Resources", K::Attendees),
    ("ConflictingMeetingCount", K::Int),
    ("AdjacentMeetingCount", K::Int),
    ("Duration", K::Str),
    ("TimeZone", K::Str),
    ("AppointmentSequenceNumber", K::Int),
    ("AppointmentState", K::Int),
    ("Recurrence", K::Recurrence),
    ("StartTimeZone", K::Tz),
    ("EndTimeZone", K::Tz),
    ("AllowNewTimeProposal", K::Bool),
    ("IsOnlineMeeting", K::Bool),
    ("StartWallClock", K::Str),
    ("EndWallClock", K::Str),
    ("StartTimeZoneId", K::Str),
    ("EndTimeZoneId", K::Str),
    ("IntendedFreeBusyStatus", K::Str),
    ("IsOrganizer", K::Bool),
];

/// `t:Task` elements in schema order. Only what the task model stores is served.
pub const TASK: &[(&str, K)] = &[
    ("ActualWork", K::Int),
    ("ChangeCount", K::Int),
    ("CompleteDate", K::Dt),
    ("DueDate", K::Dt),
    ("IsComplete", K::Bool),
    ("IsRecurring", K::Bool),
    ("PercentComplete", K::Int),
    ("Recurrence", K::Recurrence),
    ("StartDate", K::Dt),
    ("Status", K::Str),
    ("StatusDescription", K::Str),
    ("TotalWork", K::Int),
    ("DoItTime", K::Dt),
];

pub const CONTACT: &[(&str, K)] = &[
    ("FileAs", K::Str),
    ("FileAsMapping", K::Str),
    ("DisplayName", K::Str),
    ("GivenName", K::Str),
    ("Initials", K::Str),
    ("MiddleName", K::Str),
    ("Nickname", K::Str),
    ("CompanyName", K::Str),
    ("EmailAddresses", K::Dict),
    ("PhysicalAddresses", K::Dict),
    ("PhoneNumbers", K::Dict),
    ("AssistantName", K::Str),
    ("Birthday", K::Dt),
    ("BusinessHomePage", K::Str),
    ("Department", K::Str),
    ("ImAddresses", K::Dict),
    ("JobTitle", K::Str),
    ("Manager", K::Str),
    ("OfficeLocation", K::Str),
    ("Profession", K::Str),
    ("SpouseName", K::Str),
    ("Surname", K::Str),
    ("Generation", K::Str),
    ("WeddingAnniversary", K::Dt),
];

/// Elements shared by every item type that live in props (`Body`, `Sensitivity`, `Importance`, reminders).
pub const COMMON: &[(&str, K)] = &[
    ("Sensitivity", K::Str),
    ("Importance", K::Str),
    ("ReminderIsSet", K::Bool),
    ("ReminderMinutesBeforeStart", K::Int),
    ("ReminderDueBy", K::Dt),
];

pub fn parse_dt(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(d.with_timezone(&Utc));
    }
    if let Ok(n) = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f") {
        return Some(n.and_utc());
    }
    // An xs:date (the StartDate / EndDate of a recurrence range), with or without a zone suffix.
    let day = s.trim_end_matches('Z');
    let day = day.get(..10).filter(|_| day.len() == 10 || day.as_bytes().get(10).is_some_and(|b| *b == b'+' || *b == b'-')).unwrap_or(day);
    chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").ok().and_then(|d| d.and_hms_opt(0, 0, 0)).map(|n| n.and_utc())
}

pub fn fmt_dt(d: DateTime<Utc>) -> String {
    d.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub fn dt_prop(props: &Value, key: &str) -> Option<DateTime<Utc>> {
    props.get(key).and_then(Value::as_str).and_then(parse_dt)
}

fn mailbox_json(n: &Node) -> Value {
    let mb = n.t("Mailbox").unwrap_or(n);
    json!({"name": mb.t_text("Name").unwrap_or_default(), "email": mb.t_text("EmailAddress").unwrap_or_default()})
}

fn dict_json(n: &Node) -> Value {
    let mut m = Map::new();
    for e in n.all(NS_T, "Entry") {
        let Some(k) = e.attr("Key") else { continue };
        if e.children.is_empty() {
            m.insert(k.to_owned(), json!(e.trimmed()));
        } else {
            let mut o = Map::new();
            for c in &e.children {
                o.insert(c.name.clone(), json!(c.trimmed()));
            }
            m.insert(k.to_owned(), Value::Object(o));
        }
    }
    Value::Object(m)
}

/// Converts one element to its JSON value for the given kind.
pub fn value_of(kind: K, n: &Node) -> Option<Value> {
    Some(match kind {
        K::Str => json!(n.trimmed()),
        K::Bool => json!(crate::xml::parse_bool(n.trimmed())?),
        K::Int => json!(n.trimmed().parse::<i64>().ok()?),
        K::Dt => json!(fmt_dt(parse_dt(n.trimmed())?)),
        K::Person => mailbox_json(n),
        K::Attendees => Value::Array(
            n.all(NS_T, "Attendee")
                .map(|a| {
                    let mut v = mailbox_json(a);
                    v["response"] = json!(a.t_text("ResponseType").unwrap_or("Unknown"));
                    v
                })
                .collect(),
        ),
        K::Recurrence => serde_json::to_value(recurrence_of(n)?).ok()?,
        K::Dict => dict_json(n),
        K::Tz => json!(crate::tzdef::parse_definition(n)?.0),
        K::EnhLoc => json!(n.t_text("DisplayName").unwrap_or_default()),
    })
}

/// The date-time members whose value without an offset is a wall-clock time of a zone.
const WALL_CLOCK: &[&str] = &["Start", "End", "ReminderDueBy", "StartDate", "DueDate", "CompleteDate"];

/// Applies every child element of `el` found in `tables` to `props`. `request` is `CallContext.RequestTimeZone`
/// (the request's `TimeZoneContext`).
pub fn apply_element(tables: &[&[(&str, K)]], el: &Node, props: &mut Value, request: &ex_cal::Zone) {
    if !props.is_object() {
        *props = json!({});
    }
    // Date-times without an offset belong to the item's own time zone when it names one, else to the request's.
    let mut naive: Vec<&str> = Vec::new();
    for c in &el.children {
        if c.ns != NS_T {
            continue;
        }
        if WALL_CLOCK.contains(&c.name.as_str()) && DateTime::parse_from_rfc3339(c.trimmed()).is_err() {
            naive.push(c.name.as_str());
        }
        // An enhanced location without a source (exmail stores no other kind) is
        // the `Location` string of the item.
        if c.name == "EnhancedLocation" && tables.iter().any(|t| t.iter().any(|(n, k)| *n == "EnhancedLocation" && *k == K::EnhLoc)) {
            props["Location"] = json!(c.t_text("DisplayName").unwrap_or_default());
            continue;
        }
        if c.name == "Body" {
            props["Body"] = json!(c.trimmed());
            props["BodyType"] = json!(c.attr("BodyType").unwrap_or("Text"));
            continue;
        }
        for t in tables {
            if let Some((_, k)) = t.iter().find(|(n, _)| *n == c.name)
                && let Some(v) = value_of(*k, c)
            {
                props[c.name.as_str()] = v;
                if *k == K::Recurrence {
                    props["RecurrenceRegenerates"] = json!(c.children.iter().any(|g| g.name.ends_with("Regeneration")));
                }
                // A zone definition no database knows keeps its rules.
                if *k == K::Tz {
                    match crate::tzdef::parse_definition(c).and_then(|(_, r)| r) {
                        Some(r) => props[format!("{}Rules", c.name)] = serde_json::to_value(r).unwrap_or_default(),
                        None => delete_field(props, &format!("{}Rules", c.name)),
                    }
                }
            }
        }
    }
    localize(props, &naive, request);
    date_only(el, props, request);
}

/// A birthday or anniversary is a date, kept at 11:59 UTC: the date the given time has in its own zone, which without an
/// offset is the request's (lab).
fn date_only(el: &Node, props: &mut Value, request: &ex_cal::Zone) {
    for c in el.children.iter().filter(|c| c.ns == NS_T && matches!(c.name.as_str(), "Birthday" | "WeddingAnniversary")) {
        let text = c.trimmed();
        let Some(t) = parse_dt(text) else { continue };
        let local = if DateTime::parse_from_rfc3339(text).is_ok() { request.to_local(t) } else { t.naive_utc() };
        if let Some(noon) = local.date().and_hms_opt(11, 59, 0) {
            props[c.name.as_str()] = json!(fmt_dt(noon.and_utc()));
        }
    }
}

/// A new calendar item that names no zone takes the request's, whether its times came with an offset or without (lab): a
/// series then keeps its local time when the offset changes.
pub fn name_request_zone(el: &Node, props: &mut Value, request: &ex_cal::Zone) {
    let timed = el.children.iter().any(|c| c.ns == NS_T && matches!(c.name.as_str(), "Start" | "End"));
    if !timed || request.is_utc() || props.get("StartTimeZone").is_some() {
        return;
    }
    let id = request.windows_name().unwrap_or_else(|| request.name());
    if props.get("EndTimeZone").is_none() {
        props["EndTimeZone"] = json!(id);
    }
    props["StartTimeZone"] = json!(id);
    if let Some(r) = request.rules() {
        props["StartTimeZoneRules"] = serde_json::to_value(r).unwrap_or_default();
    }
}

/// A date-time without an offset is a wall-clock time: of the item's `StartTimeZone` (`EndTimeZone` for `End`) for a
/// calendar item's start and end, else of the request's zone (lab: a series created with `W. Europe Standard Time` and 09:00
/// starts at 08:00Z; an update in another context is still read in the item's zone; a task's `T00:00:00` is midnight of the
/// request's zone).
fn localize(props: &mut Value, naive: &[&str], request: &ex_cal::Zone) {
    for &name in WALL_CLOCK {
        if !naive.contains(&name) {
            continue;
        }
        let own = match name {
            "Start" => Some("StartTimeZone"),
            "End" => Some("EndTimeZone"),
            _ => None,
        };
        let item_zone = own.and_then(|tz| {
            let zone_id = props.get(tz).or_else(|| props.get("StartTimeZone")).and_then(Value::as_str);
            let rules = props.get(format!("{tz}Rules")).or_else(|| props.get("StartTimeZoneRules")).and_then(|r| serde_json::from_value::<ex_pim::ZoneRules>(r.clone()).ok());
            zone_id.and_then(ex_cal::Zone::resolve).or_else(|| rules.filter(|r| !r.rules.is_empty()).map(|r| ex_cal::Zone::from_rules_matched(&r)))
        });
        let Some(t) = props.get(name).and_then(Value::as_str).and_then(parse_dt) else { continue };
        if matches!(name, "StartDate" | "DueDate") {
            props[format!("Local{name}")] = json!(fmt_dt(t));
        }
        props[name] = json!(fmt_dt(item_zone.as_ref().unwrap_or(request).local_to_utc(t.naive_utc())));
    }
}

pub fn delete_field(props: &mut Value, name: &str) {
    if let Some(o) = props.as_object_mut() {
        o.remove(name);
        if name == "Body" {
            o.remove("BodyType");
        }
        if name == "Recurrence" {
            o.remove("RecurrenceRegenerates");
        }
    }
}

fn write_mailbox(o: &mut Out, v: &Value) {
    o.start("t:Mailbox", &[]);
    o.el("t:Name", v["name"].as_str().unwrap_or_default());
    o.el("t:EmailAddress", v["email"].as_str().unwrap_or_default());
    o.el("t:RoutingType", v["routing"].as_str().unwrap_or("SMTP"));
    if let Some(t) = v["type"].as_str() {
        o.el("t:MailboxType", t);
    }
    o.end("t:Mailbox");
}

/// Writes the element for `name` from props; returns false when there is nothing to write. A date-time is written in the
/// request's time zone (`tz`).
pub fn write_prop(o: &mut Out, name: &str, kind: K, v: &Value, tz: &crate::RequestZone) -> bool {
    let tn = format!("t:{name}");
    match kind {
        K::Str => match v.as_str() {
            Some(s) => o.el(&tn, s),
            None => return false,
        },
        K::Dt => match v.as_str() {
            Some(s) if name == "DateTimeStamp" => o.el(&tn, s),
            Some(s) => o.el(&tn, &tz.xsd_text(s)),
            None => return false,
        },
        K::Bool => match v.as_bool() {
            Some(b) => o.bool_el(&tn, b),
            None => return false,
        },
        K::Int => match v.as_i64() {
            Some(i) => o.el(&tn, &i.to_string()),
            None => return false,
        },
        K::Person => {
            o.start(&tn, &[]);
            write_mailbox(o, v);
            o.end(&tn);
        }
        K::Attendees => {
            let Some(a) = v.as_array().filter(|a| !a.is_empty()) else { return false };
            o.start(&tn, &[]);
            for p in a {
                o.start("t:Attendee", &[]);
                write_mailbox(o, p);
                o.el("t:ResponseType", p["response"].as_str().unwrap_or("Unknown"));
                for (k, el) in [("last_response", "t:LastResponseTime"), ("proposed_start", "t:ProposedStart"), ("proposed_end", "t:ProposedEnd")] {
                    if let Some(t) = p[k].as_str() {
                        o.el(el, t);
                    }
                }
                o.end("t:Attendee");
            }
            o.end(&tn);
        }
        K::Recurrence => return false, // needs the item's start date: see `write_table`
        // DisplayName and an empty PostalAddress (lab: `Type` Home, `LocationSource` None; the annotation is not kept).
        K::EnhLoc => {
            let Some(loc) = v.as_str() else { return false };
            o.start(&tn, &[]);
            if !loc.is_empty() {
                o.el("t:DisplayName", loc);
            }
            o.start("t:PostalAddress", &[]);
            o.el("t:Type", "Home");
            o.el("t:LocationSource", "None");
            o.end("t:PostalAddress");
            o.end(&tn);
        }

        K::Dict => {
            let Some(m) = v.as_object().filter(|m| !m.is_empty()) else { return false };
            o.start(&tn, &[]);
            for (k, val) in m {
                match val {
                    // Lab: an e-mail address entry of a single-item read names its display name, routing and mailbox type
                    // (`{"Address": ..}` is what `write_other` makes of it; a property-bag read writes the bare address).
                    Value::Object(parts) if parts.contains_key("Address") => {
                        let addr = parts["Address"].as_str().unwrap_or_default();
                        o.el_attrs("t:Entry", &[("Key", k), ("Name", addr), ("RoutingType", "SMTP"), ("MailboxType", "Contact")], addr);
                    }
                    Value::Object(parts) => {
                        o.start("t:Entry", &[("Key", k)]);
                        for key in ["Street", "City", "State", "CountryOrRegion", "PostalCode"] {
                            if let Some(s) = parts.get(key).and_then(Value::as_str) {
                                o.el(&format!("t:{key}"), s);
                            }
                        }
                        o.end("t:Entry");
                    }
                    other => o.el_attrs("t:Entry", &[("Key", k)], other.as_str().unwrap_or_default()),
                }
            }
            o.end(&tn);
        }
        K::Tz => match v.as_str() {
            Some(id) => crate::tzdef::write_definition(o, name, id, None),
            None => return false,
        },
    }
    true
}

/// Writes the table's elements in order, restricted by `want(name)`; applies defaults for a few calendar fields.
pub fn write_table(o: &mut Out, table: &[(&str, K)], props: &Value, want: &dyn Fn(&str) -> bool, tz: &crate::RequestZone) {
    for (name, kind) in table {
        if !want(name) {
            continue;
        }
        if let Some(v) = props.get(*name) {
            if *kind == K::Recurrence {
                if let Ok(r) = serde_json::from_value::<Recurrence>(v.clone()) {
                    let regenerates = props.get("RecurrenceRegenerates").and_then(Value::as_bool) == Some(true);
                    write_recurrence_as(o, &r, dt_prop(props, "Start").or_else(|| dt_prop(props, "StartDate")), regenerates);
                }
                continue;
            }
            if *kind == K::Tz
                && let Some(id) = v.as_str()
            {
                let rules = props.get(format!("{name}Rules")).and_then(|r| serde_json::from_value::<ex_pim::ZoneRules>(r.clone()).ok());
                crate::tzdef::write_definition(o, name, id, rules.as_ref());
                continue;
            }
            write_prop(o, name, *kind, v, tz);
        }
    }
}

/// `<t:CompleteName>` computed from the name parts.
pub fn write_complete_name(o: &mut Out, props: &Value) {
    let g = |k: &str| props.get(k).and_then(Value::as_str).unwrap_or_default();
    let full = [g("GivenName"), g("MiddleName"), g("Surname")].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ");
    o.start("t:CompleteName", &[]);
    if !g("GivenName").is_empty() {
        o.el("t:FirstName", g("GivenName"));
    }
    if !g("MiddleName").is_empty() {
        o.el("t:MiddleName", g("MiddleName"));
    }
    if !g("Surname").is_empty() {
        o.el("t:LastName", g("Surname"));
    }
    if !g("Initials").is_empty() {
        o.el("t:Initials", g("Initials"));
    }
    if !full.is_empty() {
        o.el("t:FullName", &full);
    }
    if !g("Nickname").is_empty() {
        o.el("t:Nickname", g("Nickname"));
    }
    o.end("t:CompleteName");
}

/// A contact saved without a DisplayName gets the full name (given, middle and surname) as DisplayName, and a
/// contact without a Subject gets its DisplayName as Subject (lab: a contact created with FileAs "ZZ Contact", GivenName Zed and
/// Surname Zeta reads DisplayName and Subject "Zed Zeta").
pub fn autofill_contact(view: &mut Value) {
    let g = |k: &str| view.get(k).and_then(Value::as_str).unwrap_or_default().trim().to_owned();
    if g("DisplayName").is_empty() {
        let full = [g("GivenName"), g("MiddleName"), g("Surname")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
        if !full.is_empty() {
            view["DisplayName"] = Value::String(full);
        }
    }
}

/// A short display name for a contact (FileAs, DisplayName or "Given Surname").
pub fn contact_display_name(props: &Value, subject: &str) -> String {
    let g = |k: &str| props.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
    for k in ["DisplayName", "FileAs"] {
        if !g(k).is_empty() {
            return g(k);
        }
    }
    let n = format!("{} {}", g("GivenName"), g("Surname")).trim().to_owned();
    if n.is_empty() { subject.to_owned() } else { n }
}

// ------------------------------------------------------------------ recurrence

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const INDEXES: [&str; 5] = ["First", "Second", "Third", "Fourth", "Last"];

fn days_of(text: &str) -> Vec<Weekday> {
    let mut out = Vec::new();
    for w in text.split_whitespace() {
        match w {
            "Day" => out.extend(ex_pim::ALL_DAYS),
            "Weekday" => out.extend(ex_pim::WEEKDAYS),
            "WeekendDay" => out.extend(ex_pim::WEEKEND_DAYS),
            other => out.extend(Weekday::parse(other)),
        }
    }
    out.sort();
    out.dedup();
    out
}

fn days_text(days: &[Weekday]) -> String {
    let mut sorted = days.to_vec();
    sorted.sort();
    sorted.dedup();
    if sorted == ex_pim::ALL_DAYS {
        "Day".into()
    } else if sorted == ex_pim::WEEKDAYS {
        "Weekday".into()
    } else if sorted == ex_pim::WEEKEND_DAYS {
        "WeekendDay".into()
    } else {
        sorted.iter().map(|d| d.name()).collect::<Vec<_>>().join(" ")
    }
}

fn int(n: &Node, name: &str) -> Option<u32> {
    n.t_text(name).and_then(|v| v.parse().ok())
}

/// An EWS `Recurrence` element as the neutral model.
pub fn recurrence_of(n: &Node) -> Option<Recurrence> {
    let mut pattern = None;
    let mut interval = 1;
    let mut first_day_of_week = None;
    let mut range = RecurrenceRange::NoEnd;
    for c in n.children.iter().filter(|c| c.ns == NS_T) {
        match c.name.as_str() {
            "DailyRecurrence" => {
                pattern = Some(RecurrencePattern::Daily);
                interval = int(c, "Interval").unwrap_or(1);
            }
            "WeeklyRecurrence" => {
                pattern = Some(RecurrencePattern::Weekly { days: days_of(c.t_text("DaysOfWeek").unwrap_or_default()) });
                interval = int(c, "Interval").unwrap_or(1);
                first_day_of_week = c.t_text("FirstDayOfWeek").and_then(Weekday::parse);
            }
            "AbsoluteMonthlyRecurrence" => {
                pattern = Some(RecurrencePattern::MonthlyByDate { day: int(c, "DayOfMonth").unwrap_or(1).clamp(1, 31) as u8 });
                interval = int(c, "Interval").unwrap_or(1);
            }
            "RelativeMonthlyRecurrence" => {
                pattern = Some(RecurrencePattern::MonthlyByWeekday {
                    week: week_index(c.t_text("DayOfWeekIndex")),
                    days: days_of(c.t_text("DaysOfWeek").unwrap_or_default()),
                });
                interval = int(c, "Interval").unwrap_or(1);
            }
            "AbsoluteYearlyRecurrence" => {
                pattern = Some(RecurrencePattern::YearlyByDate { month: month_no(c.t_text("Month")), day: int(c, "DayOfMonth").unwrap_or(1).clamp(1, 31) as u8 });
            }
            "RelativeYearlyRecurrence" => {
                pattern = Some(RecurrencePattern::YearlyByWeekday {
                    month: month_no(c.t_text("Month")),
                    week: week_index(c.t_text("DayOfWeekIndex")),
                    days: days_of(c.t_text("DaysOfWeek").unwrap_or_default()),
                });
            }
            // The anchor of a regenerating pattern is the item's start (set by the caller through `anchor_regeneration`).
            "DailyRegeneration" => {
                pattern = Some(RecurrencePattern::Daily);
                interval = int(c, "Interval").unwrap_or(1);
            }
            "WeeklyRegeneration" => {
                pattern = Some(RecurrencePattern::Weekly { days: vec![Weekday::Sunday] });
                interval = int(c, "Interval").unwrap_or(1);
            }
            "MonthlyRegeneration" => {
                pattern = Some(RecurrencePattern::MonthlyByDate { day: 1 });
                interval = int(c, "Interval").unwrap_or(1);
            }
            "YearlyRegeneration" => {
                pattern = Some(RecurrencePattern::YearlyByDate { month: 1, day: 1 });
                interval = int(c, "Interval").unwrap_or(1);
            }
            "EndDateRecurrence" => {
                if let Some(d) = c.t_text("EndDate").and_then(parse_dt) {
                    range = RecurrenceRange::Until { date: d };
                }
            }
            "NumberedRecurrence" => {
                if let Some(n) = int(c, "NumberOfOccurrences") {
                    range = RecurrenceRange::Count { occurrences: n };
                }
            }
            _ => {}
        }
    }
    Some(Recurrence { pattern: pattern?, interval: interval.clamp(1, 999), range, first_day_of_week })
}

fn week_index(s: Option<&str>) -> u8 {
    INDEXES.iter().position(|i| Some(*i) == s.map(str::trim)).map_or(1, |p| p as u8 + 1)
}

fn month_no(s: Option<&str>) -> u8 {
    MONTHS.iter().position(|m| Some(*m) == s.map(str::trim)).map_or(1, |p| p as u8 + 1)
}

/// Writes `<t:Recurrence>`; `start` is the series' first day (the range's `StartDate`).
/// `regenerates`: a task pattern that counts from the completion date (`DailyRegeneration`, `WeeklyRegeneration`,
/// `MonthlyRegeneration`, `YearlyRegeneration`: an interval only).
pub fn write_recurrence_as(o: &mut Out, r: &Recurrence, start: Option<DateTime<Utc>>, regenerates: bool) {
    let idx = |w: u8| INDEXES[(w.clamp(1, 5) - 1) as usize];
    let month = |m: u8| MONTHS[(m.clamp(1, 12) - 1) as usize];
    o.start("t:Recurrence", &[]);
    if regenerates {
        let name = match r.pattern {
            RecurrencePattern::Daily => "t:DailyRegeneration",
            RecurrencePattern::Weekly { .. } => "t:WeeklyRegeneration",
            RecurrencePattern::MonthlyByDate { .. } | RecurrencePattern::MonthlyByWeekday { .. } => "t:MonthlyRegeneration",
            RecurrencePattern::YearlyByDate { .. } | RecurrencePattern::YearlyByWeekday { .. } => "t:YearlyRegeneration",
        };
        o.start(name, &[]);
        o.el("t:Interval", &r.interval.to_string());
        o.end(name);
    } else {
    match &r.pattern {
        RecurrencePattern::Daily => {
            o.start("t:DailyRecurrence", &[]);
            o.el("t:Interval", &r.interval.to_string());
            o.end("t:DailyRecurrence");
        }
        RecurrencePattern::Weekly { days } => {
            o.start("t:WeeklyRecurrence", &[]);
            o.el("t:Interval", &r.interval.to_string());
            o.el("t:DaysOfWeek", &days_text(days));
            if let Some(d) = r.first_day_of_week {
                o.el("t:FirstDayOfWeek", d.name());
            }
            o.end("t:WeeklyRecurrence");
        }
        RecurrencePattern::MonthlyByDate { day } => {
            o.start("t:AbsoluteMonthlyRecurrence", &[]);
            o.el("t:Interval", &r.interval.to_string());
            o.el("t:DayOfMonth", &day.to_string());
            o.end("t:AbsoluteMonthlyRecurrence");
        }
        RecurrencePattern::MonthlyByWeekday { week, days } => {
            o.start("t:RelativeMonthlyRecurrence", &[]);
            o.el("t:Interval", &r.interval.to_string());
            o.el("t:DaysOfWeek", &days_text(days));
            o.el("t:DayOfWeekIndex", idx(*week));
            o.end("t:RelativeMonthlyRecurrence");
        }
        RecurrencePattern::YearlyByDate { month: m, day } => {
            o.start("t:AbsoluteYearlyRecurrence", &[]);
            o.el("t:DayOfMonth", &day.to_string());
            o.el("t:Month", month(*m));
            o.end("t:AbsoluteYearlyRecurrence");
        }
        RecurrencePattern::YearlyByWeekday { month: m, week, days } => {
            o.start("t:RelativeYearlyRecurrence", &[]);
            o.el("t:DaysOfWeek", &days_text(days));
            o.el("t:DayOfWeekIndex", idx(*week));
            o.el("t:Month", month(*m));
            o.end("t:RelativeYearlyRecurrence");
        }
    }
    }
    let start_date = start.unwrap_or_else(Utc::now).format("%Y-%m-%dZ").to_string();
    match &r.range {
        RecurrenceRange::NoEnd => {
            o.start("t:NoEndRecurrence", &[]);
            o.el("t:StartDate", &start_date);
            o.end("t:NoEndRecurrence");
        }
        RecurrenceRange::Until { date } => {
            o.start("t:EndDateRecurrence", &[]);
            o.el("t:StartDate", &start_date);
            o.el("t:EndDate", &date.format("%Y-%m-%dZ").to_string());
            o.end("t:EndDateRecurrence");
        }
        RecurrenceRange::Count { occurrences } => {
            o.start("t:NumberedRecurrence", &[]);
            o.el("t:StartDate", &start_date);
            o.el("t:NumberOfOccurrences", &occurrences.to_string());
            o.end("t:NumberedRecurrence");
        }
    }
    o.end("t:Recurrence");
}

// ------------------------------------------------------------------ typed model <-> EWS view

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pim {
    Calendar,
    Contact,
    Task,
    Note,
    Other,
}

pub fn pim_of(class: &str) -> Pim {
    let c = class.to_ascii_lowercase();
    if c.starts_with("ipm.appointment") {
        Pim::Calendar
    } else if c.starts_with("ipm.contact") {
        Pim::Contact
    } else if c.starts_with("ipm.task") {
        Pim::Task
    } else if c.starts_with("ipm.stickynote") {
        Pim::Note
    } else {
        Pim::Other
    }
}

fn put_str(m: &mut Map<String, Value>, k: &str, v: &str) {
    if !v.is_empty() {
        m.insert(k.to_owned(), json!(v));
    }
}

fn put_body(m: &mut Map<String, Value>, b: &Option<Body>) {
    if let Some(b) = b {
        m.insert("Body".into(), json!(b.text));
        m.insert("BodyType".into(), json!(if b.kind == BodyKind::Html { "HTML" } else { "Text" }));
    }
}

fn body_of(view: &Value) -> Option<Body> {
    let text = view.get("Body")?.as_str()?;
    if text.is_empty() {
        return None;
    }
    let html = view.get("BodyType").and_then(Value::as_str).is_some_and(|t| t.eq_ignore_ascii_case("html"));
    Some(Body { kind: if html { BodyKind::Html } else { BodyKind::Text }, text: text.to_owned() })
}

fn s_of(view: &Value, k: &str) -> String {
    view.get(k).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn dt_of(view: &Value, k: &str) -> Option<DateTime<Utc>> {
    dt_prop(view, k)
}

fn attendee_json(c: &CalendarItem, a: &Attendee) -> Value {
    let mut v = json!({"name": a.name, "email": a.email, "response": a.response.ews_name()});
    let d = c.attendee_details.iter().find(|d| d.email.eq_ignore_ascii_case(&a.email));
    if !matches!(a.response, ResponseStatus::Unknown | ResponseStatus::NotResponded)
        && let Some(t) = d.and_then(|d| d.reply_time)
    {
        v["last_response"] = json!(fmt_dt(t));
    }
    if !c.is_received && let Some((s, e)) = d.and_then(|d| d.proposed_start.zip(d.proposed_end)) {
        v["proposed_start"] = json!(fmt_dt(s));
        v["proposed_end"] = json!(fmt_dt(e));
    }
    v
}

fn attendees_from(view: &Value, key: &str, kind: AttendeeKind, out: &mut Vec<Attendee>) {
    for a in view.get(key).and_then(Value::as_array).into_iter().flatten() {
        let g = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        out.push(Attendee { name: g("name"), email: g("email"), kind, response: ResponseStatus::from_ews(&g("response")) });
    }
}

fn calendar_view(c: &CalendarItem) -> Value {
    let mut m = Map::new();
    put_str(&mut m, "UID", &c.uid);
    if let Some(s) = c.start {
        m.insert("Start".into(), json!(fmt_dt(s)));
    }
    if let Some(e) = c.end {
        m.insert("End".into(), json!(fmt_dt(e)));
    }
    m.insert("IsAllDayEvent".into(), json!(c.all_day));
    m.insert("LegacyFreeBusyStatus".into(), json!(c.busy.ews_name()));
    put_str(&mut m, "Location", &c.location);
    m.insert("IsMeeting".into(), json!(c.is_meeting));
    m.insert("IsCancelled".into(), json!(c.is_cancelled));
    m.insert("MeetingRequestWasSent".into(), json!(c.meeting_request_sent));
    if let Some(v) = c.response_requested {
        m.insert("IsResponseRequested".into(), json!(v));
    }
    if let Some(r) = c.my_response {
        m.insert("MyResponseType".into(), json!(r.ews_name()));
    }
    if let Some(o) = &c.organizer {
        m.insert("Organizer".into(), json!({"name": o.name, "email": o.email}));
    }
    for (key, kind) in [("RequiredAttendees", AttendeeKind::Required), ("OptionalAttendees", AttendeeKind::Optional), ("Resources", AttendeeKind::Resource)] {
        let list: Vec<Value> = c.attendees.iter().filter(|a| a.kind == kind).map(|a| attendee_json(c, a)).collect();
        if !list.is_empty() {
            m.insert(key.into(), Value::Array(list));
        }
    }
    m.insert("AppointmentSequenceNumber".into(), json!(c.sequence));
    if let Some(r) = &c.recurrence {
        m.insert("Recurrence".into(), serde_json::to_value(r).unwrap_or_default());
    }
    if let Some(z) = c.timezone.clone().or_else(|| c.time_zone_rules.as_ref().map(|r| r.name.clone())) {
        m.insert("EndTimeZone".into(), json!(c.end_timezone.clone().unwrap_or_else(|| z.clone())));
        m.insert("StartTimeZone".into(), json!(z));
        if let Some(r) = &c.time_zone_rules {
            m.insert("StartTimeZoneRules".into(), serde_json::to_value(r).unwrap_or_default());
        }
    }
    if let Some(v) = c.allow_new_time_proposal {
        m.insert("AllowNewTimeProposal".into(), json!(v));
    }
    m.insert("Sensitivity".into(), json!(c.sensitivity.ews_name()));
    m.insert("Importance".into(), json!(c.importance.ews_name()));
    // Of a series the master's `ReminderNextTime` is the
    // lower bound of the reminders (`GetRemindersInternal.AddRecurringReminder` expands the occurrences after it): the
    // occurrences whose reminder time lies before it are done.
    let nominal = c.reminder_minutes.zip(c.start).map(|(r, s)| s - chrono::Duration::minutes(i64::from(r)));
    let extra_time = |k: &str| c.extra.get(k).and_then(Value::as_str).and_then(parse_dt);
    let dismissed = c.extra.get("ReminderDismissed").and_then(Value::as_bool) == Some(true)
        || (c.recurrence.is_none() && nominal.zip(extra_time("ReminderNextTime")).is_some_and(|(n, u)| n < u));
    m.insert("ReminderIsSet".into(), json!(c.reminder_minutes.is_some() && !dismissed));
    if let Some(r) = c.reminder_minutes {
        m.insert("ReminderMinutesBeforeStart".into(), json!(r));
        if let Some(s) = c.start.filter(|_| nominal.is_some()) {
            m.insert("ReminderDueBy".into(), json!(fmt_dt(s)));
        }
    }
    put_body(&mut m, &c.body);
    Value::Object(m)
}

/// When the reminder of an appointment (or of one of its occurrences, which starts at `start`) shows: `minutes` before the
/// start, or the later time it was snoozed to.
pub fn signal_time(item: &Value, start: DateTime<Utc>, minutes: i64) -> DateTime<Utc> {
    let due = start - chrono::Duration::minutes(minutes.clamp(0, i64::from(u32::MAX)));
    let snoozed = CalendarItem::from_props(item).extra.get("ReminderSnoozedTo").and_then(Value::as_str).and_then(parse_dt);
    snoozed.map_or(due, |t| due.max(t))
}

fn calendar_from_view(view: &Value, mut c: CalendarItem) -> CalendarItem {
    c.uid = s_of(view, "UID");
    c.importance = Importance::from_ews(&s_of(view, "Importance")).unwrap_or_default();
    c.start = dt_of(view, "Start");
    c.end = dt_of(view, "End");
    c.all_day = view.get("IsAllDayEvent").and_then(Value::as_bool).unwrap_or(false);
    c.busy = BusyStatus::from_ews(&s_of(view, "LegacyFreeBusyStatus")).unwrap_or_default();
    c.location = s_of(view, "Location");
    c.is_meeting = view.get("IsMeeting").and_then(Value::as_bool).unwrap_or(false);
    c.is_cancelled = view.get("IsCancelled").and_then(Value::as_bool).unwrap_or(false);
    c.meeting_request_sent = view.get("MeetingRequestWasSent").and_then(Value::as_bool).unwrap_or(false);
    c.response_requested = view.get("IsResponseRequested").and_then(Value::as_bool);
    c.my_response = view.get("MyResponseType").and_then(Value::as_str).map(ResponseStatus::from_ews);
    c.organizer = view.get("Organizer").map(|o| Person {
        name: o.get("name").and_then(Value::as_str).unwrap_or_default().to_owned(),
        email: o.get("email").and_then(Value::as_str).unwrap_or_default().to_owned(),
    });
    c.attendees.clear();
    attendees_from(view, "RequiredAttendees", AttendeeKind::Required, &mut c.attendees);
    attendees_from(view, "OptionalAttendees", AttendeeKind::Optional, &mut c.attendees);
    attendees_from(view, "Resources", AttendeeKind::Resource, &mut c.attendees);
    c.sequence = view.get("AppointmentSequenceNumber").and_then(Value::as_u64).unwrap_or(0) as u32;
    c.recurrence = view.get("Recurrence").and_then(|r| serde_json::from_value(r.clone()).ok());
    c.timezone = view.get("StartTimeZone").and_then(Value::as_str).filter(|z| !z.is_empty()).map(str::to_owned);
    c.end_timezone = view.get("EndTimeZone").and_then(Value::as_str).filter(|z| !z.is_empty() && Some(*z) != c.timezone.as_deref()).map(str::to_owned);
    c.time_zone_rules = view.get("StartTimeZoneRules").and_then(|r| serde_json::from_value(r.clone()).ok());
    c.allow_new_time_proposal = view.get("AllowNewTimeProposal").and_then(Value::as_bool);
    c.sensitivity = Sensitivity::from_ews(&s_of(view, "Sensitivity")).unwrap_or_default();
    c.reminder_minutes = if view.get("ReminderIsSet").and_then(Value::as_bool) == Some(false) {
        None
    } else {
        view.get("ReminderMinutesBeforeStart").and_then(Value::as_u64).map(|v| v as u32)
    };
    c.body = body_of(view);
    c
}

fn dict_of(map: &std::collections::BTreeMap<String, String>) -> Option<Value> {
    (!map.is_empty()).then(|| Value::Object(map.iter().map(|(k, v)| (k.clone(), json!(v))).collect()))
}

fn string_map(v: Option<&Value>) -> std::collections::BTreeMap<String, String> {
    v.and_then(Value::as_object)
        .map(|o| o.iter().filter_map(|(k, v)| v.as_str().filter(|s| !s.is_empty()).map(|s| (k.clone(), s.to_owned()))).collect())
        .unwrap_or_default()
}

type StringField = (&'static str, fn(&mut Contact) -> &mut String);
const CONTACT_STRINGS: &[StringField] = &[
    ("FileAs", |c| &mut c.file_as),
    ("DisplayName", |c| &mut c.display_name),
    ("GivenName", |c| &mut c.given_name),
    ("Initials", |c| &mut c.initials),
    ("MiddleName", |c| &mut c.middle_name),
    ("Nickname", |c| &mut c.nickname),
    ("CompanyName", |c| &mut c.company_name),
    ("AssistantName", |c| &mut c.assistant_name),
    ("BusinessHomePage", |c| &mut c.web_page),
    ("Department", |c| &mut c.department),
    ("JobTitle", |c| &mut c.job_title),
    ("Manager", |c| &mut c.manager),
    ("OfficeLocation", |c| &mut c.office_location),
    ("Profession", |c| &mut c.profession),
    ("SpouseName", |c| &mut c.spouse_name),
    ("Surname", |c| &mut c.surname),
    ("Generation", |c| &mut c.suffix),
];

fn contact_view(c: &Contact) -> Value {
    let mut m = Map::new();
    let mut tmp = c.clone();
    for (name, f) in CONTACT_STRINGS {
        put_str(&mut m, name, f(&mut tmp));
    }
    if let Some(b) = c.birthday {
        m.insert("Birthday".into(), json!(fmt_dt(b)));
    }
    if let Some(b) = c.anniversary {
        m.insert("WeddingAnniversary".into(), json!(fmt_dt(b)));
    }
    if let Some(d) = dict_of(&c.emails) {
        m.insert("EmailAddresses".into(), d);
    }
    if let Some(d) = dict_of(&c.phones) {
        m.insert("PhoneNumbers".into(), d);
    }
    if let Some(d) = dict_of(&c.im) {
        m.insert("ImAddresses".into(), d);
    }
    let addrs: Map<String, Value> = c
        .addresses
        .iter()
        .map(|(k, a)| {
            let mut o = Map::new();
            put_str(&mut o, "Street", &a.street);
            put_str(&mut o, "City", &a.city);
            put_str(&mut o, "State", &a.state);
            put_str(&mut o, "CountryOrRegion", &a.country);
            put_str(&mut o, "PostalCode", &a.postal_code);
            (k.clone(), Value::Object(o))
        })
        .collect();
    if !addrs.is_empty() {
        m.insert("PhysicalAddresses".into(), Value::Object(addrs));
    }
    put_body(&mut m, &c.body);
    Value::Object(m)
}

fn contact_from_view(view: &Value, mut c: Contact) -> Contact {
    for (name, f) in CONTACT_STRINGS {
        *f(&mut c) = s_of(view, name);
    }
    c.birthday = dt_of(view, "Birthday");
    c.anniversary = dt_of(view, "WeddingAnniversary");
    c.emails = string_map(view.get("EmailAddresses"));
    c.phones = string_map(view.get("PhoneNumbers"));
    c.im = string_map(view.get("ImAddresses"));
    c.addresses = view
        .get("PhysicalAddresses")
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, a)| {
                    let g = |n: &str| a.get(n).and_then(Value::as_str).unwrap_or_default().to_owned();
                    let addr = PostalAddress { street: g("Street"), city: g("City"), state: g("State"), postal_code: g("PostalCode"), country: g("CountryOrRegion") };
                    (!addr.is_empty()).then(|| (k.clone(), addr))
                })
                .collect()
        })
        .unwrap_or_default();
    c.body = body_of(view);
    c
}

/// Task status values (`TaskStatus`) and their descriptions (Exchange `StatusDescription`).
const TASK_STATUSES: &[(&str, &str)] = &[("NotStarted", "Not Started"), ("InProgress", "In Progress"), ("Completed", "Completed"), ("WaitingOnOthers", "Waiting on someone else"), ("Deferred", "Deferred")];

fn task_view(t: &Task) -> Value {
    let mut m = Map::new();
    if let Some(w) = t.actual_work {
        m.insert("ActualWork".into(), json!(w));
    }
    m.insert("ChangeCount".into(), json!(t.change_count.max(1)));
    if t.complete
        && let Some(c) = t.completed_at
    {
        m.insert("CompleteDate".into(), json!(fmt_dt(c)));
    }
    if let Some(d) = t.due {
        m.insert("DueDate".into(), json!(fmt_dt(d)));
    }
    m.insert("IsComplete".into(), json!(t.complete));
    if let Some(f) = t.extra.get("ewsFlagStatus") {
        m.insert("FlagStatus".into(), f.clone());
    }
    m.insert("IsRecurring".into(), json!(t.recurrence.is_some()));
    let status = if t.complete { "Completed" } else { t.extra.get("ewsStatus").and_then(Value::as_str).filter(|s| *s != "Completed").unwrap_or("NotStarted") };
    m.insert("PercentComplete".into(), json!(if t.complete { 100 } else { t.extra.get("ewsPercentComplete").and_then(Value::as_i64).unwrap_or(0) }));
    if let Some(r) = &t.recurrence {
        m.insert("Recurrence".into(), serde_json::to_value(r).unwrap_or_default());
        m.insert("RecurrenceRegenerates".into(), json!(t.regenerate));
    }
    if let Some(s) = t.start {
        m.insert("StartDate".into(), json!(fmt_dt(s)));
    }
    m.insert("Status".into(), json!(status));
    m.insert("StatusDescription".into(), json!(TASK_STATUSES.iter().find(|(s, _)| *s == status).map_or("", |(_, d)| d)));
    if let Some(w) = t.total_work {
        m.insert("TotalWork".into(), json!(w));
    }
    m.insert("Sensitivity".into(), json!(t.sensitivity.ews_name()));
    m.insert("Importance".into(), json!(t.importance.ews_name()));
    if t.reminder.is_some() || t.reminder_off {
        m.insert("ReminderIsSet".into(), json!(t.reminder.is_some() && !t.reminder_off));
    }
    if let Some(r) = t.reminder {
        m.insert("ReminderDueBy".into(), json!(fmt_dt(r)));
    }
    put_body(&mut m, &t.body);
    Value::Object(m)
}

/// Days from midnight to midnight between two instants (`Task.CalculateTimeDifference`: `due.Date - start.Date`).
fn whole_days(start: Option<DateTime<Utc>>, due: Option<DateTime<Utc>>) -> i64 {
    match (start, due) {
        (Some(s), Some(d)) => (d.date_naive() - s.date_naive()).num_days(),
        _ => 0,
    }
}

/// Midnight of `now`'s date in the process's (the server's) time zone. Exchange's mailbox sessions run in the store's
/// time zone, which is the server's unless a user chose another (`MailboxSession.ExTimeZone`).
fn local_midnight(now: DateTime<Utc>) -> DateTime<Utc> {
    use chrono::TimeZone;
    let local = now.with_timezone(&chrono::Local);
    let Some(n) = local.date_naive().and_hms_opt(0, 0, 0) else { return now };
    chrono::Local.from_local_datetime(&n).single().map_or(now, |d| d.with_timezone(&Utc))
}

/// The time a task completed by `TaskStatusProperty` / `PercentCompleteProperty` is stamped with.
// A session in UTC (`SetCompleteTimesForUtcSession`) stores the
// complete time itself; any other session (`Task.SetStatusCompleted`) stores `completeTime.Date`. EWS requests run in
// the UTC session, Outlook on the web's JSON adapter in the mailbox session (the server's time zone; the lab's Pacific).
fn completion_time(owa: bool) -> DateTime<Utc> {
    if owa { local_midnight(Utc::now()) } else { Utc::now() }
}

/// A regenerating pattern counts from the completion date; the day members follow the item's start.
fn anchor_regeneration(r: &mut Recurrence, anchor: Option<DateTime<Utc>>) {
    use chrono::{Datelike, Weekday as W};
    let Some(a) = anchor else { return };
    r.pattern = match &r.pattern {
        RecurrencePattern::Weekly { .. } => RecurrencePattern::Weekly {
            days: vec![match a.weekday() {
                W::Mon => Weekday::Monday,
                W::Tue => Weekday::Tuesday,
                W::Wed => Weekday::Wednesday,
                W::Thu => Weekday::Thursday,
                W::Fri => Weekday::Friday,
                W::Sat => Weekday::Saturday,
                W::Sun => Weekday::Sunday,
            }],
        },
        RecurrencePattern::MonthlyByDate { .. } => RecurrencePattern::MonthlyByDate { day: a.day() as u8 },
        RecurrencePattern::YearlyByDate { .. } => RecurrencePattern::YearlyByDate { month: a.month() as u8, day: a.day() as u8 },
        p => p.clone(),
    };
}

fn complete_as_single(t: &mut Task, at: DateTime<Utc>) {
    t.complete = true;
    t.completed_at = Some(at);
    t.extra.insert("ewsStatus".into(), json!("Completed"));
    t.extra.insert("ewsPercentComplete".into(), json!(100));
    // A task completed as a single one is flagged complete again.
    t.extra.remove("ewsFlagStatus");
    t.reminder_off = true;
}

/// The task as an update or create of its EWS view leaves it.
// The `TaskStatusProperty`, `PercentCompleteProperty` and `CompleteDateProperty` commands (`Task.SetStatus*`), the
// save-time rules `Task.CoreObjectUpdateTaskStatus` and `CoreObjectUpdateTaskDates`, `Task.OnBeforeSaveUpdateTaskDates`
// (a due date before the start date moves to the start date plus the old distance) and `Task.MakeTaskDateIntegrity`
// (deleting the due date deletes the start date).
fn task_from_view(view: &Value, mut t: Task, owa: bool) -> Task {
    let (base_status, base_pct, base_complete_date, base_start, base_due) = {
        let v = task_view(&t);
        (s_of(&v, "Status"), v.get("PercentComplete").and_then(Value::as_i64).unwrap_or(0), t.completed_at, t.start, t.due)
    };
    t.sensitivity = Sensitivity::from_ews(&s_of(view, "Sensitivity")).unwrap_or_default();
    t.importance = Importance::from_ews(&s_of(view, "Importance")).unwrap_or_default();
    t.body = body_of(view);
    let (mut start, mut due) = (dt_of(view, "StartDate"), dt_of(view, "DueDate"));
    if due.is_none() && base_due.is_some() {
        start = None;
    } else if start.is_some() && due.is_none() {
        due = start;
    }
    if let (Some(s), Some(d)) = (start, due)
        && s > d
    {
        due = Some(s + chrono::Duration::days(whole_days(base_start, base_due)));
    }
    // The local form of a date that changed (`task_local_date` of ActiveSync); without one the date of the instant counts.
    for (key, local, old, new) in [("local_start_date", "LocalStartDate", base_start, start), ("local_due_date", "LocalDueDate", base_due, due)] {
        if old != new {
            t.extra.remove(key);
            if let Some(v) = view.get(local).and_then(Value::as_str).filter(|_| new.is_some()) {
                t.extra.insert(key.into(), json!(v));
            }
        }
    }
    t.start = start;
    t.due = due;
    t.actual_work = view.get("ActualWork").and_then(Value::as_i64);
    t.total_work = view.get("TotalWork").and_then(Value::as_i64);
    match view.get("ReminderIsSet").and_then(Value::as_bool) {
        // A completed task keeps the time of its reminder with the flag off.
        Some(false) if t.reminder_off => {}
        Some(false) => t.reminder = None,
        set => {
            t.reminder = dt_of(view, "ReminderDueBy").or(t.reminder);
            if set == Some(true) {
                t.reminder_off = false;
            }
        }
    }
    let status = s_of(view, "Status");
    let pct = view.get("PercentComplete").and_then(Value::as_i64).map(|p| p.clamp(0, 100));
    let status_known = TASK_STATUSES.iter().any(|(s, _)| *s == status);
    // IsComplete is read-only (TaskSchema); the Status says whether the task is complete.
    let target = if status_known { status.clone() } else if view.get("IsComplete").and_then(Value::as_bool) == Some(true) { "Completed".into() } else { base_status.clone() };
    if target != base_status {
        if target == "Completed" {
            // Exchange applies the schema's set commands in order: CompleteDate first, then Status. The latter
            // (`TaskStatusProperty` -> `CompleteDateProperty.SetStatusCompleted(task, Now)`) stamps the completion.
            complete_as_single(&mut t, completion_time(owa));
        } else {
            t.complete = false;
            t.completed_at = None;
            t.extra.insert("ewsStatus".into(), json!(target));
            if target == "NotStarted" || base_pct == 100 {
                t.extra.insert("ewsPercentComplete".into(), json!(0));
            }
        }
    } else if let Some(d) = dt_of(view, "CompleteDate").filter(|d| t.complete && Some(*d) != base_complete_date) {
        // `CompleteDateProperty`: setting the date completes the task as of that date.
        complete_as_single(&mut t, d);
    }
    if let Some(p) = pct.filter(|p| *p != base_pct) {
        // `PercentCompleteProperty`: 1.0 completes the task, anything else is stored.
        if p == 100 {
            if !t.complete {
                complete_as_single(&mut t, completion_time(owa));
            }
        } else if !t.complete {
            t.extra.insert("ewsPercentComplete".into(), json!(p));
        }
    }
    // `CoreObjectUpdateTaskStatus`: not started is 0%, an open task is below 100%.
    if !t.complete && t.extra.get("ewsPercentComplete").and_then(Value::as_i64).is_some_and(|p| p >= 100) {
        t.extra.insert("ewsPercentComplete".into(), json!(0));
    }
    if !t.complete && t.extra.get("ewsStatus").and_then(Value::as_str) == Some("NotStarted") {
        t.extra.insert("ewsPercentComplete".into(), json!(0));
    }
    t.recurrence = view.get("Recurrence").and_then(|r| serde_json::from_value(r.clone()).ok());
    t.regenerate = t.recurrence.is_some() && view.get("RecurrenceRegenerates").and_then(Value::as_bool) == Some(true);
    if t.regenerate
        && let Some(r) = t.recurrence.as_mut()
    {
        anchor_regeneration(r, t.start.or(t.due));
    }
    t
}

fn note_view(n: &Note) -> Value {
    let mut m = Map::new();
    put_body(&mut m, &n.body);
    Value::Object(m)
}

/// The EWS-keyed view of a PIM item's props (an empty object for other item types).
pub fn view(item: &Item) -> Value {
    view_of_props(&item.item_class, &item.props)
}

pub fn view_of_props(class: &str, props: &Value) -> Value {
    match pim_of(class) {
        Pim::Calendar => calendar_view(&CalendarItem::from_props(props)),
        Pim::Contact => contact_view(&Contact::from_props(props)),
        Pim::Task => task_view(&Task::from_props(props)),
        Pim::Note => note_view(&Note::from_props(props)),
        Pim::Other => json!({}),
    }
}

/// Folds an edited view back into the typed props `base` (fields the view cannot express are kept).
/// `subject` and `categories` are the item's current subject and (visible) categories.
pub fn merge_view(class: &str, base: &Value, view: &Value, subject: &str, categories: &[String], owa: bool) -> Value {
    match pim_of(class) {
        Pim::Calendar => {
            let mut c = calendar_from_view(view, CalendarItem::from_props(base));
            c.subject = subject.to_owned();
            c.categories = categories.to_vec();
            if c.uid.is_empty() {
                c.uid = uuid::Uuid::new_v4().to_string().to_uppercase();
            }
            c.to_props()
        }
        Pim::Contact => {
            let mut c = contact_from_view(view, Contact::from_props(base));
            c.categories = categories.to_vec();
            c.to_props()
        }
        Pim::Task => {
            let mut t = task_from_view(view, Task::from_props(base), owa);
            t.subject = subject.to_owned();
            t.categories = categories.to_vec();
            t.to_props()
        }
        Pim::Note => {
            let mut n = Note::from_props(base);
            n.body = body_of(view);
            n.subject = subject.to_owned();
            n.categories = categories.to_vec();
            n.to_props()
        }
        Pim::Other => base.clone(),
    }
}

/// Short display name and e-mail addresses of a contact item.
pub fn contact_name_and_emails(props: &Value, subject: &str) -> (String, Vec<String>) {
    let c = Contact::from_props(props);
    let name = c.display();
    (if name.is_empty() { subject.to_owned() } else { name }, c.email_addresses())
}


// ------------------------------------------------------------------ occurrences of a recurring series

/// Key in an occurrence item's props: what kind of occurrence it is and which one (see [`occurrence_item`]).
pub const OCCURRENCE_KEY: &str = "_ews_occurrence";

/// The item as one occurrence of its series: start, end and the exception's own fields applied, no recurrence.
pub fn occurrence_item(it: &Item, c: &CalendarItem, o: &ex_cal::Occurrence) -> Item {
    let exception = o.exception.and_then(|i| c.exceptions.get(i));
    let mut occ = match exception {
        Some(e) => e.applied_to(c),
        None => {
            let mut x = c.clone();
            x.recurrence = None;
            x.exceptions.clear();
            x.deleted_occurrences.clear();
            x
        }
    };
    occ.start = Some(o.start);
    occ.end = Some(o.end);
    occ.all_day = o.all_day;
    let mut item = it.clone();
    if let Some(e) = exception
        && !e.subject.is_empty()
    {
        item.subject = e.subject.clone();
    }
    let mut p = occ.to_props();
    p[OCCURRENCE_KEY] = json!({"type": if o.exception.is_some() { "Exception" } else { "Occurrence" }, "original": o.original_start.timestamp()});
    item.props = p;
    item
}

/// Original start (unix seconds) of an occurrence item made by [`occurrence_item`].
pub fn occurrence_start(item: &Item) -> Option<i64> {
    item.props.get(OCCURRENCE_KEY)?.get("original")?.as_i64()
}

/// The occurrence of a recurring item named by its original start (an occurrence id) or by its 1-based index
/// in the series (`OccurrenceItemId@InstanceIndex`). The error is the EWS response code.
// An occurrence id of a missing occurrence is `ErrorItemNotFound`.
pub fn find_occurrence(it: &Item, original: Option<i64>, index: Option<usize>) -> Result<Item, &'static str> {
    let c = CalendarItem::from_props(&it.props);
    if c.recurrence.is_none() {
        return Err(if original.is_some() { "ErrorItemNotFound" } else { "ErrorCalendarCannotUseIdForRecurringMasterId" });
    }
    let series = ex_cal::Series::from_item(&c).map_err(|_| "ErrorItemNotFound")?;
    let at = match (original, index) {
        (Some(t), _) => DateTime::from_timestamp(t, 0).ok_or("ErrorItemNotFound")?,
        (None, Some(i)) => {
            let mut pattern = c.clone();
            pattern.exceptions.clear();
            pattern.deleted_occurrences.clear();
            let from = c.start.ok_or("ErrorCalendarOccurrenceIndexIsOutOfRecurrenceRange")?;
            let far = from + chrono::Duration::days(366 * 100);
            let occs = ex_cal::expand_limited(&pattern, from - chrono::Duration::days(1), far, i.min(100_000));
            let o = i.checked_sub(1).and_then(|i| occs.get(i)).ok_or("ErrorCalendarOccurrenceIndexIsOutOfRecurrenceRange")?;
            if c.deleted_occurrences.contains(&o.original_start) {
                return Err("ErrorCalendarOccurrenceIsDeletedFromRecurrence");
            }
            o.original_start
        }
        _ => return Err("ErrorItemNotFound"),
    };
    let o = series.occurrence_at(at).ok_or("ErrorItemNotFound")?;
    Ok(occurrence_item(it, &c, &o))
}



// ------------------------------------------------------------------ attachments of calendar, contact and task items

fn image_type(data: &[u8]) -> (&'static str, &'static str) {
    if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        ("image/png", "png")
    } else if data.starts_with(b"GIF8") {
        ("image/gif", "gif")
    } else {
        ("image/jpeg", "jpg")
    }
}

fn att_of(a: &ex_pim::PimAttachment) -> crate::mime::Att {
    let data = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, a.data.split_whitespace().collect::<String>()).unwrap_or_default();
    crate::mime::Att { name: a.name.clone(), content_type: a.content_type.clone(), content_id: a.content_id.clone(), content_location: None, inline: a.inline, size: data.len(), data, pim_id: a.id.clone() }
}

fn pim_att_of(a: &crate::mime::Att) -> ex_pim::PimAttachment {
    ex_pim::PimAttachment {
        id: a.pim_id.clone(),
        name: a.name.clone(),
        content_type: a.content_type.clone(),
        content_id: a.content_id.clone(),
        inline: a.inline,
        size: a.data.len() as u64,
        data: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &a.data),
    }
}

/// The file attachments of a calendar item, contact or task; for a contact the photo comes first
/// (`ContactPicture.jpg`, `IsContactPhoto`). The attachment index in an AttachmentId is the index here.
pub fn pim_attachments(class: &str, props: &Value) -> Vec<(crate::mime::Att, bool)> {
    match pim_of(class) {
        Pim::Calendar => CalendarItem::from_props(props).attachments.iter().map(|a| (att_of(a), false)).collect(),
        Pim::Task => Task::from_props(props).attachments.iter().map(|a| (att_of(a), false)).collect(),
        Pim::Contact => {
            let c = Contact::from_props(props);
            let photo = c.picture.as_deref().and_then(|p| base64::Engine::decode(&base64::engine::general_purpose::STANDARD, p.split_whitespace().collect::<String>()).ok()).filter(|d| !d.is_empty()).map(|data| {
                let (content_type, ext) = image_type(&data);
                (crate::mime::Att { name: format!("ContactPicture.{ext}"), content_type: content_type.into(), content_id: None, content_location: None, inline: false, size: data.len(), data, pim_id: String::new() }, true)
            });
            photo.into_iter().chain(c.attachments.iter().map(|a| (att_of(a), false))).collect()
        }
        _ => Vec::new(),
    }
}

/// Props with the item's attachments replaced by `atts` (see [`pim_attachments`]).
pub fn set_pim_attachments(class: &str, props: &Value, atts: &[(crate::mime::Att, bool)]) -> Value {
    // An attachment that already has its id keeps it; a new one gets a fresh one (ids start with a letter, as in
    // ex-eas `calatt`, so they never read as a list index). A stored attachment without an id stays without one.
    let mut files: Vec<ex_pim::PimAttachment> = atts.iter().filter(|(_, photo)| !photo).map(|(a, _)| pim_att_of(a)).collect();
    let stored: Vec<ex_pim::PimAttachment> = match pim_of(class) {
        Pim::Calendar => CalendarItem::from_props(props).attachments,
        Pim::Task => Task::from_props(props).attachments,
        Pim::Contact => Contact::from_props(props).attachments,
        _ => Vec::new(),
    };
    for f in files.iter_mut().filter(|f| f.id.is_empty()) {
        let legacy = stored.iter().any(|s| s.id.is_empty() && s.name == f.name && s.content_type == f.content_type && s.data == f.data);
        if !legacy {
            f.id = format!("a{}", &uuid::Uuid::new_v4().simple().to_string()[..16]);
        }
    }
    match pim_of(class) {
        Pim::Calendar => {
            let mut c = CalendarItem::from_props(props);
            c.attachments = files;
            c.to_props()
        }
        Pim::Task => {
            let mut t = Task::from_props(props);
            t.attachments = files;
            t.to_props()
        }
        Pim::Contact => {
            let mut c = Contact::from_props(props);
            c.attachments = files;
            c.picture = atts.iter().find(|(_, photo)| *photo).map(|(a, _)| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &a.data));
            c.to_props()
        }
        _ => props.clone(),
    }
}

#[cfg(test)]
mod pim_attachment_id_tests {
    use super::*;

    fn stored(id: &str, name: &str) -> ex_pim::PimAttachment {
        ex_pim::PimAttachment { id: id.into(), name: name.into(), content_type: "text/plain".into(), size: 2, data: "aGk=".into(), ..Default::default() }
    }

    fn calendar(atts: Vec<ex_pim::PimAttachment>) -> Value {
        let mut c = CalendarItem::from_props(&json!({}));
        c.attachments = atts;
        c.to_props()
    }

    fn ids(p: &Value) -> Vec<String> {
        CalendarItem::from_props(p).attachments.iter().map(|a| a.id.clone()).collect()
    }

    #[test]
    fn create_and_delete_attachment_keep_other_ids() {
        // identical content, so only the stored id tells them apart
        let p = calendar(vec![stored("aone", "x.txt"), stored("atwo", "x.txt"), stored("athree", "y.txt")]);
        // CreateAttachment: append
        let mut atts = pim_attachments("IPM.Appointment", &p);
        atts.push((crate::mime::Att { name: "z.txt".into(), content_type: "text/plain".into(), data: b"hi".to_vec(), size: 2, ..Default::default() }, false));
        let p2 = set_pim_attachments("IPM.Appointment", &p, &atts);
        let got = ids(&p2);
        assert_eq!(&got[..3], ["aone", "atwo", "athree"]);
        assert!(got[3].starts_with('a') && got[3].len() > 4 && !got[..3].contains(&got[3]));
        // DeleteAttachment of the first one: the others keep their ids
        let mut atts = pim_attachments("IPM.Appointment", &p2);
        atts.remove(0);
        let p3 = set_pim_attachments("IPM.Appointment", &p2, &atts);
        assert_eq!(ids(&p3), ["atwo", "athree", got[3].as_str()]);
    }

    #[test]
    fn stored_attachment_without_id_stays_without() {
        let p = calendar(vec![stored("", "old.txt")]);
        let atts = pim_attachments("IPM.Appointment", &p);
        assert_eq!(ids(&set_pim_attachments("IPM.Appointment", &p, &atts)), [""]);
    }
}

#[cfg(test)]
mod task_view_tests {
    use super::*;

    fn merged(base: &Value, view: Value) -> Task {
        Task::from_props(&merge_view("IPM.Task", base, &view, "t", &[], false))
    }

    #[test]
    fn due_before_start_is_moved() {
        let t = merged(&json!({}), json!({"StartDate": "2027-03-10T00:00:00Z", "DueDate": "2027-03-12T00:00:00Z"}));
        assert!(t.start.is_some() && t.due.is_some());
        let moved = merged(&t.to_props(), json!({"StartDate": "2027-03-20T00:00:00Z", "DueDate": "2027-03-12T00:00:00Z"}));
        assert!(moved.due >= moved.start, "a due date before the start date is moved");
    }

    #[test]
    fn completing_gives_percent_100() {
        let t = merged(&json!({}), json!({"Status": "Completed"}));
        assert!(t.complete);
        assert_eq!(task_view(&t)["PercentComplete"], json!(100));
    }

    #[test]
    fn status_completed_stamps_the_request_time() {
        // Exchange applies CompleteDate first and Status afterwards, so the latter's `ExDateTime.Now` wins (lab).
        let t = merged(&json!({}), json!({"Status": "Completed", "CompleteDate": "2026-01-09T00:00:00Z"}));
        let at = t.completed_at.expect("completed");
        assert!((at - Utc::now()).num_seconds().abs() <= 5, "stamped now, got {at}");
    }

    #[test]
    fn completion_time_depends_on_the_request_channel() {
        let ews = completion_time(false);
        assert!((ews - Utc::now()).num_seconds().abs() <= 5, "an EWS request keeps the time");
        let owa = completion_time(true).with_timezone(&chrono::Local);
        assert_eq!(owa.time(), chrono::NaiveTime::from_hms_opt(0, 0, 0).unwrap(), "an OWA request stores the local date");
    }
}
