//! The Regional settings slab (`Customize/RegionalSettings.ascx`, slice 12d): the options of its language and time zone lists
//! (`RegionalSettingsSlab.Page_Load`) and the `LanguageDateSets` / `LanguageTimeSets` of `RegionalProperties.GetScriptDescriptors`
//! (`RegionalSettingsSlab` static constructor).
//!
//! The cultures are the installed language packs of Exchange (registry keys); exmail has the cultures of the OWA client it serves (`[owa] client_dir`,
//! `scripts/globalize/*`), whose names, month names and AM/PM designators are the data here instead of the .NET/ICU tables of the original: the list
//! is shorter (the client has fewer cultures than the lab has language packs) and some native names, abbreviations and designators differ. The
//! patterns of the sets are `GetAllDateTimePatterns('d' / 't')` where `ex_directory::culture_formats` has them, else the culture file's short patterns.

use super::ecp::js_json;
use super::engine::{Ctl, K};
use std::path::Path;
use unicode_normalization::UnicodeNormalization;

pub const SUBTYPE: &str = "RegionalProperties";

/// One language of the list: the culture name and its native name.
struct Lang {
    name: String,
    native: String,
    rtl: bool,
}

/// What the page needs besides the service answer: the options and the two descriptor dictionaries (JSON text).
pub struct PageData {
    languages: Vec<(String, String)>,
    zones: Vec<(String, String)>,
    pub date_sets: String,
    pub time_sets: String,
}

/// `JavaScriptSerializer` of the dictionaries and the `ListItem`s, from the OWA client directory. Without one the lists are empty.
pub fn page_data(owa_client_dir: Option<&Path>) -> PageData {
    let cultures = owa_client_dir.map(ex_owa::supported_cultures).unwrap_or_default();
    // the default culture's file has no `nativeName` (`ex_owa` then shows the tag): its `englishName` is the name
    let named = |c: ex_owa::shared_options::Culture| {
        let native = if c.native == c.name { english_name(owa_client_dir, &c.name).unwrap_or(c.native) } else { c.native };
        Lang { name: c.name, native, rtl: c.rtl }
    };
    let installed: Vec<String> = super::regional_cultures::installed_specific_cultures().iter().map(|c| c.to_ascii_lowercase()).collect();
    let mut langs: Vec<Lang> = cultures.into_iter().filter(|c| installed.contains(&c.name.to_ascii_lowercase())).map(named).collect();
    // `SortedList` of the native names (`Comparer.Default`: culture sensitive); `SortedList.Add` of a name twice would throw, the first one stays
    langs.sort_by(|a, b| collation_key(&a.native).cmp(&collation_key(&b.native)).then_with(|| a.native.cmp(&b.native)));
    langs.dedup_by(|b, a| a.native == b.native);
    let mut by_name: Vec<&Lang> = langs.iter().collect();
    by_name.sort_by(|a, b| a.name.cmp(&b.name));
    let (mut dates, mut times) = (Vec::new(), Vec::new());
    for l in &by_name {
        let cal = owa_client_dir.map(|d| Calendar::load(d, &l.name)).unwrap_or_default();
        let mark = if l.rtl { '\u{200F}' } else { '\u{200E}' };
        let (d, t) = patterns(&l.name, &cal);
        dates.push((l.name.clone(), set(&d, |p| format!("{mark}{}{mark}", cal.format(p, SAMPLE_DATE)))));
        times.push((l.name.clone(), set(&t, |p| format!("{mark}{}{mark} - {mark}{}{mark}", cal.format(p, SAMPLE_START), cal.format(p, SAMPLE_END)))));
    }
    // `RtlUtil.ConvertToDecodedBidiString` of the names with the direction of the page
    let languages = langs.iter().map(|l| (bidi(&l.native, false), l.name.clone())).collect();
    let zones = ex_owa::shared_options::time_zones().into_iter().map(|(name, key)| (bidi(&name, false), key)).collect();
    let dict = |l: Vec<(String, String)>| format!("{{{}}}", l.into_iter().map(|(k, v)| format!("{}:{v}", js_json(&k))).collect::<Vec<_>>().join(","));
    PageData { languages, zones, date_sets: dict(dates), time_sets: dict(times) }
}

fn english_name(dir: Option<&Path>, culture: &str) -> Option<String> {
    let dir = dir?;
    let version = ex_owa::client_version(dir)?;
    let file = dir.join("prem").join(version).join("scripts/globalize").join(format!("globalize.culture.{}.js", culture.to_ascii_lowercase()));
    js_string_after(&std::fs::read_to_string(file).ok()?, "englishName:")
}

/// `RtlUtil.ConvertToDecodedBidiString`.
fn bidi(s: &str, rtl: bool) -> String {
    let m = if rtl { '\u{200F}' } else { '\u{200E}' };
    s.replace('(', &format!("{m}(")).replace(')', &format!("){m}"))
}

fn set(patterns: &[String], f: impl Fn(&str) -> String) -> String {
    format!("{{{}}}", patterns.iter().map(|p| format!("{}:{}", js_json(p), js_json(&f(p)))).collect::<Vec<_>>().join(","))
}

/// The `DateTime` values of the samples: 2013-09-01 (a Sunday), 01:01 and 23:59.
const SAMPLE_DATE: (u32, u32, u32, u32, u32) = (2013, 9, 1, 0, 0);
const SAMPLE_START: (u32, u32, u32, u32, u32) = (2013, 9, 1, 1, 1);
const SAMPLE_END: (u32, u32, u32, u32, u32) = (2013, 9, 1, 23, 59);

/// The ordering of `CompareInfo.Compare` for native names: script, then the letters without case and accents, then the accents.
fn collation_key(s: &str) -> (u8, String) {
    let base: String = s.nfd().filter(|c| !('\u{300}'..='\u{36F}').contains(c)).flat_map(char::to_lowercase).collect();
    let script = base.chars().find(|c| c.is_alphabetic()).map_or(0, |c| match c as u32 {
        0..=0x24F | 0x1E00..=0x1EFF => 0,
        0x370..=0x3FF => 1,
        0x400..=0x52F => 2,
        0x530..=0x58F => 3,
        0x590..=0x5FF => 4,
        0x600..=0x6FF | 0x750..=0x77F => 5,
        0x900..=0x97F => 6,
        0x980..=0x9FF => 7,
        0xA00..=0xA7F => 8,
        0xB00..=0xB7F => 10,
        0xB80..=0xBFF => 11,
        0xC00..=0xC7F => 12,
        0xC80..=0xCFF => 13,
        0xD00..=0xD7F => 14,
        0xE00..=0xE7F => 16,
        0x1200..=0x137F => 20,
        0xAC00..=0xD7AF | 0x1100..=0x11FF => 22,
        0x4E00..=0x9FFF => 23,
        0x3040..=0x30FF => 24,
        _ => 30,
    });
    (script, base)
}

/// The patterns of a culture: `GetAllDateTimePatterns('d')` and `('t')`, split at ", " like `culture_formats` stores them.
fn patterns(name: &str, cal: &Calendar) -> (Vec<String>, Vec<String>) {
    match ex_directory::culture_formats::lookup(name) {
        Some((d, t)) => (split(d), split(t)),
        None => (vec![cal.short_date.clone()], vec![cal.short_time.clone()]),
    }
}

fn split(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in s.split(", ").filter(|p| !p.is_empty()) {
        if !out.iter().any(|x| x == p) {
            out.push(p.to_owned());
        }
    }
    out
}

/// The calendar of a culture file (`Globalize.addCultureInfo`): names, designators, separators and the short patterns.
pub(crate) struct Calendar {
    months: Vec<String>,
    months_abbr: Vec<String>,
    days: Vec<String>,
    days_abbr: Vec<String>,
    am: String,
    pm: String,
    date_sep: String,
    time_sep: String,
    short_date: String,
    short_time: String,
}

impl Default for Calendar {
    /// The invariant (English) calendar that a culture file inherits from.
    fn default() -> Calendar {
        let v = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        Calendar {
            months: v(&["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"]),
            months_abbr: v(&["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]),
            days: v(&["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"]),
            days_abbr: v(&["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]),
            am: "AM".to_owned(),
            pm: "PM".to_owned(),
            date_sep: "/".to_owned(),
            time_sep: ":".to_owned(),
            short_date: "M/d/yyyy".to_owned(),
            short_time: "h:mm tt".to_owned(),
        }
    }
}

/// The JavaScript string literals of a `[...]` list that follows `key` (`\uXXXX` escapes decoded).
fn js_list(js: &str, key: &str) -> Option<Vec<String>> {
    let at = js.find(key)? + key.len();
    let rest = &js[at..];
    let end = rest.find(']')?;
    Some(strings_of(&rest[..end]))
}

fn strings_of(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '"' {
            continue;
        }
        let mut cur = String::new();
        while let Some(c) = it.next() {
            match c {
                '"' => break,
                '\\' => match it.next() {
                    Some('u') => {
                        let h: String = (0..4).filter_map(|_| it.next()).collect();
                        if let Some(ch) = u32::from_str_radix(&h, 16).ok().and_then(char::from_u32) {
                            cur.push(ch);
                        }
                    }
                    Some('n') => cur.push('\n'),
                    Some(o) => cur.push(o),
                    None => {}
                },
                c => cur.push(c),
            }
        }
        out.push(cur);
    }
    out
}

/// The first string literal after `key` (`key` ends before the opening quote), decoded.
fn js_string_after(js: &str, key: &str) -> Option<String> {
    let at = js.find(key)? + key.len();
    let rest = js[at..].strip_prefix('"')?;
    // up to the closing quote that is not escaped
    let mut end = 0;
    let b = rest.as_bytes();
    while end < b.len() && b[end] != b'"' {
        end += if b[end] == b'\\' { 2 } else { 1 };
    }
    strings_of(&format!("\"{}\"", rest.get(..end.min(rest.len()))?)).into_iter().next()
}

impl Calendar {
    pub(crate) fn load(client_dir: &Path, culture: &str) -> Calendar {
        let mut c = Calendar::default();
        let Some(version) = ex_owa::client_version(client_dir) else { return c };
        let file = client_dir.join("prem").join(version).join("scripts/globalize").join(format!("globalize.culture.{}.js", culture.to_ascii_lowercase()));
        let Ok(js) = std::fs::read_to_string(file) else { return c };
        let Some(at) = js.find("calendars:{standard:{") else { return c };
        let js = &js[at..];
        let named = |key: &str| js_list(js, key).filter(|l| l.len() >= 7);
        if let Some(l) = js_list(js, "months:{names:[").filter(|l| l.len() >= 12) {
            c.months = l;
        }
        if let Some(m) = js.find("months:{")
            && let Some(l) = js_list(&js[m..], "namesAbbr:[").filter(|l| l.len() >= 12)
        {
            c.months_abbr = l;
        }
        if let Some(l) = named("days:{names:[") {
            c.days = l;
        }
        if let Some(l) = named("namesAbbr:[") {
            c.days_abbr = l;
        }
        // `AM:["x","x","x"]` or `AM:null`
        c.am = js_list(js, "AM:[").and_then(|l| l.into_iter().next()).unwrap_or_default();
        c.pm = js_list(js, "PM:[").and_then(|l| l.into_iter().next()).unwrap_or_default();
        if let Some(s) = js_string_after(js, "\"/\":") {
            c.date_sep = s;
        }
        if let Some(s) = js_string_after(js, "\":\":") {
            c.time_sep = s;
        }
        if let Some(p) = js.find("patterns:{") {
            if let Some(d) = js_string_after(&js[p..], "d:") {
                c.short_date = d;
            }
            if let Some(t) = js_string_after(&js[p..], ",t:") {
                c.short_time = t;
            }
        }
        c
    }

    /// `DateTime.ToString(pattern, culture)` for the custom patterns of the short date and time lists.
    fn format(&self, pattern: &str, (y, mo, d, h, mi): (u32, u32, u32, u32, u32)) -> String {
        self.format_at(pattern, (y, mo, d, h, mi, 0))
    }

    /// The same with seconds (`DateTime.ToString(pattern, culture)` of a list column).
    pub(crate) fn format_at(&self, pattern: &str, (y, mo, d, h, mi, sec): (u32, u32, u32, u32, u32, u32)) -> String {
        let chars: Vec<char> = pattern.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            let run = chars[i..].iter().take_while(|x| **x == c).count();
            let num = |v: u32, w: usize| format!("{v:0w$}");
            match c {
                '\'' | '"' => {
                    let mut j = i + 1;
                    while j < chars.len() && chars[j] != c {
                        out.push(chars[j]);
                        j += 1;
                    }
                    i = j + 1;
                    continue;
                }
                '\\' => {
                    if let Some(n) = chars.get(i + 1) {
                        out.push(*n);
                    }
                    i += 2;
                    continue;
                }
                'd' => {
                    // 2013-09-01 is a Sunday
                    let wd = day_of_week(y, mo, d) as usize;
                    out.push_str(&match run {
                        1 => num(d, 1),
                        2 => num(d, 2),
                        3 => self.days_abbr.get(wd).cloned().unwrap_or_default(),
                        _ => self.days.get(wd).cloned().unwrap_or_default(),
                    });
                }
                'M' => out.push_str(&match run {
                    1 => num(mo, 1),
                    2 => num(mo, 2),
                    3 => self.months_abbr.get(mo as usize - 1).cloned().unwrap_or_default(),
                    _ => self.months.get(mo as usize - 1).cloned().unwrap_or_default(),
                }),
                'y' => out.push_str(&match run {
                    1 => num(y % 100, 1),
                    2 => num(y % 100, 2),
                    _ => num(y, run.max(4)),
                }),
                'h' => out.push_str(&num(if h % 12 == 0 { 12 } else { h % 12 }, run.min(2))),
                'H' => out.push_str(&num(h, run.min(2))),
                'm' => out.push_str(&num(mi, run.min(2))),
                's' => out.push_str(&num(sec, run.min(2))),
                't' => {
                    let t = if h < 12 { &self.am } else { &self.pm };
                    if run == 1 { out.extend(t.chars().take(1)) } else { out.push_str(t) }
                }
                '/' => out.push_str(&self.date_sep),
                ':' => out.push_str(&self.time_sep),
                other => out.extend(std::iter::repeat_n(other, run)),
            }
            i += run;
        }
        out
    }
}

/// Day of week of a Gregorian date, Sunday = 0 (Sakamoto).
fn day_of_week(y: u32, m: u32, d: u32) -> u32 {
    const T: [u32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    (y + y / 4 - y / 100 + y / 400 + T[m as usize - 1] + d) % 7
}

// ---- the slab -------------------------------------------------------------------------------------------------------------------------

/// `RegionalSettingsSlab.Page_Load`: the items of `ddlLanguage` and `ddlTimeZone`.
pub fn fill(tree: &mut Ctl, data: &PageData) {
    let item = |text: &str, value: &str| {
        let mut k = Ctl { k: K::Ext("asp:listitem".to_owned()), id: None, cid: String::new(), attrs: Vec::new(), kids: Vec::new(), visible: true };
        k.attrs.push(("Text".to_owned(), text.to_owned()));
        k.attrs.push(("Value".to_owned(), value.to_owned()));
        k.attrs.push(("\u{1}Bidi".to_owned(), "1".to_owned()));
        k
    };
    fn walk(c: &mut Ctl, data: &PageData, item: &dyn Fn(&str, &str) -> Ctl) {
        if matches!(&c.k, K::Ext(t) if t == "asp:dropdownlist") {
            match c.id.as_deref() {
                Some(i) if i.eq_ignore_ascii_case("ddlLanguage") => c.kids.extend(data.languages.iter().map(|(t, v)| item(t, v))),
                Some(i) if i.eq_ignore_ascii_case("ddlTimeZone") => c.kids.extend(data.zones.iter().map(|(t, v)| item(t, v))),
                _ => {}
            }
        }
        for k in &mut c.kids {
            walk(k, data, item);
        }
    }
    walk(tree, data, &item);
}

/// The page data as the `RegionalData` preload hands it to the engine (JSON, so the engine needs no server state).
pub fn encode(d: &PageData) -> String {
    serde_json::json!({"l": d.languages, "z": d.zones, "d": d.date_sets, "t": d.time_sets}).to_string()
}

pub fn decode(s: &str) -> PageData {
    let v: serde_json::Value = serde_json::from_str(s).unwrap_or_default();
    let pairs = |k: &str| -> Vec<(String, String)> {
        v[k].as_array().into_iter().flatten().filter_map(|p| Some((p[0].as_str()?.to_owned(), p[1].as_str()?.to_owned()))).collect()
    };
    PageData { languages: pairs("l"), zones: pairs("z"), date_sets: v["d"].as_str().unwrap_or("{}").to_owned(), time_sets: v["t"].as_str().unwrap_or("{}").to_owned() }
}
