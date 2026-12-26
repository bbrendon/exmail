//! `/owa/service.svc`: the JSON service (`OwaServiceHttpHandlerFactory`, `OwaServiceMethodDispatcher`, `OWAService`).
//!
//! Action selection, request parsing and the response envelope follow `analysis/90-owa.md` section 5. EWS-style actions
//! go through [`crate::ewsjson`] and `ex_ews::run_operation`; actions of OWA's own are native (here and in `boot.rs`).

use crate::{Req, boot, ewsjson};
use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use ex_http::AppState;
use ex_store::Account;
use serde_json::{Value, json};

/// The EWS operations OWA's JSON service forwards (`IJsonServiceContract`) that exmail's EWS implements.
const EWS_ACTIONS: &[&str] = &[
    "GetFolder", "FindFolder", "CreateFolder", "DeleteFolder", "UpdateFolder", "MoveFolder", "EmptyFolder", "MarkAllItemsAsRead",
    "SyncFolderHierarchy", "SyncFolderItems", "GetItem", "FindItem", "CreateItem", "UpdateItem", "DeleteItem", "SendItem",
    "MoveItem", "CopyItem", "GetAttachment", "CreateAttachment", "DeleteAttachment", "ResolveNames", "ExpandDL", "ConvertId",
    "CopyFolder", "MarkAsJunk", "GetUserAvailability", "GetServerTimeZones", "GetRooms", "GetRoomLists", "Subscribe", "Unsubscribe", "GetEvents",
    "GetInboxRules", "UpdateInboxRules", "GetDelegate", "AddDelegate", "UpdateDelegate", "RemoveDelegate", "GetUserConfiguration", "CreateUserConfiguration",
    "UpdateUserConfiguration", "DeleteUserConfiguration", "FindPeople", "FindConversation", "GetConversationItems", "ApplyConversationAction",
    "GetUserRetentionPolicyTags",
    "FindMeetingTimeCandidates",
];

/// `Header.ServerVersionInfo` of an EWS-style response (`JsonResponseHeaders`).
pub(crate) fn server_version_info() -> Value {
    json!({"MajorVersion": 15, "MinorVersion": 2, "MajorBuildNumber": 2562, "MinorBuildNumber": 57, "Version": "V2017_07_11"})
}

/// `SelectOperation`: the `Action` header, else the last path segment, else (lenient) the `action` query parameter.
fn action_name(r: &Req) -> Option<String> {
    if let Some(a) = r.header("action").filter(|a| !a.is_empty()) {
        return Some(a.to_owned());
    }
    let last = r.path.rsplit('/').next().unwrap_or("");
    if !last.is_empty() && !last.eq_ignore_ascii_case("service.svc") {
        return Some(last.to_owned());
    }
    r.query("action").filter(|a| !a.is_empty())
}

pub(crate) fn json_response(status: StatusCode, v: &Value) -> Response {
    let mut resp = Response::new(Body::from(v.to_string()));
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    h.insert("X-OWA-HttpHandler", HeaderValue::from_static("true"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store"));
    h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    if let Some(f) = FailedCodes::of(v) {
        resp.extensions_mut().insert(f);
    }
    resp
}

/// The error codes of an answer that failed, for the server log: codes and exception names only, never the message texts
/// (they can hold content).
#[derive(Clone, Debug)]
struct FailedCodes(String);

impl FailedCodes {
    fn of(v: &Value) -> Option<FailedCodes> {
        let body = v.get("Body")?;
        let messages = body.pointer("/ResponseMessages/Items").and_then(Value::as_array);
        let failed = |m: &&Value| m["ResponseClass"] == "Error" || m["ErrorCode"].as_i64().is_some_and(|c| c >= 400);
        let mut codes: Vec<String> = std::iter::once(body)
            .chain(messages.into_iter().flatten())
            .filter(failed)
            .map(|m| {
                let code = m["ResponseCode"].as_str().unwrap_or("?");
                match m["ExceptionName"].as_str() {
                    Some(e) => format!("{code}/{e}"),
                    None => code.to_owned(),
                }
            })
            .collect();
        codes.dedup();
        codes.truncate(5);
        (!codes.is_empty()).then(|| FailedCodes(codes.join(",")))
    }
}

/// `OWAFaultHandler` / `JsonFaultResponse`: HTTP 500 with the fault body.
pub fn fault(code: &str, exception: &str, message: &str) -> Response {
    json_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        &json!({"Body": {"ErrorCode": 500, "ResponseCode": code, "ExceptionName": exception, "FaultMessage": message, "IsTransient": false}}),
    )
}

pub async fn handle(r: &Req, acct: &Account, body: &[u8]) -> Response {
    let resp = dispatch(r, acct, body).await;
    if let Some(FailedCodes(codes)) = resp.extensions().get::<FailedCodes>() {
        let action = action_name(r).unwrap_or_default();
        tracing::info!(action = %action.chars().take(64).collect::<String>(), user = %acct.primary_address, %codes, "OWA action failed");
    }
    resp
}

async fn dispatch(r: &Req, acct: &Account, body: &[u8]) -> Response {
    let Some(action) = action_name(r) else {
        tracing::info!(path = %r.path, "OWA service call without an action name");
        return StatusCode::NOT_FOUND.into_response();
    };
    tracing::debug!(action = %action, user = %acct.primary_address, "OWA service call");
    // `X-OWA-UrlPostData`: the JSON body as a URL-encoded header (used when the call is a navigation).
    let postdata;
    let raw_body = body;
    let body = match r.header("x-owa-urlpostdata") {
        Some(h) if !h.is_empty() => {
            postdata = percent_encoding::percent_decode_str(h).decode_utf8_lossy().into_owned().into_bytes();
            &postdata[..]
        }
        _ => body,
    };
    let req: Value = if body.iter().all(u8::is_ascii_whitespace) {
        Value::Null
    } else {
        match serde_json::from_slice(body) {
            Ok(v) => v,
            // `OwaSerializationException` -> the fault handler.
            Err(_) => return fault("ErrorInternalServerError", "OwaSerializationException", &format!("Cannot deserialize object of type {action}Request")),
        }
    };
    // The People module's persona actions (`FindPeople` included: the EWS answer has no rows) work on the mailbox's contacts.
    if crate::people_actions::handles(&action) {
        return match crate::people_actions::run(&r.state, acct, &action, &req).await {
            crate::persona::Out::Json(v) => json_response(StatusCode::OK, &v),
            crate::persona::Out::Fault(f) => json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({"Body": {"ErrorCode": 500, "ExceptionName": f.exception, "FaultMessage": f.message, "IsTransient": f.transient, "ResponseCode": f.code}}),
            ),
        };
    }
    if crate::persona::handles(&action) {
        return match crate::persona::run(&r.state, acct, &action, &req).await {
            crate::persona::Out::Json(v) => json_response(StatusCode::OK, &v),
            crate::persona::Out::Fault(f) => json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({"Body": {"ErrorCode": 500, "ResponseCode": f.code, "ExceptionName": f.exception, "FaultMessage": f.message, "IsTransient": f.transient}}),
            ),
        };
    }
    // `CreateAttachmentFromLocalFile`: the request is in the header, the file is the body (`IsPostDataInHeader`).
    if action == "CreateAttachmentFromLocalFile" {
        let file = (r.header("x-owa-urlpostdata").is_some_and(|h| !h.is_empty()) && !raw_body.is_empty()).then_some(raw_body);
        return match crate::mailactions::create_attachment_from_local_file(&r.state, acct, req, file).await {
            Ok(v) => json_response(StatusCode::OK, &v),
            Err((code, msg)) => fault(&code, "ServiceResponseException", &msg),
        };
    }
    // A `redirect` parameter is turned into the URL of the download host.
    if action == "GetAttachmentDownloadToken" && r.query("redirect").is_some_and(|v| !v.is_empty()) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if EWS_ACTIONS.contains(&action.as_str()) {
        return ews_action(&r.state, acct, &action, &req).await;
    }
    // `JsonService.BeginCreateCalendarEvent`: OWA's calendar form saves with a `CreateItemJsonRequest`; Exchange turns each
    // `CalendarItem` into an event (`CreateCalendarEventRequest`), creates it, and answers `CreateItemJsonResponse` whose
    // items are the created events as calendar items, id and properties (`CreateCalendarEventResponse.CreateResponseMessage`),
    // whatever the request's item shape.
    if action == "CreateCalendarEvent" {
        let mut req = req;
        if let Some(body) = req.get_mut("Body").and_then(Value::as_object_mut) {
            // The Default shape of an appointment has no ItemClass (`CalendarItemShape`): ask for it.
            body.insert("ItemShape".into(), json!({"__type": "ItemResponseShape:#Exchange", "BaseShape": "Default", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "ItemClass"}]}));
            calendar_events_as_items(body);
        }
        return ews_action(&r.state, acct, "CreateItem", &req).await;
    }
    match action.as_str() {
        // Exchange SE mailboxes made here have no such folder.
        "GetSchedulesView" => json_response(StatusCode::OK, &json!({"Header": {"ServerVersionInfo": server_version_info()}, "Body": {
            "__type": "GetSchedulesViewResponseMessage:#Exchange", "MessageText": null, "ResponseCode": "NoError", "ResponseClass": "Success",
            "DescriptiveLinkKey": 0, "MessageXml": null, "Schedules": []}})),
        "GetUserOofSettings" => fault("ErrorInternalServerError", "NotImplementedException", "The method or operation is not implemented."),
        "GetOwaUserConfiguration" => {
            // `RequestDispatcher.InitializeFavorites` runs when the user context is created, before the page's first call.
            crate::favorites::initialize_defaults(&r.state, acct).await;
            json_response(StatusCode::OK, &boot::owa_user_configuration(&r.state, acct, boot::is_public_logon(r)).await)
        }
        // `OWAService.PingOwa` and `LogDatapoint`: the client's liveness ping and telemetry sink.
        "PingOwa" => json_response(StatusCode::OK, &json!(0)),
        "LogDatapoint" => json_response(StatusCode::OK, &json!(true)),
        "GetMailTips" => match crate::mailtips::get_mail_tips(&r.state, acct, &req).await {
            Some(v) => json_response(StatusCode::OK, &v),
            None => fault("ErrorInvalidRequest", "ServiceResponseException", "The request is invalid."),
        },
        // Boxed: the futures of all the actions together are too large for a small stack (`calendar_calls_fit_in_a_small_stack`).
        _ => match Box::pin(crate::actions::run(r, acct, &action, &req)).await {
            Some(crate::actions::Answer::Json(v)) => json_response(StatusCode::OK, &v),
            Some(crate::actions::Answer::JsonCookies(v, cookies)) => {
                let mut resp = json_response(StatusCode::OK, &v);
                for c in cookies {
                    if let Ok(c) = HeaderValue::from_str(&c) {
                        resp.headers_mut().append(header::SET_COOKIE, c);
                    }
                }
                resp
            }
            Some(crate::actions::Answer::Empty) => {
                let mut resp = json_response(StatusCode::OK, &Value::Null);
                *resp.body_mut() = Body::empty();
                resp
            }
            Some(crate::actions::Answer::Fault(exception, message)) => fault("ErrorInternalServerError", exception, message),
            Some(crate::actions::Answer::FaultOwned(exception, message)) => fault("ErrorInternalServerError", exception, &message),
            None => {
                // Exchange answers an operation its service contract does not have with 404; the journal names it.
                tracing::info!(action = %action, user = %acct.primary_address, "OWA service action not implemented (404)");
                StatusCode::NOT_FOUND.into_response()
            }
        },
    }
}

/// Fills the request members OWA's client leaves to the server: the named shapes (`ShapeName`, see
/// `WellKnownShapes`) stand for a response shape. Unknown names fall back to the default shape.
fn apply_shape_defaults(action: &str, body: &mut Value) {
    let Some(o) = body.as_object_mut() else { return };
    match action {
        "FindItem" | "GetItem" if !o.contains_key("ItemShape") => {
            o.insert("ItemShape".into(), json!({"BaseShape": "Default"}));
        }
        "FindFolder" | "GetFolder" if !o.contains_key("FolderShape") => {
            o.insert("FolderShape".into(), json!({"BaseShape": "Default"}));
        }
        _ => {}
    }
    // `FindFolder` always needs a traversal and `FindItem` too (the schema makes them required).
    match action {
        "FindFolder" if !o.contains_key("Traversal") => {
            o.insert("Traversal".into(), json!("Shallow"));
        }
        "FindItem" if !o.contains_key("Traversal") => {
            o.insert("Traversal".into(), json!("Shallow"));
        }
        _ => {}
    }
}

/// Runs an EWS-style action and returns the full `{Header, Body}` response. The EWS commands answer with a response
/// element; failures of the whole operation are the JSON fault.
pub async fn run_ews(state: &AppState, acct: &Account, action: &str, req: &Value) -> Result<Value, (String, String)> {
    let mut body = req.get("Body").cloned().unwrap_or_else(|| json!({}));
    let inline = crate::htmlfilter::InlineImages::from_request(&body);
    let wants_inference = crate::bulkactions::asks_for_inference_classification(action, &body);
    apply_shape_defaults(action, &mut body);
    let css_scope = body.pointer("/ItemShape/CssScopeClassName").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    let shape_name = body.get("ShapeName").and_then(Value::as_str).unwrap_or_default().to_owned();
    crate::shapes::apply_named_shape(action, &mut body);
    // The Tasks list is sorted and paged over all its rows, with `DoItTime` as a row member.
    let task_view = (action == "FindItem" && shape_name == "TaskListItem").then(|| crate::shapes::prepare_task_list(&mut body)).flatten();
    // `CreateItem` answers with the properties of `Request.ItemShape` (OWA's compose shape); the EWS schema has no such member.
    let create_shape = (action == "CreateItem").then(|| body.get("ItemShape").filter(|s| shape_asks_for_properties(s)).cloned()).flatten();
    let response_attrs = if action == "CreateItem" { response_object_attrs(&body) } else { Default::default() };
    // Lab: a sent approval or voting response answers `"Items": [null]` (`CreateApprovalRequestResponseItem` returns an array
    // holding the null `UpdateNewItem` gave back), where the EWS XML has an empty `Items`.
    let sent_vote = action == "CreateItem"
        && body.get("MessageDisposition").and_then(Value::as_str).is_some_and(|d| d != "SaveOnly")
        && body.get("Items").and_then(Value::as_array).is_some_and(|items| {
            !items.is_empty() && items.iter().all(|i| ["ApproveRequestItem:", "RejectRequestItem:", "VotingResponseItem:"].iter().any(|t| i["__type"].as_str().is_some_and(|ty| ty.starts_with(t))))
        });
    ewsjson::owa_members_to_ews(action, &mut body);
    let version = req.pointer("/Header/RequestServerVersion").and_then(Value::as_str).unwrap_or("Exchange2013");
    // OWA's `FindItemRequest` carries `ViewFilter` (`TaskActive`, `Flagged`, ...); the EWS schema has no such attribute on
    // `FindItem`, the service reads it from the request (`FindItem.viewFilter = Request.ViewFilter`).
    let view_filter = (action == "FindItem").then(|| body.get("ViewFilter").and_then(Value::as_str).filter(|v| v.chars().all(char::is_alphanumeric)).map(str::to_owned)).flatten();
    let xml = ewsjson::json_to_xml(action, &body).ok_or_else(|| ("ErrorInvalidRequest".to_owned(), format!("{action} has no request schema")))?;
    let xml = match view_filter {
        Some(v) if xml.starts_with("<m:FindItem ") => xml.replacen("<m:FindItem ", &format!("<m:FindItem ViewFilter=\"{v}\" "), 1),
        _ => xml,
    };
    let xml = if action == "UpdateUserConfiguration" { xml.replacen("<m:UpdateUserConfiguration", "<m:UpdateUserConfiguration OwaRequest=\"true\"", 1) } else { xml };
    // A sent message is answered with its item only when the request asks for a shape (`UpdateItemRequest.ItemShape`).
    let sends = action == "UpdateItem" && body.get("MessageDisposition").and_then(Value::as_str) == Some("SendAndSaveCopy");
    // From the request as sent: `apply_named_shape` gives every `UpdateItem` a shape.
    let asks_item = sends && req.pointer("/Body/ItemShape").is_some_and(|s| !s.is_null());
    let xml = if asks_item { xml.replacen("<m:UpdateItem", "<m:UpdateItem OwaItemShape=\"true\"", 1) } else { xml };
    let xml = inject_response_attrs(xml, &response_attrs);
    // An unknown zone was answered by `ews_action` already; an internal caller's request falls back to UTC.
    let tz = request_zone(req).unwrap_or_default();
    let out = ex_ews::run_operation_in(state.clone(), acct.clone(), version, tz, xml.as_bytes()).await.map_err(|f| (f.code, f.message))?;
    let dom = ewsjson::parse_xml(&out).map_err(|e| ("ErrorInternalServerError".to_owned(), e))?;
    let ty = ewsjson::response_type(action).ok_or_else(|| ("ErrorInternalServerError".to_owned(), format!("{action} has no response schema")))?;
    let mut body = ewsjson::xml_to_json(&dom, ty, false);
    if let Some(shape) = create_shape {
        shape_created_items(state, acct, req, &shape, &mut body).await;
    }
    add_data_contract_nulls(action, &mut body);
    if sends && !asks_item && let Some(messages) = body.pointer_mut("/ResponseMessages/Items").and_then(Value::as_array_mut) {
        for m in messages.iter_mut().filter(|m| m["ResponseClass"] == "Success") {
            m["Items"] = Value::Null;
        }
    }
    if sent_vote && let Some(messages) = body.pointer_mut("/ResponseMessages/Items").and_then(Value::as_array_mut) {
        for m in messages.iter_mut().filter(|m| m["ResponseClass"] == "Success") {
            if m["Items"].as_array().is_some_and(Vec::is_empty) {
                m["Items"] = json!([null]);
            }
        }
    }
    crate::shapes::finish_response(action, &shape_name, &mut body);
    if action == "FindFolder" {
        // Boxed: it asks `GetFolder` through this function.
        Box::pin(finish_find_folder(state, acct, req, &mut body)).await;
    }
    if let Some(v) = &task_view {
        crate::shapes::finish_task_list(v, &mut body);
    }
    crate::shapes::finish_task_items(&mut body);
    meeting_message_locations(&mut body);
    if action == "GetItem" && crate::calitem::is_calendar_shape(&shape_name) {
        crate::calitem::finish_get_item(state, acct, shape_name == "FullCalendarItem", &mut body).await;
    }
    if wants_inference {
        crate::bulkactions::render_inference_classification(state, acct, &mut body).await;
    }
    crate::htmlfilter::filter_bodies(&mut body, action == "GetItem");
    drop_false_inline(&mut body);
    crate::shapes::crlf_task_bodies(&mut body);
    if let ("GetItem", Some(scope)) = (action, css_scope.as_deref()) {
        crate::htmlfilter::scope_bodies(&mut body, scope);
    }
    if let Some(t) = inline {
        crate::htmlfilter::inline_images(&mut body, &t);
    }
    Ok(json!({"Header": {"ServerVersionInfo": server_version_info()}, "Body": body}))
}

/// The members of OWA's `FindFolderRequest` the EWS schema lacks: `ReturnParentFolder` answers the searched folder itself, in the
/// shape of the request, as `RootFolder.ParentFolder` (the client takes the tree of another mailbox from it: without it
/// "You might not have permission to perform this action."), and `FoldersToMoveToTop` the default folders to list first.
async fn finish_find_folder(state: &AppState, acct: &Account, req: &Value, body: &mut Value) {
    let Some(asked) = req.get("Body") else { return };
    let wants_parent = asked.get("ReturnParentFolder").and_then(Value::as_bool) == Some(true);
    let top: Vec<&str> = asked.get("FoldersToMoveToTop").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).take(64).collect();
    let parents = asked.get("ParentFolderIds").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let Some(items) = body.pointer_mut("/ResponseMessages/Items").and_then(Value::as_array_mut) else { return };
    for (message, parent) in items.iter_mut().zip(parents) {
        let Some(root) = message.get_mut("RootFolder").filter(|r| r.is_object()) else { continue };
        if !top.is_empty()
            && let Some(folders) = root.get_mut("Folders").and_then(Value::as_array_mut)
        {
            crate::shapes::shift_default_folders_to_top(folders, &top);
        }
        if !wants_parent {
            continue;
        }
        let mut get = json!({"FolderIds": [parent]});
        for k in ["FolderShape", "ShapeName"] {
            if let Some(v) = asked.get(k) {
                get[k] = v.clone();
            }
        }
        let get = json!({"Header": req.get("Header").cloned().unwrap_or(Value::Null), "Body": get});
        if let Ok(p) = run_ews(state, acct, "GetFolder", &get).await
            && let Some(Value::Object(mut folder)) = p.pointer("/Body/ResponseMessages/Items/0/Folders/0").cloned()
        {
            folder.entry("__type").or_insert(json!("Folder:#Exchange"));
            root["ParentFolder"] = Value::Object(folder);
        }
    }
}

/// `CreateCalendarEventRequest` reads the calendar items as events (`CalendarEventTranslator`), not as an EWS `CreateItem`,
/// so the request carries no `SendMeetingInvitations` and the location as an `EnhancedLocation`. An event the user creates
/// is sent to its attendees (`Events.Create`); one without attendees is only saved. The location is its display name.
fn calendar_events_as_items(body: &mut serde_json::Map<String, Value>) {
    let mut attendees = false;
    for it in body.get_mut("Items").and_then(Value::as_array_mut).into_iter().flatten() {
        let Some(o) = it.as_object_mut() else { continue };
        attendees |= ["RequiredAttendees", "OptionalAttendees", "Resources"].iter().any(|k| o.get(*k).and_then(Value::as_array).is_some_and(|a| !a.is_empty()));
        if let Some(loc) = o.get("Location").filter(|l| l.is_object()) {
            match loc.get("DisplayName").and_then(Value::as_str).filter(|d| !d.is_empty()) {
                Some(d) => {
                    let d = d.to_owned();
                    o.insert("Location".into(), json!(d));
                }
                None => {
                    o.remove("Location");
                }
            }
        }
    }
    if !body.contains_key("SendMeetingInvitations") {
        body.insert("SendMeetingInvitations".into(), json!(if attendees { "SendToAllAndSaveCopy" } else { "SendToNone" }));
    }
}

/// Does the response shape ask for more than the item id?
fn shape_asks_for_properties(shape: &Value) -> bool {
    shape.get("BaseShape").and_then(Value::as_str).is_some_and(|b| b != "IdOnly") || shape.get("AdditionalProperties").and_then(Value::as_array).is_some_and(|a| !a.is_empty())
}

/// The members of `CreateItem`'s response objects that the EWS schema lacks: per `ReplyToItem` / `ReplyAllToItem` / `ForwardItem`,
/// `UpdateResponseItemId` (the draft to write the answer into), `ShouldSkipForwardReplyHeader` and the request's
/// `SubjectPrefix` and `TimeFormat`. They travel to `ex-ews` as
/// attributes of the item element, in item order.
fn response_object_attrs(body: &Value) -> Vec<String> {
    let prefix = body.get("SubjectPrefix").and_then(Value::as_str).unwrap_or_default();
    let time = body.get("TimeFormat").and_then(Value::as_str).unwrap_or_default();
    let mut out = Vec::new();
    for it in body.get("Items").and_then(Value::as_array).into_iter().flatten() {
        let ty = it.get("__type").and_then(Value::as_str).unwrap_or_default();
        if !["ReplyToItem:", "ReplyAllToItem:", "ForwardItem:"].iter().any(|t| ty.starts_with(t)) {
            continue;
        }
        let mut a = String::new();
        if let Some(id) = it.pointer("/UpdateResponseItemId/Id").and_then(Value::as_str).filter(|i| i.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=-_".contains(&b))) {
            a.push_str(&format!(" UpdateResponseItemId=\"{id}\""));
        }
        for (name, value) in [("SubjectPrefix", prefix), ("TimeFormat", time)] {
            if !value.is_empty() {
                a.push_str(&format!(" {name}=\"{}\"", value.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;")));
            }
        }
        if it.get("ShouldSkipForwardReplyHeader").and_then(Value::as_bool) == Some(true) {
            a.push_str(" ShouldSkipForwardReplyHeader=\"true\"");
        }
        out.push(a);
    }
    out
}

fn inject_response_attrs(xml: String, attrs: &[String]) -> String {
    if attrs.iter().all(String::is_empty) {
        return xml;
    }
    let mut out = String::with_capacity(xml.len() + 128);
    let mut rest = xml.as_str();
    let mut n = 0;
    while let Some(at) = ["<t:ReplyToItem", "<t:ReplyAllToItem", "<t:ForwardItem"].iter().filter_map(|t| rest.find(t).map(|i| (i, t.len()))).min() {
        let (i, len) = at;
        // The tag name must end here (`<t:ReplyToItem>` is not `<t:ReplyAllToItem`, but `<t:ForwardItem` could start a longer name).
        let after = &rest[i + len..];
        out.push_str(&rest[..i + len]);
        if after.starts_with([' ', '>', '/']) {
            out.push_str(attrs.get(n).map_or("", String::as_str));
            n += 1;
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Replaces the bare ids `CreateItem` answered with the items as `shape` asks for them (a `GetItem` of each id).
async fn shape_created_items(state: &AppState, acct: &Account, req: &Value, shape: &Value, body: &mut Value) {
    let Some(msgs) = body.pointer_mut("/ResponseMessages/Items").and_then(Value::as_array_mut) else { return };
    for m in msgs {
        let Some(items) = m.get_mut("Items").and_then(Value::as_array_mut) else { continue };
        for it in items {
            let Some(id) = it.pointer("/ItemId/Id").and_then(Value::as_str).map(str::to_owned) else { continue };
            let get = json!({"Header": req.get("Header").cloned().unwrap_or_else(|| json!({})),
                "Body": {"ItemShape": shape, "ItemIds": [{"__type": "ItemId:#Exchange", "Id": id}]}});
            let Ok(r) = Box::pin(run_ews(state, acct, "GetItem", &get)).await else { continue };
            if let Some(full) = r.pointer("/Body/ResponseMessages/Items/0/Items/0").filter(|f| f.is_object()) {
                *it = full.clone();
            }
        }
    }
}

/// `DataContractJsonSerializer` writes every member that does not opt out (`EmitDefaultValue = false`), also when it is
/// `null`; the XML has no element then. The ones OWA's client looks at (recorded from `FindItem`): `HighlightTerms` on
/// the response message and `Groups` on the root folder.
fn add_data_contract_nulls(action: &str, body: &mut Value) {
    if action != "FindItem" {
        return;
    }
    let Some(items) = body.pointer_mut("/ResponseMessages/Items").and_then(Value::as_array_mut) else { return };
    for m in items {
        if m["ResponseClass"] == "Success"
            && let Some(o) = m.as_object_mut()
        {
            o.entry("HighlightTerms").or_insert(Value::Null);
            if let Some(Value::Object(root)) = o.get_mut("RootFolder") {
                root.entry("Groups").or_insert(Value::Null);
            }
        }
    }
}

/// `CallContext.RequestTimeZone` of an EWS-style action: the `TimeZoneContext` of the JSON `Header` (these are `HeaderBodyFormat`
/// services, whose headers come from the body: `OwaMessageHeaderProcessor.ProcessMessageHeaders`), UTC without one. `Err` for an
/// id that names no zone (`TimeZoneDefinitionType.ExTimeZone` throws `TimeZoneException`).
pub(crate) fn request_zone(req: &Value) -> Result<ex_ews::RequestZone, ()> {
    let id = req.pointer("/Header/TimeZoneContext/TimeZoneDefinition/Id").and_then(Value::as_str).map(str::trim).filter(|i| !i.is_empty());
    match id {
        None => Ok(ex_ews::RequestZone::utc()),
        Some(i) if i.eq_ignore_ascii_case("tzone://Microsoft/Utc") => Ok(ex_ews::RequestZone::utc()),
        Some(i) => ex_cal::tz::windows::is_windows_zone(i).then(|| ex_cal::Zone::resolve(i)).flatten().map(ex_ews::RequestZone::new).ok_or(()),
    }
}

/// The `Location` of a meeting message is an `EnhancedLocation` object in OWA's JSON (lab), not the text of the EWS element:
/// the reading pane shows its `DisplayName` behind "Where".
fn meeting_message_locations(v: &mut Value) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(meeting_message_locations),
        Value::Object(o) => {
            if o.get("__type").and_then(Value::as_str).is_some_and(|t| t.starts_with("Meeting"))
                && let Some(name) = o.get("Location").and_then(Value::as_str).filter(|l| !l.is_empty()).map(str::to_owned)
            {
                let mut l = crate::calendar::empty_location();
                l["DisplayName"] = json!(name);
                o.insert("Location".into(), l);
            }
            o.values_mut().for_each(meeting_message_locations);
        }
        _ => {}
    }
}

fn drop_false_inline(v: &mut Value) {
    match v {
        Value::Object(o) => {
            if o.contains_key("AttachmentId") && o.get("IsInline") == Some(&Value::Bool(false)) {
                o.remove("IsInline");
            }
            o.values_mut().for_each(drop_false_inline);
        }
        Value::Array(a) => a.iter_mut().for_each(drop_false_inline),
        _ => {}
    }
}

async fn ews_action(state: &AppState, acct: &Account, action: &str, req: &Value) -> Response {
    if request_zone(req).is_err() {
        return fault("ErrorInternalServerError", "TimeZoneException", "A time zone with the specified ID could not be found.");
    }
    // Boxed: an EWS operation with the store's calendar-logging writes under it is too large for a small stack
    // (`calendar_calls_fit_in_a_small_stack`).
    match Box::pin(run_ews(state, acct, action, req)).await {
        Ok(v) => json_response(StatusCode::OK, &v),
        Err((code, msg)) => fault(&code, "ServiceResponseException", &msg),
    }
}

#[cfg(test)]
mod failed_codes_tests {
    use super::*;

    #[test]
    fn codes_of_failed_answers_and_no_message_text() {
        let v = json!({"Body": {"ResponseMessages": {"Items": [{"ResponseClass": "Success", "ResponseCode": "NoError"},
            {"ResponseClass": "Error", "ResponseCode": "ErrorInvalidExtendedProperty", "MessageText": "secret"}]}}});
        assert_eq!(FailedCodes::of(&v).map(|f| f.0).as_deref(), Some("ErrorInvalidExtendedProperty"));
        let fault = json!({"Body": {"ErrorCode": 500, "ResponseCode": "ErrorInternalServerError", "ExceptionName": "TimeZoneException", "FaultMessage": "secret"}});
        assert_eq!(FailedCodes::of(&fault).map(|f| f.0).as_deref(), Some("ErrorInternalServerError/TimeZoneException"));
        assert!(FailedCodes::of(&json!({"Body": {"ResponseClass": "Success"}})).is_none());
    }
}
