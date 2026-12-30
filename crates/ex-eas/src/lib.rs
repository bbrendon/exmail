//! Exchange ActiveSync (EAS) front end for `/Microsoft-Server-ActiveSync`.
//!
//! Protocol versions 12.0 through 16.1 are implemented (tested with 14.1 and 16.1); 2.0/2.1/2.5 requests are
//! rejected with `400` (Exchange serves them; not implemented here). See `analysis/11-activesync.md` for the behaviour copied.
//!
//! Module map: [`http`] (query forms, headers), [`db`] (per-device state in `<data_dir>/eas/eas.db`),
//! [`folders`] (FolderSync/Create/Update/Delete), [`sync`] (Sync, GetItemEstimate, Ping), [`email`] and
//! [`pim`] (item <-> EAS conversion), [`send`] (SendMail/SmartReply/SmartForward, MoveItems),
//! [`itemops`], [`provision`] (Provision, Settings), [`meeting`] (MeetingResponse, the `MeetingRequest` element) and
//! [`misc`] (Search and ResolveRecipients).

mod abq;
mod access;
mod calatt;
mod db;
mod cert;
mod email;
mod find;
mod folders;
mod ghost;
mod htmlconv;
mod http;
mod itemops;
mod meeting;
mod mime;
mod misc;
mod occurrence;
mod pim;
mod policy;
mod provision;
mod wipe;
pub use wipe::EasDevices;

/// Start-up sweep of `eas.db` for state of mailboxes that were removed ([`db::EasDb::forget_removed_mailboxes`]).
pub async fn forget_removed_mailboxes(data_dir: &std::path::Path, store: &ex_store::Store) -> anyhow::Result<()> {
    let n = db::EasDb::for_data_dir(data_dir).await?.forget_removed_mailboxes(store).await?;
    if n > 0 {
        tracing::info!(devices = n, "ActiveSync: dropped devices of removed mailboxes");
    }
    Ok(())
}
pub mod rtf;
mod search;
pub use search::enable_search_index;
#[cfg(test)]
mod tests_search_index;
mod send;
mod serverid;
mod sync;
mod util;

use axum::{
    extract::Request,
    http::{Method, StatusCode, header},
    response::Response,
};
use db::Touch;
use ex_directory::activesync::AccessState;
use ex_http::AppState;
use ex_wbxml::Element;
use http::{Cmd, Query};

pub(crate) use folders::Class;
pub(crate) use util::*;

/// Largest answer compressed in memory.
const MAX_BODY: usize = 120 * 1024 * 1024;

/// Turns a failed command into the response Exchange sends: `HTTP 200` with `<Command><Status>n</Status>` when
/// the version/status rule says so, otherwise the bare HTTP error.
fn failure_response(fail: Fail, cmd: Option<Cmd>, version: u16) -> Response {
    if fail.http.is_server_error() {
        tracing::warn!(code = %fail.http, eas = fail.eas, "EAS request failed");
    }
    match cmd.and_then(Cmd::root) {
        Some((root, status)) if fail.in_body(version, true) => {
            http::wbxml_response(ex_wbxml::encode(&Element::new(root).with(Element::text(status, fail.eas))))
        }
        _ => http::error_response(fail.http),
    }
}

/// The `X-MS-PolicyKey` request header (or the binary query's policy key).
fn policy_key(headers: &axum::http::HeaderMap, query: &Query) -> Option<u32> {
    match headers.get("x-ms-policykey") {
        Some(v) => v.to_str().ok().and_then(|v| v.parse().ok()),
        None => query.policy_key,
    }
}

/// Handles every request under this protocol's virtual directory (the path has not been rewritten).
pub async fn handle(state: AppState, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let gzip = http::accepts_gzip(&parts.headers);
    let account = match ex_http::clientcert::eas_logon(&state, &parts).await {
        ex_http::clientcert::Logon::Done(a) => a,
        ex_http::clientcert::Logon::Refuse(resp) => return resp,
        ex_http::clientcert::Logon::Normal => match state.authenticate(&parts.headers).await {
            Ok(a) => a,
            Err(resp) => return resp,
        },
    };
    let enabled = match ex_directory::casmailbox::load(&state.store, account.id).await {
        Ok(s) => s.active_sync,
        Err(e) => {
            tracing::error!(error = %e, "protocol switches");
            return http::error_response(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    // The logon runs the store's quota check, which may leave the quota message in the Inbox.
    if enabled {
        let _ = state.store.send_quota_report(account.id).await;
    }
    // The command opens a mailbox session of ClientType AirSync (a user client type): LastLogonTime / LastLogoffTime.
    if enabled && parts.method != Method::OPTIONS {
        state.store.record_session(account.id, ex_store::activity::SessionKind::ActiveSync).await;
    }
    let version_header = parts.headers.get("ms-asprotocolversion").and_then(|v| v.to_str().ok()).map(str::to_owned);

    if parts.method == Method::OPTIONS {
        if !enabled {
            return http::error_response(StatusCode::FORBIDDEN);
        }
        return http::options_response(version_header.as_deref());
    }
    let query = Query::parse(parts.uri.query().unwrap_or(""));
    // Lab: a base64 request line that does not decode, or one sent together with an MS-ASProtocolVersion header, is
    // a bare 400 (the version is part of the binary form).
    if query.binary && (query.binary_invalid || version_header.is_some()) {
        return http::front_end_error(StatusCode::BAD_REQUEST);
    }
    let version = match (&version_header, query.version) {
        (Some(h), _) => match http::parse_version(h) {
            Some(v) => v,
            // ParseVersionString = -1: a bare 400.
            None => return http::error_response(StatusCode::BAD_REQUEST),
        },
        (None, Some(v)) => v,
        (None, None) => 10,
    };
    if version == 10 {
        return http::error_response(StatusCode::HTTP_VERSION_NOT_SUPPORTED);
    }
    if !enabled {
        // DeprecateVersion10 test and before the command is looked at (lab: an unknown command or version 99.0 is the
        // bare 403, 14.0+ commands get `<Status>126`, 12.1 the bare 403).
        let cmd = query.cmd_parsed.filter(|_| version <= 161);
        return failure_response(Fail::new(StatusCode::FORBIDDEN, 126), cmd, version);
    }
    if parts.method != Method::POST {
        // Any other method leaves CommandType Unknown -> 501, after the version check (lab: a GET
        // without MS-ASProtocolVersion is 505, with one 501).
        return http::error_response(StatusCode::NOT_IMPLEMENTED);
    }
    let Some(cmd) = query.cmd_parsed else {
        return http::error_response(StatusCode::NOT_IMPLEMENTED);
    };
    let fail = |f: Fail| failure_response(f, Some(cmd), version);
    // The version byte of the binary query form is checked by the front end that translates it (lab: a request with
    // version 99 is IIS's own bare 400, without the back end's headers).
    if query.version.is_some() && !matches!(version, 20 | 21 | 25 | 120 | 121 | 140 | 141 | 160 | 161) {
        return http::front_end_error(StatusCode::BAD_REQUEST);
    }
    if !http::IMPLEMENTED.contains(&version) {
        // 2.0/2.1/2.5 are known to Exchange; this implementation starts at 12.0.
        return http::error_response(StatusCode::BAD_REQUEST);
    }
    if cmd == Cmd::GetAttachment && version > 121 {
        return http::error_response(StatusCode::BAD_REQUEST);
    }

    let limit = (state.config.activesync.max_request_length as usize).saturating_mul(1024);
    let raw = match axum::body::to_bytes(body, limit).await {
        Ok(b) => b,
        Err(_) => return failure_response(Fail::new(StatusCode::INTERNAL_SERVER_ERROR, 115), Some(Cmd::SendMail), version),
    };
    if !query.device_id_valid() {
        return fail(Fail::new(StatusCode::BAD_REQUEST, 108));
    }
    if !query.device_type_valid() {
        return fail(Fail::new(StatusCode::BAD_REQUEST, 109));
    }
    if cmd == Cmd::Legacy {
        return http::error_response(StatusCode::BAD_REQUEST);
    }
    let db = match db::EasDb::for_data_dir(&state.config.data_dir).await {
        Ok(d) => d,
        Err(e) => {
            tracing::error!(error = %e, "cannot open the ActiveSync state database");
            return http::error_response(StatusCode::SERVICE_UNAVAILABLE);
        }
    };
    let dev = db.dev(account.id, &query.device_id);
    let user_agent = parts.headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).map(str::to_owned);
    // A new partnership beyond the throttling policy's
    // EasMaxDevices is refused with HTTP 403 / MaximumDevicesReached (177). The lab answers this before it
    // looks at the body, and a device whose sync storage did not exist yet gets the upgrade headers
    // (Command.OpenSyncStorage -> CreateNewSyncStateOnFailedUpgrade sets sendServerUpgradeHeader).
    let new_device = match dev.touch(&query.device_type, user_agent.as_deref(), version, db::MAX_DEVICES).await {
        Ok(Touch::Created) => true,
        Ok(Touch::Existing) => false,
        Ok(Touch::LimitReached) => {
            let mut r = fail(Fail::new(StatusCode::FORBIDDEN, 177));
            http::add_upgrade_headers(&mut r);
            return r;
        }
        Err(e) => {
            tracing::error!(error = %e, "device state");
            return http::error_response(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let fail = |f: Fail| {
        let mut r = failure_response(f, Some(cmd), version);
        if new_device {
            http::add_upgrade_headers(&mut r);
        }
        r
    };
    // With no XML request, only a request without a Content-Type header and
    // with no body repeats the saved Ping; anything else is HTTP 400, Status 101 (InvalidContent).
    if cmd == Cmd::Ping && raw.is_empty() && parts.headers.contains_key(header::CONTENT_TYPE) {
        return fail(Fail::BAD_REQUEST);
    }
    let wbxml_body = http::content_type_is(&parts.headers, http::WBXML);
    // The message/rfc822 body form is only valid up to 12.1; later versions need the WBXML document.
    let mime_body = version < 140 && matches!(cmd, Cmd::SendMail | Cmd::SmartReply | Cmd::SmartForward) && http::content_type_is(&parts.headers, "message/rfc822");
    if !raw.is_empty() && !wbxml_body && !mime_body {
        // A body in any other content type has no root element: status 101 (400 before 14.0).
        return fail(Fail::BAD_REQUEST);
    }
    // Before 14.0 the body is the message itself (message/rfc822), anything
    // else is a bare HTTP 400.
    if version < 140 && matches!(cmd, Cmd::SendMail | Cmd::SmartReply | Cmd::SmartForward) && wbxml_body {
        return fail(Fail::BAD_REQUEST);
    }
    let doc: Option<Element> = if raw.is_empty() || !wbxml_body {
        None
    } else {
        match ex_wbxml::decode_lenient(&raw) {
            Ok(e) => Some(e),
            Err(e) => {
                tracing::debug!(error = %e, "invalid WBXML request");
                return fail(Fail::new(StatusCode::BAD_REQUEST, 102));
            }
        }
    };
    let raw_mime = (!raw.is_empty() && mime_body).then(|| raw.to_vec());

    // Provision, acknowledged or not, until its partnership is removed: HTTP 403 (449 when it sends a policy key),
    // Status 140. Provision, Ping and Options do not require a policy check.
    if !matches!(cmd, Cmd::Provision | Cmd::Ping) {
        match dev.wipe_state().await {
            Ok(w) if w.requested() => {
                let code = if policy_key(&parts.headers, &query).is_some() { StatusCode::from_u16(449).unwrap_or(StatusCode::BAD_REQUEST) } else { StatusCode::FORBIDDEN };
                return fail(Fail::new(code, 140));
            }
            Ok(_) => {}
            Err(e) => return fail(e.into()),
        }
    }
    // The individual lists, the device access rules and the organization's
    // default access level; a device with a wipe pending skips it (IsPolicyCompliant refuses it above). A blocked
    // device gets HTTP 403 / DeviceIsBlockedForThisUser (129) with the reason in `X-MS-ASThrottle`; a quarantined
    // one runs the commands that need no mailbox data and gets no server changes from the others.
    let (verdict, eas_user) = match access::decide(&state, &account, &dev, &query.device_type, user_agent.as_deref()).await {
        Ok(d) => d,
        Err(f) => return fail(f),
    };
    let wipe_requested = matches!(dev.wipe_state().await, Ok(w) if w.requested());
    let mut quarantined = false;
    let mut log_entry = eas_user.debug_logging.then(|| {
        let first = format!("{} {} HTTP/1.1", parts.method, parts.uri.path_and_query().map_or("", |p| p.as_str()));
        access::LogEntry {
            request_time: chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.6f%:z").to_string(),
            request_header: access::headers_text(&first, &parts.headers),
            request_body: doc.as_ref().map(|d| d.to_xml()).unwrap_or_default(),
            status: StatusCode::OK,
            response_header: String::new(),
            response_body: String::new(),
            access: Some((verdict.state, verdict.reason)),
        }
    });
    if !wipe_requested {
        let previous = match dev.stamp_access(&verdict).await {
            Ok(p) => p,
            Err(e) => return fail(e),
        };
        abq::notify(&state, &account, &dev, previous.as_deref(), &verdict, (&query.device_type, user_agent.as_deref(), version)).await;
        match verdict.state {
            AccessState::Blocked => {
                let mut r = fail(Fail::new(StatusCode::FORBIDDEN, access::DEVICE_BLOCKED));
                if let Ok(v) = axum::http::HeaderValue::from_str(verdict.reason.name()) {
                    r.headers_mut().insert("X-MS-ASThrottle", v);
                }
                access::write_log(&dev, &state.config.hostname, log_entry.take(), (r.status(), r.headers().clone()), String::new()).await;
                return r;
            }
            AccessState::Quarantined | AccessState::DeviceDiscovery => {
                if let Some(f) = access::quarantine_refusal(cmd) {
                    let r = fail(f);
                    access::write_log(&dev, &state.config.hostname, log_entry.take(), (r.status(), r.headers().clone()), String::new()).await;
                    return r;
                }
                quarantined = true;
            }
            _ => {}
        }
    }
    // Provision and Ping do not require a policy check.
    if !matches!(cmd, Cmd::Provision | Cmd::Ping)
        && let Err(f) = policy::check(&state, &db, &dev, account.id, version, policy_key(&parts.headers, &query)).await
    {
        return fail(f);
    }

    // A hierarchy sync from key 0 (FolderCommand) or a device whose sync storage is new (Command.OpenSyncStorage)
    // makes Exchange advertise versions and commands again.
    let initial_folder_sync = cmd == Cmd::FolderSync && doc.as_ref().and_then(|d| d.text_of(ex_wbxml::tags::folderhierarchy::SYNC_KEY)).is_some_and(|k| k.trim() == "0");

    // Debug logging (test periods): what the device asked for. Bodies carry mailbox content: debug level only.
    if tracing::enabled!(tracing::Level::DEBUG) {
        let body = doc.as_ref().map(|d| d.to_xml()).unwrap_or_default();
        tracing::debug!(cmd = ?cmd, version, device_type = %query.device_type, user_agent = user_agent.as_deref().unwrap_or("-"), body = %body, "EAS request");
    }
    // Exactly "T" or "t".
    let accept_multipart = parts.headers.get("ms-asacceptmultipart").and_then(|v| v.to_str().ok()).is_some_and(|v| v == "T" || v == "t");
    let header_policy_key = policy_key(&parts.headers, &query);
    let ctx = Ctx { state, db, dev, account, version, query, user_agent, raw_len: raw.len(), accept_multipart, quarantined, header_policy_key };
    let result = match cmd {
        Cmd::FolderSync => folders::folder_sync(&ctx, doc).await,
        Cmd::FolderCreate => folders::folder_create(&ctx, doc).await,
        Cmd::FolderUpdate => folders::folder_update(&ctx, doc).await,
        Cmd::FolderDelete => folders::folder_delete(&ctx, doc).await,
        Cmd::Sync => sync::sync(&ctx, doc, &raw).await,
        Cmd::GetItemEstimate => sync::get_item_estimate(&ctx, doc).await,
        Cmd::Ping => sync::ping(&ctx, doc).await,
        Cmd::Provision => provision::provision(&ctx, doc).await,
        Cmd::Settings => provision::settings(&ctx, doc).await,
        Cmd::ItemOperations => itemops::item_operations(&ctx, doc).await,
        Cmd::GetAttachment => itemops::get_attachment(&ctx).await,
        Cmd::SendMail | Cmd::SmartReply | Cmd::SmartForward => send::send(&ctx, cmd, doc, raw_mime).await,
        Cmd::MoveItems => send::move_items(&ctx, doc).await,
        Cmd::MeetingResponse => meeting::meeting_response(&ctx, doc).await,
        Cmd::Search => misc::search(&ctx, doc).await,
        Cmd::ResolveRecipients => misc::resolve_recipients(&ctx, doc).await,
        Cmd::ValidateCert => cert::validate_cert(&ctx, doc).await,
        Cmd::Find => find::find(&ctx, doc).await,
        Cmd::Legacy => Err(Fail::http(StatusCode::NOT_IMPLEMENTED)),
    };
    if cmd == Cmd::Sync
        && let Err(e) = ctx.dev.note_sync(result.is_ok()).await
    {
        tracing::warn!(error = %e, "cannot record the sync time of the device");
    }
    let mut response_xml = String::new();
    let response = match result {
        Ok(Reply::Xml(el)) => {
            tracing::debug!(cmd = ?cmd, body = %el.to_xml(), "EAS response");
            if log_entry.is_some() {
                response_xml = el.to_xml();
            }
            let mut r = http::wbxml_response(ex_wbxml::encode(&el));
            if version == 120 {
                // Live: every 12.0 answer carries these two (12.1 and later do not).
                http::add_legacy_headers(&mut r);
            }
            if initial_folder_sync || new_device {
                http::add_upgrade_headers(&mut r);
            }
            r
        }
        Ok(Reply::Empty) => {
            let mut r = http::empty_ok();
            if new_device {
                http::add_upgrade_headers(&mut r);
            }
            r
        }
        Ok(Reply::Binary(bytes, ct)) => {
            let mut r = http::binary_response(bytes, &ct);
            if new_device {
                http::add_upgrade_headers(&mut r);
            }
            r
        }
        Err(f) => fail(f),
    };
    access::write_log(&ctx.dev, &ctx.state.config.hostname, log_entry.take(), (response.status(), response.headers().clone()), response_xml).await;
    // Exchange setup enables IIS dynamic compression for every MIME type; the lab gzips the successful ActiveSync
    // answers (analysis/live/activesync-live.txt: every 200 with a body carries Content-Encoding: gzip) and leaves its
    // own error pages uncompressed.
    if gzip && response.status() == StatusCode::OK {
        http::gzip_response(response, MAX_BODY).await
    } else {
        response
    }
}
