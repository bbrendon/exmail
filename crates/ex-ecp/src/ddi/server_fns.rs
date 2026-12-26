//! The predefined types of `Servers.xaml` and `Databases.xaml`: `ServerVersion`, `EnhancedTimeSpan`, `RtlUtil` and the
//! static helpers of `ServersService`.

use super::expr::ExprError;
use super::value::V;

/// The marker field of a `ServerVersion` value (the expression language has no types of its own).
const VERSION: &str = "__serverversion";

fn number(part: Option<&str>) -> Option<i64> {
    part.and_then(|p| p.parse::<u16>().ok()).map(i64::from)
}

/// `ServerVersion` of `AdminDisplayVersion` (`Version 15.2 (Build 2562.57)`): an object with `Major` and the text.
pub fn server_version(v: &V) -> Result<V, ExprError> {
    let text = v.to_text();
    let parse = || {
        let rest = text.strip_prefix("Version ")?;
        let (short, build) = rest.split_once(" (Build ")?;
        let (major, minor) = short.split_once('.')?;
        let (build, revision) = build.strip_suffix(')')?.split_once('.')?;
        Some((number(Some(major))?, number(Some(minor))?, number(Some(build))?, number(Some(revision))?))
    };
    let (major, minor, build, _) = parse().ok_or_else(|| ExprError::Eval("the value is not a server version".into()))?;
    Ok(V::Obj(vec![
        (VERSION.into(), V::Str(text.clone())),
        ("Major".into(), V::Int(major)),
        ("Minor".into(), V::Int(minor)),
        ("Build".into(), V::Int(build)),
    ]))
}

/// The methods of a `ServerVersion` value: `ToString()` and `ToInt()`; `None` for another value or method.
pub fn version_method(recv: &V, name: &str) -> Option<V> {
    let V::Obj(o) = recv else { return None };
    let field = |k: &str| o.iter().find(|(n, _)| n == k).map(|(_, v)| v);
    let V::Str(text) = field(VERSION)? else { return None };
    let int = |k: &str| match field(k) {
        Some(V::Int(i)) => *i,
        _ => 0,
    };
    match name.to_ascii_lowercase().as_str() {
        "tostring" => Some(V::Str(text.clone())),
        "toint" => Some(V::Int((int("Build") & 0x7FFF) | ((int("Minor") & 0x3F) << 16) | ((int("Major") & 0x3F) << 22) | 0x7000_8000)),
        _ => None,
    }
}

/// `EnhancedTimeSpan` from its text (`[d.]hh:mm:ss`): `Days` and `TotalSeconds`.
pub fn time_span(v: &V) -> Result<V, ExprError> {
    let bad = || ExprError::Eval("String was not recognized as a valid TimeSpan.".into());
    let text = v.to_text();
    let (days, clock) = match text.split_once('.') {
        Some((d, c)) if c.contains(':') => (d.parse::<u32>().map_err(|_| bad())?, c.to_owned()),
        _ => (0, text.clone()),
    };
    let parts: Vec<u32> = clock.split(':').map(|p| p.parse::<u32>().map_err(|_| bad())).collect::<Result<_, _>>()?;
    let [h, m, s] = parts[..] else { return Err(bad()) };
    if h > 23 || m > 59 || s > 59 {
        return Err(bad());
    }
    let total = i64::from(days) * 86_400 + i64::from(h) * 3600 + i64::from(m) * 60 + i64::from(s);
    Ok(V::Obj(vec![("Days".into(), V::Int(i64::from(days))), ("TotalSeconds".into(), V::Int(total))]))
}

/// `RtlUtil.ConvertToDecodedBidiString` for a left-to-right culture (the control panel here is en-US).
pub fn decoded_bidi(v: &V) -> V {
    V::Str(v.to_text().replace('(', "\u{200E}(").replace(')', ")\u{200E}"))
}

/// `ServersService.CountMountedCopy`: the copies whose status is `Mounted`.
pub fn count_mounted(v: &V) -> V {
    let V::List(l) = v else { return V::Int(0) };
    let mounted = |c: &&V| matches!(c, V::Obj(o) if o.iter().any(|(n, v)| n == "Status" && v.to_text() == "Mounted"));
    V::Int(l.iter().filter(mounted).count() as i64)
}

/// `ServersService.IsCurrentExchangeMajorVersion` (`Server.CurrentExchangeMajorVersion` is 15).
pub fn is_current_major(v: &V) -> V {
    let major = match v {
        V::Obj(o) => o.iter().find(|(n, _)| n == "Major").map(|(_, v)| v.clone()),
        _ => None,
    };
    V::Bool(major == Some(V::Int(15)))
}

/// `VirtualDirectoryService.GetWebSiteNameFromVDirName`: the text of the last parenthesised part of the name.
pub fn web_site_name(name: &V) -> V {
    let text = name.to_text();
    let part = text.rmatch_indices('(').find_map(|(i, _)| {
        let inner = &text[i + 1..];
        let inner = &inner[..inner.find(')')?];
        (!inner.is_empty() && inner.chars().all(|c| c.is_alphanumeric() || c == '_' || c.is_whitespace())).then(|| inner.to_owned())
    });
    part.map_or(V::Null, V::Str)
}

/// `VirtualDirectoryService.AuthenticationMethodsToText`: the descriptions of the `AuthenticationMethod` values.
pub fn authentication_methods_text(methods: &V) -> V {
    let describe = |m: &str| match m {
        "Ntlm" => "NTLM".to_owned(),
        "Fba" => "FBA".to_owned(),
        "WindowsIntegrated" => "Integrated Windows".to_owned(),
        "WSSecurity" => "Windows SharePoint Security".to_owned(),
        other => other.to_owned(),
    };
    let names: Vec<String> = match methods {
        V::List(l) => l.iter().map(|m| describe(&m.to_text())).collect(),
        V::Null => Vec::new(),
        other => other.to_text().split(',').map(|m| describe(m.trim())).filter(|m| !m.is_empty()).collect(),
    };
    V::Str(names.join(", "))
}
