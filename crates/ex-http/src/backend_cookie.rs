//! The `X-BackEndCookie` the Exchange front end (HttpProxy) sets on proxied answers, and the dates IIS writes.
//!
//! The cookie is named
//! `X-BackEndCookie`, `HttpOnly`, `Secure` on TLS, with the path of the request's application (`GetCookiePath`).
//! Its value is a set of `key=entry` pairs joined by `&`. The key is the anchor mailbox's `ToCookieKey` (the user's
//! SID, with `=` replaced); the entry is a `BackEndDatabase*CookieEntry.ToString()` (`Database~<mdb guid>~<domain>~<expiry
//! "s">[~<resource forest>[~<org mailbox db 0|1>]]`) run through `BackEndCookieEntryBase.Obscurify` (every byte XOR
//! 0xFF, then base64). The entry lives `LongLivedBackEndServerCookieLifeTime` (30 days) and the cookie expires at the
//! latest expiry of its entries. An incoming cookie's entries are kept when they parse and have not expired (at most
//! `MaxBackEndCookieEntries`, counted from the last), see `SanitizeCookie`.
//! Lab captures: analysis/live/http-activesync.txt (plain entry), http-autodiscover.txt, ews-ntlm.txt (the
//! organization-aware entry with the resource forest).

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const NAME: &str = "X-BackEndCookie";
/// `BackEndCookieEntryBase.LongLivedBackEndServerCookieLifeTime`.
const LIFETIME_SECS: i64 = 30 * 24 * 3600;
/// `BackEndCookieEntryBase.MaxBackEndServerCookieEntries`.
const MAX_ENTRIES: usize = 5;

/// Which entry shape the virtual directory's front end writes. The lab's ActiveSync answers carry the plain
/// `BackEndDatabaseCookieEntry`; EWS and Autodiscover carry the organization-aware one (`~<forest>~0`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shape {
    Plain,
    OrganizationAware,
}

pub fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs() as i64
}

/// (year, month, day, hour, minute, second, weekday 0 = Sunday) of a Unix time.
fn civil(t: i64) -> (i64, u32, u32, u32, u32, u32, usize) {
    let days = t.div_euclid(86400);
    let rem = t.rem_euclid(86400) as u32;
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    let wd = (days + 4).rem_euclid(7) as usize;
    (y, m, d, rem / 3600, rem % 3600 / 60, rem % 60, wd)
}

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// IIS's `Date` header: `Sat, 05 Dec 2026 03:43:16 GMT`.
pub fn http_date(t: i64) -> String {
    let (y, m, d, hh, mm, ss, wd) = civil(t);
    format!("{}, {d:02} {} {y:04} {hh:02}:{mm:02}:{ss:02} GMT", DAYS[wd], MONTHS[m as usize - 1])
}

/// ASP.NET's cookie `expires`: `Mon, 04-Jan-2027 03:43:17 GMT`.
fn cookie_date(t: i64) -> String {
    let (y, m, d, hh, mm, ss, wd) = civil(t);
    format!("{}, {d:02}-{}-{y:04} {hh:02}:{mm:02}:{ss:02} GMT", DAYS[wd], MONTHS[m as usize - 1])
}

/// `ExDateTime.ToString("s")`.
fn sortable(t: i64) -> String {
    let (y, m, d, hh, mm, ss, _) = civil(t);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}")
}

fn parse_sortable(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 19 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d, hh, mm, ss) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146097 + doe - 719468) * 86400 + hh * 3600 + mm * 60 + ss)
}

/// The mailbox database GUID of the cookie entry: the identity OWA reports as the mailbox database (MdbGuid).
pub fn database_guid(hostname: &str) -> uuid::Uuid {
    ex_core::ids::deployment_id(hostname)
}

/// The user's SID, the cookie key: a stable domain SID derived from the server's identity and the account id as
/// the relative id (lab: S-1-5-21-a-b-c-1146). exmail keeps no objectSid of its own for local accounts.
pub fn sid(hostname: &str, account_id: i64) -> String {
    let id = ex_core::ids::deployment_id(hostname);
    let b = id.as_bytes();
    let w = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    format!("S-1-5-21-{}-{}-{}-{}", w(0), w(4), w(8), 1000 + account_id)
}

/// `Obscurify`: ASCII bytes XOR 0xFF, base64.
fn obscurify(clear: &str) -> String {
    let x: Vec<u8> = clear.bytes().map(|b| b ^ 0xFF).collect();
    STANDARD.encode(x)
}

fn unobscurify(s: &str) -> Option<String> {
    let x = STANDARD.decode(s).ok()?;
    String::from_utf8(x.into_iter().map(|b| b ^ 0xFF).collect()).ok().filter(|s| s.is_ascii())
}

/// `BackEndCookieEntryParser.TryParse` for the database entries: the expiry of a valid one. (A server entry needs
/// the front end's server list and never occurs in exmail's own cookies.)
fn entry_expiry(value: &str) -> Option<i64> {
    let clear = unobscurify(value)?;
    let p: Vec<&str> = clear.split('~').collect();
    if p.len() < 4 || !p[0].eq_ignore_ascii_case("Database") || uuid::Uuid::parse_str(p[1]).is_err() {
        return None;
    }
    parse_sortable(p[3])
}

/// The `Set-Cookie` value for an authenticated answer. `incoming` is the request's `Cookie` header(s).
pub fn set_cookie(hostname: &str, account_id: i64, shape: Shape, path: &str, secure: bool, incoming: &[&str], now: i64) -> String {
    let forest = hostname.split_once('.').map_or(hostname, |(_, d)| d);
    let expiry = now + LIFETIME_SECS;
    let mut clear = format!("Database~{}~~{}", database_guid(hostname), sortable(expiry));
    if shape == Shape::OrganizationAware {
        clear.push_str(&format!("~{forest}~0"));
    }
    let key = sid(hostname, account_id).replace(' ', "_").replace('=', "+");
    // The request's own cookie, entries in order (HttpValueCollection).
    let mut entries: Vec<(String, String)> = Vec::new();
    for line in incoming {
        for part in line.split(';') {
            let Some((n, v)) = part.trim().split_once('=') else { continue };
            if !n.trim().eq_ignore_ascii_case(NAME) {
                continue;
            }
            entries.clear();
            for kv in v.split('&').filter(|s| !s.is_empty()) {
                let (k, e) = kv.split_once('=').unwrap_or((kv, ""));
                entries.push((k.to_owned(), e.to_owned()));
            }
        }
    }
    let ours = obscurify(&clear);
    match entries.iter_mut().find(|(k, _)| *k == key) {
        Some(e) => e.1 = ours,
        None => entries.push((key, ours)),
    }
    // SanitizeCookie: from the last entry, drop what does not parse, has expired, or exceeds the maximum.
    let mut kept = 0;
    let mut latest = i64::MIN;
    let mut keep = vec![false; entries.len()];
    for i in (0..entries.len()).rev() {
        if kept < MAX_ENTRIES
            && let Some(exp) = entry_expiry(&entries[i].1)
            && exp >= now
        {
            keep[i] = true;
            kept += 1;
            latest = latest.max(exp);
        }
    }
    let value = entries.iter().zip(&keep).filter(|(_, k)| **k).map(|((k, e), _)| format!("{k}={e}")).collect::<Vec<_>>().join("&");
    format!("{NAME}={value}; expires={}; path={path}{}; HttpOnly", cookie_date(latest), if secure { "; secure" } else { "" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_lab_cookie_bytes() {
        // analysis/live/http-activesync.txt: Database~404978a9-...~~2027-01-04T03:43:17
        assert_eq!(
            obscurify("Database~404978a9-0d8f-4adb-8b28-5312192037c0~~2027-01-04T03:43:17"),
            "u56Lnp2ejJqBy8/LxsjHnsbSz5vHmdLLnpud0sedzcfSyszOzc7Gzc/MyJzPgYHNz83I0s/O0s/Lq8/MxcvMxc7I"
        );
        assert_eq!(cookie_date(parse_sortable("2027-01-04T03:43:17").unwrap()), "Mon, 04-Jan-2027 03:43:17 GMT");
        assert_eq!(http_date(parse_sortable("2026-12-05T03:43:16").unwrap()), "Sat, 05 Dec 2026 03:43:16 GMT");
    }

    #[test]
    fn cookie_shape_and_incoming_entries() {
        let now = parse_sortable("2026-12-05T03:43:17").unwrap();
        let c = set_cookie("texch.contoso.com", 146, Shape::Plain, "/Microsoft-Server-ActiveSync", true, &[], now);
        assert!(c.starts_with("X-BackEndCookie=S-1-5-21-"), "{c}");
        assert!(c.ends_with("; expires=Mon, 04-Jan-2027 03:43:17 GMT; path=/Microsoft-Server-ActiveSync; secure; HttpOnly"), "{c}");
        let v = c.strip_prefix("X-BackEndCookie=").unwrap().split(';').next().unwrap();
        let (k, e) = v.split_once('=').unwrap();
        assert!(k.ends_with("-1146"), "{k}");
        assert!(unobscurify(e).unwrap().ends_with("~~2027-01-04T03:43:17"));
        let org = set_cookie("texch.contoso.com", 146, Shape::OrganizationAware, "/EWS", true, &[], now);
        let e = org.strip_prefix("X-BackEndCookie=").unwrap().split(';').next().unwrap().split_once('=').unwrap().1;
        assert!(unobscurify(e).unwrap().ends_with("~~2027-01-04T03:43:17~contoso.com~0"), "{org}");
        // Sending the cookie back keeps one entry for the user; an expired or garbage entry is dropped, a valid
        // entry of another user is kept (and may extend the expiry).
        let other = obscurify("Database~404978a9-0d8f-4adb-8b28-5312192037c0~~2027-02-01T00:00:00");
        let old = obscurify("Database~404978a9-0d8f-4adb-8b28-5312192037c0~~2026-01-01T00:00:00");
        let inc = format!("a=b; X-BackEndCookie={k}={e}&S-1-5-21-1-2-3-1500={other}&S-1-5-21-1-2-3-1501={old}&junk=zz; c=d");
        let c2 = set_cookie("texch.contoso.com", 146, Shape::Plain, "/Microsoft-Server-ActiveSync", true, &[&inc], now);
        assert!(c2.contains(&format!("{k}=")) && c2.contains("S-1-5-21-1-2-3-1500=") && !c2.contains("1501") && !c2.contains("junk"), "{c2}");
        assert!(c2.contains("expires=Mon, 01-Feb-2027 00:00:00 GMT"), "{c2}");
    }
}
