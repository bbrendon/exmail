//! SyncFolderHierarchy and SyncFolderItems with our own opaque, versioned SyncState cookie.

use super::{close, message, open, require, typed_children};
use crate::{
    Ctx, access,
    error::{EwsError, R},
    ids::{self, Kind, SyncState},
    render::{self, Shape, resolve_folder},
    xml::{Node, Out},
};
use ex_store::{FolderRole, Folder};
use std::collections::HashSet;

/// `MaxSyncChangesReturnedType` upper bound.
const MAX_CHANGES: usize = 512;

pub async fn sync_folder_hierarchy(ctx: &Ctx, req: &Node) -> R<String> {
    let shape = Shape::parse(req.m("FolderShape"), false)?;
    let state_str = req.m("SyncState").map(|s| s.trimmed().to_owned()).unwrap_or_default();
    let mut o = Out::new();
    open(&mut o, "SyncFolderHierarchy");
    let r: R<String> = async {
        let (ctx, root) = match req.m("SyncFolderId").and_then(|s| s.children.first()) {
            Some(n) => resolve_folder(ctx, n, access::need::VISIBLE).await?,
            None => {
                let own = ctx.own();
                let f = own.store().folder_by_role(own.aid(), FolderRole::MsgFolderRoot).await?;
                (own, f)
            }
        };
        let ctx = &ctx;
        let st = if state_str.is_empty() {
            None
        } else {
            let s = SyncState::decode(&state_str)?;
            if !s.hierarchy || s.folder_id != root.id {
                return Err(EwsError::new("ErrorInvalidSyncStateData"));
            }
            Some(s)
        };
        let since = st.as_ref().map_or(0, |s| s.modseq);
        let wm = st.as_ref().map_or(0, |s| s.watermark);
        let all = render::visible_folders(ctx).await?;
        let (rows, modseq) = ctx.store().folder_changes_ews(ctx.aid(), since).await?;
        let in_subtree = |f: &Folder| {
            let mut cur = f.parent_id;
            while let Some(p) = cur {
                if p == root.id {
                    return true;
                }
                cur = all.iter().find(|x| x.id == p).and_then(|x| x.parent_id);
            }
            false
        };
        // Live capture: folders come in tree order, siblings sorted by name.
        let mut tree: Vec<&Folder> = Vec::new();
        super::folders::collect(&all, root.id, true, &mut tree);
        let mut rows = rows;
        rows.sort_by_key(|f| tree.iter().position(|t| t.id == f.id).unwrap_or(usize::MAX));
        let mut x = Out::new();
        x.start("m:Changes", &[]);
        for f in &rows {
            // A folder hidden after the client learned of it is a deletion for the client.
            if f.deleted || !f.listed_by_ews() {
                if st.is_some() && f.id <= wm {
                    x.start("t:Delete", &[]);
                    x.empty("t:FolderId", &[("Id", &crate::ids::encode(&ctx.ids, Kind::Folder, f.id, &[])), ("ChangeKey", &crate::ids::bare_change_key(&ctx.ids, Kind::Folder))]);
                    x.end("t:Delete");
                }
                continue;
            }
            if f.id == root.id || !in_subtree(f) {
                continue;
            }
            let tag = if st.is_none() || f.id > wm { "t:Create" } else { "t:Update" };
            x.start(tag, &[]);
            render::write_folder(ctx, &mut x, f, &all, &shape).await?;
            x.end(tag);
        }
        x.end("m:Changes");
        let new_wm = all.iter().map(|f| f.id).max().unwrap_or(0).max(wm);
        let new = SyncState { hierarchy: true, folder_id: root.id, modseq, watermark: new_wm, initial: false };
        let mut out = Out::new();
        out.el("m:SyncState", &new.encode());
        out.bool_el("m:IncludesLastFolderInRange", true);
        out.raw(&x.finish());
        Ok(out.finish())
    }
    .await;
    message(&mut o, "SyncFolderHierarchyResponseMessage", r);
    close(&mut o, "SyncFolderHierarchy");
    Ok(o.finish())
}

enum Ev<'a> {
    Changed(&'a ex_store::Item),
    Removed(i64, i64),
}

pub async fn sync_folder_items(ctx: &Ctx, req: &Node) -> R<String> {
    let shape = Shape::parse(req.m("ItemShape"), true)?;
    let state_str = req.m("SyncState").map(|s| s.trimmed().to_owned()).unwrap_or_default();
    // Lab: no MaxChangesReturned or 0 answers with the state unchanged and no changes (IncludesLastItemInRange false);
    // anything above 512 is clamped to 512.
    let max = match req.m("MaxChangesReturned") {
        None => 0,
        Some(n) => n.trimmed().parse::<usize>().map_err(|_| EwsError::new("ErrorInvalidRequest"))?.min(MAX_CHANGES),
    };
    let ignore_nodes = typed_children(req.m("Ignore"));
    let folder_node = require(req.m("SyncFolderId"), "SyncFolderId")?.children.first().ok_or_else(|| EwsError::new("ErrorInvalidFolderId"))?;
    let mut o = Out::new();
    open(&mut o, "SyncFolderItems");
    let r: R<String> = async {
        let mut ignore: HashSet<i64> = HashSet::new();
        for n in &ignore_nodes {
            if n.attr("ChangeKey").is_none() {
                return Err(EwsError::msg("ErrorChangeKeyRequiredForWriteOperations", "ChangeKey is required for this operation."));
            }
            if let Ok(d) = ids::decode_item(n.attr("Id").unwrap_or_default()) {
                ignore.insert(d.id);
            }
        }
        let (ctx, folder) = resolve_folder(ctx, folder_node, access::need::READ).await.map_err(|e| if e.code == "ErrorFolderNotFound" { EwsError::new("ErrorSyncFolderNotFound") } else { e })?;
        let ctx = &ctx;
        let st = if state_str.is_empty() {
            SyncState { hierarchy: false, folder_id: folder.id, modseq: 0, watermark: 0, initial: true }
        } else {
            let s = SyncState::decode(&state_str)?;
            if s.hierarchy || s.folder_id != folder.id {
                return Err(EwsError::new("ErrorInvalidSyncStateData"));
            }
            s
        };
        if max == 0 {
            let mut out = Out::new();
            out.el("m:SyncState", &st.encode());
            out.bool_el("m:IncludesLastItemInRange", false);
            out.empty("m:Changes", &[]);
            return Ok(out.finish());
        }
        // At most `max + 1` entries of each kind: `more` only needs to know whether one more follows.
        let ch = ctx.store().changes_limited(ctx.aid(), folder.id, st.modseq, max as i64 + 1).await?;
        let mut evs: Vec<(i64, Ev<'_>)> = ch.changed.iter().map(|i| (i.modseq, Ev::Changed(i))).collect();
        if !st.initial {
            evs.extend(ch.removed.iter().map(|t| (t.modseq, Ev::Removed(t.item_id, t.created_modseq))));
        }
        evs.sort_by_key(|(m, _)| *m);
        let more = evs.len() > max;
        evs.truncate(max);
        let new_modseq = if more { evs.last().map_or(st.modseq, |(m, _)| *m) } else { ch.modseq };
        // Exchange2010_SP2 and later, which sets ManifestConfigFlags.OrderByDeliveryTime
        // (MailboxSyncProvider.GetConfigFlags): changes come newest delivery first; the manifest callback
        // reports the deletes after the changes.
        if ctx.ver >= crate::Ver::EXCHANGE2010_SP2 {
            evs.sort_by(|(_, a), (_, b)| match (a, b) {
                (Ev::Changed(x), Ev::Changed(y)) => y.received_at.cmp(&x.received_at).then(y.id.cmp(&x.id)),
                (Ev::Changed(_), Ev::Removed(..)) => std::cmp::Ordering::Less,
                (Ev::Removed(..), Ev::Changed(_)) => std::cmp::Ordering::Greater,
                _ => std::cmp::Ordering::Equal,
            });
        }
        let mut wm = st.watermark;
        let mut x = Out::new();
        x.start("m:Changes", &[]);
        for (_, ev) in &evs {
            match ev {
                Ev::Changed(it) => {
                    // `created_modseq`: entered the folder after the client's last sync (new, copied or moved in).
                    let create = st.initial || it.created_modseq > st.modseq;
                    wm = wm.max(it.uid);
                    if ignore.contains(&it.id) {
                        continue;
                    }
                    let tag = if create { "t:Create" } else { "t:Update" };
                    x.start(tag, &[]);
                    render::write_item(ctx, &mut x, it, &shape).await?;
                    x.end(tag);
                }
                Ev::Removed(id, gen_) => {
                    x.start("t:Delete", &[]);
                    let id = crate::ids::encode_stamped(&ctx.ids, Kind::Item, *id, crate::ids::stamp_of(*gen_), &[]);
                    x.empty("t:ItemId", &[("Id", &id), ("ChangeKey", &crate::ids::bare_change_key(&ctx.ids, Kind::Item))]);
                    x.end("t:Delete");
                }
            }
        }
        x.end("m:Changes");
        let new = SyncState { hierarchy: false, folder_id: folder.id, modseq: new_modseq, watermark: wm, initial: st.initial && more };
        let mut out = Out::new();
        out.el("m:SyncState", &new.encode());
        out.bool_el("m:IncludesLastItemInRange", !more);
        out.raw(&x.finish());
        Ok(out.finish())
    }
    .await;
    message(&mut o, "SyncFolderItemsResponseMessage", r);
    close(&mut o, "SyncFolderItems");
    Ok(o.finish())
}
