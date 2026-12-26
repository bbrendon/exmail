//! The static files of the control panel (`/ecp/Current/...`, `/ecp/<build>/...`) from the operator's own copy.
//!
//! exmail ships none of them: `[ecp] client_dir` names a copy of `<Exchange install>/V15/ClientAccess/ecp`.
//! The ETag is IIS's: the last write time as a FILETIME in hex, `:0`.

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

/// Files bigger than this are not served (the largest of Microsoft's is about 1 MB).
const MAX_FILE: u64 = 32 << 20;

/// `staticContent` of `ecp/Web.config`: the MIME type of the files a browser may fetch.
fn content_type(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "js" => "application/x-javascript",
        "css" => "text/css",
        "png" => "image/png",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "jpg" | "jpeg" => "image/jpeg",
        // `.eot`, `.ttf`, `.woff` and `.svg` are mapped to octet-stream.
        "eot" | "ttf" | "woff" | "svg" => "application/octet-stream",
        _ => return None,
    })
}

/// Maps `rel` (below `/ecp/`) to a file below `base`; `None` for anything that could leave the directory. IIS matches
/// names case-insensitively; so does this, segment by segment, when the exact name does not exist.
pub fn resolve(base: &Path, rel: &str) -> Option<PathBuf> {
    let mut p = base.to_path_buf();
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        if seg == ".." || seg == "." || seg.contains(['\\', '\0', ':']) {
            return None;
        }
        let exact = p.join(seg);
        if exact.symlink_metadata().is_ok() {
            p = exact;
        } else {
            let found = std::fs::read_dir(&p).ok()?.filter_map(Result::ok).find(|e| e.file_name().to_str().is_some_and(|n| n.eq_ignore_ascii_case(seg)))?;
            p = found.path();
        }
    }
    let real = p.canonicalize().ok()?;
    real.starts_with(base.canonicalize().ok()?).then_some(real)
}

/// `%Y-...` HTTP date.
fn http_date(t: std::time::SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(t).format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

/// IIS: the last write time as a FILETIME, each of its 8 bytes (little endian) written as unpadded hex, then `:0` (the
/// configuration change number). Derived from the lab's files: `Fri, 23 May 2025 17:29:50` gives `"0fb59498ccdb1:0"`.
fn etag(t: std::time::SystemTime) -> String {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let ticks = (d.as_secs() + 11_644_473_600) * 10_000_000 + u64::from(d.subsec_nanos() / 100);
    let hex: String = ticks.to_le_bytes().iter().map(|b| format!("{b:x}")).collect();
    format!("\"{hex}:0\"")
}

/// One `bytes=` range of a `Range` header: `(first, last)` inside `len`, `Err` when unsatisfiable, `Ok(None)` when the
/// header is not a single byte range (IIS then ignores it).
fn parse_range(v: &str, len: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = v.trim().strip_prefix("bytes=") else { return Ok(None) };
    if spec.contains(',') {
        return Ok(None);
    }
    let Some((a, b)) = spec.split_once('-') else { return Ok(None) };
    let (first, last) = match (a.trim(), b.trim()) {
        ("", n) => {
            let n: u64 = n.parse().map_err(|_| ())?;
            if n == 0 {
                return Err(());
            }
            (len.saturating_sub(n), len.saturating_sub(1))
        }
        (a, "") => (a.parse().map_err(|_| ())?, len.saturating_sub(1)),
        (a, b) => (a.parse().map_err(|_| ())?, b.parse::<u64>().map_err(|_| ())?.min(len.saturating_sub(1))),
    };
    if len == 0 || first > last || first >= len {
        return Err(());
    }
    Ok(Some((first, last)))
}

/// `http_date` parsed back (only the IMF-fixdate IIS and browsers use).
fn parse_http_date(s: &str) -> Option<std::time::SystemTime> {
    let t = chrono::NaiveDateTime::parse_from_str(s.trim(), "%a, %d %b %Y %H:%M:%S GMT").ok()?;
    Some(UNIX_EPOCH + std::time::Duration::from_secs(u64::try_from(t.and_utc().timestamp()).ok()?))
}

/// Serves `rel` (the path below `/ecp/`, already decoded) or `None` when there is no such servable file.
pub async fn serve(dir: PathBuf, rel: String, method: &Method, headers: &HeaderMap) -> Option<Response> {
    let ext = rel.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    let ct = content_type(&ext)?;
    // GET only: a HEAD request is a 404 on the lab (`s-js-head`).
    if method != Method::GET {
        return None;
    }
    let (path, meta) = tokio::task::spawn_blocking(move || {
        let path = resolve(&dir, &rel)?;
        let meta = std::fs::metadata(&path).ok().filter(|m| m.is_file() && m.len() <= MAX_FILE)?;
        Some((path, meta))
    })
    .await
    .ok()
    .flatten()?;
    let modified = meta.modified().ok()?;
    let tag = etag(modified);
    let mut h = HeaderMap::new();
    let out = |status: StatusCode, h: HeaderMap, body: Vec<u8>| {
        let mut r = Response::new(Body::from(body));
        *r.status_mut() = status;
        *r.headers_mut() = h;
        r
    };
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=31536000"));
    let hv = |s: &str| HeaderValue::from_str(s).ok();
    // Conditional requests (`If-None-Match` wins over `If-Modified-Since`, RFC 7232).
    let inm = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok());
    let not_modified = match inm {
        Some(v) => v.split(',').any(|t| t.trim() == tag || t.trim() == "*"),
        None => headers
            .get(header::IF_MODIFIED_SINCE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_http_date)
            .is_some_and(|since| modified.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) <= since.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)),
    };
    if not_modified {
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        h.insert(header::ETAG, hv(&tag)?);
        return Some(out(StatusCode::NOT_MODIFIED, h, Vec::new()));
    }
    let data = tokio::task::spawn_blocking(move || std::fs::read(path)).await.ok()?.ok()?;
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
    h.insert(header::LAST_MODIFIED, hv(&http_date(modified))?);
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(header::ETAG, hv(&tag)?);
    let len = data.len() as u64;
    if let Some(range) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        match parse_range(range, len) {
            Ok(Some((a, b))) => {
                h.insert(header::CONTENT_RANGE, hv(&format!("bytes {a}-{b}/{len}"))?);
                return Some(out(StatusCode::PARTIAL_CONTENT, h, data[a as usize..=b as usize].to_vec()));
            }
            Err(()) => {
                let mut e = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                e.headers_mut().insert(header::CONTENT_RANGE, hv(&format!("bytes */{len}"))?);
                return Some(e);
            }
            Ok(None) => {}
        }
    }
    // IIS compresses scripts and style sheets for clients that accept gzip.
    if (ext == "js" || ext == "css")
        && accepts_gzip(headers)
        && let Some(z) = gzip(&data)
    {
        h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        h.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        return Some(out(StatusCode::OK, h, z));
    }
    Some(out(StatusCode::OK, h, data))
}

/// `Accept-Encoding` names gzip.
pub(crate) fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers.get_all(header::ACCEPT_ENCODING).iter().filter_map(|v| v.to_str().ok()).any(|v| v.split(',').any(|t| t.trim().split(';').next().is_some_and(|c| c.eq_ignore_ascii_case("gzip"))))
}

pub(crate) fn gzip(data: &[u8]) -> Option<Vec<u8>> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data).ok()?;
    e.finish().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_map_and_paths() {
        assert_eq!(content_type("js"), Some("application/x-javascript"));
        assert_eq!(content_type("woff"), Some("application/octet-stream"));
        assert_eq!(content_type("config"), None);
        assert_eq!(content_type("aspx"), None);
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("Current/scripts")).unwrap();
        std::fs::write(d.path().join("Current/scripts/a.js"), "x").unwrap();
        assert!(resolve(d.path(), "Current/scripts/a.js").is_some());
        assert!(resolve(d.path(), "Current/../Current/scripts/a.js").is_none());
        assert!(resolve(d.path(), "Current\\scripts\\a.js").is_none());
        assert!(resolve(d.path(), "Current/scripts/none.js").is_none());
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-99", 1000), Ok(Some((0, 99))));
        assert_eq!(parse_range("bytes=990-", 1000), Ok(Some((990, 999))));
        assert_eq!(parse_range("bytes=-10", 1000), Ok(Some((990, 999))));
        assert_eq!(parse_range("bytes=0-5000", 1000), Ok(Some((0, 999))));
        assert_eq!(parse_range("bytes=1000-", 1000), Err(()));
        assert_eq!(parse_range("bytes=0-1,5-6", 1000), Ok(None));
        assert_eq!(parse_range("items=0-1", 1000), Ok(None));
        assert_eq!(parse_range("bytes=x-1", 1000), Err(()));
    }

    #[test]
    fn etag_is_iis_style() {
        // Last-Modified / ETag pairs of the lab's files (analysis/live/ecp/headers/s-*.hdr).
        let t = |secs| UNIX_EPOCH + std::time::Duration::from_secs(secs);
        assert_eq!(etag(t(1_792_786_356)), "\"0d251d82a63dd1:0\""); // Fri, 23 Oct 2026 20:12:36
        assert_eq!(etag(t(1_748_021_390)), "\"0fb59498ccdb1:0\""); // Fri, 23 May 2025 17:29:50
        assert_eq!(etag(t(1_748_021_468)), "\"0d6d7778ccdb1:0\""); // Fri, 23 May 2025 17:31:08
        assert_eq!(http_date(t(1_792_786_356)), "Fri, 23 Oct 2026 20:12:36 GMT");
    }
}
