//! FolderSync, FolderCreate, FolderUpdate, FolderDelete and folder id helpers.
//!
//! Folder ServerIds are per-device decimal counters mapped to store folder ids. The hierarchy SyncKey is a
//! counter that only advances when something changed; the previous key stays valid so a client that lost
//! a response can repeat its request.

use crate::{Ctx, Fail, Reply, Res, parse_folder_key, status_only, take_root};
use ex_store::{Folder, FolderRole};
use ex_wbxml::{Element, tags::folderhierarchy as fh};
use std::collections::HashMap;

/// Root folders are not shown to clients; their children get ParentId "0".
/// ServerId of the virtual recipient information cache folder (`Type` 19) announced from 14.0 on.
pub const RECIPIENT_INFO_ID: &str = "RI";

/// The internal folders Outlook creates and registers (they carry the store's `special` flag) that ActiveSync still lists.
pub const SYNC_ISSUES_KEYS: [&str; 4] = ["syncissues", "conflicts", "localfailures", "serverfailures"];

fn listed_special(f: &Folder) -> bool {
    f.special.as_deref().is_some_and(|k| SYNC_ISSUES_KEYS.contains(&k))
}

/// Every live folder FolderSync can list: the mail folders and the registered Sync Issues tree.
// Only the four keys are added to what the store lists: the other internal folders are hidden or not mail.
pub async fn hierarchy_folders(ctx: &Ctx) -> Result<Vec<Folder>, Fail> {
    Ok(ctx.store().folders_all(ctx.aid()).await?.into_iter().filter(|f| f.special.is_none() || listed_special(f)).collect())
}

/// [`ex_store::Store::folder_changes`] plus the Sync Issues folders changed after `since`.
pub async fn hierarchy_changes(ctx: &Ctx, since: i64) -> Result<(Vec<Folder>, i64), Fail> {
    // A deleted Sync Issues folder stays in the result (`deleted == true`) so FolderSync can send its Delete.
    let (rows, modseq) = ctx.store().folder_changes_all(ctx.aid(), since).await?;
    Ok((rows.into_iter().filter(|f| f.special.is_none() || listed_special(f)).collect(), modseq))
}

pub fn is_visible(f: &Folder) -> bool {
    !matches!(f.role(), Some(FolderRole::Root | FolderRole::MsgFolderRoot))
}

/// Gone as far as a client is concerned: deleted, or hidden (a folder hidden after the client learned of
/// it is reported as deleted).
pub fn is_gone(f: &Folder) -> bool {
    f.deleted || f.hidden
}

/// What a FolderSync client is told about a folder, for change detection.
// Hidden/gone is handled by the callers.
pub fn signature(f: &Folder) -> String {
    format!("{}\u{1}{}", f.display_name, f.parent_id.unwrap_or(0))
}

/// EAS `Type` of a folder (analysis/11 section 5.5).
pub fn folder_type(f: &Folder) -> u8 {
    match f.role() {
        Some(FolderRole::Inbox) => 2,
        Some(FolderRole::Drafts) => 3,
        Some(FolderRole::DeletedItems) => 4,
        Some(FolderRole::SentItems) => 5,
        Some(FolderRole::Outbox) => 6,
        Some(FolderRole::Tasks) => 7,
        Some(FolderRole::Calendar) => 8,
        Some(FolderRole::Contacts) => 9,
        Some(FolderRole::Notes) => 10,
        Some(FolderRole::Journal) => 11,
        _ => class_folder_type(&f.folder_class),
    }
}

/// `Type` from the container class of a folder that is not a default folder.
fn class_folder_type(class: &str) -> u8 {
    let is = |base: &str| {
        class.eq_ignore_ascii_case(base) || class.len() > base.len() && class.as_bytes()[base.len()] == b'.' && class[..base.len()].eq_ignore_ascii_case(base)
    };
    if class.is_empty() {
        1
    } else if is("IPF.Note") || class.eq_ignore_ascii_case("IPF.SmsAndChatsSync") {
        12
    } else if is("IPF.Appointment") {
        13
    } else if is("IPF.Contact") {
        14
    } else if is("IPF.Task") {
        15
    } else if is("IPF.Journal") {
        16
    } else if is("IPF.StickyNote") {
        17
    } else {
        18
    }
}

/// Which Sync `Class` a folder holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    Email,
    Calendar,
    Contacts,
    Tasks,
    Notes,
}

impl Class {
    pub fn of(f: &Folder) -> Class {
        match folder_type(f) {
            7 | 15 => Class::Tasks,
            8 | 13 => Class::Calendar,
            9 | 14 => Class::Contacts,
            10 | 17 => Class::Notes,
            _ => Class::Email,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Class::Email => "Email",
            Class::Calendar => "Calendar",
            Class::Contacts => "Contacts",
            Class::Tasks => "Tasks",
            Class::Notes => "Notes",
        }
    }
}

fn class_for_type(t: i64) -> Option<&'static str> {
    Some(match t {
        1 => "",
        12 => "IPF.Note",
        13 => "IPF.Appointment",
        14 => "IPF.Contact",
        15 => "IPF.Task",
        16 => "IPF.Journal",
        17 => "IPF.StickyNote",
        _ => return None,
    })
}

/// Resolves a CollectionId to a store folder, or `None` if the device does not know it.
pub async fn resolve(ctx: &Ctx, short: &str) -> Result<Option<Folder>, Fail> {
    let Some(fid) = ctx.dev.folder_for_short(short).await? else {
        return Ok(None);
    };
    match ctx.store().folder(ctx.aid(), fid).await {
        Ok(f) if f.hidden => Ok(None),
        Ok(f) => Ok(Some(f)),
        Err(ex_store::Error::NotFound) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

async fn parent_short(ctx: &Ctx, parent: Option<i64>, by_id: &HashMap<i64, Folder>) -> Result<String, Fail> {
    match parent.and_then(|p| by_id.get(&p)) {
        Some(p) if is_visible(p) && !p.hidden => Ok(ctx.dev.ensure_short(p.id).await?),
        _ => Ok("0".to_owned()),
    }
}

fn folder_element(tag: ex_wbxml::Tag, short: &str, parent: &str, name: &str, ty: u8) -> Element {
    Element::new(tag)
        .with(Element::text(fh::SERVER_ID, short))
        .with(Element::text(fh::PARENT_ID, parent))
        .with(Element::text(fh::DISPLAY_NAME, name))
        .with(Element::text(fh::TYPE, ty))
}

/// Sort key of a folder name as the store compares siblings: a culture compare that ignores case, kana type and
/// width, so the base letters decide first and accents only between otherwise equal names; control characters
/// carry no weight.
fn name_key(name: &str) -> (String, String) {
    use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};
    let marked: String = name.nfd().filter(|c| !c.is_control()).flat_map(char::to_lowercase).collect();
    let base = marked.chars().filter(|c| !is_combining_mark(*c)).collect();
    (base, marked)
}

/// Puts hierarchy changes in the order of the store's deep hierarchy table, which Exchange sends unsorted:
/// depth first from the root, siblings by display name and then folder id, so a parent always comes before its
/// children. Deleted folders follow, as Exchange adds the deletions after the enumeration.
fn hierarchy_order(rows: &mut [Folder], by_id: &HashMap<i64, Folder>) {
    type Step = (String, String, i64);
    let path = |f: &Folder| -> Vec<Step> {
        let mut steps = Vec::new();
        let mut cur = Some(f);
        // The depth bound keeps a damaged (cyclic) parent chain from looping.
        while let Some(c) = cur.filter(|_| steps.len() < 1024) {
            let (base, marked) = name_key(&c.display_name);
            steps.push((base, marked, c.id));
            cur = c.parent_id.and_then(|p| by_id.get(&p));
        }
        steps.reverse();
        steps
    };
    let mut keyed: Vec<(bool, Vec<Step>, Folder)> = rows.iter().map(|f| (is_gone(f), path(f), f.clone())).collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| if a.0 { a.2.id.cmp(&b.2.id) } else { a.1.cmp(&b.1) }));
    for (slot, (_, _, f)) in rows.iter_mut().zip(keyed) {
        *slot = f;
    }
}

pub async fn folder_sync(ctx: &Ctx, body: Option<Element>) -> Res {
    let status = |n: i64| Ok(status_only(fh::FOLDER_SYNC, fh::STATUS, n));
    // No root is 400/101 (the pipeline turns that into FolderSync/Status 101); another root is 10.
    let root = match take_root(body, fh::FOLDER_SYNC, || status_only(fh::FOLDER_SYNC, fh::STATUS, 10)) {
        Ok(r) => r,
        Err(res) => return res,
    };
    // Live capture: a SyncKey that is not a number is 9 (InvalidSyncKey); a missing one is 10.
    let Some(raw_key) = root.text_of(fh::SYNC_KEY) else { return status(10) };
    let Some((client_key, allow_recovery)) = parse_folder_key(raw_key) else { return status(9) };
    let _guard = ctx.db.lock(ctx.aid(), &ctx.dev.device_id).await;
    let dev = ctx.dev.device().await?;

    let (base, recovery) = if client_key == 0 {
        (0, false)
    } else if client_key == dev.hier_key {
        (dev.hier_modseq, false)
    } else if allow_recovery && Some(client_key) == dev.hier_prev_key {
        (dev.hier_prev_modseq.unwrap_or(0), true)
    } else {
        return status(9);
    };

    let (mut rows, modseq) = hierarchy_changes(ctx, base).await?;
    let by_id: HashMap<i64, Folder> = hierarchy_folders(ctx).await?.into_iter().map(|f| (f.id, f)).collect();
    hierarchy_order(&mut rows, &by_id);
    if client_key == 0 {
        ctx.dev.reset_folders_known().await?;
    }
    let new_key = dev.hier_key + 1;

    let mut ops: Vec<Element> = Vec::new();
    let mut learned: Vec<(i64, bool, String)> = Vec::new(); // (folder id, gone, signature)
    let mut updated: Vec<(i64, String)> = Vec::new();
    for f in rows.iter().filter(|f| is_visible(f)) {
        let existing = ctx.dev.folder_row(f.id).await?;
        let known = client_key != 0 && existing.as_ref().is_some_and(|r| r.known(client_key));
        if is_gone(f) {
            if known {
                let short = existing.map(|r| r.short_id).unwrap_or_default();
                ops.push(Element::new(fh::DELETE).with(Element::text(fh::SERVER_ID, short)));
                learned.push((f.id, true, String::new()));
            }
            continue;
        }
        let short = ctx.dev.ensure_short(f.id).await?;
        let parent = parent_short(ctx, f.parent_id, &by_id).await?;
        let sig = signature(f);
        if known {
            // Folders known from before signatures were stored are taken as unchanged.
            match existing.as_ref().and_then(|r| r.signature_at(client_key)) {
                Some(old) if old == sig => continue,
                None => {
                    ctx.dev.set_folder_sig(f.id, &sig, dev.hier_key).await?;
                    continue;
                }
                Some(_) => {}
            }
            ops.push(folder_element(fh::UPDATE, &short, &parent, &f.display_name, folder_type(f)));
            updated.push((f.id, sig));
        } else {
            // A client operation recorded with FolderHierarchySync.RecordClientOperation is never sent back,
            // not even when the client presents a key from before its own change (the recovery state).
            if existing.as_ref().is_some_and(|r| r.own_modseq == Some(f.modseq)) {
                continue;
            }
            ops.push(folder_element(fh::ADD, &short, &parent, &f.display_name, folder_type(f)));
            learned.push((f.id, false, sig));
        }
    }

    if client_key == 0 && ctx.version >= 140 {
        // Exchange adds the RecipientInfoCache folder to every full hierarchy sync.
        ops.push(folder_element(fh::ADD, RECIPIENT_INFO_ID, "0", "RecipientInfo", 19));
    }
    let mut resp_key = client_key.max(dev.hier_key);
    if !ops.is_empty() || recovery || client_key == 0 {
        resp_key = new_key;
        for (fid, sig) in updated {
            ctx.dev.set_folder_sig(fid, &sig, new_key).await?;
        }
        for (fid, gone, sig) in learned {
            if gone {
                let row = ctx.dev.folder_row(fid).await?;
                ctx.dev.mark_folder(fid, row.as_ref().and_then(|r| r.known_at), Some(new_key), None).await?;
            } else {
                ctx.dev.mark_folder(fid, Some(new_key), None, Some(&sig)).await?;
            }
        }
        let prev = if recovery {
            dev.hier_prev_key.zip(dev.hier_prev_modseq)
        } else if client_key == 0 {
            None
        } else {
            Some((dev.hier_key, dev.hier_modseq))
        };
        ctx.dev.set_hier(new_key, modseq, prev).await?;
    }

    let mut changes = Element::new(fh::CHANGES).with(Element::text(fh::COUNT, ops.len()));
    changes.children.extend(ops);
    Ok(Reply::Xml(
        Element::new(fh::FOLDER_SYNC)
            .with(Element::text(fh::STATUS, 1))
            .with(Element::text(fh::SYNC_KEY, resp_key))
            .with(changes),
    ))
}

/// Shared checks for the three modifying commands: validates the key and returns the hierarchy state.
/// The device row and the client's key when a FolderCreate/Update/Delete may proceed: the key must be the current
/// one or the previous one (the client lost the answer of the last change; the command is processed again).
// Sync_OutOfDisk (9); the answer then carries `SyncKey + 1`.
async fn modify_prelude(ctx: &Ctx, root: &Element) -> Result<Option<(crate::db::DeviceRow, i64)>, Fail> {
    let Some((key, allow_recovery)) = root.text_of(fh::SYNC_KEY).and_then(parse_folder_key) else {
        return Ok(None);
    };
    let dev = ctx.dev.device().await?;
    let current = key != 0 && key == dev.hier_key;
    let previous = allow_recovery && key != 0 && Some(key) == dev.hier_prev_key;
    Ok((current || previous).then_some((dev, key)))
}

/// With the previous key the id mapping of that state is loaded: a folder the last change created has no id in it.
// FolderDelete of a just-created folder with the previous key answer 110 (ServerErrorRetryLater).
async fn unknown_in_recovered_state(ctx: &Ctx, dev: &crate::db::DeviceRow, client_key: i64, folder: &Folder) -> Result<bool, Fail> {
    if client_key == dev.hier_key {
        return Ok(false);
    }
    Ok(ctx.dev.folder_row(folder.id).await?.and_then(|r| r.known_at).is_some_and(|k| k > client_key))
}

/// After a successful client-made change: advance the key, keep the base modseq (other pending changes are
/// still delivered) and remember which folder rows the client made itself.
async fn advance(ctx: &Ctx, dev: &crate::db::DeviceRow, client_key: i64) -> Result<i64, Fail> {
    let new_key = client_key + 1;
    ctx.dev.set_hier(new_key, dev.hier_modseq, Some((client_key, dev.hier_modseq))).await?;
    Ok(new_key)
}

fn store_status(e: &ex_store::Error) -> i64 {
    match e {
        ex_store::Error::NotFound => 4,
        ex_store::Error::Conflict(_) => 2,
        ex_store::Error::Invalid(m) if m.contains("well-known") => 3,
        ex_store::Error::Invalid(_) => 5,
        _ => 6,
    }
}

/// Whether one folder command's XML matches its request schema.
///
/// Exchange validates the request against `Xsd\v<version>\folder{create,update,delete}-request.xsd` before the
/// command runs (`Validator.ValidateXml`): the children come in a fixed sequence, ids are at most 64 characters,
/// `DisplayName` is 1..=256 characters and `Type` is an unsigned byte. A violation is the command's validation
/// error, `FolderHierarchy/Status 10`.
fn folder_schema_ok(root: &Element, expected: &[ex_wbxml::Tag]) -> bool {
    if root.children.iter().map(|c| c.tag).ne(expected.iter().copied()) {
        return false;
    }
    for c in &root.children {
        let len = c.as_str().map_or(0, |t| t.chars().count());
        let ok = match c.tag {
            t if t == fh::SYNC_KEY || t == fh::SERVER_ID || t == fh::PARENT_ID => len <= 64,
            t if t == fh::DISPLAY_NAME => (1..=256).contains(&len),
            t if t == fh::TYPE => c.as_i64().is_some_and(|v| (0..=255).contains(&v)),
            _ => true,
        };
        if !ok {
            return false;
        }
    }
    true
}

/// Whether a sibling folder already carries this display name (Exchange's FolderInformationComparer ignores case).
async fn sibling_name_taken(ctx: &Ctx, parent: i64, except: i64, name: &str) -> Result<bool, Fail> {
    Ok(hierarchy_folders(ctx)
        .await?
        .iter()
        .any(|f| f.id != except && f.parent_id == Some(parent) && !f.deleted && f.display_name.eq_ignore_ascii_case(name)))
}

pub async fn folder_create(ctx: &Ctx, body: Option<Element>) -> Res {
    let status = |n: i64| Ok(status_only(fh::FOLDER_CREATE, fh::STATUS, n));
    let root = match take_root(body, fh::FOLDER_CREATE, || status_only(fh::FOLDER_CREATE, fh::STATUS, 10)) {
        Ok(r) => r,
        Err(res) => return res,
    };
    // The request schema comes first: a missing, extra or out-of-order child, an over-long id or display name, or a
    // Type outside an unsigned byte is status 10 whatever the key.
    if !folder_schema_ok(&root, &[fh::SYNC_KEY, fh::PARENT_ID, fh::DISPLAY_NAME, fh::TYPE]) {
        return status(10);
    }
    let _guard = ctx.db.lock(ctx.aid(), &ctx.dev.device_id).await;
    let Some((dev, client_key)) = modify_prelude(ctx, &root).await? else {
        return status(9);
    };
    let (Some(parent), Some(name), Some(ty)) = (root.text_of(fh::PARENT_ID), root.text_of(fh::DISPLAY_NAME), root.int_of(fh::TYPE)) else {
        return status(10);
    };
    let Some(class) = class_for_type(ty) else {
        // The special folder type of 14.0 and later (19) is 3
        // (CreateOfSpecialFolder), every other unknown type is 10.
        return status(if ctx.version >= 140 && ty == 19 { 3 } else { 10 });
    };
    let parent_id = if parent == "0" || parent.is_empty() {
        ctx.store().folder_by_role(ctx.aid(), FolderRole::MsgFolderRoot).await?.id
    } else {
        match resolve(ctx, parent).await? {
            Some(p) => p.id,
            None => return status(5),
        }
    };
    let folder = match ctx.store().create_folder(ctx.aid(), parent_id, name, class).await {
        Ok(f) => f,
        Err(e) => return status(store_status(&e)),
    };
    let short = ctx.dev.ensure_short(folder.id).await?;
    let new_key = advance(ctx, &dev, client_key).await?;
    ctx.dev.mark_folder(folder.id, Some(new_key), None, Some(&signature(&folder))).await?;
    ctx.dev.set_folder_own(folder.id, folder.modseq).await?;
    Ok(Reply::Xml(
        Element::new(fh::FOLDER_CREATE)
            .with(Element::text(fh::STATUS, 1))
            .with(Element::text(fh::SYNC_KEY, new_key))
            .with(Element::text(fh::SERVER_ID, short)),
    ))
}

pub async fn folder_update(ctx: &Ctx, body: Option<Element>) -> Res {
    let status = |n: i64| Ok(status_only(fh::FOLDER_UPDATE, fh::STATUS, n));
    let root = match take_root(body, fh::FOLDER_UPDATE, || status_only(fh::FOLDER_UPDATE, fh::STATUS, 10)) {
        Ok(r) => r,
        Err(res) => return res,
    };
    if !folder_schema_ok(&root, &[fh::SYNC_KEY, fh::SERVER_ID, fh::PARENT_ID, fh::DISPLAY_NAME]) {
        return status(10);
    }
    let _guard = ctx.db.lock(ctx.aid(), &ctx.dev.device_id).await;
    let Some((dev, client_key)) = modify_prelude(ctx, &root).await? else {
        return status(9);
    };
    let (Some(server_id), Some(name)) = (root.text_of(fh::SERVER_ID), root.text_of(fh::DISPLAY_NAME)) else {
        return status(10);
    };
    let Some(folder) = resolve(ctx, server_id).await? else {
        return status(4);
    };
    if unknown_in_recovered_state(ctx, &dev, client_key, &folder).await? {
        return status(110);
    }
    // A default folder (IsDefaultFolderType) is never renamed or moved: 2.
    if folder.role().is_some() {
        return status(2);
    }
    let new_parent = match root.text_of(fh::PARENT_ID) {
        None => None,
        Some(p) => {
            let target = if p == "0" || p.is_empty() {
                ctx.store().folder_by_role(ctx.aid(), FolderRole::MsgFolderRoot).await?.id
            } else {
                match resolve(ctx, p).await? {
                    Some(f) => f.id,
                    None => return status(5),
                }
            };
            (Some(target) != folder.parent_id).then_some(target)
        }
    };
    let dest = new_parent.or(folder.parent_id).unwrap_or(0);
    if (new_parent.is_some() || folder.display_name != name) && sibling_name_taken(ctx, dest, folder.id, name).await? {
        return status(2);
    }
    let updated = match ctx.store().update_folder(ctx.aid(), folder.id, Some(name), new_parent).await {
        Ok(f) => f,
        Err(e) => return status(store_status(&e)),
    };
    let new_key = advance(ctx, &dev, client_key).await?;
    let row = ctx.dev.folder_row(folder.id).await?;
    ctx.dev.mark_folder(folder.id, row.and_then(|r| r.known_at).or(Some(new_key)), None, Some(&signature(&updated))).await?;
    ctx.dev.set_folder_own(folder.id, updated.modseq).await?;
    Ok(Reply::Xml(Element::new(fh::FOLDER_UPDATE).with(Element::text(fh::STATUS, 1)).with(Element::text(fh::SYNC_KEY, new_key))))
}

pub async fn folder_delete(ctx: &Ctx, body: Option<Element>) -> Res {
    let status = |n: i64| Ok(status_only(fh::FOLDER_DELETE, fh::STATUS, n));
    let root = match take_root(body, fh::FOLDER_DELETE, || status_only(fh::FOLDER_DELETE, fh::STATUS, 10)) {
        Ok(r) => r,
        Err(res) => return res,
    };
    if !folder_schema_ok(&root, &[fh::SYNC_KEY, fh::SERVER_ID]) {
        return status(10);
    }
    let _guard = ctx.db.lock(ctx.aid(), &ctx.dev.device_id).await;
    let Some((dev, client_key)) = modify_prelude(ctx, &root).await? else {
        return status(9);
    };
    let Some(server_id) = root.text_of(fh::SERVER_ID) else {
        return status(10);
    };
    let Some(folder) = resolve(ctx, server_id).await? else {
        return status(4);
    };
    if unknown_in_recovered_state(ctx, &dev, client_key, &folder).await? {
        return status(110);
    }
    // The folder and its subfolders disappear; the client removes them itself.
    let all = hierarchy_folders(ctx).await?;
    let mut subtree = vec![folder.id];
    let mut i = 0;
    while i < subtree.len() {
        let p = subtree[i];
        subtree.extend(all.iter().filter(|f| f.parent_id == Some(p)).map(|f| f.id));
        i += 1;
    }
    if let Err(e) = ctx.store().delete_folder(ctx.aid(), folder.id).await {
        return status(store_status(&e));
    }
    let new_key = advance(ctx, &dev, client_key).await?;
    for fid in subtree {
        if let Some(row) = ctx.dev.folder_row(fid).await? {
            ctx.dev.mark_folder(fid, row.known_at, Some(new_key), None).await?;
        }
    }
    Ok(Reply::Xml(Element::new(fh::FOLDER_DELETE).with(Element::text(fh::STATUS, 1)).with(Element::text(fh::SYNC_KEY, new_key))))
}
