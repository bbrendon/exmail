//! MarkAsJunk.
//!
//! The lists
//! are the `junk_email` account config that delivery reads (`ex-smtp/src/antispam/junk.rs`, the properties of
//! `Get-MailboxJunkEmailConfiguration`).

use super::{close, items::resolve_any, message, open, require, typed_children};
use crate::render::resolve_folder;
use crate::{
    Ctx, access,
    error::{EwsError, R},
    render,
    xml::{Node, Out},
};
use access::need;
use ex_store::{Flags, FolderRole};
use serde_json::{Map, Value};

/// Account config key (`ex_smtp::antispam::junk::KEY`).
const KEY: &str = "junk_email";
const TRUSTED_SENDERS: &str = "TrustedSendersAndDomains";
const TRUSTED_RECIPIENTS: &str = "TrustedRecipientsAndDomains";
const BLOCKED_SENDERS: &str = "BlockedSendersAndDomains";
/// `JunkEmailCollection.MaximumEntrySize`.
const MAX_ENTRY_SIZE: usize = 512;
/// `IJunkEmailRuleSettings.DefaultMaxNumberOfTrustedEntries` / `...BlockedEntries` (the mailbox's MaxSafeSenders / MaxBlockedSenders).
const MAX_TRUSTED: usize = 1024;
const MAX_BLOCKED: usize = 65535;

/// `JunkEmailCollection.ValidationProblem` of an add.
#[derive(Debug, PartialEq, Eq)]
enum Problem {
    NoError,
    Duplicate,
    FormatError,
    Empty,
    TooBig,
    TooManyEntries,
}

fn list_of<'a>(cfg: &'a mut Map<String, Value>, key: &str) -> &'a mut Vec<Value> {
    let v = cfg.entry(key.to_owned()).or_insert_with(|| Value::Array(vec![]));
    if !v.is_array() {
        *v = Value::Array(vec![]);
    }
    match v {
        Value::Array(a) => a,
        _ => unreachable!("the entry was just made an array"),
    }
}

/// `JunkEmailCollection.Remove`: every entry equal to `value`, case-insensitively.
fn remove(list: &mut Vec<Value>, value: &str) -> bool {
    let before = list.len();
    list.retain(|e| !e.as_str().is_some_and(|s| s.eq_ignore_ascii_case(value)));
    list.len() != before
}

/// `SmtpAddress.IsValidSmtpAddress` for the addresses a message sender can have (also for `user` + domain).
fn valid_address(s: &str) -> bool {
    s.split_once('@').is_some_and(|(l, d)| !l.is_empty() && !d.is_empty() && !d.contains('@') && d.contains('.') && !s.chars().any(|c| c.is_whitespace() || c.is_control()))
}

/// `JunkEmailCollection.TryAdd` / `CheckValue`.
fn try_add(list: &mut Vec<Value>, value: &str, max: usize) -> Problem {
    if value.is_empty() {
        return Problem::Empty;
    }
    if value.len() > MAX_ENTRY_SIZE {
        return Problem::TooBig;
    }
    if !valid_address(value) {
        return Problem::FormatError;
    }
    if list.iter().any(|e| e.as_str().is_some_and(|s| s.eq_ignore_ascii_case(value))) {
        return Problem::Duplicate;
    }
    if list.len() >= max {
        return Problem::TooManyEntries;
    }
    list.push(Value::String(value.to_owned()));
    Problem::NoError
}

pub async fn mark_as_junk(ctx: &Ctx, req: &Node) -> R<String> {
    let is_junk = req.attr_bool("IsJunk").ok_or_else(|| EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: the attribute IsJunk is missing."))?;
    let move_item = req.attr_bool("MoveItem").ok_or_else(|| EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: the attribute MoveItem is missing."))?;
    let ids = typed_children(Some(require(req.m("ItemIds"), "ItemIds")?));
    if ids.is_empty() {
        return Err(EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: the element ItemIds is empty."));
    }
    let mut o = Out::new();
    open(&mut o, "MarkAsJunk");
    for n in ids {
        let r: R<String> = async {
            let (ctx, it, _) = resolve_any(ctx, n, need::READ | need::DELETE).await?;
            if it.flags.contains(Flags::ASSOCIATED) {
                return Err(EwsError::msg("ErrorInvalidOperation", "This operation isn't supported on the associated items."));
            }
            let sender = it.from_addr.clone();
            let mut cfg = match ctx.store().get_config(ctx.aid(), KEY).await? {
                Some(Value::Object(m)) => m,
                _ => Map::new(),
            };
            let read = cfg.clone();
            let mut changed;
            let mut problem = Problem::NoError;
            // A junk mark takes the sender off the trusted lists, a "not junk" mark off the blocked list.
            if is_junk {
                remove(list_of(&mut cfg, TRUSTED_SENDERS), &sender);
                changed = remove(list_of(&mut cfg, TRUSTED_RECIPIENTS), &sender);
            } else {
                changed = remove(list_of(&mut cfg, BLOCKED_SENDERS), &sender);
            }
            let own = ctx.store().addresses(ctx.aid()).await.unwrap_or_default();
            let snap = ctx.snapshot().await?;
            let internal = snap.resolve(&sender).is_some();
            if !sender.is_empty() && !own.iter().any(|a| a.eq_ignore_ascii_case(&sender)) && !internal {
                problem = if is_junk {
                    try_add(list_of(&mut cfg, BLOCKED_SENDERS), &sender, MAX_BLOCKED)
                } else {
                    try_add(list_of(&mut cfg, TRUSTED_SENDERS), &sender, MAX_TRUSTED)
                };
            }
            // The `finally` of the original: no problem, a duplicate or an empty value count as success.
            if matches!(problem, Problem::NoError | Problem::Duplicate | Problem::Empty) {
                changed = true;
            }
            let mut moved = None;
            if changed {
                ctx.store().save_junk_config(ctx.aid(), KEY, read.clone(), cfg.clone(), &[]).await?;
                if move_item {
                    let dest = ctx.store().folder_by_role(ctx.aid(), if is_junk { FolderRole::JunkEmail } else { FolderRole::Inbox }).await?;
                    moved = Some(ctx.store().move_item(ctx.aid(), it.id, dest.id).await?);
                }
            }
            let mut x = Out::new();
            if let Some(m) = &moved {
                render::write_item_id(&ctx, &mut x, "m:MovedItemId", m);
            }
            Ok(x.finish())
        }
        .await;
        message(&mut o, "MarkAsJunkResponseMessage", r);
    }
    close(&mut o, "MarkAsJunk");
    Ok(o.finish())
}

/// `ReportMessage` (`Services.Core.ReportMessage` / `ReportMessageRequest.Validate`). `InternalReportMessage` hands the
/// message to the message safety library only when `MessageSafetyReporting` is enabled, which is a datacenter-mode
/// feature (`MessageSafetyLibrary.settings.ini` [MessageSafetyReporting]): on premises it does nothing and the answer
/// per item is the item id of the request (`MovedItemId`).
pub async fn report_message(_ctx: &Ctx, req: &Node) -> R<String> {
    let ids = typed_children(req.m("ItemIds"));
    if ids.is_empty() {
        // `ErrorInvalidIdEmptyException`.
        return Err(EwsError::new("ErrorInvalidIdEmpty"));
    }
    // `EnumValidator.IsValidEnum(ReportAction)`: Junk, NotJunk, Phish, Unsubscribe.
    if !matches!(req.attr("ReportAction"), Some("Junk" | "NotJunk" | "Phish" | "Unsubscribe")) {
        return Err(EwsError::msg("ErrorInvalidRequest", "The request is invalid."));
    }
    let mut o = Out::new();
    open(&mut o, "ReportMessage");
    for n in ids {
        let mut x = Out::new();
        let mut attrs = vec![("Id", n.attr("Id").unwrap_or_default())];
        if let Some(ck) = n.attr("ChangeKey") {
            attrs.push(("ChangeKey", ck));
        }
        x.empty("m:MovedItemId", &attrs);
        message(&mut o, "ReportMessageResponseMessage", Ok(x.finish()));
    }
    close(&mut o, "ReportMessage");
    Ok(o.finish())
}

/// `ArchiveItem` (`Services.Core.ArchiveItem.PreExecuteCommand`): a failure there is the single answer of the request.
/// exmail has no archive mailboxes, so after the checks the service makes before it looks for the archive
/// (`ValidateItems`, `ValidateDefaultFolderType`) the answer is `ErrorInvalidOperation` "Archive mailbox is not enabled
/// for this user." (`GetArchiveDestinationFolder`).
pub async fn archive_item(ctx: &Ctx, req: &Node) -> R<String> {
    let source = req.m("ArchiveSourceFolderId").and_then(|s| s.children.first()).ok_or_else(|| EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: the element ArchiveSourceFolderId is missing."))?;
    let ids = typed_children(Some(require(req.m("ItemIds"), "ItemIds")?));
    if ids.is_empty() {
        return Err(EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: the element ItemIds is empty."));
    }
    let r: R<String> = async {
        // `ValidateItems`: every item id must be an item id of one mailbox, the source folder in that mailbox.
        let different = || EwsError::msg("ErrorInvalidItemForOperationArchiveItem", "All the items should be from the primary mailbox. Cannot archive items belonging to different mailboxes.");
        let mut guid = None;
        for n in &ids {
            let d = crate::ids::decode_item(n.attr("Id").unwrap_or_default()).map_err(|_| different())?;
            if *guid.get_or_insert(d.guid) != d.guid {
                return Err(different());
            }
        }
        let (tctx, folder) = resolve_folder(ctx, source, need::VISIBLE).await?;
        if guid != Some(tctx.ids.guid) {
            return Err(different());
        }
        // `ValidateDefaultFolderType`: only the Inbox, Drafts, Sent Items, Deleted Items, the root and the folders
        // that are no default folder can be archived.
        let allowed = folder.special.is_none() && matches!(folder.role.0, None | Some(FolderRole::Root | FolderRole::MsgFolderRoot | FolderRole::Inbox | FolderRole::Drafts | FolderRole::SentItems | FolderRole::DeletedItems | FolderRole::ConversationHistory));
        if !allowed {
            return Err(EwsError::msg("ErrorInvalidOperation", "Items in the Calendar, Contacts, Tasks, Junk Email, or non-IPM tree folder can't be archived."));
        }
        Err(EwsError::msg("ErrorInvalidOperation", "Archive mailbox is not enabled for this user."))
    }
    .await;
    let mut o = Out::new();
    open(&mut o, "ArchiveItem");
    message(&mut o, "ArchiveItemResponseMessage", r);
    close(&mut o, "ArchiveItem");
    Ok(o.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adding_follows_the_collection_checks() {
        let mut l = vec![];
        assert_eq!(try_add(&mut l, "a@b.test", 2), Problem::NoError);
        assert_eq!(try_add(&mut l, "A@B.test", 2), Problem::Duplicate);
        assert_eq!(try_add(&mut l, "nonsense", 2), Problem::FormatError);
        assert_eq!(try_add(&mut l, "", 2), Problem::Empty);
        assert_eq!(try_add(&mut l, &format!("{}@b.test", "x".repeat(600)), 2), Problem::TooBig);
        assert_eq!(try_add(&mut l, "c@d.test", 2), Problem::NoError);
        assert_eq!(try_add(&mut l, "e@f.test", 2), Problem::TooManyEntries);
        assert!(remove(&mut l, "C@D.test"));
        assert_eq!(l.len(), 1);
    }
}
