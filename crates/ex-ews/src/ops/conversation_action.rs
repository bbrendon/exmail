//! `ApplyConversationAction` (`Microsoft.Exchange.Services.Messaging.ApplyConversationActionBase.ApplyConversationActions`):
//! one action on every message of a conversation.
//!
//! With a `ContextFolderId` only the conversation's messages in that folder are touched, without one the whole conversation;
//! `ConversationLastSyncTime` spares messages that arrived after the client's last sync (`ConversationActionManager`).
//! The `Always*` actions keep a conversation action item (`IPM.ConversationAction` in Conversation Action Settings,
//! `ConversationActionItem`) that delivery applies to the conversation's new messages (`ex_store::conv_action`).

use super::conversation::{conversation_members, is_message};
use super::{close, error_message, open, require};
use crate::{
    Ctx, access,
    error::{EwsError, R},
    ids,
    render::resolve_folder,
    xml::{NS_T, Node, Out},
};
use chrono::{DateTime, Utc};
use ex_store::{Flags, FolderRole, Item};
use std::collections::HashSet;

pub async fn apply_conversation_action(ctx: &Ctx, req: &Node) -> R<String> {
    let actions = require(req.m("ConversationActions"), "ConversationActions")?;
    let mut o = Out::new();
    open(&mut o, "ApplyConversationAction");
    for a in actions.all(NS_T, "ConversationAction") {
        match apply_one(ctx, a).await {
            Ok(()) => {
                o.start("m:ApplyConversationActionResponseMessage", &[("ResponseClass", "Success")]);
                o.el("m:ResponseCode", "NoError");
                o.end("m:ApplyConversationActionResponseMessage");
            }
            // Lab: the refused null tag fails the whole request (a fault), not the one action.
            Err(e) if e.code == "ErrorInternalServerError" => return Err(e),
            Err(e) => error_message(&mut o, "ApplyConversationActionResponseMessage", &e),
        }
    }
    close(&mut o, "ApplyConversationAction");
    Ok(o.finish())
}

fn invalid(m: impl Into<String>) -> EwsError {
    EwsError::msg("ErrorInvalidOperation", m.into())
}

async fn apply_one(ctx: &Ctx, a: &Node) -> R<()> {
    let action = a.t_text("Action").unwrap_or_default().trim().to_owned();
    let id_node = require(a.t("ConversationId"), "ConversationId")?;
    let (guid, conv) = ids::decode_conversation(id_node.attr("Id").unwrap_or_default())?;
    let tctx = access::mailbox_by_guid(ctx, &guid).await?;
    let synced = a.t_text("ConversationLastSyncTime").and_then(|t| DateTime::parse_from_rfc3339(t.trim()).ok()).map(|t| t.with_timezone(&Utc));
    // The destination of Move and Copy.
    let destination = match a.t("DestinationFolderId") {
        Some(d) => Some(resolve_folder(ctx, d.children.first().ok_or_else(|| EwsError::new("ErrorInvalidFolderId"))?, access::need::CREATE).await?),
        None => None,
    };
    let candidates: Vec<Item> = match a.t("ContextFolderId").and_then(|c| c.children.first()) {
        Some(c) => {
            let (fctx, folder) = resolve_folder(&tctx, c, access::need::READ).await?;
            fctx.store().items_by_conversation(fctx.aid(), &conv).await?.into_iter().filter(|i| i.folder_id == folder.id && is_message(i)).collect()
        }
        None => conversation_members(&tctx, &HashSet::new(), &conv).await?,
    };
    let members: Vec<Item> =
        candidates.into_iter().filter(|i| ex_store::conversation::id(&i.subject) == conv && synced.is_none_or(|t| i.received_at <= t)).collect();
    match action.as_str() {
        "SetReadState" => {
            let read = a.t_text("IsRead").map(|v| v.trim() == "true").ok_or_else(|| invalid("The IsRead value is required for the SetReadState conversation action."))?;
            // One transaction for the conversation, not a turn at the write lock for every message.
            let changes: Vec<(i64, Flags)> = members
                .iter()
                .filter_map(|it| {
                    let want = if read { it.flags.with(Flags::SEEN) } else { it.flags.without(Flags::SEEN) };
                    (want != it.flags).then_some((it.id, want))
                })
                .collect();
            // A message deleted meanwhile is answered as when each was set by itself.
            if tctx.store().set_flags_many(tctx.aid(), &changes).await? < changes.len() {
                return Err(ex_store::Error::NotFound.into());
            }
        }
        "SetRetentionPolicy" => {
            let kind = a.t_text("RetentionPolicyType").map(str::trim).ok_or_else(|| {
                invalid("The RetentionPolicyType value is required for the SetRetentionPolicy conversation action.")
            })?;
            // Archive tags are not put on items yet (see analysis/125, a known difference): Outlook on the web still draws
            // "use parent folder policy" for archiving, and clearing what cannot be set is already done. Setting one is
            // refused. (Exchange refuses the clearing too, `PolicyTagSetter`'s null tag; lab.)
            if kind == "Archive" && a.t_text("RetentionPolicyTagId").map(str::trim).is_none_or(str::is_empty) {
                return Ok(());
            }
            if kind != "Delete" {
                return Err(invalid("The conversation action SetRetentionPolicy is not supported for archive tags by this server."));
            }
            let id = a.t_text("RetentionPolicyTagId").map(str::trim).filter(|v| !v.is_empty());
            // Without a tag `PolicyTagSetter` refuses the null tag (`ArgumentValidator.ThrowIfNull`).
            let id = id.ok_or_else(|| EwsError::new("ErrorInternalServerError"))?;
            let tag = uuid::Uuid::parse_str(id).ok().filter(|g| !g.is_nil()).ok_or_else(|| EwsError::new("ErrorInvalidRetentionTagIdGuid"))?;
            super::retention_tag::check(tctx.store(), tctx.aid(), tag).await?;
            for it in &members {
                ex_directory::mrm::assign_item_tag(tctx.store(), tctx.aid(), it.id, Some(tag)).await?;
            }
        }
        "Delete" => {
            let kind = a.t_text("DeleteType").map(str::trim).ok_or_else(|| invalid("The DeleteType value is required for the Delete conversation action."))?;
            let deleted = tctx.store().folder_by_role(tctx.aid(), FolderRole::DeletedItems).await?;
            for it in &members {
                match kind {
                    "HardDelete" => tctx.store().purge_item(tctx.aid(), it.id).await?,
                    "SoftDelete" => tctx.store().delete_item(tctx.aid(), it.id).await?,
                    _ if it.folder_id == deleted.id => {}
                    _ => {
                        tctx.store().move_item(tctx.aid(), it.id, deleted.id).await?;
                    }
                }
            }
        }
        "Move" | "Copy" => {
            let (_, dest) = destination.ok_or_else(|| invalid(format!("The DestinationFolderId value is required for the {action} conversation action.")))?;
            for it in &members {
                if action == "Move" {
                    if it.folder_id != dest.id {
                        tctx.store().move_item(tctx.aid(), it.id, dest.id).await?;
                    }
                } else {
                    tctx.store().copy_item(tctx.aid(), it.id, dest.id).await?;
                }
            }
        }
        "Flag" => {
            let f = a.t("Flag").ok_or_else(|| invalid("The Flag value is required for the Flag conversation action."))?;
            let follow = super::items::parse_flag(f, &ctx.tz.zone()).ok_or_else(|| invalid("The Flag value is required for the Flag conversation action."))?;
            for it in &members {
                tctx.store().set_follow_up(tctx.aid(), it.id, follow.clone()).await?;
            }
        }
        "AlwaysDelete" => {
            let enable = a.t_text("EnableAlwaysDelete").map(|v| v.trim() == "true").unwrap_or(false);
            let process = a.t_text("ProcessRightAway").map(|v| v.trim() == "true").unwrap_or(false);
            let topic = conversation_topic(&members, &tctx, &conv).await;
            tctx.store().set_conversation_always_delete(tctx.aid(), &conv, &topic, enable, process).await?;
        }
        "AlwaysMove" => {
            let process = a.t_text("ProcessRightAway").map(|v| v.trim() == "true").unwrap_or(false);
            let topic = conversation_topic(&members, &tctx, &conv).await;
            let folder = destination.as_ref().map(|(_, f)| f.id);
            tctx.store().set_conversation_always_move(tctx.aid(), &conv, &topic, folder, process).await?;
        }
        "AlwaysCategorize" => {
            let process = a.t_text("ProcessRightAway").map(|v| v.trim() == "true").unwrap_or(false);
            let cats: Vec<String> = a.t("Categories").map(|c| c.all(NS_T, "String").map(|s| s.trimmed().to_owned()).filter(|s| !s.is_empty()).collect()).unwrap_or_default();
            let topic = conversation_topic(&members, &tctx, &conv).await;
            tctx.store().set_conversation_always_categorize(tctx.aid(), &conv, &topic, Some(cats), process).await?;
        }
        other => return Err(invalid(format!("The conversation action {other} is not supported by this server."))),
    }
    Ok(())
}

/// The topic a new conversation action item is named after: the normalized subject of a message of the conversation.
async fn conversation_topic(members: &[Item], tctx: &Ctx, conv: &[u8; 16]) -> String {
    if let Some(m) = members.first() {
        return ex_store::conversation::topic(&m.subject);
    }
    match tctx.store().items_by_conversation(tctx.aid(), conv).await {
        Ok(v) => v.first().map(|m| ex_store::conversation::topic(&m.subject)).unwrap_or_default(),
        Err(_) => String::new(),
    }
}
