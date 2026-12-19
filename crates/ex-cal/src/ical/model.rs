//! Typed iCalendar objects: [`Calendar`], [`Event`], [`Alarm`], [`CalAddress`] and date values.

use super::lex::{Component, Param, Property, escape_text};
use crate::error::{Error, Result};
use crate::tz::Zone;
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, TimeZone as _, Utc};
use std::collections::HashMap;

/// iTIP `METHOD` (RFC 5546).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    Publish,
    Request,
    Reply,
    Add,
    Cancel,
    Refresh,
    Counter,
    DeclineCounter,
    Other(String),
}

impl Method {
    pub fn parse(s: &str) -> Method {
        match s.trim().to_ascii_uppercase().as_str() {
            "PUBLISH" => Method::Publish,
            "REQUEST" => Method::Request,
            "REPLY" => Method::Reply,
            "ADD" => Method::Add,
            "CANCEL" => Method::Cancel,
            "REFRESH" => Method::Refresh,
            "COUNTER" => Method::Counter,
            "DECLINECOUNTER" => Method::DeclineCounter,
            o => Method::Other(o.to_owned()),
        }
    }
    pub fn as_str(&self) -> &str {
        match self {
            Method::Publish => "PUBLISH",
            Method::Request => "REQUEST",
            Method::Reply => "REPLY",
            Method::Add => "ADD",
            Method::Cancel => "CANCEL",
            Method::Refresh => "REFRESH",
            Method::Counter => "COUNTER",
            Method::DeclineCounter => "DECLINECOUNTER",
            Method::Other(s) => s,
        }
    }
}

/// A DATE or DATE-TIME value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DateValue {
    Date(NaiveDate),
    /// Local time without zone ("floating").
    Floating(NaiveDateTime),
    Utc(DateTime<Utc>),
    Zoned { local: NaiveDateTime, tzid: String },
}

impl DateValue {
    pub fn is_date(&self) -> bool {
        matches!(self, DateValue::Date(_))
    }

    /// Parses a property value with its `VALUE` and `TZID` parameters.
    pub fn parse(p: &Property) -> Option<DateValue> {
        Self::parse_str(p.value.trim(), p.param("VALUE"), p.param("TZID"))
    }

    pub fn parse_str(v: &str, value_type: Option<&str>, tzid: Option<&str>) -> Option<DateValue> {
        let v = v.trim();
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if value_type.is_some_and(|t| t.eq_ignore_ascii_case("DATE")) || (v.len() == 8 && digits(v)) {
            return NaiveDate::parse_from_str(v.get(..8)?, "%Y%m%d").ok().map(DateValue::Date);
        }
        let b = v.as_bytes();
        if b.len() < 15 || b[8] != b'T' && b[8] != b't' {
            return None;
        }
        // `get`: byte 15 of client text can fall inside a multibyte character.
        let (Some(date), Some(time)) = (v.get(..8), v.get(9..15)) else { return None };
        if !digits(date) || !digits(time) {
            return None;
        }
        let local = NaiveDateTime::parse_from_str(&format!("{date}T{time}"), "%Y%m%dT%H%M%S").ok()?;
        if v[15..].eq_ignore_ascii_case("z") {
            return Some(DateValue::Utc(Utc.from_utc_datetime(&local)));
        }
        match tzid {
            Some(t) if !t.trim().is_empty() => Some(DateValue::Zoned { local, tzid: t.trim().to_owned() }),
            _ => Some(DateValue::Floating(local)),
        }
    }

    /// Property for this value (`DTSTART` etc.).
    pub fn to_property(&self, name: &str) -> Property {
        match self {
            DateValue::Date(d) => Property::new(name, d.format("%Y%m%d").to_string()).with_param("VALUE", "DATE"),
            DateValue::Floating(l) => Property::new(name, l.format("%Y%m%dT%H%M%S").to_string()),
            DateValue::Utc(t) => Property::new(name, t.format("%Y%m%dT%H%M%SZ").to_string()),
            DateValue::Zoned { local, tzid } => Property::new(name, local.format("%Y%m%dT%H%M%S").to_string()).with_param("TZID", tzid.clone()),
        }
    }
}

/// Parses an iCalendar DURATION (`-PT15M`, `P1DT2H`, `P1W`).
pub fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    let (neg, s) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let s = s.strip_prefix(['P', 'p'])?;
    let mut total = Duration::zero();
    let mut num = String::new();
    let mut in_time = false;
    let mut any = false;
    for c in s.chars() {
        match c.to_ascii_uppercase() {
            'T' => in_time = true,
            d if d.is_ascii_digit() => num.push(d),
            u @ ('W' | 'D' | 'H' | 'M' | 'S') => {
                let n: i64 = num.parse().ok()?;
                num.clear();
                any = true;
                total += match (u, in_time) {
                    ('W', _) => Duration::try_weeks(n)?,
                    ('D', _) => Duration::try_days(n)?,
                    ('H', true) => Duration::try_hours(n)?,
                    ('M', true) => Duration::try_minutes(n)?,
                    ('S', true) => Duration::try_seconds(n)?,
                    _ => return None,
                };
            }
            _ => return None,
        }
    }
    if !num.is_empty() || !any {
        return None;
    }
    Some(if neg { -total } else { total })
}

pub fn format_duration(d: Duration) -> String {
    let neg = d < Duration::zero();
    let mut secs = d.num_seconds().abs();
    let mut s = String::from(if neg { "-P" } else { "P" });
    if secs == 0 {
        return "PT0S".into();
    }
    let days = secs / 86_400;
    secs %= 86_400;
    if days > 0 && secs == 0 && days % 7 == 0 {
        return format!("{s}{}W", days / 7);
    }
    if days > 0 {
        s += &format!("{days}D");
    }
    if secs > 0 {
        s.push('T');
        let (h, m, sec) = (secs / 3600, secs % 3600 / 60, secs % 60);
        if h > 0 {
            s += &format!("{h}H");
        }
        if m > 0 {
            s += &format!("{m}M");
        }
        if sec > 0 {
            s += &format!("{sec}S");
        }
    }
    s
}

/// An `ORGANIZER` or `ATTENDEE` with its parameters.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CalAddress {
    /// Address without the `mailto:` scheme (lower-cased scheme only; the local part is kept as sent).
    pub address: String,
    /// The original value when it was not a `mailto:` URI.
    pub raw_uri: Option<String>,
    pub cn: Option<String>,
    pub role: Option<String>,
    pub partstat: Option<String>,
    pub rsvp: Option<bool>,
    pub cutype: Option<String>,
    pub delegated_to: Vec<String>,
    pub delegated_from: Vec<String>,
    pub sent_by: Option<String>,
    pub member: Vec<String>,
    pub dir: Option<String>,
    /// Other parameters (`X-NUM-GUESTS`, `SCHEDULE-STATUS`, ...), kept for round trips.
    pub other: Vec<Param>,
}

fn strip_mailto(v: &str) -> String {
    let v = v.trim();
    if v.len() >= 7 && v.is_char_boundary(7) && v[..7].eq_ignore_ascii_case("mailto:") { v[7..].trim().to_owned() } else { v.to_owned() }
}

impl CalAddress {
    pub fn new(address: &str) -> CalAddress {
        CalAddress { address: address.to_owned(), ..Default::default() }
    }

    pub fn from_property(p: &Property) -> CalAddress {
        let v = p.value.trim();
        let is_mailto = v.len() >= 7 && v.is_char_boundary(7) && v[..7].eq_ignore_ascii_case("mailto:");
        // Some clients write a bare address.
        let bare = !is_mailto && v.contains('@') && !v.contains(':');
        let uris = |name: &str| p.param_values(name).into_iter().map(strip_mailto).filter(|s| !s.is_empty()).collect::<Vec<_>>();
        CalAddress {
            address: if is_mailto || bare { strip_mailto(v) } else { v.to_owned() },
            raw_uri: (!is_mailto && !bare).then(|| v.to_owned()),
            cn: p.param("CN").map(str::to_owned).filter(|s| !s.is_empty()),
            role: p.param("ROLE").map(|s| s.to_ascii_uppercase()),
            partstat: p.param("PARTSTAT").map(|s| s.to_ascii_uppercase()),
            rsvp: p.param("RSVP").map(|s| s.eq_ignore_ascii_case("TRUE")),
            cutype: p.param("CUTYPE").map(|s| s.to_ascii_uppercase()),
            delegated_to: uris("DELEGATED-TO"),
            delegated_from: uris("DELEGATED-FROM"),
            sent_by: p.param("SENT-BY").map(strip_mailto).filter(|s| !s.is_empty()),
            member: uris("MEMBER"),
            dir: p.param("DIR").map(str::to_owned),
            other: p.params.iter().filter(|x| !["CN", "ROLE", "PARTSTAT", "RSVP", "CUTYPE", "DELEGATED-TO", "DELEGATED-FROM", "SENT-BY", "MEMBER", "DIR"].contains(&x.name.as_str())).cloned().collect(),
        }
    }

    // SENT-BY, CUTYPE, ROLE, PARTSTAT, RSVP, CN (CN last, written when the display name is not suppressed).
    pub fn to_property(&self, name: &str) -> Property {
        let value = self.raw_uri.clone().unwrap_or_else(|| format!("MAILTO:{}", self.address));
        let mut p = Property::new(name, value);
        let mut add = |n: &str, v: Option<String>| {
            if let Some(v) = v {
                p.params.push(Param { name: n.into(), values: vec![v] });
            }
        };
        if let Some(s) = &self.sent_by {
            add("SENT-BY", Some(format!("MAILTO:{s}")));
        }
        add("CUTYPE", self.cutype.clone());
        add("ROLE", self.role.clone());
        add("PARTSTAT", self.partstat.clone());
        add("RSVP", self.rsvp.map(|b| if b { "TRUE" } else { "FALSE" }.to_owned()));
        add("CN", self.cn.clone());
        let mailto = |v: &[String]| v.iter().map(|a| format!("MAILTO:{a}")).collect::<Vec<_>>();
        for (n, v) in [("DELEGATED-TO", &self.delegated_to), ("DELEGATED-FROM", &self.delegated_from), ("MEMBER", &self.member)] {
            if !v.is_empty() {
                p.params.push(Param { name: n.into(), values: mailto(v) });
            }
        }
        if let Some(d) = &self.dir {
            p.params.push(Param { name: "DIR".into(), values: vec![d.clone()] });
        }
        p.params.extend(self.other.iter().cloned());
        p
    }

    pub fn is_resource(&self) -> bool {
        matches!(self.cutype.as_deref(), Some("RESOURCE") | Some("ROOM"))
    }
}

/// `TRIGGER` of a `VALARM`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trigger {
    /// Relative to the start (`RELATED=START`, the default) or end of the event.
    Relative { offset: Duration, from_end: bool },
    Absolute(DateTime<Utc>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alarm {
    pub action: String,
    pub trigger: Trigger,
    pub description: Option<String>,
    pub other: Vec<Property>,
}

/// A `VEVENT`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Event {
    pub uid: String,
    pub dtstamp: Option<DateTime<Utc>>,
    pub created: Option<DateTime<Utc>>,
    pub last_modified: Option<DateTime<Utc>>,
    pub sequence: Option<u32>,
    pub summary: Option<String>,
    pub description: Option<String>,
    /// `X-ALT-DESC;FMTTYPE=text/html` (Outlook) HTML body.
    pub html_description: Option<String>,
    pub location: Option<String>,
    pub dtstart: Option<DateValue>,
    pub dtend: Option<DateValue>,
    pub duration: Option<Duration>,
    /// Raw `RRULE` values (parsed with [`crate::recur::parse_rrule`]).
    pub rrules: Vec<String>,
    pub rdates: Vec<DateValue>,
    pub exdates: Vec<DateValue>,
    pub recurrence_id: Option<DateValue>,
    /// `RANGE=THISANDFUTURE` on `RECURRENCE-ID`.
    pub recurrence_range_future: bool,
    pub organizer: Option<CalAddress>,
    pub attendees: Vec<CalAddress>,
    pub status: Option<String>,
    pub transp: Option<String>,
    pub class: Option<String>,
    pub priority: Option<u8>,
    pub categories: Vec<String>,
    pub url: Option<String>,
    pub comments: Vec<String>,
    pub alarms: Vec<Alarm>,
    /// `X-*` and unrecognised properties, kept in order (with parameters).
    pub other: Vec<Property>,
    /// `LANGUAGE` parameter written on `SUMMARY`, `DESCRIPTION` and `LOCATION` (the language of the
    /// item's message locale, e.g. `en-US`).
    pub language: Option<String>,
}

impl Event {
    /// The value of an `X-` (or other kept) property.
    pub fn x(&self, name: &str) -> Option<&str> {
        self.other.iter().find(|p| p.name.eq_ignore_ascii_case(name)).map(|p| p.value.as_str())
    }

    pub fn set_x(&mut self, name: &str, value: impl Into<String>) {
        let value = value.into();
        match self.other.iter_mut().find(|p| p.name.eq_ignore_ascii_case(name)) {
            Some(p) => p.value = value,
            None => self.other.push(Property::new(name, value)),
        }
    }

    pub fn from_component(c: &Component) -> Result<Event> {
        let mut e = Event::default();
        let text = |p: &Property| p.text_value();
        for p in &c.props {
            match p.name.as_str() {
                "UID" => e.uid = p.value.trim().to_owned(),
                "DTSTAMP" => e.dtstamp = utc_of(p),
                "CREATED" => e.created = utc_of(p),
                "LAST-MODIFIED" => e.last_modified = utc_of(p),
                "SEQUENCE" => e.sequence = p.value.trim().parse().ok(),
                "SUMMARY" => e.summary = Some(text(p)),
                "DESCRIPTION" => e.description = Some(text(p)),
                "X-ALT-DESC" if p.param("FMTTYPE").is_some_and(|f| f.eq_ignore_ascii_case("text/html")) => e.html_description = Some(text(p)),
                "LOCATION" => e.location = Some(text(p)),
                "DTSTART" => e.dtstart = DateValue::parse(p),
                "DTEND" | "DUE" => e.dtend = DateValue::parse(p),
                "DURATION" => e.duration = parse_duration(&p.value),
                "RRULE" => e.rrules.push(p.value.trim().to_owned()),
                "RDATE" => e.rdates.extend(date_list(p)),
                "EXDATE" => e.exdates.extend(date_list(p)),
                "RECURRENCE-ID" => {
                    e.recurrence_id = DateValue::parse(p);
                    e.recurrence_range_future = p.param("RANGE").is_some_and(|r| r.eq_ignore_ascii_case("THISANDFUTURE"));
                }
                "ORGANIZER" => e.organizer = Some(CalAddress::from_property(p)),
                "ATTENDEE" => e.attendees.push(CalAddress::from_property(p)),
                "STATUS" => e.status = Some(p.value.trim().to_ascii_uppercase()),
                "TRANSP" => e.transp = Some(p.value.trim().to_ascii_uppercase()),
                "CLASS" => e.class = Some(p.value.trim().to_ascii_uppercase()),
                "PRIORITY" => e.priority = p.value.trim().parse().ok(),
                "CATEGORIES" => e.categories.extend(split_text_list(&p.value)),
                "URL" => e.url = Some(p.value.trim().to_owned()),
                "COMMENT" => e.comments.push(text(p)),
                _ => e.other.push(p.clone()),
            }
        }
        for a in c.children_named("VALARM") {
            if let Some(al) = parse_alarm(a) {
                e.alarms.push(al);
            }
        }
        if e.uid.is_empty() && e.dtstart.is_none() && e.summary.is_none() {
            return Err(Error::parse("VEVENT without UID, DTSTART or SUMMARY"));
        }
        Ok(e)
    }

    pub fn to_component(&self) -> Component {
        let mut c = Component::new("VEVENT");
        let p = &mut c.props;
        let ts = |t: DateTime<Utc>| t.format("%Y%m%dT%H%M%SZ").to_string();
        let lang = |pr: Property| match &self.language {
            Some(l) => pr.with_param("LANGUAGE", l.clone()),
            None => pr,
        };
        if let Some(o) = &self.organizer {
            p.push(o.to_property("ORGANIZER"));
        }
        for a in &self.attendees {
            p.push(a.to_property("ATTENDEE"));
        }
        // A reply carries the attendee's comment where a request has the description (lab).
        for s in &self.comments {
            p.push(lang(Property::text("COMMENT", s)));
        }
        if let Some(s) = &self.description {
            p.push(lang(Property::text("DESCRIPTION", s)));
        }
        if let Some(s) = &self.html_description {
            p.push(Property::text("X-ALT-DESC", s).with_param("FMTTYPE", "text/html"));
        }
        for r in &self.rrules {
            p.push(Property::new("RRULE", r.clone()));
        }
        for prop in grouped_dates("RDATE", &self.rdates) {
            p.push(prop);
        }
        for prop in grouped_dates("EXDATE", &self.exdates) {
            p.push(prop);
        }
        p.push(Property::new("UID", self.uid.clone()));
        if let Some(r) = &self.recurrence_id {
            let mut rp = r.to_property("RECURRENCE-ID");
            if self.recurrence_range_future {
                rp = rp.with_param("RANGE", "THISANDFUTURE");
            }
            p.push(rp);
        }
        if let Some(s) = &self.summary {
            p.push(lang(Property::text("SUMMARY", s)));
        }
        if let Some(d) = &self.dtstart {
            p.push(d.to_property("DTSTART"));
        }
        if let Some(d) = &self.dtend {
            p.push(d.to_property("DTEND"));
        } else if let Some(d) = self.duration {
            p.push(Property::new("DURATION", format_duration(d)));
        }
        if let Some(v) = &self.class {
            p.push(Property::new("CLASS", v.clone()));
        }
        if let Some(v) = self.priority {
            p.push(Property::new("PRIORITY", v.to_string()));
        }
        if let Some(t) = self.dtstamp {
            p.push(Property::new("DTSTAMP", ts(t)));
        }
        for (n, v) in [("TRANSP", &self.transp), ("STATUS", &self.status)] {
            if let Some(v) = v {
                p.push(Property::new(n, v.clone()));
            }
        }
        if let Some(s) = self.sequence {
            p.push(Property::new("SEQUENCE", s.to_string()));
        }
        if !self.categories.is_empty() {
            p.push(Property::new("CATEGORIES", self.categories.iter().map(|s| escape_text(s)).collect::<Vec<_>>().join(",")));
        }
        if let Some(s) = &self.location {
            p.push(lang(Property::text("LOCATION", s)));
        }
        if let Some(u) = &self.url {
            p.push(Property::new("URL", u.clone()));
        }
        if let Some(t) = self.created {
            p.push(Property::new("CREATED", ts(t)));
        }
        if let Some(t) = self.last_modified {
            p.push(Property::new("LAST-MODIFIED", ts(t)));
        }
        p.extend(self.other.iter().cloned());
        for a in &self.alarms {
            let mut al = Component::new("VALARM");
            al.props.push(Property::text("DESCRIPTION", a.description.as_deref().unwrap_or("REMINDER")));
            al.props.push(match &a.trigger {
                Trigger::Relative { offset, from_end } => Property::new("TRIGGER", format_duration(*offset)).with_param("RELATED", if *from_end { "END" } else { "START" }),
                Trigger::Absolute(t) => Property::new("TRIGGER", ts(*t)).with_param("VALUE", "DATE-TIME"),
            });
            al.props.push(Property::new("ACTION", a.action.clone()));
            al.props.extend(a.other.iter().cloned());
            c.children.push(al);
        }
        c
    }
}

/// One property per run of dates of the same kind and zone, values comma separated.
fn grouped_dates(name: &str, dates: &[DateValue]) -> Vec<Property> {
    let mut out: Vec<Property> = vec![];
    let mut last: Option<&DateValue> = None;
    for d in dates {
        let same = last.is_some_and(|l| match (l, d) {
            (DateValue::Zoned { tzid: a, .. }, DateValue::Zoned { tzid: b, .. }) => a == b,
            (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
        });
        let single = d.to_property(name);
        match out.last_mut() {
            Some(prev) if same => {
                prev.value.push(',');
                prev.value.push_str(&single.value);
            }
            _ => out.push(single),
        }
        last = Some(d);
    }
    out
}

fn utc_of(p: &Property) -> Option<DateTime<Utc>> {
    match DateValue::parse(p)? {
        DateValue::Utc(t) => Some(t),
        // A floating or zoned DTSTAMP is out of spec; read it as UTC.
        DateValue::Floating(l) | DateValue::Zoned { local: l, .. } => Some(Utc.from_utc_datetime(&l)),
        DateValue::Date(d) => Some(Utc.from_utc_datetime(&d.and_hms_opt(0, 0, 0)?)),
    }
}

fn date_list(p: &Property) -> Vec<DateValue> {
    p.value
        .split(',')
        .filter(|s| !s.trim().is_empty())
        // PERIOD values (start/end) keep only the start.
        .filter_map(|v| DateValue::parse_str(v.split('/').next().unwrap_or(v), p.param("VALUE"), p.param("TZID")))
        .collect()
}

/// Splits a `CATEGORIES`-style comma list, honouring `\,` escapes.
pub fn split_text_list(v: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut esc = false;
    for c in v.chars() {
        match (esc, c) {
            (true, c) => {
                cur.push('\\');
                cur.push(c);
                esc = false;
            }
            (false, '\\') => esc = true,
            (false, ',') => out.push(std::mem::take(&mut cur)),
            (false, c) => cur.push(c),
        }
    }
    out.push(cur);
    out.into_iter().map(|s| super::lex::unescape_text(&s).trim().to_owned()).filter(|s| !s.is_empty()).collect()
}

fn parse_alarm(c: &Component) -> Option<Alarm> {
    let t = c.prop("TRIGGER")?;
    let trigger = if t.param("VALUE").is_some_and(|v| v.eq_ignore_ascii_case("DATE-TIME")) {
        Trigger::Absolute(utc_of(t)?)
    } else {
        Trigger::Relative { offset: parse_duration(&t.value)?, from_end: t.param("RELATED").is_some_and(|r| r.eq_ignore_ascii_case("END")) }
    };
    Some(Alarm {
        action: c.prop("ACTION").map(|p| p.value.trim().to_ascii_uppercase()).unwrap_or_default(),
        trigger,
        description: c.prop("DESCRIPTION").map(Property::text_value),
        other: c.props.iter().filter(|p| !["ACTION", "TRIGGER", "DESCRIPTION"].contains(&p.name.as_str())).cloned().collect(),
    })
}

/// A parsed `VCALENDAR`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Calendar {
    pub prodid: String,
    pub method: Option<Method>,
    pub events: Vec<Event>,
    /// `VTIMEZONE` components by `TZID` (kept raw; see [`Calendar::zone`]).
    pub timezones: Vec<Component>,
    /// Calendar-level `X-` properties.
    pub other: Vec<Property>,
}

impl Calendar {
    /// Parses iCalendar text. Several `VCALENDAR` objects (some mailers concatenate) are merged; the first
    /// `METHOD` wins. Events that cannot be understood at all are skipped.
    pub fn parse(text: &str) -> Result<Calendar> {
        let comps = super::lex::parse(text)?;
        let mut cal = Calendar::default();
        let mut found = false;
        let handle = |c: &Component, cal: &mut Calendar, top: bool| {
            if top {
                if cal.prodid.is_empty() {
                    cal.prodid = c.prop("PRODID").map(|p| p.value.trim().to_owned()).unwrap_or_default();
                }
                if cal.method.is_none() {
                    cal.method = c.prop("METHOD").map(|p| Method::parse(&p.value));
                }
                cal.other.extend(c.props.iter().filter(|p| p.name.starts_with("X-")).cloned());
            }
            for ch in &c.children {
                match ch.name.as_str() {
                    "VEVENT" => {
                        if let Ok(e) = Event::from_component(ch) {
                            cal.events.push(e);
                        }
                    }
                    "VTIMEZONE" => cal.timezones.push(ch.clone()),
                    _ => {}
                }
            }
        };
        for c in &comps {
            match c.name.as_str() {
                "VCALENDAR" => {
                    found = true;
                    handle(c, &mut cal, true);
                }
                "VEVENT" => {
                    found = true;
                    if let Ok(e) = Event::from_component(c) {
                        cal.events.push(e);
                    }
                }
                _ => {}
            }
        }
        if !found {
            return Err(Error::parse("no VCALENDAR in data"));
        }
        Ok(cal)
    }

    /// Serialises as a `VCALENDAR` (CRLF, folded).
    pub fn to_text(&self) -> String {
        super::lex::write(&self.to_component())
    }

    pub fn to_component(&self) -> Component {
        let mut c = Component::new("VCALENDAR");
        if let Some(m) = &self.method {
            c.props.push(Property::new("METHOD", m.as_str()));
        }
        c.props.push(Property::new("PRODID", if self.prodid.is_empty() { super::PRODID.to_owned() } else { self.prodid.clone() }));
        c.props.push(Property::new("VERSION", "2.0"));
        c.props.extend(self.other.iter().cloned());
        c.children.extend(self.timezones.iter().cloned());
        c.children.extend(self.events.iter().map(Event::to_component));
        c
    }

    /// The `TZID` values of the embedded `VTIMEZONE` components.
    pub fn timezone_ids(&self) -> Vec<String> {
        self.timezones.iter().filter_map(|t| t.prop("TZID").map(|p| p.value.trim().to_owned())).collect()
    }

    /// Resolver for the zones of this calendar. A well-known `TZID` (IANA, Windows) is trusted by name; an
    /// unknown one uses its `VTIMEZONE` rules (matched to an IANA zone when possible).
    pub fn zones(&self) -> ZoneResolver {
        let mut custom = HashMap::new();
        for t in &self.timezones {
            if let (Some(id), Some(z)) = (t.prop("TZID").map(|p| p.value.trim().to_owned()), super::vtimezone::zone_from_vtimezone(t)) {
                custom.insert(id, z);
            }
        }
        ZoneResolver { custom }
    }
}

/// Maps `TZID` parameters to zones.
#[derive(Debug, Clone, Default)]
pub struct ZoneResolver {
    custom: HashMap<String, Zone>,
}

impl ZoneResolver {
    pub fn resolve(&self, tzid: &str) -> Option<Zone> {
        Zone::resolve(tzid).or_else(|| self.custom.get(tzid.trim()).cloned())
    }

    /// The instant of a date value; floating times and dates use `default`. `None` when a `TZID` is unknown and
    /// has no `VTIMEZONE` (the caller then falls back to `default`, see [`ZoneResolver::to_utc_lenient`]).
    pub fn to_utc(&self, v: &DateValue, default: &Zone) -> Option<DateTime<Utc>> {
        Some(match v {
            DateValue::Utc(t) => *t,
            DateValue::Floating(l) => default.local_to_utc(*l),
            DateValue::Date(d) => default.local_to_utc(d.and_hms_opt(0, 0, 0)?),
            DateValue::Zoned { local, tzid } => self.resolve(tzid)?.local_to_utc(*local),
        })
    }

    /// Like [`ZoneResolver::to_utc`] but an unknown `TZID` is read in `default`.
    pub fn to_utc_lenient(&self, v: &DateValue, default: &Zone) -> Option<DateTime<Utc>> {
        self.to_utc(v, default).or_else(|| match v {
            DateValue::Zoned { local, .. } => Some(default.local_to_utc(*local)),
            _ => None,
        })
    }

    /// The zone a date value is expressed in (`None` for dates and floating times).
    pub fn zone_of(&self, v: &DateValue) -> Option<Zone> {
        match v {
            DateValue::Utc(_) => Some(Zone::utc()),
            DateValue::Zoned { tzid, .. } => self.resolve(tzid),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_time_with_multibyte_text_at_the_cut_does_not_panic() {
        // Byte 15 falls inside the two-byte "é" (and inside a BOM / emoji / CJK character below).
        for v in ["20260101T12000\u{e9}", "20260101T1200\u{feff}0", "20260101T120\u{1f600}0", "20260101T12\u{4e2d}\u{6587}00"] {
            assert_eq!(DateValue::parse_str(v, None, None), None, "{v}");
        }
        assert!(DateValue::parse_str("20260101T120000Z", None, None).is_some());
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("-PT15M"), Some(-Duration::minutes(15)));
        assert_eq!(parse_duration("P1DT2H30M"), Some(Duration::minutes(24 * 60 + 150)));
        assert_eq!(parse_duration("P2W"), Some(Duration::days(14)));
        assert_eq!(parse_duration("PT0S"), Some(Duration::zero()));
        assert_eq!(parse_duration("15M"), None);
        assert_eq!(parse_duration("P"), None);
        assert_eq!(parse_duration("PT5"), None);
        assert_eq!(parse_duration("P5M"), None);
        assert_eq!(format_duration(-Duration::minutes(15)), "-PT15M");
        assert_eq!(format_duration(Duration::days(14)), "P2W");
        assert_eq!(format_duration(Duration::minutes(24 * 60 + 150)), "P1DT2H30M");
        assert_eq!(format_duration(Duration::zero()), "PT0S");
        assert_eq!(parse_duration(&format_duration(-Duration::hours(25))), Some(-Duration::hours(25)));
    }

    #[test]
    fn date_values() {
        let p = Property::new("DTSTART", "20261204T090000").with_param("TZID", "Europe/Berlin");
        assert_eq!(DateValue::parse(&p), Some(DateValue::Zoned { local: NaiveDate::from_ymd_opt(2026, 12, 4).unwrap().and_hms_opt(9, 0, 0).unwrap(), tzid: "Europe/Berlin".into() }));
        assert!(matches!(DateValue::parse(&Property::new("DTSTART", "20261204T090000Z")), Some(DateValue::Utc(_))));
        assert!(matches!(DateValue::parse(&Property::new("DTSTART", "20261204T090000")), Some(DateValue::Floating(_))));
        assert!(matches!(DateValue::parse(&Property::new("DTSTART", "20261204").with_param("VALUE", "DATE")), Some(DateValue::Date(_))));
        assert!(matches!(DateValue::parse(&Property::new("DTSTART", "20261204")), Some(DateValue::Date(_))));
        assert_eq!(DateValue::parse(&Property::new("DTSTART", "garbage")), None);
        assert_eq!(DateValue::parse(&Property::new("DTSTART", "20261340T090000Z")), None);
        let v = DateValue::Date(NaiveDate::from_ymd_opt(2026, 12, 4).unwrap());
        assert_eq!(super::super::lex::format_property(&v.to_property("DTEND")), "DTEND;VALUE=DATE:20261204");
    }

    #[test]
    fn addresses() {
        let p = Property::new("ATTENDEE", "MAILTO:Room1@x.test").with_param("CN", "Room 1").with_param("CUTYPE", "room").with_param("PARTSTAT", "needs-action").with_param("RSVP", "true").with_param("X-NUM-GUESTS", "0").with_param("SENT-BY", "mailto:asst@x.test").with_param("DELEGATED-FROM", "mailto:boss@x.test");
        let a = CalAddress::from_property(&p);
        assert_eq!(a.address, "Room1@x.test");
        assert!(a.is_resource());
        assert_eq!(a.partstat.as_deref(), Some("NEEDS-ACTION"));
        assert_eq!(a.rsvp, Some(true));
        assert_eq!(a.sent_by.as_deref(), Some("asst@x.test"));
        assert_eq!(a.delegated_from, vec!["boss@x.test"]);
        assert_eq!(a.other.len(), 1);
        let back = CalAddress::from_property(&a.to_property("ATTENDEE"));
        assert_eq!(back, a);
        // Bare address and non-mailto URI.
        assert_eq!(CalAddress::from_property(&Property::new("ORGANIZER", "bob@x.test")).address, "bob@x.test");
        let u = CalAddress::from_property(&Property::new("ATTENDEE", "urn:uuid:1234"));
        assert_eq!(u.raw_uri.as_deref(), Some("urn:uuid:1234"));
        assert_eq!(u.to_property("ATTENDEE").value, "urn:uuid:1234");
    }

    #[test]
    fn exdates_are_one_property() {
        let mut e = Event { uid: "u".into(), ..Default::default() };
        let z = |d: u32| DateValue::Zoned { local: chrono::NaiveDate::from_ymd_opt(2026, 12, d).unwrap().and_hms_opt(9, 0, 0).unwrap(), tzid: "Europe/Berlin".into() };
        e.exdates = vec![z(1), z(8), DateValue::Utc(chrono::Utc::now())];
        let c = e.to_component();
        let ex: Vec<_> = c.props.iter().filter(|p| p.name == "EXDATE").collect();
        assert_eq!(ex.len(), 2);
        assert_eq!(ex[0].value, "20261201T090000,20261208T090000");
        let back = Event::from_component(&c);
        assert!(back.is_err() || back.unwrap().exdates.len() == 3);
    }

    #[test]
    fn category_lists() {
        assert_eq!(split_text_list("Work,Red\\, Blue,  "), vec!["Work", "Red, Blue"]);
    }

    #[test]
    fn calendar_round_trip() {
        let text = "BEGIN:VCALENDAR\r\nPRODID:-//x//y//EN\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nX-WR-CALNAME:Cal\r\nBEGIN:VEVENT\r\nUID:u1\r\nDTSTAMP:20261201T000000Z\r\nDTSTART;TZID=Europe/Berlin:20261204T090000\r\nDTEND;TZID=Europe/Berlin:20261204T100000\r\nSUMMARY:A\\, B\r\nCATEGORIES:Work,Red\r\nRRULE:FREQ=WEEKLY;COUNT=3\r\nEXDATE;TZID=Europe/Berlin:20261211T090000\r\nATTENDEE;CN=X;ROLE=OPT-PARTICIPANT:mailto:x@x.test\r\nX-FOO;A=B:bar\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nDESCRIPTION:Reminder\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let cal = Calendar::parse(text).unwrap();
        assert_eq!(cal.method, Some(Method::Request));
        let e = &cal.events[0];
        assert_eq!(e.summary.as_deref(), Some("A, B"));
        assert_eq!(e.exdates.len(), 1);
        assert_eq!(e.alarms[0].trigger, Trigger::Relative { offset: -Duration::minutes(15), from_end: false });
        assert_eq!(e.x("X-FOO"), Some("bar"));
        let again = Calendar::parse(&cal.to_text()).unwrap();
        assert_eq!(again.events, cal.events);
        assert_eq!(again.method, cal.method);
        assert!(Calendar::parse("BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n").unwrap().events.is_empty());
        assert!(Calendar::parse("BEGIN:VTODO\r\nEND:VTODO\r\n").is_err());
    }
}
