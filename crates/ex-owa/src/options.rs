//! The Options area of OWA (`/owa/#path=/options/...`): the service actions of the option pages.
//!
//! Exchange runs these as `SingleCmdletCommandBase` commands (`Get-/Set-MailboxAutoReplyConfiguration`, ...) and answers
//! an `OptionsResponseBase` (`WasSuccessful`, `ErrorCode` = `OptionsActionError`, `ErrorMessage`, `IsUserError`,
//! `UserPrompt`). Requests are the bare `*Request` objects with a `Header` (`JsonRequestFormat.HttpHeaders`); the answers
//! have `Header.ServerVersionInfo` and no `Body`. Captures: `analysis/live/owa-options-*.txt`.

use crate::{Req, actions::Answer};
use chrono::{DateTime, Duration, DurationRound, FixedOffset, NaiveDate, NaiveDateTime, SecondsFormat, Utc};
use ex_pim::{Audience, Oof, OofState};
use ex_store::Account;
use serde_json::{Value, json};

/// `Header` of an options answer; the lab's `Version` differs per action.
pub(crate) fn header(version: &str) -> Value {
    json!({"ServerVersionInfo": {"MajorVersion": 15, "MinorVersion": 2, "MajorBuildNumber": 2562, "MinorBuildNumber": 57, "Version": version}})
}

/// `OptionsResponseBase` of a successful command with the members of the specific response added.
pub(crate) fn success(version: &str, members: Value) -> Value {
    let mut o = json!({"Header": header(version), "ErrorCode": 0, "ErrorMessage": null, "IsUserError": false, "UserPrompt": null, "WasSuccessful": true});
    if let (Some(m), Some(add)) = (o.as_object_mut(), members.as_object()) {
        for (k, v) in add {
            m.insert(k.clone(), v.clone());
        }
    }
    o
}

/// `OptionsActionError`: 0 Unexpected, 1 None, 2 CmdletError, 3 PermissionDenied, 4 PromptUser, 5 AntiSpamError.
pub(crate) fn failure(version: &str, code: i32, message: &str, user_error: bool) -> Value {
    json!({"Header": header(version), "ErrorCode": code, "ErrorMessage": message, "IsUserError": user_error, "UserPrompt": null, "WasSuccessful": false})
}

// ---------------------------------------------------------------------------------------------------------------- text

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => ent
                .strip_prefix('#')
                .and_then(|n| if let Some(h) = n.strip_prefix(['x', 'X']) { u32::from_str_radix(h, 16).ok() } else { n.parse().ok() })
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `DataConversionUtils.ConvertHtmlToText` (`HtmlToText`): tags go, paragraphs are separated by an empty line, `<br>` is a
/// line break, list items get a bullet; the text always ends with a line break.
pub fn html_to_text(html: &str) -> String {
    struct St {
        out: String,
        text: String,
        pending: usize,
        bullet: bool,
    }
    impl St {
        fn flush(&mut self) {
            let t = decode_entities(&self.text);
            let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
            self.text.clear();
            if t.is_empty() {
                return;
            }
            if !self.out.is_empty() {
                for _ in 0..self.pending.max(1) {
                    self.out.push_str("\r\n");
                }
            }
            if std::mem::take(&mut self.bullet) {
                self.out.push_str("  *   ");
            }
            self.out.push_str(&t);
            self.pending = 0;
        }
        fn gap(&mut self, n: usize) {
            self.flush();
            self.pending = self.pending.max(n);
        }
    }
    let mut st = St { out: String::new(), text: String::new(), pending: 0, bullet: false };
    let (mut i, bytes) = (0, html.as_bytes());
    let mut skip_until: Option<&str> = None;
    while i < bytes.len() {
        if bytes[i] == b'<' && bytes.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'/' || *c == b'!') {
            let Some(end) = html[i..].find('>') else { break };
            let tag = &html[i + 1..i + end];
            let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
            let closing = tag.starts_with('/');
            i += end + 1;
            if let Some(until) = skip_until {
                if closing && name == until {
                    skip_until = None;
                }
                continue;
            }
            if !closing && matches!(name.as_str(), "head" | "style" | "script" | "title") {
                st.flush();
                skip_until = Some(match name.as_str() {
                    "head" => "head",
                    "style" => "style",
                    "script" => "script",
                    _ => "title",
                });
                continue;
            }
            match (name.as_str(), closing) {
                ("br", _) | ("div" | "tr", false) | ("tr", true) | ("li", true) | ("ul" | "ol", _) => st.gap(1),
                ("p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "table" | "blockquote", true) => st.gap(2),
                ("p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6", false) => st.gap(if st.out.is_empty() { 0 } else { 2 }),
                ("li", false) => {
                    st.gap(1);
                    st.bullet = true;
                }
                _ => {}
            }
        } else {
            let c = html[i..].chars().next().unwrap_or(' ');
            if skip_until.is_none() {
                st.text.push(c);
            }
            i += c.len_utf8();
        }
    }
    st.flush();
    let mut out = st.out;
    while out.ends_with(' ') || out.ends_with('\n') || out.ends_with('\r') {
        out.pop();
    }
    out.push_str("\r\n");
    out
}

/// The page `Set-MailboxAutoReplyConfiguration` stores for a message: a document with a `<head>` is kept as it is, anything else
/// is reduced to its body and written as the lab does (`<html>`, `<body>`, one line break after each element).
pub fn normalize_message_html(message: &str) -> String {
    if message.is_empty() {
        return String::new();
    }
    let lower = message.to_ascii_lowercase();
    if lower.contains("<head") {
        return message.to_owned();
    }
    let mut inner = message;
    if let Some(b) = lower.find("<body") {
        let start = lower[b..].find('>').map_or(b, |g| b + g + 1);
        let end = lower.rfind("</body").unwrap_or(message.len());
        inner = &message[start.min(end)..end];
    } else if let Some(h) = lower.find("<html") {
        let start = lower[h..].find('>').map_or(h, |g| h + g + 1);
        let end = lower.rfind("</html").unwrap_or(message.len());
        inner = &message[start.min(end)..end];
    }
    // a lone `<` or `&` is text
    let mut esc = String::with_capacity(inner.len());
    let b = inner.as_bytes();
    for (i, ch) in inner.char_indices() {
        match ch {
            '<' if !b.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'/' || *c == b'!') => esc.push_str("&lt;"),
            '\r' | '\n' | '\t' => esc.push(' '),
            c => esc.push(c),
        }
    }
    let mut collapsed = String::with_capacity(esc.len());
    for c in esc.chars() {
        if !(c == ' ' && collapsed.ends_with(' ')) {
            collapsed.push(c);
        }
    }
    format!("<html>\r\n<body>\r\n{}\r\n</body>\r\n</html>\r\n", collapsed.trim())
}

/// `UserOofSettingsType.ConvertTextToHtml` (`TextToHtml`, fragment output) inside the page of [`normalize_message_html`].
pub(crate) fn text_to_html_message(text: &str) -> String {
    let esc = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let lines = esc.replace("\r\n", "\n").replace('\r', "\n").split('\n').collect::<Vec<_>>().join("<br>\r\n");
    format!(
        "<html>\r\n<body>\r\n<div class=\"BodyFragment\"><font size=\"2\"><span style=\"font-size:10pt\">\r\n<div class=\"PlainText\">{lines}</div>\r\n</span></font></div>\r\n</body>\r\n</html>\r\n"
    )
}

// ---------------------------------------------------------------------------------------------------------------- OOF

pub(crate) fn iso(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// A `DateTimeString`: with an offset it is exact, without one it is in the time zone of the request (UTC here).
pub(crate) fn parse_time(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .ok()
        .or_else(|| NaiveDateTime::parse_from_str(s.trim_end_matches('Z'), "%Y-%m-%dT%H:%M:%S%.f").ok().map(|n| n.and_utc()))
}

/// `ExDateTimeConverter.Parse`: `DateTime.Parse(s, InvariantCulture, AssumeUniversal | AdjustToUniversal)`. A time without an
/// offset is UTC whatever the request's time zone is (lab, `X-TimeZoneContext: Pacific Standard Time`, `2030-01-10T08:00:00`
/// reads back as 08:00Z); with an offset it is converted. Date only, no seconds, a space instead of the `T` and the
/// invariant culture's `M/d/yyyy h:mm tt` are read too, as `DateTime.Parse` does.
pub(crate) fn parse_oof_time(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    if s.is_empty() || s.len() > 64 {
        return None;
    }
    let s = s.replace(['T', 't'], " ");
    let z = s.strip_suffix(['Z', 'z']).map(str::trim_end);
    let has_offset = z.is_none()
        && s.rfind(['+', '-']).is_some_and(|i| i > 8 && s[i + 1..].chars().all(|c| c.is_ascii_digit() || c == ':') && s.len() - i <= 7);
    let body = z.unwrap_or(&s);
    if has_offset {
        for f in ["%Y-%m-%d %H:%M:%S%.f%z", "%Y-%m-%d %H:%M%z"] {
            if let Ok(d) = DateTime::<FixedOffset>::parse_from_str(body, f) {
                return Some(d.with_timezone(&Utc));
            }
        }
        return None;
    }
    for f in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M", "%m/%d/%Y %I:%M:%S %p", "%m/%d/%Y %I:%M %p", "%m/%d/%Y %H:%M:%S", "%m/%d/%Y %H:%M"] {
        if let Ok(n) = NaiveDateTime::parse_from_str(body, f) {
            return Some(n.and_utc());
        }
    }
    ["%Y-%m-%d", "%m/%d/%Y"].iter().find_map(|f| NaiveDate::parse_from_str(body.trim(), f).ok()).and_then(|d| d.and_hms_opt(0, 0, 0)).map(|n| n.and_utc())
}

/// `CallContext.RequestTimeZone` of an options request. The option commands are `JsonRequestFormat.HttpHeaders` services, so
/// the zone is the `X-TimeZoneContext` header (a Windows zone id, `OwaMessageHeaderProcessor.ProcessHttpHeaders`), not the
/// `Header` member of the body (lab: a body `TimeZoneContext` is ignored). Without a header it is `ExTimeZone.UtcTimeZone`.
pub(crate) struct ReqZone {
    zone: ex_cal::Zone,
    /// `ExTimeZone.UtcTimeZone` itself (no header, or `tzone://Microsoft/Utc`), as opposed to a zone with a zero offset.
    utc_zone: bool,
    /// `X-DateTimePrecision: Milliseconds`.
    millis: bool,
}

impl ReqZone {
    /// An unknown zone id is the fault `TimeZoneException` (lab: `X-TimeZoneContext: Bogus Zone`, also an IANA name).
    pub(crate) fn from_request(r: &Req) -> Result<ReqZone, Answer> {
        let millis = r.header("x-datetimeprecision").is_some_and(|p| p.trim().eq_ignore_ascii_case("milliseconds"));
        let id = r.header("x-timezonecontext").map(str::trim).filter(|i| !i.is_empty());
        let (zone, utc_zone) = match id {
            None => (ex_cal::Zone::utc(), true),
            Some(i) if i.eq_ignore_ascii_case("tzone://Microsoft/Utc") => (ex_cal::Zone::utc(), true),
            Some(i) => match ex_cal::tz::windows::is_windows_zone(i).then(|| ex_cal::Zone::resolve(i)).flatten() {
                Some(z) => (z, false),
                None => return Err(Answer::Fault("TimeZoneException", "A time zone with the specified ID could not be found.")),
            },
        };
        Ok(ReqZone { zone, utc_zone, millis })
    }

    fn local(&self, t: DateTime<Utc>) -> (String, i32) {
        let off = self.zone.offset_at(t);
        let n = self.zone.to_local(t);
        let f = if self.millis { "%Y-%m-%dT%H:%M:%S%.3f" } else { "%Y-%m-%dT%H:%M:%S" };
        (n.format(f).to_string(), off)
    }

    /// `ExDateTimeConverter.ToOffsetXsdDateTime`: local time and offset, `Z` for a zero offset.
    pub(crate) fn xsd(&self, t: DateTime<Utc>) -> String {
        let (s, off) = self.local(t);
        if off == 0 { format!("{s}Z") } else { format!("{s}{}", offset_text(off)) }
    }

    /// `ExDateTime.ToISOString`: local time and offset; `Z` only for `ExTimeZone.UtcTimeZone`, `+00:00` for any other zone.
    pub(crate) fn iso_string(&self, t: DateTime<Utc>) -> String {
        let (s, off) = self.local(t);
        if self.utc_zone { format!("{s}Z") } else { format!("{s}{}", offset_text(off)) }
    }
}

fn offset_text(off_secs: i32) -> String {
    let m = off_secs.abs() / 60;
    format!("{}{:02}:{:02}", if off_secs < 0 { '-' } else { '+' }, m / 60, m % 60)
}

/// The window the cmdlet shows for an unscheduled setting: the current hour and the 24 hours after it.
fn default_window(now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    let start = now.duration_trunc(Duration::hours(1)).unwrap_or(now);
    (start, start + Duration::hours(24))
}

fn window(oof: &Oof, now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    match (oof.state, oof.start, oof.end) {
        (OofState::Scheduled, Some(s), Some(e)) => (s, e),
        _ => default_window(now),
    }
}

fn audience_number(a: Audience) -> i64 {
    match a {
        Audience::None => 0,
        Audience::Known => 1,
        Audience::All => 2,
    }
}

fn audience_from(n: i64) -> Option<Audience> {
    match n {
        0 => Some(Audience::None),
        1 => Some(Audience::Known),
        2 => Some(Audience::All),
        _ => None,
    }
}

fn extra_bool(oof: &Oof, k: &str) -> bool {
    oof.extra.get(k).and_then(Value::as_bool).unwrap_or(false)
}

fn extra_str<'a>(oof: &'a Oof, k: &str) -> &'a str {
    oof.extra.get(k).and_then(Value::as_str).unwrap_or("")
}

/// The message of the stored setting as the cmdlet shows it (`MailboxAutoReplyConfiguration.InternalMessage`).
fn shown(message: &str) -> String {
    if message.to_ascii_lowercase().contains("<html") { message.to_owned() } else { normalize_message_html(message) }
}

fn auto_reply_options(oof: &Oof, now: DateTime<Utc>, zone: &ReqZone) -> Value {
    let (start, end) = window(oof, now);
    let decline = extra_str(oof, "owa.decline_meeting_message");
    let (internal, external) = (shown(&oof.internal_reply), shown(&oof.external_reply));
    json!({
        "AutoDeclineFutureRequestsWhenOOF": extra_bool(oof, "owa.auto_decline_future"), "AutoReplyState": oof.state.eas(),
        "CreateOOFEvent": extra_bool(oof, "owa.create_event"), "DeclineAllEventsForScheduledOOF": extra_bool(oof, "owa.decline_all"),
        "DeclineEventsForScheduledOOF": extra_bool(oof, "owa.decline_events"),
        "DeclineMeetingMessage": decline, "DeclineMeetingMessageText": html_to_text(decline),
        "EndTime": zone.xsd(end), "EventsToDeleteIDs": null, "ExternalAudience": audience_number(oof.external_audience),
        "ExternalMessage": external, "ExternalMessageText": html_to_text(&external),
        "InternalMessage": internal, "InternalMessageText": html_to_text(&internal),
        "OOFEventSubject": extra_str(oof, "owa.event_subject"), "StartTime": zone.xsd(start),
    })
}

const AUTO_REPLY_VERSION_GET: &str = "V2017_07_11";
const AUTO_REPLY_VERSION_SET: &str = "V2017_08_18";

async fn get_auto_reply(r: &Req, acct: &Account, zone: &ReqZone) -> Answer {
    match Oof::load(&r.state.store, acct.id).await {
        Ok(oof) => Answer::Json(success(AUTO_REPLY_VERSION_GET, json!({"Options": auto_reply_options(&oof, Utc::now(), zone)}))),
        Err(_) => Answer::Json(failure(AUTO_REPLY_VERSION_GET, 0, "Unexpected error.", false)),
    }
}

/// `SetMailboxAutoReplyConfigurationCommand`: only the members the request carries change (`OptionsPropertyChangeTracker`).
async fn set_auto_reply(r: &Req, acct: &Account, req: &Value) -> Answer {
    let fail = |m: &str| Answer::Json(failure(AUTO_REPLY_VERSION_SET, 2, m, true));
    let Some(o) = req.get("Options").and_then(Value::as_object) else {
        return Answer::Fault("OwaSerializationException", "Cannot deserialize object of type SetMailboxAutoReplyConfigurationRequest");
    };
    // An enum value outside `OofState` / `ExternalAudience` cannot be serialized for the cmdlet (lab: 500 InvalidOperationException).
    let bad_enum = Answer::Fault("InvalidOperationException", "There was an error generating the XML document.");
    let state = o.get("AutoReplyState").and_then(Value::as_i64);
    let audience = o.get("ExternalAudience").and_then(Value::as_i64);
    if state.is_some_and(|v| !(0..=2).contains(&v)) || audience.is_some_and(|v| audience_from(v).is_none()) {
        return bad_enum;
    }
    // `ExDateTimeConverter.Parse` runs while the cmdlet parameters are populated: a bad date is a fault, not a cmdlet error.
    let mut times = [None, None];
    for (i, k) in ["StartTime", "EndTime"].into_iter().enumerate() {
        if let Some(s) = o.get(k).and_then(Value::as_str) {
            let Some(t) = parse_oof_time(s) else { return Answer::Fault("ErrorInvalidValueForPropertyException", "The specified date isn't valid.") };
            times[i] = Some(t);
        }
    }
    let store = &r.state.store;
    let Ok(mut oof) = Oof::load(store, acct.id).await else { return Answer::Json(failure(AUTO_REPLY_VERSION_SET, 0, "Unexpected error.", false)) };
    if let Some(v) = state {
        oof.state = OofState::from_eas(v);
    }
    if let Some(a) = audience.and_then(audience_from) {
        oof.external_audience = a;
    }
    for (key, which) in [("InternalMessage", 0), ("ExternalMessage", 1)] {
        if let Some(m) = o.get(key).and_then(Value::as_str) {
            let n = normalize_message_html(m);
            if which == 0 { oof.internal_reply = n } else { oof.external_reply = n }
        }
    }
    if let Some(m) = o.get("DeclineMeetingMessage").and_then(Value::as_str) {
        oof.extra.insert("owa.decline_meeting_message".into(), json!(normalize_message_html(m)));
    }
    for (k, key) in [
        ("CreateOOFEvent", "owa.create_event"),
        ("DeclineAllEventsForScheduledOOF", "owa.decline_all"),
        ("DeclineEventsForScheduledOOF", "owa.decline_events"),
        ("AutoDeclineFutureRequestsWhenOOF", "owa.auto_decline_future"),
    ] {
        if let Some(b) = o.get(k).and_then(Value::as_bool) {
            oof.extra.insert(key.into(), json!(b));
        }
    }
    if let Some(s) = o.get("OOFEventSubject").and_then(Value::as_str) {
        oof.extra.insert("owa.event_subject".into(), json!(s));
    }
    if times[0].is_some() {
        oof.start = times[0];
    }
    if times[1].is_some() {
        oof.end = times[1];
    }
    if oof.state == OofState::Scheduled {
        if oof.start.is_none() || oof.end.is_none() {
            let (s, e) = default_window(Utc::now());
            oof.start.get_or_insert(s);
            oof.end.get_or_insert(e);
        }
        if let (Some(s), Some(e)) = (oof.start, oof.end) {
            if s >= e {
                return fail("The end time that you entered occurs before the start time. The start time must occur before the end time.");
            }
            if e <= Utc::now() {
                return fail("The end time that you entered occurs before the current time.");
            }
        }
    } else {
        if extra_bool(&oof, "owa.create_event") {
            return fail("Before you can create a new event for your time away, you need to schedule an automatic reply message.");
        }
        if extra_bool(&oof, "owa.decline_events") {
            return fail("Before you can automatically decline existing events during your time away, you need to schedule an automatic reply message.");
        }
    }
    apply_oof_policy(r, acct.id, &mut oof).await;
    match oof.save(store, acct.id).await {
        Ok(()) => Answer::Json(success(AUTO_REPLY_VERSION_SET, json!({}))),
        Err(_) => Answer::Json(failure(AUTO_REPLY_VERSION_SET, 0, "Unexpected error.", false)),
    }
}

async fn apply_oof_policy(r: &Req, account_id: i64, oof: &mut Oof) {
    if let Ok(snap) = ex_http::directory(&r.state).snapshot().await {
        oof.apply_policy(snap.account(account_id).is_none_or(|a| a.allow_external_oofs()));
    }
}

/// `GetOwaUserOofSettings` (`UserOofSettingsType`): the quick OOF of the mail pane, plain text.
async fn get_owa_oof(r: &Req, acct: &Account, zone: &ReqZone) -> Answer {
    let Ok(oof) = Oof::load(&r.state.store, acct.id).await else { return Answer::Fault("OwaException", "Unexpected error.") };
    let now = Utc::now();
    let (_, end) = window(&oof, now);
    Answer::Json(json!({
        "ExternalAudience": audience_number(oof.external_audience), "ExternalReply": html_to_text(&shown(&oof.external_reply)),
        "InternalReply": html_to_text(&shown(&oof.internal_reply)), "IsOofOn": oof.is_active(now) && oof.state != OofState::Disabled,
        "IsScheduled": oof.state == OofState::Scheduled, "EndTime": zone.iso_string(end),
    }))
}

/// `SetOwaUserOofSettings` (`SetUserOofSettings`): on/off, audience and the two texts; an existing schedule is kept.
async fn set_owa_oof(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(u) = req.get("userOofSettings").and_then(Value::as_object) else {
        return Answer::Fault("OwaSerializationException", "Cannot deserialize object of type UserOofSettingsType");
    };
    let store = &r.state.store;
    let Ok(mut oof) = Oof::load(store, acct.id).await else { return Answer::Fault("OwaException", "Unexpected error.") };
    oof.state = if u.get("IsOofOn").and_then(Value::as_bool).unwrap_or(false) { OofState::Enabled } else { OofState::Disabled };
    if let Some(a) = u.get("ExternalAudience").and_then(Value::as_i64).and_then(audience_from) {
        oof.external_audience = a;
    }
    oof.internal_reply = text_to_html_message(u.get("InternalReply").and_then(Value::as_str).unwrap_or(""));
    oof.external_reply = text_to_html_message(u.get("ExternalReply").and_then(Value::as_str).unwrap_or(""));
    apply_oof_policy(r, acct.id, &mut oof).await;
    match oof.save(store, acct.id).await {
        Ok(()) => Answer::Json(json!(true)),
        Err(_) => Answer::Fault("OwaException", "Unexpected error."),
    }
}

fn is_option_action(action: &str) -> bool {
    matches!(
        action,
        "GetMailboxAutoReplyConfiguration"
            | "SetMailboxAutoReplyConfiguration"
            | "GetOwaUserOofSettings"
            | "SetOwaUserOofSettings"
            | "GetInboxRule"
            | "NewInboxRule"
            | "SetInboxRule"
            | "RemoveInboxRule"
            | "EnableInboxRule"
            | "DisableInboxRule"
            | "GetMailboxRegionalConfiguration"
            | "SetMailboxRegionalConfiguration"
            | "GetTimeZoneOffsets"
            | "SetMailboxMessageConfiguration"
            | "GetMailboxCalendarConfiguration"
            | "SetMailboxCalendarConfiguration"
            | "GetMailboxJunkEmailConfiguration"
            | "SetMailboxJunkEmailConfiguration"
    )
}

/// Dispatches the actions of the Options area. `None` when the action is not one of them.
pub async fn run(r: &Req, acct: &Account, action: &str, req: &Value) -> Option<Answer> {
    if !is_option_action(action) {
        return crate::options_account::run(r, acct, action, req).await;
    }
    let zone = match ReqZone::from_request(r) {
        Ok(z) => z,
        Err(a) => return Some(a),
    };
    Some(match action {
        "GetMailboxAutoReplyConfiguration" => get_auto_reply(r, acct, &zone).await,
        "SetMailboxAutoReplyConfiguration" => set_auto_reply(r, acct, req).await,
        "GetOwaUserOofSettings" => get_owa_oof(r, acct, &zone).await,
        "SetOwaUserOofSettings" => set_owa_oof(r, acct, req).await,
        "GetInboxRule" => crate::options_rules::get(&r.state, acct).await,
        "NewInboxRule" => crate::options_rules::new(&r.state, acct, req).await,
        "SetInboxRule" => crate::options_rules::set(&r.state, acct, req).await,
        "RemoveInboxRule" => crate::options_rules::remove(&r.state, acct, req).await,
        "EnableInboxRule" => crate::options_rules::enable(&r.state, acct, req, true).await,
        "DisableInboxRule" => crate::options_rules::enable(&r.state, acct, req, false).await,
        "GetMailboxRegionalConfiguration" => crate::options_regional::get(r, acct).await,
        "SetMailboxRegionalConfiguration" => crate::options_regional::set(r, acct, req).await,
        "GetTimeZoneOffsets" => crate::options_regional::time_zone_offsets(r, acct, req).await,
        "SetMailboxMessageConfiguration" => crate::options_mail::set_message(r, acct, req).await,
        "GetMailboxCalendarConfiguration" => crate::options_mail::get_calendar(r, acct).await,
        "SetMailboxCalendarConfiguration" => crate::options_mail::set_calendar(r, acct, req).await,
        "GetMailboxJunkEmailConfiguration" => crate::options_mail::get_junk(r, acct).await,
        "SetMailboxJunkEmailConfiguration" => crate::options_mail::set_junk(r, acct, req).await,
        _ => return crate::options_account::run(r, acct, action, req).await,
    })
}
