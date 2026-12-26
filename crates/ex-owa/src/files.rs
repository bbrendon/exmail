//! The OWA client files (`/owa/prem/<build>/...` and the few files at the root of the vdir).
//!
//! exmail does not ship them. `[owa] client_dir` names a copy of the administrator's own
//! `<Exchange install>/V15/ClientAccess/Owa`; this module only reads from it. (Open decision for the owner, see
//! `analysis/90-owa.md` section 7.)

use crate::Req;
use axum::{
    body::Body,
    http::{HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::path::{Path, PathBuf};

/// Content types of the files a browser may fetch. Anything else (`.aspx`, `.config`, `.dll`, `.asax`, ...) is not served.
fn content_type(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "js" => "application/x-javascript",
        "css" => "text/css",
        "htm" | "html" => "text/html",
        "png" => "image/png",
        "gif" => "image/gif",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        "woff" => "application/font-woff",
        "woff2" => "font/woff2",
        "ttf" => "application/octet-stream",
        "eot" => "application/vnd.ms-fontobject",
        "json" => "application/json",
        "xml" => "text/xml",
        "txt" => "text/plain",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "map" => "application/json",
        _ => return None,
    })
}

/// The downloads of the S/MIME control, typed only under `smime/`.
fn smime_type(ext: &str) -> Option<&'static str> {
    match ext {
        "msi" | "appxbundle" => Some("application/octet-stream"),
        "crx" => Some("application/x-chrome-extension"),
        _ => None,
    }
}

/// Maps `/owa/<rel>` to a file below `base`; `None` for anything that could leave the directory.
fn resolve(base: &Path, rel: &str) -> Option<PathBuf> {
    let mut p = base.to_path_buf();
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        if seg == ".." || seg == "." || seg.contains(['\\', '\0', ':']) {
            return None;
        }
        p.push(seg);
    }
    // Symlinks must not lead out either.
    let real = p.canonicalize().ok()?;
    real.starts_with(base.canonicalize().ok()?).then_some(real)
}

pub async fn serve(r: &Req, anonymous_only: bool) -> Response {
    let Some(dir) = r.state.config.owa.client_dir.clone() else { return StatusCode::NOT_FOUND.into_response() };
    // The router only sends `/owa/...` here (any case); the first five bytes are that prefix.
    let Some(rel) = r.lpath.starts_with("/owa/").then(|| r.path.get(5..)).flatten() else { return StatusCode::NOT_FOUND.into_response() };
    let smime = r.lpath.starts_with("/owa/smime/");
    if anonymous_only && !r.lpath.starts_with("/owa/auth/") && !smime {
        return StatusCode::NOT_FOUND.into_response();
    }
    let rel = rel.to_owned();
    let ext = rel.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    let Some(ct) = content_type(&ext).or_else(|| smime.then(|| smime_type(&ext)).flatten()) else { return StatusCode::NOT_FOUND.into_response() };
    let versioned = r.lpath.starts_with("/owa/prem/");
    // The static files of the front end pages (`/owa/auth/<version>/...`) are served by IIS itself.
    // Lab: `/owa/smime/...` has the same headers.
    let auth = r.lpath.starts_with("/owa/auth/") || smime;
    let head = r.method == Method::HEAD;
    let res = tokio::task::spawn_blocking(move || {
        let path = resolve(&dir, &rel)?;
        let meta = std::fs::metadata(&path).ok().filter(|m| m.is_file())?;
        let tag = format!(
            "\"{:x}-{:x}\"",
            meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs()),
            meta.len()
        );
        let data = if head { Vec::new() } else { std::fs::read(&path).ok()? };
        let modified = meta.modified().ok().map(chrono::DateTime::<chrono::Utc>::from);
        Some((tag, meta.len(), data, modified))
    })
    .await
    .ok()
    .flatten();
    let Some((tag, len, data, modified)) = res else { return StatusCode::NOT_FOUND.into_response() };
    if r.header("if-none-match") == Some(tag.as_str()) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(v) = HeaderValue::from_str(&tag) {
            resp.headers_mut().insert(header::ETAG, v);
        }
        return resp;
    }
    let mut resp = Response::new(Body::from(data));
    let h = resp.headers_mut();
    // Lab: IIS types `.js` as `application/javascript`.
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(if auth && ext == "js" { "application/javascript" } else { ct }));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    if auth {
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Some(m) = modified
            && let Ok(v) = HeaderValue::from_str(&m.format("%a, %d %b %Y %H:%M:%S GMT").to_string())
        {
            h.insert(header::LAST_MODIFIED, v);
        }
    }
    if let Ok(v) = HeaderValue::from_str(&tag) {
        h.insert(header::ETAG, v);
    }
    // Versioned build folders never change. The other files of the vdir are cached for 30 days.
    // Lab: `/owa/auth/<version>/...` answers `public,max-age=2592000`.
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if auth && !smime {
            "public,max-age=2592000"
        } else if versioned {
            "public, max-age=31536000"
        } else {
            "public, max-age=2592000"
        }),
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_cannot_leave_the_directory() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("prem/1")).unwrap();
        std::fs::write(d.path().join("prem/1/a.js"), "x").unwrap();
        assert!(resolve(d.path(), "prem/1/a.js").is_some());
        assert!(resolve(d.path(), "prem/../prem/1/a.js").is_none());
        assert!(resolve(d.path(), "prem\\1\\a.js").is_none());
        assert!(resolve(d.path(), "prem/1/missing.js").is_none());
        assert_eq!(content_type("aspx"), None);
        assert_eq!(content_type("config"), None);
    }
}
