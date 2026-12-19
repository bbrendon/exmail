//! Attachment downloads: `service.svc/s/GetFileAttachment` and `service.svc/s/GetAttachmentThumbnail`.
//!
//! The policy lists are
//! the ones the lab serves in `OwaUserConfiguration.AttachmentPolicy`. Recorded answers: `analysis/90-owa.md`.
//!
//! What matters for safety, as Exchange does it: the file is always sent as `Content-Disposition: attachment` (a text/html
//! attachment is never inline), `X-Content-Type-Options: nosniff` is on every answer, force-save types add
//! `X-Download-Options: noopen`, and the file name is written percent-encoded (every control character, quote, space and
//! MIME special, every non-ASCII byte), so no file name can end the header value or add a header.

use crate::{Req, ewsjson};
use axum::{
    body::Body,
    http::{HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_store::Account;
use serde_json::Value;
use std::{collections::HashMap, sync::OnceLock};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Level {
    Block,
    ForceSave,
    Allow,
    Unknown,
}

/// `AttachmentPolicy`: levels by file extension and MIME type, case insensitive; Allow before Block before ForceSave
/// (`LoadDictionary`), the first entry of a name wins.
pub struct Policy {
    files: HashMap<String, Level>,
    mimes: HashMap<String, Level>,
    unknown: Level,
    direct_private: bool,
    direct_public: bool,
}

fn level_map(v: &Value, lists: [(&str, Level); 3]) -> HashMap<String, Level> {
    let mut m = HashMap::new();
    for (key, level) in lists {
        for name in v[key].as_array().into_iter().flatten().filter_map(Value::as_str) {
            m.entry(name.to_ascii_lowercase()).or_insert(level);
        }
    }
    m
}

impl Policy {
    fn from_config(v: &Value) -> Policy {
        let files = level_map(v, [("AllowedFileTypes", Level::Allow), ("BlockedFileTypes", Level::Block), ("ForceSaveFileTypes", Level::ForceSave)]);
        let mimes = level_map(v, [("AllowedMimeTypes", Level::Allow), ("BlockedMimeTypes", Level::Block), ("ForceSaveMimeTypes", Level::ForceSave)]);
        let unknown = match v["ActionForUnknownFileAndMIMETypes"].as_str() {
            Some("Block") => Level::Block,
            Some("ForceSave") => Level::ForceSave,
            Some("Allow") => Level::Allow,
            // An unreadable policy blocks (fail closed).
            _ => Level::Block,
        };
        Policy {
            files,
            mimes,
            unknown,
            direct_private: v["DirectFileAccessOnPrivateComputersEnabled"].as_bool().unwrap_or(false),
            direct_public: v["DirectFileAccessOnPublicComputersEnabled"].as_bool().unwrap_or(false),
        }
    }

    /// The policy of the server (`ConfigurationContext.AttachmentPolicy`): the `AttachmentPolicy` of the recorded OWA configuration.
    pub fn server() -> &'static Policy {
        static P: OnceLock<Policy> = OnceLock::new();
        P.get_or_init(|| Policy::from_config(&crate::boot::template()["AttachmentPolicy"]))
    }

    /// `AttachmentPolicyChecker.GetPolicy`.
    pub fn level(&self, extension: &str, content_type: &str, public_logon: bool) -> Level {
        let direct = if public_logon { self.direct_public } else { self.direct_private };
        if !direct {
            return Level::Block;
        }
        let by_file = if extension.is_empty() { Level::Unknown } else { self.files.get(&extension.to_ascii_lowercase()).copied().unwrap_or(Level::Unknown) };
        let by_mime = if content_type.is_empty() { Level::Unknown } else { self.mimes.get(&content_type.to_ascii_lowercase()).copied().unwrap_or(Level::Unknown) };
        for l in [Level::Allow, Level::Block, Level::ForceSave] {
            if by_file == l || by_mime == l {
                return l;
            }
        }
        self.unknown
    }
}

/// `AttachmentUtilities.IsMIMEAttributeSpecialChar`.
fn special(c: u8, chrome: bool) -> bool {
    if chrome && (c == b'(' || c == b')') {
        return false;
    }
    c < 0x20 || c == 0x7f || matches!(c, b' ' | b'"' | b'%' | b'\'' | b'(' | b')' | b'*' | b',' | b'/' | b':' | b';' | b'<' | b'=' | b'>' | b'?' | b'@' | b'[' | b'\\' | b']')
}

/// `AttachmentUtilities.ToHexString`: the UTF-8 bytes of the name, specials and every non-ASCII byte as `%xx` (two digits).
pub fn hex_name(name: &str, chrome: bool) -> String {
    let mut o = String::with_capacity(name.len());
    for &b in name.as_bytes() {
        if b < 0x80 && !special(b, chrome) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02x}"));
        }
    }
    o
}

#[derive(PartialEq)]
enum Browser {
    Chrome,
    Firefox(u32),
    Safari(u32),
    Other,
}

fn browser(ua: &str) -> Browser {
    let ver = |marker: &str| ua.split(marker).nth(1).and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next()).and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
    if ua.contains("Chrome/") || ua.contains("CriOS/") {
        Browser::Chrome
    } else if ua.contains("Firefox/") {
        Browser::Firefox(ver("Firefox/"))
    } else if ua.contains("Safari/") {
        Browser::Safari(ver("Version/"))
    } else {
        Browser::Other
    }
}

/// `AttachmentHandler.WriteContentDispositionResponseHeader`: always `attachment` here (`inline` is only for a document
/// preview, which exmail has none of).
pub fn content_disposition(name: &str, ua: &str) -> String {
    let b = browser(ua);
    let hex = hex_name(name, b == Browser::Chrome);
    match b {
        Browser::Firefox(v) if v >= 8 => format!("attachment; filename*=UTF-8''{hex}"),
        Browser::Safari(v) if v >= 7 => format!("attachment; filename*=UTF-8''{hex}"),
        _ => format!("attachment; filename=\"{hex}\""),
    }
}

/// `Path.GetExtension`: `.ext` of the file name, empty when there is none.
fn extension_of(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match base.rfind('.') {
        Some(i) if i + 1 < base.len() => base[i..].to_owned(),
        _ => String::new(),
    }
}

/// `AttachmentUtilities.ProcessContentType`.
fn process_content_type(ct: &str) -> String {
    if ct.eq_ignore_ascii_case("audio/mp3") {
        "audio/mpeg".into()
    } else if ct.eq_ignore_ascii_case("image/jpg") {
        "image/jpeg".into()
    } else {
        ct.to_owned()
    }
}

pub(crate) struct Fetched {
    pub(crate) name: String,
    pub(crate) content_type: String,
    pub(crate) inline: bool,
    pub(crate) data: Vec<u8>,
}

/// `IsBlocked(..., policy) && !(IsInline || isImagePreview)` of `AttachmentHandler.GetAttachmentStream`: the file is not sent.
pub(crate) fn is_blocked(f: &Fetched, public: bool) -> bool {
    let level = Policy::server().level(&extension_of(&f.name), &process_content_type(&f.content_type), public);
    level == Level::Block && !f.inline
}

fn dom_child<'a>(d: &'a ewsjson::Dom, name: &str) -> Option<&'a ewsjson::Dom> {
    d.children.iter().find(|c| c.name == name)
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn empty_json() -> Response {
    // A blocked file or no thumbnail: a successful, empty answer of the JSON service (as recorded).
    let mut resp = Response::new(Body::empty());
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp
}

fn not_found() -> Response {
    let mut resp = StatusCode::NOT_FOUND.into_response();
    resp.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp
}

/// The attachment an EWS attachment id names (`AttachmentRetriever`), through the EWS `GetAttachment`.
pub(crate) async fn fetch(r: &Req, acct: &Account, id: &str) -> Result<Fetched, Response> {
    let xml = format!(
        "<m:GetAttachment xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\" xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\"><m:AttachmentShape/><m:AttachmentIds><t:AttachmentId Id=\"{}\"/></m:AttachmentIds></m:GetAttachment>",
        esc(id)
    );
    let out = ex_ews::run_operation(r.state.clone(), acct.clone(), "Exchange2013", xml.as_bytes()).await.map_err(|_| crate::service::fault("ErrorInvalidRequest", "OwaInvalidRequestException", "Invalid ID"))?;
    let dom = ewsjson::parse_xml(&out).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    let msg = dom_child(&dom, "ResponseMessages").and_then(|m| m.children.first()).ok_or_else(|| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    let code = dom_child(msg, "ResponseCode").map(|c| c.text.as_str()).unwrap_or("");
    match code {
        "NoError" => {}
        // `ObjectNotFoundException`, `ErrorCannotOpenFileAttachmentException`: 404 (nothing of the mailbox is told).
        "ErrorItemNotFound" | "ErrorAccessDenied" | "ErrorItemCorrupt" | "ErrorMailboxStoreUnavailable" => return Err(not_found()),
        // `ErrorInvalidStoreIdException`, `InvalidIdMalformedException`: `OwaInvalidRequestException`.
        _ => return Err(crate::service::fault("ErrorInvalidRequest", "OwaInvalidRequestException", "Invalid ID")),
    }
    let file = dom_child(msg, "Attachments").and_then(|a| dom_child(a, "FileAttachment")).ok_or_else(not_found)?;
    let text = |n: &str| dom_child(file, n).map(|c| c.text.clone()).unwrap_or_default();
    let data = B64.decode(text("Content").split_whitespace().collect::<String>()).map_err(|_| not_found())?;
    Ok(Fetched { name: text("Name"), content_type: text("ContentType"), inline: text("IsInline") == "true", data })
}

fn set(resp: &mut Response, name: &'static str, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        resp.headers_mut().insert(HeaderName::from_static(name), v);
    }
}

/// `AttachmentHandler.WriteResponseHeaders` and the body.
fn answer(r: &Req, content_type: &str, level: Level, inline: bool, image_preview: bool, file_name: &str, body: Vec<u8>) -> Response {
    let mut inline = inline;
    if content_type.eq_ignore_ascii_case("text/html") {
        inline = false;
    }
    let mut resp = Response::new(Body::from(body));
    let h = resp.headers_mut();
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if let Ok(v) = HeaderValue::from_str(&format!("{content_type}; authoritative=true;")) {
        h.insert(header::CONTENT_TYPE, v);
    }
    if level == Level::ForceSave {
        set(&mut resp, "x-download-options", "noopen");
    }
    let ua = r.header("user-agent").unwrap_or("");
    set(&mut resp, "content-disposition", &content_disposition(file_name, ua));
    if inline || image_preview {
        // `SetCacheHeaders` for a mailbox that is not a consumer one: `SetNoCacheNoStore`.
        let h = resp.headers_mut();
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store"));
        h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
        h.insert(header::EXPIRES, HeaderValue::from_static("-1"));
    } else {
        let yesterday = chrono::Utc::now() - chrono::Duration::days(1);
        let h = resp.headers_mut();
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
        if let Ok(v) = HeaderValue::from_str(&yesterday.format("%a, %-d %b %Y %H:%M:%S +0000").to_string()) {
            h.insert(header::EXPIRES, v);
        }
    }
    resp
}

/// `NeedToSendPartialContent`: one `bytes=a-b` range inside the file; anything else is ignored.
fn byte_range(header: &str, len: usize) -> Option<(usize, usize)> {
    let spec = header.replace("bytes=", "");
    if spec.contains(',') {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    if b.contains('-') || len == 0 {
        return None;
    }
    let last = len as i64 - 1;
    let end: i64 = if b.is_empty() { last } else { b.trim().parse().ok()? };
    let start: i64 = if a.is_empty() { last - end } else { a.trim().parse().ok()? };
    let end = if a.is_empty() { last } else { end };
    (start >= 0 && end <= last && end >= start).then_some((start as usize, end as usize))
}

/// `GET /owa/service.svc/s/GetFileAttachment?id=..&isImagePreview=..&asDataUri=..&X-OWA-CANARY=..`
pub async fn get_file_attachment(r: &Req, acct: &Account) -> Response {
    // `OwaRequestHandler.IsGetRequestWithCanary`: the canary is a query parameter of this GET.
    let cookie = r.cookie("X-OWA-CANARY");
    let ok = cookie.as_deref().is_some_and(|c| crate::session::canary_valid(&r.key(), acct.id, c) && r.query("X-OWA-CANARY").as_deref() == Some(c));
    if !ok {
        return StatusCode::from_u16(449).unwrap_or(StatusCode::BAD_REQUEST).into_response();
    }
    let flag = |n: &str| r.query(n).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let (image_preview, as_data_uri, download) = (flag("isImagePreview"), flag("asDataUri"), flag("isDownload"));
    let Some(id) = r.query("id").filter(|i| !i.is_empty()) else {
        return crate::service::fault("ErrorInvalidRequest", "OwaInvalidRequestException", "id cannot be null");
    };
    let f = match fetch(r, acct, &id.replace(' ', "+")).await {
        Ok(f) => f,
        Err(resp) => return resp,
    };
    let public = crate::boot::is_public_logon(r);
    serve(r, &f, public, image_preview, as_data_uri, download)
}

fn serve(r: &Req, f: &Fetched, public: bool, image_preview: bool, as_data_uri: bool, download: bool) -> Response {
    let ext = extension_of(&f.name);
    let content_type = process_content_type(&f.content_type);
    let level = Policy::server().level(&ext, &content_type, public);
    // `IsBlocked && !(IsInline || isImagePreview)`: a blocked file is not sent (an empty answer).
    if level == Level::Block && !(f.inline || image_preview) {
        return empty_json();
    }
    let ct = if content_type.is_empty() { "application/octet-stream".to_owned() } else { content_type };
    let mut data = f.data.clone();
    // `NeedToFilterHtml`: an HTML attachment that is not force-saved goes through the HTML filter.
    let is_html = ct.to_ascii_lowercase().contains("text/html") || ct.to_ascii_lowercase().contains("application/xhtml+xml") || matches!(ext.to_ascii_lowercase().as_str(), ".htm" | ".html" | ".xhtml" | ".xht" | ".shtml" | ".shtm" | ".stm");
    if is_html && level != Level::ForceSave {
        let (clean, _) = crate::htmlfilter::filter(&String::from_utf8_lossy(&data), true);
        data = clean.into_bytes();
    }
    let inline = f.inline && !download;
    let mut range = None;
    if !is_html
        && let Some((s, e)) = r.header("range").and_then(|h| byte_range(h, data.len()))
        && e - s + 1 < data.len()
    {
        range = Some((s, e, data.len()));
        data = data[s..=e].to_vec();
    }
    if as_data_uri {
        data = format!("data:{ct};base64,{}", B64.encode(&data)).into_bytes();
    }
    let mut resp = answer(r, &ct, level, inline, image_preview, &f.name, data);
    if let Some((s, e, len)) = range {
        *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
        set(&mut resp, "content-range", &format!("bytes {s}-{e}/{len}"));
    }
    resp
}

/// `GET /owa/service.svc/s/GetAttachmentThumbnail?id=..&thumbnailType=Small|Large|LargeOrOriginalFile`
///
/// exmail makes no scaled copies: an image is its own thumbnail, any other file has none (an empty answer; for
/// `LargeOrOriginalFile` the file itself, as `GetAttachmentThumbnail` falls back to the image preview).
pub async fn get_attachment_thumbnail(r: &Req, acct: &Account) -> Response {
    let Some(id) = r.query("id").filter(|i| !i.is_empty()) else {
        return crate::service::fault("ErrorInvalidRequest", "OwaInvalidRequestException", "id cannot be null");
    };
    let f = match fetch(r, acct, &id.replace(' ', "+")).await {
        Ok(f) => f,
        Err(resp) => return resp,
    };
    let kind = r.query("thumbnailType").unwrap_or_else(|| "Small".into());
    let public = crate::boot::is_public_logon(r);
    let ext = extension_of(&f.name);
    let ct = process_content_type(&f.content_type);
    let level = Policy::server().level(&ext, &ct, public);
    let is_image = ct.to_ascii_lowercase().starts_with("image/") && !ct.to_ascii_lowercase().contains("svg");
    if level != Level::Block && is_image {
        let stem = f.name.rsplit_once('.').map_or(f.name.as_str(), |s| s.0);
        let name = format!("thumbnail_{stem}.jpg");
        return answer(r, &ct, level, false, true, &name, f.data.clone());
    }
    if kind.eq_ignore_ascii_case("LargeOrOriginalFile") {
        return serve(r, &f, public, true, false, false);
    }
    empty_json()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_cannot_leave_the_header_value() {
        for name in ["a\r\nSet-Cookie: x=1", "q\"; filename=\"evil.exe", "tab\there", "nul\0", "\u{202e}fdp.exe", "a%2e", "x'y"] {
            for chrome in [true, false] {
                let h = hex_name(name, chrome);
                assert!(h.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\' | b';' | b' ' | b'\'')), "{name:?} -> {h}");
            }
            let d = content_disposition(name, "Mozilla/5.0 Chrome/120 Safari/537");
            assert!(d.starts_with("attachment; filename=\"") && d.ends_with('"') && !d.contains(['\r', '\n']), "{d}");
        }
        assert_eq!(hex_name("we\"ird; na\u{ef}ve \u{fc}.txt", true), "we%22ird%3b%20na%c3%afve%20%c3%bc.txt");
        assert_eq!(hex_name("a(1).txt", true), "a(1).txt");
        assert_eq!(hex_name("a(1).txt", false), "a%281%29.txt");
    }

    #[test]
    fn disposition_follows_the_browser() {
        assert_eq!(content_disposition("a.txt", "Mozilla/5.0 (X11; Linux x86_64; rv:121.0) Gecko/20100101 Firefox/121.0"), "attachment; filename*=UTF-8''a.txt");
        assert_eq!(content_disposition("a.txt", "Mozilla/5.0 (Macintosh) AppleWebKit/605 Version/17.1 Safari/605"), "attachment; filename*=UTF-8''a.txt");
        assert_eq!(content_disposition("a.txt", "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/120 Safari/537.36"), "attachment; filename=\"a.txt\"");
        assert_eq!(content_disposition("a.txt", ""), "attachment; filename=\"a.txt\"");
    }

    #[test]
    fn policy_levels_follow_the_recorded_lists() {
        let p = Policy::server();
        assert_eq!(p.level(".png", "image/png", false), Level::Allow);
        assert_eq!(p.level(".exe", "application/octet-stream", false), Level::Block);
        assert_eq!(p.level(".html", "text/html", false), Level::ForceSave);
        assert_eq!(p.level(".svg", "image/svg+xml", false), Level::ForceSave);
        assert_eq!(p.level("", "application/octet-stream", false), Level::ForceSave);
        assert_eq!(p.level(".txt", "text/plain", false), Level::Allow);
        // Allow wins over Block, then Block over ForceSave: an `.exe` that claims `image/png`.
        assert_eq!(p.level(".exe", "image/png", false), Level::Allow);
        assert_eq!(p.level(".xyz", "text/plain", false), Level::Allow, "unknown types are allowed by the recorded policy");
    }

    #[test]
    fn ranges_follow_the_handler() {
        assert_eq!(byte_range("bytes=0-3", 10), Some((0, 3)));
        assert_eq!(byte_range("bytes=4-", 10), Some((4, 9)));
        assert_eq!(byte_range("bytes=-3", 10), Some((6, 9)));
        assert_eq!(byte_range("bytes=0-3,5-6", 10), None);
        assert_eq!(byte_range("bytes=5-2", 10), None);
        assert_eq!(byte_range("bytes=0-10", 10), None);
        assert_eq!(byte_range("junk", 10), None);
    }

    #[test]
    fn extensions() {
        assert_eq!(extension_of("a.tar.GZ"), ".GZ");
        assert_eq!(extension_of("noext"), "");
        assert_eq!(extension_of("dir.d/file"), "");
        assert_eq!(extension_of("trailing."), "");
    }
}
