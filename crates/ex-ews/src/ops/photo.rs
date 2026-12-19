//! `GetUserPhoto`: the mailbox photo of a user, as the REST-style `GET /EWS/Exchange.asmx/s/GetUserPhoto?email=..&size=..`
//! and as the SOAP operation.
//!
//! The
//! reader serves the requested size, else the next smaller ones (`NextSmallerSize`), and a photo that is not there at
//! all is a 404. The ETag is the photo thumbprint (`PhotoThumbprinter.FormatAsETag`: the first four bytes of the MD5 of
//! the uploaded photo as an int, `"X8"`); an exact `If-None-Match` is a 304 (`ServePhotoNotModified`). `Expires` is
//! three days ahead for 200/304 and one day for the rest (`UserAgentPhotoExpiresHeader`). Lab (analysis/live/ews-diff.txt):
//! every authenticated user can read any mailbox's photo; `FallbackToClearImage` still answers 404.
//!
//! The photo store is `ex_store::photo` (the same `IPM.UserPhoto` message that OWA's `UploadPhoto` and `Set-UserPhoto` write, the
//! thumbprint `UserPhotoCacheId` as ETag, the directory's `thumbnailPhoto` as the fallback). A migrated mailbox without the cache id
//! gets the thumbprint computed from the largest stored size.

use crate::{
    error::{EwsError, R},
    xml::{Node, Out},
};
use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use chrono::{Duration, Utc};
use ex_store::Store;
use ex_store::photo::{PhotoSize, Served, format_etag};

/// The size a request without one gets: the first value of the service's `UserPhotoSize` enumeration.
const SOAP_DEFAULT_SIZE: PhotoSize = PhotoSize::Hr48;

/// What the mailbox holds for a request.
pub enum Photo {
    NotFound,
    NotModified(String),
    Found { etag: String, data: Vec<u8> },
}

/// A requested size: one of the nine mailbox sizes, or a size the service knows but the mailbox reader has no property for
/// (`HR1024xN`, `HR1920xN`: `GetPropertyDefinitionForSize` throws, which is a 500).
#[derive(Clone, Copy)]
pub enum Size {
    Stored(PhotoSize),
    Unsupported,
}

/// The `UserPhotoSize` of a name; `exact` is the SOAP enumeration (case sensitive), the REST query is case-insensitive.
pub fn parse_size(s: &str, exact: bool) -> Option<Size> {
    let same = |a: &str| if exact { a == s } else { a.eq_ignore_ascii_case(s) };
    if let Some(z) = PhotoSize::parse(s, exact) {
        return Some(Size::Stored(z));
    }
    (same("HR1024xN") || same("HR1920xN")).then_some(Size::Unsupported)
}

/// `SmtpAddress.IsValidSmtpAddress`, as far as a request can tell: one `@` with a local part and a domain, no spaces.
fn valid_address(s: &str) -> bool {
    let mut parts = s.split('@');
    matches!((parts.next(), parts.next(), parts.next()), (Some(l), Some(d), None) if !l.is_empty() && d.contains('.') && !d.starts_with('.') && !d.ends_with('.') && !s.chars().any(|c| c.is_whitespace() || c.is_control()))
}

/// The photo of `email` for `size` and `if_none_match`.
// The local-server retrieval pipeline: `MailboxPhotoHandler` (thumbprint, `ThumbprintMatchesETag` = 304, else
// `MailboxPhotoReader.Read`), `ADPhotoHandler` (the directory's `thumbnailPhoto`, no ETag). A deleted photo (thumbprint 0) is a 404;
// a missing target is `TargetNotFoundPhotoHandler`. The store holds the photo (`ex_store::photo`).
pub async fn find(store: &Store, email: &str, size: PhotoSize, preview: bool, if_none_match: Option<&str>) -> Photo {
    let Ok(Some(account)) = store.account_by_address(email.trim()).await else { return Photo::NotFound };
    match store.photo_retrieve(account.id, size, preview, if_none_match).await {
        Ok(Served::Found { thumbprint, data }) => Photo::Found { etag: format_etag(thumbprint), data },
        Ok(Served::NotModified(t)) => Photo::NotModified(format_etag(t)),
        Ok(Served::Directory(data)) => Photo::Found { etag: String::new(), data },
        Ok(Served::NotFound | Served::Deleted) | Err(_) => Photo::NotFound,
    }
}

/// `UserAgentPhotoExpiresHeader.ComputeExpiresHeader`: three days for a photo (200, 304), one day for the rest.
fn expires(found: bool) -> String {
    let ttl = if found { Duration::days(3) } else { Duration::days(1) };
    (Utc::now() + ttl).format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

fn with_headers(mut r: Response, status: StatusCode, content_type: &str, etag: Option<&str>, exp: &str) -> Response {
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
    if let Ok(v) = HeaderValue::from_str(content_type) {
        h.insert(header::CONTENT_TYPE, v);
    }
    if let Some(v) = etag.and_then(|e| HeaderValue::from_str(e).ok()) {
        h.insert(header::ETAG, v);
    }
    if let Ok(v) = HeaderValue::from_str(exp) {
        h.insert(header::EXPIRES, v);
    }
    r
}

/// The value of a query parameter (case-insensitive name, percent-decoded).
fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (percent_decode(k).eq_ignore_ascii_case(name)).then(|| percent_decode(v))
    })
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() => {
                out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap_or(b'%'));
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The REST-style `GET`. Lab: an unknown or missing `size` is the WCF "Request Error" page (400), a size the service
/// cannot map to a property or a number is an empty 500, a missing or malformed `email` is a 500 fault.
pub async fn rest(store: &Store, query: &str, if_none_match: Option<&str>) -> Response {
    let html = |status: StatusCode| {
        let mut r = Response::new(Body::from(include_bytes!("../request_error.html").as_slice()));
        *r.status_mut() = status;
        r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
        r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
        r
    };
    let Some(size_text) = query_param(query, "size").filter(|s| !s.is_empty()) else { return html(StatusCode::BAD_REQUEST) };
    let size = match parse_size(&size_text, false) {
        Some(Size::Stored(i)) => i,
        Some(Size::Unsupported) => return empty_500(),
        None if size_text.bytes().all(|c| c.is_ascii_digit()) => return empty_500(),
        None => return html(StatusCode::BAD_REQUEST),
    };
    let email = query_param(query, "email").unwrap_or_default();
    if !valid_address(&email) {
        let body = r#"<Fault xmlns="http://schemas.microsoft.com/ws/2005/05/envelope/none"><Code><Value>Sender</Value><Subcode><Value xmlns:a="http://schemas.microsoft.com/exchange/services/2006/types">a:ErrorInvalidSmtpAddress</Value></Subcode></Code><Reason><Text xml:lang="en-US">The SMTP address format is invalid.</Text></Reason><Detail><e:ResponseCode xmlns:e="http://schemas.microsoft.com/exchange/services/2006/errors">ErrorInvalidSmtpAddress</e:ResponseCode><e:Message xmlns:e="http://schemas.microsoft.com/exchange/services/2006/errors">The SMTP address format is invalid.</e:Message></Detail></Fault>"#;
        let mut r = Response::new(Body::from(body));
        *r.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
        r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
        r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/xml; charset=utf-8"));
        return r;
    }
    let preview = query_param(query, "isPreview").is_some();
    match find(store, &email, size, preview, if_none_match).await {
        Photo::Found { etag, data } => with_headers(Response::new(Body::from(data)), StatusCode::OK, "image/jpeg", Some(etag.as_str()).filter(|e| !e.is_empty()), &expires(true)),
        Photo::NotModified(etag) => with_headers(Response::new(Body::empty()), StatusCode::NOT_MODIFIED, "application/octet-stream", Some(&etag), &expires(true)),
        Photo::NotFound => with_headers(Response::new(Body::empty()), StatusCode::NOT_FOUND, "application/octet-stream", None, &expires(false)),
    }
}

/// An unhandled exception of the REST endpoint: an empty 500 (no `Expires`).
fn empty_500() -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    r
}

/// The SOAP operation. Returns the HTTP status, the headers and the body element.
/// Lab: the answer is the bare `GetUserPhotoResponse` (no `ResponseMessages`); a missing photo is HTTP 404 with a success
/// body, an `If-None-Match` that matches HTTP 200 with `HasChanged` false.
pub async fn soap(store: &Store, op: &Node, if_none_match: Option<&str>) -> R<(StatusCode, Vec<(header::HeaderName, String)>, String)> {
    let email = op.m("Email").map(|n| n.trimmed().to_owned()).unwrap_or_default();
    if !valid_address(&email) {
        return Err(EwsError::msg("ErrorInvalidSmtpAddress", "The SMTP address format is invalid."));
    }
    let size = match op.m("SizeRequested").map(|n| n.trimmed()) {
        None => SOAP_DEFAULT_SIZE,
        Some(s) => match parse_size(s, true) {
            Some(Size::Stored(i)) => i,
            Some(Size::Unsupported) => return Err(EwsError::new("ErrorInternalServerError")),
            None => return Err(EwsError::new("ErrorInvalidRequest")),
        },
    };
    match op.m("TypeRequested").map(|n| n.trimmed()) {
        None | Some("UserPhoto") => {}
        Some("ProfileHeaderPhoto") => return Err(EwsError::new("ErrorInternalServerError")),
        Some(_) => return Err(EwsError::new("ErrorInvalidRequest")),
    }
    let preview = op.m("IsPreview").is_some_and(|n| n.trimmed().eq_ignore_ascii_case("true"));
    let mut o = Out::new();
    o.start("GetUserPhotoResponse", &[("ResponseClass", "Success"), ("xmlns", crate::xml::NS_M)]);
    o.el("ResponseCode", "NoError");
    let mut headers = Vec::new();
    let status = match find(store, &email, size, preview, if_none_match).await {
        Photo::Found { etag, data } => {
            o.el("HasChanged", "true");
            o.el("PictureData", &B64.encode(data));
            o.el("ContentType", "image/jpeg");
            if !etag.is_empty() {
                headers.push((header::ETAG, etag));
            }
            headers.push((header::EXPIRES, expires(true)));
            StatusCode::OK
        }
        Photo::NotModified(etag) => {
            o.el("HasChanged", "false");
            o.raw("<PictureData/>");
            headers.push((header::ETAG, etag));
            headers.push((header::EXPIRES, expires(true)));
            StatusCode::OK
        }
        Photo::NotFound => {
            o.el("HasChanged", "true");
            o.raw("<PictureData/>");
            headers.push((header::EXPIRES, expires(false)));
            StatusCode::NOT_FOUND
        }
    };
    o.end("GetUserPhotoResponse");
    Ok((status, headers, o.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_parse_like_the_service_enumeration() {
        assert!(matches!(parse_size("HR96x96", true), Some(Size::Stored(PhotoSize::Hr96))));
        assert!(parse_size("hr96x96", true).is_none());
        assert!(matches!(parse_size("hr96x96", false), Some(Size::Stored(PhotoSize::Hr96))));
        assert!(matches!(parse_size("HR1024xN", true), Some(Size::Unsupported)));
        assert!(parse_size("HR200x200", false).is_none());
    }

    #[test]
    fn percent_decoding_and_addresses() {
        assert_eq!(query_param("EMAIL=a%40b.test&size=x", "email").as_deref(), Some("a@b.test"));
        assert!(valid_address("a@b.test") && !valid_address("a@b") && !valid_address("") && !valid_address("a b@c.test") && !valid_address("a@@b.test"));
    }

    /// A photo that went through the upload flow (preview, save, directory copy), then removed: the REST `GetUserPhoto` answers
    /// like the photo handlers (ETag, 304, the size and the next smaller, the directory photo, deleted is 404).
    #[tokio::test]
    async fn an_uploaded_photo_is_served_with_its_thumbprint_and_a_removed_one_is_not_found() {
        use crate::tests::env;
        use axum::{body::Body, extract::Request};
        let e = env().await;
        let store = &e.state.store;
        let bob = store.account_by_address("bob@example.test").await.unwrap().unwrap();
        let mut png = Vec::new();
        let img = image::RgbImage::from_pixel(150, 100, image::Rgb([9, 99, 199]));
        image::write_buffer_with_format(&mut std::io::Cursor::new(&mut png), &img, 150, 100, image::ExtendedColorType::Rgb8, image::ImageFormat::Png).unwrap();
        let want = ex_store::photo::format_etag(ex_store::photo::thumbprint(&png));
        store.photo_upload_preview(bob.id, png).await.unwrap();
        store.photo_save(bob.id).await.unwrap();
        let get = |q: &'static str, inm: Option<String>| {
            let state = e.state.clone();
            async move {
                let mut b = Request::builder().method("GET").uri(format!("/EWS/Exchange.asmx/s/GetUserPhoto?{q}")).header("authorization", format!("Basic {}", B64.encode("alice@example.test:secret")));
                if let Some(v) = inm {
                    b = b.header("if-none-match", v);
                }
                let (parts, body) = crate::handle(state, b.body(Body::empty()).unwrap()).await.into_parts();
                (parts.status, parts.headers, axum::body::to_bytes(body, 1 << 20).await.unwrap().to_vec())
            }
        };
        // HR240x240 is bigger than the 150x100 picture: the next smaller size that exists (96) answers, with the photo's ETag.
        let (st, h, body) = get("email=bob@example.test&size=HR240x240", None).await;
        assert_eq!((st, h["etag"].to_str().unwrap(), &body[..2]), (StatusCode::OK, want.as_str(), &[0xFF, 0xD8][..]));
        let img = image::load_from_memory(&body).unwrap();
        assert_eq!((img.width(), img.height()), (96, 96));
        let (st, _, body) = get("email=bob@example.test&size=HR96x96", Some(want.clone())).await;
        assert_eq!((st, body.len()), (StatusCode::NOT_MODIFIED, 0));
        // The preview that was promoted is not there any more.
        assert_eq!(get("email=bob@example.test&size=HR96x96&isPreview=true", None).await.0, StatusCode::OK, "the directory photo is the fallback");
        // Removed: the thumbprint is 0 (deleted), the directory photo is gone as well.
        store.photo_clear(bob.id, false).await.unwrap();
        let (st, h, body) = get("email=bob@example.test&size=HR96x96", Some(want)).await;
        assert_eq!((st, body.len(), h.contains_key("etag")), (StatusCode::NOT_FOUND, 0, false));
    }
}
