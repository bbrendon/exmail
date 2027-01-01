//! File attachments of MIME messages: GetAttachment, CreateAttachment, DeleteAttachment.

use super::{close, items::replace_content, message, open, require, typed_children};
use crate::{
    Ctx, access,
    error::{EwsError, R},
    ids::{self, Kind},
    mime::{self, Att},
    props, render,
    xml::{Node, Out},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_store::{Item, MessageUpdate, NamedPropKey};

const PSETID_ADDRESS: uuid::Uuid = uuid::Uuid::from_u128(0x0006_2004_0000_0000_c000_0000_0000_0046);

/// `PidLidHasPicture` as Outlook wrote it says what the contact had then: drop it when the photo is added or deleted
/// here, so that MAPI derives it from the photo again.
async fn photo_changed(ctx: &Ctx, item: Item) -> R<Item> {
    let key = NamedPropKey::Lid { guid: PSETID_ADDRESS, lid: 0x8015 };
    let Some(id) = ctx.store().named_property_ids(ctx.aid(), &[key], false).await?.into_iter().next().flatten() else { return Ok(item) };
    Ok(ctx.store().update_message(ctx.aid(), item.id, MessageUpdate { overlay_delete: vec![id], ..Default::default() }).await?)
}

/// Decodes an AttachmentId into (item, attachment index).
pub(super) async fn resolve_attachment(ctx: &Ctx, id: &str, need: u32) -> R<(Ctx, Item, usize)> {
    // Lab: an id that does not decode is ErrorInvalidIdMalformed.
    let d = ids::decode(id)?;
    if d.kind != Kind::Item || d.attachments.len() != 1 || d.attachments[0].len() != 4 {
        return Err(EwsError::new("ErrorInvalidAttachmentId"));
    }
    let idx = u32::from_le_bytes([d.attachments[0][0], d.attachments[0][1], d.attachments[0][2], d.attachments[0][3]]) as usize;
    let tctx = access::mailbox_by_guid(ctx, &d.guid).await?;
    let item = tctx.store().item(tctx.aid(), d.id).await.map_err(|_| EwsError::new("ErrorItemNotFound"))?;
    let folder = tctx.store().folder(tctx.aid(), item.folder_id).await.map_err(|_| EwsError::new("ErrorItemNotFound"))?;
    access::require(&tctx, &folder, need).await?;
    Ok((tctx, item, idx))
}

fn root_attrs(ctx: &Ctx, item: &Item) -> (String, String) {
    (ids::item_id(&ctx.ids, item), ids::item_change_key(&ctx.ids.guid, item))
}

/// Lab: GetAttachment answers the id (without the root item attributes), name, content type, content id and location, and the
/// content; Size, IsInline and IsContactPhoto are not part of it.
fn write_file_attachment(ctx: &Ctx, o: &mut Out, item: &Item, idx: usize, a: &Att, _photo: bool, content: bool) {
    o.start("t:FileAttachment", &[]);
    o.empty("t:AttachmentId", &[("Id", &render::attachment_id(ctx, item, idx))]);
    o.el("t:Name", &a.name);
    o.el("t:ContentType", &a.content_type);
    if let Some(c) = &a.content_id {
        o.el("t:ContentId", c);
    }
    if let Some(c) = &a.content_location {
        o.el("t:ContentLocation", c);
    }
    if content {
        o.el("t:Content", &B64.encode(&a.data));
    }
    o.end("t:FileAttachment");
}

pub async fn get_attachment(ctx: &Ctx, req: &Node) -> R<String> {
    let ids_node = typed_children(Some(req.m("AttachmentIds").ok_or_else(|| EwsError::msg("ErrorInternalServerError", "An internal server error occurred. The operation failed."))?));
    let mut o = Out::new();
    open(&mut o, "GetAttachment");
    for n in ids_node {
        let r: R<String> = async {
            let (ctx, item, idx) = resolve_attachment(ctx, n.attr("Id").unwrap_or_default(), access::need::READ).await?;
            let ctx = &ctx;
            let mut x = Out::new();
            x.start("m:Attachments", &[]);
            if item.blob.is_none() {
                // Calendar items, contacts and tasks keep their attachments (and a contact's photo) in the props.
                let atts = props::pim_attachments(&item.item_class, &item.props);
                let (a, photo) = atts.get(idx).ok_or_else(|| EwsError::new("ErrorInvalidAttachmentId"))?;
                write_file_attachment(ctx, &mut x, &item, idx, a, *photo, true);
            } else {
                let raw = ctx.store().item_content(&item).await.map_err(|_| EwsError::new("ErrorItemCorrupt"))?;
                let doc = mime::parse_opened(&raw, &item.item_class, true, ctx.opens_signed());
                let a = doc.attachments.get(idx).ok_or_else(|| EwsError::new("ErrorInvalidAttachmentId"))?;
                write_file_attachment(ctx, &mut x, &item, idx, a, false, true);
            }
            x.end("m:Attachments");
            Ok(x.finish())
        }
        .await;
        message(&mut o, "GetAttachmentResponseMessage", r);
    }
    close(&mut o, "GetAttachment");
    Ok(o.finish())
}

pub async fn create_attachment(ctx: &Ctx, req: &Node) -> R<String> {
    let parent = require(req.m("ParentItemId"), "ParentItemId")?;
    let list = typed_children(Some(require(req.m("Attachments"), "Attachments")?));
    let mut o = Out::new();
    open(&mut o, "CreateAttachment");
    // All attachments go in with one rewrite of the message (its id changes once).
    let prepared: R<(Ctx, Item, Vec<usize>)> = async {
        let (ctx, item, _) = render::resolve_item(ctx, parent, access::need::EDIT).await?;
        let pim = item.blob.is_none();
        if pim && !matches!(render::kind_of(&item.item_class), render::ItemKind::Calendar | render::ItemKind::Contact | render::ItemKind::Task) {
            return Err(EwsError::new("ErrorInvalidOperation"));
        }
        let mut parsed = Vec::new();
        for a in &list {
            if a.name != "FileAttachment" {
                // TODO(live): ItemAttachment / ReferenceAttachment.
                return Err(EwsError::msg("ErrorInvalidOperation", "Only file attachments are supported."));
            }
            let data = match a.t("Content") {
                Some(c) => super::items::b64_decode(c.trimmed()).ok_or_else(|| EwsError::msg("ErrorInvalidRequest", "The attachment content is not valid base64."))?,
                None => Vec::new(),
            };
            let att = Att {
                name: a.t_text("Name").unwrap_or("attachment").to_owned(),
                content_type: a.t_text("ContentType").unwrap_or("application/octet-stream").to_owned(),
                content_id: a.t_text("ContentId").map(str::to_owned).filter(|s| !s.is_empty()),
                content_location: a.t_text("ContentLocation").map(str::to_owned),
                inline: a.t_text("IsInline").and_then(crate::xml::parse_bool).unwrap_or(false),
                size: data.len(),
                data,
                pim_id: String::new(),
            };
            parsed.push((att, a.t_text("IsContactPhoto").and_then(crate::xml::parse_bool).unwrap_or(false)));
        }
        let mut added = Vec::new();
        let new_item = if pim {
            // Attachments of calendar items, contacts and tasks live in the props; a contact has one photo.
            let mut atts = props::pim_attachments(&item.item_class, &item.props);
            let mut new_photo = false;
            for (att, photo) in parsed {
                let photo = photo && render::kind_of(&item.item_class) == render::ItemKind::Contact;
                new_photo |= photo;
                if photo {
                    atts.retain(|(_, p)| !p);
                    atts.insert(0, (att, true));
                    added.push(0);
                } else {
                    atts.push((att, false));
                    added.push(atts.len() - 1);
                }
            }
            let p = props::set_pim_attachments(&item.item_class, &item.props, &atts);
            let updated = ctx.store().update_props(ctx.aid(), item.id, &item.subject, &p).await?;
            if new_photo { photo_changed(&ctx, updated).await? } else { updated }
        } else {
            let raw = ctx.store().item_content(&item).await.map_err(|_| EwsError::new("ErrorItemCorrupt"))?;
            let mut doc = mime::parse_item(&raw, &item.item_class, true);
            for (att, _) in parsed {
                added.push(doc.attachments.len());
                doc.attachments.push(att);
            }
            replace_content(&ctx, &item, &mime::build(&doc, true), item.flags, &item.keywords).await?
        };
        Ok((ctx, new_item, added))
    }
    .await;
    match prepared {
        Ok((ctx, item, added)) => {
            let ctx = &ctx;
            for idx in added {
                let mut x = Out::new();
                x.start("m:Attachments", &[]);
                let (root, ck) = root_attrs(ctx, &item);
                x.start("t:FileAttachment", &[]);
                x.empty(
                    "t:AttachmentId",
                    &[("Id", &render::attachment_id(ctx, &item, idx)), ("RootItemId", &root), ("RootItemChangeKey", &ck)],
                );
                x.end("t:FileAttachment");
                x.end("m:Attachments");
                message(&mut o, "CreateAttachmentResponseMessage", Ok(x.finish()));
            }
        }
        Err(e) => {
            for _ in &list {
                message(&mut o, "CreateAttachmentResponseMessage", Err(e.clone()));
            }
        }
    }
    close(&mut o, "CreateAttachment");
    Ok(o.finish())
}

pub async fn delete_attachment(ctx: &Ctx, req: &Node) -> R<String> {
    let ids_node = typed_children(Some(require(req.m("AttachmentIds"), "AttachmentIds")?));
    let mut resolved: Vec<R<(Ctx, Item, usize)>> = Vec::new();
    for n in &ids_node {
        resolved.push(resolve_attachment(ctx, n.attr("Id").unwrap_or_default(), access::need::EDIT).await);
    }
    // Group by item so each message is rewritten once.
    let mut new_roots: std::collections::HashMap<i64, R<Item>> = std::collections::HashMap::new();
    let mut roots: Vec<i64> = resolved.iter().flatten().map(|(_, i, _)| i.id).collect();
    roots.sort_unstable();
    roots.dedup();
    for root in roots {
        let (ictx, item) = resolved.iter().flatten().find(|(_, i, _)| i.id == root).map(|(c, i, _)| (c.clone(), i.clone())).expect("root exists");
        let ctx = &ictx;
        let mut idxs: Vec<usize> = resolved.iter().flatten().filter(|(_, i, _)| i.id == root).map(|(_, _, x)| *x).collect();
        idxs.sort_unstable_by(|a, b| b.cmp(a));
        idxs.dedup();
        let r: R<Item> = async {
            if item.blob.is_none() {
                let mut atts = props::pim_attachments(&item.item_class, &item.props);
                let mut photo = false;
                for i in &idxs {
                    if *i >= atts.len() {
                        return Err(EwsError::new("ErrorInvalidAttachmentId"));
                    }
                    photo |= atts.remove(*i).1;
                }
                let p = props::set_pim_attachments(&item.item_class, &item.props, &atts);
                let updated = ctx.store().update_props(ctx.aid(), item.id, &item.subject, &p).await?;
                return if photo { photo_changed(ctx, updated).await } else { Ok(updated) };
            }
            let raw = ctx.store().item_content(&item).await.map_err(|_| EwsError::new("ErrorItemCorrupt"))?;
            let mut doc = mime::parse_opened(&raw, &item.item_class, true, ctx.opens_signed());
            for i in &idxs {
                if *i >= doc.attachments.len() {
                    return Err(EwsError::new("ErrorInvalidAttachmentId"));
                }
                doc.attachments.remove(*i);
            }
            if doc.outer.is_some() {
                return Ok(item.clone());
            }
            replace_content(ctx, &item, &mime::build(&doc, true), item.flags, &item.keywords).await
        }
        .await;
        new_roots.insert(root, r);
    }
    let mut o = Out::new();
    open(&mut o, "DeleteAttachment");
    for r in resolved {
        let res: R<String> = match r {
            Err(e) => Err(e),
            Ok((ictx, item, _)) => match new_roots.get(&item.id) {
                Some(Ok(new)) => {
                    let (root, ck) = root_attrs(&ictx, new);
                    let mut x = Out::new();
                    x.empty("m:RootItemId", &[("RootItemId", &root), ("RootItemChangeKey", &ck)]);
                    Ok(x.finish())
                }
                Some(Err(e)) => Err(e.clone()),
                None => Err(EwsError::new("ErrorItemNotFound")),
            },
        };
        message(&mut o, "DeleteAttachmentResponseMessage", res);
    }
    close(&mut o, "DeleteAttachment");
    Ok(o.finish())
}
