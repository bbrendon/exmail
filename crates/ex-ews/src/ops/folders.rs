//! Folder operations.

use std::collections::HashSet;
use super::{close, message, open, require, typed_children};
use crate::{
    Ctx, access,
    error::{EwsError, R},
    render::{self, Shape, folder_element, resolve_folder},
    xml::{Node, Out},
};
use access::need;
use ex_store::{Flags, Folder, FolderRole};

fn folder_ref_xml(ctx: &Ctx, f: &Folder) -> String {
    let mut o = Out::new();
    o.start("m:Folders", &[]);
    let el = format!("t:{}", folder_element(&f.folder_class));
    o.start(&el, &[]);
    render::write_folder_id(ctx, &mut o, "t:FolderId", f);
    o.end(&el);
    o.end("m:Folders");
    o.finish()
}

pub async fn get_folder(ctx: &Ctx, req: &Node) -> R<String> {
    // Lab: no FolderShape is a plain ErrorInvalidRequest fault, no FolderIds an ErrorInvalidOperation "Id is malformed." one.
    let shape = Shape::parse(Some(req.m("FolderShape").ok_or_else(|| EwsError::new("ErrorInvalidRequest"))?), false)?;
    let ids = typed_children(Some(req.m("FolderIds").ok_or_else(|| EwsError::msg("ErrorInvalidOperation", "Id is malformed."))?));
    let mut o = Out::new();
    open(&mut o, "GetFolder");
    for id in ids {
        let r: R<String> = async {
            let (ctx, f) = resolve_folder(ctx, id, need::VISIBLE).await?;
            let all = render::visible_folders(&ctx).await?;
            let mut x = Out::new();
            x.start("m:Folders", &[]);
            render::write_folder(&ctx, &mut x, &f, &all, &shape).await?;
            x.end("m:Folders");
            Ok(x.finish())
        }
        .await;
        message(&mut o, "GetFolderResponseMessage", r);
    }
    close(&mut o, "GetFolder");
    Ok(o.finish())
}

const FIND_LIMIT: usize = 1000;

pub async fn find_folder(ctx: &Ctx, req: &Node) -> R<String> {
    let shape = Shape::parse(req.m("FolderShape"), false)?;
    let mut soft_deleted = false;
    let deep = match req.attr("Traversal") {
        Some("Deep") => true,
        Some("Shallow") | None => false,
        // Lab: FindFolder with the SoftDeleted traversal answers (per parent folder) ErrorInternalServerError, "Cannot query
        // rows in a table." (the MAPI contents table of the folder cannot be opened with the soft-delete flag).
        Some("SoftDeleted") => {
            soft_deleted = true;
            false
        }
        // Lab: a value outside FolderQueryTraversal fails deserialization (ErrorInvalidRequest fault).
        Some(_) => return Err(EwsError::new("ErrorInvalidRequest")),
    };
    let paged = req.m("IndexedPageFolderView").is_some();
    let from_end = req.m("IndexedPageFolderView").and_then(|v| v.attr("BasePoint")) == Some("End");
    let restriction = req.m("Restriction").and_then(|r| r.children.first());
    let (offset, max) = match req.m("IndexedPageFolderView") {
        Some(v) => (
            v.attr("Offset").and_then(|s| s.parse::<usize>().ok()).unwrap_or(0),
            v.attr("MaxEntriesReturned").and_then(|s| s.parse::<usize>().ok()).unwrap_or(FIND_LIMIT).min(FIND_LIMIT),
        ),
        None => (0, FIND_LIMIT),
    };
    let parents = typed_children(Some(require(req.m("ParentFolderIds"), "ParentFolderIds")?));
    // The filter converters check the path of every leaf (`ErrorUnsupportedPathForQuery`, ...); answered in the
    // response message.
    if let Some(r) = restriction
        && let Err(e) = crate::uricaps::check_restriction(r, true)
    {
        let mut o = Out::new();
        open(&mut o, "FindFolder");
        message(&mut o, "FindFolderResponseMessage", Err(e));
        close(&mut o, "FindFolder");
        return Ok(o.finish());
    }
    let mut o = Out::new();
    open(&mut o, "FindFolder");
    for p in parents {
        let r: R<String> = async {
            let (ctx, parent) = resolve_folder(ctx, p, need::VISIBLE).await?;
            if soft_deleted {
                return Err(EwsError::msg("ErrorInternalServerError", "An internal server error occurred. The operation failed., Cannot query rows in a table."));
            }
            let all = render::visible_folders(&ctx).await?;
            let mut list: Vec<&Folder> = Vec::new();
            collect(&all, parent.id, deep, &mut list);
            if let Some(r) = restriction {
                let mut kept = Vec::with_capacity(list.len());
                for f in list {
                    if folder_matches(r, f)? {
                        kept.push(f);
                    }
                }
                list = kept;
            }
            let total = list.len();
            // Lab: BasePoint End counts the offset from the last folder; the page keeps the listing's order.
            let (skip, take) = if from_end { (total.saturating_sub(offset).saturating_sub(max), max.min(total.saturating_sub(offset))) } else { (offset, max) };
            let page: Vec<&&Folder> = list.iter().skip(skip).take(take).collect();
            let last = offset + page.len() >= total;
            let mut x = Out::new();
            // Live capture: IndexedPagingOffset is only present when the request had an IndexedPageFolderView.
            let next = (offset + page.len()).to_string();
            let mut attrs: Vec<(&str, &str)> = Vec::new();
            if paged {
                attrs.push(("IndexedPagingOffset", &next));
            }
            let total_s = total.to_string();
            attrs.push(("TotalItemsInView", &total_s));
            attrs.push(("IncludesLastItemInRange", if last { "true" } else { "false" }));
            x.start("m:RootFolder", &attrs);
            x.start("t:Folders", &[]);
            for f in page {
                render::write_folder(&ctx, &mut x, f, &all, &shape).await?;
            }
            x.end("t:Folders");
            x.end("m:RootFolder");
            Ok(x.finish())
        }
        .await;
        message(&mut o, "FindFolderResponseMessage", r);
    }
    close(&mut o, "FindFolder");
    Ok(o.finish())
}

/// One `FieldURI` of a folder as text (`None`: the property is not set).
fn folder_field(n: &Node, f: &Folder) -> Option<Option<String>> {
    let uri = n.attr("FieldURI")?.to_ascii_lowercase();
    match (n.name.as_str(), uri.as_str()) {
        ("FieldURI", "folder:displayname") => Some(Some(f.display_name.clone())),
        ("FieldURI", "folder:folderclass") => Some((!f.folder_class.is_empty()).then(|| f.folder_class.clone())),
        _ => Some(None),
    }
}

/// A restriction against a folder (`FindFolder` `Restriction`): And / Or / Not / Exists / comparisons / Contains on the
/// folder's `DisplayName` and `FolderClass`; any other property is not set.
fn folder_matches(expr: &Node, f: &Folder) -> R<bool> {
    let bad = || EwsError::new("ErrorInvalidRestriction");
    let kids = || typed_children(Some(expr));
    let field = |e: &Node| e.children.iter().find(|c| c.ns == crate::xml::NS_T && matches!(c.name.as_str(), "FieldURI" | "IndexedFieldURI" | "ExtendedFieldURI")).and_then(|c| folder_field(c, f));
    Ok(match expr.name.as_str() {
        "And" => {
            let mut r = true;
            for c in kids() {
                r &= folder_matches(c, f)?;
            }
            r
        }
        "Or" => {
            let mut r = false;
            for c in kids() {
                r |= folder_matches(c, f)?;
            }
            r
        }
        "Not" => !folder_matches(kids().first().ok_or_else(bad)?, f)?,
        "Exists" => field(expr).ok_or_else(bad)?.is_some(),
        "IsEqualTo" | "IsNotEqualTo" | "IsGreaterThan" | "IsGreaterThanOrEqualTo" | "IsLessThan" | "IsLessThanOrEqualTo" => {
            let lhs = field(expr).ok_or_else(bad)?;
            let rhs = expr.t("FieldURIOrConstant").and_then(|c| c.t("Constant")).and_then(|k| k.attr("Value")).ok_or_else(bad)?;
            let ord = lhs.as_ref().map(|l| l.to_lowercase().cmp(&rhs.to_lowercase()));
            match (expr.name.as_str(), ord) {
                ("IsEqualTo", o) => o == Some(std::cmp::Ordering::Equal),
                ("IsNotEqualTo", o) => o != Some(std::cmp::Ordering::Equal),
                ("IsGreaterThan", Some(o)) => o.is_gt(),
                ("IsGreaterThanOrEqualTo", Some(o)) => o.is_ge(),
                ("IsLessThan", Some(o)) => o.is_lt(),
                ("IsLessThanOrEqualTo", Some(o)) => o.is_le(),
                _ => false,
            }
        }
        "Contains" => {
            let hay = field(expr).ok_or_else(bad)?;
            let needle = expr.t("Constant").and_then(|k| k.attr("Value")).ok_or_else(bad)?;
            let exact = expr.attr("ContainmentComparison") == Some("Exact");
            let norm = |s: &str| if exact { s.to_owned() } else { s.to_lowercase() };
            let (h, n) = (norm(&hay.unwrap_or_default()), norm(needle));
            match expr.attr("ContainmentMode").unwrap_or("Substring") {
                "FullString" => h == n,
                "Prefixed" => h.starts_with(&n),
                "PrefixOnWords" => h.split_whitespace().any(|w| w.starts_with(&n)),
                _ => h.contains(&n),
            }
        }
        other => return Err(EwsError::msg("ErrorInvalidRestriction", format!("Unsupported restriction element {other}."))),
    })
}

/// Children of `parent`, depth first when `deep`; siblings sorted by name as Exchange lists them (live capture).
pub(crate) fn collect<'a>(all: &'a [Folder], parent: i64, deep: bool, out: &mut Vec<&'a Folder>) {
    let mut kids: Vec<&Folder> = all.iter().filter(|f| f.parent_id == Some(parent)).collect();
    kids.sort_by_key(|f| f.display_name.to_lowercase());
    for f in kids {
        out.push(f);
        if deep {
            collect(all, f.id, true, out);
        }
    }
}

/// Creates the folder `f` of a request under `parent` (the body of one `CreateFolder` message).
async fn create_in(ctx: &Ctx, parent: &Folder, f: &Node) -> R<Folder> {
    let name = f.t_text("DisplayName").unwrap_or_default();
    if name.is_empty() {
        return Err(folder_save_property_error("folder:DisplayName"));
    }
    let class = f.t_text("FolderClass").map(str::to_owned).unwrap_or_else(|| {
        match f.name.as_str() {
            "CalendarFolder" => "IPF.Appointment",
            "ContactsFolder" => "IPF.Contact",
            "TasksFolder" => "IPF.Task",
            // Lab: a plain Folder created without FolderClass has none (FindFolder shows no FolderClass).
            _ => "",
        }
        .to_owned()
    });
    // The ExtendedProperty children are set on the created folder (`ExtendedPropertyProperty.Set`).
    let ext_changes = crate::extprops::changes_of_container(f)?;
    // A permission set of the request replaces what the folder got from its
    // parent; an invalid one stops the folder from being created.
    let permissions = match f.t("PermissionSet") {
        Some(set) => Some(permission_entries(ctx, set).await?),
        None => None,
    };
    // `folder:PolicyTag` of a new folder (`FolderPolicyTagProperty.Set`): an unusable tag stops the folder.
    let policy_tag = match f.t("PolicyTag") {
        Some(t) => super::retention_tag::explicit_tag(t)?,
        None => None,
    };
    if let Some(tag) = policy_tag {
        super::retention_tag::check(ctx.store(), ctx.aid(), tag).await?;
    }
    let archive_tag = match f.t("ArchiveTag") {
        Some(t) => super::retention_tag::explicit_tag(t)?,
        None => None,
    };
    if let Some(tag) = archive_tag {
        super::retention_tag::check_archive(ctx.store(), ctx.aid(), tag).await?;
    }
    let mut created = ctx.store().create_client_folder(ctx.aid(), parent.id, name, &class, ctx.caller.id).await.map_err(|e| match e {
        // Lab: the folder exists text has the folder name appended.
        ex_store::Error::Conflict(n) => EwsError::msg("ErrorFolderExists", format!("A folder with the specified name already exists., Could not create folder {n}.")),
        other => other.into(),
    })?;
    if let Some(named) = permissions {
        set_permissions(ctx, &created, named, true).await?;
    }
    if let Some(tag) = policy_tag {
        ex_directory::mrm::assign_folder_tag(ctx.store(), ctx.aid(), created.id, Some(tag)).await?;
        created = ctx.store().folder(ctx.aid(), created.id).await?;
    }
    if let Some(tag) = archive_tag {
        ex_directory::mrm::assign_folder_archive_tag(ctx.store(), ctx.aid(), created.id, Some(tag)).await?;
        created = ctx.store().folder(ctx.aid(), created.id).await?;
    }
    if !ext_changes.is_empty() {
        crate::extprops::apply_folder(ctx, created.id, &ext_changes).await?;
        created = ctx.store().folder(ctx.aid(), created.id).await?;
    }
    Ok(created)
}

pub async fn create_folder(ctx: &Ctx, req: &Node) -> R<String> {
    let parent_node = require(req.m("ParentFolderId"), "ParentFolderId")?;
    let parent_ref = parent_node.children.first().ok_or_else(|| EwsError::new("ErrorInvalidFolderId"))?;
    let folders = typed_children(Some(require(req.m("Folders"), "Folders")?));
    let mut o = Out::new();
    open(&mut o, "CreateFolder");
    for f in folders {
        let r: R<String> = async {
            let (ctx, parent) = resolve_folder(ctx, parent_ref, need::SUBFOLDER).await?;
            let created = ex_store::events::one_save(create_in(&ctx, &parent, f)).await?;
            Ok(folder_ref_xml(&ctx, &created))
        }
        .await;
        message(&mut o, "CreateFolderResponseMessage", r);
    }
    close(&mut o, "CreateFolder");
    Ok(o.finish())
}

/// `CreateFolderPath`: creates the folders of `RelativeFolderPath` one below the other, starting under `ParentFolderId`, one
/// `FolderInfoResponseMessage` per step.
// A step that fails leaves no parent (`ErrorParentFolderNotFound` for
// the later steps); a distinguished folder is refused; a `FolderClass` on a typed folder (calendar, contacts, tasks) is
// `ErrorNoFolderClassOverride` (`ValidateCreate`).
pub async fn create_folder_path(ctx: &Ctx, req: &Node) -> R<String> {
    let parent_node = require(req.m("ParentFolderId"), "ParentFolderId")?;
    let parent_ref = parent_node.children.first().ok_or_else(|| EwsError::new("ErrorInvalidFolderId"))?;
    let path = typed_children(Some(require(req.m("RelativeFolderPath"), "RelativeFolderPath")?));
    if path.is_empty() {
        // `ThrowIfNullOrEmpty` (an ArgumentException): the schema's `NonEmptyArrayOfFoldersType`.
        return Err(EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: the element RelativeFolderPath is empty."));
    }
    // `PreExecuteCommand`: the parent is resolved once; a missing one is `ErrorParentFolderNotFound` for every step.
    let mut current = match resolve_folder(ctx, parent_ref, need::SUBFOLDER).await {
        Ok(p) => Some(p),
        Err(e) if matches!(e.code, "ErrorFolderNotFound" | "ErrorItemNotFound") => None,
        Err(e) => return Err(e),
    };
    let mut o = Out::new();
    open(&mut o, "CreateFolderPath");
    for f in path {
        let step: R<(Ctx, Folder)> = async {
            let (tctx, parent) = current.take().ok_or_else(|| EwsError::new("ErrorParentFolderNotFound"))?;
            if f.t("DistinguishedFolderId").is_some() {
                return Err(EwsError::msg("ErrorInvalidOperation", "Distinguished folders cannot be created."));
            }
            if f.name != "Folder" && f.t_text("FolderClass").is_some_and(|c| !c.is_empty()) {
                return Err(EwsError::new("ErrorNoFolderClassOverride"));
            }
            let want = f.t_text("DisplayName").unwrap_or_default();
            let existing = if want.is_empty() {
                None
            } else {
                let all = tctx.store().folders(tctx.aid()).await?;
                all.into_iter().find(|c| c.parent_id == Some(parent.id) && !c.deleted && c.display_name.eq_ignore_ascii_case(want) && folder_element(&c.folder_class) == f.name)
            };
            let folder = match existing {
                Some(e) => e,
                None => ex_store::events::one_save(create_in(&tctx, &parent, f)).await?,
            };
            Ok((tctx, folder))
        }
        .await;
        match step {
            Ok((tctx, folder)) => {
                let xml = folder_ref_xml(&tctx, &folder);
                current = Some((tctx, folder));
                message(&mut o, "CreateFolderPathResponseMessage", Ok(xml));
            }
            Err(e) => message(&mut o, "CreateFolderPathResponseMessage", Err(e)),
        }
    }
    close(&mut o, "CreateFolderPath");
    Ok(o.finish())
}

pub async fn delete_folder(ctx: &Ctx, req: &Node) -> R<String> {
    let dt = req.attr("DeleteType").unwrap_or("HardDelete").to_owned();
    let ids = typed_children(Some(require(req.m("FolderIds"), "FolderIds")?));
    let mut o = Out::new();
    open(&mut o, "DeleteFolder");
    for id in ids {
        let r: R<String> = async {
            let (ctx, f) = resolve_folder(ctx, id, need::OWNER).await?;
            if f.role().is_some() || render::is_dumpster(&f) {
                return Err(EwsError::new("ErrorDeleteDistinguishedFolder"));
            }
            match dt.as_str() {
                "HardDelete" => {
                    purge_tree(&ctx, f.id).await.map_err(delete_error)?;
                    ctx.store().delete_folder(ctx.aid(), f.id).await?
                }
                "SoftDelete" => ctx.store().delete_folder(ctx.aid(), f.id).await?,
                "MoveToDeletedItems" => {
                    let deleted = ctx.store().folder_by_role(ctx.aid(), FolderRole::DeletedItems).await?;
                    // A folder already below Deleted Items is removed for good.
                    let all = ctx.store().folders(ctx.aid()).await?;
                    let mut cur = f.parent_id;
                    let mut inside = false;
                    while let Some(p) = cur {
                        if p == deleted.id {
                            inside = true;
                            break;
                        }
                        cur = all.iter().find(|x| x.id == p).and_then(|x| x.parent_id);
                    }
                    if inside {
                        ctx.store().delete_folder(ctx.aid(), f.id).await?;
                    } else {
                        ctx.store().update_folder(ctx.aid(), f.id, None, Some(deleted.id)).await?;
                    }
                }
                _ => return Err(EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: invalid DeleteType.")),
            }
            Ok(String::new())
        }
        .await;
        message(&mut o, "DeleteFolderResponseMessage", r);
    }
    close(&mut o, "DeleteFolder");
    Ok(o.finish())
}

/// Lab: `ErrorFolderSavePropertyError`, `MessageXml` names the property.
fn folder_save_property_error(uri: &str) -> EwsError {
    let mut e = EwsError::msg("ErrorFolderSavePropertyError", "The folder save operation failed due to invalid property values.");
    let mut o = Out::new();
    o.empty("t:FieldURI", &[("FieldURI", uri)]);
    e.message_xml = Some(o.finish());
    e
}

/// The rights an EWS `Permission` / `CalendarPermission` entry stands for: its level, or for `Custom` (or no level) the single
/// members (MS-OXCPERM bits).
fn permission_rights(e: &Node) -> R<u32> {
    use ex_store::folder_rights as fr;
    let level = e.t_text("PermissionLevel").or_else(|| e.t_text("CalendarPermissionLevel")).map(str::trim);
    let flag = |n: &str| e.t_text(n).and_then(crate::xml::parse_bool).unwrap_or(false);
    Ok(match level {
        Some("Owner") => fr::ROLE_OWNER,
        Some("PublishingEditor") => fr::ROLE_PUBLISHING_EDITOR,
        Some("Editor") => fr::ROLE_EDITOR,
        Some("PublishingAuthor") => fr::ROLE_PUBLISHING_AUTHOR,
        Some("Author") => fr::ROLE_AUTHOR,
        Some("NoneditingAuthor") => fr::ROLE_NONEDITING_AUTHOR,
        Some("Reviewer") => fr::ROLE_REVIEWER,
        Some("Contributor") => fr::ROLE_CONTRIBUTOR,
        Some("None") => fr::ROLE_NONE,
        Some("FreeBusyTimeOnly") => fr::ROLE_AVAILABILITY_ONLY,
        Some("FreeBusyTimeAndSubjectAndLocation") => fr::ROLE_LIMITED_DETAILS,
        None | Some("Custom") => {
            let mut r = 0;
            for (n, bit) in [("CanCreateItems", fr::CREATE), ("CanCreateSubFolders", fr::CREATE_SUBFOLDER), ("IsFolderOwner", fr::OWNER), ("IsFolderVisible", fr::VISIBLE), ("IsFolderContact", fr::CONTACT)] {
                if flag(n) {
                    r |= bit;
                }
            }
            r |= match e.t_text("EditItems") {
                Some("All") => fr::EDIT_ANY,
                Some("Owned") => fr::EDIT_OWNED,
                _ => 0,
            };
            r |= match e.t_text("DeleteItems") {
                Some("All") => fr::DELETE_ANY,
                Some("Owned") => fr::DELETE_OWNED,
                _ => 0,
            };
            r |= match e.t_text("ReadItems") {
                Some("FullDetails") => fr::READ_ANY,
                Some("TimeAndSubjectAndLocation") => fr::FREE_BUSY_DETAILED | fr::FREE_BUSY_SIMPLE,
                Some("TimeOnly") => fr::FREE_BUSY_SIMPLE,
                _ => 0,
            };
            r
        }
        Some(_) => return Err(EwsError::new("ErrorInvalidRequest")),
    })
}

/// `SetFolderField` / `AppendToFolderField` of `folder:PermissionSet`: the entries of the request are written to the folder's
/// ACL. A Set also removes the entries of other users that the request does not list (the Default and Anonymous entries stay).
async fn apply_permission_set(ctx: &Ctx, f: &Folder, u: &Node) -> R<()> {
    let set = u.children.iter().find_map(|c| c.t("PermissionSet")).ok_or_else(|| EwsError::new("ErrorInvalidRequest"))?;
    let named = permission_entries(ctx, set).await?;
    set_permissions(ctx, f, named, u.name == "SetFolderField").await
}

/// The entries of a `PermissionSet` element.
async fn permission_entries(ctx: &Ctx, set: &Node) -> R<Vec<(ex_store::Trustee, u32)>> {
    use ex_store::Trustee;
    let entries: Vec<&Node> = set.children.iter().filter(|c| matches!(c.name.as_str(), "Permissions" | "CalendarPermissions")).flat_map(|c| c.children.iter()).collect();
    let snap = ctx.snapshot().await?;
    let mut named: Vec<(Trustee, u32)> = Vec::new();
    for e in entries {
        let user = e.t("UserId").ok_or_else(|| EwsError::new("ErrorInvalidRequest"))?;
        let trustee = match user.t_text("DistinguishedUser") {
            Some("Default") => Trustee::Default,
            Some("Anonymous") => Trustee::Anonymous,
            Some(_) => return Err(EwsError::new("ErrorInvalidRequest")),
            None => {
                let smtp = user.t_text("PrimarySmtpAddress").ok_or_else(|| EwsError::new("ErrorInvalidUserSid"))?;
                match snap.resolve(smtp.trim()) {
                    Some(ex_directory::Recipient::Mailbox(a)) => Trustee::Account(a.id),
                    Some(ex_directory::Recipient::Group(g)) => Trustee::Group(g.id),
                    _ => return Err(EwsError::new("ErrorInvalidUserSid")),
                }
            }
        };
        named.push((trustee, permission_rights(e)?));
    }
    Ok(named)
}

/// Writes the entries; with `replace` the others go, and Default and Anonymous keep no right unless named.
async fn set_permissions(ctx: &Ctx, f: &Folder, named: Vec<(ex_store::Trustee, u32)>, replace: bool) -> R<()> {
    use ex_store::Trustee;
    if replace {
        for ace in ctx.store().folder_acl(f.id).await? {
            if named.iter().any(|(t, _)| *t == ace.trustee) {
                continue;
            }
            if matches!(ace.trustee, Trustee::Default | Trustee::Anonymous) {
                ctx.store().set_folder_ace(f.id, ace.trustee, 0).await?;
            } else {
                ctx.store().remove_folder_ace(f.id, ace.trustee).await?;
            }
        }
    }
    for (t, r) in named {
        ctx.store().set_folder_ace(f.id, t, r).await?;
    }
    Ok(())
}

pub async fn update_folder(ctx: &Ctx, req: &Node) -> R<String> {
    let changes = typed_children(Some(require(req.m("FolderChanges"), "FolderChanges")?));
    let mut o = Out::new();
    open(&mut o, "UpdateFolder");
    for ch in changes {
        let r: R<String> = async {
            let target = ch.children.iter().find(|c| matches!(c.name.as_str(), "FolderId" | "DistinguishedFolderId")).ok_or_else(|| EwsError::new("ErrorInvalidFolderId"))?;
            let (ctx, mut f) = resolve_folder(ctx, target, need::OWNER).await?;
            let updates = typed_children(ch.t("Updates"));
            let mut ext_changes = Vec::new();
            // `folder:PolicyTag`: `Some(Some(tag))` sets, `Some(None)` clears.
            let mut policy_tag = None;
            let mut archive_tag = None;
            for u in &updates {
                crate::propcheck::check_folder_update(&f.folder_class, u)?;
                if u.t("FieldURI").and_then(|x| x.attr("FieldURI")) == Some("folder:PolicyTag") {
                    if u.name == "DeleteFolderField" {
                        policy_tag = Some(None);
                    } else if let Some(t) = u.children.iter().find_map(|c| c.t("PolicyTag"))
                        && let Some(tag) = super::retention_tag::explicit_tag(t)?
                    {
                        super::retention_tag::check(ctx.store(), ctx.aid(), tag).await?;
                        policy_tag = Some(Some(tag));
                    }
                }
                if u.t("FieldURI").and_then(|x| x.attr("FieldURI")) == Some("folder:ArchiveTag") {
                    if u.name == "DeleteFolderField" {
                        archive_tag = Some(None);
                    } else if let Some(t) = u.children.iter().find_map(|c| c.t("ArchiveTag"))
                        && let Some(tag) = super::retention_tag::explicit_tag(t)?
                    {
                        super::retention_tag::check_archive(ctx.store(), ctx.aid(), tag).await?;
                        archive_tag = Some(Some(tag));
                    }
                }
                if let Some(c) = crate::extprops::change_of_update(u)? {
                    ext_changes.push(c);
                }
            }
            for u in updates {
                let uri = u.t("FieldURI").and_then(|x| x.attr("FieldURI")).unwrap_or_default();
                if u.name == "SetFolderField" && uri == "folder:DisplayName" {
                    let name = u.children.iter().find_map(|c| c.t_text("DisplayName")).unwrap_or_default();
                    if f.role().is_some() || render::is_dumpster(&f) {
                        // Lab: a distinguished folder cannot be renamed (the property save fails).
                        return Err(folder_save_property_error("folder:DisplayName"));
                    }
                    f = ctx.store().update_folder(ctx.aid(), f.id, Some(name), None).await?;
                }
                if matches!(u.name.as_str(), "SetFolderField" | "AppendToFolderField") && uri == "folder:PermissionSet" {
                    apply_permission_set(&ctx, &f, u).await?;
                }
                // TODO(live): other folder fields (FolderClass) are ignored.
            }
            if let Some(tag) = policy_tag {
                ex_directory::mrm::assign_folder_tag(ctx.store(), ctx.aid(), f.id, tag).await?;
                f = ctx.store().folder(ctx.aid(), f.id).await?;
            }
            if let Some(tag) = archive_tag {
                ex_directory::mrm::assign_folder_archive_tag(ctx.store(), ctx.aid(), f.id, tag).await?;
                f = ctx.store().folder(ctx.aid(), f.id).await?;
            }
            if !ext_changes.is_empty() {
                crate::extprops::apply_folder(&ctx, f.id, &ext_changes).await?;
                f = ctx.store().folder(ctx.aid(), f.id).await?;
            }
            Ok(folder_ref_xml(&ctx, &f))
        }
        .await;
        message(&mut o, "UpdateFolderResponseMessage", r);
    }
    close(&mut o, "UpdateFolder");
    Ok(o.finish())
}

pub async fn move_folder(ctx: &Ctx, req: &Node) -> R<String> {
    let to = require(req.m("ToFolderId"), "ToFolderId")?.children.first().ok_or_else(|| EwsError::new("ErrorInvalidFolderId"))?;
    let ids = typed_children(Some(require(req.m("FolderIds"), "FolderIds")?));
    let mut o = Out::new();
    open(&mut o, "MoveFolder");
    for id in ids {
        let r: R<String> = async {
            let (ctx, f) = resolve_folder(ctx, id, need::OWNER).await?;
            let (dctx, dest) = resolve_folder(&ctx, to, need::SUBFOLDER).await?;
            if render::is_dumpster(&dest) || render::is_dumpster(&f) {
                return Err(EwsError::new("ErrorAccessDenied"));
            }
            if dctx.aid() != ctx.aid() {
                return Err(EwsError::msg("ErrorMoveCopyFailed", "Folders cannot be moved between mailboxes."));
            }
            let moved = ctx
                .store()
                .update_folder(ctx.aid(), f.id, None, Some(dest.id))
                .await
                .map_err(|e| match e {
                    ex_store::Error::Invalid(_) => EwsError::new("ErrorMoveCopyFailed"),
                    other => other.into(),
                })?;
            Ok(folder_ref_xml(&ctx, &moved))
        }
        .await;
        message(&mut o, "MoveFolderResponseMessage", r);
    }
    close(&mut o, "MoveFolder");
    Ok(o.finish())
}

/// Most folders one CopyFolder call creates (a mailbox's whole hierarchy is far below this).
const COPY_MAX_FOLDERS: usize = 10_000;

/// A copy that cannot be made is
/// `ErrorMoveCopyFailed` (`GetResultingObjectId` finds no folder of that name in the destination).
pub async fn copy_folder(ctx: &Ctx, req: &Node) -> R<String> {
    let to = require(req.m("ToFolderId"), "ToFolderId")?.children.first().ok_or_else(|| EwsError::new("ErrorInvalidFolderId"))?;
    let ids = typed_children(Some(require(req.m("FolderIds"), "FolderIds")?));
    let mut o = Out::new();
    open(&mut o, "CopyFolder");
    for id in ids {
        let r: R<String> = async {
            let (ctx, f) = resolve_folder(ctx, id, need::READ).await?;
            let (dctx, dest) = resolve_folder(&ctx, to, need::SUBFOLDER).await?;
            if render::is_dumpster(&dest) || render::is_dumpster(&f) {
                return Err(EwsError::new("ErrorAccessDenied"));
            }
            if dctx.aid() != ctx.aid() {
                return Err(EwsError::msg("ErrorMoveCopyFailed", "Folders cannot be copied between mailboxes."));
            }
            let all = ctx.store().folders(ctx.aid()).await?;
            // A folder cannot be copied into itself or below itself (the copy would never end).
            let mut up = Some(dest.id);
            while let Some(d) = up {
                if d == f.id {
                    return Err(EwsError::new("ErrorMoveCopyFailed"));
                }
                up = all.iter().find(|c| c.id == d).and_then(|c| c.parent_id);
            }
            let mut pending = vec![(f.clone(), dest.id)];
            let mut created = 0usize;
            let mut root: Option<Folder> = None;
            let mut copies = Vec::new();
            while let Some((src, parent)) = pending.pop() {
                created += 1;
                if created > COPY_MAX_FOLDERS {
                    return Err(EwsError::new("ErrorMoveCopyFailed"));
                }
                let create = ctx.store().create_client_folder(ctx.aid(), parent, &src.display_name, &src.folder_class, ctx.caller.id);
                let copy = ex_store::events::one_save(ex_store::events::copying(src.id, src.parent_id.unwrap_or_default(), create)).await.map_err(|e| match e {
                    ex_store::Error::Conflict(_) | ex_store::Error::Invalid(_) => EwsError::new("ErrorMoveCopyFailed"),
                    other => other.into(),
                })?;
                copies.push((src.id, copy.id));
                pending.extend(all.iter().filter(|c| c.parent_id == Some(src.id)).map(|c| (c.clone(), copy.id)));
                root.get_or_insert(copy);
            }
            // The folders first, then the items of the deepest ones (lab: the order of the copied events).
            for (from, to) in copies.into_iter().rev() {
                for it in ctx.store().items(ctx.aid(), from).await? {
                    ctx.store().copy_item(ctx.aid(), it.id, to).await?;
                }
            }
            let root = root.ok_or_else(|| EwsError::new("ErrorMoveCopyFailed"))?;
            Ok(folder_ref_xml(&ctx, &root))
        }
        .await;
        message(&mut o, "CopyFolderResponseMessage", r);
    }
    close(&mut o, "CopyFolder");
    Ok(o.finish())
}

pub async fn empty_folder(ctx: &Ctx, req: &Node) -> R<String> {
    let dt = req.attr("DeleteType").unwrap_or("HardDelete").to_owned();
    let sub = req.attr_bool("DeleteSubFolders").unwrap_or(false);
    let ids = typed_children(Some(require(req.m("FolderIds"), "FolderIds")?));
    let mut o = Out::new();
    open(&mut o, "EmptyFolder");
    for id in ids {
        let r: R<String> = async {
            let (ctx, f) = resolve_folder(ctx, id, if sub { need::DELETE | need::OWNER } else { need::DELETE }).await?;
            if f.folder_class.starts_with("IPF.Appointment") {
                return Err(EwsError::msg("ErrorCannotEmptyFolder", "Emptying the calendar folder or search folder isn't permitted."));
            }
            if sub && matches!(f.role(), Some(FolderRole::Root | FolderRole::MsgFolderRoot)) {
                return Err(EwsError::msg("ErrorCannotEmptyFolder", "Deleting a subfolder while emptying the root message folder isn't permitted."));
            }
            let deleted = ctx.store().folder_by_role(ctx.aid(), FolderRole::DeletedItems).await?;
            // Recoverable Items\\Deletions, MoveToDeletedItems moves them, then the subfolders, to Deleted Items.
            let all = ctx.store().folders(ctx.aid()).await?;
            let subfolders: Vec<&Folder> = if sub { all.iter().filter(|c| c.parent_id == Some(f.id)).collect() } else { Vec::new() };
            // The default folders stay (`CoreFolder.CheckIfMoveAllowed`).
            let (own, default): (Vec<&Folder>, Vec<&Folder>) = subfolders.into_iter().partition(|c| c.role().is_none());
            // No folder goes before every item to be destroyed is gone; the subfolders' items first (lab: the order of
            // the events).
            if dt == "HardDelete" {
                for c in &own {
                    purge_tree(&ctx, c.id).await.map_err(empty_error)?;
                }
            }
            for it in ctx.store().items(ctx.aid(), f.id).await? {
                match dt.as_str() {
                    "HardDelete" => ctx.store().purge_item(ctx.aid(), it.id).await.map_err(empty_error)?,
                    "MoveToDeletedItems" if f.id != deleted.id => {
                        ctx.store().move_item(ctx.aid(), it.id, deleted.id).await?;
                    }
                    "MoveToDeletedItems" => {}
                    _ => ctx.store().delete_item(ctx.aid(), it.id).await?,
                }
            }
            if dt != "MoveToDeletedItems" {
                // Each subfolder with its contents in one transaction.
                for c in &own {
                    ctx.store().delete_folder(ctx.aid(), c.id).await?;
                }
            } else if f.id != deleted.id {
                // A folder whose name Deleted Items has already stays, the others move (lab). Emptying Deleted Items
                // itself changes nothing (lab: a move to the folder's own parent succeeds and does nothing).
                let mut names: HashSet<String> = all.iter().filter(|c| c.parent_id == Some(deleted.id)).map(|c| c.display_name.to_lowercase()).collect();
                let mut stayed = !default.is_empty();
                for c in &own {
                    if c.id == deleted.id {
                        continue;
                    }
                    if !names.insert(c.display_name.to_lowercase()) {
                        stayed = true;
                        continue;
                    }
                    ctx.store().update_folder(ctx.aid(), c.id, None, Some(deleted.id)).await?;
                }
                if stayed {
                    return Err(EwsError::msg("ErrorCannotEmptyFolder", "The folder can't be emptied."));
                }
            }
            Ok(String::new())
        }
        .await;
        message(&mut o, "EmptyFolderResponseMessage", r);
    }
    close(&mut o, "EmptyFolder");
    Ok(o.finish())
}

// Lab: `EmptyFolder` of Recoverable Items\\Purges on a held mailbox.
fn empty_error(e: ex_store::Error) -> EwsError {
    match e {
        ex_store::Error::Held => EwsError::msg(
            "ErrorItemSave",
            "The item save operation did not succeed., Operation can not access the Recoverable Items folder Purges; reason: Attempt to hard delete items in the dumpster purges folder.",
        ),
        ex_store::Error::QuotaExceeded(ex_store::QuotaKind::RecoverableItems) => {
            EwsError::msg("ErrorQuotaExceeded", "Mailbox has exceeded maximum mailbox size., Move/Copy messages failed.")
        }
        other => other.into(),
    }
}

/// A delete that a held mailbox cannot keep because its Recoverable Items are full.
// Lab (litigation hold, RecoverableItemsQuota reached): DeleteItem SoftDelete and HardDelete and DeleteFolder answer
// ErrorCannotDeleteObject; EmptyFolder answers ErrorQuotaExceeded (`empty_error`).
pub(crate) fn delete_error(e: ex_store::Error) -> EwsError {
    match e {
        ex_store::Error::QuotaExceeded(ex_store::QuotaKind::RecoverableItems) => ex_store::Error::Held.into(),
        other => other.into(),
    }
}

/// Destroys every item of a folder and of its subfolders (HardDelete keeps nothing in Recoverable Items). The folders
/// are removed only afterwards, so one that cannot be destroyed leaves the whole tree in place.
async fn purge_tree(ctx: &Ctx, folder: i64) -> Result<(), ex_store::Error> {
    let all = ctx.store().folders(ctx.aid()).await?;
    // The deepest folders first (lab: the order of the deleted events).
    for f in subtree(&all, folder).into_iter().rev() {
        for it in ctx.store().items(ctx.aid(), f).await? {
            ctx.store().purge_item(ctx.aid(), it.id).await?;
        }
    }
    Ok(())
}

/// The folder and all below it, each after its parent.
fn subtree(all: &[Folder], folder: i64) -> Vec<i64> {
    let mut found = vec![folder];
    let mut i = 0;
    while i < found.len() {
        let parent = found[i];
        found.extend(all.iter().filter(|c| c.parent_id == Some(parent)).map(|c| c.id));
        i += 1;
    }
    found
}

pub async fn mark_all_read(ctx: &Ctx, req: &Node) -> R<String> {
    let read = req.m("ReadFlag").map(|n| n.trimmed() != "false").unwrap_or(true);
    let ids = typed_children(Some(require(req.m("FolderIds"), "FolderIds")?));
    let mut o = Out::new();
    open(&mut o, "MarkAllItemsAsRead");
    for id in ids {
        let r: R<String> = async {
            let (ctx, f) = resolve_folder(ctx, id, need::READ).await?;
            let changes: Vec<(i64, Flags)> = ctx
                .store()
                .items(ctx.aid(), f.id)
                .await?
                .into_iter()
                .filter_map(|it| {
                    let want = if read { it.flags.with(Flags::SEEN) } else { it.flags.without(Flags::SEEN) };
                    (want != it.flags).then_some((it.id, want))
                })
                .collect();
            // A message deleted meanwhile is answered as when each was set by itself.
            if ctx.store().set_flags_many(ctx.aid(), &changes).await? < changes.len() {
                return Err(ex_store::Error::NotFound.into());
            }
            Ok(String::new())
        }
        .await;
        message(&mut o, "MarkAllItemsAsReadResponseMessage", r);
    }
    close(&mut o, "MarkAllItemsAsRead");
    Ok(o.finish())
}
