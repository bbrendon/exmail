//! Conversation thread actions of OWA's `service.svc`: `ApplyConversationThreadAction`, `GetThreadedConversationItems`, and
//! the on-premises answer of `CreateAttachmentFromUri`.
//!
//! exmail's conversations have one thread each, so the thread is the whole
//! conversation and the existing EWS operations do the work.

use crate::{Req, actions::Answer};
use ex_store::Account;
use serde_json::{Value, json};

/// `ApplyConversationThreadAction`: the actions of `ApplyConversationAction` on the thread's messages. `ConversationThreadId`
/// is required (`ExtractIdsAndSession`: `ArgumentNullException("conversationThreadId")`); a thread is a whole conversation here.
pub async fn apply_conversation_thread_action(r: &Req, acct: &Account, req: &Value) -> Answer {
    let mut body = req["Body"].clone();
    if let Some(list) = body.get_mut("ConversationActions").and_then(Value::as_array_mut) {
        for a in list {
            if a["ConversationThreadId"].is_null() {
                return Answer::FaultOwned("ArgumentNullException", "Value cannot be null.\r\nParameter name: conversationThreadId".to_owned());
            }
            if let Some(o) = a.as_object_mut() {
                o.remove("ConversationThreadId");
            }
        }
    }
    let call = json!({"Header": req.get("Header").cloned().unwrap_or(Value::Null), "Body": body});
    match crate::service::run_ews(&r.state, acct, "ApplyConversationAction", &call).await {
        Ok(v) => Answer::Json(v),
        Err((code, text)) => Answer::FaultOwned("ServiceResponseException", format!("{code}: {text}")),
    }
}

/// `GetThreadedConversationItems`: `GetConversationItems` regrouped into threads, here one thread per conversation with the
/// aggregates `ConversationThreadType` carries.
pub async fn get_threaded_conversation_items(r: &Req, acct: &Account, req: &Value) -> Answer {
    let mut body = req["Body"].clone();
    if let Some(o) = body.as_object_mut() {
        // `GetThreadedConversationItems.MaxItemsToReturn`.
        o.insert("MaxItemsToReturn".into(), json!(100));
    }
    let call = json!({"Header": req.get("Header").cloned().unwrap_or(Value::Null), "Body": body});
    let mut v = match crate::service::run_ews(&r.state, acct, "GetConversationItems", &call).await {
        Ok(v) => v,
        Err((code, text)) => return Answer::FaultOwned("ServiceResponseException", format!("{code}: {text}")),
    };
    if let Some(items) = v.pointer_mut("/Body/ResponseMessages/Items").and_then(Value::as_array_mut) {
        for m in items {
            if let Some(c) = m.get("Conversation").cloned() {
                m["Conversation"] = threaded(&c);
            }
        }
    }
    Answer::Json(v)
}

fn threaded(c: &Value) -> Value {
    let nodes = c["ConversationNodes"].as_array().cloned().unwrap_or_default();
    let items: Vec<&Value> = nodes.iter().flat_map(|n| n["Items"].as_array().into_iter().flatten()).collect();
    let mut senders: Vec<Value> = Vec::new();
    for i in &items {
        let m = &i["From"]["Mailbox"];
        if !m.is_null() && !senders.contains(m) {
            senders.push(m.clone());
        }
    }
    let last = items.iter().filter_map(|i| i["DateTimeReceived"].as_str()).max().map(str::to_owned);
    let thread = json!({
        "ThreadId": c["ConversationId"], "ConversationNodes": nodes, "TotalConversationNodesCount": nodes.len(),
        "LastDeliveryTime": last, "UniqueSenders": senders,
        "Preview": items.last().map_or(Value::Null, |i| i["Preview"].clone()),
        "GlobalHasAttachments": items.iter().any(|i| i["HasAttachments"] == true),
        "GlobalMessageCount": items.len(),
        "UnreadCount": items.iter().filter(|i| i["IsRead"] == false).count(),
        "GlobalItemIds": items.iter().map(|i| i["ItemId"].clone()).collect::<Vec<_>>(),
        "GlobalItemClasses": items.iter().map(|i| i["ItemClass"].clone()).collect::<Vec<_>>()});
    json!({"ConversationId": c["ConversationId"], "SyncState": c["SyncState"], "ConversationThreads": [thread], "TotalThreadCount": 1})
}

/// `CreateAttachmentFromUri`: the command's constructor throws `NotImplementedException` while the `CreateAttachmentFromUri`
/// flight of `LocationContext.settings.ini` is off, which it is in every build (`Enabled=false`: "Disabling
/// CreateAttachmentFromUri API"). Nothing is downloaded.
pub fn create_attachment_from_uri() -> Answer {
    Answer::Fault("NotImplementedException", "The method or operation is not implemented.")
}

/// `ConvertAttachmentToInline(ewsAttachmentId, itemId)`: the attachment gets a `ContentId` (a new GUID when it has none) and
/// `IsInline`; the answer is `{ContentId}` or, for a missing attachment / item, `{ErrorMessage}`. A malformed id is the fault
/// `OwaInvalidRequestException`. Both request members are required (`DataMember(IsRequired = true)`).
pub async fn convert_attachment_to_inline(r: &Req, acct: &Account, req: &Value) -> Answer {
    // The client posts `{requestObject: {ewsAttachmentId, itemId}}` (the operation's parameter name).
    let o = req.get("requestObject").filter(|v| v.is_object()).unwrap_or(req);
    let (Some(id), Some(_)) = (o["ewsAttachmentId"]["Id"].as_str(), o["itemId"].as_str()) else {
        return Answer::Fault("ArgumentNullException", "Value cannot be null.\r\nParameter name: requestObject");
    };
    match ex_ews::convert_attachment_to_inline(r.state.clone(), acct.clone(), id).await {
        ex_ews::ConvertAttachmentOutcome::Converted(cid) => Answer::Json(json!({"ContentId": cid, "ErrorMessage": null})),
        ex_ews::ConvertAttachmentOutcome::Failed(msg) => Answer::Json(json!({"ContentId": null, "ErrorMessage": msg})),
        ex_ews::ConvertAttachmentOutcome::Malformed(msg) => Answer::FaultOwned("OwaInvalidRequestException", msg),
        ex_ews::ConvertAttachmentOutcome::Fault(code, msg) => Answer::FaultOwned("ServiceResponseException", format!("{code}: {msg}")),
    }
}
