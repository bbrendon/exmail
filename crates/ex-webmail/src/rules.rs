//! `/me/mailFolders/inbox/messageRules`: the Inbox rules, in Graph's `messageRule` shape.
//!
//! The rules are the mailbox's own server-side rules (the rule table Outlook shows and SMTP delivery runs). Like OWA's
//! rule pages (`ex-owa/src/options_rules.rs`) every read and write goes through EWS `GetInboxRules` /
//! `UpdateInboxRules` (`ex-ews/src/ops/rules.rs`), so there is one rules store and one set of checks.
//!
//! * The id is the store rule id in decimal (EWS's `RuleId` is base64 of the same number, which is not URL-safe).
//! * A rule EWS cannot express (`IsNotSupported`), or one with a condition or action this shape has no member for, is
//!   `isReadOnly`: it can be switched on and off and deleted, nothing else.
//! * A new rule goes last. `sequence` is the rule's place (EWS `Priority`); moving a rule is not offered.
//! * While the legacy Outlook rule blob exists, `UpdateInboxRules` refuses to save (409 `ErrorOutlookRuleBlobExists`);
//!   the client asks the user and repeats the request with `?removeOutlookRuleBlob=true`, as OWA's rule pages do.

use crate::api::{error, method_not_allowed, ok_json, store_error};
use crate::calendar::json_body;
use crate::event::bad;
use axum::{
    body::Body,
    http::{Method, StatusCode},
    response::Response,
};
use base64::Engine;
use ex_http::AppState;
use ex_owa::shared_options::{Dom, parse_xml};
use ex_store::Account;
use serde_json::{Map, Value, json};

pub(crate) const NS: &str = "xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\" xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\"";
const MAX_BODY: usize = 256 << 10;
const MAX_NAME: usize = 256;
const MAX_STRING: usize = 255;
/// Entries of one list (ours: the rules quota of 256 KB bounds a rule anyway).
const MAX_ENTRIES: usize = 100;
const MAX_ADDRESS: usize = 320;

/// Graph condition member ↔ EWS predicate, per kind.
const STRINGS: [(&str, &str); 7] = [
    ("bodyContains", "ContainsBodyStrings"),
    ("bodyOrSubjectContains", "ContainsSubjectOrBodyStrings"),
    ("headerContains", "ContainsHeaderStrings"),
    ("recipientContains", "ContainsRecipientStrings"),
    ("senderContains", "ContainsSenderStrings"),
    ("subjectContains", "ContainsSubjectStrings"),
    ("categories", "Categories"),
];
const ADDRESSES: [(&str, &str); 2] = [("fromAddresses", "FromAddresses"), ("sentToAddresses", "SentToAddresses")];
const BOOLS: [(&str, &str); 17] = [
    ("hasAttachments", "HasAttachments"),
    ("isApprovalRequest", "IsApprovalRequest"),
    ("isAutomaticForward", "IsAutomaticForward"),
    ("isAutomaticReply", "IsAutomaticReply"),
    ("isEncrypted", "IsEncrypted"),
    ("isMeetingRequest", "IsMeetingRequest"),
    ("isMeetingResponse", "IsMeetingResponse"),
    ("isNonDeliveryReport", "IsNDR"),
    ("isPermissionControlled", "IsPermissionControlled"),
    ("isReadReceipt", "IsReadReceipt"),
    ("isSigned", "IsSigned"),
    ("isVoicemail", "IsVoicemail"),
    ("notSentToMe", "NotSentToMe"),
    ("sentCcMe", "SentCcMe"),
    ("sentOnlyToMe", "SentOnlyToMe"),
    ("sentToMe", "SentToMe"),
    ("sentToOrCcMe", "SentToOrCcMe"),
];
const IMPORTANCE: [(&str, &str); 3] = [("low", "Low"), ("normal", "Normal"), ("high", "High")];
const SENSITIVITY: [(&str, &str); 4] = [("normal", "Normal"), ("personal", "Personal"), ("private", "Private"), ("confidential", "Confidential")];
const FLAGS: [(&str, &str); 11] = [
    ("any", "Any"),
    ("call", "Call"),
    ("doNotForward", "DoNotForward"),
    ("followUp", "FollowUp"),
    ("fyi", "FYI"),
    ("forward", "Forward"),
    ("noResponseNecessary", "NoResponseNecessary"),
    ("read", "Read"),
    ("reply", "Reply"),
    ("replyToAll", "ReplyToAll"),
    ("review", "Review"),
];
const ACTION_BOOLS: [(&str, &str); 4] = [("delete", "Delete"), ("permanentDelete", "PermanentDelete"), ("markAsRead", "MarkAsRead"), ("stopProcessingRules", "StopProcessingRules")];
const ACTION_RECIPIENTS: [(&str, &str); 3] = [("forwardTo", "ForwardToRecipients"), ("redirectTo", "RedirectToRecipients"), ("forwardAsAttachmentTo", "ForwardAsAttachmentToRecipients")];
const ACTION_FOLDERS: [(&str, &str); 2] = [("moveToFolder", "MoveToFolder"), ("copyToFolder", "CopyToFolder")];

pub async fn route(state: &AppState, account: &Account, segs: &[&str], method: &Method, query: &str, body: Body) -> Response {
    let remove_blob = query.split('&').any(|p| p.eq_ignore_ascii_case("removeOutlookRuleBlob=true"));
    match (segs, method) {
        ([], &Method::GET | &Method::HEAD) => list(state, account).await,
        ([], &Method::POST) => create(state, account, body, remove_blob).await,
        ([], _) => method_not_allowed("GET, POST"),
        ([id], &Method::GET | &Method::HEAD) => match find(state, account, id).await {
            Ok((_, rule)) => ok_json(rule),
            Err(r) => r,
        },
        ([id], &Method::PATCH) => patch(state, account, id, body, remove_blob).await,
        ([id], &Method::DELETE) => delete(state, account, id, remove_blob).await,
        ([_], _) => method_not_allowed("GET, PATCH, DELETE"),
        _ => error(StatusCode::NOT_FOUND, "ResourceNotFound", "Unknown resource."),
    }
}

// ---------------------------------------------------------------------------------------------- EWS

pub(crate) fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn child<'a>(d: &'a Dom, n: &str) -> Option<&'a Dom> {
    d.children.iter().find(|c| c.name == n)
}

fn text<'a>(d: &'a Dom, n: &str) -> Option<&'a str> {
    child(d, n).map(|c| c.text.trim())
}

pub(crate) fn descendant<'a>(d: &'a Dom, n: &str) -> Option<&'a Dom> {
    if d.name == n {
        return Some(d);
    }
    d.children.iter().find_map(|c| descendant(c, n))
}

pub(crate) async fn ews(state: &AppState, account: &Account, xml: String) -> Result<Dom, Response> {
    let out = ex_ews::run_operation(state.clone(), account.clone(), "Exchange2016", xml.as_bytes()).await.map_err(|f| {
        tracing::error!(code = %f.code, message = %f.message, "EWS operation of the web mail API failed");
        error(StatusCode::INTERNAL_SERVER_ERROR, "InternalServerError", "Internal error.")
    })?;
    parse_xml(&out).map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "InternalServerError", "Internal error."))
}

/// The Inbox rules as `GetInboxRules` reports them, in priority order.
async fn current(state: &AppState, account: &Account) -> Result<Vec<Dom>, Response> {
    let d = ews(state, account, format!("<m:GetInboxRules {NS}><m:MailboxSmtpAddress>{}</m:MailboxSmtpAddress></m:GetInboxRules>", esc(&account.primary_address))).await?;
    if descendant(&d, "ResponseCode").is_some_and(|c| c.text.trim() != "NoError") {
        return Err(error(StatusCode::INTERNAL_SERVER_ERROR, "InternalServerError", "Internal error."));
    }
    Ok(child(&d, "InboxRules").map(|c| c.children.clone()).unwrap_or_default())
}

/// The store rule id of an EWS `RuleId` (`RuleId.ToBase64String`: the id's eight bytes, little-endian).
fn store_id(rule_id: &str) -> Option<i64> {
    let b = base64::engine::general_purpose::STANDARD.decode(rule_id.trim()).ok()?;
    Some(i64::from_le_bytes(b.try_into().ok()?))
}

fn ews_id(id: i64) -> String {
    base64::engine::general_purpose::STANDARD.encode(id.to_le_bytes())
}

/// `UpdateInboxRules` with `ops`: `Ok` when saved, else the error answer.
async fn update(state: &AppState, account: &Account, ops: String, remove_blob: bool) -> Result<(), Response> {
    let blob = if remove_blob { "<m:RemoveOutlookRuleBlob>true</m:RemoveOutlookRuleBlob>" } else { "" };
    let d = ews(state, account, format!("<m:UpdateInboxRules {NS}>{blob}<m:Operations>{ops}</m:Operations></m:UpdateInboxRules>")).await?;
    let code = descendant(&d, "ResponseCode").map(|c| c.text.trim().to_owned()).unwrap_or_default();
    match code.as_str() {
        "NoError" => Ok(()),
        "ErrorOutlookRuleBlobExists" => Err(error(
            StatusCode::CONFLICT,
            "ErrorOutlookRuleBlobExists",
            "Rules that Outlook keeps on your computer will be replaced when you save. Send the request again with removeOutlookRuleBlob=true to continue.",
        )),
        "ErrorRulesOverQuota" => Err(bad("ErrorRulesOverQuota", "There isn't enough room for this rule. Remove or simplify other rules first.")),
        _ => {
            if descendant(&d, "ErrorCode").is_some_and(|c| c.text.trim() == "MissingAction") {
                return Err(bad("ErrorInboxRulesValidationError", "An Inbox rule must include at least one action."));
            }
            let msg = descendant(&d, "ErrorMessage").or_else(|| descendant(&d, "MessageText")).map(|c| c.text.trim().to_owned()).unwrap_or_else(|| "The rule is not valid.".into());
            Err(bad(if code.is_empty() { "ErrorInboxRulesValidationError" } else { &code }, &msg))
        }
    }
}

// ---------------------------------------------------------------------------------------------- EWS → Graph

fn recipients(d: &Dom) -> Vec<Value> {
    d.children
        .iter()
        .filter_map(|a| {
            let addr = text(a, "EmailAddress").filter(|s| !s.is_empty())?;
            let name = text(a, "Name").filter(|s| !s.is_empty()).unwrap_or(addr);
            Some(json!({ "emailAddress": { "name": name, "address": addr } }))
        })
        .collect()
}

/// The predicates of an EWS `Conditions` / `Exceptions` element; `false` when one has no member here.
fn predicates(d: Option<&Dom>) -> (Map<String, Value>, bool) {
    let mut m = Map::new();
    let mut complete = true;
    for p in d.map(|d| d.children.as_slice()).unwrap_or_default() {
        let n = p.name.as_str();
        let t = p.text.trim();
        if let Some((g, _)) = STRINGS.iter().find(|(_, e)| *e == n) {
            m.insert((*g).into(), json!(p.children.iter().map(|s| s.text.trim()).collect::<Vec<_>>()));
        } else if let Some((g, _)) = ADDRESSES.iter().find(|(_, e)| *e == n) {
            m.insert((*g).into(), json!(recipients(p)));
        } else if let Some((g, _)) = BOOLS.iter().find(|(_, e)| *e == n) {
            m.insert((*g).into(), json!(t.eq_ignore_ascii_case("true")));
        } else if let (Some(v), "Importance") = (IMPORTANCE.iter().find(|(_, e)| *e == t), n) {
            m.insert("importance".into(), json!(v.0));
        } else if let (Some(v), "Sensitivity") = (SENSITIVITY.iter().find(|(_, e)| *e == t), n) {
            m.insert("sensitivity".into(), json!(v.0));
        } else if let (Some(v), "FlaggedForAction") = (FLAGS.iter().find(|(_, e)| *e == t), n) {
            m.insert("messageActionFlag".into(), json!(v.0));
        } else if n == "WithinSizeRange" {
            let kb = |k: &str| text(p, k).and_then(|v| v.parse::<i64>().ok());
            m.insert("withinSizeRange".into(), json!({ "minimumSize": kb("MinimumSize"), "maximumSize": kb("MaximumSize") }));
        } else {
            complete = false;
        }
    }
    (m, complete)
}

fn actions(d: Option<&Dom>, account: &Account) -> (Map<String, Value>, bool) {
    let ids = ex_ews::EwsIds::new(account);
    let mut m = Map::new();
    let mut complete = true;
    for a in d.map(|d| d.children.as_slice()).unwrap_or_default() {
        let n = a.name.as_str();
        if let Some((g, _)) = ACTION_BOOLS.iter().find(|(_, e)| *e == n) {
            m.insert((*g).into(), json!(a.text.trim().eq_ignore_ascii_case("true")));
        } else if let Some((g, _)) = ACTION_RECIPIENTS.iter().find(|(_, e)| *e == n) {
            m.insert((*g).into(), json!(recipients(a)));
        } else if let Some((g, _)) = ACTION_FOLDERS.iter().find(|(_, e)| *e == n) {
            match a.children.first().and_then(|f| f.attr("Id")).and_then(|i| ids.folder_store_id(i)) {
                Some(id) => {
                    m.insert((*g).into(), json!(id.to_string()));
                }
                None => complete = false,
            }
        } else if n == "AssignCategories" {
            m.insert("assignCategories".into(), json!(a.children.iter().map(|s| s.text.trim()).collect::<Vec<_>>()));
        } else if let (Some(v), "MarkImportance") = (IMPORTANCE.iter().find(|(_, e)| *e == a.text.trim()), n) {
            m.insert("markImportance".into(), json!(v.0));
        } else {
            complete = false;
        }
    }
    (m, complete)
}

/// A rule as Graph shows it, or `None` for an element without a usable id.
fn to_graph(r: &Dom, account: &Account) -> Option<Value> {
    let id = store_id(text(r, "RuleId")?)?;
    let flag = |n: &str| text(r, n).is_some_and(|t| t.eq_ignore_ascii_case("true"));
    let (conditions, c_ok) = predicates(child(r, "Conditions"));
    let (exceptions, e_ok) = predicates(child(r, "Exceptions"));
    let (acts, a_ok) = actions(child(r, "Actions"), account);
    let supported = !flag("IsNotSupported");
    Some(json!({
        "id": id.to_string(),
        "displayName": text(r, "DisplayName").unwrap_or_default(),
        "sequence": text(r, "Priority").and_then(|p| p.parse::<i64>().ok()).unwrap_or(0),
        "isEnabled": flag("IsEnabled"),
        "hasError": flag("IsInError"),
        "isReadOnly": !(supported && c_ok && e_ok && a_ok),
        "conditions": conditions,
        "exceptions": exceptions,
        "actions": acts,
    }))
}

async fn list(state: &AppState, account: &Account) -> Response {
    let rules = tri!(current(state, account).await);
    ok_json(json!({ "value": rules.iter().filter_map(|r| to_graph(r, account)).collect::<Vec<_>>() }))
}

/// The rule `id` of this mailbox: its EWS element and its Graph form. 404 for anything else (another mailbox's rule
/// id is just an id this mailbox does not have).
async fn find(state: &AppState, account: &Account, id: &str) -> Result<(Dom, Value), Response> {
    let not_found = || error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The rule does not exist.");
    let n: i64 = id.parse().map_err(|_| not_found())?;
    for r in current(state, account).await? {
        if text(&r, "RuleId").and_then(store_id) == Some(n) {
            let g = to_graph(&r, account).ok_or_else(not_found)?;
            return Ok((r, g));
        }
    }
    Err(not_found())
}

// ---------------------------------------------------------------------------------------------- Graph → EWS

fn strings_xml(el: &str, v: &Value, field: &str) -> Result<String, Response> {
    let a = v.as_array().ok_or_else(|| bad("BadRequest", &format!("{field} must be a list of strings.")))?;
    if a.len() > MAX_ENTRIES {
        return Err(bad("BadRequest", &format!("{field} has too many entries.")));
    }
    let mut x = String::new();
    for s in a {
        let s = s.as_str().map(str::trim).filter(|s| !s.is_empty() && s.chars().count() <= MAX_STRING).ok_or_else(|| bad("BadRequest", &format!("{field} holds an empty or too long string.")))?;
        x += &format!("<t:String>{}</t:String>", esc(s));
    }
    Ok(format!("<t:{el}>{x}</t:{el}>"))
}

fn recipients_xml(el: &str, v: &Value, field: &str) -> Result<String, Response> {
    let a = v.as_array().ok_or_else(|| bad("BadRequest", &format!("{field} must be a list of recipients.")))?;
    if a.len() > MAX_ENTRIES {
        return Err(bad("BadRequest", &format!("{field} has too many entries.")));
    }
    let mut x = String::new();
    for r in a {
        let (addr, name) = crate::event::parse_email_address(r).ok_or_else(|| bad("BadRequest", &format!("{field} holds a recipient without an address.")))?;
        if addr.len() > MAX_ADDRESS || name.chars().count() > MAX_NAME {
            return Err(bad("BadRequest", &format!("{field} holds a recipient that is too long.")));
        }
        let name = if name.is_empty() { addr.clone() } else { name };
        x += &format!("<t:Address><t:Name>{}</t:Name><t:EmailAddress>{}</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></t:Address>", esc(&name), esc(&addr));
    }
    Ok(format!("<t:{el}>{x}</t:{el}>"))
}

fn enum_xml(table: &[(&'static str, &'static str)], v: &Value, field: &str) -> Result<&'static str, Response> {
    let s = v.as_str().unwrap_or_default();
    table.iter().find(|(g, _)| *g == s).map(|(_, e)| *e).ok_or_else(|| bad("BadRequest", &format!("{field} has an unknown value.")))
}

fn predicates_xml(el: &str, v: Option<&Value>, field: &str) -> Result<String, Response> {
    let Some(v) = v.filter(|v| !v.is_null()) else { return Ok(format!("<t:{el}/>")) };
    let o = v.as_object().ok_or_else(|| bad("BadRequest", &format!("{field} must be an object.")))?;
    let mut x = String::new();
    for (k, v) in o {
        if v.is_null() || k.starts_with("@odata.") {
            continue;
        }
        let f = format!("{field}.{k}");
        if let Some((_, e)) = STRINGS.iter().find(|(g, _)| g == k) {
            if v.as_array().is_some_and(|a| !a.is_empty()) {
                x += &strings_xml(e, v, &f)?;
            }
        } else if let Some((_, e)) = ADDRESSES.iter().find(|(g, _)| g == k) {
            if v.as_array().is_some_and(|a| !a.is_empty()) {
                x += &recipients_xml(e, v, &f)?;
            }
        } else if let Some((_, e)) = BOOLS.iter().find(|(g, _)| g == k) {
            match v.as_bool() {
                Some(true) => x += &format!("<t:{e}>true</t:{e}>"),
                Some(false) => {}
                None => return Err(bad("BadRequest", &format!("{f} must be true or false."))),
            }
        } else if k == "importance" {
            x += &format!("<t:Importance>{}</t:Importance>", enum_xml(&IMPORTANCE, v, &f)?);
        } else if k == "sensitivity" {
            x += &format!("<t:Sensitivity>{}</t:Sensitivity>", enum_xml(&SENSITIVITY, v, &f)?);
        } else if k == "messageActionFlag" {
            x += &format!("<t:FlaggedForAction>{}</t:FlaggedForAction>", enum_xml(&FLAGS, v, &f)?);
        } else if k == "withinSizeRange" {
            let kb = |n: &str| -> Result<Option<i64>, Response> {
                match v.get(n) {
                    None | Some(Value::Null) => Ok(None),
                    Some(s) => s.as_i64().filter(|n| (0..=i32::MAX as i64).contains(n)).map(Some).ok_or_else(|| bad("BadRequest", &format!("{f}.{n} must be a size in KB."))),
                }
            };
            let (lo, hi) = (kb("minimumSize")?, kb("maximumSize")?);
            if lo.is_some() || hi.is_some() {
                x += "<t:WithinSizeRange>";
                if let Some(n) = lo {
                    x += &format!("<t:MinimumSize>{n}</t:MinimumSize>");
                }
                if let Some(n) = hi {
                    x += &format!("<t:MaximumSize>{n}</t:MaximumSize>");
                }
                x += "</t:WithinSizeRange>";
            }
        } else {
            return Err(bad("BadRequest", &format!("{f} is not supported.")));
        }
    }
    Ok(format!("<t:{el}>{x}</t:{el}>"))
}

async fn actions_xml(state: &AppState, account: &Account, v: Option<&Value>) -> Result<String, Response> {
    let Some(v) = v.filter(|v| !v.is_null()) else { return Ok("<t:Actions/>".into()) };
    let o = v.as_object().ok_or_else(|| bad("BadRequest", "actions must be an object."))?;
    let ids = ex_ews::EwsIds::new(account);
    let mut folders: Option<Vec<ex_store::Folder>> = None;
    let mut x = String::new();
    for (k, v) in o {
        if v.is_null() || k.starts_with("@odata.") {
            continue;
        }
        let f = format!("actions.{k}");
        if let Some((_, e)) = ACTION_BOOLS.iter().find(|(g, _)| g == k) {
            match v.as_bool() {
                Some(true) => x += &format!("<t:{e}>true</t:{e}>"),
                Some(false) => {}
                None => return Err(bad("BadRequest", &format!("{f} must be true or false."))),
            }
        } else if let Some((_, e)) = ACTION_RECIPIENTS.iter().find(|(g, _)| g == k) {
            if v.as_array().is_some_and(|a| !a.is_empty()) {
                x += &recipients_xml(e, v, &f)?;
            }
        } else if let Some((_, e)) = ACTION_FOLDERS.iter().find(|(g, _)| g == k) {
            let wanted = v.as_str().filter(|s| s.len() <= 64).ok_or_else(|| bad("BadRequest", &format!("{f} must be a folder id.")))?;
            if folders.is_none() {
                folders = Some(state.store.folders(account.id).await.map_err(store_error)?);
            }
            // Only a folder of this mailbox, by id or well-known name (another mailbox's folder id is not found here).
            let by_id = |x: &&ex_store::Folder| wanted.parse::<i64>().is_ok_and(|n| n == x.id);
            let by_name = |x: &&ex_store::Folder| x.role.0.is_some_and(|r| r.as_str().eq_ignore_ascii_case(wanted));
            let folder = folders
                .iter()
                .flatten()
                .filter(|x| !x.deleted)
                .find(|x| by_id(x) || by_name(x))
                .ok_or_else(|| bad("ErrorInvalidFolder", &format!("{f} names a folder that does not exist.")))?;
            x += &format!("<t:{e}><t:FolderId Id=\"{}\"/></t:{e}>", esc(&ids.folder(folder.id)));
        } else if k == "assignCategories" {
            if v.as_array().is_some_and(|a| !a.is_empty()) {
                x += &strings_xml("AssignCategories", v, &f)?;
            }
        } else if k == "markImportance" {
            x += &format!("<t:MarkImportance>{}</t:MarkImportance>", enum_xml(&IMPORTANCE, v, &f)?);
        } else {
            return Err(bad("BadRequest", &format!("{f} is not supported.")));
        }
    }
    Ok(format!("<t:Actions>{x}</t:Actions>"))
}

fn name_of(o: &Map<String, Value>) -> Result<Option<String>, Response> {
    match o.get("displayName") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() && s.chars().count() <= MAX_NAME => Ok(Some(s.trim().to_owned())),
        Some(_) => Err(bad("BadRequest", &format!("displayName must be 1 to {MAX_NAME} characters."))),
    }
}

fn enabled_of(o: &Map<String, Value>) -> Result<Option<bool>, Response> {
    match o.get("isEnabled") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(bad("BadRequest", "isEnabled must be true or false.")),
    }
}

const MEMBERS: [&str; 9] = ["id", "displayName", "sequence", "isEnabled", "hasError", "isReadOnly", "conditions", "exceptions", "actions"];

fn check_members(o: &Map<String, Value>) -> Result<(), Response> {
    match o.keys().find(|k| !k.starts_with("@odata.") && !MEMBERS.contains(&k.as_str())) {
        Some(k) => Err(bad("BadRequest", &format!("Property '{k}' is not supported."))),
        None => Ok(()),
    }
}

async fn rule_xml(state: &AppState, account: &Account, id: Option<i64>, name: &str, priority: i64, enabled: bool, o: &Map<String, Value>) -> Result<String, Response> {
    let conditions = predicates_xml("Conditions", o.get("conditions"), "conditions")?;
    let exceptions = predicates_xml("Exceptions", o.get("exceptions"), "exceptions")?;
    let acts = actions_xml(state, account, o.get("actions")).await?;
    let id = id.map(|i| format!("<t:RuleId>{}</t:RuleId>", ews_id(i))).unwrap_or_default();
    Ok(format!("<t:Rule>{id}<t:DisplayName>{}</t:DisplayName><t:Priority>{priority}</t:Priority><t:IsEnabled>{enabled}</t:IsEnabled>{conditions}{exceptions}{acts}</t:Rule>", esc(name)))
}

/// `POST`: a new rule, last in the list.
async fn create(state: &AppState, account: &Account, body: Body, remove_blob: bool) -> Response {
    let o = tri!(json_body(body, MAX_BODY).await);
    tri!(check_members(&o));
    let Some(name) = tri!(name_of(&o)) else { return bad("BadRequest", "displayName is required.") };
    let enabled = tri!(enabled_of(&o)).unwrap_or(true);
    let before = tri!(current(state, account).await);
    let priority = before.len() as i64 + 1;
    let rule = tri!(rule_xml(state, account, None, &name, priority, enabled, &o).await);
    tri!(update(state, account, format!("<t:CreateRuleOperation>{rule}</t:CreateRuleOperation>"), remove_blob).await);
    let after = tri!(current(state, account).await);
    let known: Vec<Option<&str>> = before.iter().map(|r| text(r, "RuleId")).collect();
    match after.iter().find(|r| !known.contains(&text(r, "RuleId"))).and_then(|r| to_graph(r, account)) {
        Some(g) => {
            let mut r = ok_json(g);
            *r.status_mut() = StatusCode::CREATED;
            r
        }
        None => store_error(ex_store::Error::NotFound),
    }
}

async fn patch(state: &AppState, account: &Account, id: &str, body: Body, remove_blob: bool) -> Response {
    let o = tri!(json_body(body, MAX_BODY).await);
    tri!(check_members(&o));
    let (_, old) = tri!(find(state, account, id).await);
    let rule_id: i64 = old["id"].as_str().and_then(|s| s.parse().ok()).unwrap_or_default();
    let priority = old["sequence"].as_i64().unwrap_or(1);
    if o.get("sequence").is_some_and(|s| !s.is_null() && s.as_i64() != Some(priority)) {
        return bad("BadRequest", "Moving a rule is not supported.");
    }
    let enabled = tri!(enabled_of(&o));
    if old["isReadOnly"] == json!(true) {
        // An unsupported rule may change only its enabled state (InboxRuleDataProvider.InternalSave).
        let other = ["displayName", "conditions", "exceptions", "actions"].iter().any(|k| o.get(*k).is_some_and(|v| !v.is_null() && *v != old[*k]));
        if other {
            return error(StatusCode::CONFLICT, "ErrorRuleIsReadOnly", "This rule can't be changed here. You can turn it on or off, or delete it.");
        }
        if let Some(on) = enabled {
            match ex_ews::set_rule_enabled(&state.store, account.id, rule_id as u64, on).await {
                Ok(true) => {}
                Ok(false) => return error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The rule does not exist."),
                Err(e) => return store_error(e),
            }
        }
        return match find(state, account, id).await {
            Ok((_, g)) => ok_json(g),
            Err(r) => r,
        };
    }
    let name = tri!(name_of(&o)).unwrap_or_else(|| old["displayName"].as_str().unwrap_or_default().to_owned());
    // Graph's PATCH replaces each of conditions, exceptions and actions that the request carries.
    let mut merged = Map::new();
    for k in ["conditions", "exceptions", "actions"] {
        merged.insert(k.into(), o.get(k).cloned().unwrap_or_else(|| old[k].clone()));
    }
    let rule = tri!(rule_xml(state, account, Some(rule_id), &name, priority, enabled.unwrap_or(old["isEnabled"] == json!(true)), &merged).await);
    tri!(update(state, account, format!("<t:SetRuleOperation>{rule}</t:SetRuleOperation>"), remove_blob).await);
    match find(state, account, id).await {
        Ok((_, g)) => ok_json(g),
        Err(r) => r,
    }
}

async fn delete(state: &AppState, account: &Account, id: &str, remove_blob: bool) -> Response {
    let (_, old) = tri!(find(state, account, id).await);
    let rule_id: i64 = old["id"].as_str().and_then(|s| s.parse().ok()).unwrap_or_default();
    tri!(update(state, account, format!("<t:DeleteRuleOperation><t:RuleId>{}</t:RuleId></t:DeleteRuleOperation>", ews_id(rule_id)), remove_blob).await);
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::NO_CONTENT;
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_ids_round_trip() {
        for n in [1_i64, 42, 1 << 40] {
            assert_eq!(store_id(&ews_id(n)), Some(n));
        }
        assert_eq!(store_id("not base64"), None);
        assert_eq!(store_id("AAAA"), None);
    }
}
