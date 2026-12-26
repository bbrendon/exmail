//! `Get-MailboxFolder` and `New-MailboxFolder`: the folders of the caller's own mailbox (the end user's `MyBaseOptions`, recipient
//! scope `Self`), the cmdlets the Inbox rules page's folder picker (`MailboxFolders.svc`) runs.
//! Lab: `ZZr12d1` through remote PowerShell (analysis/112-ecp-options-trace.md section 14).

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::inboxrule::self_only;
use super::lookup::{self, Scope};
use super::{Ctx, Error, Out};
use crate::snapshot::{Snapshot, Target};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_store::{Folder, FolderRole};

const VIEW: &[&str] = &["Name", "FolderPath", "HasSubfolders"];
/// `InternalResultSize` default of the task base.
const DEFAULT_RESULT_SIZE: usize = 1000;
const MAX_SEGMENTS: usize = 64;

/// Where a folder identity points below the mailbox.
enum Place {
    /// `\a\b`: the names from the top of the information store.
    Path(Vec<String>),
    /// `<mailbox>:<folder id>`: the id `FolderStoreObjectId` shows.
    Id,
}

struct FolderRef {
    /// The mailbox part as typed (`None`: the executing user).
    mailbox: Option<String>,
    place: Place,
    raw: String,
}

fn format_error(raw: &str) -> Error {
    Error::new(format!(
        "Cannot process argument transformation on parameter 'Identity'. Cannot convert value \"{raw}\" to type \"Microsoft.Exchange.Configuration.Tasks.MailboxFolderIdParameter\". Error: \"The mailbox folder identity \"{raw}\" isn't in the correct format. The correct format should look like this: \"<MailboxIdentity>:<FolderPath>\". \""
    ))
}

/// The folder id of the form `FolderStoreObjectId` shows: the id of this server's folders (storage type 3, moniker = mailbox guid).
fn id_text(address: &str, folder: i64) -> String {
    let guid = ex_core::ids::mailbox_guid(address);
    let mut store = Vec::with_capacity(46);
    store.extend_from_slice(&[0, 0, 0, 0]);
    store.extend_from_slice(guid.as_bytes());
    store.extend_from_slice(&1u16.to_le_bytes());
    store.extend_from_slice(guid.as_bytes());
    store.extend_from_slice(&(folder as u64).to_be_bytes()[2..]);
    store.extend_from_slice(&[0, 0]);
    let moniker = guid.hyphenated().to_string();
    let mut b = vec![0u8, 3];
    b.extend_from_slice(&(moniker.len() as i16).to_le_bytes());
    b.extend_from_slice(moniker.as_bytes());
    b.push(0);
    b.extend_from_slice(&(store.len() as i16).to_le_bytes());
    b.extend_from_slice(&store);
    B64.encode(b)
}

/// The folder of an id from [`id_text`] for this mailbox; `None` when it is anything else.
fn id_folder(address: &str, s: &str) -> Option<i64> {
    let raw = B64.decode(s.trim()).ok()?;
    if raw.len() != 2 + 2 + 36 + 1 + 2 + 46 || raw[0] != 0 || raw[1] != 3 {
        return None;
    }
    let store = &raw[2 + 2 + 36 + 1 + 2..];
    let guid = ex_core::ids::mailbox_guid(address);
    if store[..4] != [0, 0, 0, 0] || store[4..20] != *guid.as_bytes() || store[20..22] != 1u16.to_le_bytes() {
        return None;
    }
    let mut c = [0u8; 8];
    c[2..].copy_from_slice(&store[38..44]);
    Some(u64::from_be_bytes(c) as i64)
}

fn parse_identity(raw: &str) -> Result<FolderRef, Error> {
    let Some((owner, rest)) = raw.split_once(':') else {
        return Ok(FolderRef { mailbox: Some(raw.to_owned()), place: Place::Path(Vec::new()), raw: raw.to_owned() });
    };
    let mailbox = Some(owner.to_owned()).filter(|m| !m.is_empty());
    if let Some(path) = rest.strip_prefix('\\') {
        let path = path.strip_suffix('\\').unwrap_or(path);
        let segs: Vec<String> = if path.is_empty() { Vec::new() } else { path.split('\\').map(str::to_owned).collect() };
        if segs.iter().any(String::is_empty) || segs.len() > MAX_SEGMENTS {
            return Err(format_error(raw));
        }
        return Ok(FolderRef { mailbox, place: Place::Path(segs), raw: raw.to_owned() });
    }
    // `<mailbox>:<folder id>`: decided against the mailbox once it is known
    if !rest.is_empty() && rest.len() <= 400 && B64.decode(rest.trim()).is_ok() {
        return Ok(FolderRef { mailbox, place: Place::Id, raw: raw.to_owned() });
    }
    Err(format_error(raw))
}

fn missing_mailbox(m: &str) -> Error {
    Error::new(format!("The specified mailbox \"{m}\" doesn't exist."))
}

/// The mailbox of a call: the one the identity names, or the executing user's. A `Self` caller reaches her own mailbox only, and
/// another one is as unknown to her as a mailbox that does not exist (lab).
fn mailbox_of(ctx: &Ctx<'_>, snap: &Snapshot, cmdlet: &str, mailbox: Option<&str>, read: bool) -> Result<i64, Error> {
    let own = self_only(ctx, cmdlet, &[], read);
    let me = ctx.caller.map(|c| c.account);
    let id = match mailbox {
        Some(m) => match lookup::find_all(ctx, snap, m, Scope::Mailbox).as_slice() {
            [Target::Account(id)] => *id,
            _ => return Err(missing_mailbox(m)),
        },
        None => me.ok_or_else(|| Error::new("The mailbox of the user running the command can't be determined."))?,
    };
    if own.is_some_and(|o| o != id) {
        return Err(missing_mailbox(mailbox.unwrap_or_default()));
    }
    Ok(id)
}

/// A folder the cmdlet shows: not hidden, not Conversation History (XSO's folder tree of the mailbox).
fn visible(f: &Folder) -> bool {
    !f.hidden && f.special.is_none() && f.role() != Some(FolderRole::ConversationHistory) && f.role() != Some(FolderRole::Root)
}

struct Tree {
    folders: Vec<Folder>,
    root: i64,
}

impl Tree {
    async fn load(ctx: &Ctx<'_>, account: i64) -> Result<Tree, Error> {
        let folders: Vec<Folder> = ctx.store.folders(account).await?.into_iter().filter(visible).collect();
        let root = ctx.store.folder_by_role(account, FolderRole::MsgFolderRoot).await?.id;
        Ok(Tree { folders, root })
    }
    fn children(&self, id: i64) -> Vec<&Folder> {
        let mut v: Vec<&Folder> = self.folders.iter().filter(|f| f.parent_id == Some(id) && f.id != self.root).collect();
        v.sort_by_key(|f| f.display_name.to_lowercase());
        v
    }
    fn get(&self, id: i64) -> Option<&Folder> {
        self.folders.iter().find(|f| f.id == id)
    }
    fn names(&self, id: i64) -> Vec<String> {
        let mut v = Vec::new();
        let mut cur = self.get(id);
        while let Some(f) = cur {
            if f.id == self.root {
                break;
            }
            v.push(f.display_name.clone());
            cur = f.parent_id.and_then(|p| self.get(p));
        }
        v.reverse();
        v
    }
}

fn locate(tree: &Tree, owner_id: &str, address: &str, r: &FolderRef) -> Result<i64, Error> {
    let not_found = || {
        Error::new(format!("The operation couldn't be performed because '{}' couldn't be found.", r.raw)).with_param("Identity")
    };
    let _ = owner_id;
    match &r.place {
        Place::Id => {
            let rest = r.raw.split_once(':').map(|x| x.1).unwrap_or_default();
            id_folder(address, rest).filter(|i| *i == tree.root || tree.get(*i).is_some()).ok_or_else(not_found)
        }
        Place::Path(segs) => {
            let mut cur = tree.root;
            for s in segs {
                cur = tree
                    .children(cur)
                    .into_iter()
                    .find(|f| f.display_name.eq_ignore_ascii_case(s))
                    .map(|f| f.id)
                    .ok_or_else(not_found)?;
            }
            Ok(cur)
        }
    }
}

fn type_name(f: &Folder, root: i64) -> &'static str {
    if f.id == root {
        return "Root";
    }
    match f.role() {
        Some(FolderRole::Inbox) => "Inbox",
        Some(FolderRole::Drafts) => "Drafts",
        Some(FolderRole::SentItems) => "SentItems",
        Some(FolderRole::DeletedItems) => "DeletedItems",
        Some(FolderRole::JunkEmail) => "JunkEmail",
        Some(FolderRole::Outbox) => "Outbox",
        Some(FolderRole::Calendar) => "Calendar",
        Some(FolderRole::Contacts) => "Contacts",
        Some(FolderRole::Tasks) => "Tasks",
        Some(FolderRole::Notes) => "Notes",
        Some(FolderRole::Journal) => "Journal",
        _ => "None",
    }
}

struct Who<'a> {
    address: &'a str,
    /// `contoso.com/Users/name`
    identity: String,
}

fn identity_of(who: &Who<'_>, names: &[String]) -> String {
    format!("{}:\\{}", who.identity, names.join("\\"))
}

async fn folder_obj(ctx: &Ctx<'_>, who: &Who<'_>, tree: &Tree, account: i64, f: &Folder, typed: Option<&[String]>) -> Result<Obj, Error> {
    let names = tree.names(f.id);
    let identity = match typed {
        Some(t) => identity_of(who, t),
        None => identity_of(who, &names),
    };
    let size = ctx.store.folder_counts(account, f.id).await?.size;
    let parent = if f.id == tree.root {
        format!("{}:{}", who.identity, id_text(who.address, f.parent_id.unwrap_or(f.id)))
    } else {
        identity_of(who, &names[..names.len().saturating_sub(1)])
    };
    let class = if f.id == tree.root { String::new() } else { f.folder_class.clone() };
    Ok(Obj::new()
        .with("Name", Cell::text(&f.display_name))
        .with("Identity", Cell::text(identity))
        .with("ParentFolder", Cell::text(parent))
        .with("FolderStoreObjectId", Cell::text(id_text(who.address, f.id)))
        .with("FolderSize", Cell::Int(size.max(0)))
        .with("HasSubfolders", Cell::Bool(!tree.children(f.id).is_empty()))
        .with("FolderClass", Cell::text(class))
        .with("FolderPath", Cell::Multi(names))
        .with("AssociatedDumpsterFolders", Cell::Empty)
        .with("DefaultFolderType", Cell::text(type_name(f, tree.root)))
        .with("ExtendedFolderFlags", Cell::Empty)
        .with("MailboxOwnerId", Cell::text(who.identity.clone()))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged")))
}

fn mail_folder(f: &Folder, root: i64) -> bool {
    f.id == root || f.folder_class.is_empty() || f.folder_class.to_ascii_lowercase().starts_with("ipf.note")
}

pub(crate) async fn get_mailbox_folder(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let recurse = b.switch("Recurse");
    let children = b.switch("GetChildren");
    let r = match b.str("Identity") {
        Some(i) => Some(parse_identity(i)?),
        None => None,
    };
    let account = mailbox_of(ctx, &snap, "Get-MailboxFolder", r.as_ref().and_then(|r| r.mailbox.as_deref()), true)?;
    let acct = snap.account(account).ok_or_else(|| missing_mailbox(""))?;
    let who = Who { address: &acct.address, identity: ctx.env.identity(acct.name()) };
    let tree = Tree::load(ctx, account).await?;
    let target = match &r {
        Some(r) => locate(&tree, &who.identity, who.address, r)?,
        None => tree.root,
    };
    let mut rows: Vec<&Folder> = Vec::new();
    let root_folder = tree.get(tree.root).or_else(|| tree.get(target));
    if recurse || children {
        // depth first, the siblings by name; `-Recurse` starts with the folder itself
        fn walk<'a>(t: &'a Tree, id: i64, out: &mut Vec<&'a Folder>) {
            for c in t.children(id) {
                out.push(c);
                walk(t, c.id, out);
            }
        }
        if recurse && let Some(f) = tree.get(target) {
            rows.push(f);
        }
        if children {
            rows.extend(tree.children(target));
        } else {
            walk(&tree, target, &mut rows);
        }
        if b.switch("MailFolderOnly") {
            rows.retain(|f| mail_folder(f, tree.root));
        }
        let limit = match b.int("ResultSize") {
            Some(-1) => usize::MAX,
            Some(n) => n.max(0) as usize,
            None => DEFAULT_RESULT_SIZE,
        };
        if rows.len() > limit {
            rows.truncate(limit);
            ctx.warn("There are more results available than are currently displayed. To view them, increase the value for the ResultSize parameter.");
        }
    } else if let Some(f) = tree.get(target) {
        rows.push(f);
    }
    let _ = root_folder;
    let typed: Option<Vec<String>> = match (&r, rows.as_slice()) {
        (Some(FolderRef { place: Place::Path(p), .. }), [_]) if !recurse && !children => Some(p.clone()),
        _ => None,
    };
    let mut objs = Vec::with_capacity(rows.len());
    for f in rows {
        objs.push(folder_obj(ctx, &who, &tree, account, f, typed.as_deref()).await?);
    }
    Ok(Out::table(objs, VIEW))
}

pub(crate) async fn new_mailbox_folder(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let name = b.str("Name").unwrap_or_default();
    if name.is_empty() {
        return Err(Error::new("Cannot bind argument to parameter 'Name' because it is an empty string."));
    }
    let parent = parse_identity(b.str("Parent").unwrap_or_default()).map_err(|e| Error::new(e.0.replace("parameter 'Identity'", "parameter 'Parent'")))?;
    let account = mailbox_of(ctx, &snap, "New-MailboxFolder", parent.mailbox.as_deref(), false)?;
    let acct = snap.account(account).ok_or_else(|| missing_mailbox(""))?;
    let who = Who { address: &acct.address, identity: ctx.env.identity(acct.name()) };
    let tree = Tree::load(ctx, account).await?;
    let pid = locate(&tree, &who.identity, who.address, &parent).map_err(|e| {
        Error::new(format!("Can't find mailbox folder \"{}\". Please make sure you typed the name correctly. Reason: {}", parent.raw, e.0))
    })?;
    match ctx.store.create_folder(account, pid, name, "IPF.Note").await {
        Ok(f) => {
            let tree = Tree::load(ctx, account).await?;
            let f = tree.get(f.id).cloned().unwrap_or(f);
            let o = folder_obj(ctx, &who, &tree, account, &f, None).await?;
            Ok(Out::table(vec![o], VIEW))
        }
        Err(ex_store::Error::Conflict(n)) => Err(Error::new(format!("The folder name \"{n}\" already exists. Choose a different name."))),
        Err(e) => Err(e.into()),
    }
}
