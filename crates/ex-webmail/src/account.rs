//! The Account and General pages of the Settings dialog that need the directory or the store: email account, storage,
//! shared with me, distribution groups, forwarding, notifications and the message list.
//!
//! Where each value lives (the same places OWA, EWS and Outlook read):
//!
//! | page | API (`/me/settings/...`) | storage |
//! |---|---|---|
//! | Email account | `account` | the account and its aliases (`Get-Mailbox`) |
//! | Storage | `storage` | `Store::usage`, `effective_quotas` (`Get-MailboxStatistics`), folder counts (`Get-MailboxFolderStatistics`) |
//! | Shared with me | `sharedWithMe` | the directory's mailbox grants (`Get-MailboxPermission`, `Get-RecipientPermission`) |
//! | Distribution groups | `distributionGroups` | the directory groups: `ManagedBy`, members, `MemberJoinRestriction` / `MemberDepartRestriction` |
//! | Forwarding | `forwarding` | `ForwardingSmtpAddress`, `DeliverToMailboxAndForward` of the mailbox (`Set-Mailbox`), as OWA's SetMailbox |
//! | Notifications | `notifications` | `OWA.UserOptions` `newitemnotify` (`NewItemNotification`: Sound 1, EMailToast 2) |
//! | Sync email | `syncEmail` | the listeners of `[listen]` and `hostname` (as OWA's `InternalPopSettings` / `InternalImapSettings`) |
//! | Message list | `messageList` | `OWA.UserOptions` `ConversationSortOrder`, `ShowTreeInListView`, `HideDeletedItems` |
//!
//! Account, storage, groups, forwarding and the notifications belong to the signed-in user's own mailbox: the same
//! requests aimed at another mailbox (`users/{address}/...`) are refused (the `MyBaseOptions` role is scoped
//! to the user himself).

use crate::api::{error, method_not_allowed, ok_json, store_error};
use crate::calendar::json_body;
use crate::event::bad;
use axum::{
    body::Body,
    http::{Method, StatusCode},
    response::Response,
};
use ex_directory::shell::{self as dir, Env};
use ex_http::AppState;
use ex_owa::shared_options as so;
use ex_store::{Account, AccountKind, Member, Trustee};
use serde_json::{Map, Value, json};

const MAX_BODY: usize = 64 << 10;
/// `NewItemNotification` flags.
const NOTIFY_SOUND: i64 = 1;
const NOTIFY_TOAST: i64 = 2;
/// `ConversationSortOrder` values OWA writes (`ChronologicalNewestOnTop`, `ChronologicalNewestOnBottom`).
const ORDER_NEWEST_TOP: i64 = 5;
const ORDER_NEWEST_BOTTOM: i64 = 9;

pub fn claims(segs: &[&str]) -> bool {
    matches!(
        segs,
        ["settings", "account" | "storage" | "sharedWithMe" | "forwarding" | "notifications" | "messageList" | "syncEmail"] | ["settings", "distributionGroups", ..]
    )
}

pub async fn route(state: &AppState, actor: &Account, account: &Account, segs: &[&str], method: &Method, body: Body) -> Response {
    // Every one of these is the signed-in user's own business.
    if actor.id != account.id {
        return error(StatusCode::FORBIDDEN, "ErrorAccessDenied", "These settings are only available for your own mailbox.");
    }
    let get = method == Method::GET || method == Method::HEAD;
    match (segs, method) {
        (["settings", "account"], _) if get => account_page(state, account).await,
        (["settings", "storage"], _) if get => storage(state, account).await,
        (["settings", "sharedWithMe"], _) if get => shared_with_me(state, account).await,
        (["settings", "distributionGroups"], _) if get => groups(state, account).await,
        (["settings", "distributionGroups", id, action @ ("join" | "leave")], &Method::POST) => membership(state, account, id, *action == "join").await,
        (["settings", "forwarding"], _) if get => forwarding(state, account).await,
        (["settings", "forwarding"], &Method::PATCH) => {
            let o = tri!(json_body(body, MAX_BODY).await);
            tri!(patch_forwarding(state, account, &o).await);
            forwarding(state, account).await
        }
        (["settings", "notifications"], _) if get => notifications(state, account).await,
        (["settings", "notifications"], &Method::PATCH) => {
            let o = tri!(json_body(body, MAX_BODY).await);
            tri!(patch_notifications(state, account, &o).await);
            notifications(state, account).await
        }
        (["settings", "messageList"], _) if get => message_list(state, account).await,
        (["settings", "messageList"], &Method::PATCH) => {
            let o = tri!(json_body(body, MAX_BODY).await);
            tri!(patch_message_list(state, account, &o).await);
            message_list(state, account).await
        }
        (["settings", "syncEmail"], _) if get => sync_email(state),
        (["settings", "forwarding" | "notifications" | "messageList"], _) => method_not_allowed("GET, PATCH"),
        (["settings", "distributionGroups", _, "join" | "leave"], _) => method_not_allowed("POST"),
        (["settings", "account" | "storage" | "sharedWithMe" | "distributionGroups" | "syncEmail"], _) => method_not_allowed("GET"),
        _ => error(StatusCode::NOT_FOUND, "ResourceNotFound", "Unknown resource."),
    }
}

fn env(state: &AppState) -> Env {
    let config = &state.config;
    Env {
        hostname: config.hostname.clone(),
        domains: config.domains.clone(),
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    }
}

async fn snapshot(state: &AppState) -> Result<std::sync::Arc<ex_directory::Snapshot>, Response> {
    ex_http::directory(state).snapshot().await.map_err(|e| {
        tracing::error!(error = %e, "directory unavailable for the settings (web mail)");
        error(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable", "The directory cannot be reached.")
    })
}

fn kind_name(k: AccountKind) -> &'static str {
    match k {
        AccountKind::User => "UserMailbox",
        AccountKind::Shared => "SharedMailbox",
        AccountKind::Room => "RoomMailbox",
        AccountKind::Equipment => "EquipmentMailbox",
        AccountKind::Public => "PublicFolder",
    }
}

// ---------------------------------------------------------------------------------------------- sync email

/// POP, IMAP and SMTP as a mail app is set up: server, port, encryption.
fn sync_email(state: &AppState) -> Response {
    let l = &state.config.listen;
    let host = &state.config.hostname;
    let port = |a: Option<std::net::SocketAddr>, d: u16| a.map_or(d, |a| a.port());
    let entry = |name: &str, port: u16, enc: &str| json!({ "name": name, "server": host, "port": port, "encryption": enc });
    let mut value = vec![];
    if l.pop3s.is_some() {
        value.push(entry("POP", port(l.pop3s, 995), "SSL"));
    }
    if l.imaps.is_some() {
        value.push(entry("IMAP", port(l.imaps, 993), "SSL"));
    }
    if l.submissions.is_some() {
        value.push(entry("SMTP", port(l.submissions, 465), "SSL"));
    } else if l.submission.is_some() {
        value.push(entry("SMTP", port(l.submission, 587), "TLS"));
    }
    ok_json(json!({ "value": value }))
}

// ---------------------------------------------------------------------------------------------- account

async fn account_page(state: &AppState, account: &Account) -> Response {
    let snap = tri!(snapshot(state).await);
    let info = snap.account(account.id);
    let aliases: Vec<&str> = info.map(|i| i.aliases.iter().map(String::as_str).collect()).unwrap_or_default();
    ok_json(json!({
        "displayName": info.map_or(account.display_name.as_str(), |i| i.display_name.as_str()),
        "mail": account.primary_address,
        "recipientTypeDetails": info.map_or("UserMailbox", |i| kind_name(i.kind)),
        "aliases": aliases,
    }))
}

// ---------------------------------------------------------------------------------------------- storage

fn limit(l: ex_store::Limit) -> Value {
    l.0.map_or(Value::Null, |n| json!(n))
}

/// `Get-MailboxStatistics` and the quotas of the mailbox, and `Get-MailboxFolderStatistics` for each folder.
async fn storage(state: &AppState, account: &Account) -> Response {
    let usage = state.store.usage(account.id).await.unwrap_or_default();
    let quotas = tri!(state.store.effective_quotas(account.id).await.map_err(store_error));
    let status = state.store.storage_limit_status(account.id).await.ok();
    let folders = tri!(state.store.folders(account.id).await.map_err(store_error));
    let mut rows: Vec<Value> = Vec::with_capacity(folders.len());
    for f in &folders {
        let c = tri!(state.store.folder_counts(account.id, f.id).await.map_err(store_error));
        rows.push(json!({
            "id": f.id.to_string(),
            "displayName": f.display_name,
            "parentFolderId": f.parent_id.map(|p| p.to_string()),
            "wellKnownName": f.role.0.map(ex_store::FolderRole::as_str),
            "totalItemCount": c.total,
            "sizeInBytes": c.size,
        }));
    }
    ok_json(json!({
        "sizeInBytes": usage.size,
        "itemCount": usage.items,
        "recoverableItemsSizeInBytes": usage.deleted_size,
        "recoverableItemCount": usage.deleted_items,
        "issueWarningQuota": limit(quotas.issue_warning),
        "prohibitSendQuota": limit(quotas.prohibit_send),
        "prohibitSendReceiveQuota": limit(quotas.prohibit_send_receive),
        "status": status.map(|s| s.as_str()).unwrap_or("BelowLimit"),
        "folders": rows,
    }))
}

// ---------------------------------------------------------------------------------------------- shared with me

async fn shared_with_me(state: &AppState, account: &Account) -> Response {
    let snap = tri!(snapshot(state).await);
    let mut v: Vec<(String, String, ex_directory::MailboxAccess, AccountKind)> = snap
        .accessible_mailboxes(account.id)
        .into_iter()
        .filter_map(|(id, a)| snap.account(id).map(|i| (i.display_name.clone(), i.address.clone(), a, i.kind)))
        .filter(|(_, _, _, k)| *k != AccountKind::Public)
        .collect();
    v.sort_by_cached_key(|(n, m, _, _)| (n.to_lowercase(), m.clone()));
    let value: Vec<Value> = v
        .into_iter()
        .map(|(name, mail, a, kind)| {
            json!({ "displayName": name, "mail": mail, "recipientTypeDetails": kind_name(kind),
                "fullAccess": a.full_access, "sendAs": a.send_as, "sendOnBehalf": a.send_on_behalf })
        })
        .collect();
    ok_json(json!({ "value": value }))
}

// ---------------------------------------------------------------------------------------------- distribution groups

fn open(s: &str) -> bool {
    s.eq_ignore_ascii_case("open")
}

/// The groups the user belongs to (any path) and those he owns.
// Join allowed when MemberJoinRestriction is Open, depart when MemberDepartRestriction is Open.
async fn groups(state: &AppState, account: &Account) -> Response {
    let snap = tri!(snapshot(state).await);
    let mut out: Vec<Value> = Vec::new();
    for g in snap.groups().filter(|g| !g.security && g.filter.is_none() && !g.room_list) {
        let owner = snap.group_owners(g.id).iter().any(|t| snap.covers(*t, account.id));
        let direct = snap.direct_members(g.id).contains(&Member::Account(account.id));
        let member = direct || snap.is_member(account.id, g.id);
        if !owner && !member {
            continue;
        }
        out.push(json!({
            "id": g.id.to_string(),
            "displayName": g.display_name,
            "mail": g.address,
            "isOwner": owner,
            "isMember": member,
            "memberJoinRestriction": g.member_join,
            "memberDepartRestriction": g.member_depart,
            "canLeave": direct && open(&g.member_depart),
        }));
    }
    ok_json(json!({ "value": out }))
}

/// `Add-DistributionGroupMember` / `Remove-DistributionGroupMember` of the user himself: an Open restriction lets anybody
/// join or leave; an owner (`ManagedBy`) may always.
async fn membership(state: &AppState, account: &Account, id: &str, join: bool) -> Response {
    let Ok(gid) = id.parse::<i64>() else { return error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The group was not found.") };
    let snap = tri!(snapshot(state).await);
    let Some(g) = snap.group(gid).filter(|g| !g.security && g.filter.is_none() && !g.room_list) else {
        return error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The group was not found.");
    };
    let owner = snap.group_owners(gid).contains(&Trustee::Account(account.id));
    let direct = snap.direct_members(gid).contains(&Member::Account(account.id));
    if join {
        if !owner && !open(&g.member_join) {
            return error(StatusCode::FORBIDDEN, "ErrorAccessDenied", "You can't join this group: its owner decides who joins.");
        }
        match state.store.add_group_member(gid, Member::Account(account.id), ex_store::Source::Local).await {
            Ok(()) => {}
            Err(e) => return store_error(e),
        }
    } else {
        if !direct {
            return bad("BadRequest", "You are not a direct member of this group.");
        }
        if !owner && !open(&g.member_depart) {
            return error(StatusCode::FORBIDDEN, "ErrorAccessDenied", "You can't leave this group: its owner decides who leaves.");
        }
        match state.store.remove_group_member(gid, Member::Account(account.id)).await {
            Ok(()) => {}
            Err(e) => return store_error(e),
        }
    }
    groups(state, account).await
}

// ---------------------------------------------------------------------------------------------- forwarding

async fn forwarding(state: &AppState, account: &Account) -> Response {
    match dir::own_mailbox(&state.store, &env(state), account.id, None).await {
        Ok(m) => {
            let address = m.forwarding_smtp_address.as_deref().map(|a| a.strip_prefix("smtp:").or_else(|| a.strip_prefix("SMTP:")).unwrap_or(a).to_owned());
            ok_json(json!({ "enabled": address.is_some(), "address": address, "keepCopy": m.deliver_to_mailbox_and_forward }))
        }
        Err(e) => error(StatusCode::NOT_FOUND, "ErrorItemNotFound", &e.0),
    }
}

/// `Set-Mailbox -ForwardingSmtpAddress -DeliverToMailboxAndForward` on the own mailbox (OWA's `SetMailboxCommand`); delivery
/// honours both (the Redirection Agent: `ex-smtp` forwarding).
async fn patch_forwarding(state: &AppState, account: &Account, o: &Map<String, Value>) -> Result<(), Response> {
    if let Some(k) = o.keys().find(|k| !k.starts_with("@odata.") && !["enabled", "address", "keepCopy"].contains(&k.as_str())) {
        return Err(bad("BadRequest", &format!("Property '{k}' is not supported here.")));
    }
    let flag = |k: &str| match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(bad("BadRequest", &format!("{k} must be true or false."))),
    };
    let (enabled, keep) = (flag("enabled")?, flag("keepCopy")?);
    let address = match o.get("address") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(s)) if s.chars().count() <= 320 => Some(Some(s.trim().to_owned()).filter(|s| !s.is_empty())),
        Some(_) => return Err(bad("BadRequest", "address must be an email address.")),
    };
    let current = dir::own_mailbox(&state.store, &env(state), account.id, None).await.map_err(|e| error(StatusCode::NOT_FOUND, "ErrorItemNotFound", &e.0))?;
    // Turning forwarding off clears the address; turning it on needs one.
    let target: Option<Option<String>> = match (enabled, address) {
        (Some(false), _) => Some(None),
        (_, Some(a)) => Some(a),
        (Some(true), None) if current.forwarding_smtp_address.is_none() => return Err(bad("BadRequest", "Enter the address to forward to.")),
        _ => None,
    };
    if let Some(Some(a)) = &target
        && a.eq_ignore_ascii_case(&account.primary_address)
    {
        return Err(bad("BadRequest", "You can't forward your email to yourself."));
    }
    dir::set_forwarding(&state.store, &env(state), account.id, target.as_ref().map(Option::as_deref), keep).await.map_err(|e| bad("BadRequest", &e.0))
}

// ---------------------------------------------------------------------------------------------- notifications

fn int_option(m: &Map<String, Value>, k: &str, d: i64) -> i64 {
    m.get(k).and_then(Value::as_i64).unwrap_or(d)
}

async fn notifications(state: &AppState, account: &Account) -> Response {
    let m = so::message_options(state, account).await;
    let n = int_option(&m, "NewItemNotification", 15);
    ok_json(json!({ "sound": n & NOTIFY_SOUND != 0, "desktop": n & NOTIFY_TOAST != 0 }))
}

async fn patch_notifications(state: &AppState, account: &Account, o: &Map<String, Value>) -> Result<(), Response> {
    if let Some(k) = o.keys().find(|k| !k.starts_with("@odata.") && !["sound", "desktop"].contains(&k.as_str())) {
        return Err(bad("BadRequest", &format!("Property '{k}' is not supported here.")));
    }
    let flag = |k: &str| match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(bad("BadRequest", &format!("{k} must be true or false."))),
    };
    let (sound, desktop) = (flag("sound")?, flag("desktop")?);
    let mut n = int_option(&so::message_options(state, account).await, "NewItemNotification", 15);
    for (v, bit) in [(sound, NOTIFY_SOUND), (desktop, NOTIFY_TOAST)] {
        match v {
            Some(true) => n |= bit,
            Some(false) => n &= !bit,
            None => {}
        }
    }
    so::set_message_options(state, account, &[("NewItemNotification".into(), json!(n))]).await.map_err(store_error)
}

// ---------------------------------------------------------------------------------------------- message list

async fn message_list(state: &AppState, account: &Account) -> Response {
    let m = so::message_options(state, account).await;
    let order = int_option(&m, "ConversationSortOrder", ORDER_NEWEST_TOP);
    ok_json(json!({
        "conversationSortOrder": if order & 8 != 0 { "newestOnBottom" } else { "newestOnTop" },
        "showConversationAsTree": m.get("ShowConversationAsTree").and_then(Value::as_bool).unwrap_or(false),
        "showDeletedItems": !m.get("HideDeletedItems").and_then(Value::as_bool).unwrap_or(false),
    }))
}

async fn patch_message_list(state: &AppState, account: &Account, o: &Map<String, Value>) -> Result<(), Response> {
    if let Some(k) = o.keys().find(|k| !k.starts_with("@odata.") && !["conversationSortOrder", "showConversationAsTree", "showDeletedItems"].contains(&k.as_str())) {
        return Err(bad("BadRequest", &format!("Property '{k}' is not supported here.")));
    }
    let flag = |k: &str| match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(bad("BadRequest", &format!("{k} must be true or false."))),
    };
    let mut m: Vec<(String, Value)> = Vec::new();
    match o.get("conversationSortOrder") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if s == "newestOnTop" => m.push(("ConversationSortOrder".into(), json!(ORDER_NEWEST_TOP))),
        Some(Value::String(s)) if s == "newestOnBottom" => m.push(("ConversationSortOrder".into(), json!(ORDER_NEWEST_BOTTOM))),
        Some(_) => return Err(bad("BadRequest", "conversationSortOrder must be newestOnTop or newestOnBottom.")),
    }
    if let Some(b) = flag("showConversationAsTree")? {
        m.push(("ShowConversationAsTree".into(), json!(b)));
    }
    if let Some(b) = flag("showDeletedItems")? {
        m.push(("HideDeletedItems".into(), json!(!b)));
    }
    so::set_message_options(state, account, &m).await.map_err(store_error)
}
