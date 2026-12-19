//! User photos in OWA: `GET service.svc/s/GetPersonaPhoto` and the actions `UploadPhoto` / `UploadPhotoFromForm`. The photo
//! store is `ex_store::photo`.

use crate::Req;
use crate::actions::Answer;
use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use chrono::{Duration, Utc};
use ex_store::Account;
use ex_store::photo::{PhotoError, PhotoSize, Served, format_etag};
use serde_json::{Value, json};

/// `UserAgentPhotoExpiresHeader.ComputeExpiresHeader`: three days for a photo (200, 304), one day for the rest
/// (`PhotosConfiguration.UserAgentCacheTimeToLive`, `UserAgentCacheTimeToLiveNotFound`).
fn expires(found: bool) -> String {
    let ttl = if found { Duration::days(3) } else { Duration::days(1) };
    (Utc::now() + ttl).format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

fn respond(status: StatusCode, content_type: Option<&str>, etag: &str, found: bool, body: Vec<u8>) -> Response {
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if let Some(v) = content_type.and_then(|c| HeaderValue::from_str(c).ok()) {
        h.insert(header::CONTENT_TYPE, v);
    }
    if !etag.is_empty()
        && let Ok(v) = HeaderValue::from_str(etag)
    {
        h.insert(header::ETAG, v);
    }
    h.insert(header::LOCATION, HeaderValue::from_static(""));
    if let Ok(v) = HeaderValue::from_str(&expires(found)) {
        h.insert(header::EXPIRES, v);
    }
    resp
}

/// The GET of `GetPersonaPhoto`: the photo of `email` in the size, with the ETag and the 304 of the photo handlers; a persona
/// without a photo gets the clear 1x1 GIF (`TransparentImagePhotoHandler`, the last handler of `OwaPhotoRetrievalPipeline`).
async fn persona_photo_inner(r: &Req, _acct: &Account) -> Response {
    // `UserPhotoSize` of the query: WCF converts the enumeration name; a missing value is the first member, `HR48x48`.
    let size = match r.query("size").filter(|s| !s.is_empty()) {
        None => PhotoSize::Hr48,
        Some(s) => match PhotoSize::parse(&s, false) {
            Some(z) => z,
            // The sizes of the profile header photo: the mailbox reader has no property for them.
            None if s.eq_ignore_ascii_case("HR1024xN") || s.eq_ignore_ascii_case("HR1920xN") => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            None => return StatusCode::BAD_REQUEST.into_response(),
        },
    };
    let preview = r.query("ispreview").is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let email = r.query("email").unwrap_or_default();
    let inm = r.header("if-none-match").map(str::to_owned);
    let served = match r.state.store.account_by_address(email.trim()).await {
        Ok(Some(target)) if !email.trim().is_empty() => r.state.store.photo_retrieve(target.id, size, preview, inm.as_deref()).await,
        Ok(_) => Ok(Served::NotFound),
        Err(e) => Err(e),
    };
    match served {
        Ok(Served::Found { thumbprint, data }) => respond(StatusCode::OK, Some("image/jpeg"), &format_etag(thumbprint), true, data),
        Ok(Served::NotModified(t)) => respond(StatusCode::NOT_MODIFIED, None, &format_etag(t), true, Vec::new()),
        Ok(Served::Directory(data)) => respond(StatusCode::OK, Some("image/jpeg"), "", true, data),
        Ok(Served::NotFound | Served::Deleted) => respond(StatusCode::OK, Some("image/gif"), "", false, crate::clientcalls::NO_PHOTO.to_vec()),
        Err(e) => {
            tracing::warn!(error = %e, "GetPersonaPhoto failed");
            // `TraceExceptionAndReturnInternalServerError`.
            respond(StatusCode::INTERNAL_SERVER_ERROR, None, "", false, Vec::new())
        }
    }
}

// The three entry points hand out boxed futures built here: a caller that boxed them itself would carry the whole unboxed future in
// its frame, and `service::handle` and its callers are stack-tight (`calendar_calls_fit_in_a_small_stack`).
type Fut<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

pub fn persona_photo<'a>(r: &'a Req, acct: &'a Account) -> Fut<'a, Response> {
    Box::pin(persona_photo_inner(r, acct))
}

pub fn upload_photo<'a>(r: &'a Req, acct: &'a Account, req: &'a Value) -> Fut<'a, Answer> {
    Box::pin(upload_photo_inner(r, acct, req))
}

pub fn form_response<'a>(r: &'a Req, acct: &'a Account, body: &'a [u8]) -> Fut<'a, Response> {
    Box::pin(form_response_inner(r, acct, body))
}

/// `UploadPhotoCommand`: a number or a name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Command {
    UploadPhoto,
    UploadPreview,
    ClearPhoto,
    ClearPreview,
}

fn command_of(v: &Value) -> Option<Command> {
    let n = match v {
        // A missing member is the default of the enumeration.
        Value::Null => 0,
        Value::Number(n) => n.as_i64()?,
        Value::String(s) => ["uploadphoto", "uploadpreview", "clearphoto", "clearpreview"].iter().position(|n| n.eq_ignore_ascii_case(s))? as i64,
        _ => return None,
    };
    [Command::UploadPhoto, Command::UploadPreview, Command::ClearPhoto, Command::ClearPreview].get(usize::try_from(n).ok()?).copied()
}

const INVALID_REQUEST: Answer = Answer::Fault("OwaInvalidRequestException", "Exception of type 'Microsoft.Exchange.Clients.Owa2.Server.Core.OwaInvalidRequestException' was thrown.");

/// The mailbox the request is for: the caller's own, or one the caller can open.
async fn target_of(r: &Req, acct: &Account, email: &str) -> Result<Account, Answer> {
    if email.eq_ignore_ascii_case(&acct.primary_address) {
        return Ok(acct.clone());
    }
    let target = match r.state.store.account_by_address(email.trim()).await {
        Ok(Some(t)) => t,
        _ => return Err(INVALID_REQUEST),
    };
    if target.id == acct.id {
        return Ok(target);
    }
    let Ok(snap) = ex_http::directory(&r.state).snapshot().await else {
        return Err(Answer::Fault("OwaInvalidOperationException", "An internal server error occurred."));
    };
    let access = snap.mailbox_access(acct.id, target.id);
    if access.owner || access.full_access {
        Ok(target)
    } else {
        Err(Answer::FaultOwned("OwaInvalidOperationException", format!("User could not open {email}. User may not have sufficient privileges.")))
    }
}

fn failed(e: PhotoError) -> Answer {
    match e {
        PhotoError::Store(e) => {
            tracing::warn!(error = %e, "user photo upload failed");
            Answer::Fault("StoragePermanentException", "An internal server error occurred. The operation failed.")
        }
        e => Answer::FaultOwned(e.exception_name(), e.to_string()),
    }
}

/// `PhotoUploadPipeline.Upload` for one request: preview, directory, mailbox.
async fn run(r: &Req, target: &Account, command: Command, raw: Vec<u8>) -> Answer {
    let store = &r.state.store;
    let done = Answer::Json(json!({}));
    let out = match command {
        // `PreviewPhotoUploadHandler.UploadPreview`: nothing is uploaded when the picture is empty.
        Command::UploadPreview => store.photo_upload_preview(target.id, raw).await,
        // `PreviewPhotoUploadHandler.LoadPreview`, `ADPhotoUploadHandler.SavePhotoToAD`, `MailboxPhotoUploadHandler.SavePhotoToMailbox`.
        Command::UploadPhoto => store.photo_save(target.id).await,
        // `ClearPreview` (the preview handler runs for every Clear), `ClearPhotoFromAD`, `ClearPhotoFromMailbox`.
        Command::ClearPhoto => match store.photo_clear_preview(target.id).await {
            Ok(()) => store.photo_clear(target.id, false).await.map_err(PhotoError::from),
            Err(e) => Err(e.into()),
        },
        Command::ClearPreview => store.photo_clear_preview(target.id).await.map_err(PhotoError::from),
    };
    match out {
        Ok(()) => done,
        Err(e) => failed(e),
    }
}

/// `UploadPhoto(UploadPhotoRequest)`: `Command`, `EmailAddress` (required) and `Content` (base64) of a preview upload.
async fn upload_photo_inner(r: &Req, acct: &Account, req: &Value) -> Answer {
    let o = req.get("request").filter(|v| v.is_object()).unwrap_or(req);
    let email = o["EmailAddress"].as_str().unwrap_or_default();
    if email.is_empty() {
        return INVALID_REQUEST;
    }
    let Some(command) = command_of(&o["Command"]) else { return INVALID_REQUEST };
    let target = match target_of(r, acct, email).await {
        Ok(t) => t,
        Err(a) => return a,
    };
    let raw = if command == Command::UploadPreview {
        // `Convert.FromBase64String`: a bad text is a `FormatException`; the length is bounded before decoding.
        let Some(text) = o["Content"].as_str() else {
            return Answer::Fault("ArgumentNullException", "Value cannot be null.\r\nParameter name: s");
        };
        if text.len() > ex_store::photo::MAX_FILE_BYTES / 3 * 4 + 8 {
            return failed(PhotoError::FileTooLarge);
        }
        match B64.decode(text.trim()) {
            Ok(b) => b,
            Err(_) => return Answer::Fault("FormatException", "The input is not a valid Base-64 string as it contains a non-base 64 character, more than two padding characters, or an illegal character among the padding characters."),
        }
    } else {
        Vec::new()
    };
    run(r, &target, command, raw).await
}

/// The file and the field `UploadPhotoCommand` of a `multipart/form-data` body.
fn multipart(content_type: &str, body: &[u8]) -> Option<(Option<String>, Option<Vec<u8>>)> {
    let boundary = content_type.split(';').filter_map(|p| p.trim().strip_prefix("boundary=")).next()?.trim_matches('"');
    if boundary.is_empty() {
        return None;
    }
    let delim = format!("--{boundary}").into_bytes();
    let find = |hay: &[u8], needle: &[u8], from: usize| hay.get(from..)?.windows(needle.len()).position(|w| w == needle).map(|p| p + from);
    let (mut command, mut file) = (None, None);
    let mut at = find(body, &delim, 0)?;
    while let Some(next) = find(body, &delim, at + delim.len()) {
        let part = &body[at + delim.len()..next];
        at = next;
        let part = part.strip_prefix(b"\r\n").unwrap_or(part);
        let Some(split) = find(part, b"\r\n\r\n", 0) else { continue };
        let head = String::from_utf8_lossy(&part[..split]).to_ascii_lowercase();
        let data = part[split + 4..].strip_suffix(b"\r\n").unwrap_or(&part[split + 4..]);
        if head.contains("filename=") {
            file.get_or_insert_with(|| data.to_vec());
        } else if head.contains("name=\"uploadphotocommand\"") {
            command = Some(String::from_utf8_lossy(data).trim().to_owned());
        }
    }
    Some((command, file))
}

/// `UploadPhotoFromForm`: the picture of the form's first file is the preview of the caller's own photo.
pub async fn upload_photo_from_form(r: &Req, acct: &Account, body: &[u8]) -> Answer {
    let Some((command, Some(file))) = r.header("content-type").and_then(|c| multipart(c, body)) else { return INVALID_REQUEST };
    if command.as_deref().and_then(|c| command_of(&Value::String(c.to_owned()))) != Some(Command::UploadPreview) {
        return INVALID_REQUEST;
    }
    run(r, acct, Command::UploadPreview, file).await
}

/// The whole HTTP answer of `UploadPhotoFromForm` (kept out of `service::handle` so its future stays small).
async fn form_response_inner(r: &Req, acct: &Account, body: &[u8]) -> Response {
    use crate::service::{fault, json_response};
    match upload_photo_from_form(r, acct, body).await {
        Answer::Json(v) => json_response(StatusCode::OK, &v),
        Answer::Fault(e, m) => fault("ErrorInternalServerError", e, m),
        Answer::FaultOwned(e, m) => fault("ErrorInternalServerError", e, &m),
        _ => StatusCode::OK.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_numbers_or_names() {
        assert_eq!(command_of(&json!(1)), Some(Command::UploadPreview));
        assert_eq!(command_of(&json!("ClearPhoto")), Some(Command::ClearPhoto));
        assert_eq!(command_of(&json!(7)), None);
        assert_eq!(command_of(&Value::Null), Some(Command::UploadPhoto));
    }

    #[test]
    fn the_form_has_a_file_and_a_command() {
        let body = b"--XX\r\nContent-Disposition: form-data; name=\"UploadPhotoCommand\"\r\n\r\nUploadPreview\r\n--XX\r\nContent-Disposition: form-data; name=\"f\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\nPNGDATA\r\n--XX--\r\n";
        let (c, f) = multipart("multipart/form-data; boundary=XX", body).unwrap();
        assert_eq!((c.as_deref(), f.as_deref()), (Some("UploadPreview"), Some(&b"PNGDATA"[..])));
    }
}
