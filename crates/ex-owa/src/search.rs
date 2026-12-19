//! OWA's search calls (`Microsoft.Exchange.Services.Core.StartSearchSessionCommand`, `ExecuteSearchCommand`,
//! `GetSearchSuggestionsCommand`, `EndSearchSessionCommand`): the search box starts a session, asks for suggestions and executes
//! the query over the scope. exmail answers `ExecuteSearch` from the store through EWS: `FindConversation` (`MailConversations`)
//! or `FindItem` (`MailItems`, `MessageItems`) with the query string over every folder of the scope, merged newest first.
//! The answers have the shape the lab recorded (`analysis/live/owa-search-*.txt`).

use crate::service;
use ex_http::AppState;
use ex_store::Account;
use serde_json::{Value, json};
use std::collections::HashMap;

/// `ErrorInvalidArgumentException` as the lab answers it: no `SearchResults`, the message text and the code.
fn invalid_argument(text: String) -> Value {
    json!({"Header": header("V2017_07_11"), "Body": {"MessageText": text, "ResponseCode": "ErrorInvalidArgument", "ResponseClass": "Error"}})
}

fn header(version: &str) -> Value {
    json!({"ServerVersionInfo": {"MajorVersion": 15, "MinorVersion": 2, "MajorBuildNumber": 2562, "MinorBuildNumber": 57, "Version": version}})
}

const ZERO_GUID: &str = "00000000-0000-0000-0000-000000000000";

/// The `IdFormat` and `SearchSessionId` checks both commands make (`OneMailboxSearchUtil.IsValidIdFormat`, `CoreResources`).
fn check_id_format(body: &Value) -> Result<(), Value> {
    let f = body["IdFormat"].as_str().unwrap_or("EwsId");
    if f == "EwsId" || f == "HexEntryId" {
        return Ok(());
    }
    Err(invalid_argument(format!("The specified IdFormat '{f}' is not supported for this operation.")))
}

fn check_session_id(body: &Value) -> Result<(), Value> {
    let id = body["SearchSessionId"].as_str().unwrap_or(ZERO_GUID);
    match uuid::Uuid::parse_str(id) {
        Ok(g) if !g.is_nil() => Ok(()),
        _ => Err(invalid_argument(format!("The value specified for SessionId '{}' is invalid", if id.is_empty() { ZERO_GUID } else { id }))),
    }
}

fn check_scope(body: &Value) -> Result<(), Value> {
    if body["SearchScope"].as_array().is_none_or(Vec::is_empty) {
        return Err(invalid_argument("No search scope specified.".into()));
    }
    Ok(())
}

/// The server version the answer names: the lab answers a `V2016_06_15` request (the one OWA's search code sends,
/// `ExecuteSearchRequest` header) with `V2017_08_18` and the other versions with `V2017_07_11`.
fn with_version(req: &Value, mut v: Value) -> Value {
    let version = if req.pointer("/Header/RequestServerVersion").and_then(Value::as_str) == Some("V2016_06_15") { "V2017_08_18" } else { "V2017_07_11" };
    v["Header"] = header(version);
    v
}

/// `StartSearchSession`: validates (`StartSearchSessionCommand.ValidateRequest`); nothing to warm up, the answer is the bare success.
pub fn start_session(req: &Value) -> Value {
    let body = &req["Body"];
    let check = || -> Result<(), Value> {
        check_session_id(body)?;
        if body["WarmupOptions"].as_i64().unwrap_or(0) == 0 {
            return Err(invalid_argument("The specified WarmupOptions value 'None' is invalid. ".into()));
        }
        check_id_format(body)?;
        check_scope(body)
    };
    with_version(req, match check() {
        Ok(()) => session_ok(),
        Err(e) => e,
    })
}

/// `EndSearchSession`: the lab answers the bare success whatever the session.
pub fn end_session(req: &Value) -> Value {
    with_version(req, session_ok())
}

fn session_ok() -> Value {
    json!({"Header": header("V2017_07_11"), "Body": {"ResponseCode": "NoError", "ResponseClass": "Success"}})
}

/// `GetSearchSuggestions`: no suggestion source (the recorded lab answer for an unknown term).
pub fn suggestions(req: &Value) -> Value {
    with_version(req, json!({"Header": null, "Body": {"ResponseCode": "NoError", "ResponseClass": "Success",
        "SearchSuggestions": {"Suggestions": [], "TDSuggestionsBatchId": 1, "TDSuggestionsInstanceId": uuid::Uuid::new_v4().to_string()}}}))
}

fn folder_id(id: &str) -> Value {
    json!({"__type": "FolderId:#Exchange", "Id": id})
}

fn ews_header() -> Value {
    json!({"RequestServerVersion": "Exchange2013"})
}

/// [`ews_header`] with the `TimeZoneContext` of the search request: the times of the rows are in the request's time zone
/// (`CallContext.RequestTimeZone`).
fn zoned_header(req: &Value) -> Value {
    let mut h = ews_header();
    if let Some(tz) = req.pointer("/Header/TimeZoneContext").filter(|t| t.is_object()) {
        h["TimeZoneContext"] = tz.clone();
    }
    h
}

/// Every folder of the mailbox below the root as `(id, FolderClass)`.
async fn all_folders(state: &AppState, acct: &Account, parent: &Value) -> Vec<(String, String)> {
    let find = json!({"Header": ews_header(), "Body": {
        "FolderShape": {"BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "FolderClass"}]},
        "Traversal": "Deep", "ParentFolderIds": [parent],
        "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 10000}}});
    let Ok(v) = service::run_ews(state, acct, "FindFolder", &find).await else { return Vec::new() };
    v.pointer("/Body/ResponseMessages/Items/0/RootFolder/Folders")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|f| Some((f["FolderId"]["Id"].as_str()?.to_owned(), f["FolderClass"].as_str().unwrap_or("").to_owned())))
        .collect()
}

fn is_mail_class(class: &str) -> bool {
    class.is_empty() || class.starts_with("IPF.Note") || class.starts_with("IPF.Task")
}

/// The folders a scope names, as `FolderId`s or distinguished ids (`PrimaryMailboxSearchScope`): the mailbox root means every folder of
/// the mailbox, any other folder itself and, with `IsDeepTraversal`, what is below it.
async fn scope_folders(state: &AppState, acct: &Account, req: &Value) -> Result<Vec<Value>, Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for s in req["SearchScope"].as_array().into_iter().flatten() {
        let base = &s["FolderScope"]["BaseFolderId"];
        let is_dist = base["__type"].as_str().is_some_and(|t| t.starts_with("DistinguishedFolderId"));
        let is_root = is_dist && base["Id"] == "msgfolderroot";
        let deep = s["IsDeepTraversal"].as_bool().unwrap_or(false);
        let mut add = |v: Value| {
            if seen.insert(v.to_string()) {
                out.push(v);
            }
        };
        if is_root || deep {
            let parent = if is_root { json!({"__type": "DistinguishedFolderId:#Exchange", "Id": "msgfolderroot"}) } else { base.clone() };
            if !is_root {
                add(base.clone());
            }
            for (id, class) in all_folders(state, acct, &parent).await {
                if is_mail_class(&class) {
                    add(folder_id(&id));
                }
            }
        } else if base.is_object() {
            add(base.clone());
        }
    }
    Ok(out)
}

/// The id of a folder named by a distinguished id (`GetFolder`); a plain `FolderId` is its own.
async fn concrete_folder_id(state: &AppState, acct: &Account, folder: &Value) -> Option<String> {
    if folder["__type"].as_str().is_none_or(|t| !t.starts_with("DistinguishedFolderId")) {
        return folder["Id"].as_str().map(str::to_owned);
    }
    let get = json!({"Header": ews_header(), "Body": {"FolderShape": {"BaseShape": "IdOnly"}, "FolderIds": [folder]}});
    let v = service::run_ews(state, acct, "GetFolder", &get).await.ok()?;
    v.pointer("/Body/ResponseMessages/Items/0/Folders/0/FolderId/Id").and_then(Value::as_str).map(str::to_owned)
}

/// The kinds of result `ItemTypes` asks for (`ItemTypesFilter`, a flags enum written as `"MailItems, MailConversations"`).
#[derive(Clone, Copy, Default)]
struct ItemTypes {
    none: bool,
    items: bool,
    conversations: bool,
}

fn parse_item_types(v: &Value) -> ItemTypes {
    let mut t = ItemTypes::default();
    let mut any = false;
    for n in v.as_str().unwrap_or("None").split([',', ' ']).filter(|n| !n.is_empty()) {
        match n {
            "None" => {}
            "MailItems" | "MessageItems" => {
                t.items = true;
                any = true;
            }
            "MailConversations" => {
                t.conversations = true;
                any = true;
            }
            _ => any = true,
        }
    }
    t.none = !any;
    t
}

/// The OWA row properties of a message (`SearchMailItemResultsConverter` with the `Owa16` property set).
const ITEM_PROPERTIES: &[&str] = &[
    "ItemParentId", "ItemClass", "Subject", "Importance", "Sensitivity", "DateTimeReceived", "Size", "IsDraft", "DateTimeSent", "DateTimeCreated",
    "DisplayCc", "DisplayTo", "HasAttachments", "ItemLastModifiedTime", "ConversationId", "Preview", "IconIndex", "Sender", "ConversationIndex",
    "From", "IsRead",
];

fn sort_newest_first() -> Value {
    json!([{"__type": "SortResults:#Exchange", "Order": "Descending", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "DateTimeReceived"}}])
}

/// The matching messages of one folder, newest first.
async fn find_items(state: &AppState, acct: &Account, header: &Value, folder: &Value, query: &str) -> Result<Vec<Value>, Value> {
    let props: Vec<Value> = ITEM_PROPERTIES.iter().map(|n| json!({"__type": "PropertyUri:#Exchange", "FieldURI": n})).collect();
    let find = json!({"Header": header, "Body": {
        "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly", "AdditionalProperties": props},
        "Traversal": "Shallow", "QueryString": query, "ParentFolderIds": [folder],
        "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 1000},
        "SortOrder": sort_newest_first()}});
    let v = service::run_ews(state, acct, "FindItem", &find).await.map_err(|(code, text)| ews_error(&code, &text))?;
    let m = v.pointer("/Body/ResponseMessages/Items/0").cloned().unwrap_or(Value::Null);
    check_ews_message(&m)?;
    Ok(m.pointer("/RootFolder/Items").and_then(Value::as_array).cloned().unwrap_or_default())
}

/// A failure of the EWS call the search stands on, as the lab answers one (`ErrorInvalidIdMalformed` for a bad folder id).
fn ews_error(code: &str, text: &str) -> Value {
    json!({"Header": header("V2017_07_11"), "Body": {"MessageText": text, "ResponseCode": code, "ResponseClass": "Error"}})
}

fn check_ews_message(m: &Value) -> Result<(), Value> {
    if m["ResponseClass"] == "Error" {
        return Err(ews_error(m["ResponseCode"].as_str().unwrap_or("ErrorInternalServerError"), m["MessageText"].as_str().unwrap_or("")));
    }
    Ok(())
}

/// The matching conversations of one folder, newest first.
async fn find_conversations(state: &AppState, acct: &Account, header: &Value, folder: &Value, query: &str) -> Result<Vec<Value>, Value> {
    let find = json!({"Header": header, "Body": {
        "ConversationShape": {"__type": "ConversationResponseShape:#Exchange", "BaseShape": "IdOnly"},
        "ShapeName": "ConversationListView", "QueryString": query,
        "ParentFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": folder},
        "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 1000},
        "SortOrder": [{"__type": "SortResults:#Exchange", "Order": "Descending", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "ConversationLastDeliveryTime"}}]}});
    let v = service::run_ews(state, acct, "FindConversation", &find).await.map_err(|(code, text)| ews_error(&code, &text))?;
    check_ews_message(&v["Body"])?;
    Ok(v["Body"]["Conversations"].as_array().cloned().unwrap_or_default())
}

/// `ConvertId` of the folder ids between `EwsId` and `HexEntryId` (the `FolderRefinerId` of a row and of `folderid:` refiners).
async fn convert_ids(state: &AppState, acct: &Account, ids: &[String], from: &str, to: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return out;
    }
    let src: Vec<Value> =
        ids.iter().map(|i| json!({"__type": "AlternateId:#Exchange", "Format": from, "Id": i, "Mailbox": acct.primary_address})).collect();
    let req = json!({"Header": ews_header(), "Body": {"DestinationFormat": to, "SourceIds": src}});
    if let Ok(v) = service::run_ews(state, acct, "ConvertId", &req).await {
        let msgs = v.pointer("/Body/ResponseMessages/Items").and_then(Value::as_array).cloned().unwrap_or_default();
        for (i, m) in msgs.iter().enumerate() {
            if let (Some(src), Some(dst)) = (ids.get(i), m.pointer("/AlternateId/Id").and_then(Value::as_str)) {
                out.insert(src.clone(), dst.to_owned());
            }
        }
    }
    out
}

fn str_of<'a>(v: &'a Value, path: &str) -> &'a str {
    v.pointer(path).and_then(Value::as_str).unwrap_or("")
}

/// The sender address of a row (`From` of a message or of a conversation).
fn row_from(row: &Value) -> (String, String) {
    (str_of(row, "/From/Mailbox/EmailAddress").to_lowercase(), str_of(row, "/From/Mailbox/Name").to_owned())
}

/// The time a row is ordered by (its text carries the request's offset, so the instant is compared).
fn row_time(row: &Value) -> Option<chrono::DateTime<chrono::Utc>> {
    ["DateTimeReceived", "LastDeliveryTime"].iter().find_map(|k| row[*k].as_str()).and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|d| d.to_utc())
}

/// A refiner of the dynamic query (`DynamicRefinerQueryType.RefinerQuery`): `ShallowRefiner::SearchScope:from:"addr"`,
/// `...:hasattachment:true` or `...:folderid:<hex entry id>`.
enum Refine {
    From(String),
    Attachment(bool),
    Folder(String),
}

fn parse_refiners(req: &Value) -> Vec<Refine> {
    req["SearchRefiners"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let q = r["RefinerQuery"].as_str()?;
            let rest = q.strip_prefix("ShallowRefiner::SearchScope:")?;
            if let Some(a) = rest.strip_prefix("from:") {
                Some(Refine::From(a.trim_matches('"').to_lowercase()))
            } else if let Some(a) = rest.strip_prefix("hasattachment:") {
                Some(Refine::Attachment(a.eq_ignore_ascii_case("true")))
            } else {
                rest.strip_prefix("folderid:").map(|f| Refine::Folder(f.to_owned()))
            }
        })
        .collect()
}

/// `SearchRefiners` of the answer (`ShallowRefinersProvider`): the people, folders and attachment states of the found rows.
fn build_refiners(rows: &[Value], conversations: bool, max: usize, hex: &HashMap<String, String>) -> Vec<Value> {
    let wrap = |q: String| json!({"RefinerQuery": q, "TDRefinerId": 0});
    let mut people: Vec<(String, String, usize)> = Vec::new();
    let mut folders: Vec<(String, usize)> = Vec::new();
    let (mut with, mut without) = (0usize, 0usize);
    for r in rows {
        let (addr, name) = row_from(r);
        if !addr.is_empty() {
            match people.iter_mut().find(|p| p.0 == addr) {
                Some(p) => p.2 += 1,
                None => people.push((addr, name, 1)),
            }
        }
        let f = str_of(r, "/ParentFolderId/Id").to_owned();
        if !f.is_empty() {
            match folders.iter_mut().find(|p| p.0 == f) {
                Some(p) => p.1 += 1,
                None => folders.push((f, 1)),
            }
        }
        if r["HasAttachments"].as_bool().unwrap_or(false) {
            with += 1;
        } else {
            without += 1;
        }
    }
    people.sort_by_key(|p| std::cmp::Reverse(p.2));
    folders.sort_by_key(|p| std::cmp::Reverse(p.1));
    let people: Vec<Value> = people
        .into_iter()
        .take(max)
        .map(|(a, n, c)| {
            json!({"__type": "PeopleRefinerType:#Exchange", "Refiner": wrap(format!("ShallowRefiner::SearchScope:from:\"{a}\"")),
                "RefinerType": 2, "ResultCount": c, "DisplayName": n, "SmtpAddress": a})
        })
        .collect();
    let attach: Vec<Value> = [(false, without), (true, with)]
        .into_iter()
        .filter(|(_, c)| *c > 0)
        .map(|(h, c)| {
            json!({"__type": "AttachmentRefinerType:#Exchange", "Refiner": wrap(format!("ShallowRefiner::SearchScope:hasattachment:{h}")),
                "RefinerType": 4, "ResultCount": c, "HasAttachment": h})
        })
        .collect();
    let folders: Vec<Value> = folders
        .into_iter()
        .take(max)
        .map(|(f, c)| {
            let h = hex.get(&f).cloned().unwrap_or_default();
            json!({"__type": "FolderRefinerType:#Exchange", "Refiner": wrap(format!("ShallowRefiner::SearchScope:folderid:{h}")),
                "RefinerType": 3, "ResultCount": c, "FolderId": {"Id": f}})
        })
        .collect();
    let mut out = Vec::new();
    if conversations {
        out.extend(people);
        out.extend(attach);
    } else {
        out.extend(attach);
        out.extend(people);
    }
    out.extend(folders);
    out
}

/// `NormalizedSubject` (`PidTagNormalizedSubject`, 0x0E1D): the subject without its "RE: " / "FW: " prefix.
fn normalized_subject(subject: &str) -> String {
    let s = subject.trim_start();
    let mut rest = s;
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(p) = ["re:", "fw:", "fwd:"].iter().find(|p| lower.starts_with(**p)) else { break };
        rest = rest[p.len()..].trim_start();
    }
    rest.to_owned()
}

/// `ExecuteSearch`: the matching messages or conversations of the scope (`SearchResultsType`).
pub async fn execute(state: &AppState, acct: &Account, full: &Value) -> Value {
    with_version(full, match run(state, acct, &full["Body"]).await {
        Ok(v) => v,
        Err(e) => e,
    })
}

async fn run(state: &AppState, acct: &Account, req: &Value) -> Result<Value, Value> {
    // `ExecuteSearchCommand.ValidateRequest`.
    check_id_format(req)?;
    check_session_id(req)?;
    check_scope(req)?;
    let int = |k: &str, d: i64| req[k].as_i64().unwrap_or(d);
    if int("MaxPreviewLength", 255) < 0 {
        return Err(invalid_argument(format!("The value specified for MaxLength '{}' is invalid.", int("MaxPreviewLength", 255))));
    }
    if int("ResultRowCount", 25) < 0 {
        return Err(invalid_argument(format!("The value specified for ResultRowCount '{}' is invalid.", int("ResultRowCount", 25))));
    }
    if int("ResultRowOffset", 0) < 0 {
        return Err(invalid_argument(format!("The value specified for ResultRowOffset '{}' is invalid.", int("ResultRowOffset", 0))));
    }
    if int("MaxResultsCountHint", 250) < -1 {
        return Err(invalid_argument(format!("The value specified for MaxResultsCountHint '{}' is invalid.", int("MaxResultsCountHint", 250))));
    }
    let types = parse_item_types(&req["ItemTypes"]);
    if types.none {
        return Err(invalid_argument("The value specified for ItemTypesFilter 'None'is invalid.".into()));
    }
    let count = int("ResultRowCount", 25) as usize;
    let offset = int("ResultRowOffset", 0) as usize;
    let max_refiners = int("MaxRefinersCountPerRefinerType", 20).clamp(0, 1000) as usize;
    let query = req["Query"].as_str().unwrap_or("").trim().to_owned();
    let terms = ex_ews::QueryTerms::parse(&query);
    let result = |page: Vec<Value>, items: bool, more: bool, refiners: Value, first_page: bool| {
        let n = page.len();
        let list = if page.is_empty() { Value::Null } else { Value::Array(page) };
        json!({"Header": header("V2017_08_18"), "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "SearchResults": {
            "Conversations": if items { Value::Null } else { list.clone() },
            "DiagnosticsData": null, "Items": if items { list } else { Value::Null }, "People": null, "MoreResultsAvailable": more,
            "RefinerTelemetryBatchId": 0, "SearchRefiners": refiners, "SearchResultsCount": n,
            // The terms come from the query analysis of the first page; the pages after it are read from the cache without them.
            "SearchTerms": terms.as_ref().filter(|_| first_page).map(|t| json!(t.words())).unwrap_or(Value::Null),
            "TDQueryId": {"Id": uuid::Uuid::new_v4().to_string()}, "TotalResultsCount": 0}}})
    };
    // `ExecuteSearchCommand`: past `MaxResultsRowOffset` nothing is searched; an empty query lists nothing (more available).
    if terms.is_none() {
        return Ok(result(Vec::new(), types.items, true, Value::Null, false));
    }
    // Items win over conversations when both are asked for (the lab answers `Items` only).
    let want_items = types.items;
    // Other kinds (calendar, contacts, files ...) are not searched: nothing is found.
    if !types.items && !types.conversations {
        return Ok(result(Vec::new(), false, false, Value::Null, offset == 0));
    }
    let mut rows: Vec<Value> = Vec::new();
    let header = zoned_header(req);
    for folder in scope_folders(state, acct, req).await? {
        if want_items {
            rows.extend(find_items(state, acct, &header, &folder, &query).await?);
            continue;
        }
        // A conversation row names the folder it was found in and the sender of its newest message (`SearchConversationItemResultsConverter`).
        let mut found = find_conversations(state, acct, &header, &folder, &query).await?;
        if found.is_empty() {
            continue;
        }
        let folder_id = concrete_folder_id(state, acct, &folder).await;
        let mut sender: HashMap<String, Value> = HashMap::new();
        for it in find_items(state, acct, &header, &folder, &query).await? {
            if let (Some(c), Some(f)) = (it.pointer("/ConversationId/Id").and_then(Value::as_str), it.get("From")) {
                sender.entry(c.to_owned()).or_insert_with(|| f.clone());
            }
        }
        for c in &mut found {
            let conv = str_of(c, "/ConversationId/Id").to_owned();
            let Some(o) = c.as_object_mut() else { continue };
            if let Some(f) = sender.get(&conv) {
                o.insert("From".into(), f.clone());
            }
            if let Some(f) = &folder_id {
                o.insert("ParentFolderId".into(), json!({"Id": f}));
            }
        }
        rows.extend(found);
    }
    rows.sort_by_key(|r| std::cmp::Reverse(row_time(r)));
    // Hex entry ids of the folders: `FolderRefinerId` of a row, the `folderid:` of a refiner.
    let folder_ids: Vec<String> = {
        let mut v: Vec<String> = rows.iter().filter_map(|r| r.pointer("/ParentFolderId/Id").and_then(Value::as_str).map(str::to_owned)).collect();
        v.sort();
        v.dedup();
        v
    };
    let hex = convert_ids(state, acct, &folder_ids, "EwsId", "HexEntryId").await;
    let refiners = if req["RetrieveRefiners"].as_bool().unwrap_or(false) { Value::Array(build_refiners(&rows, !want_items, max_refiners, &hex)) } else { Value::Null };
    // The refiners the client chose narrow the rows: alternatives of one kind add up, the kinds all have to hold.
    let chosen = parse_refiners(req);
    if !chosen.is_empty() {
        let wanted_hex: Vec<String> = chosen.iter().filter_map(|c| if let Refine::Folder(h) = c { Some(h.clone()) } else { None }).collect();
        let by_hex = convert_ids(state, acct, &wanted_hex, "HexEntryId", "EwsId").await;
        let ok = |row: &Value| {
            let kind = |f: &dyn Fn(&Refine) -> Option<bool>| {
                let v: Vec<bool> = chosen.iter().filter_map(f).collect();
                v.is_empty() || v.iter().any(|b| *b)
            };
            kind(&|c| if let Refine::From(a) = c { Some(row_from(row).0 == *a) } else { None })
                && kind(&|c| if let Refine::Attachment(h) = c { Some(row["HasAttachments"].as_bool().unwrap_or(false) == *h) } else { None })
                && kind(&|c| {
                    if let Refine::Folder(h) = c { Some(by_hex.get(h).is_some_and(|e| e == str_of(row, "/ParentFolderId/Id"))) } else { None }
                })
        };
        rows.retain(ok);
    }
    for r in &mut rows {
        let folder = str_of(r, "/ParentFolderId/Id").to_owned();
        let Some(o) = r.as_object_mut() else { continue };
        if let Some(h) = hex.get(&folder) {
            o.insert("FolderRefinerId".into(), json!(h));
        }
        if want_items {
            // Members the lab always sends (`DisplayCc`/`DisplayTo` empty strings, `IconIndex` of a plain message).
            for k in ["DisplayCc", "DisplayTo"] {
                o.entry(k).or_insert(json!(""));
            }
            o.entry("IconIndex").or_insert(json!("Default"));
            let subject = o.get("Subject").and_then(Value::as_str).unwrap_or("").to_owned();
            o.insert(
                "ExtendedProperty".into(),
                json!([{"ExtendedFieldURI": {"DistinguishedPropertySetId": "Common", "PropertyId": 3613, "PropertyType": "String"}, "Value": normalized_subject(&subject)}]),
            );
        }
    }
    let page: Vec<Value> = rows.into_iter().skip(offset).take(count).collect();
    // `ExecuteSearchManager`: more results are available when the page is as long as the one asked for.
    let more = page.len() == count;
    Ok(result(page, want_items, more, refiners, offset == 0))
}
