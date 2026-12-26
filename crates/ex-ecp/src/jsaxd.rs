//! `js.axd?resources=<alias>&v=<build>&c=<culture>`: the client string resources of a script bucket.
//!
//! The script buckets are the `CombinableScripts` of `App_Themes/Default/Fixed.skin`; the texts come from the managed
//! resources named by the assembly-level `ScriptResource` attributes ([`crate::resources`]).

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use chrono::{DateTime, Utc};

use crate::resources::{CONTROL_PANEL, Resources};
use crate::{Ctx, errorpage, with_back_end_headers};

/// One `<ajaxToolkit:ScriptEntry>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Simple name of the assembly (`Microsoft.Exchange.Management.ControlPanel`).
    pub assembly: String,
    pub name: String,
    pub skip_script_resources: bool,
}

/// One `<ajaxToolkit:CombinableScripts>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bucket {
    pub alias: String,
    pub entries: Vec<Entry>,
}

/// Reads the buckets of a skin file (`<%-- --%>` comments are dropped). Anything that is not one of the two tags is ignored.
pub fn parse_skin(text: &str) -> Vec<Bucket> {
    let mut clean = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("<%--") {
        clean.push_str(&rest[..i]);
        rest = match rest[i..].find("--%>") {
            Some(j) => &rest[i + j + 4..],
            None => "",
        };
    }
    clean.push_str(rest);
    let mut out: Vec<Bucket> = Vec::new();
    let lower = clean.to_ascii_lowercase();
    let mut pos = 0;
    while let Some(i) = lower[pos..].find("<ajaxtoolkit:") {
        let start = pos + i + "<ajaxtoolkit:".len();
        let Some(end) = tag_end(&clean, start) else { break };
        let tag = &clean[start..end];
        let name_len = tag.find(|c: char| c.is_whitespace() || c == '/').unwrap_or(tag.len());
        let attrs = attributes(&tag[name_len..]);
        match tag[..name_len].to_ascii_lowercase().as_str() {
            "combinablescripts" => {
                if let Some(a) = attrs.get("alias") {
                    out.push(Bucket { alias: a.clone(), entries: Vec::new() });
                }
            }
            "scriptentry" => {
                if let (Some(b), Some(asm), Some(name)) = (out.last_mut(), attrs.get("assembly"), attrs.get("name")) {
                    b.entries.push(Entry {
                        assembly: asm.split(',').next().unwrap_or("").trim().to_owned(),
                        name: name.clone(),
                        skip_script_resources: attrs.get("skipscriptresources").is_some_and(|v| v.eq_ignore_ascii_case("true")),
                    });
                }
            }
            _ => {}
        }
        pos = end;
    }
    out
}

/// End of the tag starting at `from` (the `>` outside quotes).
fn tag_end(s: &str, from: usize) -> Option<usize> {
    let mut quote = None;
    for (i, c) in s[from..].char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '>') => return Some(from + i),
            _ => {}
        }
    }
    None
}

/// `name="value"` pairs, names lower-cased.
fn attributes(s: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && !(b[i].is_ascii_alphanumeric() || b[i] == b'_') {
            i += 1;
        }
        let ks = i;
        while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b':' || b[i] == b'-') {
            i += 1;
        }
        let key = s[ks..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                let vs = i + 1;
                i = vs;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                out.insert(key, s[vs..i.min(b.len())].to_owned());
                i += 1;
            }
        } else if i == ks {
            i += 1;
        }
    }
    out
}

/// `ToolkitScriptManager.QuoteString`.
pub fn quote_string(value: &str, out: &mut String) {
    use std::fmt::Write as _;
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            '"' => out.push_str("\\\""),
            '\'' | '<' | '>' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
}

/// `WriteScriptsResources` plus the closing line of `OutputCombineScriptResourcesFile`. `None` when a resource it needs is missing
/// (the original throws, and the handler turns that into a bad request).
pub fn script_text(res: &Resources, bucket: &Bucket, culture: &str) -> Option<String> {
    let mut o = String::from("//START \r\n");
    for e in &bucket.entries {
        if e.skip_script_resources {
            continue;
        }
        let attrs = res.script_resources(&e.assembly)?;
        for a in attrs.iter().filter(|a| a.script_name == e.name) {
            o.push_str(&a.type_name);
            o.push_str("={\r\n");
            let base = a.resource_name.strip_suffix(".resources").or_else(|| {
                let n = a.resource_name.len();
                (n >= 10 && a.resource_name.is_char_boundary(n - 10) && a.resource_name[n - 10..].eq_ignore_ascii_case(".resources")).then(|| &a.resource_name[..n - 10])
            });
            let base = base.unwrap_or(&a.resource_name);
            let sets = res.chain(culture, &e.assembly, base);
            // `GetResourceSet(InvariantCulture, true, true)` fails when the main assembly has no such resource.
            let invariant = res.set(&e.assembly, base, None)?;
            let mut first = true;
            for (key, _) in &invariant.entries {
                if !first {
                    o.push(',');
                }
                first = false;
                o.push('"');
                quote_string(key, &mut o);
                o.push_str("\":\"");
                if let Some(v) = sets.iter().find_map(|s| s.get(key)) {
                    quote_string(v, &mut o);
                }
                o.push('"');
            }
            o.push_str("};\r\n");
        }
    }
    o.push_str("//END \r\n");
    o.push_str("if(typeof(Sys)!=='undefined')Sys.Application.notifyScriptLoaded();\r\n");
    Some(o)
}

/// `ResourceAssemblyNames` of `CommonMaster.Master`'s `ToolkitScriptManager` (the master page of every control panel page).
fn resource_assembly_names(client_dir: &Path) -> Vec<String> {
    const DEFAULT: &str = "Microsoft.Exchange.Management.ControlPanel,Microsoft.Exchange.Management.ControlPanel.Basics";
    let text = std::fs::read(client_dir.join("CommonMaster.Master")).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let lower = text.to_ascii_lowercase();
    let value = lower.find("resourceassemblynames=\"").and_then(|i| {
        let from = i + "resourceassemblynames=\"".len();
        text[from..].find('"').map(|j| text[from..from + j].to_owned())
    });
    value.as_deref().unwrap_or(DEFAULT).split(',').map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()).collect()
}

/// That is how `BaseForm.FVAResource` and `SlabControl.FVAResource`
/// (`ToolkitScriptManager.CombineScript`) name a bucket: the localized strings of one form (`js.axd?resources=EditMailbox`).
fn add_assembly_buckets(buckets: &mut Vec<Bucket>, client_dir: &Path) {
    let res = Resources::for_dir(client_dir);
    let mut seen: std::collections::HashSet<String> = buckets.iter().map(|b| b.alias.to_lowercase()).collect();
    for assembly in resource_assembly_names(client_dir) {
        let Some(attrs) = res.script_resources(&assembly) else { continue };
        for a in attrs.iter() {
            if seen.insert(a.type_name.to_lowercase()) {
                buckets.push(Bucket { alias: a.type_name.clone(), entries: vec![Entry { assembly: assembly.clone(), name: format!("{}.js", a.type_name), skip_script_resources: false }] });
            }
        }
    }
}

fn buckets_for(client_dir: &Path) -> Arc<Vec<Bucket>> {
    static REG: OnceLock<Mutex<HashMap<PathBuf, Arc<Vec<Bucket>>>>> = OnceLock::new();
    let reg = REG.get_or_init(Default::default);
    if let Some(b) = reg.lock().unwrap_or_else(|e| e.into_inner()).get(client_dir) {
        return b.clone();
    }
    let skin = client_dir.join("App_Themes").join("Default").join("Fixed.skin");
    let text = std::fs::read(&skin).map(|b| String::from_utf8_lossy(&b).trim_start_matches('\u{feff}').to_owned()).unwrap_or_default();
    let mut buckets = parse_skin(&text);
    add_assembly_buckets(&mut buckets, client_dir);
    let buckets = Arc::new(buckets);
    if !buckets.is_empty() {
        reg.lock().unwrap_or_else(|e| e.into_inner()).insert(client_dir.to_path_buf(), buckets.clone());
    }
    buckets
}

fn http_date(t: DateTime<Utc>) -> String {
    t.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

/// Is this path the handler (`/ecp/<build>/scripts/js.axd`, from the folder's `web.config`)?
pub fn is_handler_path(lpath: &str) -> bool {
    let Some(rest) = lpath.strip_prefix("/ecp/") else { return false };
    let mut it = rest.split('/');
    matches!((it.next(), it.next(), it.next(), it.next()), (Some(v), Some("scripts"), Some("js.axd"), None) if v == "current" || v == errorpage::BUILD || v == "15.2.2562.17")
}

/// Browser capabilities: `IsBrowser("IE") && MajorVersion <= 6` gets no compression.
fn is_old_ie(user_agent: &str) -> bool {
    if user_agent.contains("Opera") {
        return false;
    }
    user_agent.find("MSIE ").is_some_and(|i| {
        let digits: String = user_agent[i + 5..].chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().is_ok_and(|v| v <= 6)
    })
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Coding {
    None,
    Gzip,
    Deflate,
}

/// `Accept-Encoding`: `gzip` before `deflate` (the lab's answers: `gzip, deflate` and `deflate, gzip` are both gzip).
fn coding(accept: &str, user_agent: &str) -> Coding {
    if is_old_ie(user_agent) {
        return Coding::None;
    }
    let toks: Vec<String> = accept.split(',').map(|t| t.trim().to_ascii_lowercase()).collect();
    if toks.iter().any(|t| t == "gzip") {
        Coding::Gzip
    } else if toks.iter().any(|t| t == "deflate") {
        Coding::Deflate
    } else {
        Coding::None
    }
}

fn first_query(query: &str, name: &str) -> Option<String> {
    form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.into_owned())
}

/// `HttpUtility.UrlDecode` of the already decoded query value.
fn url_decode(v: &str) -> String {
    percent_encoding::percent_decode_str(&v.replace('+', " ")).decode_utf8_lossy().into_owned()
}

fn bad_request() -> Response {
    // `BadRequestException` -> `ErrorHandlingModule` -> error.aspx?cause=badrequest (lab: 400, X-ECP-ERROR, X-Frame-Options).
    with_back_end_headers(errorpage::page(Some("badrequest"), true, Some("Microsoft.Exchange.Management.ControlPanel.BadRequestException")), true)
}

/// Handles a GET of `js.axd`.
pub async fn handle(c: &Ctx<'_>, client_dir: PathBuf) -> Response {
    let Some(resources) = first_query(c.query, "resources").filter(|r| !r.is_empty()) else {
        return bad_request();
    };
    let now = Utc::now();
    let dll = client_dir.join("bin").join(format!("{CONTROL_PANEL}.dll"));
    // `lastWriteTime` of the calling assembly, or now when it is in the future.
    let modified = std::fs::metadata(&dll).and_then(|m| m.modified()).map(DateTime::<Utc>::from).map(|t| t.min(now)).unwrap_or(now);
    let stamp_headers = |mut r: Response| {
        let h = r.headers_mut();
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
        if let Ok(v) = HeaderValue::from_str(&http_date(now + chrono::Duration::days(365))) {
            h.insert(header::EXPIRES, v);
        }
        if let Ok(v) = HeaderValue::from_str(&http_date(modified)) {
            h.insert(header::LAST_MODIFIED, v);
        }
        r
    };
    let enc = coding(
        c.headers.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()).unwrap_or(""),
        c.headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or(""),
    );
    // `c` that `GetCultureInfoByIetfLanguageTag` refuses is ignored (server culture, English).
    let culture = first_query(c.query, "c").filter(|t| crate::resources::culture_chain(t).is_some()).unwrap_or_else(|| "en-US".to_owned());
    let alias = url_decode(&resources).to_ascii_lowercase();
    let body = tokio::task::spawn_blocking(move || {
        let bucket = buckets_for(&client_dir).iter().find(|b| b.alias.to_ascii_lowercase() == alias).cloned()?;
        script_text(&Resources::for_dir(&client_dir), &bucket, &culture)
    })
    .await
    .ok()
    .flatten();
    let Some(text) = body else {
        return stamp_headers(bad_request());
    };
    let (bytes, encoding) = match enc {
        Coding::None => (text.into_bytes(), None),
        Coding::Gzip => {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            let _ = e.write_all(text.as_bytes());
            (e.finish().unwrap_or_default(), Some("gzip"))
        }
        Coding::Deflate => {
            let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            let _ = e.write_all(text.as_bytes());
            (e.finish().unwrap_or_default(), Some("deflate"))
        }
    };
    let mut r = Response::new(Body::from(bytes));
    *r.status_mut() = StatusCode::OK;
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/x-javascript"));
    if let Some(e) = encoding {
        r.headers_mut().insert(header::CONTENT_ENCODING, HeaderValue::from_static(e));
    }
    with_back_end_headers(stamp_headers(r), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skin_buckets() {
        let skin = r#"<%-- <ajaxToolkit:CombinableScripts Alias="hidden"> --%>
<ajaxToolkit:ToolkitScriptManager runat="server" SkinID="Default">
<ScriptsBuckets>
<ajaxToolkit:CombinableScripts Alias="Common" DependsOn="a,b">
 <Scripts>
  <ajaxToolkit:ScriptEntry Assembly="Foo.Bar, Version=15.0.0.0, Culture=neutral" Name="Foo.Client.Common.js" />
  <ajaxToolkit:ScriptEntry Assembly="Other" Name="x.js" SkipScriptResources="True" />
 </Scripts>
</ajaxToolkit:CombinableScripts>
</ScriptsBuckets></ajaxToolkit:ToolkitScriptManager>"#;
        let b = parse_skin(skin);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].alias, "Common");
        assert_eq!(b[0].entries.len(), 2);
        assert_eq!(b[0].entries[0], Entry { assembly: "Foo.Bar".into(), name: "Foo.Client.Common.js".into(), skip_script_resources: false });
        assert!(b[0].entries[1].skip_script_resources);
    }

    #[test]
    fn quoting_as_the_toolkit() {
        let mut s = String::new();
        quote_string("a'b<c>d\"e\\f\r\n\t\u{8}\u{c}\u{1}\u{e9}", &mut s);
        assert_eq!(s, "a\\u0027b\\u003cc\\u003ed\\\"e\\\\f\\r\\n\\t\\b\\f\\u0001\u{e9}");
    }

    #[test]
    fn handler_paths() {
        assert!(is_handler_path("/ecp/current/scripts/js.axd"));
        assert!(is_handler_path("/ecp/15.2.2562.57/scripts/js.axd"));
        assert!(!is_handler_path("/ecp/scripts/js.axd"));
        assert!(!is_handler_path("/ecp/current/themes/js.axd"));
        assert!(!is_handler_path("/ecp/other/scripts/js.axd"));
    }

    #[test]
    fn encodings() {
        assert_eq!(coding("gzip, deflate", ""), Coding::Gzip);
        assert_eq!(coding("deflate, gzip", ""), Coding::Gzip);
        assert_eq!(coding("deflate", ""), Coding::Deflate);
        assert_eq!(coding("br", ""), Coding::None);
        assert_eq!(coding("gzip", "Mozilla/4.0 (compatible; MSIE 6.0; Windows NT 5.1)"), Coding::None);
        assert_eq!(coding("gzip", "Mozilla/5.0 (compatible; MSIE 10.0; Windows NT 6.2)"), Coding::Gzip);
    }

    #[test]
    fn query_values() {
        assert_eq!(url_decode("Common%20"), "Common ");
        assert_eq!(first_query("RESOURCES=Common&v=1", "resources").as_deref(), Some("Common"));
    }
}
