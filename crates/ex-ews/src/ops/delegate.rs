//! GetDelegate / AddDelegate / UpdateDelegate / RemoveDelegate.
//!
//! Exchange keeps the list in the
//! local free/busy message, the per-folder permissions of the six default folders, the forwarding rule and
//! `publicDelegates` (send on behalf). Here: the owner's `delegates` setting (list, "view private items",
//! "receive copies of meeting messages", the meeting request delivery rule), the folder ACLs, and a
//! SendOnBehalf mailbox grant.

use super::error_message;
use crate::{
    Ctx, access,
    error::{EwsError, R},
    xml::{NS_M, NS_T, Node, Out},
};
use ex_store::{AccountKind, FolderRole, Trustee, folder_rights as fr, mailbox_rights};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The folders delegates get permissions on, in the order of `DelegatePermissionsType`
/// (`DelegateUserCollection.Folders`; FreeBusyData has no counterpart here).
const FOLDERS: [(FolderRole, &str); 6] = [
    (FolderRole::Calendar, "CalendarFolderPermissionLevel"),
    (FolderRole::Tasks, "TasksFolderPermissionLevel"),
    (FolderRole::Inbox, "InboxFolderPermissionLevel"),
    (FolderRole::Contacts, "ContactsFolderPermissionLevel"),
    (FolderRole::Notes, "NotesFolderPermissionLevel"),
    (FolderRole::Journal, "JournalFolderPermissionLevel"),
];

/// `DelegateFolderPermissionLevelType` <-> folder rights (`PermissionLevel` roles).
fn level_rights(level: &str) -> R<u32> {
    Ok(match level {
        "Editor" => fr::ROLE_EDITOR,
        "Author" => fr::ROLE_AUTHOR,
        "Reviewer" => fr::ROLE_REVIEWER,
        "None" => fr::ROLE_NONE,
        // `Custom` (and anything else) is not a level a request can set.
        _ => return Err(EwsError::new("ErrorInvalidDelegatePermission")),
    })
}

fn rights_level(rights: u32) -> &'static str {
    match rights {
        r if r == fr::ROLE_EDITOR => "Editor",
        r if r == fr::ROLE_AUTHOR => "Author",
        r if r == fr::ROLE_REVIEWER => "Reviewer",
        r if r == fr::ROLE_NONE || r == 0 => "None",
        _ => "Custom",
    }
}

// ------------------------------------------------------------------ stored settings

#[derive(Debug, Clone, Copy, Default)]
pub struct DelegateSettings {
    pub view_private: bool,
    pub copies: bool,
}

#[derive(Debug, Clone, Default)]
struct DelegateList {
    /// The stored object as it was read.
    read: serde_json::Map<String, Value>,
    /// Meeting request delivery (`DeliverMeetingRequestsType`); Exchange's default rule is ForwardAndDelete.
    rule: String,
    /// Delegate account id -> settings, in the order they were added.
    users: Vec<(i64, DelegateSettings)>,
}

const DEFAULT_RULE: &str = "DelegatesOnly";

async fn load_list(ctx: &Ctx) -> R<DelegateList> {
    let v = ctx.store().get_config(ctx.aid(), "delegates").await?.unwrap_or(Value::Null);
    let rule = v.get("rule").and_then(Value::as_str).unwrap_or(DEFAULT_RULE).to_owned();
    let users = v
        .get("users")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|u| {
                    Some((
                        u.get("id")?.as_i64()?,
                        DelegateSettings {
                            view_private: u.get("view_private").and_then(Value::as_bool).unwrap_or(false),
                            copies: u.get("copies").and_then(Value::as_bool).unwrap_or(false),
                        },
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut read = v.as_object().cloned().unwrap_or_default();
    // A list that was never written has the default rule; writing it back unchanged is no change.
    read.entry("rule").or_insert_with(|| json!(rule));
    Ok(DelegateList { read, rule, users })
}

async fn save_list(ctx: &Ctx, l: &DelegateList) -> R<()> {
    let users: Vec<Value> = l.users.iter().map(|(id, s)| json!({"id": id, "view_private": s.view_private, "copies": s.copies})).collect();
    let v = json!({"rule": l.rule, "users": users});
    const LIST: ex_store::Shape = ex_store::Shape::Record(&[("users", ex_store::Shape::Objects { id: "id", name: None, item: &ex_store::Shape::Record(&[]) })]);
    let after = v.as_object().cloned().unwrap_or_default();
    ctx.store().save_config_object(ctx.aid(), "delegates", l.read.clone(), after, LIST, &[]).await?;
    Ok(())
}

/// The setting of one delegate of the mailbox `ctx` is at (all false when it is none).
pub async fn delegate_settings(ctx: &Ctx, delegate: i64) -> R<DelegateSettings> {
    Ok(load_list(ctx).await?.users.iter().find(|(id, _)| *id == delegate).map(|(_, s)| *s).unwrap_or_default())
}

// ------------------------------------------------------------------ users

#[derive(Debug, Clone)]
struct Person {
    id: i64,
    address: String,
    display_name: String,
}

/// `DelegateUtilities.GetDelegateRecipient`.
async fn recipient(ctx: &Ctx, user: &Node) -> R<Person> {
    if user.t_text("DistinguishedUser").is_some_and(|d| d != "None") {
        return Err(EwsError::new("ErrorDistinguishedUserNotSupported"));
    }
    let smtp = user.t_text("PrimarySmtpAddress").map(str::trim).filter(|s| !s.is_empty());
    let Some(smtp) = smtp else {
        if user.t_text("SID").map(str::trim).filter(|s| !s.is_empty()).is_none() {
            return Err(EwsError::new("ErrorMissingUserIdInformation"));
        }
        // No directory SIDs here: a SID never maps to a user.
        return Err(EwsError::new("ErrorInvalidUserSid"));
    };
    let snap = ctx.snapshot().await?;
    let info = match snap.resolve(smtp) {
        Some(ex_directory::Recipient::Mailbox(a)) if a.kind != AccountKind::Public => a,
        _ => return Err(EwsError::new("ErrorDelegateNoUser")),
    };
    if let Some(dn) = user.t_text("DisplayName").map(str::trim).filter(|s| !s.is_empty())
        && !dn.eq_ignore_ascii_case(&info.display_name)
    {
        return Err(EwsError::msg(
            "ErrorInvalidDelegateUserId",
            format!("One or more UserId parameters are invalid. Make sure that the PrimarySmtpAddress, Sid and DisplayName properties refer to the same user when specified. Error: {dn}"),
        ));
    }
    Ok(Person { id: info.id, address: info.address.clone(), display_name: info.display_name.clone() })
}

/// The mailbox the request names, which the caller must be able to manage (owner or FullAccess).
async fn principal(ctx: &Ctx, req: &Node) -> R<Ctx> {
    let addr = req.m("Mailbox").and_then(|m| m.t_text("EmailAddress")).map(str::trim).unwrap_or_default();
    if addr.is_empty() {
        return Err(EwsError::new("ErrorMissingInformationEmailAddress"));
    }
    let t = access::mailbox_by_address(ctx, addr).await?;
    if !access::full_access(&t).await? {
        return Err(EwsError::new("ErrorAccessDenied"));
    }
    Ok(t)
}

struct Entry {
    person: Person,
    settings: DelegateSettings,
    /// Level per default folder in `FOLDERS` order (`None`: the delegate has no entry there).
    levels: Vec<Option<&'static str>>,
}

async fn folder_ids(ctx: &Ctx) -> Vec<Option<ex_store::Folder>> {
    let mut v = Vec::new();
    for (role, _) in FOLDERS {
        v.push(ctx.store().folder_by_role(ctx.aid(), role).await.ok().filter(|f| !f.hidden));
    }
    v
}

async fn load_entry(ctx: &Ctx, id: i64, settings: DelegateSettings, folders: &[Option<ex_store::Folder>]) -> R<Option<Entry>> {
    let snap = ctx.snapshot().await?;
    let Some(info) = snap.account(id) else { return Ok(None) };
    let mut levels = Vec::new();
    for (i, (role, _)) in FOLDERS.iter().enumerate() {
        let mut lvl = None;
        if let Some(f) = &folders[i] {
            for ace in ctx.store().folder_acl(f.id).await? {
                if ace.trustee == Trustee::Account(id) {
                    // Exchange masks the free/busy bits of the Calendar entry before naming the level.
                    let r = if *role == FolderRole::Calendar { ace.rights & !(fr::FREE_BUSY_SIMPLE | fr::FREE_BUSY_DETAILED) } else { ace.rights };
                    lvl = Some(rights_level(r));
                }
            }
        }
        levels.push(lvl);
    }
    Ok(Some(Entry { person: Person { id, address: info.address.clone(), display_name: info.display_name.clone() }, settings, levels }))
}

fn write_user(o: &mut Out, e: &Entry, permissions: bool) {
    o.start("t:DelegateUser", &[]);
    o.start("t:UserId", &[]);
    o.el("t:PrimarySmtpAddress", &e.person.address);
    o.el("t:DisplayName", &e.person.display_name);
    o.end("t:UserId");
    if permissions {
        o.start("t:DelegatePermissions", &[]);
        for (i, (_, name)) in FOLDERS.iter().enumerate() {
            if let Some(l) = e.levels[i] {
                o.el(&format!("t:{name}"), l);
            }
        }
        o.end("t:DelegatePermissions");
    }
    o.bool_el("t:ReceiveCopiesOfMeetingMessages", e.settings.copies);
    o.bool_el("t:ViewPrivateItems", e.settings.view_private);
    o.end("t:DelegateUser");
}

/// One `DelegateUserResponseMessageType`.
fn user_message(o: &mut Out, r: R<Option<String>>) {
    match r {
        Ok(x) => {
            o.start("m:DelegateUserResponseMessageType", &[("ResponseClass", "Success")]);
            o.el("m:ResponseCode", "NoError");
            if let Some(x) = x {
                o.raw(&x);
            }
            o.end("m:DelegateUserResponseMessageType");
        }
        Err(e) => error_message(o, "DelegateUserResponseMessageType", &e),
    }
}

/// The response wrapper: a failure before the first step is a message on the response itself.
fn respond(op: &str, pre: R<()>, messages: Vec<R<Option<String>>>, rule: Option<&str>) -> String {
    let mut o = Out::new();
    let name = format!("m:{op}Response");
    match pre {
        Err(e) => {
            o.start(&name, &[("xmlns:m", NS_M), ("xmlns:t", NS_T), ("ResponseClass", "Error")]);
            o.el("m:MessageText", &e.message);
            o.el("m:ResponseCode", e.code);
            o.el("m:DescriptiveLinkKey", "0");
            o.end(&name);
        }
        Ok(()) => {
            o.start(&name, &[("xmlns:m", NS_M), ("xmlns:t", NS_T), ("ResponseClass", "Success")]);
            o.el("m:ResponseCode", "NoError");
            if !messages.is_empty() {
                o.start("m:ResponseMessages", &[]);
                for m in messages {
                    user_message(&mut o, m);
                }
                o.end("m:ResponseMessages");
            }
            if let Some(r) = rule {
                o.el("m:DeliverMeetingRequests", r);
            }
            o.end(&name);
        }
    }
    o.finish()
}

fn valid_rule(s: &str) -> bool {
    matches!(s, "DelegatesOnly" | "DelegatesAndMe" | "DelegatesAndSendInformationToMe" | "NoForward")
}

// ------------------------------------------------------------------ GetDelegate

pub async fn get_delegate(ctx: &Ctx, req: &Node) -> R<String> {
    let include = req.attr_bool("IncludePermissions").unwrap_or(false);
    let t = match principal(ctx, req).await {
        Ok(t) => t,
        Err(e) => return Ok(respond("GetDelegate", Err(e), vec![], None)),
    };
    let list = load_list(&t).await?;
    let folders = folder_ids(&t).await;
    let mut out: Vec<R<Option<String>>> = Vec::new();
    let wanted = req.t("UserIds");
    let step = |e: &Entry| {
        let mut o = Out::new();
        write_user(&mut o, e, include);
        o.finish()
    };
    match wanted {
        Some(ids) => {
            for u in ids.children.iter().filter(|c| c.name == "UserId") {
                let r: R<Option<String>> = async {
                    let p = recipient(ctx, u).await?;
                    let Some((_, s)) = list.users.iter().find(|(id, _)| *id == p.id) else { return Err(EwsError::new("ErrorNotDelegate")) };
                    let e = load_entry(&t, p.id, *s, &folders).await?.ok_or_else(|| EwsError::new("ErrorNotDelegate"))?;
                    Ok(Some(step(&e)))
                }
                .await;
                out.push(r);
            }
        }
        None => {
            for (id, s) in &list.users {
                let r = match load_entry(&t, *id, *s, &folders).await {
                    Ok(Some(e)) => Ok(Some(step(&e))),
                    // The delegate no longer exists in the directory.
                    Ok(None) => Err(EwsError::new("ErrorDelegateNoUser")),
                    Err(e) => Err(e),
                };
                out.push(r);
            }
        }
    }
    Ok(respond("GetDelegate", Ok(()), out, Some(&list.rule)))
}

// ------------------------------------------------------------------ saving

/// Applies a delegate's requested folder levels (`UpdateXsoDelegateUser` + `UpdateFolderPermissions`): a listed
/// level replaces the entry (Calendar keeps/gets the free/busy rights), unlisted folders stay as they are.
async fn apply_levels(t: &Ctx, person: &Person, perms: Option<&Node>, folders: &[Option<ex_store::Folder>]) -> R<Vec<(usize, u32)>> {
    let mut changes = Vec::new();
    let Some(p) = perms else { return Ok(changes) };
    for (i, (role, name)) in FOLDERS.iter().enumerate() {
        let Some(l) = p.t_text(name).map(str::trim) else { continue };
        if l == "Default" {
            continue;
        }
        let mut rights = level_rights(l)?;
        let Some(f) = &folders[i] else { continue };
        if *role == FolderRole::Calendar {
            // Details unless the entry had less.
            let cur = t.store().folder_acl(f.id).await?.into_iter().find(|a| a.trustee == Trustee::Account(person.id));
            let fb = match cur {
                Some(a) if a.rights & fr::FREE_BUSY_DETAILED == 0 && a.rights & fr::FREE_BUSY_SIMPLE != 0 => fr::FREE_BUSY_SIMPLE,
                Some(a) if a.rights & (fr::FREE_BUSY_SIMPLE | fr::FREE_BUSY_DETAILED) == 0 => 0,
                _ => fr::FREE_BUSY_SIMPLE | fr::FREE_BUSY_DETAILED,
            };
            rights |= fb;
        }
        changes.push((i, rights));
    }
    Ok(changes)
}

async fn write_levels(t: &Ctx, person: &Person, changes: &[(usize, u32)], folders: &[Option<ex_store::Folder>]) -> R<()> {
    for (i, rights) in changes {
        if let Some(f) = &folders[*i] {
            t.store().set_folder_ace(f.id, Trustee::Account(person.id), *rights).await?;
        }
    }
    Ok(())
}

/// `DelegateUser.Validate`: copies of meeting messages need Editor on the Calendar.
async fn validate_copies(t: &Ctx, person: &Person, settings: &DelegateSettings, pending: &[(usize, u32)], folders: &[Option<ex_store::Folder>]) -> R<()> {
    if !settings.copies {
        return Ok(());
    }
    let cal = FOLDERS.iter().position(|(r, _)| *r == FolderRole::Calendar).unwrap_or(0);
    let rights = match pending.iter().find(|(i, _)| *i == cal) {
        Some((_, r)) => Some(*r),
        None => match &folders[cal] {
            Some(f) => t.store().folder_acl(f.id).await?.into_iter().find(|a| a.trustee == Trustee::Account(person.id)).map(|a| a.rights),
            None => None,
        },
    };
    let editor = rights.is_some_and(|r| r & !(fr::FREE_BUSY_SIMPLE | fr::FREE_BUSY_DETAILED) == fr::ROLE_EDITOR);
    if editor {
        Ok(())
    } else {
        Err(EwsError::msg("ErrorDelegateValidationFailed", "The delegate must have Editor permissions on the Calendar folder to be able to receive copies of meeting messages."))
    }
}

fn parse_settings(u: &Node, base: DelegateSettings) -> DelegateSettings {
    DelegateSettings {
        copies: u.t_text("ReceiveCopiesOfMeetingMessages").and_then(crate::xml::parse_bool).unwrap_or(base.copies),
        view_private: u.t_text("ViewPrivateItems").and_then(crate::xml::parse_bool).unwrap_or(base.view_private),
    }
}

fn rule_of(req: &Node) -> R<Option<String>> {
    match req.m("DeliverMeetingRequests").map(|n| n.trimmed().to_owned()) {
        Some(r) if valid_rule(&r) => Ok(Some(r)),
        Some(_) => Err(EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: invalid DeliverMeetingRequests.")),
        None => Ok(None),
    }
}

// ------------------------------------------------------------------ AddDelegate

pub async fn add_delegate(ctx: &Ctx, req: &Node) -> R<String> {
    let t = match principal(ctx, req).await {
        Ok(t) => t,
        Err(e) => return Ok(respond("AddDelegate", Err(e), vec![], None)),
    };
    let rule = rule_of(req)?;
    let users = super::typed_children(req.m("DelegateUsers"));
    if users.is_empty() {
        return Err(EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: DelegateUsers is missing."));
    }
    let mut list = load_list(&t).await?;
    let folders = folder_ids(&t).await;
    let mut out = Vec::new();
    let mut saved = false;
    for u in users {
        let r: R<Option<String>> = async {
            let p = recipient(ctx, u.t("UserId").ok_or_else(|| EwsError::new("ErrorMissingUserIdInformation"))?).await?;
            // DelegateUserCollection.CheckValue
            if p.id == t.acct.id {
                return Err(EwsError::new("ErrorDelegateCannotAddOwner"));
            }
            if list.users.iter().any(|(id, _)| *id == p.id) {
                return Err(EwsError::new("ErrorDelegateAlreadyExists"));
            }
            let settings = parse_settings(u, DelegateSettings::default());
            let changes = apply_levels(&t, &p, u.t("DelegatePermissions"), &folders).await?;
            validate_copies(&t, &p, &settings, &changes, &folders).await?;
            write_levels(&t, &p, &changes, &folders).await?;
            // Delegates may send on behalf of the mailbox (`publicDelegates`).
            t.store().grant_mailbox_rights(t.aid(), Trustee::Account(p.id), mailbox_rights::SEND_ON_BEHALF, None).await?;
            list.users.push((p.id, settings));
            saved = true;
            let e = load_entry(&t, p.id, settings, &folders).await?.ok_or_else(|| EwsError::new("ErrorDelegateNoUser"))?;
            let mut x = Out::new();
            write_user(&mut x, &e, false);
            Ok(Some(x.finish()))
        }
        .await;
        out.push(r);
    }
    if let Some(r) = rule {
        list.rule = r;
        saved = true;
    }
    if saved {
        save_list(&t, &list).await?;
    }
    Ok(respond("AddDelegate", Ok(()), out, None))
}

// ------------------------------------------------------------------ UpdateDelegate

pub async fn update_delegate(ctx: &Ctx, req: &Node) -> R<String> {
    let rule = rule_of(req)?;
    let users = req.m("DelegateUsers");
    if users.is_none() && rule.is_none() {
        return Ok(respond("UpdateDelegate", Err(EwsError::msg("ErrorInvalidRequest", "The UpdateDelegate request must contain DelegateUsers or DeliverMeetingRequests.")), vec![], None));
    }
    let t = match principal(ctx, req).await {
        Ok(t) => t,
        Err(e) => return Ok(respond("UpdateDelegate", Err(e), vec![], None)),
    };
    let mut list = load_list(&t).await?;
    let folders = folder_ids(&t).await;
    let mut out = Vec::new();
    for u in super::typed_children(users) {
        let r: R<Option<String>> = async {
            let p = recipient(ctx, u.t("UserId").ok_or_else(|| EwsError::new("ErrorMissingUserIdInformation"))?).await?;
            let Some(pos) = list.users.iter().position(|(id, _)| *id == p.id) else { return Err(EwsError::new("ErrorNotDelegate")) };
            let settings = parse_settings(u, list.users[pos].1);
            let changes = apply_levels(&t, &p, u.t("DelegatePermissions"), &folders).await?;
            validate_copies(&t, &p, &settings, &changes, &folders).await?;
            write_levels(&t, &p, &changes, &folders).await?;
            list.users[pos].1 = settings;
            let e = load_entry(&t, p.id, settings, &folders).await?.ok_or_else(|| EwsError::new("ErrorDelegateNoUser"))?;
            let mut x = Out::new();
            write_user(&mut x, &e, false);
            Ok(Some(x.finish()))
        }
        .await;
        out.push(r);
    }
    if let Some(r) = rule {
        list.rule = r;
    }
    save_list(&t, &list).await?;
    // Exchange answers a rule-only update without per-user messages.
    Ok(respond("UpdateDelegate", Ok(()), out, None))
}

// ------------------------------------------------------------------ RemoveDelegate

pub async fn remove_delegate(ctx: &Ctx, req: &Node) -> R<String> {
    let t = match principal(ctx, req).await {
        Ok(t) => t,
        Err(e) => return Ok(respond("RemoveDelegate", Err(e), vec![], None)),
    };
    let users = super::typed_children(req.m("UserIds"));
    if users.is_empty() {
        return Err(EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: UserIds is missing."));
    }
    let mut list = load_list(&t).await?;
    let folders = folder_ids(&t).await;
    let mut out = Vec::new();
    let mut gone: BTreeMap<i64, ()> = BTreeMap::new();
    for u in users {
        let r: R<Option<String>> = async {
            let p = recipient(ctx, u).await?;
            let Some(pos) = list.users.iter().position(|(id, _)| *id == p.id) else { return Err(EwsError::new("ErrorNotDelegate")) };
            list.users.remove(pos);
            gone.insert(p.id, ());
            Ok(None)
        }
        .await;
        out.push(r);
    }
    // Save: drop the folder entries and the send-on-behalf right of the removed delegates.
    for id in gone.keys() {
        for f in folders.iter().flatten() {
            // A folder where the delegate has no entry is fine.
            match t.store().remove_folder_ace(f.id, Trustee::Account(*id)).await {
                Ok(()) | Err(ex_store::Error::NotFound) => {}
                Err(e) => return Err(e.into()),
            }
        }
        match t.store().revoke_mailbox_rights(t.aid(), Trustee::Account(*id), mailbox_rights::SEND_ON_BEHALF).await {
            Ok(_) | Err(ex_store::Error::NotFound) => {}
            Err(e) => return Err(e.into()),
        }
    }
    save_list(&t, &list).await?;
    Ok(respond("RemoveDelegate", Ok(()), out, None))
}

