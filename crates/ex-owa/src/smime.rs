//! `GetEncryptionCerts` / `GetCerts`: the S/MIME certificates of the recipients of a message being composed.
//!
//! Exchange takes them from the recipient's directory entry (`userCertificate`, `userSMIMECertificate`) or, for a contact,
//! from the contact's `UserX509Certificates`. exmail keeps neither, so no recipient has a certificate and each is answered
//! the way a directory user without one is: an invalid recipient. `GetCertsInfo` and `VerifyCert` build the certificate
//! chain with the Windows trust store (`X509CertificateCollection.ValidateCertificate`, `X509Chain.Build`) and are not served.
//! The S/MIME settings the client reads at boot are `SmimeAdminSettings` of `GetOwaUserConfiguration` (no
//! separate getter operation exists in `IOWAService`).

use crate::{Req, actions::Answer};
use axum::{
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

/// `GetCertsErrorStatus`.
const INVALID_REQUEST: i64 = -1;

/// The wrapper of a recipient the directory knows (`GetEmailAddressWrapper(ADRawEntry)`), else the request's own.
async fn invalid_entry(r: &Req, wrapper: &Value) -> Value {
    let address = wrapper["EmailAddress"].as_str().unwrap_or("");
    // `GetAdRecipient`: `FindByProxyAddress` (a legacy DN, starting with '/', is not looked up here: exmail has none).
    if !address.is_empty() && !address.starts_with('/')
        && let Ok(Some(a)) = r.state.store.account_by_address(&address.to_ascii_lowercase()).await
    {
        return json!({"Name": a.display_name, "EmailAddress": a.primary_address, "RoutingType": "SMTP", "MailboxType": "Mailbox"});
    }
    wrapper.clone()
}

/// The answer of `GetEncryptionCerts`; `None` for an invalid request (no recipients), which `GetCerts` cannot go on from.
async fn encryption_certs(r: &Req, req: &Value) -> Option<Value> {
    let recipients = req["request"]["Recipients"].as_array().filter(|l| !l.is_empty())?;
    let mut invalid = Vec::new();
    let mut valid = Vec::new();
    for w in recipients {
        // A null recipient has no participant and, as `GetAllParticipants` leaves it, no entry either way.
        invalid.push(if w.is_object() { json!([invalid_entry(r, w).await]) } else { Value::Null });
        valid.push(Value::Null);
    }
    Some(json!({"ErrorDetails": [], "ErrorStatus": 0, "InvalidRecipients": invalid, "ValidRecipients": valid, "CertsRawData": null}))
}

pub(crate) async fn get_encryption_certs(r: &Req, req: &Value) -> Answer {
    Answer::Json(encryption_certs(r, req).await.unwrap_or_else(|| {
        json!({"ErrorDetails": null, "ErrorStatus": INVALID_REQUEST, "InvalidRecipients": null, "ValidRecipients": null, "CertsRawData": null})
    }))
}

/// `GetCerts` runs `GetEncryptionCerts` and folds the valid certificates into `CertsRawData`. After an invalid request
/// `ValidRecipients` is null and the loop over it throws.
pub(crate) async fn get_certs(r: &Req, req: &Value) -> Answer {
    match encryption_certs(r, req).await {
        Some(mut v) => {
            v["ValidRecipients"] = Value::Null;
            v["CertsRawData"] = json!([]);
            Answer::Json(v)
        }
        None => Answer::FaultOwned("NullReferenceException", "Object reference not set to an instance of an object.".into()),
    }
}

/// `SmimeCrxUpdate.ashx`: where Chrome and Edge ask for a newer S/MIME extension. The extension's id and version are those
/// of the client directory's own handler (they belong to the `.crx` beside it).
pub(crate) async fn crx_update(r: &Req) -> Response {
    let Some(dir) = r.state.config.owa.client_dir.clone() else { return StatusCode::NOT_FOUND.into_response() };
    let source = tokio::fs::read_to_string(dir.join("SmimeCrxUpdate.ashx")).await.unwrap_or_default();
    let constant = |name: &str| {
        let value = source.split_once(&format!("{name} = \""))?.1.split_once('"')?.0;
        (!value.is_empty() && value.len() <= 64 && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')).then(|| value.to_owned())
    };
    let (Some(id), Some(version)) = (constant("smimeExtensionId"), constant("smimeExtensionVersion")) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // Only Windows has the extension: another reported system is told of no update.
    let app = if r.query("os").is_none_or(|os| os == "win") {
        let url = format!("{}://{}{}", r.scheme, r.host, r.path);
        let folder = url.rsplit_once('/').map_or("", |(f, _)| f);
        let codebase = folder.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
        format!(
            "  <app appid=\"{id}\">\r\n    <updatecheck prodversionmin=\"57\" version=\"{version}\" codebase=\"{codebase}/smime/Microsoft.Outlook.Smime.crx\" />\r\n  </app>"
        )
    } else {
        format!("  <app appid=\"{id}\" />")
    };
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n<gupdate protocol=\"2.0\" xmlns=\"http://www.google.com/update2/response\">\r\n{app}\r\n</gupdate>"
    );
    let headers = [
        (header::CONTENT_TYPE, "application/xml; charset=utf-8"),
        (header::CACHE_CONTROL, "no-cache"),
        (header::PRAGMA, "no-cache"),
        (header::EXPIRES, "-1"),
    ];
    (headers, xml).into_response()
}

