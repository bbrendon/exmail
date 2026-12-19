//! Options → Regional: `Get/SetMailboxRegionalConfiguration` and `GetTimeZoneOffsets`.
//! Storage is the one of the language page (`regional.rs`): the culture account setting and `OWA.UserOptions`
//! (`timezone`, `dateformat`, `timeformat`), so EWS clients see the same values.

use crate::{
    Req,
    actions::Answer,
    options::{failure, header, iso, parse_time, success},
};
use chrono::Duration;
use ex_store::Account;
use serde_json::{Value, json};

const VERSION: &str = "V2017_08_18";

/// The default date and time pattern of a culture: `patterns.d` and `patterns.t` of the client's globalize file
/// (`MailboxRegionalConfiguration.DateFormatGetter` falls back to the culture's short date and time pattern).
pub fn culture_patterns(state: &ex_http::AppState, culture: &str) -> (String, String) {
    let fallback = ("M/d/yyyy".to_owned(), "h:mm tt".to_owned());
    let Some(dir) = state.config.owa.client_dir.as_deref() else { return fallback };
    let Some(version) = crate::defaultpage::client_version(dir) else { return fallback };
    let file = dir.join("prem").join(version).join("scripts/globalize").join(format!("globalize.culture.{}.js", culture.to_ascii_lowercase()));
    let js = std::fs::read_to_string(file).unwrap_or_default();
    let Some(at) = js.find("patterns:{") else { return fallback };
    let p = &js[at..js.len().min(at + 600)];
    let get = |k: &str| {
        p.find(&format!("{{{k}:\"")).or_else(|| p.find(&format!(",{k}:\""))).and_then(|i| {
            let s = &p[i + k.len() + 3..];
            s.find('"').map(|e| s[..e].to_owned())
        })
    };
    (get("d").unwrap_or(fallback.0), get("t").unwrap_or(fallback.1))
}

/// The formats `MailboxRegionalConfiguration.ValidateFormat` accepts for a language: `GetAllDateTimePatterns('d')` / `('t')`, as the
/// list the error text shows. A culture outside the lab table accepts the pattern of the client's culture file.
pub fn valid_formats(state: &ex_http::AppState, culture: &str) -> (String, String) {
    match crate::culture_formats::lookup(culture) {
        Some((d, t)) => (d.to_owned(), t.to_owned()),
        None => culture_patterns(state, culture),
    }
}

/// `ValidateFormat`: the trimmed value is one of the patterns. An empty value is the culture's default.
pub fn format_ok(list: &str, value: &str) -> bool {
    value.is_empty() || list.split(", ").any(|p| p == value.trim())
}

pub(crate) async fn get(r: &Req, acct: &Account) -> Answer {
    let reg = crate::regional::load(&r.state, acct).await;
    let culture = reg.culture_or_default().to_owned();
    let (d, t) = culture_patterns(&r.state, &culture);
    let date = ex_ews::mailbox_option(&r.state.store, acct.id, "dateformat").await.filter(|v| !v.is_empty()).unwrap_or(d);
    let time = ex_ews::mailbox_option(&r.state.store, acct.id, "timeformat").await.filter(|v| !v.is_empty()).unwrap_or(t);
    let o = json!({"DateFormat": date, "DefaultFolderNameMatchingUserLanguage": false, "Language": culture, "TimeFormat": time, "TimeZone": reg.time_zone_or_default()});
    Answer::Json(success(VERSION, json!({"Options": o})))
}

/// `SetMailboxRegionalConfigurationCommand`: language, time zone, date and time format, each only when the request has it.
pub(crate) async fn set(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(o) = req.get("Options").and_then(Value::as_object) else {
        return Answer::Fault("OwaSerializationException", "Cannot deserialize object of type SetMailboxRegionalConfigurationRequest");
    };
    let reg = crate::regional::load(&r.state, acct).await;
    let mut culture = reg.culture_or_default().to_owned();
    let mut zone = reg.time_zone_or_default().to_owned();
    if let Some(l) = o.get("Language").and_then(Value::as_str).filter(|l| !l.is_empty()) {
        match r.state.config.owa.client_dir.as_deref() {
            Some(dir) if !crate::regional::supported_cultures(dir).is_empty() => match crate::regional::find_culture(dir, l) {
                Some(c) => culture = c.name,
                None => return Answer::Json(failure(VERSION, 2, &format!("The culture \"{l}\" isn't supported."), false)),
            },
            _ => culture = l.to_owned(),
        }
    }
    if let Some(z) = o.get("TimeZone").and_then(Value::as_str) {
        if !crate::regional::valid_time_zone(z) {
            return Answer::Fault("FormatException", "The specified time zone isn't valid.");
        }
        zone = z.to_owned();
    }
    let (dates, times) = valid_formats(&r.state, &culture);
    let mut entries: Vec<(&str, String)> = Vec::new();
    let date = match o.get("DateFormat").and_then(Value::as_str) {
        Some(d) => d.to_owned(),
        None => ex_ews::mailbox_option(&r.state.store, acct.id, "dateformat").await.unwrap_or_default(),
    };
    let time = match o.get("TimeFormat").and_then(Value::as_str) {
        Some(t) => t.to_owned(),
        None => ex_ews::mailbox_option(&r.state.store, acct.id, "timeformat").await.unwrap_or_default(),
    };
    let changed = ["Language", "DateFormat", "TimeFormat"].iter().any(|k| o.get(*k).is_some_and(|v| !v.is_null()));
    if changed && !format_ok(&dates, &date) {
        return Answer::Json(failure(VERSION, 2, &format!("DateFormat \"{date}\" isn't valid for current language setting \"{culture}\". Valid formats include \"{dates}\"."), false));
    }
    if changed && !format_ok(&times, &time) {
        return Answer::Json(failure(VERSION, 2, &format!("The TimeFormat \"{time}\" isn't valid for current language setting \"{culture}\". Valid formats include \"{times}\"."), false));
    }
    if let Some(d) = o.get("DateFormat").and_then(Value::as_str) {
        entries.push(("dateformat", d.to_owned()));
    }
    if let Some(t) = o.get("TimeFormat").and_then(Value::as_str) {
        entries.push(("timeformat", t.to_owned()));
    }
    if crate::regional::save(&r.state, acct, &culture, &zone, reg.optimized).await.is_err() {
        return Answer::Json(failure(VERSION, 0, "Unexpected error.", false));
    }
    if !entries.is_empty() {
        let e: Vec<(&str, &str, &str)> = entries.iter().map(|(k, v)| (*k, "String", v.as_str())).collect();
        if ex_ews::set_mailbox_options(&r.state.store, acct.id, &e).await.is_err() {
            return Answer::Json(failure(VERSION, 0, "Unexpected error.", false));
        }
    }
    // A language change sets the `mkt` and `UpdatedUserSettings`
    // cookies (lab: `mkt=en-US; path=/`, `UpdatedUserSettings=48; path=/`) unless the request has SkipUserCultureCookies.
    let skip = req.get("SkipUserCultureCookies").and_then(Value::as_bool).unwrap_or(false);
    if !skip && o.get("Language").and_then(Value::as_str).is_some_and(|l| !l.is_empty()) {
        return Answer::JsonCookies(success(VERSION, json!({})), vec![format!("mkt={culture}; path=/"), "UpdatedUserSettings=48; path=/".to_owned()]);
    }
    Answer::Json(success(VERSION, json!({})))
}

/// `GetTimeZoneOffsets`: the UTC offset of a time zone at `StartTime` and at each change up to `EndTime`.
pub(crate) async fn time_zone_offsets(r: &Req, acct: &Account, req: &Value) -> Answer {
    let bad = || Answer::Fault("ServiceArgumentException", "The request is invalid.");
    let b = &req["Body"];
    let (Some(start), Some(end)) = (b["StartTime"].as_str().and_then(parse_time), b["EndTime"].as_str().and_then(parse_time)) else { return bad() };
    if end <= start || end - start > Duration::days(366 * 20) {
        return bad();
    }
    let id = match b["TimeZoneId"].as_str().filter(|s| !s.is_empty()) {
        Some(i) => i.to_owned(),
        None => crate::regional::load(&r.state, acct).await.time_zone_or_default().to_owned(),
    };
    let Some(zone) = ex_cal::Zone::resolve(&id) else { return bad() };
    let mut ranges = vec![json!({"Offset": zone.offset_at(start) / 60, "UtcTime": iso(start)})];
    for t in zone.transitions(start, end) {
        ranges.push(json!({"Offset": t.offset_after / 60, "UtcTime": iso(t.at)}));
    }
    Answer::Json(json!({"Header": header(VERSION), "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "TimeZones": [{"TimeZoneId": id, "OffsetRanges": ranges}]}}))
}

/// `CultureInfo.LCID` of the cultures the Exchange SE client has globalize files for (`scripts/globalize/globalize.culture.*.js` of
/// 15.2.2562.57), keyed by culture name. Exchange reads the value from .NET (`GetAvailableCultures.Execute`: `CultureInfo.LCID`), so the values
/// are the Windows locale identifiers of [MS-LCID]; they agree with `LanguagePackInfo.expectedCultureLcids` (e.g. 3098 sr-Cyrl-CS, 1118 am-ET,
/// 2117 bn-BD, 3179 quz-PE, 1134 lb-LU). A culture not in the table is the custom locale (`LOCALE_CUSTOM_UNSPECIFIED`, 4096).
fn lcid_of(name: &str) -> i32 {
    const T: &[(&str, i32)] = &[
        ("af-ZA", 1078), ("am-ET", 1118), ("ar-AE", 14337), ("ar-BH", 15361), ("ar-DZ", 5121), ("ar-EG", 3073),
        ("ar-IQ", 2049), ("ar-JO", 11265), ("ar-KW", 13313), ("ar-LB", 12289), ("ar-LY", 4097), ("ar-MA", 6145),
        ("ar-OM", 8193), ("ar-QA", 16385), ("ar-SA", 1025), ("ar-SY", 10241), ("ar-TN", 7169), ("ar-YE", 9217),
        ("as-IN", 1101), ("az-Latn-AZ", 1068), ("be-BY", 1059), ("bg-BG", 1026), ("bn-BD", 2117), ("bn-IN", 1093),
        ("bs-Latn-BA", 5146), ("ca-ES", 1027), ("ca-ES-valencia", 2051), ("cs-CZ", 1029), ("cy-GB", 1106), ("da-DK", 1030),
        ("de-AT", 3079), ("de-CH", 2055), ("de-DE", 1031), ("de-LI", 5127), ("de-LU", 4103), ("el-GR", 1032),
        ("en-029", 9225), ("en-AU", 3081), ("en-BZ", 10249), ("en-CA", 4105), ("en-GB", 2057), ("en-IE", 6153),
        ("en-IN", 16393), ("en-JM", 8201), ("en-MY", 17417), ("en-NZ", 5129), ("en-PH", 13321), ("en-SG", 18441),
        ("en-TT", 11273), ("en-US", 1033), ("en-ZA", 7177), ("en-ZW", 12297), ("es-AR", 11274), ("es-BO", 16394),
        ("es-CL", 13322), ("es-CO", 9226), ("es-CR", 5130), ("es-DO", 7178), ("es-EC", 12298), ("es-ES", 3082),
        ("es-GT", 4106), ("es-HN", 18442), ("es-MX", 2058), ("es-NI", 19466), ("es-PA", 6154), ("es-PE", 10250),
        ("es-PR", 20490), ("es-PY", 15370), ("es-SV", 17418), ("es-US", 21514), ("es-UY", 14346), ("es-VE", 8202),
        ("et-EE", 1061), ("eu-ES", 1069), ("fa-IR", 1065), ("fi-FI", 1035), ("fil-PH", 1124), ("fr-BE", 2060),
        ("fr-CA", 3084), ("fr-CH", 4108), ("fr-FR", 1036), ("fr-LU", 5132), ("fr-MC", 6156), ("ga-IE", 2108),
        ("gd-GB", 1169), ("gl-ES", 1110), ("gu-IN", 1095), ("ha-Latn-NG", 1128), ("he-IL", 1037), ("hi-IN", 1081),
        ("hr-BA", 4122), ("hr-HR", 1050), ("hu-HU", 1038), ("hy-AM", 1067), ("id-ID", 1057), ("is-IS", 1039),
        ("it-CH", 2064), ("it-IT", 1040), ("ja-JP", 1041), ("ka-GE", 1079), ("kk-KZ", 1087), ("km-KH", 1107),
        ("kn-IN", 1099), ("ko-KR", 1042), ("lb-LU", 1134), ("lo-LA", 1108), ("lt-LT", 1063), ("lv-LV", 1062),
        ("mi-NZ", 1153), ("mk-MK", 1071), ("ml-IN", 1100), ("mn-MN", 1104), ("mr-IN", 1102), ("ms-BN", 2110),
        ("ms-MY", 1086), ("mt-MT", 1082), ("nb-NO", 1044), ("ne-NP", 1121), ("nl-BE", 2067), ("nl-NL", 1043),
        ("nn-NO", 2068), ("or-IN", 1096), ("pa-IN", 1094), ("pl-PL", 1045), ("pt-BR", 1046), ("pt-PT", 2070),
        ("qps-PLOC", 1281), ("qps-PLOCA", 1534), ("qps-PLOCM", 2559), ("quz-PE", 3179), ("ro-RO", 1048), ("ru-RU", 1049),
        ("si-LK", 1115), ("sk-SK", 1051), ("sl-SI", 1060), ("sq-AL", 1052), ("sr-Cyrl", 27674), ("sr-Cyrl-BA", 7194),
        ("sr-Cyrl-CS", 3098), ("sr-Latn-CS", 2074), ("sv-FI", 2077), ("sv-SE", 1053), ("sw-KE", 1089), ("ta-IN", 1097),
        ("te-IN", 1098), ("th-TH", 1054), ("tk-TM", 1090), ("tr-TR", 1055), ("ug-CN", 1152), ("uk-UA", 1058),
        ("ur-PK", 1056), ("vi-VN", 1066), ("zh-CN", 2052), ("zh-HK", 3076), ("zh-MO", 5124), ("zh-SG", 4100),
        ("zh-TW", 1028),
    ];
    T.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, l)| *l).unwrap_or(4096)
}

/// `GetRegionalConfiguration`: the cultures of the client ordered by native name, each with indexes into the shared lists of short date
/// and short time patterns (`GetAllDateTimePatterns('d')` / `('t')`, in first-seen order, no duplicates). Without a client there are no
/// supported cultures and the lists are empty (`ClientCultures.SupportedCultureInfos` is empty; the command does not fail).
pub(crate) fn get_regional_configuration(state: &ex_http::AppState) -> Answer {
    let mut list = state.config.owa.client_dir.as_deref().map(crate::regional::supported_cultures).unwrap_or_default();
    list.sort_by_key(|c| c.native.to_lowercase());
    let (mut dates, mut times): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    fn index(all: &mut Vec<String>, pattern: &str) -> usize {
        all.iter().position(|p| p == pattern).unwrap_or_else(|| {
            all.push(pattern.to_owned());
            all.len() - 1
        })
    }
    let mut cultures = Vec::with_capacity(list.len());
    for c in &list {
        let (d, t) = valid_formats(state, &c.name);
        let split = |s: &str| -> Vec<String> {
            let mut seen: Vec<String> = Vec::new();
            for p in s.split(", ").filter(|p| !p.is_empty()) {
                if !seen.iter().any(|x| x == p) {
                    seen.push(p.to_owned());
                }
            }
            seen
        };
        let short_dates: Vec<usize> = split(&d).iter().map(|p| index(&mut dates, p)).collect();
        let short_times: Vec<usize> = split(&t).iter().map(|p| index(&mut times, p)).collect();
        cultures.push(json!({"LCID": lcid_of(&c.name), "Name": c.name, "NativeName": c.native, "ShortDateFormatsIndexes": short_dates, "ShortTimeFormatsIndexes": short_times}));
    }
    Answer::Json(json!({"Header": {"ServerVersionInfo": crate::service::server_version_info()}, "SupportedCultures": cultures,
        "SupportedShortDateFormats": dates, "SupportedShortTimeFormats": times}))
}

/// `GetAvailableCultures`: the cultures of the installed language packs (`ClientCultures.SupportedCultureInfos`), each with its name,
/// native name and LCID. Without a client there is no language pack and the command fails (`ErrorCouldNotRetrieveCultureInfo`).
pub(crate) fn get_available_cultures(state: &ex_http::AppState) -> Answer {
    let header = json!({"ServerVersionInfo": crate::service::server_version_info()});
    let list = state.config.owa.client_dir.as_deref().map(crate::regional::supported_cultures).unwrap_or_default();
    if list.is_empty() {
        return Answer::Json(json!({"Header": header, "Body": {"__type": "GetAvailableCulturesResponseMessage:#Exchange", "MessageText": "The culture information could not be retrieved.",
            "ResponseCode": "ErrorInternalServerError", "ResponseClass": "Error", "DescriptiveLinkKey": 0, "MessageXml": null}}));
    }
    let cultures: Vec<Value> = list.iter().map(|c| json!({"Name": c.name, "NativeName": c.native, "LCID": lcid_of(&c.name)})).collect();
    Answer::Json(json!({"Header": header, "Body": {"__type": "GetAvailableCulturesResponseMessage:#Exchange", "MessageText": null, "ResponseCode": "NoError",
        "ResponseClass": "Success", "DescriptiveLinkKey": 0, "MessageXml": null, "AvailableCultures": cultures}}))
}
