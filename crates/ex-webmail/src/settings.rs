//! The settings of the client (Settings dialog): Graph's `mailboxSettings` and a few client-specific pages.
//!
//! Every value is kept where Exchange (and exmail's OWA, EWS and Outlook paths) keep it, so all clients show the
//! same settings:
//!
//! | setting | storage | read by |
//! |---|---|---|
//! | automatic replies | `ex_pim::Oof` (config `oof`, its OOF rules and settings message) | EWS Get/SetUserOofSettings, EAS, OWA, SMTP delivery |
//! | time zone, date / time format | `OWA.UserOptions` (`timezone`, `dateformat`, `timeformat`) | EWS user configuration, OWA |
//! | language | the account setting `owa.culture` (stands for `msExchUserCulture`) | OWA |
//! | working hours | `IPM.Configuration.WorkHours` in the Calendar (`Store::working_hours`) | EWS availability, Outlook, ex-assist, OWA options |
//! | first day of week, time scale | `OWA.UserOptions` (`weekstartday`, `hourincrement`) | OWA, EWS user configuration |
//! | signature, compose font, mark as read | `OWA.UserOptions` (`signaturehtml`, `composefontname`, `previewmarkasread`, ...) | OWA (`Set-MailboxMessageConfiguration`), EWS user configuration |
//! | junk e-mail lists | the account setting `junk_email` | SMTP delivery, EWS MarkAsJunk, OWA |
//! | reading pane position | `owa.layout_options` (`GlobalReadingPanePosition`) | OWA |
//! | keyboard shortcuts | `OWA.UserOptions` (`KeyboardShortcutsMode`) | EWS user configuration |
//!

use crate::api::{error, method_not_allowed, ok_json, store_error};
use crate::calendar::json_body;
use crate::event::{self, OutZone, bad};
use axum::{
    body::Body,
    http::{HeaderMap, Method, StatusCode},
    response::Response,
};
use chrono::{DateTime, Duration, DurationRound, Utc};
use ex_http::AppState;
use ex_owa::shared_options as so;
use ex_pim::{Audience, Oof, OofState};
use ex_store::{Account, WorkingHours};
use serde_json::{Map, Value, json};

/// Largest request body of a settings page (the signature page has its own).
const MAX_BODY: usize = 1 << 20;
pub(crate) const MAX_SIGNATURE: usize = 1_048_576;
/// The signature page's body: the largest signature, escaped as JSON.
const MAX_SIGNATURE_BODY: usize = 8 << 20;
/// The junk e-mail page's body (lists of up to 1024 / 65535 addresses of at most 512 characters).
const MAX_JUNK_BODY: usize = 4 << 20;
/// Longest automatic reply text (ours; Exchange sets none below the mailbox's item size).
const MAX_REPLY: usize = 128 * 1024;
const MAX_FONT_NAME: usize = 100;

/// Requests under `/me/` this module serves: `segs` is the path after `me`.
pub fn claims(segs: &[&str]) -> bool {
    match segs {
        ["mailboxSettings", ..] | ["outlook", ..] | ["settings", ..] => true,
        ["mailFolders", inbox, "messageRules", ..] => inbox.eq_ignore_ascii_case("inbox"),
        _ => false,
    }
}

pub async fn route(state: &AppState, account: &Account, segs: &[&str], method: &Method, headers: &HeaderMap, query: &str, body: Body) -> Response {
    let get = method == Method::GET || method == Method::HEAD;
    let out = event::prefer_zone(headers);
    match (segs, method) {
        (["mailboxSettings"], _) if get => mailbox_settings(state, account, &out).await,
        (["mailboxSettings"], &Method::PATCH) => patch_mailbox_settings(state, account, body, &out).await,
        (["mailboxSettings"], _) => method_not_allowed("GET, PATCH"),
        (["outlook", "supportedTimeZones"], _) if get => supported_time_zones(),
        (["outlook", "supportedLanguages"], _) if get => supported_languages(state),
        (["outlook", "supportedTimeZones" | "supportedLanguages"], _) => method_not_allowed("GET"),
        (["settings", "regionalFormats"], _) if get => regional_formats(state, account, query).await,
        (["settings", "regionalFormats"], _) => method_not_allowed("GET"),
        (["settings", "retentionPolicies"], _) if get => retention_policies(state, account).await,
        (["settings", "retentionPolicies"], _) => method_not_allowed("GET"),
        (["settings", page @ ("signature" | "compose" | "messageHandling" | "junkEmail" | "layout" | "calendar" | "accessibility")], _) if get => {
            get_page(state, account, page).await
        }
        (["settings", page @ ("signature" | "compose" | "messageHandling" | "junkEmail" | "layout" | "calendar" | "accessibility")], &Method::PATCH) => {
            let cap = match *page {
                "signature" => MAX_SIGNATURE_BODY,
                "junkEmail" => MAX_JUNK_BODY,
                _ => MAX_BODY,
            };
            let o = tri!(json_body(body, cap).await);
            match patch_page(state, account, page, &o).await {
                Ok(()) => get_page(state, account, page).await,
                Err(r) => r,
            }
        }
        (["settings", "signature" | "compose" | "messageHandling" | "junkEmail" | "layout" | "calendar" | "accessibility"], _) => method_not_allowed("GET, PATCH"),
        (["mailFolders", _, "messageRules", rest @ ..], _) => crate::rules::route(state, account, rest, method, query, body).await,
        _ => error(StatusCode::NOT_FOUND, "ResourceNotFound", "Unknown resource."),
    }
}

// ---------------------------------------------------------------------------------------------- helpers

async fn stored(state: &AppState, account: &Account, key: &str) -> Map<String, Value> {
    match state.store.get_config(account.id, key).await {
        Ok(Some(Value::Object(m))) => m,
        _ => Map::new(),
    }
}

/// Only these members may be in a page's PATCH body.
fn only(o: &Map<String, Value>, allowed: &[&str]) -> Result<(), Response> {
    match o.keys().find(|k| !k.starts_with("@odata.") && !allowed.contains(&k.as_str())) {
        Some(k) => Err(bad("BadRequest", &format!("Property '{k}' is not supported here."))),
        None => Ok(()),
    }
}

fn opt_bool(o: &Map<String, Value>, k: &str) -> Result<Option<bool>, Response> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(bad("BadRequest", &format!("{k} must be true or false."))),
    }
}

fn opt_str<'a>(o: &'a Map<String, Value>, k: &str, max: usize) -> Result<Option<&'a str>, Response> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.encode_utf16().count() <= max => Ok(Some(s.as_str())),
        Some(Value::String(_)) => Err(bad("BadRequest", &format!("{k} is too long."))),
        Some(_) => Err(bad("BadRequest", &format!("{k} must be a string."))),
    }
}

fn opt_int(o: &Map<String, Value>, k: &str, lo: i64, hi: i64) -> Result<Option<i64>, Response> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_i64() {
            Some(n) if (lo..=hi).contains(&n) => Ok(Some(n)),
            _ => Err(bad("BadRequest", &format!("{k} is out of range. The valid range is from {lo} to {hi}."))),
        },
    }
}

/// The HTML of a stored message (signature, automatic reply) as the client may show it: through OWA's filter.
fn shown_html(stored: &str) -> String {
    if stored.trim().is_empty() {
        return String::new();
    }
    ex_owa::htmlfilter::filter(stored, false).0.trim().to_owned()
}

// ---------------------------------------------------------------------------------------------- mailboxSettings

fn status_name(s: OofState) -> &'static str {
    match s {
        OofState::Disabled => "disabled",
        OofState::Enabled => "alwaysEnabled",
        OofState::Scheduled => "scheduled",
    }
}

fn parse_status(s: &str) -> Option<OofState> {
    match s {
        "disabled" => Some(OofState::Disabled),
        "alwaysEnabled" => Some(OofState::Enabled),
        "scheduled" => Some(OofState::Scheduled),
        _ => None,
    }
}

fn audience_name(a: Audience) -> &'static str {
    match a {
        Audience::None => "none",
        Audience::Known => "contactsOnly",
        Audience::All => "all",
    }
}

fn parse_audience(s: &str) -> Option<Audience> {
    match s {
        "none" => Some(Audience::None),
        "contactsOnly" => Some(Audience::Known),
        "all" => Some(Audience::All),
        _ => None,
    }
}

/// The window `Get-MailboxAutoReplyConfiguration` shows for a setting that is not scheduled: the current hour and the
/// 24 hours after it (ex-owa `options::default_window`).
fn default_window(now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    let start = now.duration_trunc(Duration::hours(1)).unwrap_or(now);
    (start, start + Duration::hours(24))
}

fn oof_json(oof: &Oof, out: &OutZone) -> Value {
    let (start, end) = match (oof.start, oof.end) {
        (Some(s), Some(e)) => (s, e),
        _ => default_window(Utc::now()),
    };
    json!({
        "status": status_name(oof.state),
        "externalAudience": audience_name(oof.external_audience),
        "internalReplyMessage": shown_html(&oof.internal_reply),
        "externalReplyMessage": shown_html(&oof.external_reply),
        "scheduledStartDateTime": event::dtz_json(start, out),
        "scheduledEndDateTime": event::dtz_json(end, out),
    })
}

struct Regional {
    culture: String,
    time_zone: String,
    date_format: String,
    time_format: String,
}

async fn regional(state: &AppState, account: &Account) -> Regional {
    let reg = so::load_regional(state, account).await;
    let culture = reg.culture_or_default().to_owned();
    let (d, t) = so::culture_patterns(state, &culture);
    let date_format = ex_ews::mailbox_option(&state.store, account.id, "dateformat").await.filter(|v| !v.is_empty()).unwrap_or(d);
    let time_format = ex_ews::mailbox_option(&state.store, account.id, "timeformat").await.filter(|v| !v.is_empty()).unwrap_or(t);
    Regional { culture, time_zone: reg.time_zone_or_default().to_owned(), date_format, time_format }
}

fn language_name(state: &AppState, culture: &str) -> String {
    state
        .config
        .owa
        .client_dir
        .as_deref()
        .and_then(|d| so::find_culture(d, culture))
        .map(|c| c.native)
        .unwrap_or_else(|| if culture.eq_ignore_ascii_case("en-US") { "English (United States)".to_owned() } else { culture.to_owned() })
}

const DAY_NAMES: [&str; 7] = ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];

/// The working hours as Exchange reads them (`WorkingHoursAdapter.InternalFill`: the WorkHours message of the Calendar);
/// a mailbox without one shows the defaults (Monday to Friday, 8:00 to 17:00) in its own time zone.
async fn working_hours(state: &AppState, account: &Account, mailbox_zone: &str) -> Result<(u8, u16, u16, ex_store::WorkHoursZone), Response> {
    let w = state.store.working_hours(account.id).await.map_err(store_error)?;
    if !w.is_default {
        return Ok((w.days, w.start_minutes, w.end_minutes, w.time_zone));
    }
    Ok((62, 480, 1020, so::work_hours_zone(mailbox_zone)))
}

async fn mailbox_settings(state: &AppState, account: &Account, out: &OutZone) -> Response {
    let oof = match Oof::load(&state.store, account.id).await {
        Ok(o) => o,
        Err(e) => return store_error(e),
    };
    let r = regional(state, account).await;
    let (days, start, end, zone) = tri!(working_hours(state, account, &r.time_zone).await);
    ok_json(json!({
        "automaticRepliesSetting": oof_json(&oof, out),
        "timeZone": r.time_zone,
        "language": { "locale": r.culture, "displayName": language_name(state, &r.culture) },
        "dateFormat": r.date_format,
        "timeFormat": r.time_format,
        "workingHours": crate::schedule::hours_json(days, start, end, &zone),
    }))
}

/// A Windows time zone of OWA's list (`DateTimeUtilities.IsValidTimeZoneKeyName`) for a Windows or IANA name.
fn windows_zone(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 100 {
        return None;
    }
    if so::valid_time_zone(name) {
        return Some(name.to_owned());
    }
    ex_cal::Zone::resolve(name).and_then(|z| z.windows_name()).filter(|w| so::valid_time_zone(w))
}

/// `HH:MM[:SS[.fffffff]]` on a whole minute, as minutes after midnight (24:00 allowed for an end).
fn parse_clock(s: &str) -> Option<u16> {
    let s = s.trim();
    let (hm, rest) = match s.match_indices(':').nth(1) {
        Some((i, _)) => (&s[..i], &s[i + 1..]),
        None => (s, ""),
    };
    let (h, m) = hm.split_once(':')?;
    let (h, m): (u16, u16) = (h.parse().ok()?, m.parse().ok()?);
    if !rest.is_empty() && !rest.split('.').all(|p| p.bytes().all(|b| b == b'0') && !p.is_empty()) {
        return None;
    }
    (h < 24 && m < 60 || h == 24 && m == 0).then_some(h * 60 + m)
}

struct HoursPatch {
    days: u8,
    start: u16,
    end: u16,
    zone: Option<String>,
}

fn parse_working_hours(v: &Value) -> Result<HoursPatch, Response> {
    let o = v.as_object().ok_or_else(|| bad("BadRequest", "workingHours must be an object."))?;
    only(o, &["daysOfWeek", "startTime", "endTime", "timeZone"])?;
    let mut days = 0u8;
    match o.get("daysOfWeek") {
        Some(Value::Array(a)) if a.len() <= 7 => {
            for d in a {
                let i = d.as_str().and_then(|d| DAY_NAMES.iter().position(|n| n.eq_ignore_ascii_case(d))).ok_or_else(|| bad("BadRequest", "daysOfWeek holds an unknown day."))?;
                days |= 1 << i;
            }
        }
        _ => return Err(bad("BadRequest", "workingHours.daysOfWeek is required.")),
    }
    let clock = |k: &str| o.get(k).and_then(Value::as_str).and_then(parse_clock).ok_or_else(|| bad("BadRequest", &format!("workingHours.{k} must be a time of day (HH:MM:SS).")));
    let (start, end) = (clock("startTime")?, clock("endTime")?);
    if start >= end {
        return Err(bad("BadRequest", "The end of the working hours must be after their start."));
    }
    let zone = match o.get("timeZone") {
        None | Some(Value::Null) => None,
        Some(z) => {
            let n = z.get("name").and_then(Value::as_str).unwrap_or_default();
            Some(windows_zone(n).ok_or_else(|| bad("ErrorInvalidTimeZone", "The specified time zone isn't valid."))?)
        }
    };
    Ok(HoursPatch { days, start, end, zone })
}

/// `WorkingHoursAdapter.InternalSave`: the WorkHours message (created in the given zone, else the mailbox's), which OWA's
/// options, EWS and Outlook read.
async fn save_working_hours(state: &AppState, account: &Account, p: &HoursPatch, mailbox_zone: &str) -> Result<(), Response> {
    let mut w: WorkingHours = state.store.working_hours(account.id).await.map_err(store_error)?;
    if w.is_default || p.zone.is_some() {
        w.time_zone = so::work_hours_zone(p.zone.as_deref().unwrap_or(mailbox_zone));
    }
    w.days = p.days;
    w.start_minutes = p.start;
    w.end_minutes = p.end;
    w.is_default = false;
    state.store.set_working_hours(account.id, &w).await.map_err(store_error)
}

fn oof_error(message: &str) -> Response {
    bad("ErrorInvalidScheduledOofDuration", message)
}

/// The changes of an `automaticRepliesSetting` over the stored setting, checked like `SetMailboxAutoReplyConfiguration`
/// (ex-owa `options::set_auto_reply`): a scheduled setting gets the default window for a missing end, and needs a start
/// before its end and an end in the future.
fn apply_oof(oof: &mut Oof, v: &Value) -> Result<(), Response> {
    let o = v.as_object().ok_or_else(|| bad("BadRequest", "automaticRepliesSetting must be an object."))?;
    only(o, &["status", "externalAudience", "internalReplyMessage", "externalReplyMessage", "scheduledStartDateTime", "scheduledEndDateTime"])?;
    if let Some(s) = opt_str(o, "status", 20)? {
        oof.state = parse_status(s).ok_or_else(|| bad("BadRequest", "status must be disabled, alwaysEnabled or scheduled."))?;
    }
    if let Some(a) = opt_str(o, "externalAudience", 20)? {
        oof.external_audience = parse_audience(a).ok_or_else(|| bad("BadRequest", "externalAudience must be none, contactsOnly or all."))?;
    }
    if let Some(m) = opt_str(o, "internalReplyMessage", MAX_REPLY)? {
        oof.internal_reply = so::normalize_message_html(m);
    }
    if let Some(m) = opt_str(o, "externalReplyMessage", MAX_REPLY)? {
        oof.external_reply = so::normalize_message_html(m);
    }
    for (k, slot) in [("scheduledStartDateTime", 0), ("scheduledEndDateTime", 1)] {
        if let Some(v) = o.get(k).filter(|v| !v.is_null()) {
            let (t, _, _) = event::parse_dtz(v, k)?;
            if slot == 0 { oof.start = Some(t) } else { oof.end = Some(t) }
        }
    }
    if oof.state == OofState::Scheduled {
        let (s, e) = default_window(Utc::now());
        oof.start.get_or_insert(s);
        oof.end.get_or_insert(e);
        if let (Some(s), Some(e)) = (oof.start, oof.end) {
            if s >= e {
                return Err(oof_error("The end time that you entered occurs before the start time. The start time must occur before the end time."));
            }
            if e <= Utc::now() {
                return Err(oof_error("The end time that you entered occurs before the current time."));
            }
        }
    }
    Ok(())
}

/// A culture of the client (`Set-MailboxRegionalConfiguration -Language`): one of the client's culture files when OWA's
/// client is installed, else any well-formed culture name.
fn culture_of(state: &AppState, name: &str) -> Option<String> {
    match state.config.owa.client_dir.as_deref() {
        Some(dir) if !so::supported_cultures(dir).is_empty() => so::find_culture(dir, name).map(|c| c.name),
        _ => (!name.is_empty() && name.len() <= 20 && name.split('-').all(|p| (1..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))).then(|| name.to_owned()),
    }
}

async fn patch_mailbox_settings(state: &AppState, account: &Account, body: Body, out: &OutZone) -> Response {
    let o = tri!(json_body(body, MAX_BODY).await);
    tri!(only(&o, &["automaticRepliesSetting", "timeZone", "language", "dateFormat", "timeFormat", "workingHours"]));
    // Everything is checked before anything is saved.
    let mut oof = match Oof::load(&state.store, account.id).await {
        Ok(o) => o,
        Err(e) => return store_error(e),
    };
    let oof_patch = o.get("automaticRepliesSetting").filter(|v| !v.is_null());
    if let Some(v) = oof_patch {
        tri!(apply_oof(&mut oof, v));
    }
    let before = regional(state, account).await;
    let zone = match tri!(opt_str(&o, "timeZone", 100)) {
        Some(z) => Some(match windows_zone(z) {
            Some(w) => w,
            None => return bad("ErrorInvalidTimeZone", "The specified time zone isn't valid."),
        }),
        None => None,
    };
    let locale = match o.get("language").filter(|v| !v.is_null()) {
        None => None,
        Some(l) => {
            let name = l.get("locale").and_then(Value::as_str).unwrap_or_default().trim();
            match culture_of(state, name) {
                Some(c) => Some(c),
                None => return bad("ErrorInvalidCulture", &format!("The culture \"{name}\" isn't supported.")),
            }
        }
    };
    let culture = locale.clone().unwrap_or_else(|| before.culture.clone());
    let date = tri!(opt_str(&o, "dateFormat", 64)).map(str::to_owned);
    let time = tri!(opt_str(&o, "timeFormat", 64)).map(str::to_owned);
    // A new language without formats takes the language's own (`SetUserLocale`); given formats must be ones of the
    // language (`MailboxRegionalConfiguration.ValidateWrite`, the date first).
    let language_changed = locale.as_deref().is_some_and(|l| !l.eq_ignore_ascii_case(&before.culture));
    let (default_date, default_time) = so::culture_patterns(state, &culture);
    let date = date.or_else(|| language_changed.then(|| default_date.clone()));
    let time = time.or_else(|| language_changed.then(|| default_time.clone()));
    let (dates, times) = so::valid_formats(state, &culture);
    if let Some(d) = &date
        && *d != default_date
        && !so::format_ok(&dates, d)
    {
        return bad("ErrorInvalidDateFormat", &format!("DateFormat \"{d}\" isn't valid for current language setting \"{culture}\". Valid formats include \"{dates}\"."));
    }
    if let Some(t) = &time
        && *t != default_time
        && !so::format_ok(&times, t)
    {
        return bad("ErrorInvalidTimeFormat", &format!("The TimeFormat \"{t}\" isn't valid for current language setting \"{culture}\". Valid formats include \"{times}\"."));
    }
    let hours = match o.get("workingHours").filter(|v| !v.is_null()) {
        Some(v) => Some(tri!(parse_working_hours(v))),
        None => None,
    };

    if locale.is_some() || zone.is_some() {
        let reg = so::load_regional(state, account).await;
        let zone = zone.clone().unwrap_or_else(|| before.time_zone.clone());
        if let Err(e) = so::save_regional(state, account, &culture, &zone, reg.optimized).await {
            return store_error(e);
        }
    }
    let mut entries: Vec<(&str, &str, &str)> = Vec::new();
    if let Some(d) = &date {
        entries.push(("dateformat", "String", d));
    }
    if let Some(t) = &time {
        entries.push(("timeformat", "String", t));
    }
    if !entries.is_empty()
        && let Err(e) = ex_ews::set_mailbox_options(&state.store, account.id, &entries).await
    {
        return store_error(e);
    }
    if let Some(h) = &hours {
        let mailbox_zone = zone.clone().unwrap_or_else(|| before.time_zone.clone());
        tri!(save_working_hours(state, account, h, &mailbox_zone).await);
    }
    if oof_patch.is_some() {
        if let Ok(snap) = ex_http::directory(state).snapshot().await {
            oof.apply_policy(snap.account(account.id).is_none_or(|a| a.allow_external_oofs()));
        }
        if let Err(e) = oof.save(&state.store, account.id).await {
            return store_error(e);
        }
    }
    mailbox_settings(state, account, out).await
}

fn supported_time_zones() -> Response {
    let value: Vec<Value> = so::time_zones().into_iter().map(|(name, key)| json!({ "alias": key, "displayName": name })).collect();
    ok_json(json!({ "value": value }))
}

fn supported_languages(state: &AppState) -> Response {
    let mut value: Vec<Value> = state
        .config
        .owa
        .client_dir
        .as_deref()
        .map(so::supported_cultures)
        .unwrap_or_default()
        .into_iter()
        .map(|c| json!({ "locale": c.name, "displayName": c.native }))
        .collect();
    if value.is_empty() {
        value.push(json!({ "locale": "en-US", "displayName": "English (United States)" }));
    }
    ok_json(json!({ "value": value }))
}

/// `GET /me/settings/regionalFormats?locale=`: the date and time formats a language accepts and its defaults.
async fn regional_formats(state: &AppState, account: &Account, query: &str) -> Response {
    let asked = query.split('&').filter_map(|p| p.split_once('=')).find(|(k, _)| *k == "locale").map(|(_, v)| percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned());
    let culture = match asked {
        Some(l) => match culture_of(state, l.trim()) {
            Some(c) => c,
            None => return bad("ErrorInvalidCulture", &format!("The culture \"{}\" isn't supported.", l.chars().take(40).collect::<String>())),
        },
        None => regional(state, account).await.culture,
    };
    let (dates, times) = so::valid_formats(state, &culture);
    let (d, t) = so::culture_patterns(state, &culture);
    let list = |s: &str, first: &str| {
        let mut v: Vec<String> = vec![first.to_owned()];
        v.extend(s.split(", ").filter(|p| !p.is_empty() && *p != first).map(str::to_owned));
        v
    };
    ok_json(json!({ "locale": culture, "defaultDateFormat": d, "defaultTimeFormat": t, "dateFormats": list(&dates, &d), "timeFormats": list(&times, &t) }))
}

// ---------------------------------------------------------------------------------------------- the client's pages

/// `PreviewMarkAsReadBehavior`.
const MARK_AS_READ: [&str; 3] = ["delayed", "onSelectionChange", "never"];
/// `ReadReceiptResponse`: `DoNotAutomaticallySend` asks.
const READ_RECEIPTS: [&str; 3] = ["ask", "always", "never"];
/// `ReadingPanePosition`.
const READING_PANE: [&str; 3] = ["off", "right", "bottom"];
/// `KeyboardShortcutsMode`; "Owa" is the Outlook scheme.
/// `MailFormat`, the compose format (`DefaultFormat`).
const COMPOSE_FORMAT: [&str; 2] = ["html", "plainText"];
/// `AfterMoveOrDeleteBehavior`, what the reading pane shows after a message is moved or deleted.
const AFTER_MOVE: [&str; 3] = ["previous", "next", "returnToView"];
/// OWA's `blockexternalcontent` user option.
const BLOCK_EXTERNAL_KEY: &str = "blockexternalcontent";
const MAX_FONT_FLAGS: i64 = 7;
const SHORTCUTS: [&str; 5] = ["hotmail", "off", "yahoo", "gmail", "outlook"];

fn message_option(m: &Map<String, Value>, defaults: &Value, k: &str) -> Value {
    m.get(k).cloned().unwrap_or_else(|| defaults[k].clone())
}

/// The Inbox's user configuration `Inference.FocusedInbox` (a dictionary) and its `Inference.IsFocusedInboxDefaultOn`
/// entry (`FocusedInboxConfiguration`); exmail's web mail has it on until it is switched off.
const FOCUSED_CONFIG: &str = "Inference.FocusedInbox";
const FOCUSED_KEY: &str = "Inference.IsFocusedInboxDefaultOn";

/// OWA's `blockexternalcontent`: pictures from the web in messages of
/// senders the user does not trust are not downloaded.
pub(crate) async fn block_external_content(state: &AppState, account: &Account) -> bool {
    ex_ews::mailbox_option(&state.store, account.id, BLOCK_EXTERNAL_KEY).await.map(|v| !v.trim().eq_ignore_ascii_case("false")).unwrap_or(true)
}

pub(crate) async fn focused_inbox(state: &AppState, account: &Account) -> bool {
    ex_ews::inbox_dictionary_bool(&state.store, account.id, FOCUSED_CONFIG, FOCUSED_KEY).await.unwrap_or(true)
}

async fn get_page(state: &AppState, account: &Account, page: &str) -> Response {
    let v = match page {
        "signature" | "compose" | "messageHandling" => {
            let m = so::message_options(state, account).await;
            let d = so::message_defaults();
            let g = |k: &str| message_option(&m, &d, k);
            match page {
                "signature" => json!({
                    "html": shown_html(g("SignatureHtml").as_str().unwrap_or_default()),
                    "autoAddOnNew": g("AutoAddSignature").as_bool().unwrap_or(false),
                    "autoAddOnReply": g("AutoAddSignatureOnReply").as_bool().unwrap_or(false),
                }),
                "compose" => json!({
                    "fontName": g("DefaultFontName"),
                    "fontSize": g("DefaultFontSize"),
                    "fontColor": g("DefaultFontColor"),
                    "fontFlags": g("DefaultFontFlags"),
                    "format": COMPOSE_FORMAT.get(g("DefaultFormat").as_u64().unwrap_or(0) as usize).copied().unwrap_or("html"),
                }),
                _ => json!({
                    "markAsRead": MARK_AS_READ.get(g("PreviewMarkAsReadBehavior").as_u64().unwrap_or(1) as usize).copied().unwrap_or("onSelectionChange"),
                    "markAsReadDelaySeconds": g("PreviewMarkAsReadDelaytime"),
                    "readReceipts": READ_RECEIPTS.get(g("ReadReceiptResponse").as_u64().unwrap_or(0) as usize).copied().unwrap_or("ask"),
                    "afterMoveOrDelete": AFTER_MOVE.get(g("AfterMoveOrDeleteBehavior").as_u64().unwrap_or(1) as usize).copied().unwrap_or("next"),
                }),
            }
        }
        "junkEmail" => {
            let c = stored(state, account, so::JUNK_KEY).await;
            let list = |k: &str| -> Vec<String> { c.get(k).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect() };
            let mut trusted: Vec<String> = Vec::new();
            for e in list("TrustedSendersAndDomains").into_iter().chain(list("TrustedRecipientsAndDomains")) {
                let e = e.trim_start_matches('@').to_owned();
                if !trusted.iter().any(|x| x.eq_ignore_ascii_case(&e)) {
                    trusted.push(e);
                }
            }
            let flag = |k: &str, d: bool| c.get(k).and_then(Value::as_bool).unwrap_or(d);
            json!({
                "enabled": flag("Enabled", true),
                "contactsTrusted": flag("ContactsTrusted", false),
                "trustedListsOnly": flag("TrustedListsOnly", false),
                "trustedSendersAndDomains": trusted,
                "blockedSendersAndDomains": list("BlockedSendersAndDomains"),
                "blockExternalContent": block_external_content(state, account).await,
            })
        }
        "layout" => {
            let l = stored(state, account, so::LAYOUT_KEY).await;
            let pos = l.get("GlobalReadingPanePosition").and_then(Value::as_u64).unwrap_or(1) as usize;
            let focused = focused_inbox(state, account).await;
            json!({ "readingPanePosition": READING_PANE.get(pos).copied().unwrap_or("right"), "focusedInbox": focused })
        }
        "calendar" => {
            let c = so::calendar_options(state, account).await;
            let day = c.get("WeekStartDay").and_then(Value::as_u64).filter(|d| *d < 7).unwrap_or(0) as usize;
            let scale = c.get("TimeIncrement").and_then(Value::as_u64).filter(|t| matches!(t, 15 | 30)).unwrap_or(30);
            let flag = |k: &str, d: bool| c.get(k).and_then(Value::as_bool).unwrap_or(d);
            let num = |k: &str, d: u64| c.get(k).and_then(Value::as_u64).unwrap_or(d);
            json!({
                "firstDayOfWeek": DAY_NAMES[day], "timeScale": scale,
                "showWeekNumbers": flag("ShowWeekNumbers", false),
                "remindersEnabled": flag("RemindersEnabled", true),
                "reminderSoundEnabled": flag("ReminderSoundEnabled", true),
                "defaultReminderMinutes": num("DefaultReminderTime", 15),
                "defaultMeetingDuration": num("DefaultMeetingDuration", 30),
            })
        }
        _ => {
            let mode = ex_ews::mailbox_option(&state.store, account.id, "KeyboardShortcutsMode").await.and_then(|v| v.parse::<usize>().ok()).unwrap_or(4);
            let m = so::message_options(state, account).await;
            json!({ "keyboardShortcuts": SHORTCUTS.get(mode).copied().unwrap_or("outlook"), "preferAccessibleContent": m.get("PreferAccessibleContent").and_then(Value::as_bool).unwrap_or(false) })
        }
    };
    ok_json(v)
}

fn enum_member(o: &Map<String, Value>, k: &str, names: &[&str]) -> Result<Option<usize>, Response> {
    match opt_str(o, k, 40)? {
        None => Ok(None),
        Some(s) => names.iter().position(|n| *n == s).map(Some).ok_or_else(|| bad("BadRequest", &format!("{k} must be one of {}.", names.join(", ")))),
    }
}

/// A junk e-mail list of the request: valid entries (`JunkEmailCollection`), no duplicates, at most `max`.
fn junk_list(o: &Map<String, Value>, k: &str, label: &str, max: usize) -> Result<Option<Vec<String>>, Response> {
    let Some(v) = o.get(k).filter(|v| !v.is_null()) else { return Ok(None) };
    let a = v.as_array().ok_or_else(|| bad("BadRequest", &format!("{k} must be a list.")))?;
    let mut out: Vec<String> = Vec::new();
    for e in a {
        let e = e.as_str().ok_or_else(|| bad("BadRequest", &format!("{k} must be a list of addresses.")))?.trim();
        if !so::valid_junk_entry(e) {
            return Err(bad("ErrorInvalidJunkEntry", &format!("\"{}\" is an invalid address and can't be added to {label}.", e.chars().take(80).collect::<String>())));
        }
        if !out.iter().any(|x| x.eq_ignore_ascii_case(e)) {
            out.push(e.to_owned());
        }
        if out.len() > max {
            return Err(bad("ErrorJunkListTooLong", &format!("The list of {label} is too long.")));
        }
    }
    Ok(Some(out))
}

async fn patch_page(state: &AppState, account: &Account, page: &str, o: &Map<String, Value>) -> Result<(), Response> {
    match page {
        "signature" => {
            only(o, &["html", "autoAddOnNew", "autoAddOnReply"])?;
            let html = opt_str(o, "html", MAX_SIGNATURE)?;
            let (new, reply) = (opt_bool(o, "autoAddOnNew")?, opt_bool(o, "autoAddOnReply")?);
            let mut m: Vec<(String, Value)> = Vec::new();
            if let Some(h) = html {
                // As `SetMailboxMessageConfiguration` stores it (ex-owa `options_mail::set_message`), with the text form
                // the mobile and EAS paths read.
                m.push(("SignatureHtml".into(), json!(so::normalize_message_html(h))));
                m.push(("SignatureText".into(), json!(so::html_to_text(h).trim())));
            }
            if let Some(b) = new {
                m.push(("AutoAddSignature".into(), json!(b)));
            }
            if let Some(b) = reply {
                m.push(("AutoAddSignatureOnReply".into(), json!(b)));
            }
            so::set_message_options(state, account, &m).await.map_err(store_error)
        }
        "compose" => {
            only(o, &["fontName", "fontSize", "fontColor", "fontFlags", "format"])?;
            let flags = opt_int(o, "fontFlags", 0, MAX_FONT_FLAGS)?;
            let format = enum_member(o, "format", &COMPOSE_FORMAT)?;
            let name = opt_str(o, "fontName", MAX_FONT_NAME)?;
            let size = opt_int(o, "fontSize", 1, 72)?;
            let color = opt_str(o, "fontColor", 7)?;
            if let Some(c) = color
                && !(c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err(bad("BadRequest", "fontColor must be a color like #000000."));
            }
            let mut m: Vec<(String, Value)> = Vec::new();
            if let Some(n) = name {
                m.push(("DefaultFontName".into(), json!(n.trim())));
            }
            if let Some(s) = size {
                m.push(("DefaultFontSize".into(), json!(s)));
            }
            if let Some(c) = color {
                m.push(("DefaultFontColor".into(), json!(c.to_ascii_uppercase())));
            }
            if let Some(f) = flags {
                m.push(("DefaultFontFlags".into(), json!(f)));
            }
            if let Some(f) = format {
                m.push(("DefaultFormat".into(), json!(f)));
            }
            so::set_message_options(state, account, &m).await.map_err(store_error)
        }
        "messageHandling" => {
            only(o, &["markAsRead", "markAsReadDelaySeconds", "readReceipts", "afterMoveOrDelete"])?;
            let after = enum_member(o, "afterMoveOrDelete", &AFTER_MOVE)?;
            let behavior = enum_member(o, "markAsRead", &MARK_AS_READ)?;
            let receipts = enum_member(o, "readReceipts", &READ_RECEIPTS)?;
            let delay = opt_int(o, "markAsReadDelaySeconds", 0, 30)?;
            let mut m: Vec<(String, Value)> = Vec::new();
            if let Some(b) = behavior {
                m.push(("PreviewMarkAsReadBehavior".into(), json!(b)));
            }
            if let Some(d) = delay {
                m.push(("PreviewMarkAsReadDelaytime".into(), json!(d)));
            }
            if let Some(r) = receipts {
                m.push(("ReadReceiptResponse".into(), json!(r)));
            }
            if let Some(a) = after {
                m.push(("AfterMoveOrDeleteBehavior".into(), json!(a)));
            }
            so::set_message_options(state, account, &m).await.map_err(store_error)
        }
        "junkEmail" => {
            only(o, &["enabled", "contactsTrusted", "trustedListsOnly", "trustedSendersAndDomains", "blockedSendersAndDomains", "blockExternalContent"])?;
            let block_external = opt_bool(o, "blockExternalContent")?;
            let blocked = junk_list(o, "blockedSendersAndDomains", "Blocked Senders", so::MAX_BLOCKED)?;
            let trusted = junk_list(o, "trustedSendersAndDomains", "Safe Senders", so::MAX_TRUSTED)?;
            let flags = [("Enabled", opt_bool(o, "enabled")?), ("ContactsTrusted", opt_bool(o, "contactsTrusted")?), ("TrustedListsOnly", opt_bool(o, "trustedListsOnly")?)];
            let mut c = stored(state, account, so::JUNK_KEY).await;
            let read = c.clone();
            let mut given = Vec::new();
            if blocked.is_some() {
                given.push("BlockedSendersAndDomains");
            }
            if trusted.is_some() {
                given.extend(["TrustedSendersAndDomains", "TrustedRecipientsAndDomains"]);
            }
            if let Some(b) = blocked {
                c.insert("BlockedSendersAndDomains".into(), json!(b));
            }
            if let Some(t) = trusted {
                c.insert("TrustedRecipientsAndDomains".into(), json!(t));
                c.insert("TrustedSendersAndDomains".into(), json!(t));
            }
            for (k, v) in flags {
                if let Some(b) = v {
                    c.insert(k.into(), json!(b));
                }
            }
            state.store.save_junk_config(account.id, so::JUNK_KEY, read, c, &given).await.map_err(store_error)?;
            if let Some(b) = block_external {
                ex_ews::set_mailbox_options(&state.store, account.id, &[(BLOCK_EXTERNAL_KEY, "Boolean", if b { "true" } else { "false" })]).await.map_err(store_error)?;
            }
            Ok(())
        }
        "layout" => {
            only(o, &["readingPanePosition", "focusedInbox"])?;
            if let Some(on) = opt_bool(o, "focusedInbox")? {
                ex_ews::set_inbox_dictionary_bool(&state.store, account.id, FOCUSED_CONFIG, FOCUSED_KEY, on).await.map_err(|_| bad("ErrorInternalServerError", "The setting could not be saved."))?;
            }
            if let Some(p) = enum_member(o, "readingPanePosition", &READING_PANE)? {
                // Only this member: OWA's `SetLayoutSettings` keeps the others in the same setting.
                let mut l = stored(state, account, so::LAYOUT_KEY).await;
                let read = l.clone();
                l.insert("GlobalReadingPanePosition".into(), json!(p));
                state.store.save_config_object(account.id, so::LAYOUT_KEY, read, l, ex_store::Shape::Record(&[]), &[]).await.map_err(store_error)?;
            }
            Ok(())
        }
        "calendar" => {
            only(o, &["firstDayOfWeek", "timeScale", "showWeekNumbers", "remindersEnabled", "reminderSoundEnabled", "defaultReminderMinutes", "defaultMeetingDuration"])?;
            let day = enum_member(o, "firstDayOfWeek", &DAY_NAMES)?;
            let scale = match o.get("timeScale") {
                None | Some(Value::Null) => None,
                Some(v) => match v.as_i64() {
                    Some(n @ (15 | 30)) => Some(n),
                    _ => return Err(bad("BadRequest", "timeScale must be 15 or 30.")),
                },
            };
            // Only the members the request carries, as `OWA.UserOptions` entries (what OWA's `Set-MailboxCalendarConfiguration` writes).
            let mut c: Vec<(String, Value)> = Vec::new();
            if let Some(d) = day {
                c.push(("WeekStartDay".into(), json!(d)));
            }
            if let Some(s) = scale {
                c.push(("TimeIncrement".into(), json!(s)));
            }
            for (key, member) in [("showWeekNumbers", "ShowWeekNumbers"), ("remindersEnabled", "RemindersEnabled"), ("reminderSoundEnabled", "ReminderSoundEnabled")] {
                if let Some(b) = opt_bool(o, key)? {
                    c.push((member.into(), json!(b)));
                }
            }
            for (key, member, min, max) in [("defaultReminderMinutes", "DefaultReminderTime", 0, 20160), ("defaultMeetingDuration", "DefaultMeetingDuration", 5, 1440)] {
                match o.get(key) {
                    None | Some(Value::Null) => {}
                    Some(v) => match v.as_i64().filter(|n| (min..=max).contains(n)) {
                        Some(n) => c.push((member.into(), json!(n))),
                        None => return Err(bad("BadRequest", &format!("{key} must be {min} to {max}."))),
                    },
                }
            }
            so::set_calendar_options(state, account, &c).await.map_err(store_error)
        }
        _ => {
            only(o, &["keyboardShortcuts", "preferAccessibleContent"])?;
            if let Some(b) = opt_bool(o, "preferAccessibleContent")? {
                so::set_message_options(state, account, &[("PreferAccessibleContent".into(), json!(b))]).await.map_err(store_error)?;
            }
            if let Some(i) = enum_member(o, "keyboardShortcuts", &SHORTCUTS)? {
                // The client has the Outlook scheme and none.
                if !matches!(SHORTCUTS[i], "outlook" | "off") {
                    return Err(bad("BadRequest", "keyboardShortcuts must be outlook or off."));
                }
                ex_ews::set_mailbox_options(&state.store, account.id, &[("KeyboardShortcutsMode", "Integer32", &i.to_string())]).await.map_err(store_error)?;
            }
            Ok(())
        }
    }
}

/// `GET /me/settings/retentionPolicies`: the tags of the mailbox's retention policy (Settings > Mail > Retention policies,
/// read-only), the list Exchange's `GetUserRetentionPolicyTags` answers from the Inbox's `MRM` configuration: the default
/// policy (type `All`), the folder policies and the personal tags the user may apply.
async fn retention_policies(state: &AppState, account: &Account) -> Response {
    let cfg = match state.store.mrm_config(account.id).await {
        Ok(c) => c.unwrap_or_default(),
        Err(e) => return store_error(e),
    };
    let tags: Vec<Value> = cfg
        .tags
        .iter()
        .filter(|t| t.is_visible)
        .map(|t| {
            let (days, action) = t.content.first().map_or((0, "None".to_owned()), |c| (c.age_days as i64, c.action.clone()));
            json!({
                "id": t.retention_id.to_string(),
                "name": t.name,
                "description": t.comment,
                "type": t.kind,
                "isArchive": t.is_archive,
                "retentionDays": days,
                "action": action,
            })
        })
        .collect();
    ok_json(json!({ "value": tags }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_times() {
        assert_eq!(parse_clock("08:00:00.0000000"), Some(480));
        assert_eq!(parse_clock("17:30"), Some(1050));
        assert_eq!(parse_clock("24:00:00"), Some(1440));
        for bad in ["24:01", "8", "08:60", "08:00:01", "x:00", "08:00:00.5", ""] {
            assert_eq!(parse_clock(bad), None, "{bad}");
        }
    }

    #[test]
    fn claims_only_its_paths() {
        assert!(claims(&["mailboxSettings"]));
        assert!(claims(&["mailFolders", "inbox", "messageRules"]));
        assert!(claims(&["mailFolders", "Inbox", "messageRules", "12"]));
        assert!(!claims(&["mailFolders", "inbox", "messages"]));
        assert!(!claims(&["mailFolders", "7", "messageRules"]));
        assert!(!claims(&["messages"]));
    }
}
