//! Static files: the embedded front-end bundle and the owner's files under `/mail/assets/`.
//!
//! The bundle is `webmail/dist` when it was built before compiling, else `webmail/placeholder` (see `build.rs`).
//! Owner files come from `[webmail] assets_dir` at run time, read-only: the path is percent-decoded once, every
//! segment must be a plain name (no `.`, `..`, hidden names, `\` or NUL), and the resolved file must lie inside the
//! canonical directory, so neither `..` nor a symbolic link leads out of it.

use axum::{
    body::Body,
    http::{HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use ex_http::AppState;
use std::path::Path;

#[derive(rust_embed::RustEmbed)]
#[folder = "$EXMAIL_WEBMAIL_BUNDLE"]
struct Bundle;

/// Largest owner file served.
const MAX_ASSET: u64 = 64 << 20;

/// Content Security Policy of the app page: scripts only from this origin; inline styles are allowed because
/// Fluent UI (Griffel) inserts its styles at run time.
const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; \
font-src 'self' data:; connect-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'";

/// `rest`: the path after `/mail`, starting with `/`.
pub async fn serve(state: &AppState, method: &Method, rest: &str) -> Response {
    if method != Method::GET && method != Method::HEAD {
        let mut r = StatusCode::METHOD_NOT_ALLOWED.into_response();
        r.headers_mut().insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return r;
    }
    let Some(rel) = clean_path(rest) else { return StatusCode::BAD_REQUEST.into_response() };
    let resp = if rel.is_empty() || rel == "index.html" {
        index(state).await
    } else if rel == "assets" {
        StatusCode::NOT_FOUND.into_response()
    } else if let Some(a) = rel.strip_prefix("assets/") {
        match owner_file(state.config.webmail.assets_dir.as_deref(), a).await {
            Some(r) => r,
            None => embedded(&rel).unwrap_or_else(|| StatusCode::NOT_FOUND.into_response()),
        }
    } else if let Some(r) = embedded(&rel) {
        r
    } else if !is_mailbox(&rel) && rel.rsplit('/').next().is_some_and(|last| last.contains('.')) {
        // A missing file (it has an extension) is a 404, not the app page.
        StatusCode::NOT_FOUND.into_response()
    } else {
        // Single-page app: the client's own routes (`/mail/inbox/...`) all load the app page.
        index(state).await
    };
    if method == Method::HEAD {
        let (parts, _) = resp.into_parts();
        return Response::from_parts(parts, Body::empty());
    }
    resp
}

/// `/mail/<address>`: another mailbox, opened in the client (its folders follow as `/mail/<address>/inbox`).
fn is_mailbox(rel: &str) -> bool {
    !rel.contains('/') && rel.contains('@')
}

/// The decoded relative path (no leading `/`), or `None` when a segment is not a plain name.
fn clean_path(rest: &str) -> Option<String> {
    let decoded = percent_encoding::percent_decode_str(rest).decode_utf8().ok()?;
    let rel = decoded.trim_start_matches('/');
    if rel.is_empty() {
        return Some(String::new());
    }
    // A trailing `/` (a client route like `/mail/inbox/`) leaves an empty last segment; that is fine.
    let rel = rel.strip_suffix('/').unwrap_or(rel);
    for seg in rel.split('/') {
        if seg.is_empty() || seg.starts_with('.') || seg.contains(['\\', '\0', ':']) || seg.chars().any(char::is_control) {
            return None;
        }
    }
    Some(rel.to_owned())
}

fn content_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "eot" => "application/vnd.ms-fontobject",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn file_response(bytes: Vec<u8>, name: &str, cache: &'static str) -> Response {
    let mut r = Response::new(Body::from(bytes));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type(name)));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    r
}

fn embedded(rel: &str) -> Option<Response> {
    if rel == "index.html" {
        return None;
    }
    let f = Bundle::get(rel)?;
    Some(file_response(f.data.into_owned(), rel, "no-cache"))
}

/// The owner's Segoe UI file whose presence turns on the client's `@font-face` rules (`webmail/src/fonts.css`).
const FONT_PROBE: &str = "fonts/segoeui-westeuropean/segoeui-regular.woff2";

/// The app page, with the configured product name filled in, and `<meta name="exmail-fonts">` when `assets_dir` holds
/// the Segoe UI files: the client loads its font rules only then, so a server without them makes no failing requests.
async fn index(state: &AppState) -> Response {
    let Some(f) = Bundle::get("index.html") else { return StatusCode::NOT_FOUND.into_response() };
    let mut html = String::from_utf8_lossy(&f.data).replace("__PRODUCT_NAME__", &escape_html(&state.config.webmail.product_name));
    if has_fonts(state.config.webmail.assets_dir.as_deref()).await
        && let Some(at) = html.find("</head>")
    {
        html.insert_str(at, "<meta name=\"exmail-fonts\" content=\"segoeui-westeuropean\">\n");
    }
    let mut r = file_response(html.into_bytes(), "index.html", "no-cache");
    r.headers_mut().insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
    r
}

fn escape_html(s: &str) -> String {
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

async fn has_fonts(dir: Option<&Path>) -> bool {
    match dir {
        Some(d) => tokio::fs::metadata(d.join(FONT_PROBE)).await.is_ok_and(|m| m.is_file()),
        None => false,
    }
}

/// An owner file under `assets_dir`, or `None` (not configured, not found, or outside the directory).
async fn owner_file(dir: Option<&Path>, rel: &str) -> Option<Response> {
    let root = tokio::fs::canonicalize(dir?).await.ok()?;
    let path = tokio::fs::canonicalize(root.join(rel)).await.ok()?;
    if !path.starts_with(&root) {
        tracing::warn!(path = %rel, "webmail asset outside assets_dir refused");
        return None;
    }
    let meta = tokio::fs::metadata(&path).await.ok()?;
    if !meta.is_file() || meta.len() > MAX_ASSET {
        return None;
    }
    let bytes = tokio::fs::read(&path).await.ok()?;
    Some(file_response(bytes, rel, "public, max-age=86400"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_must_be_plain_names() {
        assert_eq!(clean_path("/").as_deref(), Some(""));
        assert_eq!(clean_path("/inbox/").as_deref(), Some("inbox"));
        assert_eq!(clean_path("/assets/fonts/a.woff2").as_deref(), Some("assets/fonts/a.woff2"));
        for bad in ["/assets/../x", "/assets/..%2fx", "/assets/%2e%2e/x", "/assets/.env", "/a//b", "/assets/a%5cb", "/a%00b", "/%ff", "/c:x"] {
            assert_eq!(clean_path(bad), None, "{bad}");
        }
    }

    #[test]
    fn product_name_is_escaped() {
        assert_eq!(escape_html("<b>\"A&B\"</b>"), "&lt;b&gt;&quot;A&amp;B&quot;&lt;/b&gt;");
    }
}
