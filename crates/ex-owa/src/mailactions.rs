//! The mail actions of the OWA client that have no EWS operation: the read receipt, the message source, the HTML sanitizer,
//! the recipient cache mask, the room picker and the local-file attachment upload with its cancellation.
//!

use crate::{Req, actions::Answer, service};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_http::AppState;
use ex_store::{Account, Flags};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

const RECIPIENT_CACHE: &str = "recipientcache";
/// `MaskedPeopleModelItem.ModelDataFAIName`: the per-mailbox list of the masked autocomplete addresses.
const MASKED_KEY: &str = "Inference.MaskedPeopleModel";
/// Bound on the persisted list (a client may mask one address per call).
const MAX_MASKED: usize = 10_000;

/// An `ItemId` of the request (`{"__type": "ItemId:#Exchange", "Id": ...}`).
fn id_of(v: &Value) -> Option<&str> {
    v.get("Id").and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// Dispatches the actions of this module. `None` when the action is not one of them.
pub(crate) async fn run(r: &Req, acct: &Account, action: &str, req: &Value) -> Option<Answer> {
    Some(match action {
        "SendReadReceipt" => send_read_receipt(&r.state, acct, req).await,
        "GetMime" => get_mime(&r.state, acct, req).await,
        "SanitizeHtml" => sanitize_html(req),
        "MaskAutoCompleteRecipient" => mask_auto_complete_recipient(&r.state, acct, req).await,
        "GetRoomsInternal" => get_rooms_internal(&r.state, req).await,
        "CancelAttachment" => cancel_attachment(&r.state, acct, req).await,
        "CreateResendDraft" => create_resend_draft(&r.state, acct, req).await,
        "ConvertIcsToCalendarItem" => crate::icsmsg::convert_ics_to_calendar_item(r, acct, req).await,
        "ApplyMessageAction" => crate::icsmsg::apply_message_action(r, acct, req).await,
        _ => return None,
    })
}

fn null_argument(name: &str) -> Answer {
    Answer::FaultOwned("ArgumentNullException", format!("Value cannot be null.\r\nParameter name: {name}"))
}

/// The item the `itemId` of the request names, or the fault `IdConverter` / `MessageItem.Bind` give.
async fn bound_item(state: &AppState, acct: &Account, req: &Value) -> Result<ex_store::Item, Answer> {
    let Some(id) = id_of(&req["itemId"]) else { return Err(null_argument("itemId")) };
    let Some(store_id) = ex_ews::EwsIds::new(acct).item_store_id(id) else {
        return Err(Answer::Fault("ServiceResponseException", "Id must be non-empty."));
    };
    state.store.item(acct.id, store_id).await.map_err(|_| Answer::Fault("ObjectNotFoundException", "The specified object was not found in the store."))
}

/// `SendReadReceipt`: `MessageItem.SendReadReceipt` sets `GenerateReceiptOnly` and then the read flag: the receipt goes out
/// only when the message still has one pending (`MapiMessage.SendReadReportIfNeeded`), and the message is read after the call.
async fn send_read_receipt(state: &AppState, acct: &Account, req: &Value) -> Answer {
    let item = match bound_item(state, acct, req).await {
        Ok(i) => i,
        Err(a) => return a,
    };
    if item.flags.contains(Flags::READ_RECEIPT_PENDING)
        && let Err(e) = ex_smtp::receipts::send_read_receipt(state, acct.id, &item).await
    {
        tracing::warn!(error = %e, item = item.id, "OWA SendReadReceipt failed");
        return Answer::Fault("StoragePermanentException", "Cannot generate the read receipt.");
    }
    // The receipt clears the pending bits, so the flags are read again.
    if let Ok(now) = state.store.item(acct.id, item.id).await
        && !now.flags.contains(Flags::SEEN)
    {
        let _ = state.store.set_flags(acct.id, item.id, now.flags.with(Flags::SEEN), None).await;
    }
    Answer::Json(json!(true))
}

/// `GetMime`: the message as MIME text, `Encoding.ASCII.GetString` of the converted item (a byte above 0x7f is `?`). The
/// stored message already is MIME, and the Bcc recipients stay in the header (`DemoteBcc`).
async fn get_mime(state: &AppState, acct: &Account, req: &Value) -> Answer {
    let item = match bound_item(state, acct, req).await {
        Ok(i) => i,
        Err(a) => return a,
    };
    match state.store.item_content(&item).await {
        Ok(raw) => Answer::Json(Value::String(raw.iter().map(|b| if b.is_ascii() { char::from(*b) } else { '?' }).collect())),
        Err(_) => Answer::Fault("ObjectNotFoundException", "The specified object was not found in the store."),
    }
}

/// `SanitizeHtml`: `HtmlToHtml` with `FilterHtml` and `OutputHtmlFragment`; the fragment of the input comes back.
fn sanitize_html(req: &Value) -> Answer {
    match req.get("input").and_then(Value::as_str) {
        Some(html) => Answer::Json(Value::String(crate::htmlfilter::filter(html, false).0)),
        None => null_argument("input"),
    }
}

/// `MaskAutoCompleteRecipient`: the address leaves the recipient cache (`Person.Delete`, hard delete) so the autocomplete no
/// longer offers it. The request is the bare `MaskAutoCompleteRecipientRequest`.
async fn mask_auto_complete_recipient(state: &AppState, acct: &Account, req: &Value) -> Answer {
    let address = [&req["EmailAddress"], &req["request"]["EmailAddress"], &req["Body"]["EmailAddress"]].into_iter().find_map(Value::as_str).unwrap_or_default();
    if address.is_empty() {
        return Answer::Fault("ArgumentException", "request.EmailAddress is null or empty");
    }
    let address = address.to_lowercase();
    // `PerformUnmaskingInFai`: the address joins the `ContactList` of the `Inference.MaskedPeopleModel` FAI unless it is already in
    // it (case-insensitive); the list is written back with distinct entries.
    let masked: Vec<String> = match state.store.get_config(acct.id, MASKED_KEY).await {
        Ok(Some(Value::Array(a))) => a.into_iter().filter_map(|v| v.as_str().map(str::to_owned)).collect(),
        _ => Vec::new(),
    };
    if !masked.iter().any(|m| m.eq_ignore_ascii_case(&address)) && masked.len() < MAX_MASKED {
        let _ = state
            .store
            .update_config(acct.id, MASKED_KEY, |current| {
                let mut list = current.and_then(|v| v.as_array().cloned()).unwrap_or_default();
                if !list.iter().any(|m| m.as_str().is_some_and(|m| m.eq_ignore_ascii_case(&address))) && list.len() < MAX_MASKED {
                    list.push(json!(address));
                }
                Ok(Some(Some(Value::Array(list))))
            })
            .await;
    }
    if let Ok(folder) = state.store.special_folder(acct.id, RECIPIENT_CACHE).await {
        for it in state.store.items(acct.id, folder.id).await.unwrap_or_default() {
            let c = ex_pim::Contact::from_props(&it.props);
            if c.emails.values().any(|e| e.eq_ignore_ascii_case(&address)) {
                let _ = state.store.purge_item(acct.id, it.id).await;
            }
        }
    }
    Answer::Json(json!({"WasSuccessful": true}))
}

fn room(name: &str, address: &str) -> Value {
    json!({"__type": "RoomType:#Exchange", "Id": {"__type": "EmailAddress:#Exchange", "Name": name, "EmailAddress": address, "RoutingType": "SMTP", "MailboxType": "Mailbox"}})
}

/// `GetRoomsInternal`: the rooms of one room list (`GetRooms`, at most 100) or, without a list, every room mailbox of the
/// directory; sorted by the name of the room.
async fn get_rooms_internal(state: &AppState, req: &Value) -> Answer {
    const MAX_ROOMS: usize = 100;
    let Ok(snap) = ex_http::directory(state).snapshot().await else {
        return Answer::Fault("ServiceResponseException", "An internal server error occurred. Try again later.");
    };
    let mut rooms: Vec<(String, String)> = match req.get("roomList").and_then(Value::as_str) {
        Some(list) => {
            let Some(ex_directory::Recipient::Group(g)) = snap.resolve(list.trim()).filter(|_| !list.trim().is_empty()) else {
                return Answer::Fault("ServiceResponseException", "No results were found.");
            };
            if !g.room_list {
                return Answer::Fault("ServiceResponseException", "No results were found.");
            }
            snap.rooms_of(g.id).into_iter().filter(|a| !a.hidden).take(MAX_ROOMS).map(|a| (a.display_name.clone(), a.address.clone())).collect()
        }
        None => snap
            .accounts()
            .filter(|a| a.kind == ex_store::AccountKind::Room && !a.hidden)
            .take(MAX_ROOMS)
            .map(|a| (a.display_name.clone(), a.address.clone()))
            .collect(),
    };
    rooms.sort_by_key(|(n, _)| n.to_lowercase());
    Answer::Json(Value::Array(rooms.iter().map(|(n, a)| room(n, a)).collect()))
}

/// One attachment upload the client may cancel (`CancelAttachmentManager.CancellationItem`).
#[derive(Default)]
struct Cancellation {
    requested: bool,
    attachment_id: Option<String>,
}

/// The cancellations by (mailbox, `CancellationId`). Bounded: the client sends one id per upload.
fn cancellations() -> &'static Mutex<HashMap<(i64, String), Cancellation>> {
    static M: OnceLock<Mutex<HashMap<(i64, String), Cancellation>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

const MAX_CANCELLATIONS: usize = 4096;

/// `CancelAttachmentManager.OnCreateAttachment`: was the upload cancelled before it arrived?
fn on_create_attachment(account: i64, id: &str) -> bool {
    let mut m = cancellations().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = m.get(&(account, id.to_owned())) {
        return c.requested;
    }
    if m.len() >= MAX_CANCELLATIONS {
        m.clear();
    }
    m.insert((account, id.to_owned()), Cancellation::default());
    false
}

/// `CancelAttachmentManager.CreateAttachmentCompleted`.
fn attachment_completed(account: i64, id: &str, attachment_id: Option<String>) {
    let mut m = cancellations().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = m.get_mut(&(account, id.to_owned())) {
        c.attachment_id = attachment_id;
    }
}

/// `CancelAttachment`: marks the upload cancelled; an attachment the upload already made is deleted and the answer says whether
/// that worked (`CancelAttachmentManager.CancelAttachment`).
async fn cancel_attachment(state: &AppState, acct: &Account, req: &Value) -> Answer {
    let id = req.get("cancellationId").and_then(Value::as_str).unwrap_or_default();
    if id.is_empty() {
        return Answer::Fault("ArgumentException", "The parameter cannot be null or empty.\r\nParameter name: cancellationId");
    }
    let attachment = {
        let mut m = cancellations().lock().unwrap_or_else(|e| e.into_inner());
        match m.get_mut(&(acct.id, id.to_owned())) {
            None => {
                if m.len() >= MAX_CANCELLATIONS {
                    m.clear();
                }
                m.insert((acct.id, id.to_owned()), Cancellation { requested: true, attachment_id: None });
                return Answer::Json(json!(true));
            }
            Some(c) => {
                c.requested = true;
                c.attachment_id.clone()
            }
        }
    };
    let Some(attachment) = attachment else { return Answer::Json(json!(true)) };
    let delete = json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"AttachmentIds": [{"__type": "RequestAttachmentId:#Exchange", "Id": attachment}]}});
    let ok = match service::run_ews(state, acct, "DeleteAttachment", &delete).await {
        Ok(v) => v.pointer("/Body/ResponseMessages/Items/0/ResponseClass") == Some(&json!("Success")),
        Err(_) => false,
    };
    Answer::Json(json!(ok))
}

/// `CreateAttachmentFromLocalFile`: the request is a `CreateAttachmentJsonRequest` in `X-OWA-UrlPostData` and the file is the
/// body of the HTTP request (`AttachmentUtilities.GetFileStreamFromHttpRequest`); the call then is a `CreateAttachment` whose
/// file attachment has that stream as its content. An upload cancelled before it arrived answers `IsCancelled`.
pub(crate) async fn create_attachment_from_local_file(state: &AppState, acct: &Account, mut req: Value, file: Option<&[u8]>) -> Result<Value, (String, String)> {
    let cancellation = req.pointer("/Body/CancellationId").and_then(Value::as_str).filter(|c| !c.is_empty()).map(str::to_owned);
    if let Some(c) = &cancellation
        && on_create_attachment(acct.id, c)
    {
        return Ok(json!({"Header": {"ServerVersionInfo": service::server_version_info()}, "Body": {"__type": "CreateAttachmentResponse:#Exchange", "ResponseMessages": {"Items": [{
            "__type": "AttachmentInfoResponseMessage:#Exchange", "MessageText": null, "ResponseCode": "NoError", "ResponseClass": "Success",
            "DescriptiveLinkKey": 0, "MessageXml": null, "Attachments": [null], "IsCancelled": true}]}}}));
    }
    let total = req.pointer("/Body/TotalSlices").and_then(Value::as_i64).unwrap_or(0);
    let mut assembled: Option<Vec<u8>> = None;
    if total > 1 {
        // `CreateAttachmentFromLocalFile.CreateAttachment`: more than one slice goes to `CreateAttachmentFromLocalFileBySlice`.
        match slice_step(acct.id, &req, file.unwrap_or_default(), total) {
            Err(e) => {
                if let Some(c) = &cancellation {
                    cancel_forget(acct.id, c);
                }
                return Err(e);
            }
            Ok(Slice::Pending(response)) => return Ok(response),
            Ok(Slice::Complete(bytes)) => assembled = Some(bytes),
        }
    }
    if let Some(body) = req.get_mut("Body").and_then(Value::as_object_mut) {
        body.remove("SliceNumber");
        body.remove("TotalSlices");
    }
    let bytes = assembled.as_deref().or(file);
    if let Some(bytes) = bytes
        && let Some(att) = req.pointer_mut("/Body/Attachments/0").and_then(Value::as_object_mut)
    {
        att.remove("AttachmentId");
        att.insert("Content".into(), Value::String(B64.encode(bytes)));
    }
    let answer = service::run_ews(state, acct, "CreateAttachment", &req).await?;
    if let Some(c) = &cancellation {
        let id = answer.pointer("/Body/ResponseMessages/Items/0/Attachments/0/AttachmentId/Id").and_then(Value::as_str).map(str::to_owned);
        attachment_completed(acct.id, c, id);
    }
    Ok(answer)
}

/// The slices of one upload so far (`ClassicSlicedAttachmentManager` keeps them in a temporary `IPM.Note.SlicedAttachments` item;
/// exmail keeps the bytes of the upload in memory, bounded).
struct Sliced {
    data: Vec<u8>,
    next: i64,
    total: i64,
}

/// Bounds on the upload assembly: slices per file, bytes per file, uploads in flight per mailbox.
const MAX_SLICES: i64 = 1024;
const MAX_SLICED_BYTES: usize = 150 * 1024 * 1024;
const MAX_SLICED_UPLOADS: usize = 16;

fn slices() -> &'static Mutex<HashMap<(i64, String), Sliced>> {
    static M: OnceLock<Mutex<HashMap<(i64, String), Sliced>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

enum Slice {
    /// A slice that is not the last: the answer names the upload the next slice continues.
    Pending(Value),
    /// The last slice arrived: the whole file.
    Complete(Vec<u8>),
}

/// `OnError` / `RemoveClassicSlicedAttachment`: the temporary item of the failed or cancelled upload goes away.
fn cancel_forget(account: i64, cancellation: &str) {
    let prefix = format!("{cancellation}|");
    slices().lock().unwrap_or_else(|e| e.into_inner()).retain(|(a, k), _| !(*a == account && k.starts_with(&prefix)));
}

fn bad_slice(msg: &str) -> (String, String) {
    ("ErrorInvalidArgument".into(), msg.into())
}

/// One slice of `CreateAttachmentFromLocalFileBySlice.CreateAttachment`: slice 0 starts a temporary store for the upload, the
/// next slices name it by the id of the attachment the previous answer gave (`GetParentItemId(request.Attachments[0].AttachmentId)`),
/// and the last slice (`SliceNumber == TotalSlices - 1`) merges the slices, in the order they came, into the one attachment of
/// the original parent item (`FinishCreateAttachmentBySlice`).
fn slice_step(account: i64, req: &Value, bytes: &[u8], total: i64) -> Result<Slice, (String, String)> {
    let number = req.pointer("/Body/SliceNumber").and_then(Value::as_i64).unwrap_or(0);
    if !(1..=MAX_SLICES).contains(&total) || !(0..total).contains(&number) {
        return Err(bad_slice("The slice number or the number of slices is out of range."));
    }
    let given = req.pointer("/Body/Attachments/0/AttachmentId/Id").and_then(Value::as_str).filter(|s| !s.is_empty());
    let cancellation = req.pointer("/Body/CancellationId").and_then(Value::as_str).unwrap_or_default();
    let key = match (number, given) {
        (0, _) => format!("{cancellation}|{}", uuid::Uuid::new_v4().simple()),
        (_, Some(id)) => id.to_owned(),
        (_, None) => return Err(bad_slice("The attachment id of the previous slice is required.")),
    };
    let mut m = slices().lock().unwrap_or_else(|e| e.into_inner());
    if number == 0 {
        if m.keys().filter(|(a, _)| *a == account).count() >= MAX_SLICED_UPLOADS {
            return Err(bad_slice("Too many uploads are in progress."));
        }
        m.insert((account, key.clone()), Sliced { data: Vec::new(), next: 0, total });
    }
    let Some(up) = m.get_mut(&(account, key.clone())) else { return Err(bad_slice("The upload is not in progress.")) };
    if up.next != number || up.total != total || up.data.len() + bytes.len() > MAX_SLICED_BYTES {
        m.remove(&(account, key));
        return Err(bad_slice("The slice is out of order or the attachment is too large."));
    }
    up.data.extend_from_slice(bytes);
    up.next += 1;
    if number == total - 1 {
        return Ok(Slice::Complete(m.remove(&(account, key)).map(|u| u.data).unwrap_or_default()));
    }
    let att = req.pointer("/Body/Attachments/0").cloned().unwrap_or(Value::Null);
    let shown = json!({"__type": "FileAttachment:#Exchange", "AttachmentId": {"__type": "AttachmentIdType:#Exchange", "Id": key},
        "Name": att["Name"], "ContentType": att["ContentType"], "Size": up.data.len()});
    Ok(Slice::Pending(json!({"Header": {"ServerVersionInfo": service::server_version_info()}, "Body": {"__type": "CreateAttachmentResponse:#Exchange", "ResponseMessages": {"Items": [{
        "__type": "AttachmentInfoResponseMessage:#Exchange", "MessageText": null, "ResponseCode": "NoError", "ResponseClass": "Success",
        "DescriptiveLinkKey": 0, "MessageXml": null, "Attachments": [shown]}]}}})))
}

/// `CreateResendDraft`: "Send again" on a non-delivery report. The message the report returns becomes a draft in the given folder
/// whose recipients are the ones that failed; the answer is the id of the draft, the empty string when the report cannot be sent
/// again (`ReportMessage.IsSendAgainAllowed`) or anything goes wrong (`catch (Exception) { return string.Empty; }`).
async fn create_resend_draft(state: &AppState, acct: &Account, req: &Value) -> Answer {
    let ids = ex_ews::EwsIds::new(acct);
    // The constructor converts both ids outside the `try`: a missing or malformed id is a fault.
    let ndr = req.get("ndrMessageId").and_then(Value::as_str).filter(|s| !s.is_empty());
    let folder = req.get("draftsFolderId").and_then(Value::as_str).filter(|s| !s.is_empty());
    let (Some(ndr), Some(folder)) = (ndr, folder) else { return null_argument(if ndr.is_none() { "ndrMessageId" } else { "draftsFolderId" }) };
    let (Some(ndr), Some(folder)) = (ids.item_store_id(ndr), ids.folder_store_id(folder)) else {
        return Answer::Fault("ServiceResponseException", "Id must be non-empty.");
    };
    Answer::Json(Value::String(resend_draft(state, acct, ndr, folder).await.unwrap_or_default()))
}

async fn resend_draft(state: &AppState, acct: &Account, ndr: i64, folder: i64) -> Option<String> {
    let item = state.store.item(acct.id, ndr).await.ok()?;
    let raw = state.store.item_content(&item).await.ok()?;
    // `ObjectClass.IsReport(class, "NDR")`: the class a delivery report is promoted to; exmail stores the message as it came,
    // so the class is read from the MIME (`report-type=delivery-status`) as well.
    let class = item.item_class.to_ascii_lowercase();
    let delivery_report = header_value(&raw, "content-type").is_some_and(|c| c.to_ascii_lowercase().contains("report-type=delivery-status"));
    if !(delivery_report || class.starts_with("report.") && class.ends_with(".ndr")) {
        return None;
    }
    let (original, failed) = returned_message(&raw)?;
    state.store.folder(acct.id, folder).await.ok()?;
    let draft = resend_message(&original, &failed);
    let created = state.store.append_message(acct.id, folder, &draft, Flags::DRAFT, &[], None).await.ok()?;
    Some(ex_ews::EwsIds::new(acct).item(created.id))
}

/// The `message/rfc822` part of a `multipart/report` (the message the report returns) and the addresses of the report's
/// `Final-Recipient` fields (its recipients, the ones the delivery failed for). `None` for a report that returned headers only.
fn returned_message(raw: &[u8]) -> Option<(Vec<u8>, Vec<String>)> {
    let content_type = header_value(raw, "content-type")?;
    let lower = content_type.to_ascii_lowercase();
    let at = lower.find("boundary=")? + "boundary=".len();
    let value = content_type[at..].trim_start();
    let boundary = match value.strip_prefix('"') {
        Some(q) => q.split('"').next()?,
        None => value.split([';', ' ', '\t']).next()?,
    };
    if boundary.is_empty() {
        return None;
    }
    let (_, body_at) = header_block(raw);
    let text = String::from_utf8_lossy(&raw[body_at.min(raw.len())..]);
    let delimiter = format!("--{boundary}");
    let mut original = None;
    let mut failed = Vec::new();
    for part in text.split(delimiter.as_str()).skip(1) {
        // The part after the closing delimiter (`--`) is the epilogue.
        if part.starts_with("--") {
            break;
        }
        let part = part.strip_prefix("\r\n").or_else(|| part.strip_prefix('\n')).unwrap_or(part);
        let (_, body_start) = header_block(part.as_bytes());
        let kind = header_value(part.as_bytes(), "content-type").unwrap_or_default().to_ascii_lowercase();
        let content = &part[body_start.min(part.len())..];
        if kind.starts_with("message/rfc822") && original.is_none() {
            original = Some(content.trim_end_matches(['\r', '\n']).to_owned() + "\r\n");
        } else if kind.starts_with("message/delivery-status") {
            for line in content.lines() {
                if let Some((name, v)) = line.split_once(':')
                    && name.trim().eq_ignore_ascii_case("final-recipient")
                    && let Some((_, addr)) = v.split_once(';')
                    && !addr.trim().is_empty()
                {
                    failed.push(addr.trim().to_owned());
                }
            }
        }
    }
    original.map(|o| (o.into_bytes(), failed))
}

/// The draft: the returned message with the failed recipients as its recipients (the others were delivered, `Submitted` in
/// Exchange's model; a header cannot say so, so they are left out) and a message id of its own (`SetResendItem`).
fn resend_message(original: &[u8], failed: &[String]) -> Vec<u8> {
    let mut raw = original.to_vec();
    let id = header_value(&raw, "message-id").unwrap_or_default();
    let fresh = uuid::Uuid::new_v4().simple().to_string();
    let message_id = match id.strip_prefix('<') {
        Some(rest) => format!("<{fresh}{rest}"),
        None => format!("{id}{fresh}"),
    };
    // `SetResendItem`: the copy keeps every recipient of the returned message (To, Cc and Bcc, `Submitted = true`) and adds the
    // report's recipients (`Recipients.Add(participant)`, a To recipient, `Submitted = false`). A header cannot carry `Submitted`.
    raw = remove_header(&raw, "message-id");
    let have: String = ["to", "cc", "bcc"].iter().filter_map(|h| header_value(&raw, h)).collect::<Vec<_>>().join(",").to_ascii_lowercase();
    let added: Vec<&String> = failed.iter().filter(|a| !have.contains(&a.to_ascii_lowercase())).collect();
    let mut out = Vec::with_capacity(raw.len() + 128);
    if !added.is_empty() {
        let list: Vec<&str> = added.iter().map(|a| a.as_str()).collect();
        match header_value(&raw, "to") {
            Some(to) => {
                raw = remove_header(&raw, "to");
                out.extend_from_slice(format!("To: {to}, {}\r\n", list.join(", ")).as_bytes());
            }
            None => out.extend_from_slice(format!("To: {}\r\n", list.join(", ")).as_bytes()),
        }
    }
    out.extend_from_slice(format!("Message-ID: {message_id}\r\n").as_bytes());
    out.extend_from_slice(&raw);
    out
}

/// Offset of the body (after the blank line that ends the header block) and the length of the header block.
fn header_block(raw: &[u8]) -> (usize, usize) {
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\n' {
            return (i, i + 1);
        }
        if raw[i] == b'\r' && raw.get(i + 1) == Some(&b'\n') {
            return (i, i + 2);
        }
        match raw[i..].iter().position(|&b| b == b'\n') {
            Some(p) => i += p + 1,
            None => return (raw.len(), raw.len()),
        }
    }
    (raw.len(), raw.len())
}

/// The unfolded value of the first header called `name`.
fn header_value(raw: &[u8], name: &str) -> Option<String> {
    let (end, _) = header_block(raw);
    let text = String::from_utf8_lossy(&raw[..end]);
    let mut found: Option<String> = None;
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.starts_with([' ', '\t']) {
            if let Some(v) = found.as_mut() {
                v.push(' ');
                v.push_str(line.trim());
            }
        } else if found.is_some() {
            break;
        } else if let Some((n, v)) = line.split_once(':')
            && n.trim().eq_ignore_ascii_case(name)
        {
            found = Some(v.trim().to_owned());
        }
    }
    found
}

/// The message without the headers called `name` (and their folded continuation lines).
fn remove_header(raw: &[u8], name: &str) -> Vec<u8> {
    let (end, _) = header_block(raw);
    let prefix = format!("{}:", name.to_ascii_lowercase());
    let mut out = Vec::with_capacity(raw.len());
    let mut skipping = false;
    for line in raw[..end].split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b" ") || line.starts_with(b"\t") {
            if !skipping {
                out.extend_from_slice(line);
            }
            continue;
        }
        let head: Vec<u8> = line.iter().take(prefix.len()).map(u8::to_ascii_lowercase).collect();
        skipping = head == prefix.as_bytes();
        if !skipping {
            out.extend_from_slice(line);
        }
    }
    out.extend_from_slice(&raw[end..]);
    out
}
