//! The language and time zone of a mailbox, and the page that asks for them.
//!
//! Exchange keeps the culture of a user in Active Directory (`msExchUserCulture`, `ExchangePrincipal.PreferredCultures`;
//! `MailboxRegionalConfiguration.Language`) and the time zone in the mailbox configuration `OWA.UserOptions`
//! (dictionary entry `timezone`, `UserOptions.TimeZone`; `MailboxRegionalConfiguration.TimeZone`). A mailbox without a
//! culture is sent to `languageselection.aspx` by `RequestDispatcher.ValidateAndSetThreadCulture`; the form posts to
//! `lang.owa` (`RequestDispatcher.DispatchLanguagePostLocally`): the culture is saved, then `UserOptions.TimeZone`,
//! `IsOptimizedForAccessibility` and `SpellingDictionaryLanguage`, the `mkt` cookie is set and the user goes on to
//! `destination`. exmail has no directory object: the culture is the account setting `owa.culture`, the time zone is the
//! very same `OWA.UserOptions` entry (so EWS clients see it too).

use crate::Req;
use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use ex_http::AppState;
use ex_store::Account;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

/// The account setting that stands for `msExchUserCulture`.
pub const CULTURE_KEY: &str = "owa.culture";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Regional {
    /// `None` until the user has chosen (then `languageselection.aspx` comes first).
    pub culture: Option<String>,
    /// Windows time zone key name (`W. Europe Standard Time`).
    pub time_zone: Option<String>,
    pub optimized: bool,
}

impl Regional {
    /// A mailbox that still has to choose: `UserContext.UserCulture` or `TimeZone` missing.
    pub fn is_complete(&self) -> bool {
        self.culture.is_some() && self.time_zone.is_some()
    }
    pub fn culture_or_default(&self) -> &str {
        self.culture.as_deref().unwrap_or("en-US")
    }
    pub fn time_zone_or_default(&self) -> &str {
        self.time_zone.as_deref().unwrap_or("UTC")
    }
}

pub async fn load(state: &AppState, acct: &Account) -> Regional {
    let culture = state.store.get_config(acct.id, CULTURE_KEY).await.ok().flatten().and_then(|v| v.as_str().map(str::to_owned));
    let time_zone = ex_ews::mailbox_option(&state.store, acct.id, "timezone").await.filter(|t| !t.is_empty());
    let optimized = ex_ews::mailbox_option(&state.store, acct.id, "IsOptimizedForAccessibility").await.is_some_and(|v| v.eq_ignore_ascii_case("true"));
    Regional { culture, time_zone, optimized }
}

/// What `DispatchLanguagePostLocally` stores.
pub async fn save(state: &AppState, acct: &Account, culture: &str, time_zone: &str, optimized: bool) -> Result<(), ex_store::Error> {
    state.store.set_config(acct.id, CULTURE_KEY, Some(&serde_json::json!(culture))).await?;
    ex_ews::set_mailbox_options(
        &state.store,
        acct.id,
        &[("timezone", "String", time_zone), ("IsOptimizedForAccessibility", "Boolean", if optimized { "true" } else { "false" }), ("spellingdictionarylanguage", "Integer32", "1033")],
    )
    .await
}

/// A culture of the client: `globalize.culture.<name>.js` below the newest build's `scripts/globalize`.
#[derive(Debug, Clone, PartialEq)]
pub struct Culture {
    /// `de-DE`
    pub name: String,
    /// `Deutsch (Deutschland)`
    pub native: String,
    pub rtl: bool,
}

/// `Culture.GetCultureInfoInstance` for the spelling of a file name: language lower case, script title case, region upper case.
fn canonical(file_name: &str) -> String {
    file_name
        .split('-')
        .enumerate()
        .map(|(i, p)| match (i, p.len()) {
            (0, _) => p.to_ascii_lowercase(),
            (_, 4) => format!("{}{}", p[..1].to_ascii_uppercase(), p[1..].to_ascii_lowercase()),
            _ => p.to_ascii_uppercase(),
        })
        .collect::<Vec<_>>()
        .join("-")
}

fn field(js: &str, name: &str) -> Option<String> {
    let at = js.find(&format!("{name}:\""))? + name.len() + 2;
    let end = js[at..].find('"')?;
    Some(js[at..at + end].to_owned())
}

/// The cultures the installed client can show (`Culture.IsSupportedCulture`), sorted by their English name as the
/// language page lists them.
pub fn supported_cultures(client_dir: &Path) -> Vec<Culture> {
    // The files do not change while the server runs: read them once per client directory.
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Vec<Culture>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(list) = cache.lock().ok().and_then(|c| c.get(client_dir).cloned()) {
        return list;
    }
    let list = read_cultures(client_dir);
    if !list.is_empty()
        && let Ok(mut c) = cache.lock()
    {
        c.insert(client_dir.to_owned(), list.clone());
    }
    list
}

fn read_cultures(client_dir: &Path) -> Vec<Culture> {
    let Some(version) = crate::defaultpage::client_version(client_dir) else { return Vec::new() };
    let dir = client_dir.join("prem").join(version).join("scripts/globalize");
    let mut list: Vec<(String, Culture)> = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let file = e.file_name().to_string_lossy().into_owned();
        let Some(name) = file.strip_prefix("globalize.culture.").and_then(|n| n.strip_suffix(".js")) else { continue };
        if !name.contains('-') || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            continue;
        }
        let js = std::fs::read_to_string(e.path()).unwrap_or_default();
        let native = field(&js, "nativeName").unwrap_or_else(|| canonical(name));
        let english = field(&js, "englishName").unwrap_or_else(|| native.clone());
        list.push((english, Culture { name: canonical(name), native, rtl: js.contains("isRTL:!0") || js.contains("isRTL:true") }));
    }
    list.sort_by_key(|a| a.0.to_lowercase());
    list.into_iter().map(|(_, c)| c).collect()
}

/// The supported culture of a name given by the client, with the spelling of the list (`None` for anything else).
pub fn find_culture(client_dir: &Path, name: &str) -> Option<Culture> {
    supported_cultures(client_dir).into_iter().find(|c| c.name.eq_ignore_ascii_case(name))
}

/// `DateTimeUtilities.IsValidTimeZoneKeyName`: a time zone of the list OWA offers.
pub fn valid_time_zone(key: &str) -> bool {
    crate::actions::time_zones().iter().any(|(_, v)| v == key)
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

/// `languageselection.aspx`: language and time zone lists, `destination` kept in a hidden field, the canary written
/// by the script from the cookie (as in `LanguagePage`). The markup is exmail's own; the field names are Exchange's
/// (`destination`, `localeName`, `tzid`, `opt`, `saveLanguageAndTimezone`, `X-OWA-CANARY`).
pub fn page(client_dir: &Path, destination: &str, current: &Regional) -> String {
    let version = crate::defaultpage::client_version(client_dir).unwrap_or_default();
    let selected = current.culture_or_default();
    let mut langs = String::new();
    for c in supported_cultures(client_dir) {
        let sel = if c.name.eq_ignore_ascii_case(selected) { " selected=\"selected\"" } else { "" };
        langs.push_str(&format!("<option value=\"{}\"{sel}>{}</option>", esc(&c.name), esc(&c.native)));
    }
    let mut zones = String::from("<option selected=\"selected\" value=\"\">Select time zone</option>");
    for (name, key) in crate::actions::time_zones() {
        let sel = if current.time_zone.as_deref() == Some(key.as_str()) { " selected=\"selected\"" } else { "" };
        zones.push_str(&format!("<option value=\"{}\"{sel}>{}</option>", esc(&key), esc(&name)));
    }
    format!(
        "<!DOCTYPE html>\n<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\"><title>Outlook</title>\n\
<link rel=\"shortcut icon\" href=\"/owa/favicon.ico\" type=\"image/x-icon\">\n\
<link type=\"text/css\" rel=\"stylesheet\" href=\"/owa/prem/{version}/resources/styles/languageselection.css\">\n\
<script type=\"text/javascript\">\n\
var submitted = 0;\n\
function readCookie(n) {{ var m = document.cookie.match('(?:^|; )' + n + '=([^;]*)'); return m ? m[1] : ''; }}\n\
function frmSbmt() {{\n\
  var z = document.getElementById('selTz'), msg = document.getElementById('timezoneSelectionMessage');\n\
  if (submitted == 0) {{\n\
    if (z.selectedIndex != 0) {{ submitted = 1; msg.style.display = 'none'; document.getElementsByName('X-OWA-CANARY')[0].value = readCookie('X-OWA-CANARY'); document.forms['lngFrm'].submit(); }}\n\
    else {{ msg.style.display = 'inline'; }}\n\
  }}\n\
}}\n\
</script></head>\n\
<body class=\"signInBg signInBackgroundImage\">\n\
<form action=\"lang.owa\" method=\"POST\" name=\"lngFrm\">\n\
<input type=\"hidden\" name=\"destination\" value=\"{dest}\">\n\
<input type=\"hidden\" name=\"saveLanguageAndTimezone\" value=\"1\">\n\
<input type=\"hidden\" name=\"X-OWA-CANARY\" value=\"\">\n\
<div id=\"mainLogonDiv\" class=\"mouse\"><div class=\"logonContainer\"><div id=\"lgnDiv\" class=\"logonDiv\">\n\
<div class=\"chooseLanguageLabel\">Choose your preferred display language and home time zone below.</div>\n\
<div class=\"signInInputLabel\">Language:</div>\n\
<div><select name=\"localeName\" class=\"languageInputText\">{langs}</select></div>\n\
<div class=\"signInInputLabel\">Time zone:</div>\n\
<div><select id=\"selTz\" name=\"tzid\" class=\"languageInputText\">{zones}</select></div>\n\
<div id=\"timezoneSelectionMessage\" style=\"display:none\">Select a time zone.</div>\n\
<div class=\"signInInputLabel\"><input type=\"checkbox\" id=\"chkOpt\" name=\"opt\" value=\"1\"{opt}><label for=\"chkOpt\">Use the blind and low vision experience</label></div>\n\
<div><input type=\"button\" class=\"btn\" value=\"OK\" onclick=\"frmSbmt()\"></div>\n\
</div></div></div></form></body></html>\n",
        dest = esc(destination),
        opt = if current.optimized { " checked=\"checked\"" } else { "" },
    )
}

/// `MailboxTimeZoneOffset` of the user options: for the time zone, the UTC offset in minutes from 1 January of the year two
/// years back, and again at every change up to the end of the year three years ahead
/// (`UserOptionsType.MailboxTimeZoneOffset`, `GetTimeZoneOffsetsCore`, `TimeZoneOffsets.BuildCache`).
pub fn time_zone_offsets(time_zone: &str, now: chrono::DateTime<chrono::Utc>) -> serde_json::Value {
    use chrono::{Datelike, TimeZone, Utc};
    let zone = ex_cal::Zone::resolve(time_zone).unwrap_or_else(ex_cal::Zone::utc);
    let jan1 = |y: i32| Utc.with_ymd_and_hms(y, 1, 1, 0, 0, 0).single().unwrap_or(now);
    let (start, end) = (jan1(now.year() - 2), jan1(now.year() + 3 + 1));
    let iso = |t: chrono::DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let mut ranges = vec![serde_json::json!({"Offset": zone.offset_at(start) / 60, "UtcTime": iso(start)})];
    for t in zone.transitions(start, end) {
        ranges.push(serde_json::json!({"Offset": t.offset_after / 60, "UtcTime": iso(t.at)}));
    }
    serde_json::json!([{"OffsetRanges": ranges, "TimeZoneId": time_zone}])
}

/// The redirect of a mailbox that has not chosen yet (`RequestDispatcher.ValidateAndSetThreadCulture`).
/// `url`: the page the user wanted, as the lab's `sessiondata.ashx` redirect carries it.
pub fn to_language_page(url: Option<&str>) -> Response {
    let to = match url {
        Some(u) => format!("/owa/languageselection.aspx?url={u}"),
        None => "/owa/languageselection.aspx".to_owned(),
    };
    crate::redirect(StatusCode::FOUND, &to)
}

fn html(body: String) -> Response {
    let mut resp = Response::new(Body::from(body));
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store"));
    h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    h.insert("X-Frame-Options", HeaderValue::from_static("SAMEORIGIN"));
    resp
}

/// `GET /owa/languageselection.aspx`.
pub async fn language_page(r: &Req, acct: &Account) -> Response {
    let Some(dir) = r.state.config.owa.client_dir.clone() else { return StatusCode::NOT_FOUND.into_response() };
    let current = load(&r.state, acct).await;
    // The destination the page was asked for (`url`): a path or a URL on this host, else the start page.
    let url = form_urlencoded::parse(r.query.as_bytes()).find(|(k, _)| k == "url").map(|(_, v)| v.into_owned()).unwrap_or_default();
    let dest = crate::logon::destination_ok(&url, r).map(|_| url).unwrap_or_default();
    html(page(&dir, &dest, &current))
}

/// `POST /owa/lang.owa` (`RequestDispatcher.DispatchLanguagePostRequest` / `DispatchLanguagePostLocally`): the form needs
/// `localeName` (a supported culture) and `tzid` (a time zone of the list), else the request is invalid.
pub async fn language_post(r: &Req, acct: &Account, body: &[u8]) -> Response {
    let Some(dir) = r.state.config.owa.client_dir.clone() else { return StatusCode::NOT_FOUND.into_response() };
    let mut f: HashMap<String, String> = HashMap::new();
    for (k, v) in form_urlencoded::parse(body) {
        f.entry(k.into_owned()).or_insert_with(|| v.into_owned());
    }
    // The canary travels as a form field here (the page script copies the cookie into it).
    let cookie = r.cookie("X-OWA-CANARY");
    let canary_ok = cookie.as_deref().is_some_and(|c| crate::session::canary_valid(&r.key(), acct.id, c) && f.get("X-OWA-CANARY").is_some_and(|v| v == c));
    if !canary_ok {
        return StatusCode::from_u16(449).unwrap_or(StatusCode::BAD_REQUEST).into_response();
    }
    let bad = || StatusCode::BAD_REQUEST.into_response();
    let Some(culture) = f.get("localeName").filter(|n| !n.is_empty()).and_then(|n| find_culture(&dir, n)) else { return bad() };
    let Some(tz) = f.get("tzid").filter(|t| valid_time_zone(t)).cloned() else { return bad() };
    let optimized = f.contains_key("opt");
    if let Err(e) = save(&r.state, acct, &culture.name, &tz, optimized).await {
        tracing::error!(error = %e, "saving the language and time zone failed");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let dest = f.get("destination").and_then(|d| crate::logon::destination_ok(d, r).map(|_| d.clone())).unwrap_or_else(|| "/owa/".to_owned());
    let mut resp = crate::redirect(StatusCode::FOUND, &dest);
    crate::logon::add_cookie(&mut resp, &format!("mkt={}; path=/", culture.name));
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn culture_names_get_exchanges_spelling() {
        assert_eq!(canonical("en-us"), "en-US");
        assert_eq!(canonical("sr-latn-rs"), "sr-Latn-RS");
        assert_eq!(canonical("zh-cn"), "zh-CN");
    }

    #[test]
    fn globalize_fields_are_read() {
        let js = "x{name:\"de-DE\",englishName:\"German (Germany)\",nativeName:\"Deutsch (Deutschland)\",isRTL:!1}";
        assert_eq!(field(js, "nativeName").as_deref(), Some("Deutsch (Deutschland)"));
        assert_eq!(field(js, "englishName").as_deref(), Some("German (Germany)"));
        assert_eq!(field(js, "missing"), None);
    }

    #[test]
    fn page_escapes_the_destination() {
        let html = page(Path::new("/nonexistent"), "/owa/?a=\"><script>", &Regional::default());
        assert!(!html.contains("<script>alert") && html.contains("&quot;&gt;&lt;script&gt;"), "{html}");
    }
}
