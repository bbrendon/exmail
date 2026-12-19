//! Calendar, Contacts, Tasks and Notes items <-> EAS `ApplicationData`.
//!
//! Items are stored through `Store::create_item` with the JSON of the shared model in `ex-pim`
//! ([`ex_pim::CalendarItem`], [`ex_pim::Contact`], [`ex_pim::Task`], [`ex_pim::Note`]), so items created by
//! EWS look right here and the other way round. EAS elements the model has no field for are kept in the
//! struct's `extra` map under their snake_case tag name (`yomi_first_name`, ...) and are written back on
//! output. Calendar time zones go through `ex_cal::tz`; recurrence exceptions map to
//! `CalendarItem::exceptions` / `deleted_occurrences`.

use crate::{Class, calatt, compact_date, parse_date, punct_date};
use base64::Engine;
use chrono::{DateTime, Utc};
use ex_pim::{
    Attendee, AttendeeKind, Body, BodyKind, BusyStatus, CalendarItem, Contact, Importance, Note, PostalAddress, Recurrence,
    RecurrencePattern, RecurrenceRange, ResponseStatus, Sensitivity, Task, Weekday,
};
use ex_store::{Item, NewItem};
use ex_wbxml::{
    Element, Tag,
    tags::{airsync, airsyncbase as ab, calendar as cal, contacts as co, notes, tasks},
};
use serde_json::{Value, json};

pub fn item_class(class: Class) -> &'static str {
    match class {
        Class::Calendar => ex_pim::CLASS_APPOINTMENT,
        Class::Contacts => ex_pim::CLASS_CONTACT,
        Class::Tasks => ex_pim::CLASS_TASK,
        Class::Notes => ex_pim::CLASS_NOTE,
        Class::Email => "IPM.Note",
    }
}

fn snake(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 && c.is_ascii_uppercase() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
            if prev.is_ascii_lowercase() || prev.is_ascii_digit() || (prev.is_ascii_uppercase() && next_lower) {
                out.push('_');
            }
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

fn text_or_none(c: &Element) -> Option<String> {
    c.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn date_of(c: &Element) -> Option<DateTime<Utc>> {
    c.as_str().and_then(parse_date)
}

fn categories_of_el(c: &Element) -> Vec<String> {
    c.children.iter().filter_map(|e| e.as_str()).map(str::to_owned).filter(|s| !s.is_empty()).collect()
}

// ---------------------------------------------------------------------- body

/// `Some(None)`: body present but empty (clears it); `None`: no body element.
fn body_from(data: &Element) -> Option<Option<Body>> {
    let (text, kind) = if let Some(b) = data.find(ab::BODY) {
        let kind = if b.int_of(ab::TYPE) == Some(2) { BodyKind::Html } else { BodyKind::Text };
        (b.text_of(ab::DATA).unwrap_or("").to_owned(), kind)
    } else {
        let c = data.children.iter().find(|c| c.tag.name() == Some("Body") && c.tag.page != 17)?;
        (c.as_str().unwrap_or("").to_owned(), BodyKind::Text)
    };
    Some((!text.is_empty()).then_some(Body { kind, text }))
}

/// AirSyncBase body for a stored body (`None`: no body); HTML is only sent to clients that asked for it.
// Exchange (lab recording): an item without a body still lists `Body` with Type 1 and EstimatedDataSize 0, and no Data.
fn body_element(b: Option<&Body>, html_ok: bool) -> Element {
    let (typ, text) = match b {
        Some(b) => match (b.kind, html_ok) {
            (BodyKind::Html, true) => (2, b.text.clone()),
            (BodyKind::Html, false) => (1, b.as_plain()),
            (BodyKind::Text, _) => (1, b.text.clone()),
        },
        None => (1, String::new()),
    };
    let mut e = Element::new(ab::BODY).with(Element::text(ab::TYPE, typ)).with(Element::text(ab::ESTIMATED_DATA_SIZE, text.len()));
    if !text.is_empty() {
        e.push(Element::text(ab::DATA, text));
    }
    e
}

// ---------------------------------------------------------------------- recurrence

struct RecTags {
    typ: Tag,
    until: Tag,
    occurrences: Tag,
    interval: Tag,
    day_of_week: Tag,
    day_of_month: Tag,
    week_of_month: Tag,
    month_of_year: Tag,
    first_day: Tag,
}

const CAL_REC: RecTags = RecTags {
    typ: cal::TYPE,
    until: cal::UNTIL,
    occurrences: cal::OCCURRENCES,
    interval: cal::INTERVAL,
    day_of_week: cal::DAY_OF_WEEK,
    day_of_month: cal::DAY_OF_MONTH,
    week_of_month: cal::WEEK_OF_MONTH,
    month_of_year: cal::MONTH_OF_YEAR,
    first_day: cal::FIRST_DAY_OF_WEEK,
};

const TASK_REC: RecTags = RecTags {
    typ: tasks::TYPE,
    until: tasks::UNTIL,
    occurrences: tasks::OCCURRENCES,
    interval: tasks::INTERVAL,
    day_of_week: tasks::DAY_OF_WEEK,
    day_of_month: tasks::DAY_OF_MONTH,
    week_of_month: tasks::WEEK_OF_MONTH,
    month_of_year: tasks::MONTH_OF_YEAR,
    first_day: tasks::FIRST_DAY_OF_WEEK,
};

fn recurrence_from(el: &Element, t: &RecTags) -> Option<Recurrence> {
    let typ = el.int_of(t.typ)?;
    let mask = el.int_of(t.day_of_week).unwrap_or(0).clamp(0, 127) as u32;
    let days = Weekday::from_mask(mask);
    let week = el.int_of(t.week_of_month).unwrap_or(1).clamp(1, 5) as u8;
    let month = el.int_of(t.month_of_year).unwrap_or(1).clamp(1, 12) as u8;
    let dom = el.int_of(t.day_of_month).unwrap_or(1).clamp(1, 31) as u8;
    let pattern = match typ {
        0 => RecurrencePattern::Daily,
        1 => RecurrencePattern::Weekly { days },
        2 => RecurrencePattern::MonthlyByDate { day: dom },
        3 => RecurrencePattern::MonthlyByWeekday { week, days },
        5 => RecurrencePattern::YearlyByDate { month, day: dom },
        6 => RecurrencePattern::YearlyByWeekday { month, week, days },
        _ => return None,
    };
    let range = match (el.text_of(t.until).and_then(parse_date), el.int_of(t.occurrences)) {
        (Some(date), _) => RecurrenceRange::Until { date },
        (None, Some(n)) if n > 0 => RecurrenceRange::Count { occurrences: n as u32 },
        _ => RecurrenceRange::NoEnd,
    };
    Some(Recurrence {
        pattern,
        interval: el.int_of(t.interval).unwrap_or(1).clamp(1, 999) as u32,
        range,
        first_day_of_week: el.int_of(t.first_day).and_then(|d| usize::try_from(d).ok()).and_then(|d| ex_pim::ALL_DAYS.get(d).copied()),
    })
}

/// What differs between a calendar and a task recurrence on the way out.
struct RecOut<'a> {
    version: u16,
    /// `Until` already converted for the client (the calendar and task conversions differ).
    until: Option<String>,
    /// Task recurrences only: the local start date (`Start`) and whether the task regenerates.
    task: Option<(Option<String>, bool)>,
    t: &'a RecTags,
}

// RecurrenceData.calKeys* / taskKeys* (CalendarType and IsLeapMonth from 14.0 on, FirstDayOfWeek from 14.1 on).
fn recurrence_to(root: Tag, r: &Recurrence, o: &RecOut) -> Element {
    let t = o.t;
    let mut e = Element::new(root);
    let (typ, mask, dom, week, month) = match &r.pattern {
        RecurrencePattern::Daily => (0, None, None, None, None),
        RecurrencePattern::Weekly { days } => (1, Some(Weekday::mask(days)), None, None, None),
        RecurrencePattern::MonthlyByDate { day } => (2, None, Some(*day), None, None),
        RecurrencePattern::MonthlyByWeekday { week, days } => (3, Some(Weekday::mask(days)), None, Some(*week), None),
        RecurrencePattern::YearlyByDate { month, day } => (5, None, Some(*day), None, Some(*month)),
        RecurrencePattern::YearlyByWeekday { month, week, days } => (6, Some(Weekday::mask(days)), None, Some(*week), Some(*month)),
    };
    let regenerate = o.task.as_ref().is_some_and(|(_, g)| *g);
    // A regenerating pattern has an interval only (DailyRegeneratingPattern ... YearlyRegeneratingPattern).
    let (mask, dom, week, month) = if regenerate { (None, None, None, None) } else { (mask, dom, week, month) };
    let interval = r.interval.max(1);
    let until = o.until.as_ref().map(|u| Element::text(t.until, u));
    let occurrences = match &r.range {
        RecurrenceRange::Count { occurrences } => Some(Element::text(t.occurrences, occurrences)),
        _ => None,
    };
    if let Some((start, regen)) = &o.task {
        e.push(Element::text(tasks::REGENERATE, i32::from(*regen)));
        e.push(Element::text(tasks::DEAD_OCCUR, 0));
        e.push(Element::text(t.typ, typ));
        if let Some(s) = start {
            e.push(Element::text(tasks::START, s));
        }
        e.children.extend(occurrences);
        e.children.extend(until);
        e.push(Element::text(t.interval, interval));
    } else {
        e.push(Element::text(t.typ, typ));
        e.push(Element::text(t.interval, interval));
        e.children.extend(until);
        e.children.extend(occurrences);
    }
    if let Some(w) = week {
        e.push(Element::text(t.week_of_month, w));
    }
    if let Some(d) = dom {
        e.push(Element::text(t.day_of_month, d));
    }
    if let Some(m) = mask {
        e.push(Element::text(t.day_of_week, m));
    }
    if let Some(m) = month {
        e.push(Element::text(t.month_of_year, m));
    }
    if o.version >= 140 {
        let (calendar_type, leap) = if o.task.is_some() { (tasks::CALENDAR_TYPE, tasks::IS_LEAP_MONTH) } else { (cal::CALENDAR_TYPE, cal::IS_LEAP_MONTH) };
        if matches!(typ, 2 | 3 | 5 | 6) {
            e.push(Element::text(calendar_type, 0));
        }
        if matches!(typ, 5 | 6) {
            e.push(Element::text(leap, 0));
        }
    }
    // Weekly: the first day of the week (the mailbox culture's, Sunday, when the client sent none).
    if o.version >= 141 && typ == 1 && !regenerate {
        e.push(Element::text(t.first_day, r.first_day_of_week.map_or(0, |d| d as u8)));
    }
    e
}

// ---------------------------------------------------------------------- time zones

/// Applies a `TIME_ZONE_INFORMATION` blob from a client: the zone it describes is looked up through
/// `ex_cal::tz` and stored by name; a definition no known zone matches is kept as `time_zone_rules`.
fn apply_time_zone(c: &mut CalendarItem, blob: &str) {
    use ex_cal::tz::{Zone, wire};
    let Ok(rules) = wire::parse_tzi_base64(blob) else { return };
    let zone = Zone::from_rules_matched(&rules);
    if zone.iana_name().is_some() {
        c.timezone = Some(zone.windows_name().unwrap_or_else(|| zone.name()));
        c.time_zone_rules = None;
    } else {
        c.timezone = Some(if rules.name.is_empty() { "Customized Time Zone".to_owned() } else { rules.name.clone() });
        c.time_zone_rules = Some(rules);
    }
}

/// The `TIME_ZONE_INFORMATION` blob for an item: derived from its zone (UTC is all zero bytes).
pub(crate) fn time_zone_blob(c: &CalendarItem) -> String {
    use ex_cal::tz::{Zone, wire};
    use chrono::Datelike;
    let zone = Zone::for_item(c);
    if zone.is_utc() {
        return base64::engine::general_purpose::STANDARD.encode([0u8; 172]);
    }
    let year = c.start.map_or_else(|| Utc::now().year(), |s| s.year());
    let mut rules = zone.to_rules(year);
    // The standard name is ExTimeZone.AlternativeId (the Windows id), the daylight
    // name its invariant display name ("(UTC-08:00) Pacific Time (US & Canada)"), both cut to 32 characters.
    if let Some(w) = zone.windows_name() {
        if let Some(d) = ex_cal::mapi_recur::zone_display_name(&w) {
            rules.daylight_name = d.to_owned();
        }
        rules.standard_name = w;
    }
    let mut blob = wire::to_tzi(&rules);
    // The names fill all 32 UTF-16 units of their fields (no terminator when they are that long).
    for (at, name) in [(4, &rules.standard_name), (88, &rules.daylight_name)] {
        let mut units: Vec<u16> = name.encode_utf16().take(32).collect();
        units.resize(32, 0);
        for (i, u) in units.iter().enumerate() {
            blob[at + 2 * i..at + 2 * i + 2].copy_from_slice(&u.to_le_bytes());
        }
    }
    base64::engine::general_purpose::STANDARD.encode(blob)
}


// ---------------------------------------------------------------------- contacts

const PHONES: &[(&str, &str)] = &[
    ("AssistantPhoneNumber", "AssistantPhone"),
    ("Business2PhoneNumber", "BusinessPhone2"),
    ("BusinessFaxNumber", "BusinessFax"),
    ("BusinessPhoneNumber", "BusinessPhone"),
    ("CarPhoneNumber", "CarPhone"),
    ("Home2PhoneNumber", "HomePhone2"),
    ("HomeFaxNumber", "HomeFax"),
    ("HomePhoneNumber", "HomePhone"),
    ("MobilePhoneNumber", "MobilePhone"),
    ("PagerNumber", "Pager"),
    ("RadioPhoneNumber", "RadioPhone"),
    ("CompanyMainPhone", "CompanyMainPhone"),
];
const EMAILS: &[(&str, &str)] = &[("Email1Address", "EmailAddress1"), ("Email2Address", "EmailAddress2"), ("Email3Address", "EmailAddress3")];
const IMS: &[(&str, &str)] = &[("IMAddress", "ImAddress1"), ("IMAddress2", "ImAddress2"), ("IMAddress3", "ImAddress3")];
const ADDRESSES: &[(&str, &str)] = &[("Home", "Home"), ("Business", "Business"), ("Other", "Other")];
const ADDRESS_PARTS: &[&str] = &["Street", "City", "State", "PostalCode", "Country"];

macro_rules! contact_strings {
    ($($name:literal => $field:ident),* $(,)?) => {
        fn contact_string_mut<'a>(c: &'a mut Contact, name: &str) -> Option<&'a mut String> {
            Some(match name { $($name => &mut c.$field,)* _ => return None })
        }
        fn contact_strings(c: &Contact) -> Vec<(&'static str, &String)> {
            vec![$(($name, &c.$field)),*]
        }
    };
}
contact_strings! {
    "FileAs" => file_as, "FirstName" => given_name, "MiddleName" => middle_name, "LastName" => surname,
    "Suffix" => suffix, "Title" => prefix, "CompanyName" => company_name, "Department" => department,
    "JobTitle" => job_title, "OfficeLocation" => office_location, "AssistantName" => assistant_name,
    "Spouse" => spouse_name, "WebPage" => web_page, "ManagerName" => manager, "NickName" => nickname,
}

fn address_part_mut<'a>(a: &'a mut PostalAddress, part: &str) -> &'a mut String {
    match part {
        "Street" => &mut a.street,
        "City" => &mut a.city,
        "State" => &mut a.state,
        "PostalCode" => &mut a.postal_code,
        _ => &mut a.country,
    }
}

fn address_part<'a>(a: &'a PostalAddress, part: &str) -> &'a str {
    match part {
        "Street" => &a.street,
        "City" => &a.city,
        "State" => &a.state,
        "PostalCode" => &a.postal_code,
        _ => &a.country,
    }
}

fn set_map(map: &mut std::collections::BTreeMap<String, String>, key: &str, value: Option<String>) {
    match value {
        Some(v) => {
            map.insert(key.to_owned(), v);
        }
        None => {
            map.remove(key);
        }
    }
}

fn contact_from(data: &Element, c: &mut Contact) {
    for el in &data.children {
        if !matches!(el.tag.page, 1 | 12) {
            continue;
        }
        let Some(name) = el.tag.name() else { continue };
        let val = text_or_none(el);
        match name {
            "Body" | "BodySize" | "BodyTruncated" | "CompressedRTF" => {}
            "Categories" => c.categories = categories_of_el(el),
            "Children" => c.children = categories_of_el(el),
            "Picture" => c.picture = val,
            "Birthday" => c.birthday = date_of(el).map(date_only_field),
            "Anniversary" => c.anniversary = date_of(el).map(date_only_field),
            _ => {
                if let Some(f) = contact_string_mut(c, name) {
                    *f = val.unwrap_or_default();
                } else if let Some((_, k)) = PHONES.iter().find(|(n, _)| *n == name) {
                    set_map(&mut c.phones, k, val);
                } else if let Some((_, k)) = EMAILS.iter().find(|(n, _)| *n == name) {
                    set_map(&mut c.emails, k, val.map(|v| email_input(&v)));
                } else if let Some((_, k)) = IMS.iter().find(|(n, _)| *n == name) {
                    set_map(&mut c.im, k, val);
                } else if let Some((key, part)) = ADDRESSES.iter().find_map(|(p, k)| {
                    name.strip_prefix(&format!("{p}Address")).filter(|part| ADDRESS_PARTS.contains(part)).map(|part| (*k, part))
                }) {
                    let a = c.addresses.entry(key.to_owned()).or_default();
                    *address_part_mut(a, part) = val.unwrap_or_default();
                    if a.is_empty() {
                        c.addresses.remove(key);
                    }
                } else {
                    // Yomi names, Alias, WeightedRank, CustomerId, GovernmentId, AccountName, MMS, ...
                    let key = snake(name);
                    match val {
                        Some(v) => {
                            c.extra.insert(key, json!(v));
                        }
                        None => {
                            c.extra.remove(&key);
                        }
                    }
                }
            }
        }
    }
}

fn date_only_field(d: DateTime<Utc>) -> DateTime<Utc> {
    d.date_naive().and_hms_opt(11, 59, 0).unwrap_or_default().and_utc()
}

/// What is stored for an address a client sends: a participant without a display name of its own (the name is the
/// address, as in the echo of `"a@b" <a@b>`) is kept as the bare address.
fn email_input(v: &str) -> String {
    let full = full_email_string(v);
    match (full.rfind(" <"), full.starts_with('"')) {
        (Some(i), true) => {
            let name = full[1..i].trim_matches('"');
            let address = &full[i + 2..full.len() - 1];
            if name.eq_ignore_ascii_case(address) { address.to_owned() } else { v.trim().to_owned() }
        }
        _ => v.trim().to_owned(),
    }
}

// The address of a contact is always listed as `"Display Name" <address>`
// (a name that is already quoted is kept; a participant without a display name is named after its address).
fn full_email_string(stored: &str) -> String {
    let stored = stored.trim();
    if stored.is_empty() {
        return String::new();
    }
    let (name, address) = match (stored.rfind('<'), stored.ends_with('>')) {
        (Some(i), true) => (stored[..i].trim(), stored[i + 1..stored.len() - 1].trim()),
        _ => ("", stored),
    };
    let name = if name.is_empty() { address } else { name };
    if name.starts_with('"') && name.ends_with('"') && name.len() > 1 { format!("{name} <{address}>") } else { format!("\"{name}\" <{address}>") }
}

fn contact_to(c: &Contact, ad: &mut Element) {
    let mut out: Vec<Element> = Vec::new();
    let mut put = |page_ns: &str, name: &str, v: &str| {
        if let Some(tag) = Tag::lookup(page_ns, name)
            && !v.is_empty()
        {
            out.push(Element::text(tag, v));
        }
    };
    // Exchange (lab recording): FileAs is only listed when the contact has one.
    for (name, v) in contact_strings(c) {
        put(if name == "NickName" || name == "ManagerName" { "Contacts2" } else { "Contacts" }, name, v);
    }
    for (name, k) in PHONES {
        let ns = if *name == "CompanyMainPhone" { "Contacts2" } else { "Contacts" };
        put(ns, name, c.phones.get(*k).map_or("", String::as_str));
    }
    for (name, k) in EMAILS {
        put("Contacts", name, &c.emails.get(*k).map(|v| full_email_string(v)).unwrap_or_default());
    }
    for (name, k) in IMS {
        put("Contacts2", name, c.im.get(*k).map_or("", String::as_str));
    }
    for (p, k) in ADDRESSES {
        if let Some(a) = c.addresses.get(*k) {
            for part in ADDRESS_PARTS {
                put("Contacts", &format!("{p}Address{part}"), address_part(a, part));
            }
        }
    }
    for (name, d) in [("Birthday", c.birthday), ("Anniversary", c.anniversary)] {
        if let Some(d) = d {
            put("Contacts", name, &punct_date(d));
        }
    }
    if let Some(p) = &c.picture {
        put("Contacts", "Picture", p);
    }
    for (k, v) in &c.extra {
        let Some(s) = v.as_str() else { continue };
        for ns in ["Contacts", "Contacts2"] {
            if let Some(tag) = Tag::page_tags(if ns == "Contacts" { 1 } else { 12 }).into_iter().find(|t| t.name().is_some_and(|n| snake(n) == *k)) {
                out.push(Element::text(tag, s));
                break;
            }
        }
    }
    out.sort_by_key(|e| (e.tag.page, e.tag.token));
    if !c.categories.is_empty() {
        let at = out.iter().position(|e| e.tag.page == 1 && e.tag.token > co::CATEGORIES.token).unwrap_or(out.len());
        out.insert(at, Element::new(co::CATEGORIES).with_all(c.categories.iter().map(|x| Element::text(co::CATEGORY, x))));
    }
    if !c.children.is_empty() {
        let at = out.iter().position(|e| e.tag.page == 1 && e.tag.token > co::CHILDREN.token).unwrap_or(out.len());
        out.insert(at, Element::new(co::CHILDREN).with_all(c.children.iter().map(|x| Element::text(co::CHILD, x))));
    }
    ad.children.extend(out);
}

// ---------------------------------------------------------------------- calendar

fn cal_flag(el: &Element) -> bool {
    el.as_str().is_some_and(|t| t.trim() == "1")
}

/// The parts of `AirSyncBase:Location`, in the order the lab sends them (name in the stored detail, tag).
const LOCATION_PARTS: [(&str, Tag); 9] = [
    ("Longitude", ab::LONGITUDE),
    ("Street", ab::STREET),
    ("DisplayName", ab::DISPLAY_NAME),
    ("PostalCode", ab::POSTAL_CODE),
    ("Country", ab::COUNTRY),
    ("Annotation", ab::ANNOTATION),
    ("Latitude", ab::LATITUDE),
    ("City", ab::CITY),
    ("State", ab::STATE),
];

fn calendar_from(data: &Element, c: &mut CalendarItem) {
    let mut organizer_name: Option<String> = None;
    let mut organizer_email: Option<String> = None;
    // 16.0 and later: the location arrives as AirSyncBase:Location.
    // Exchange (lab 16.1): an empty Location element clears the location.
    if let Some(l) = data.find(ab::LOCATION) {
        c.location = l.text_of(ab::DISPLAY_NAME).unwrap_or_default().to_owned();
        // Exchange (lab 16.1): the address and coordinates of an entity location are stored and sent back.
        let detail: serde_json::Map<String, Value> = LOCATION_PARTS
            .iter()
            .filter(|(n, _)| *n != "DisplayName")
            .filter_map(|(name, tag)| l.text_of(*tag).filter(|t| !t.is_empty()).map(|t| ((*name).to_owned(), json!(t))))
            .collect();
        if detail.is_empty() {
            c.extra.remove("location_detail");
        } else {
            c.extra.insert("location_detail".into(), Value::Object(detail));
        }
        // The lab answers a cleared location as an empty element (the property exists but is empty).
        if c.location.is_empty() {
            c.extra.insert("location_cleared".into(), json!(true));
        } else {
            c.extra.remove("location_cleared");
        }
    }
    for el in &data.children {
        if el.tag.page != 4 {
            continue;
        }
        let text = text_or_none(el);
        match el.tag {
            t if t == cal::SUBJECT => c.subject = text.unwrap_or_default(),
            t if t == cal::LOCATION => c.location = text.unwrap_or_default(),
            t if t == cal::UID => c.uid = text.unwrap_or_default(),
            t if t == cal::TIME_ZONE => {
                if let Some(blob) = text {
                    apply_time_zone(c, &blob);
                }
            }
            t if t == cal::EXCEPTIONS => exceptions_from(el, c),
            t if t == cal::START_TIME => c.start = date_of(el),
            t if t == cal::END_TIME => c.end = date_of(el),
            t if t == cal::DT_STAMP => c.dtstamp = date_of(el),
            t if t == cal::ALL_DAY_EVENT => c.all_day = cal_flag(el),
            t if t == cal::BUSY_STATUS => c.busy = BusyStatus::from_eas(el.as_i64().unwrap_or(2)),
            t if t == cal::SENSITIVITY => c.sensitivity = Sensitivity::from_eas(el.as_i64().unwrap_or(0)),
            t if t == cal::MEETING_STATUS => c.set_eas_meeting_status(el.as_i64().unwrap_or(0)),
            t if t == cal::REMINDER => c.reminder_minutes = el.as_i64().and_then(|v| u32::try_from(v).ok()),
            t if t == cal::ORGANIZER_NAME => organizer_name = text,
            t if t == cal::ORGANIZER_EMAIL => organizer_email = text,
            t if t == cal::RESPONSE_REQUESTED => c.response_requested = Some(cal_flag(el)),
            t if t == cal::DISALLOW_NEW_TIME_PROPOSAL => c.allow_new_time_proposal = Some(!cal_flag(el)),
            t if t == cal::RESPONSE_TYPE => c.my_response = el.as_i64().map(ResponseStatus::from_eas),
            t if t == cal::CATEGORIES => c.categories = categories_of_el(el),
            t if t == cal::ATTENDEES => {
                c.attendees = el
                    .find_all(cal::ATTENDEE)
                    .map(|a| Attendee {
                        email: a.text_of(cal::EMAIL).unwrap_or("").trim().to_owned(),
                        name: a.text_of(cal::NAME).unwrap_or("").trim().to_owned(),
                        kind: AttendeeKind::from_eas(a.int_of(cal::ATTENDEE_TYPE).unwrap_or(1)),
                        response: ResponseStatus::from_eas(a.int_of(cal::ATTENDEE_STATUS).unwrap_or(0)),
                    })
                    .collect();
            }
            t if t == cal::RECURRENCE => {
                c.recurrence = recurrence_from(el, &CAL_REC);
                if c.recurrence.is_none() {
                    c.exceptions.clear();
                    c.deleted_occurrences.clear();
                }
            }
            _ => {}
        }
    }
    if organizer_name.is_some() || organizer_email.is_some() {
        let mut o = c.organizer.take().unwrap_or_default();
        if let Some(n) = organizer_name {
            o.name = n;
        }
        if let Some(e) = organizer_email {
            o.email = e;
        }
        c.organizer = Some(o);
    }
    // Exchange (lab 14.1): an all-day flag on a span that is not a whole number of days (a 1 hour appointment) is
    // not kept.
    if c.all_day
        && let (Some(st), Some(en)) = (c.start, c.end)
        && (en <= st || (en - st).num_seconds() % 86400 != 0)
    {
        c.all_day = false;
    }
    move_to_first_occurrence(c);
}

/// A recurring appointment starts at its first occurrence: when the pattern does not match the start date the start
/// and end move to the first date that does (lab: a weekly Monday series sent with a Tuesday start begins the next Monday).
// Exchange (lab): the calendar item's recurrence is normalised on save; the first occurrence becomes StartTime/EndTime.
fn move_to_first_occurrence(c: &mut CalendarItem) {
    let (Some(r), Some(start)) = (&c.recurrence, c.start) else { return };
    if c.all_day {
        return;
    }
    let zone = ex_cal::tz::Zone::for_item(c);
    let local = zone.to_local(start);
    let rule = ex_cal::recur::rule_from_pim(r);
    let Some(first) = rule.iter_local(local, None).next() else { return };
    if first != local {
        let shifted = zone.local_to_utc(first);
        if let Some(end) = c.end {
            c.end = Some(end + (shifted - start));
        }
        c.start = Some(shifted);
    }
}

fn exceptions_from(list: &Element, c: &mut CalendarItem) {
    for e in list.find_all(cal::EXCEPTION) {
        let Some(original) = e.find(cal::EXCEPTION_START_TIME).and_then(date_of) else { continue };
        let old = c.exceptions.iter().find(|x| x.original_start == Some(original)).map(|x| (x.reply_time, x.created, x.modified));
        c.exceptions.retain(|x| x.original_start != Some(original));
        if e.find(cal::DELETED).is_some_and(cal_flag) {
            if !c.deleted_occurrences.contains(&original) {
                c.deleted_occurrences.push(original);
            }
            continue;
        }
        c.deleted_occurrences.retain(|d| *d != original);
        let mut x = ex_pim::CalendarException { original_start: Some(original), start: Some(original), end: c.end, ..Default::default() };
        for el in &e.children {
            let text = text_or_none(el);
            match el.tag {
                t if t == cal::SUBJECT => x.subject = text.unwrap_or_default(),
                t if t == cal::LOCATION => x.location = text.unwrap_or_default(),
                t if t == cal::START_TIME => x.start = date_of(el).or(x.start),
                t if t == cal::END_TIME => x.end = date_of(el).or(x.end),
                t if t == cal::ALL_DAY_EVENT => x.all_day = cal_flag(el),
                t if t == cal::BUSY_STATUS => x.busy = BusyStatus::from_eas(el.as_i64().unwrap_or(2)),
                t if t == cal::SENSITIVITY => x.sensitivity = Sensitivity::from_eas(el.as_i64().unwrap_or(0)),
                t if t == cal::REMINDER => x.reminder_minutes = el.as_i64().and_then(|v| u32::try_from(v).ok()),
                t if t == cal::CATEGORIES => x.categories = categories_of_el(el),
                t if t == ab::BODY => x.body = body_from(e).flatten(),
                _ => {}
            }
        }
        if let Some((reply, created, modified)) = old {
            x.reply_time = reply;
            x.created = created;
            x.modified = modified.map(|_| Utc::now());
        }
        c.exceptions.push(x);
    }
}

fn exceptions_to(c: &CalendarItem, html_ok: bool, version: u16, item_id: i64) -> Element {
    let mut list = Element::new(cal::EXCEPTIONS);
    let mut deleted: Vec<DateTime<Utc>> = c.deleted_occurrences.clone();
    deleted.sort();
    let sixteen = version >= 160;
    let start_tag = if sixteen { ab::INSTANCE_ID } else { cal::EXCEPTION_START_TIME };
    for d in deleted {
        list.push(Element::new(cal::EXCEPTION).with(Element::text(cal::DELETED, 1)).with(Element::text(start_tag, compact_date(d))));
    }
    for x in &c.exceptions {
        let Some(original) = x.original_start else { continue };
        let mut e = Element::new(cal::EXCEPTION);
        if sixteen {
            e.push(Element::text(ab::INSTANCE_ID, compact_date(original)));
        }
        if let Some(t) = if sixteen { x.modified } else { x.created } {
            e.push(Element::text(cal::DT_STAMP, compact_date(t)));
        }
        if let Some(s) = x.start {
            e.push(Element::text(cal::START_TIME, compact_date(s)));
        }
        if !x.subject.is_empty() {
            e.push(Element::text(cal::SUBJECT, &x.subject));
        }
        // Exchange (lab): the 16.x entity exception always carries a location (the series' when it has none of its own);
        // before 16.0 only an exception's own location is sent.
        let location = if x.location.is_empty() && sixteen { c.location.as_str() } else { x.location.as_str() };
        if !location.is_empty() {
            if sixteen {
                e.push(Element::new(ab::LOCATION).with(Element::text(ab::DISPLAY_NAME, location)));
            } else {
                e.push(Element::text(cal::LOCATION, &x.location));
            }
        }
        if let Some(s) = x.end {
            e.push(Element::text(cal::END_TIME, compact_date(s)));
        }
        if let Some(b) = x.body.as_ref().filter(|b| !b.text.is_empty()) {
            e.push(body_element(Some(b), html_ok));
        }
        if !x.categories.is_empty() {
            e.push(Element::new(cal::CATEGORIES).with_all(x.categories.iter().map(|k| Element::text(cal::CATEGORY, k))));
        } else if !sixteen {
            e.push(Element::new(cal::CATEGORIES));
        }
        if x.sensitivity != c.sensitivity {
            e.push(Element::text(cal::SENSITIVITY, x.sensitivity.eas()));
        }
        if !sixteen {
            e.push(Element::text(cal::EXCEPTION_START_TIME, compact_date(original)));
        }
        // Exchange (lab): like Sensitivity and AllDayEvent, an exception's BusyStatus is only sent when it differs from the series'.
        if x.busy != c.busy {
            e.push(Element::text(cal::BUSY_STATUS, x.busy.eas()));
        }
        if x.all_day != c.all_day {
            e.push(Element::text(cal::ALL_DAY_EVENT, i32::from(x.all_day)));
        }
        if let Some(r) = x.reminder_minutes {
            e.push(Element::text(cal::REMINDER, r));
        }
        let reply = x.reply_time.filter(|_| version >= 140).map(|t| Element::text(cal::APPOINTMENT_REPLY_TIME, compact_date(t)));
        if sixteen {
            e.push(Element::text(cal::MEETING_STATUS, 0));
            if let Some(r) = reply {
                e.push(r);
            }
        } else if version >= 141 {
            if let Some(r) = reply {
                e.push(r);
            }
            e.push(Element::new(cal::ONLINE_MEETING_CONF_LINK));
            e.push(Element::new(cal::ONLINE_MEETING_EXTERNAL_LINK));
        }
        // The 16.x Exception schema ends with the attachments (ExceptionPrototypeSchemaState, EntityAttachmentsProperty).
        if sixteen
            && let Some(at) = x.original_start
            && let Some(atts) = calatt::attachments_element(calatt::effective(c, Some(x)), &calatt::event_id(item_id, Some(at)))
        {
            e.push(atts);
        }
        list.push(e);
    }
    list
}

fn calendar_to(c: &CalendarItem, ad: &mut Element, html_ok: bool, version: u16, item_id: i64) {
    let d = |v: Option<DateTime<Utc>>| v.map(compact_date);
    let blob = time_zone_blob(c);
    ad.push(Element::text(cal::TIME_ZONE, blob));
    ad.push(Element::text(cal::ALL_DAY_EVENT, i32::from(c.all_day)));
    ad.push(Element::text(cal::BUSY_STATUS, c.busy.eas()));
    if let Some(v) = d(c.dtstamp).or_else(|| d(c.start)) {
        ad.push(Element::text(cal::DT_STAMP, v));
    }
    if let Some(v) = d(c.end) {
        ad.push(Element::text(cal::END_TIME, v));
    }
    if c.recurrence.is_some() && (!c.exceptions.is_empty() || !c.deleted_occurrences.is_empty()) {
        ad.push(exceptions_to(c, html_ok, version, item_id));
    }
    if !c.location.is_empty() {
        if version >= 160 {
            // From 16.0 the location is AirSyncBase:Location (AirSyncEnhancedLocationProperty).
            let mut l = Element::new(ab::LOCATION);
            let detail = c.extra.get("location_detail").and_then(Value::as_object);
            // Exchange (lab 16.1): the order of the entity location's properties, DisplayName in the middle.
            for (name, tag) in LOCATION_PARTS {
                if name == "DisplayName" {
                    l.push(Element::text(tag, &c.location));
                } else if let Some(t) = detail.and_then(|d| d.get(name)).and_then(Value::as_str) {
                    l.push(Element::text(tag, t));
                }
            }
            ad.push(l);
        } else {
            ad.push(Element::text(cal::LOCATION, &c.location));
        }
    } else if version >= 160 && c.extra.get("location_cleared").and_then(Value::as_bool) == Some(true) {
        ad.push(Element::new(ab::LOCATION));
    }
    ad.push(Element::text(cal::MEETING_STATUS, c.eas_meeting_status()));
    if let Some(o) = &c.organizer {
        if !o.name.is_empty() {
            ad.push(Element::text(cal::ORGANIZER_NAME, &o.name));
        }
        if !o.email.is_empty() {
            ad.push(Element::text(cal::ORGANIZER_EMAIL, &o.email));
        }
    }
    if let Some(r) = &c.recurrence {
        // The end date of the range (a local date) plus the start's time of day,
        // converted to UTC.
        let until = match &r.range {
            RecurrenceRange::Until { date } => {
                use ex_cal::tz::Zone;
                let zone = Zone::for_item(c);
                let start_time = c.start.map_or(date.naive_utc().time(), |s| zone.to_local(s).time());
                Some(compact_date(zone.local_to_utc(zone.to_local(*date).date().and_time(start_time))))
            }
            _ => None,
        };
        ad.push(recurrence_to(cal::RECURRENCE, r, &RecOut { version, until, task: None, t: &CAL_REC }));
    }
    match c.reminder_minutes {
        Some(v) => ad.push(Element::text(cal::REMINDER, v)),
        None if version >= 141 => ad.push(Element::new(cal::REMINDER)),
        None => {}
    }
    ad.push(Element::text(cal::SENSITIVITY, c.sensitivity.eas()));
    if !c.subject.is_empty() {
        ad.push(Element::text(cal::SUBJECT, &c.subject));
    }
    if let Some(v) = d(c.start) {
        ad.push(Element::text(cal::START_TIME, v));
    }
    if !c.uid.is_empty() {
        ad.push(Element::text(cal::UID, &c.uid));
    }
    if !c.attendees.is_empty() {
        let mut list = Element::new(cal::ATTENDEES);
        for a in &c.attendees {
            let shown = if a.response == ResponseStatus::NotResponded { 0 } else { a.response.eas() };
            list.push(
                Element::new(cal::ATTENDEE)
                    .with(Element::text(cal::EMAIL, &a.email))
                    .with(Element::text(cal::NAME, if a.name.is_empty() { &a.email } else { &a.name }))
                    .with_all(
                        // Exchange (lab 16.1): an attendee who has not answered is 0 (unknown). AirSyncExtendedAttendeesProperty - the status goes to the organizer, and from 16.1 on to
                        // everybody for whom one is recorded.
                        (!c.is_received || (version >= 161 && shown != 0)).then(|| Element::text(cal::ATTENDEE_STATUS, shown)),
                    )
                    .with(Element::text(cal::ATTENDEE_TYPE, a.kind.eas())),
            );
        }
        ad.push(list);
    }
    if !c.categories.is_empty() {
        ad.push(Element::new(cal::CATEGORIES).with_all(c.categories.iter().map(|x| Element::text(cal::CATEGORY, x))));
    }
    // These four exist from 14.0 on; ResponseRequested defaults to true (XsoBooleanProperty nodelete).
    if version >= 140 {
        if let Some(v) = c.allow_new_time_proposal {
            ad.push(Element::text(cal::DISALLOW_NEW_TIME_PROPOSAL, i32::from(!v)));
        }
        ad.push(Element::text(cal::RESPONSE_REQUESTED, i32::from(c.response_requested.unwrap_or(true))));
        if let (Some(t), Some(ResponseStatus::Accepted | ResponseStatus::Tentative | ResponseStatus::Declined)) = (c.reply_time, c.my_response) {
            ad.push(Element::text(cal::APPOINTMENT_REPLY_TIME, compact_date(t)));
        }
        if let Some(r) = c.my_response {
            ad.push(Element::text(cal::RESPONSE_TYPE, r.eas()));
        }
    }
    // Only the 16.0 / 16.1 Calendar schemas list Attachments (EntityAttachmentsProperty); the FileReference is
    // `16:E:<event id>:<attachment id>`.
    if version >= 160
        && let Some(atts) = calatt::attachments_element(&c.attachments, &calatt::event_id(item_id, None))
    {
        ad.push(atts);
    }
}

// ---------------------------------------------------------------------- tasks

fn task_from(data: &Element, t: &mut Task) {
    let mut start: Option<Option<DateTime<Utc>>> = None;
    let mut due: Option<Option<DateTime<Utc>>> = None;
    let mut local_start: Option<Option<DateTime<Utc>>> = None;
    let mut local_due: Option<Option<DateTime<Utc>>> = None;
    let mut reminder_set: Option<bool> = None;
    for el in &data.children {
        if el.tag.page != 9 {
            continue;
        }
        match el.tag {
            x if x == tasks::SUBJECT => t.subject = text_or_none(el).unwrap_or_default(),
            x if x == tasks::IMPORTANCE => t.importance = Importance::from_eas(el.as_i64().unwrap_or(1)),
            x if x == tasks::SENSITIVITY => t.sensitivity = Sensitivity::from_eas(el.as_i64().unwrap_or(0)),
            x if x == tasks::COMPLETE => t.complete = cal_flag(el),
            x if x == tasks::DATE_COMPLETED => t.completed_at = date_of(el),
            x if x == tasks::UTC_START_DATE => start = Some(date_of(el)),
            x if x == tasks::START_DATE => local_start = Some(date_of(el)),
            x if x == tasks::UTC_DUE_DATE => due = Some(date_of(el)),
            x if x == tasks::DUE_DATE => local_due = Some(date_of(el)),
            x if x == tasks::REMINDER_SET => reminder_set = Some(cal_flag(el)),
            x if x == tasks::REMINDER_TIME => t.reminder = date_of(el),
            x if x == tasks::CATEGORIES => t.categories = categories_of_el(el),
            x if x == tasks::RECURRENCE => {
                t.recurrence = recurrence_from(el, &TASK_REC);
                t.regenerate = el.find(tasks::REGENERATE).is_some_and(cal_flag);
            }
            _ => {}
        }
    }
    let keep = |t: &mut Task, key: &str, v: Option<Option<DateTime<Utc>>>| match v {
        Some(Some(d)) => {
            t.extra.insert(key.into(), json!(compact_date(d)));
        }
        Some(None) => {
            t.extra.remove(key);
        }
        None => {}
    };
    keep(t, "local_start_date", local_start);
    keep(t, "local_due_date", local_due);
    if let Some(s) = start.or(local_start) {
        t.start = s;
    }
    if let Some(d) = due.or(local_due) {
        t.due = d;
    }
    if let Some(r) = reminder_set {
        t.extra.insert("reminder_set".into(), json!(r));
        if !r {
            t.reminder = None;
        }
    }
}

/// The date part of a stored local task date, or of the UTC date when the item has none (created elsewhere).
fn task_local_date(t: &Task, key: &str, utc: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    t.extra.get(key).and_then(Value::as_str).and_then(parse_date).or_else(|| utc.map(|u| u.date_naive().and_time(chrono::NaiveTime::MIN).and_utc()))
}

// The Tasks prototype schema (PrototypeSchemasV141/TasksPrototypeSchemaState): Body, Subject, Importance,
// Categories, UtcStartDate/StartDate/UtcDueDate/DueDate, Recurrence, Complete/DateCompleted, Sensitivity,
// ReminderTime, ReminderSet; the task dates are written as AirSyncDateFormat.Punctuate (yyyy-MM-ddTHH:mm:ss.fffZ).
fn task_to(t: &Task, ad: &mut Element, version: u16) {
    let d = |v: Option<DateTime<Utc>>| v.map(punct_date);
    if !t.subject.is_empty() {
        ad.push(Element::text(tasks::SUBJECT, &t.subject));
    }
    ad.push(Element::text(tasks::IMPORTANCE, t.importance.eas()));
    if !t.categories.is_empty() {
        ad.push(Element::new(tasks::CATEGORIES).with_all(t.categories.iter().map(|x| Element::text(tasks::CATEGORY, x))));
    }
    if let Some(v) = d(t.start) {
        ad.push(Element::text(tasks::UTC_START_DATE, v));
        ad.push(Element::text(tasks::START_DATE, d(task_local_date(t, "local_start_date", t.start)).unwrap_or_default()));
    }
    if let Some(v) = d(t.due) {
        ad.push(Element::text(tasks::UTC_DUE_DATE, v));
        ad.push(Element::text(tasks::DUE_DATE, d(task_local_date(t, "local_due_date", t.due)).unwrap_or_default()));
    }
    if let Some(r) = &t.recurrence {
        let mut start = task_local_date(t, "local_start_date", t.start);
        if let (false, true, Some(s)) = (t.regenerate, matches!(r.range, RecurrenceRange::Count { .. } | RecurrenceRange::Until { .. }), start) {
            let first = ex_cal::recur::pim::rule_from_pim(r).iter_local(s.naive_utc(), None).next();
            start = first.map(|f| f.date().and_time(chrono::NaiveTime::MIN).and_utc()).or(start);
        }
        let start = d(start);
        let until = match &r.range {
            RecurrenceRange::Until { date } => Some(punct_date(*date)),
            _ => None,
        };
        ad.push(recurrence_to(tasks::RECURRENCE, r, &RecOut { version, until, task: Some((start, t.regenerate)), t: &TASK_REC }));
    }
    ad.push(Element::text(tasks::COMPLETE, i32::from(t.complete)));
    if let Some(v) = d(t.completed_at) {
        ad.push(Element::text(tasks::DATE_COMPLETED, v));
    }
    ad.push(Element::text(tasks::SENSITIVITY, t.sensitivity.eas()));
    if let Some(v) = d(t.reminder) {
        ad.push(Element::text(tasks::REMINDER_TIME, v));
    }
    // ReminderIsSet exists on a task that has a reminder, was told so by the client, or was completed (which clears it).
    let explicit = t.extra.get("reminder_set").and_then(Value::as_bool);
    if t.reminder.is_some() || explicit.is_some() || t.complete {
        ad.push(Element::text(tasks::REMINDER_SET, i32::from(t.reminder.is_some() && explicit != Some(false))));
    }
}

// ---------------------------------------------------------------------- notes

fn note_from(data: &Element, n: &mut Note) {
    for el in &data.children {
        if el.tag.page != 23 {
            continue;
        }
        match el.tag {
            x if x == notes::SUBJECT => n.subject = text_or_none(el).unwrap_or_default(),
            x if x == notes::LAST_MODIFIED_DATE => n.last_modified = date_of(el),
            x if x == notes::CATEGORIES => n.categories = categories_of_el(el),
            x if x == notes::MESSAGE_CLASS => {
                if let Some(v) = text_or_none(el) {
                    n.extra.insert("message_class".into(), json!(v));
                }
            }
            _ => {}
        }
    }
}

fn note_to(n: &Note, ad: &mut Element, modified: DateTime<Utc>) {
    if !n.subject.is_empty() {
        ad.push(Element::text(notes::SUBJECT, &n.subject));
    }
    let class = n.extra.get("message_class").and_then(Value::as_str).unwrap_or(ex_pim::CLASS_NOTE);
    ad.push(Element::text(notes::MESSAGE_CLASS, class));
    ad.push(Element::text(notes::LAST_MODIFIED_DATE, compact_date(n.last_modified.unwrap_or(modified))));
    if !n.categories.is_empty() {
        ad.push(Element::new(notes::CATEGORIES).with_all(n.categories.iter().map(|x| Element::text(notes::CATEGORY, x))));
    }
}

// ---------------------------------------------------------------------- validation

fn compact_ok(s: &str) -> bool {
    chrono::NaiveDateTime::parse_from_str(s.trim(), "%Y%m%dT%H%M%SZ").is_ok()
}

fn punct_ok(s: &str) -> bool {
    let s = s.trim();
    s.ends_with('Z') && chrono::NaiveDateTime::parse_from_str(s.trim_end_matches('Z'), "%Y-%m-%dT%H:%M:%S%.f").is_ok()
}

/// Is the `ApplicationData` of an Add or Change acceptable for the class and protocol version? Exchange answers
/// Status 6 (conversion error) when the AirSync property classes refuse a value; the rules below are the ones
/// observed on the lab (analysis/live/eas-pim-reject.txt) and found in the property classes.
pub fn client_data_valid(class: Class, version: u16, data: &Element, is_add: bool) -> bool {
    if crate::ghost::empty_scalar(class, version, data) || data.find(ab::BODY).is_some_and(|b| b.children.is_empty() && b.text.is_none()) {
        return false;
    }
    // Exchange (lab): a property sent twice in one ApplicationData is a conversion error.
    if data.children.iter().enumerate().any(|(i, e)| data.children[..i].iter().any(|p| p.tag == e.tag)) {
        return false;
    }
    if class == Class::Notes && !is_add && data.find(notes::MESSAGE_CLASS).is_none() {
        return false;
    }
    client_data_valid_typed(class, version, data, is_add)
}

fn client_data_valid_typed(class: Class, version: u16, data: &Element, is_add: bool) -> bool {
    match class {
        Class::Calendar => {
            let date = |t: Tag| data.text_of(t).map(compact_ok);
            if [cal::START_TIME, cal::END_TIME, cal::DT_STAMP].iter().any(|t| date(*t) == Some(false)) {
                return false;
            }
            if version >= 160 && (data.find(cal::UID).is_some() || data.find(cal::DT_STAMP).is_some() || data.find(cal::EXCEPTIONS).is_some()) {
                return false;
            }
            if version < 160 && data.find(cal::CLIENT_UID).is_some() {
                return false;
            }
            if version >= 160 && data.find(ab::BODY).is_some_and(|b| b.find(ab::ESTIMATED_DATA_SIZE).is_some()) {
                return false;
            }
            // EventDataProvider.ValidateChanges (EnforceMidnightTime): 16.x calendars are entity based.
            if version >= 160 && data.int_of(cal::ALL_DAY_EVENT) == Some(1) {
                let midnight = |t: Tag| data.text_of(t).and_then(parse_date).is_none_or(|d| d.time() == chrono::NaiveTime::MIN);
                if data.find(cal::TIME_ZONE).is_some() || !midnight(cal::START_TIME) || !midnight(cal::END_TIME) {
                    return false;
                }
            }
            if is_add && data.find(cal::END_TIME).is_none() {
                return false;
            }
            if let (Some(s), Some(e)) = (data.text_of(cal::START_TIME).and_then(parse_date), data.text_of(cal::END_TIME).and_then(parse_date))
                && e < s
            {
                return false;
            }
            data.int_of(cal::BUSY_STATUS).is_none_or(|v| (0..=4).contains(&v)) && data.int_of(cal::SENSITIVITY).is_none_or(|v| (0..=3).contains(&v))
        }
        Class::Tasks => {
            let all = [tasks::START_DATE, tasks::UTC_START_DATE, tasks::DUE_DATE, tasks::UTC_DUE_DATE, tasks::DATE_COMPLETED, tasks::REMINDER_TIME];
            if all.iter().any(|t| data.text_of(*t).is_some_and(|v| !punct_ok(v))) {
                return false;
            }
            let has = |t: Tag| data.find(t).is_some_and(|e| e.as_str().is_some_and(|v| !v.trim().is_empty()));
            if has(tasks::START_DATE) != has(tasks::UTC_START_DATE) || has(tasks::DUE_DATE) != has(tasks::UTC_DUE_DATE) {
                return false;
            }
            let (s, d) = (data.text_of(tasks::UTC_START_DATE).and_then(parse_date), data.text_of(tasks::UTC_DUE_DATE).and_then(parse_date));
            if let (Some(s), Some(d)) = (s, d)
                && s > d
            {
                return false;
            }
            let complete = data.find(tasks::COMPLETE).map(cal_flag);
            if (complete == Some(true)) != has(tasks::DATE_COMPLETED) && (complete.is_some() || has(tasks::DATE_COMPLETED)) {
                return false;
            }
            if let Some(r) = data.find(tasks::RECURRENCE)
                && r.find(tasks::REGENERATE).is_some_and(cal_flag)
                && [tasks::DAY_OF_WEEK, tasks::DAY_OF_MONTH, tasks::WEEK_OF_MONTH, tasks::MONTH_OF_YEAR, tasks::CALENDAR_TYPE, tasks::IS_LEAP_MONTH].iter().any(|t| r.find(*t).is_some())
            {
                return false;
            }
            true
        }
        Class::Contacts => {
            for el in &data.children {
                match el.tag.name() {
                    Some("Birthday" | "Anniversary") if el.tag.page == 1 && el.as_str().is_some_and(|v| !v.trim().is_empty() && !punct_ok(v)) => return false,
                    Some("Alias" | "WeightedRank") if el.tag.page == 1 => return false,
                    Some("Picture") if el.tag.page == 1 => {
                        use base64::Engine;
                        if el.as_str().is_some_and(|v| !v.is_empty() && base64::engine::general_purpose::STANDARD.decode(v.trim()).is_err()) {
                            return false;
                        }
                    }
                    _ => {}
                }
            }
            true
        }
        _ => true,
    }
}

// ---------------------------------------------------------------------- client -> store

/// Converts a client `ApplicationData` into (subject, properties), merged over `existing` for changes.
pub fn from_app_data(class: Class, data: &Element, existing: Option<&Value>) -> (String, Value) {
    let empty = json!({});
    let base = existing.unwrap_or(&empty);
    let body = body_from(data);
    match class {
        Class::Calendar => {
            let mut c = CalendarItem::from_props(base);
            calendar_from(data, &mut c);
            if let Some(b) = body {
                c.body = b;
            }
            (c.subject.clone(), c.to_props())
        }
        Class::Contacts => {
            let mut c = Contact::from_props(base);
            contact_from(data, &mut c);
            if let Some(b) = body {
                c.body = b;
            }
            (c.display(), c.to_props())
        }
        Class::Tasks => {
            let mut t = Task::from_props(base);
            let was_complete = t.complete;
            task_from(data, &mut t);
            // Exchange (lab): completing a task in a Change turns its reminder off (XsoTaskStateProperty).
            if existing.is_some() && !was_complete && t.complete {
                t.extra.insert("reminder_set".into(), json!(false));
            }
            if let Some(b) = body {
                t.body = b;
            }
            (t.subject.clone(), t.to_props())
        }
        Class::Notes => {
            let mut n = Note::from_props(base);
            note_from(data, &mut n);
            if let Some(b) = body {
                n.body = b;
            }
            (n.subject.clone(), n.to_props())
        }
        Class::Email => (String::new(), base.clone()),
    }
}

/// Categories of a stored PIM item.
pub fn categories(class: Class, props: &Value) -> Vec<String> {
    match class {
        Class::Calendar => CalendarItem::from_props(props).categories,
        Class::Contacts => Contact::from_props(props).categories,
        Class::Tasks => Task::from_props(props).categories,
        Class::Notes => Note::from_props(props).categories,
        Class::Email => Vec::new(),
    }
}

pub fn new_item(class: Class, data: &Element) -> NewItem {
    let (subject, mut props) = from_app_data(class, data, None);
    if class == Class::Calendar {
        let mut c = CalendarItem::from_props(&props);
        if c.uid.is_empty() {
            // Exchange (lab): a server-assigned UID is the hex of a GlobalObjectId.
            c.uid = ex_cal::goid::GlobalObjectId::new_random(chrono::Utc::now()).uid();
        }
        props = c.to_props();
    }
    let keywords = categories(class, &props);
    NewItem { item_class: item_class(class).to_owned(), subject, props, flags: Default::default(), keywords }
}

// ---------------------------------------------------------------------- store -> client

/// Order of the properties of an item as the AirSync prototype schemas list them (PrototypeSchemasV120 ... V161,
/// `AB:` is AirSyncBase), which is the order Exchange writes them in.
fn schema_names(class: Class, version: u16) -> &'static [&'static str] {
    const CAL12: &[&str] = &[
        "TimeZone", "DtStamp", "StartTime", "Subject", "UID", "OrganizerName", "OrganizerEmail", "Attendees", "Location", "EndTime",
        "Recurrence", "AB:Body", "Categories", "Sensitivity", "BusyStatus", "AllDayEvent", "Reminder", "Exceptions", "MeetingStatus",
        "AB:NativeBodyType",
    ];
    const CAL14: &[&str] = &[
        "TimeZone", "DtStamp", "StartTime", "Subject", "UID", "OrganizerName", "OrganizerEmail", "Attendees", "Location", "EndTime",
        "Recurrence", "AB:Body", "Categories", "Sensitivity", "BusyStatus", "AllDayEvent", "Reminder", "Exceptions", "MeetingStatus",
        "AB:NativeBodyType", "DisallowNewTimeProposal", "ResponseRequested", "AppointmentReplyTime", "ResponseType",
        "OnlineMeetingConfLink", "OnlineMeetingExternalLink",
    ];
    const CAL16: &[&str] = &[
        "AB:InstanceId", "AllDayEvent", "TimeZone", "DtStamp", "StartTime", "Subject", "UID", "ClientUid", "OrganizerName", "OrganizerEmail",
        "Attendees", "AB:Location", "EndTime", "Recurrence", "AB:Body", "Categories", "Sensitivity", "BusyStatus", "Reminder",
        "Exceptions", "MeetingStatus", "AB:NativeBodyType", "DisallowNewTimeProposal", "ResponseRequested", "AppointmentReplyTime",
        "ResponseType", "OnlineMeetingConfLink", "OnlineMeetingExternalLink", "AB:Attachments",
    ];
    const CONTACT: &[&str] = &[
        "Anniversary", "Birthday", "AB:Body", "WebPage", "Children", "BusinessAddressCountry", "Department", "Email1Address", "Email2Address",
        "Email3Address", "BusinessFaxNumber", "FileAs", "FirstName", "HomeAddressCity", "HomeAddressCountry", "HomeFaxNumber",
        "HomePhoneNumber", "Home2PhoneNumber", "HomeAddressPostalCode", "HomeAddressState", "HomeAddressStreet", "BusinessAddressCity",
        "MiddleName", "MobilePhoneNumber", "Suffix", "CompanyName", "OtherAddressCity", "OtherAddressCountry", "CarPhoneNumber",
        "OtherAddressPostalCode", "OtherAddressState", "OtherAddressStreet", "PagerNumber", "Title", "BusinessAddressPostalCode",
        "AssistantName", "AssistantPhoneNumber", "LastName", "Spouse", "BusinessAddressState", "BusinessAddressStreet",
        "BusinessPhoneNumber", "Business2PhoneNumber", "JobTitle", "YomiFirstName", "YomiLastName", "YomiCompanyName", "OfficeLocation",
        "RadioPhoneNumber", "Categories", "Picture", "CustomerId", "GovernmentId", "IMAddress", "ManagerName", "CompanyMainPhone",
        "AccountName", "NickName", "MMS", "IMAddress2", "IMAddress3", "AB:NativeBodyType",
    ];
    match class {
        Class::Calendar if version >= 160 => CAL16,
        Class::Calendar if version >= 140 => CAL14,
        Class::Calendar => CAL12,
        Class::Contacts => CONTACT,
        _ => &[],
    }
}

/// Puts the children of `ad` in schema order (what is not in the schema keeps its place at the end).
fn sort_by_schema(ad: &mut Element, class: Class, version: u16) {
    let ns = match class {
        Class::Calendar => "Calendar",
        Class::Contacts => "Contacts",
        _ => return,
    };
    let rank: Vec<Option<Tag>> = schema_names(class, version)
        .iter()
        .map(|n| match n.strip_prefix("AB:") {
            Some(n) => Tag::lookup("AirSyncBase", n),
            None => Tag::lookup(ns, n).or_else(|| Tag::lookup("Contacts2", n)),
        })
        .collect();
    ad.children.sort_by_key(|e| rank.iter().position(|t| *t == Some(e.tag)).unwrap_or(usize::MAX));
}

/// `html_ok`: the client's body preferences include HTML.
#[cfg(test)]
pub fn to_app_data(class: Class, item: &Item, html_ok: bool) -> Element {
    to_app_data_for(class, item, html_ok, 141, None)
}

/// As [`to_app_data`] for protocol `version` (14.1 is 141) and the mailbox owner (name, address), who is the
/// organizer of every appointment that was not received.
#[cfg(test)]
pub fn to_app_data_for(class: Class, item: &Item, html_ok: bool, version: u16, owner: Option<(&str, &str)>) -> Element {
    to_app_data_with(class, item, html_ok, None, version, owner, item.received_at)
}

/// The `AirSyncBase:Body` of a calendar, contact, task or note: the same selection and truncation as a message body
/// (BodyPreference, TruncationSize, AllOrNone, a request without preferences is announced as Truncated).
// The body property class is the same for every item class.
fn options_body(b: Option<&Body>, opts: &crate::email::Options, version: u16, entity: bool) -> Element {
    let (ctype, text) = match b {
        Some(b) if b.kind == BodyKind::Html => ("html", b.text.as_str()),
        Some(b) => ("plain", b.text.as_str()),
        None => ("plain", ""),
    };
    let raw = format!("MIME-Version: 1.0\r\nContent-Type: text/{ctype}; charset=utf-8\r\n\r\n{text}").into_bytes();
    let mut o = opts.clone();
    o.mime_support = 0;
    o.prefs.retain(|p| p.typ != 4);
    let mut e = match mail_parser::MessageParser::default().parse(&raw) {
        Some(msg) => crate::email::body_element(&msg, &raw, &o, None),
        None => body_element(b, true),
    };
    // Exchange (lab): the text -> HTML conversion of an item without a body (or a blank one) puts a no-break space in the
    // PlainText block.
    const META: &str = "<meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">\r\n";
    let fix = |e: &mut Element, f: &dyn Fn(&str) -> String| {
        if let Some(d) = e.find(ab::DATA).and_then(|d| d.text.clone()) {
            let fixed = f(&d);
            for c in e.children.iter_mut() {
                if c.tag == ab::DATA {
                    *c = Element::text(ab::DATA, &fixed);
                } else if c.tag == ab::ESTIMATED_DATA_SIZE {
                    *c = Element::text(ab::ESTIMATED_DATA_SIZE, fixed.len());
                }
            }
        }
    };
    if e.int_of(ab::TYPE) == Some(2) && text.is_empty() {
        fix(&mut e, &|d| d.replacen("<div class=\"PlainText\"></div>", "<div class=\"PlainText\">&nbsp;</div>", 1));
    }
    if entity && e.int_of(ab::TYPE) == Some(2) {
        if b.is_some_and(|b| b.kind == BodyKind::Html) {
            // Exchange (lab 16.1): an entity-based appointment's HTML body carries a second, charset-less meta element that
            // names the charset of the stored body (us-ascii) when the client's HTML had none.
            if !text.to_ascii_lowercase().contains("charset") {
                fix(&mut e, &|d| if d.contains(META) { d.replacen(META, &format!("{META}<meta content=\"text/html; charset=us-ascii\">\r\n"), 1) } else { d.to_owned() });
            }
        } else {
            // Exchange (lab 16.1): a text body converted for an entity-based appointment has no Content-Type meta element.
            fix(&mut e, &|d| d.replacen(META, "", 1));
        }
    }
    // Exchange (lab): from 16.0 a cut plain text body of an entity-based item (calendar only, `PrototypeSchemasV160/
    // CalendarPrototypeSchemaState`) reports its size in characters; contacts, tasks, notes and 14.x say UTF-16 bytes.
    if entity && version >= 160 && e.int_of(ab::TYPE) == Some(1) && e.find(ab::TRUNCATED).is_some() {
        let units = text.encode_utf16().count();
        for c in e.children.iter_mut().filter(|c| c.tag == ab::ESTIMATED_DATA_SIZE) {
            *c = Element::text(ab::ESTIMATED_DATA_SIZE, units);
        }
    }
    e
}

/// The stored modification time of an item (`PidTagLastModificationTime`), the delivery time when it cannot be read.
pub async fn modified_time(store: &ex_store::Store, account_id: i64, item: &Item) -> DateTime<Utc> {
    store.item_times(account_id, item.id).await.map_or(item.received_at, |t| t.modified)
}

/// As [`to_app_data_for`], with the collection's Options deciding the body; `modified` is the item's modification time
/// (see [`modified_time`]; only notes show it).
pub fn to_app_data_with(class: Class, item: &Item, html_ok: bool, opts: Option<&crate::email::Options>, version: u16, owner: Option<(&str, &str)>, modified: DateTime<Utc>) -> Element {
    let mut ad = Element::new(airsync::APPLICATION_DATA);
    let (body, native) = match class {
        Class::Calendar => {
            let mut c = CalendarItem::from_props(&item.props);
            // The organizer, response type and "response requested" of an appointment come from the
            // item (SentRepresenting*, ResponseType, IsResponseRequested), which Exchange sets when it creates one.
            if !c.is_received {
                if let (None, Some((name, email))) = (&c.organizer, owner) {
                    c.organizer = Some(ex_pim::Person { name: name.to_owned(), email: email.to_owned() });
                }
                c.my_response.get_or_insert(ResponseStatus::Organizer);
            }
            calendar_to(&c, &mut ad, html_ok, version, item.id);
            (c.body, true)
        }
        Class::Contacts => {
            let c = Contact::from_props(&item.props);
            contact_to(&c, &mut ad);
            (c.body, true)
        }
        Class::Tasks => {
            let t = Task::from_props(&item.props);
            task_to(&t, &mut ad, version);
            (t.body, false)
        }
        Class::Notes => {
            let n = Note::from_props(&item.props);
            note_to(&n, &mut ad, modified);
            (n.body, false)
        }
        Class::Email => (None, false),
    };
    let body = body.filter(|b| !b.text.is_empty());
    if native {
        ad.push(Element::text(ab::NATIVE_BODY_TYPE, if body.as_ref().is_some_and(|b| b.kind == BodyKind::Html) { 2 } else { 1 }));
    }
    ad.push(match opts {
        Some(o) => options_body(body.as_ref(), o, version, class == Class::Calendar && version >= 160),
        None => body_element(body.as_ref(), html_ok),
    });
    if native {
        sort_by_schema(&mut ad, class, version);
    } else {
        // Tasks and notes list the body first.
        let at = ad.children.len() - 1;
        let b = ad.children.remove(at);
        ad.children.insert(0, b);
    }
    ad
}

#[cfg(test)]
mod tests {
    use super::*;
    use ex_wbxml::tags::contacts2 as co2;

    fn item(props: Value, subject: &str) -> Item {
        Item {
            id: 1,
            account_id: 1,
            folder_id: 1,
            uid: 1,
            item_class: "IPM.Contact".into(),
            subject: subject.into(),
            from_addr: String::new(),
            to_addrs: String::new(),
            message_id: None,
            sent_at: None,
            received_at: chrono::Utc::now(),
            size: 0,
            flags: Default::default(),
            keywords: vec![],
            blob: None,
            props,
            modseq: 1,
            created_modseq: 1,
            conv_id: None,
            conv_index: None,
        }
    }

    #[test]
    fn contact_round_trip() {
        let data = Element::new(airsync::APPLICATION_DATA)
            .with(Element::text(co::FIRST_NAME, "Ann"))
            .with(Element::text(co::LAST_NAME, "Lee"))
            .with(Element::text(co::EMAIL1_ADDRESS, "ann@example.com"))
            .with(Element::text(co::MOBILE_PHONE_NUMBER, "+1 555"))
            .with(Element::text(co::HOME_ADDRESS_CITY, "Oslo"))
            .with(Element::text(co::YOMI_FIRST_NAME, "Anne"))
            .with(Element::text(co2::IM_ADDRESS, "ann@im"))
            .with(Element::new(co::CATEGORIES).with(Element::text(co::CATEGORY, "Work")));
        let n = new_item(Class::Contacts, &data);
        assert_eq!(n.subject, "Ann Lee");
        assert_eq!(n.props["given_name"], "Ann");
        assert_eq!(n.props["emails"]["EmailAddress1"], "ann@example.com");
        assert_eq!(n.props["phones"]["MobilePhone"], "+1 555");
        assert_eq!(n.props["addresses"]["Home"]["city"], "Oslo");
        assert_eq!(n.props["yomi_first_name"], "Anne");
        assert_eq!(n.keywords, vec!["Work"]);
        let out = to_app_data(Class::Contacts, &item(n.props, &n.subject), false);
        assert_eq!(out.text_of(co::FIRST_NAME), Some("Ann"));
        // Exchange (lab): FileAs is not synthesized.
        assert_eq!(out.text_of(co::FILE_AS), None);
        assert_eq!(out.text_of(co::MOBILE_PHONE_NUMBER), Some("+1 555"));
        assert_eq!(out.text_of(co::HOME_ADDRESS_CITY), Some("Oslo"));
        assert_eq!(out.text_of(co::YOMI_FIRST_NAME), Some("Anne"));
        assert_eq!(out.text_of(co2::IM_ADDRESS), Some("ann@im"));
        assert_eq!(out.find(co::CATEGORIES).unwrap().children.len(), 1);
        // Clearing a field with an empty element removes it, other fields stay.
        let (_, p) = from_app_data(
            Class::Contacts,
            &Element::new(airsync::APPLICATION_DATA).with(Element::new(co::MOBILE_PHONE_NUMBER)).with(Element::new(co::HOME_ADDRESS_CITY)),
            Some(&from_app_data(Class::Contacts, &out, None).1),
        );
        assert!(p["phones"].get("MobilePhone").is_none());
        assert!(p.get("addresses").is_none());
        assert_eq!(p["given_name"], "Ann");
    }

    #[test]
    fn calendar_round_trip() {
        let data = Element::new(airsync::APPLICATION_DATA)
            .with(Element::text(cal::SUBJECT, "Lunch"))
            .with(Element::text(cal::START_TIME, "20261204T120000Z"))
            .with(Element::text(cal::END_TIME, "20261204T130000Z"))
            .with(Element::text(cal::LOCATION, "Cafe"))
            .with(Element::text(cal::ALL_DAY_EVENT, "0"))
            .with(Element::text(cal::REMINDER, "10"))
            .with(Element::text(cal::BUSY_STATUS, "3"))
            .with(Element::new(cal::ATTENDEES).with(
                Element::new(cal::ATTENDEE).with(Element::text(cal::EMAIL, "bo@x.test")).with(Element::text(cal::NAME, "Bo")).with(Element::text(cal::ATTENDEE_TYPE, "2")),
            ))
            .with(
                Element::new(cal::RECURRENCE)
                    .with(Element::text(cal::TYPE, "1"))
                    .with(Element::text(cal::INTERVAL, "2"))
                    .with(Element::text(cal::DAY_OF_WEEK, "42"))
                    .with(Element::text(cal::OCCURRENCES, "5")),
            )
            .with(Element::new(ab::BODY).with(Element::text(ab::TYPE, "2")).with(Element::text(ab::DATA, "<b>cash</b>")));
        let n = new_item(Class::Calendar, &data);
        assert_eq!(n.props["start"], "2026-12-04T12:00:00Z");
        assert_eq!(n.props["busy"], "out_of_office");
        assert_eq!(n.props["recurrence"]["pattern"]["days"], json!(["monday", "wednesday", "friday"]));
        assert_eq!(n.props["body"]["kind"], "html");
        assert!(n.props["uid"].as_str().unwrap().len() >= 16);
        let it = item(n.props, &n.subject);
        let out = to_app_data(Class::Calendar, &it, true);
        assert_eq!(out.text_of(cal::START_TIME), Some("20261204T120000Z"));
        assert_eq!(out.text_of(cal::LOCATION), Some("Cafe"));
        assert_eq!(out.text_of(cal::ALL_DAY_EVENT), Some("0"));
        assert_eq!(out.text_of(cal::BUSY_STATUS), Some("3"));
        assert_eq!(out.text_of(cal::REMINDER), Some("10"));
        let rec = out.find(cal::RECURRENCE).unwrap();
        assert_eq!(rec.text_of(cal::DAY_OF_WEEK), Some("42"));
        assert_eq!(rec.text_of(cal::OCCURRENCES), Some("5"));
        assert_eq!(out.find(cal::ATTENDEES).unwrap().find(cal::ATTENDEE).unwrap().text_of(cal::ATTENDEE_TYPE), Some("2"));
        assert_eq!(out.find(ab::BODY).unwrap().text_of(ab::DATA), Some("<b>cash</b>"));
        assert_eq!(to_app_data(Class::Calendar, &it, false).find(ab::BODY).unwrap().text_of(ab::DATA), Some("cash"));
        assert!(out.text_of(cal::TIME_ZONE).unwrap().len() > 200);
    }

    fn blob_of(c: &CalendarItem) -> String {
        let mut ad = Element::new(airsync::APPLICATION_DATA);
        calendar_to(c, &mut ad, false, 141, 1);
        ad.text_of(cal::TIME_ZONE).unwrap().to_owned()
    }

    // Only the 16.0 / 16.1 Calendar and Exception schemas list Attachments (PrototypeSchemasV160 / V161).
    #[test]
    fn calendar_attachments_exist_from_16_0() {
        let att = ex_pim::PimAttachment { name: "agenda.pdf".into(), content_type: "application/pdf".into(), size: 5, data: "SGVsbG8=".into(), inline: true, content_id: Some("cid1".into()), ..Default::default() };
        let c = CalendarItem { subject: "s".into(), attachments: vec![att], ..Default::default() };
        for (version, shown) in [(121, false), (141, false), (160, true), (161, true)] {
            let mut ad = Element::new(airsync::APPLICATION_DATA);
            calendar_to(&c, &mut ad, false, version, 7);
            assert_eq!(ad.find(ab::ATTACHMENTS).is_some(), shown, "{version}");
        }
        let mut ad = Element::new(airsync::APPLICATION_DATA);
        calendar_to(&c, &mut ad, false, 161, 7);
        let a = ad.find(ab::ATTACHMENTS).unwrap().find(ab::ATTACHMENT).unwrap();
        let names: Vec<_> = a.children.iter().map(|x| x.tag.name().unwrap()).collect();
        assert_eq!(names, ["DisplayName", "FileReference", "Method", "EstimatedDataSize", "ContentId", "IsInline"]);
        assert_eq!(a.text_of(ab::FILE_REFERENCE), Some(crate::calatt::file_reference(&crate::calatt::event_id(7, None), &crate::calatt::ids(c.attachments.iter())[0]).as_str()));
    }

    #[test]
    fn time_zone_goes_through_ex_cal() {
        // A named zone is written as its rules and read back as the same named zone.
        let c = CalendarItem { timezone: Some("W. Europe Standard Time".into()), start: parse_date("20260701T100000Z"), ..Default::default() };
        let blob = blob_of(&c);
        let mut back = CalendarItem::default();
        apply_time_zone(&mut back, &blob);
        assert_eq!(back.timezone.as_deref(), Some("W. Europe Standard Time"));
        assert!(back.time_zone_rules.is_none());
        // An item with no zone is UTC: all-zero blob, read back as UTC.
        let utc = blob_of(&CalendarItem::default());
        assert_eq!(base64::engine::general_purpose::STANDARD.decode(&utc).unwrap(), vec![0u8; 172]);
        let mut u = CalendarItem { timezone: Some("Pacific Standard Time".into()), ..Default::default() };
        apply_time_zone(&mut u, &utc);
        assert_eq!(u.timezone.as_deref(), Some("UTC"));
        // A zone changed by another protocol is what the client sees.
        let p = CalendarItem { timezone: Some("Pacific Standard Time".into()), start: parse_date("20261201T100000Z"), ..Default::default() };
        let mut back = CalendarItem::default();
        apply_time_zone(&mut back, &blob_of(&p));
        assert_eq!(back.timezone.as_deref(), Some("Pacific Standard Time"));
    }

    #[test]
    fn unmatched_time_zone_keeps_its_rules() {
        use ex_cal::tz::wire;
        let mut rules = wire::parse_tzi_base64(&blob_of(&CalendarItem { timezone: Some("Pacific Standard Time".into()), ..Default::default() })).unwrap();
        // 7h37m west of UTC without any real-world match.
        rules.name = "Custom Zone".into();
        rules.standard_name = "Custom Zone".into();
        for r in &mut rules.rules {
            r.bias = 457;
        }
        let mut c = CalendarItem::default();
        apply_time_zone(&mut c, &wire::to_tzi_base64(&rules));
        assert_eq!(c.timezone.as_deref(), Some("Custom Zone"));
        assert!(c.time_zone_rules.is_some());
        // The stored rules are what the client gets back.
        let back = wire::parse_tzi_base64(&blob_of(&c)).unwrap();
        assert_eq!(back.rules.last().map(|r| r.bias), Some(457));
        // Garbage is ignored.
        let mut keep = CalendarItem { timezone: Some("UTC".into()), ..Default::default() };
        apply_time_zone(&mut keep, "garbage");
        assert_eq!(keep.timezone.as_deref(), Some("UTC"));
    }

    // AppointmentReplyTime exist only for an exception the server stamped (a response to the occurrence); a client's
    // own exception has neither (lab: not right after the Add), and a later client change keeps them.
    #[test]
    fn exception_dtstamp_and_reply_time_follow_the_stamped_occurrence() {
        let data = Element::new(airsync::APPLICATION_DATA)
            .with(Element::text(cal::SUBJECT, "Weekly"))
            .with(Element::text(cal::START_TIME, "20261201T100000Z"))
            .with(Element::text(cal::END_TIME, "20261201T110000Z"))
            .with(Element::new(cal::RECURRENCE).with(Element::text(cal::TYPE, 1)).with(Element::text(cal::INTERVAL, 1)).with(Element::text(cal::DAY_OF_WEEK, 2)))
            .with(
                Element::new(cal::EXCEPTIONS).with(
                    Element::new(cal::EXCEPTION)
                        .with(Element::text(cal::EXCEPTION_START_TIME, "20261215T100000Z"))
                        .with(Element::text(cal::SUBJECT, "Moved"))
                        .with(Element::text(cal::START_TIME, "20261215T120000Z"))
                        .with(Element::text(cal::END_TIME, "20261215T130000Z")),
                ),
            );
        let (_, props) = from_app_data(Class::Calendar, &data, None);
        let mut c = CalendarItem::from_props(&props);
        let render = |c: &CalendarItem, v: u16| {
            let mut ad = Element::new(airsync::APPLICATION_DATA);
            calendar_to(c, &mut ad, false, v, 1);
            ad.find(cal::EXCEPTIONS).unwrap().find_all(cal::EXCEPTION).next().unwrap().clone()
        };
        let plain = render(&c, 141);
        assert!(!plain.has(cal::DT_STAMP) && !plain.has(cal::APPOINTMENT_REPLY_TIME));
        let at = parse_date("20261210T090000Z").unwrap();
        c.exceptions[0].created = Some(at);
        c.exceptions[0].modified = Some(at + chrono::Duration::minutes(5));
        c.exceptions[0].reply_time = Some(at);
        let old = render(&c, 141);
        assert_eq!(old.children.first().map(|e| e.tag), Some(cal::DT_STAMP));
        assert_eq!(old.text_of(cal::DT_STAMP), Some("20261210T090000Z"));
        assert_eq!(old.text_of(cal::APPOINTMENT_REPLY_TIME), Some("20261210T090000Z"));
        let new = render(&c, 161);
        assert_eq!(new.text_of(cal::DT_STAMP), Some("20261210T090500Z"));
        assert_eq!(new.text_of(cal::APPOINTMENT_REPLY_TIME), Some("20261210T090000Z"));
        let pos = |e: &Element, t| e.children.iter().position(|x| x.tag == t).unwrap();
        assert!(pos(&new, cal::MEETING_STATUS) < pos(&new, cal::APPOINTMENT_REPLY_TIME));
        assert!(!render(&c, 120).has(cal::APPOINTMENT_REPLY_TIME));
        // The client changes the occurrence: the server's stamps stay (DtStamp moves to the save time).
        let change = Element::new(airsync::APPLICATION_DATA).with(
            Element::new(cal::EXCEPTIONS).with(
                Element::new(cal::EXCEPTION).with(Element::text(cal::EXCEPTION_START_TIME, "20261215T100000Z")).with(Element::text(cal::SUBJECT, "Moved again")),
            ),
        );
        let (_, props) = from_app_data(Class::Calendar, &change, Some(&c.to_props()));
        let c2 = CalendarItem::from_props(&props);
        assert_eq!(c2.exceptions[0].subject, "Moved again");
        assert_eq!((c2.exceptions[0].reply_time, c2.exceptions[0].created), (Some(at), Some(at)));
        assert!(c2.exceptions[0].modified.unwrap() > at);
    }

    #[test]
    fn appointment_reply_time_is_sent_once_answered() {
        let mut c = CalendarItem { start: parse_date("20261204T120000Z"), end: parse_date("20261204T130000Z"), is_meeting: true, is_received: true, ..Default::default() };
        let render = |c: &CalendarItem, v: u16| {
            let mut ad = Element::new(airsync::APPLICATION_DATA);
            calendar_to(c, &mut ad, false, v, 1);
            ad
        };
        c.reply_time = parse_date("20261205T080000Z");
        c.my_response = Some(ResponseStatus::NotResponded);
        assert!(!render(&c, 141).has(cal::APPOINTMENT_REPLY_TIME));
        c.my_response = Some(ResponseStatus::Accepted);
        let ad = render(&c, 141);
        assert_eq!(ad.text_of(cal::APPOINTMENT_REPLY_TIME), Some("20261205T080000Z"));
        let pos = |t| ad.children.iter().position(|x| x.tag == t).unwrap();
        assert!(pos(cal::RESPONSE_REQUESTED) < pos(cal::APPOINTMENT_REPLY_TIME) && pos(cal::APPOINTMENT_REPLY_TIME) < pos(cal::RESPONSE_TYPE));
        assert!(!render(&c, 121).has(cal::APPOINTMENT_REPLY_TIME));
    }

    #[test]
    fn calendar_exceptions_round_trip() {
        let data = Element::new(airsync::APPLICATION_DATA)
            .with(Element::text(cal::SUBJECT, "Weekly"))
            .with(Element::text(cal::START_TIME, "20261201T100000Z"))
            .with(Element::text(cal::END_TIME, "20261201T110000Z"))
            .with(Element::new(cal::RECURRENCE).with(Element::text(cal::TYPE, 1)).with(Element::text(cal::INTERVAL, 1)).with(Element::text(cal::DAY_OF_WEEK, 2)))
            .with(
                Element::new(cal::EXCEPTIONS)
                    .with(Element::new(cal::EXCEPTION).with(Element::text(cal::DELETED, 1)).with(Element::text(cal::EXCEPTION_START_TIME, "20261208T100000Z")))
                    .with(
                        Element::new(cal::EXCEPTION)
                            .with(Element::text(cal::DELETED, 0))
                            .with(Element::text(cal::EXCEPTION_START_TIME, "20261215T100000Z"))
                            .with(Element::text(cal::SUBJECT, "Moved"))
                            .with(Element::text(cal::START_TIME, "20261215T120000Z"))
                            .with(Element::text(cal::END_TIME, "20261215T130000Z")),
                    ),
            );
        let (_, props) = from_app_data(Class::Calendar, &data, None);
        let c = CalendarItem::from_props(&props);
        assert_eq!(c.deleted_occurrences, vec![parse_date("20261208T100000Z").unwrap()]);
        assert_eq!(c.exceptions.len(), 1);
        assert_eq!(c.exceptions[0].subject, "Moved");
        assert_eq!(c.exceptions[0].original_start, parse_date("20261215T100000Z"));
        assert_eq!(c.exceptions[0].start, parse_date("20261215T120000Z"));
        let mut ad = Element::new(airsync::APPLICATION_DATA);
        calendar_to(&c, &mut ad, false, 141, 1);
        let list = ad.find(cal::EXCEPTIONS).expect("Exceptions are rendered");
        let items: Vec<_> = list.find_all(cal::EXCEPTION).collect();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].text_of(cal::DELETED), Some("1"));
        assert_eq!(items[0].text_of(cal::EXCEPTION_START_TIME), Some("20261208T100000Z"));
        assert_eq!(items[1].text_of(cal::SUBJECT), Some("Moved"));
        // A later change re-deleting the modified occurrence turns it into a deletion.
        let again = Element::new(airsync::APPLICATION_DATA).with(
            Element::new(cal::EXCEPTIONS).with(Element::new(cal::EXCEPTION).with(Element::text(cal::DELETED, 1)).with(Element::text(cal::EXCEPTION_START_TIME, "20261215T100000Z"))),
        );
        let (_, props) = from_app_data(Class::Calendar, &again, Some(&props));
        let c = CalendarItem::from_props(&props);
        assert!(c.exceptions.is_empty());
        assert_eq!(c.deleted_occurrences.len(), 2);
    }

    // Exchange (lab, analysis/live/eas-pim-reject.txt): the Status 6 rules of Add for calendar and contacts.
    #[test]
    fn client_data_is_validated_as_the_lab_does() {
        let appt = |f: &dyn Fn(Element) -> Element| {
            f(Element::new(airsync::APPLICATION_DATA)
                .with(Element::text(cal::START_TIME, "20261215T150000Z"))
                .with(Element::text(cal::END_TIME, "20261215T160000Z")))
        };
        assert!(client_data_valid(Class::Calendar, 141, &appt(&|e| e), true));
        assert!(!client_data_valid(Class::Calendar, 141, &appt(&|e| e.with(Element::text(cal::BUSY_STATUS, 9))), true));
        let iso = Element::new(airsync::APPLICATION_DATA)
            .with(Element::text(cal::START_TIME, "2026-12-15T15:00:00.000Z"))
            .with(Element::text(cal::END_TIME, "20261215T160000Z"));
        assert!(!client_data_valid(Class::Calendar, 141, &iso, true));
        assert!(!client_data_valid(Class::Calendar, 161, &appt(&|e| e.with(Element::text(cal::UID, "x"))), true));
        assert!(client_data_valid(Class::Calendar, 141, &appt(&|e| e.with(Element::text(cal::UID, "x"))), true));
        let c = Element::new(airsync::APPLICATION_DATA).with(Element::text(co::BIRTHDAY, "19800102T000000Z"));
        assert!(!client_data_valid(Class::Contacts, 141, &c, true));
    }

    #[test]
    fn recurring_start_moves_to_first_occurrence() {
        let at = |s: &str| Some(chrono::DateTime::parse_from_rfc3339(s).unwrap().to_utc());
        let mut c = CalendarItem { start: at("2026-12-15T15:00:00Z"), end: at("2026-12-15T16:00:00Z"), ..Default::default() };
        let rec = Element::new(cal::RECURRENCE)
            .with(Element::text(cal::TYPE, 1))
            .with(Element::text(cal::INTERVAL, 1))
            .with(Element::text(cal::DAY_OF_WEEK, 2)); // Monday; 2026-12-15 is a Tuesday
        c.recurrence = recurrence_from(&rec, &CAL_REC);
        move_to_first_occurrence(&mut c);
        assert_eq!(c.start.unwrap().date_naive().to_string(), "2026-12-21");
        assert_eq!((c.end.unwrap() - c.start.unwrap()).num_minutes(), 60);
    }

    /// An all-day appointment at 16.x
    /// has no TimeZone and starts and ends at midnight UTC; 14.x accepts the same data (lab 14.1 / 16.1).
    #[test]
    fn all_day_rules_by_version() {
        let day = |tz: bool, start: &str| {
            let mut d = Element::new(airsync::APPLICATION_DATA)
                .with(Element::text(cal::ALL_DAY_EVENT, "1"))
                .with(Element::text(cal::START_TIME, start))
                .with(Element::text(cal::END_TIME, "20261221T000000Z"));
            if tz {
                d.push(Element::text(cal::TIME_ZONE, "AAAA"));
            }
            d
        };
        assert!(client_data_valid(Class::Calendar, 160, &day(false, "20261220T000000Z"), true));
        assert!(!client_data_valid(Class::Calendar, 161, &day(true, "20261220T000000Z"), true));
        assert!(!client_data_valid(Class::Calendar, 161, &day(false, "20261220T080000Z"), true));
        assert!(client_data_valid(Class::Calendar, 141, &day(true, "20261220T000000Z"), true));
        // An empty number is a conversion error, an empty string is not.
        let empty = Element::new(airsync::APPLICATION_DATA).with(Element::new(cal::SENSITIVITY));
        assert!(!client_data_valid(Class::Calendar, 141, &empty, false));
        let empty = Element::new(airsync::APPLICATION_DATA).with(Element::new(cal::LOCATION));
        assert!(client_data_valid(Class::Calendar, 141, &empty, false));
    }

    fn data_for_valid() -> Element {
        Element::new(airsync::APPLICATION_DATA)
            .with(Element::text(tasks::UTC_DUE_DATE, "2026-12-10T00:00:00.000Z"))
            .with(Element::text(tasks::DUE_DATE, "2026-12-10T00:00:00.000Z"))
    }

    #[test]
    fn tasks_and_notes_round_trip() {
        let data = Element::new(airsync::APPLICATION_DATA)
            .with(Element::text(tasks::SUBJECT, "Pay"))
            .with(Element::text(tasks::UTC_DUE_DATE, "2026-12-10T00:00:00.000Z"))
            .with(Element::text(tasks::DUE_DATE, "2026-12-10T00:00:00.000Z"))
            .with(Element::text(tasks::IMPORTANCE, "2"))
            .with(Element::text(tasks::COMPLETE, "1"))
            .with(Element::text(tasks::DATE_COMPLETED, "2026-12-09T09:00:00.000Z"))
            .with(Element::text(tasks::REMINDER_SET, "1"))
            .with(Element::text(tasks::REMINDER_TIME, "2026-12-09T09:00:00.000Z"));
        let n = new_item(Class::Tasks, &data);
        let out = to_app_data(Class::Tasks, &item(n.props, &n.subject), false);
        assert_eq!(out.text_of(tasks::SUBJECT), Some("Pay"));
        assert_eq!(out.text_of(tasks::UTC_DUE_DATE), Some("2026-12-10T00:00:00.000Z"));
        assert!(client_data_valid(Class::Tasks, 141, &data_for_valid(), true));
        // Exchange (lab): compact dates and a Complete without DateCompleted are Status 6.
        let bad = Element::new(airsync::APPLICATION_DATA).with(Element::text(tasks::UTC_DUE_DATE, "20261210T000000Z"));
        assert!(!client_data_valid(Class::Tasks, 141, &bad, true));
        assert_eq!(out.text_of(tasks::IMPORTANCE), Some("2"));
        assert_eq!(out.text_of(tasks::COMPLETE), Some("1"));
        assert_eq!(out.text_of(tasks::REMINDER_SET), Some("1"));
        let data = Element::new(airsync::APPLICATION_DATA)
            .with(Element::text(notes::SUBJECT, "Memo"))
            .with(Element::new(ab::BODY).with(Element::text(ab::DATA, "text")));
        let n = new_item(Class::Notes, &data);
        let out = to_app_data(Class::Notes, &item(n.props, &n.subject), false);
        assert_eq!(out.text_of(notes::SUBJECT), Some("Memo"));
        assert_eq!(out.text_of(notes::MESSAGE_CLASS), Some("IPM.StickyNote"));
        assert_eq!(out.find(ab::BODY).unwrap().text_of(ab::DATA), Some("text"));
    }

    // Exchange (lab recording, PrototypeSchemasV141): schema order, NativeBodyType, an empty Body, the organizer and
    // the response properties of an appointment the user created, and an empty Reminder without one.
    #[test]
    fn appointment_is_written_in_schema_order() {
        let data = Element::new(airsync::APPLICATION_DATA)
            .with(Element::text(cal::SUBJECT, "Lunch"))
            .with(Element::text(cal::START_TIME, "20261204T120000Z"))
            .with(Element::text(cal::END_TIME, "20261204T130000Z"))
            .with(Element::text(cal::BUSY_STATUS, "2"))
            .with(Element::text(cal::SENSITIVITY, "0"))
            .with(Element::text(cal::ALL_DAY_EVENT, "0"));
        let n = new_item(Class::Calendar, &data);
        let it = item(n.props, &n.subject);
        let out = to_app_data_for(Class::Calendar, &it, false, 141, Some(("Bob", "bob@x.test")));
        let names: Vec<_> = out.children.iter().map(|e| (e.tag.page, e.tag.name().unwrap_or("?"))).collect();
        let pos = |n: &str| names.iter().position(|(_, x)| *x == n).unwrap_or_else(|| panic!("{n} missing in {names:?}"));
        assert!(pos("TimeZone") < pos("DtStamp") && pos("StartTime") < pos("Subject") && pos("Subject") < pos("OrganizerName"));
        assert!(pos("EndTime") < pos("Body") && pos("Body") < pos("Sensitivity") && pos("Reminder") < pos("MeetingStatus"));
        assert!(pos("MeetingStatus") < pos("NativeBodyType") && pos("NativeBodyType") < pos("ResponseRequested") && pos("ResponseRequested") < pos("ResponseType"));
        assert_eq!(out.text_of(cal::ORGANIZER_NAME), Some("Bob"));
        assert_eq!(out.text_of(cal::ORGANIZER_EMAIL), Some("bob@x.test"));
        assert_eq!(out.text_of(cal::RESPONSE_REQUESTED), Some("1"));
        assert_eq!(out.text_of(cal::RESPONSE_TYPE), Some("1"));
        assert_eq!(out.text_of(ab::NATIVE_BODY_TYPE), Some("1"));
        let reminder = out.find(cal::REMINDER).unwrap();
        assert!(reminder.children.is_empty() && reminder.as_str().is_none_or(str::is_empty));
        let body = out.find(ab::BODY).unwrap();
        assert_eq!((body.text_of(ab::TYPE), body.text_of(ab::ESTIMATED_DATA_SIZE), body.has(ab::DATA)), (Some("1"), Some("0"), false));
        // Before 14.0 there is no response information and no empty Reminder.
        let old = to_app_data_for(Class::Calendar, &it, false, 121, Some(("Bob", "bob@x.test")));
        assert!(!old.has(cal::RESPONSE_REQUESTED) && !old.has(cal::RESPONSE_TYPE) && !old.has(cal::REMINDER));
        // A contact lists the body right after the dates and the native body type last.
        let c = new_item(Class::Contacts, &Element::new(airsync::APPLICATION_DATA).with(Element::text(co::FIRST_NAME, "Ann")).with(Element::text(co::FILE_AS, "Ann")));
        let out = to_app_data_for(Class::Contacts, &item(c.props, &c.subject), false, 141, None);
        assert_eq!(out.children.first().map(|e| e.tag), Some(ab::BODY));
        assert_eq!(out.children.last().map(|e| e.tag), Some(ab::NATIVE_BODY_TYPE));
    }

    // Exchange (lab recording, 16.1): the location is AirSyncBase:Location, and the attendee list of a meeting the
    // user was invited to carries the user's status only from 16.1 on.
    #[test]
    fn appointment_16_location_and_attendee_status() {
        let data = Element::new(airsync::APPLICATION_DATA)
            .with(Element::text(cal::SUBJECT, "Sync"))
            .with(Element::text(cal::START_TIME, "20261204T120000Z"))
            .with(Element::new(ab::LOCATION).with(Element::text(ab::DISPLAY_NAME, "Room 9")))
            .with(Element::new(cal::ATTENDEES).with(
                Element::new(cal::ATTENDEE)
                    .with(Element::text(cal::EMAIL, "a@x.test"))
                    .with(Element::text(cal::NAME, "A"))
                    .with(Element::text(cal::ATTENDEE_STATUS, "3")),
            ));
        let n = new_item(Class::Calendar, &data);
        assert_eq!(n.props["location"], "Room 9");
        let mut props = n.props.clone();
        let out = to_app_data_for(Class::Calendar, &item(props.clone(), &n.subject), false, 161, Some(("Bob", "b@x.test")));
        assert_eq!(out.find(ab::LOCATION).unwrap().text_of(ab::DISPLAY_NAME), Some("Room 9"));
        assert!(!out.has(cal::LOCATION));
        let status = |o: &Element| o.find(cal::ATTENDEES).unwrap().find(cal::ATTENDEE).unwrap().text_of(cal::ATTENDEE_STATUS).map(str::to_owned);
        assert_eq!(status(&out).as_deref(), Some("3")); // the user organises it: the status is sent
        assert_eq!(to_app_data_for(Class::Calendar, &item(props.clone(), &n.subject), false, 141, None).text_of(cal::LOCATION), Some("Room 9"));
        // A meeting the user was invited to: the status is only sent from 16.1.
        props["is_received"] = json!(true);
        let it = item(props, &n.subject);
        assert_eq!(status(&to_app_data_for(Class::Calendar, &it, false, 141, None)), None);
        assert_eq!(status(&to_app_data_for(Class::Calendar, &it, false, 161, None)).as_deref(), Some("3"));
    }
}
