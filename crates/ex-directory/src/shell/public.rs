//! Public folder cmdlets and public folder client permissions.

use super::args::Bound;
use super::common::*;
use super::fmt::{Cell, Obj};
use super::lookup::{self, Many, Miss, Scope};
use super::perms::{
    display_of as trustee_display, parse_rights as parse_folder_rights,
    rights_cell as folder_rights_cell,
};
use super::{Ctx, Error, Out};
use crate::snapshot::Snapshot;
use ex_store::{Folder, Trustee};

const PF_VIEW: &[&str] = &["Name", "ParentPath"];
const STAT_VIEW: &[&str] = &["Name", "ItemCount", "TotalItemSize", "LastModificationTime"];
const MAIL_VIEW: &[&str] = &["Name", "Alias", "EmailAddresses"];
const PERM_VIEW: &[&str] = &["Identity", "User", "AccessRights"];

fn not_found(ident: &str) -> Error {
    Error::new(format!(
        "Couldn't find public folder \"{ident}\". Please make sure you typed the name correctly."
    ))
}

/// exmail has one folder store: the guid is
/// fixed and the counter is the folder's id.
pub fn entry_id(folder_id: i64) -> String {
    const PROVIDER: &str = "1A447390AA6611CD9BC800AA002FC45A";
    const STORE: &str = "0A1B2C3D4E5F4A6B8C7D9E0F1A2B3C4D";
    format!("00000000{PROVIDER}0300{STORE}{:012X}0000", folder_id.max(0) as u64 & 0xFFFF_FFFF_FFFF)
}

/// The folder id of an entry id this server made (`None` for anything else).
fn folder_of_entry_id(text: &str) -> Option<i64> {
    let t = text.trim();
    let head = format!("00000000{}0300", "1A447390AA6611CD9BC800AA002FC45A");
    let rest = t.strip_prefix(&head).or_else(|| t.get(..head.len()).filter(|h| h.eq_ignore_ascii_case(&head)).map(|_| &t[head.len()..]))?;
    if rest.len() != 32 + 12 + 4 || !rest.is_ascii() {
        return None;
    }
    i64::from_str_radix(&rest[32..44], 16).ok()
}

fn segments(path: &str) -> Vec<&str> {
    path.split(['\\', '/']).filter(|s| !s.is_empty()).collect()
}

fn path_of(all: &[Folder], f: &Folder, root: i64) -> String {
    let mut parts = vec![f.display_name.clone()];
    let mut cur = f.parent_id;
    while let Some(p) = cur.filter(|p| *p != root) {
        match all.iter().find(|x| x.id == p) {
            Some(x) => {
                parts.push(x.display_name.clone());
                cur = x.parent_id;
            }
            None => break,
        }
    }
    parts.reverse();
    format!("\\{}", parts.join("\\"))
}

pub(super) struct Tree {
    account: i64,
    pub(super) root: Folder,
    all: Vec<Folder>,
}

impl Tree {
    pub(super) async fn load(ctx: &Ctx<'_>) -> Result<Tree, Error> {
        let account = ctx.store.public_account().await?.id;
        let root = ctx.store.public_root().await?;
        let all: Vec<Folder> = ctx
            .store
            .folders(account)
            .await?
            .into_iter()
            .filter(|f| f.role().is_none())
            .collect();
        Ok(Tree { account, root, all })
    }

    pub(super) fn find(&self, ident: &str) -> Result<Folder, Error> {
        if let Some(id) = folder_of_entry_id(ident) {
            return self.all.iter().find(|f| f.id == id).cloned().ok_or_else(|| not_found(ident));
        }
        let mut cur = self.root.clone();
        for seg in segments(ident) {
            cur = self
                .all
                .iter()
                .find(|f| f.parent_id == Some(cur.id) && f.display_name.eq_ignore_ascii_case(seg))
                .cloned()
                .ok_or_else(|| not_found(ident))?;
        }
        Ok(cur)
    }

    fn children(&self, f: &Folder) -> Vec<Folder> {
        let mut v: Vec<Folder> = self
            .all
            .iter()
            .filter(|c| c.parent_id == Some(f.id))
            .cloned()
            .collect();
        v.sort_by_key(|c| c.display_name.to_lowercase());
        v
    }

    fn descendants(&self, f: &Folder) -> Vec<Folder> {
        let mut out = Vec::new();
        for c in self.children(f) {
            out.push(c.clone());
            out.extend(self.descendants(&c));
        }
        out
    }

    fn path(&self, f: &Folder) -> String {
        if f.id == self.root.id {
            "\\".into()
        } else {
            path_of(&self.all, f, self.root.id)
        }
    }
}

async fn pf_obj(ctx: &Ctx<'_>, t: &Tree, f: &Folder) -> Result<Obj, Error> {
    let identity = t.path(f);
    let parent = match identity.rsplit_once('\\') {
        Some(("", _)) | None => "\\".to_owned(),
        Some((p, _)) => p.to_owned(),
    };
    let mail = ctx.store.public_folder_addresses(f.id).await?;
    let l = ctx.store.pf_limits(f.id).await?;
    let size = |kb: Option<i32>| Cell::text(ex_store::Limit(kb.filter(|k| *k >= 0).map(|k| k as u64 * 1024)).to_string());
    let span = |secs: Option<i32>| Cell::text(secs.map(|s| super::quota::fmt_timespan(std::time::Duration::from_secs(s.max(0) as u64))).unwrap_or_default());
    Ok(Obj::new()
        .with(
            "Name",
            Cell::text(if f.id == t.root.id {
                "\\".to_owned()
            } else {
                f.display_name.clone()
            }),
        )
        .with("Identity", Cell::text(&identity))
        .with(
            "ParentPath",
            Cell::text(if f.id == t.root.id {
                String::new()
            } else {
                parent
            }),
        )
        .with("FolderClass", Cell::text(&f.folder_class))
        .with("FolderPath", Cell::text(&identity))
        .with("PerUserReadStateEnabled", Cell::Bool(!l.per_user_read_disabled))
        .with("AgeLimit", span(l.age_limit_secs))
        .with("RetainDeletedItemsFor", span(l.retention_secs))
        .with("ProhibitPostQuota", size(l.prohibit_post_kb))
        .with("IssueWarningQuota", size(l.issue_warning_kb))
        .with("MaxItemSize", size(l.max_item_kb))
        .with("EntryId", Cell::text(entry_id(f.id)))
        // exmail has
        // one public folder mailbox (`New-Mailbox -PublicFolder`); the store it creates by itself has none to name.
        .with("ContentMailboxName", Cell::text(content_mailbox_name(ctx, t.account).await?))
        .with("MailEnabled", Cell::Bool(!mail.is_empty())))
}

async fn content_mailbox_name(ctx: &Ctx<'_>, account: i64) -> Result<String, Error> {
    let a = ctx.store.account(account).await?;
    Ok(if a.primary_address == ex_store::PUBLIC_ACCOUNT_ADDRESS { String::new() } else { a.display_name })
}

pub(crate) async fn new_public_folder(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let tree = Tree::load(ctx).await?;
    let parent = tree.find(b.str("Path").unwrap_or("\\"))?;
    let name = b.str("Name").unwrap_or_default();
    if tree
        .children(&parent)
        .iter()
        .any(|c| c.display_name.eq_ignore_ascii_case(name))
    {
        return Err(Error::new("The object already exists."));
    }
    let f = ctx
        .store
        .create_public_folder(parent.id, name, "IPF.Note")
        .await?;
    let tree = Tree::load(ctx).await?;
    let f = tree.all.iter().find(|x| x.id == f.id).cloned().unwrap_or(f);
    Ok(Out::table(vec![pf_obj(ctx, &tree, &f).await?], PF_VIEW))
}

pub(crate) async fn get_public_folder(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let tree = Tree::load(ctx).await?;
    let ident = b.str("Identity").unwrap_or("\\");
    let f = tree.find(ident)?;
    let mut folders = Vec::new();
    if b.switch("Recurse") {
        folders.push(f.clone());
        folders.extend(tree.descendants(&f));
    } else if b.switch("GetChildren") {
        folders.extend(tree.children(&f));
    } else {
        folders.push(f);
    }
    let size = result_size(&b, 1000);
    let folders = limit(ctx, folders, size);
    let mut objs = Vec::new();
    for f in &folders {
        objs.push(pf_obj(ctx, &tree, f).await?);
    }
    Ok(Out::table(objs, PF_VIEW))
}

pub(crate) async fn remove_public_folder(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let tree = Tree::load(ctx).await?;
    let ident = b.str("Identity").unwrap_or_default();
    let f = tree.find(ident)?;
    if f.id == tree.root.id {
        return Err(Error::new(
            "The folder is the root folder and cannot be deleted.",
        ));
    }
    let subtree = tree.descendants(&f);
    if !subtree.is_empty() && !b.switch("Recurse") {
        return Err(Error::new(format!(
            "The folder '{ident}' has subfolders, so it cannot be deleted."
        )));
    }
    for x in std::iter::once(&f).chain(subtree.iter()) {
        if !ctx.store.public_folder_addresses(x.id).await?.is_empty() {
            return Err(Error::new(
                "The public folder is mail enabled. Please disable it for mail before removing the public folder.",
            ));
        }
    }
    ctx.store.delete_folder(tree.account, f.id).await?;
    Ok(Out::none())
}

fn mail_display_name(f: &Folder) -> String {
    f.display_name.trim().chars().take(256).collect()
}

/// Whether `ident` names a mail-enabled public folder.
pub(super) async fn is_mail_public_folder(ctx: &Ctx<'_>, ident: &str) -> Result<bool, Error> {
    let tree = Tree::load(ctx).await?;
    let Ok(f) = tree.find(ident) else { return Ok(false) };
    Ok(!ctx.store.public_folder_addresses(f.id).await?.is_empty())
}

pub(crate) async fn enable_mail_public_folder(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let tree = Tree::load(ctx).await?;
    let f = tree.find(b.str("Identity").unwrap_or_default())?;
    if f.id == tree.root.id || !ctx.store.public_folder_addresses(f.id).await?.is_empty() {
        return Ok(Out::none());
    }
    let snap = ctx.snapshot().await?;
    let address = default_address(ctx, &snap, &alias_of(&f.display_name));
    ctx.store.add_public_folder_address(f.id, &address).await?;
    ctx.store.set_public_folder_display_name(f.id, Some(&mail_display_name(&f))).await?;
    Ok(Out::none())
}

pub(crate) async fn disable_mail_public_folder(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let tree = Tree::load(ctx).await?;
    let f = tree.find(b.str("Identity").unwrap_or_default())?;
    for a in ctx.store.public_folder_addresses(f.id).await? {
        ctx.store.remove_public_folder_address(&a).await?;
    }
    ctx.store.set_public_folder_display_name(f.id, None).await?;
    Ok(Out::none())
}

pub(crate) async fn get_mail_public_folder(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let tree = Tree::load(ctx).await?;
    let mut folders: Vec<Folder> = match b.str("Identity") {
        Some(i) => vec![tree.find(i)?],
        None => tree.descendants(&tree.root),
    };
    let anr = b.str("Anr").map(str::to_lowercase);
    let mut objs = Vec::new();
    for f in folders.drain(..) {
        let addrs = ctx.store.public_folder_addresses(f.id).await?;
        if addrs.is_empty()
            || anr
                .as_ref()
                .is_some_and(|a| !f.display_name.to_lowercase().starts_with(a))
        {
            continue;
        }
        objs.push(
            Obj::new()
                .with("Name", Cell::text(&f.display_name))
                .with("DisplayName", Cell::text(ctx.store.public_folder_display_name(f.id).await?.unwrap_or_else(|| mail_display_name(&f))))
                .with("Alias", Cell::text(alias_of(&f.display_name)))
                .with(
                    "EmailAddresses",
                    Cell::multi(
                        addrs
                            .iter()
                            .enumerate()
                            .map(|(i, a)| format!("{}:{a}", if i == 0 { "SMTP" } else { "smtp" })),
                    ),
                )
                .with("PrimarySmtpAddress", Cell::text(&addrs[0]))
                .with("Identity", Cell::text(tree.path(&f)))
                .with("RecipientType", Cell::text("PublicFolder"))
                .with("RecipientTypeDetails", Cell::text("PublicFolder")),
        );
    }
    let size = result_size(&b, 1000);
    let objs = limit(ctx, objs, size);
    Ok(Out::table(objs, MAIL_VIEW))
}

fn pf_user(ctx: &Ctx<'_>, snap: &Snapshot, s: &str) -> Result<Trustee, Error> {
    match s.trim().to_ascii_lowercase().as_str() {
        "default" => return Ok(Trustee::Default),
        "anonymous" => return Ok(Trustee::Anonymous),
        _ => {}
    }
    lookup::find_one(ctx, snap, s, Scope::Principal, Miss::Recipient, Many::Recipients)
        .ok()
        .and_then(lookup::trustee_of)
        .ok_or_else(|| Error::new(format!("Public folder user \"{s}\" doesn't exist. A valid public folder user should be a mail-enabled user, mailbox, or distribution group.")))
}

fn perm_obj(tree: &Tree, snap: &Snapshot, f: &Folder, t: Trustee, rights: u32) -> Obj {
    Obj::new()
        .with("Identity", Cell::text(tree.path(f)))
        .with("User", Cell::text(trustee_display(snap, t)))
        .with("AccessRights", folder_rights_cell(rights))
}

pub(crate) async fn add_pf_permission(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let tree = Tree::load(ctx).await?;
    let snap = ctx.snapshot().await?;
    let f = tree.find(b.str("Identity").unwrap_or_default())?;
    let user = pf_user(ctx, &snap, b.str("User").unwrap_or_default())?;
    let rights = parse_folder_rights(&b.list("AccessRights"))?;
    if ctx
        .store
        .folder_acl(f.id)
        .await?
        .iter()
        .any(|a| a.trustee == user)
    {
        return Err(Error::new(format!(
            "An existing permission entry was found for user: {}.",
            trustee_display(&snap, user)
        )));
    }
    ctx.store.set_folder_ace(f.id, user, rights).await?;
    Ok(Out::table(
        vec![perm_obj(&tree, &snap, &f, user, rights)],
        PERM_VIEW,
    ))
}

pub(crate) async fn remove_pf_permission(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let tree = Tree::load(ctx).await?;
    let snap = ctx.snapshot().await?;
    let f = tree.find(b.str("Identity").unwrap_or_default())?;
    let text = b.str("User").unwrap_or_default();
    let user = pf_user(ctx, &snap, text).map_err(|_| {
        Error::new(format!(
            "There is no existing permission entry found for user: {text}."
        ))
    })?;
    if !ctx
        .store
        .folder_acl(f.id)
        .await?
        .iter()
        .any(|a| a.trustee == user)
    {
        return Err(Error::new(format!(
            "There is no existing permission entry found for user: {}.",
            trustee_display(&snap, user)
        )));
    }
    ctx.store.remove_folder_ace(f.id, user).await?;
    Ok(Out::none())
}

pub(crate) async fn get_pf_permission(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let tree = Tree::load(ctx).await?;
    let snap = ctx.snapshot().await?;
    let f = tree.find(b.str("Identity").unwrap_or_default())?;
    let acl = ctx.store.folder_acl(f.id).await?;
    let mut rows: Vec<Obj> = Vec::new();
    let mut entries: Vec<(Trustee, u32)> = [Trustee::Default, Trustee::Anonymous]
        .iter()
        .map(|t| {
            (
                *t,
                acl.iter().find(|a| a.trustee == *t).map_or(0, |a| a.rights),
            )
        })
        .collect();
    entries.extend(
        acl.iter()
            .filter(|a| !matches!(a.trustee, Trustee::Default | Trustee::Anonymous))
            .map(|a| (a.trustee, a.rights)),
    );
    if let Some(text) = b.str("User") {
        let user = pf_user(ctx, &snap, text).map_err(|_| {
            Error::new(format!(
                "There is no existing permission entry found for user: {text}."
            ))
        })?;
        entries.retain(|(t, _)| *t == user);
        if entries.is_empty() {
            return Err(Error::new(format!(
                "There is no existing permission entry found for user: {}.",
                trustee_display(&snap, user)
            )));
        }
    }
    for (t, r) in entries {
        rows.push(perm_obj(&tree, &snap, &f, t, r));
    }
    Ok(Out::table(rows, PERM_VIEW))
}

/// `Get-PublicFolderStatistics`: one row per public folder (all of them without `-Identity`, that folder alone with it).
pub(crate) async fn get_pf_statistics(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let tree = Tree::load(ctx).await?;
    let folders = match b.str("Identity") {
        Some(i) => vec![tree.find(i)?],
        None => tree.descendants(&tree.root),
    };
    let size = result_size(&b, 1000);
    let folders = limit(ctx, folders, size);
    let mut objs = Vec::new();
    for f in &folders {
        let items = ctx.store.items(tree.account, f.id).await?;
        let total: i64 = items.iter().map(|i| i.size).sum();
        let modified = ctx.store.folder_ics(tree.account, f.id).await?.meta.modified_ms;
        let last = chrono::DateTime::from_timestamp_millis(modified).filter(|t| t.timestamp() > 0);
        objs.push(
            Obj::new()
                .with("Name", Cell::text(&f.display_name))
                .with("FolderPath", Cell::multi(tree.path(f).split('\\').filter(|s| !s.is_empty()).map(str::to_owned)))
                .with("ItemCount", Cell::Int(items.len() as i64))
                .with("AssociatedItemCount", Cell::Int(0))
                .with("ContactCount", Cell::Int(items.iter().filter(|i| i.item_class.to_ascii_lowercase().starts_with("ipm.contact")).count() as i64))
                .with("DeletedItemCount", Cell::Int(0))
                .with("OwnerCount", Cell::Int(0))
                .with("TotalAssociatedItemSize", Cell::text(super::inboxrule::size_text(0)))
                .with("TotalDeletedItemSize", Cell::text(super::inboxrule::size_text(0)))
                .with("TotalItemSize", Cell::text(super::inboxrule::size_text(total.max(0) as u64)))
                .with("LastModificationTime", Cell::opt(last.map(|t| t.format("%-m/%-d/%Y %-I:%M:%S %p").to_string()).as_deref())),
        );
    }
    Ok(Out::table(objs, STAT_VIEW))
}
