//! `ApplyBulkItemAction` and `ApplyGroupedItemAction` of OWA's `service.svc`: the actions on all the messages of one sender
//! (sweep: move all but the newest N or older than N days, categorize, classify as Focused or Other) and on all the messages
//! of a group row (delete, set read state).
//!

use crate::{Req, actions::Answer, icsmsg::{batch, message}};
use chrono::{Duration, Utc};
use ex_store::{Account, Flags, Item};
use serde_json::{Value, json};

/// `Folder.MoveAllItemsFromSender(..., keepN, ...)`: `keepN` is at most 20.
const MAX_KEEP_N: i64 = 20;

fn body_of(req: &Value) -> &Value {
    if req.get("Body").is_some_and(Value::is_object) { &req["Body"] } else { req }
}

/// A `DataContract` enum member of the request: DataContractJsonSerializer writes the number, the client may send the name.
fn enum_of(v: &Value, names: &[&str]) -> Option<usize> {
    match v {
        Value::Number(n) => n.as_u64().map(|n| n as usize).filter(|n| *n < names.len()),
        Value::String(s) => names.iter().position(|n| n == s).or_else(|| s.parse::<usize>().ok().filter(|n| *n < names.len())),
        _ => None,
    }
}

/// The first address of a stored `From` summary (`Item::from_addr`, comma or semicolon separated).
fn first_address(s: &str) -> &str {
    s.split([',', ';']).next().unwrap_or_default().trim()
}

fn id_of(v: &Value) -> Option<&str> {
    v.get("Id").and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// `SmtpAddress.IsValidSmtpAddress`, as far as exmail checks addresses elsewhere in OWA.
fn valid_smtp(a: &str) -> bool {
    match a.split_once('@') {
        Some((l, d)) => !l.is_empty() && !d.is_empty() && !d.contains('@') && !a.chars().any(|c| c.is_whitespace() || c.is_control()),
        None => false,
    }
}

/// `ErrorInvalidRequestException` as a whole-call fault (the request failed validation before the command ran).
fn invalid_request(text: &str) -> Answer {
    Answer::FaultOwned("ErrorInvalidRequestException", text.to_owned())
}

fn invalid_argument(text: &str) -> Answer {
    Answer::FaultOwned("ErrorInvalidArgumentException", text.to_owned())
}

fn single_error(typ: &str, resp: &str, code: &str, text: &str) -> Answer {
    batch(resp, vec![message(typ, code, "Error", Some(text), vec![])])
}

// ------------------------------------------------------------------------------------------------ ApplyBulkItemAction

/// The sender's messages of a folder, newest first (`SortByOptionForSweep`: sender ascending, received time descending).
async fn from_sender(r: &Req, acct: &Account, folder: i64, sender: &str) -> Vec<Item> {
    let mut items: Vec<Item> = r
        .state
        .store
        .items(acct.id, folder)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.flags.contains(Flags::ASSOCIATED) && first_address(&i.from_addr).eq_ignore_ascii_case(sender))
        .collect();
    items.sort_by(|a, b| b.received_at.cmp(&a.received_at).then(b.id.cmp(&a.id)));
    items
}

/// `ApplyBulkItemAction`: one result message per address; a failure of the request's folders is one error message.
/// Boxed here so the caller's frame holds a pointer, not this command's whole future (`calendar_calls_fit_in_a_small_stack`).
pub async fn apply_bulk_item_action(r: &Req, acct: &Account, req: &Value) -> Answer {
    Box::pin(apply_bulk_item_action_inner(r, acct, req)).await
}

async fn apply_bulk_item_action_inner(r: &Req, acct: &Account, req: &Value) -> Answer {
    const RESP: &str = "ApplyBulkItemActionResponse";
    const MSG: &str = "ApplyBulkItemActionResponseMessage";
    let b = body_of(req);
    // `ApplyBulkItemActionRequest.Validate`.
    let (Some(src), Some(addresses)) = (id_of(&b["SourceFolderId"]), b["EmailAddresses"].as_array()) else { return invalid_request("Folder Id is invalid.") };
    for a in addresses {
        if !a["EmailAddress"].as_str().is_some_and(valid_smtp) {
            return Answer::Fault("ErrorInvalidSmtpAddressException", "The SMTP address format is invalid.");
        }
    }
    let Some(action) = enum_of(&b["ActionType"], &["Move", "Categorize", "Block", "MoveToFocusedOther"]) else {
        return invalid_request("The bulk action type is not valid.");
    };
    let update = &b["ItemPropertyToUpdate"]["Item"];
    let (mut dest, mut keep_n, mut by_days) = (None, 0, false);
    let mut categories: Vec<String> = Vec::new();
    match action {
        0 => {
            let Some(d) = id_of(&b["DestinationFolderId"]) else { return invalid_request("Folder Id is invalid.") };
            let Some(count_type) = enum_of(&b["CountType"], &["Days", "Items"]) else { return invalid_request("The keepNType value for sweep action is not valid.") };
            keep_n = b["KeepNCount"].as_i64().unwrap_or(0);
            if !(0..=MAX_KEEP_N).contains(&keep_n) {
                return invalid_request("The keepN value for sweep action is not valid.");
            }
            dest = Some(d);
            by_days = count_type == 0;
        }
        1 => {
            let list = update["Categories"].as_array().filter(|c| update.is_object() && !c.is_empty());
            let Some(list) = list else { return invalid_argument("The request is invalid.") };
            if list.iter().any(|c| c.as_str().is_none_or(str::is_empty)) {
                return invalid_argument("The request is invalid.");
            }
            categories = list.iter().filter_map(|c| c.as_str().map(str::to_owned)).collect();
        }
        3 => {
            if !update.is_object() {
                return invalid_argument("The request is invalid.");
            }
        }
        _ => return invalid_request("The bulk action type is not valid."),
    }

    // `PreExecuteCommand`.
    let ids = ex_ews::EwsIds::new(acct);
    let st = &r.state.store;
    let mut dest_folder = None;
    if let Some(d) = dest {
        let found = match ids.folder_store_id(d) {
            Some(f) => st.folder(acct.id, f).await.ok(),
            None => None,
        };
        match found {
            Some(f) => dest_folder = Some(f.id),
            None if ids.folder_store_id(d).is_none() => return single_error(MSG, RESP, "ErrorInvalidIdMalformed", "Id is malformed."),
            None => return single_error(MSG, RESP, "ErrorToFolderNotFound", "The specified target folder could not be found."),
        }
    }
    let Some(source) = (match ids.folder_store_id(src) {
        Some(f) => st.folder(acct.id, f).await.ok(),
        None => None,
    }) else {
        return single_error(MSG, RESP, "ErrorFolderNotFound", "The specified folder could not be found in the store.");
    };
    // `InferenceClassificationConverter`: only Focused and Other exist; an absent member is Focused.
    let classification = match action {
        3 => match update["InferenceClassification"].as_str() {
            None => Some(0),
            Some("Focused") => Some(0),
            Some("Other") => Some(1),
            Some(_) => None,
        },
        _ => None,
    };

    let mut out = Vec::new();
    for a in addresses {
        let sender = a["EmailAddress"].as_str().unwrap_or_default().to_ascii_lowercase();
        let items = from_sender(r, acct, source.id, &sender).await;
        let mut done = 0usize;
        let mut failed: Option<(&str, &str)> = None;
        match action {
            0 => {
                // `MoveAllItemsFromSender`: all but the newest `keepN`, or the ones received before `now - keepN days`.
                let cutoff = Utc::now() - Duration::days(keep_n);
                let picked: Vec<&Item> = if by_days { items.iter().filter(|i| i.received_at < cutoff).collect() } else { items.iter().skip(keep_n as usize).collect() };
                let dest = dest_folder.unwrap_or(source.id);
                for i in picked {
                    match st.move_item(acct.id, i.id, dest).await {
                        Ok(_) => done += 1,
                        Err(_) => {
                            failed = Some(("ErrorMoveCopyFailed", "The move or copy operation failed."));
                            break;
                        }
                    }
                }
            }
            1 => {
                // `SweepCategorizeHelper.AddOrRemoveCategoriesForItems`: the categories the item lacks are added.
                for i in &items {
                    let mut kw = i.keywords.clone();
                    for c in &categories {
                        if !kw.iter().any(|k| k.eq_ignore_ascii_case(c)) {
                            kw.push(c.clone());
                        }
                    }
                    match st.set_flags(acct.id, i.id, i.flags, Some(&kw)).await {
                        Ok(_) => done += 1,
                        Err(_) => {
                            failed = Some(("ErrorInternalServerError", "An internal server error occurred. The operation failed."));
                            break;
                        }
                    }
                }
            }
            _ => {
                // `MoveAllItemsFromSenderToFocusedOther` -> `MessageActionManager.SetInferenceClassification`.
                let Some(class) = classification else {
                    out.push(message(MSG, "ErrorClassificationConversion", "Error", Some(&format!("InferenceClassification conversion of {} failed.", update["InferenceClassification"].as_str().unwrap_or_default())), vec![]));
                    continue;
                };
                for i in &items {
                    let mut props = i.props.clone();
                    if let Some(o) = props.as_object_mut() {
                        o.insert("InferenceClassification".into(), json!(class));
                    }
                    match st.update_props(acct.id, i.id, &i.subject, &props).await {
                        Ok(_) => done += 1,
                        Err(_) => {
                            failed = Some(("ErrorClassificationConversion", "InferenceClassification conversion failed."));
                            break;
                        }
                    }
                }
            }
        }
        out.push(match failed {
            Some((code, text)) => message(MSG, code, "Error", Some(text), vec![]),
            // `NumberOfItemsProcessed` has `EmitDefaultValue = false`.
            None if done == 0 => message(MSG, "NoError", "Success", None, vec![]),
            None => message(MSG, "NoError", "Success", None, vec![("NumberOfItemsProcessed", json!(done))]),
        });
    }
    batch(RESP, out)
}

// ------------------------------------------------------------------------------------------------ ApplyGroupedItemAction

/// The string a grouping property gives for an item (`SearchSchemaMap` paths that are strings in the store).
fn group_value(path: &str, item: &Item) -> Option<String> {
    Some(match path.to_ascii_lowercase().as_str() {
        "item:subject" | "subject" => item.subject.clone(),
        "item:itemclass" | "itemclass" => item.item_class.clone(),
        "message:from" | "from" | "message:sender" | "sender" => first_address(&item.from_addr).to_owned(),
        "item:conversationtopic" | "conversationtopic" => ex_store::conversation::topic(&item.subject),
        "item:internetmessageid" | "internetmessageid" => item.message_id.as_deref().map(|m| format!("<{}>", m.trim_matches(['<', '>'])))?,
        _ => return None,
    })
}

fn supported_group_path(path: &str) -> bool {
    let probe = Item {
        id: 0,
        account_id: 0,
        folder_id: 0,
        uid: 0,
        item_class: String::new(),
        subject: String::new(),
        from_addr: String::new(),
        to_addrs: String::new(),
        message_id: Some(String::new()),
        sent_at: None,
        received_at: Utc::now(),
        size: 0,
        flags: Flags(0),
        keywords: Vec::new(),
        blob: None,
        props: Value::Null,
        modseq: 0,
        created_modseq: 0,
        conv_id: None,
        conv_index: None,
    };
    group_value(path, &probe).is_some()
}

/// The `FieldURI` of a `PropertyUri` member (`item:Subject`, or the bare name OWA writes).
fn property_path(v: &Value) -> Option<String> {
    v.get("FieldURI").and_then(Value::as_str).map(str::to_owned)
}

/// `ApplyGroupedItemAction`: for each group value the messages of the folder whose grouping property equals it.
/// Boxed here so the caller's frame holds a pointer, not this command's whole future (`calendar_calls_fit_in_a_small_stack`).
pub async fn apply_grouped_item_action(r: &Req, acct: &Account, req: &Value) -> Answer {
    Box::pin(apply_grouped_item_action_inner(r, acct, req)).await
}

async fn apply_grouped_item_action_inner(r: &Req, acct: &Account, req: &Value) -> Answer {
    const RESP: &str = "ApplyGroupedItemActionResponse";
    const MSG: &str = "ApplyGroupedItemActionResponseMessage";
    let b = body_of(req);
    // The constructor: `ThrowIfNullOrEmpty` / `ThrowIfNull` of the request members.
    let null_or_empty = |name: &str, empty: bool| {
        Answer::FaultOwned(
            if empty { "ArgumentException" } else { "ArgumentNullException" },
            format!("[ApplyGroupedItemAction::Constructor] {name} is {}.\r\nParameter name: {name}", if empty { "empty" } else { "null" }),
        )
    };
    let Some(values) = b["GroupValues"].as_array() else { return null_or_empty("request.GroupValues", false) };
    if values.is_empty() {
        return null_or_empty("request.GroupValues", true);
    }
    if !b["ParentFolderId"].is_object() {
        return null_or_empty("request.ParentFolderId", false);
    }
    if !b["ParentFolderId"]["BaseFolderId"].is_object() {
        return null_or_empty("request.ParentFolderId.BaseFolderId.", false);
    }
    if !b["GroupAction"].is_object() {
        return null_or_empty("GroupAction", false);
    }
    let ids = ex_ews::EwsIds::new(acct);
    let st = &r.state.store;
    let base = &b["ParentFolderId"]["BaseFolderId"];
    let folder = if let Some(name) = base["Id"].as_str().filter(|_| base["__type"].as_str().is_some_and(|t| t.starts_with("DistinguishedFolderId"))) {
        let role = ex_store::FolderRole::parse(name);
        match role {
            Some(role) => st.folder_by_role(acct.id, role).await.ok(),
            None => None,
        }
    } else {
        match id_of(base).and_then(|i| ids.folder_store_id(i)) {
            Some(f) => st.folder(acct.id, f).await.ok(),
            None => return Answer::Fault("ErrorInvalidIdMalformedException", "Id must be non-empty."),
        }
    };
    let Some(path) = property_path(&b["GroupByProperty"]).filter(|p| supported_group_path(p)) else {
        return Answer::Fault("ErrorUnsupportedPathForSortGroupException", "The property can not be used for sorting or grouping results.");
    };
    let ga = &b["GroupAction"];
    let Some(action) = ga["Action"].as_str().and_then(|a| ["Delete", "SetReadState"].iter().position(|n| *n == a).or_else(|| a.parse::<usize>().ok().filter(|n| *n < 2))) else {
        return Answer::Fault("ArgumentException", "Requested value was not found.");
    };
    let mark_read = ga["IsRead"].as_bool().unwrap_or(true);
    let dispose = match ga["DeleteType"].as_str() {
        None => "MoveToDeletedItems",
        Some(t @ ("HardDelete" | "SoftDelete" | "MoveToDeletedItems")) => t,
        Some(_) => return Answer::Fault("ArgumentException", "Requested value was not found."),
    };
    let suppress = ga["SuppressReadReceipts"].as_bool().unwrap_or(true);
    let Some(folder) = folder else {
        return single_error(MSG, RESP, "ErrorFolderNotFound", "The specified folder could not be found in the store.");
    };

    let all: Vec<Item> = st.items(acct.id, folder.id).await.unwrap_or_default().into_iter().filter(|i| !i.flags.contains(Flags::ASSOCIATED)).collect();
    let deleted = st.folder_by_role(acct.id, ex_store::FolderRole::DeletedItems).await.ok().map(|f| f.id);
    let mut out = Vec::new();
    for v in values {
        let value = v.as_str().unwrap_or_default();
        // `ExecuteActionOnAllMatchingItems`: the rows of the group, newest first, in batches of 200.
        let mut group: Vec<&Item> = all.iter().filter(|i| group_value(&path, i).as_deref() == Some(value)).collect();
        group.sort_by(|a, b| b.received_at.cmp(&a.received_at).then(b.id.cmp(&a.id)));
        let mut moved: Vec<Value> = Vec::new();
        let mut ok = true;
        for (n, chunk) in group.chunks(200).enumerate() {
            match action {
                0 => {
                    for i in chunk {
                        let res = match dispose {
                            // `DeleteItemFlags.HardDelete` destroys the item, `SoftDelete` keeps it in Recoverable Items.
                            "HardDelete" => st.purge_item(acct.id, i.id).await.map(|()| None),
                            "SoftDelete" => st.delete_item(acct.id, i.id).await.map(|()| None),
                            _ => match deleted {
                                Some(d) if i.folder_id == d => Ok(None),
                                Some(d) => st.move_item(acct.id, i.id, d).await.map(Some),
                                None => Err(ex_store::Error::NotFound),
                            },
                        };
                        match res {
                            // `GetMovedItemIds`: the new ids of the first group result only.
                            Ok(Some(m)) if n == 0 => moved.push(json!({"__type": "ItemId:#Exchange", "Id": ids.item_of(&m)})),
                            Ok(_) => {}
                            Err(_) => ok = false,
                        }
                    }
                }
                _ => {
                    for i in chunk {
                        if mark_read {
                            if !suppress && i.flags.contains(Flags::READ_RECEIPT_PENDING) {
                                let _ = ex_smtp::receipts::send_read_receipt(&r.state, acct.id, i).await;
                            }
                            let now = st.item(acct.id, i.id).await.map(|n| n.flags).unwrap_or(i.flags);
                            ok &= st.set_flags(acct.id, i.id, now.with(Flags::SEEN), None).await.is_ok();
                        } else {
                            ok &= st.set_flags(acct.id, i.id, i.flags.without(Flags::SEEN), None).await.is_ok();
                        }
                    }
                }
            }
        }
        out.push(if ok {
            // `MovedItemIds` has `EmitDefaultValue = false`.
            if moved.is_empty() { message(MSG, "NoError", "Success", None, vec![]) } else { message(MSG, "NoError", "Success", None, vec![("MovedItemIds", Value::Array(moved))]) }
        } else {
            message(MSG, "ErrorApplyMessageActionFailed", "Error", Some("The message action could not be applied."), vec![])
        });
    }
    batch(RESP, out)
}

// ------------------------------------------------------------------------------------------------ InferenceClassification

/// Whether a `GetItem` / `FindItem` request asks for `item:InferenceClassification` (an additional property of the shape).
pub(crate) fn asks_for_inference_classification(action: &str, body: &Value) -> bool {
    matches!(action, "GetItem" | "FindItem")
        && body.pointer("/ItemShape/AdditionalProperties").and_then(Value::as_array).is_some_and(|p| p.iter().any(|p| p["FieldURI"] == "InferenceClassification"))
}

/// `InferenceClassificationProperty`: the item's `InferenceClassification` (`Focused` or `Other`) when the property is set on it.
/// Nothing sets it on its own on premises (the inference assistants are off); `MoveAllItemsFromSenderToFocusedOther` and
/// `UpdateItem` of the property do, and `ItemType.InferenceClassification` is `EmitDefaultValue = false`, so an item without it
/// has no member.
pub(crate) async fn render_inference_classification(state: &ex_http::AppState, acct: &Account, body: &mut Value) {
    fn collect(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(o) => match o.get("ItemId").and_then(|i| i["Id"].as_str()) {
                Some(id) => out.push(id.to_owned()),
                None => o.values().for_each(|c| collect(c, out)),
            },
            Value::Array(a) => a.iter().for_each(|c| collect(c, out)),
            _ => {}
        }
    }
    fn apply(v: &mut Value, classes: &std::collections::HashMap<String, &'static str>) {
        match v {
            Value::Object(o) => match o.get("ItemId").and_then(|i| i["Id"].as_str()).map(str::to_owned) {
                Some(id) => {
                    if let Some(c) = classes.get(&id) {
                        o.insert("InferenceClassification".into(), json!(c));
                    }
                }
                None => o.values_mut().for_each(|c| apply(c, classes)),
            },
            Value::Array(a) => a.iter_mut().for_each(|c| apply(c, classes)),
            _ => {}
        }
    }
    let ids = ex_ews::EwsIds::new(acct);
    let mut wanted = Vec::new();
    collect(body, &mut wanted);
    let mut classes = std::collections::HashMap::new();
    for id in wanted {
        let Some(store_id) = ids.item_store_id(&id) else { continue };
        let Ok(item) = state.store.item(acct.id, store_id).await else { continue };
        match item.props["InferenceClassification"].as_i64() {
            Some(0) => classes.insert(id, "Focused"),
            Some(1) => classes.insert(id, "Other"),
            _ => None,
        };
    }
    apply(body, &classes);
}
