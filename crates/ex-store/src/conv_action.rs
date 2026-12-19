//! Conversation actions that stay on: "ignore" (always delete), always move and always categorize.
//!
//! Exchange keeps one folder-associated message of class `IPM.ConversationAction` per conversation in the Conversation Action
//! Settings folder (`ConversationActionItem`, `DefaultFolderType.ConversationActions`). Its `PidTagConversationIndex` is the
//! conversation's index header (`ConversationIndex.Create(conversationId)`), so the item is found by seeking that index. The
//! action is in `ConversationActionMoveFolderId` (`PidLid` 0x85C6 of `PSETID_Common`): empty is always delete, else the folder to
//! move to; the categories are the message's own `Categories`. `ConversationActionMaxDeliveryTime` (0x85C8) spares messages
//! delivered before it, `ConversationActionVersion` (0x85CB) holds the major version 4 and `ConversationActionLastMoveFolderId`
//! (`PS_CONVERSATIONS`) the folder the last processing moved the messages to (empty for the Deleted Items of an always delete).
//!
//! Two parts act on them: `ConversationActionItem.ProcessItems` (EWS `ApplyConversationAction`, here
//! [`Store::process_conversation_action`]) moves and categorizes the messages already there, and the delivery
//! (`ConversationsProcessingAgent.ProcessConversationActions`, in ex-smtp, through [`Store::conversation_delivery_action`])
//! does the same for a message that arrives in the conversation.
//!
//! The target folder is stored as its folder EntryID; an 8 byte row id written by
//! earlier versions is still read.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::error::Result;
use crate::mapi::{NamedPropKey, PropBlob};
use crate::model::{Flags, FolderRole, Item, NewItem};
use crate::store::Store;
use ex_rules::props::{PropValue, Style};

const PSETID_COMMON: Uuid = Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046);
/// `WellKnownNamedPropertyGuid.Conversations`.
const PS_CONVERSATIONS: Uuid = Uuid::from_u128(0x33EB_A41F_7AA8_422E_BE7B_79E1_A98E_54B3);
/// The class of the settings message.
pub const CLASS: &str = "IPM.ConversationAction";
/// `ConversationActionItem.MajorVersion`.
const MAJOR_VERSION: i32 = 4;
/// The special folder key of Conversation Action Settings.
const FOLDER: &str = "convactionsettings";

fn move_folder_key() -> NamedPropKey {
    NamedPropKey::Lid { guid: PSETID_COMMON, lid: 34246 }
}
fn max_delivery_key() -> NamedPropKey {
    NamedPropKey::Lid { guid: PSETID_COMMON, lid: 34248 }
}
fn version_key() -> NamedPropKey {
    NamedPropKey::Lid { guid: PSETID_COMMON, lid: 34251 }
}
fn last_move_key() -> NamedPropKey {
    NamedPropKey::Name { guid: PS_CONVERSATIONS, name: "ConversationActionLastMoveFolderId".into() }
}

/// What the settings message of a conversation says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConversationAction {
    pub item_id: i64,
    /// Always delete ("ignore"): `ConversationActionMoveFolderId` is present and empty.
    pub always_delete: bool,
    /// Always move to this folder row.
    pub move_folder: Option<i64>,
    /// Always categorize.
    pub categories: Vec<String>,
    /// Messages delivered up to this time are left alone.
    pub max_delivery: Option<DateTime<Utc>>,
    /// The folder the last processing moved to: `Some(None)` is the Deleted Items of an always delete.
    pub last_move: Option<Option<i64>>,
}

/// What a delivery does to a message that arrives in the conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeliveryAction {
    /// The folder to store it in instead of where the rules put it.
    pub folder: Option<i64>,
    /// Categories added to the message (`ConversationActionItem.GetCategoriesForItem`).
    pub categories: Vec<String>,
}

/// `ConversationIndex.Create(conversationId).UpdateHeader(0)`: the reserved byte, a zero time and the conversation id.
pub fn action_index(conv: &[u8; 16]) -> Vec<u8> {
    let mut v = vec![1u8, 0, 0, 0, 0, 0];
    v.extend_from_slice(conv);
    v
}

fn blob(id: u16, v: PropValue) -> PropBlob {
    let mut w = ex_rules::wire::Writer::new();
    v.write(&mut w, Style::Nspi);
    PropBlob { tag: (u32::from(id) << 16) | u32::from(v.ptype()), value: w.into_vec() }
}

fn value_of(overlay: &[PropBlob], id: Option<u16>) -> Option<PropValue> {
    let id = id?;
    let b = overlay.iter().find(|b| (b.tag >> 16) as u16 == id)?;
    PropValue::read(&mut ex_rules::wire::Reader::new(&b.value), (b.tag & 0xFFFF) as u16, Style::Nspi).ok()
}

const FILETIME_UNIX_EPOCH: i64 = 116_444_736_000_000_000;

/// The folder EntryID (MS-OXCDATA 2.2.4.1) of folder row `id`: Exchange stores `StoreObjectId.ProviderLevelItemId` of the
/// target folder in `ConversationActionMoveFolderId` (`ConversationActionItem.AlwaysMoveValue`).
fn folder_bytes(ident: &ex_rules::ids::MailboxIdentity, id: i64) -> Vec<u8> {
    ident.folder_entry_id(ex_rules::ids::fid_for_folder_row(id))
}

/// The folder row of a stored value: an EntryID (`StoreObjectId.FromProviderSpecificId`), or the 8 bytes of the row id that
/// earlier versions of exmail wrote.
fn folder_of(b: &[u8]) -> Option<i64> {
    match b.len() {
        8 => Some(i64::from_le_bytes(b.try_into().ok()?)),
        46 => {
            let globcnt = b[38..44].iter().fold(0u64, |a, x| (a << 8) | u64::from(*x));
            ex_rules::ids::folder_from_fid(ex_rules::ids::StoreId::new(ex_rules::ids::LOCAL_REPLID, globcnt))
        }
        _ => None,
    }
}

impl Store {
    async fn mailbox_identity(&self, account_id: i64) -> Result<ex_rules::ids::MailboxIdentity> {
        let a = self.account(account_id).await?;
        Ok(ex_rules::ids::MailboxIdentity::new(account_id, &a.primary_address, &a.display_name, ""))
    }
}

impl Store {
    async fn action_ids(&self, account_id: i64, create: bool) -> Result<[Option<u16>; 4]> {
        let ids = self.named_property_ids(account_id, &[move_folder_key(), max_delivery_key(), version_key(), last_move_key()], create).await?;
        Ok([ids[0], ids[1], ids[2], ids[3]])
    }

    /// The settings message of a conversation, if any (`ConversationActionItem.BindToItem`): the one whose version is 4 or newer.
    pub async fn conversation_action(&self, account_id: i64, conv: &[u8; 16]) -> Result<Option<ConversationAction>> {
        let Some(item) = self.action_item(account_id, conv).await? else { return Ok(None) };
        Ok(Some(self.read_action(account_id, &item).await?))
    }

    async fn action_item(&self, account_id: i64, conv: &[u8; 16]) -> Result<Option<Item>> {
        // One indexed lookup: delivery asks this for every message.
        let folder: Option<i64> = sqlx::query_scalar("SELECT id FROM folder WHERE account_id = ? AND special = ?").bind(account_id).bind(FOLDER).fetch_optional(self.pool()).await?;
        let Some(folder) = folder else { return Ok(None) };
        let rows: Vec<Item> = sqlx::query_as(concat!(
            "SELECT ",
            item_columns!(),
            " FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) <> 0 AND conv_index = ? ORDER BY modseq DESC"
        ))
        .bind(account_id)
        .bind(folder)
        .bind(action_index(conv))
        .fetch_all(self.pool())
        .await?;
        Ok(rows.into_iter().find(|i| i.item_class.eq_ignore_ascii_case(CLASS)))
    }

    async fn read_action(&self, account_id: i64, item: &Item) -> Result<ConversationAction> {
        let overlay = self.item_overlay(account_id, item.id).await?;
        let ids = self.action_ids(account_id, false).await?;
        let mut a = ConversationAction { item_id: item.id, categories: item.keywords.iter().filter(|k| !k.starts_with(['$', '\\'])).cloned().collect(), ..Default::default() };
        if let Some(PropValue::Binary(b)) = value_of(&overlay, ids[0]) {
            if b.is_empty() {
                a.always_delete = true;
            } else {
                a.move_folder = folder_of(&b);
            }
        }
        if let Some(PropValue::SysTime(t)) = value_of(&overlay, ids[1]) {
            let ticks = (t as i64).saturating_sub(FILETIME_UNIX_EPOCH);
            a.max_delivery = DateTime::from_timestamp(ticks.div_euclid(10_000_000), 0).filter(|t| t.timestamp() > 0);
        }
        if let Some(PropValue::Binary(b)) = value_of(&overlay, ids[3]) {
            a.last_move = Some(if b.is_empty() { None } else { folder_of(&b) });
        }
        Ok(a)
    }

    /// `GetAssociatedActionItem`: the settings message of the conversation, created when there is none.
    async fn action_item_or_create(&self, account_id: i64, conv: &[u8; 16], topic: &str) -> Result<Item> {
        if let Some(i) = self.action_item(account_id, conv).await? {
            return Ok(i);
        }
        let folder = self.special_folder(account_id, FOLDER).await?;
        let item = self
            .create_item_with_conv_index(
                account_id,
                folder.id,
                NewItem { item_class: CLASS.into(), subject: topic.to_owned(), props: serde_json::json!({}), flags: Flags::ASSOCIATED, keywords: vec![] },
                Some(action_index(conv)),
            )
            .await?;
        Ok(item)
    }

    async fn write_action(&self, account_id: i64, item: &Item, set: Vec<(u16, PropValue)>, delete: Vec<u16>, keywords: Option<Vec<String>>) -> Result<()> {
        let ids = self.action_ids(account_id, true).await?;
        let mut blobs: Vec<PropBlob> = set.into_iter().map(|(i, v)| blob(i, v)).collect();
        if let Some(v) = ids[2] {
            blobs.push(blob(v, PropValue::I32((MAJOR_VERSION << 20) | 0x1_0000)));
        }
        self.update_message(
            account_id,
            item.id,
            crate::mapi::MessageUpdate { overlay_set: blobs, overlay_delete: delete, keywords, ..Default::default() },
        )
        .await?;
        Ok(())
    }

    /// `ConversationActionManager.AlwaysDelete`: turns ignoring on or off. Turning it on with `process` moves the messages already
    /// there to Deleted Items; turning it off with `process` moves the ones the action had put in Deleted Items back to the Inbox
    /// (`ConversationActionItem.ProcessItems` with `isUndo`).
    pub async fn set_conversation_always_delete(&self, account_id: i64, conv: &[u8; 16], topic: &str, enable: bool, process: bool) -> Result<usize> {
        let item = self.action_item_or_create(account_id, conv, topic).await?;
        let before = self.read_action(account_id, &item).await?;
        let ids = self.action_ids(account_id, true).await?;
        let (mf, md) = (ids[0].expect("created"), ids[1].expect("created"));
        // `ConversationActionMaxDeliveryTime` = MinValue: no message is spared.
        let mut set = vec![(md, PropValue::SysTime(0))];
        let mut delete = vec![];
        if enable {
            set.push((mf, PropValue::Binary(vec![])));
        } else {
            delete.push(mf);
        }
        self.write_action(account_id, &item, set, delete, None).await?;
        let mut moved = 0;
        if enable && process {
            moved = self.process_conversation_action(account_id, conv).await?;
        } else if !enable && process && before.always_delete {
            moved = self.undo_conversation_move(account_id, conv, &item).await?;
        }
        Ok(moved)
    }

    /// `ConversationActionManager.AlwaysMove`; `None` removes the action.
    pub async fn set_conversation_always_move(&self, account_id: i64, conv: &[u8; 16], topic: &str, folder: Option<i64>, process: bool) -> Result<usize> {
        if let Some(f) = folder {
            self.folder(account_id, f).await?;
        }
        let item = self.action_item_or_create(account_id, conv, topic).await?;
        let ids = self.action_ids(account_id, true).await?;
        let mf = ids[0].expect("created");
        let ident = self.mailbox_identity(account_id).await?;
        match folder {
            Some(f) => self.write_action(account_id, &item, vec![(mf, PropValue::Binary(folder_bytes(&ident, f)))], vec![], None).await?,
            None => self.write_action(account_id, &item, vec![], vec![mf], None).await?,
        }
        if folder.is_some() && process { self.process_conversation_action(account_id, conv).await } else { Ok(0) }
    }

    /// `ConversationActionManager.AlwaysCategorize`; `None` or an empty list removes the action.
    pub async fn set_conversation_always_categorize(&self, account_id: i64, conv: &[u8; 16], topic: &str, categories: Option<Vec<String>>, process: bool) -> Result<usize> {
        let item = self.action_item_or_create(account_id, conv, topic).await?;
        let cats: Vec<String> = categories.unwrap_or_default();
        let on = !cats.is_empty();
        let hidden: Vec<String> = item.keywords.iter().filter(|k| k.starts_with(['$', '\\'])).cloned().collect();
        let mut kw = cats;
        kw.extend(hidden);
        self.write_action(account_id, &item, vec![], vec![], Some(kw)).await?;
        if on && process { self.process_conversation_action(account_id, conv).await } else { Ok(0) }
    }

    /// `ConversationActionItem.ProcessItems`: applies the action to the messages that are in the conversation now. Returns how many
    /// messages were changed.
    pub async fn process_conversation_action(&self, account_id: i64, conv: &[u8; 16]) -> Result<usize> {
        let Some(item) = self.action_item(account_id, conv).await? else { return Ok(0) };
        let a = self.read_action(account_id, &item).await?;
        let sent = self.folder_by_role(account_id, FolderRole::SentItems).await.ok().map(|f| f.id);
        let deleted = self.folder_by_role(account_id, FolderRole::DeletedItems).await.ok().map(|f| f.id);
        let target = if a.always_delete { deleted } else { a.move_folder };
        let messages: Vec<Item> = self
            .items_by_conversation(account_id, conv)
            .await?
            .into_iter()
            .filter(|i| i.blob.is_some())
            // `CanSkipProcessing`: delivered up to `ConversationActionMaxDeliveryTime`.
            .filter(|i| a.max_delivery.is_none_or(|t| i.received_at > t))
            .collect();
        let mut changed = 0;
        if let Some(target) = target
            && self.folder(account_id, target).await.is_ok()
        {
            for m in &messages {
                // `MoveItems`: not Sent Items and not the target; and only from where the last processing put them.
                let from_last = match &a.last_move {
                    None => true,
                    Some(None) => deleted != Some(target),
                    Some(Some(f)) => *f == m.folder_id,
                };
                if Some(m.folder_id) != sent && m.folder_id != target && from_last {
                    self.move_item(account_id, m.id, target).await?;
                    changed += 1;
                }
            }
            let ident = self.mailbox_identity(account_id).await?;
            let last = if a.always_delete { PropValue::Binary(vec![]) } else { PropValue::Binary(folder_bytes(&ident, target)) };
            let ids = self.action_ids(account_id, true).await?;
            self.write_action(account_id, &item, vec![(ids[3].expect("created"), last)], vec![], None).await?;
        }
        if !a.categories.is_empty() {
            for m in &messages {
                let mut kw = m.keywords.clone();
                let before = kw.len();
                for c in &a.categories {
                    if !kw.iter().any(|k| k.eq_ignore_ascii_case(c)) {
                        kw.push(c.clone());
                    }
                }
                if kw.len() != before {
                    self.set_flags(account_id, m.id, m.flags, Some(&kw)).await?;
                    changed += 1;
                }
            }
        }
        Ok(changed)
    }

    /// The undo of an always delete: the messages that are not in the Inbox or Sent Items go back to the Inbox.
    async fn undo_conversation_move(&self, account_id: i64, conv: &[u8; 16], item: &Item) -> Result<usize> {
        let inbox = self.folder_by_role(account_id, FolderRole::Inbox).await?;
        let sent = self.folder_by_role(account_id, FolderRole::SentItems).await.ok().map(|f| f.id);
        let mut n = 0;
        for m in self.items_by_conversation(account_id, conv).await?.into_iter().filter(|i| i.blob.is_some()) {
            if m.folder_id != inbox.id && Some(m.folder_id) != sent {
                self.move_item(account_id, m.id, inbox.id).await?;
                n += 1;
            }
        }
        let ids = self.action_ids(account_id, true).await?;
        self.write_action(account_id, item, vec![], vec![ids[3].expect("created")], None).await?;
        Ok(n)
    }

    /// The conversations the mailbox ignores (always delete is on): one query over the settings messages.
    pub async fn ignored_conversations(&self, account_id: i64) -> Result<std::collections::HashSet<[u8; 16]>> {
        let folder: Option<i64> = sqlx::query_scalar("SELECT id FROM folder WHERE account_id = ? AND special = ?").bind(account_id).bind(FOLDER).fetch_optional(self.pool()).await?;
        let (Some(folder), Some(mf)) = (folder, self.action_ids(account_id, false).await?[0]) else { return Ok(Default::default()) };
        let empty = blob(mf, PropValue::Binary(vec![]));
        let rows: Vec<Option<Vec<u8>>> = sqlx::query_scalar(
            "SELECT i.conv_index FROM item i JOIN item_prop p ON p.item_id = i.id \
             WHERE i.account_id = ? AND i.folder_id = ? AND (i.flags & 64) <> 0 AND p.tag = ? AND p.value = ?",
        )
        .bind(account_id)
        .bind(folder)
        .bind(i64::from(empty.tag))
        .bind(empty.value)
        .fetch_all(self.pool())
        .await?;
        Ok(rows.into_iter().flatten().filter(|i| i.len() == 22).filter_map(|i| <[u8; 16]>::try_from(&i[6..]).ok()).collect())
    }

    /// What delivery does for a message of this conversation: the target folder and the categories to add
    /// (`ConversationsProcessingAgent.ProcessConversationActions`). `None` when the conversation has no action.
    pub async fn conversation_delivery_action(&self, account_id: i64, conv: &[u8; 16]) -> Result<Option<DeliveryAction>> {
        let Some(a) = self.conversation_action(account_id, conv).await? else { return Ok(None) };
        let folder = if a.always_delete {
            self.folder_by_role(account_id, FolderRole::DeletedItems).await.ok().map(|f| f.id)
        } else {
            a.move_folder
        };
        let folder = match folder {
            Some(f) if self.folder(account_id, f).await.is_ok() => Some(f),
            _ => None,
        };
        if folder.is_none() && a.categories.is_empty() {
            return Ok(None);
        }
        Ok(Some(DeliveryAction { folder, categories: a.categories }))
    }
}
