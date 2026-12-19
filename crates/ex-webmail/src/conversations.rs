//! Conversation view: `GET /me/mailFolders/{id}/conversations` (the folder's list grouped by conversation, Outlook's
//! default view) and `GET /me/conversations/{id}/messages` (the messages of one conversation across folders, for the
//! reading pane's stacked cards). Graph has no conversation list; the shapes are ours.
//!
//! Grouping is the store's, as EWS `FindConversation` / `GetConversationItems` and OWA read it: the stored
//! conversation id of each item (`Store::folder_conversation_last`, `Store::items_by_conversations`; the subject's
//! hash for rows the backfill has not reached). The conversation's members outside the folder come from the mail
//! folders the client lists, except Deleted Items and Junk Email (Exchange's conversation scope,
//! `ex_ews::ops::conversation::scoped_folders`) unless that is the folder being read.

use crate::api::{self, Tree, error, ok_json, store_error};
use crate::messages::{self, hex, parse_index_addr};
use crate::view::View;
use axum::{http::StatusCode, response::Response};
use chrono::{DateTime, Utc};
use ex_http::AppState;
use ex_store::{Account, ConvView, Flags, FolderRole, Item};
use serde_json::json;
use std::collections::{HashMap, HashSet};

/// Conversations per page of a folder's list (default, ceiling).
const DEFAULT_TOP: usize = 50;
const MAX_TOP: usize = 200;
/// Messages per page of one conversation (default, ceiling).
const DEFAULT_MESSAGES: usize = 50;
const MAX_MESSAGES: usize = 100;
/// Ids of a conversation's messages in the folder that a list row carries (the row's actions act on them).
const MAX_ROW_IDS: usize = 500;
/// Senders named on a row.
const MAX_SENDERS: usize = 10;
/// Messages of a conversation read for its senders' names.
const MAX_SENDER_READS: usize = 30;
/// Most items of a folder read to group it when its conversations are not all stored yet.
const MAX_FALLBACK_ITEMS: usize = 50_000;

/// A mail item of a conversation listing: the classes `Store::folder_conversation_last` counts.
fn is_mail(it: &Item) -> bool {
    !it.flags.contains(Flags::ASSOCIATED) && is_mail_class(&it.item_class)
}

pub(crate) fn is_mail_class(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    c.is_empty() || c.starts_with("ipm.note") || c.starts_with("ipm.schedule.meeting") || c.starts_with("report.")
}

fn conv_of(it: &Item) -> [u8; 16] {
    it.conv_id.as_deref().and_then(|b| <[u8; 16]>::try_from(b).ok()).unwrap_or_else(|| ex_store::conversation::id(&it.subject))
}

fn newest_first(a: &&Item, b: &&Item) -> std::cmp::Ordering {
    b.received_at.cmp(&a.received_at).then(b.id.cmp(&a.id))
}

/// 32 hex digits.
fn parse_id(s: &str) -> Option<[u8; 16]> {
    if s.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// The folders whose messages belong to a conversation read from `context`: the listed mail folders but Deleted Items
/// and Junk Email, plus `context` itself (and Deleted Items when `with_deleted`).
fn scope(tree: &Tree, context: Option<i64>, with_deleted: bool) -> HashSet<i64> {
    tree.listed
        .iter()
        .filter(|f| Some(f.id) == context || (with_deleted && f.role.0 == Some(FolderRole::DeletedItems)) || !matches!(f.role.0, Some(FolderRole::DeletedItems | FolderRole::JunkEmail)))
        .map(|f| f.id)
        .collect()
}

fn listed_folder<'t>(tree: &'t Tree, id: &str) -> Option<&'t ex_store::Folder> {
    tree.find(id).filter(|f| tree.listed.iter().any(|l| l.id == f.id))
}

/// The folder's conversations with the latest delivery time of their messages in it, newest first (ties by id, as
/// EWS `FindConversation` orders them).
async fn folder_order(state: &AppState, account: &Account, folder: i64, class: Option<bool>, pinned_first: bool) -> Result<Vec<([u8; 16], DateTime<Utc>)>, Response> {
    let found = match class {
        Some(other) => state.store.folder_conversation_last_class(account.id, folder, other).await,
        None => state.store.folder_conversation_last(account.id, folder, ConvView::All).await,
    };
    let mut order = match found.map_err(store_error)? {
        Some(o) => o,
        None => {
            // Some rows have no stored conversation yet: group the folder itself (bounded).
            let items = state.store.items(account.id, folder).await.map_err(store_error)?;
            let mut last: HashMap<[u8; 16], DateTime<Utc>> = HashMap::new();
            for it in items.iter().filter(|i| is_mail(i) && class.is_none_or(|o| ex_store::focused::is_other(i) == o)).take(MAX_FALLBACK_ITEMS) {
                let e = last.entry(conv_of(it)).or_insert(it.received_at);
                if it.received_at > *e {
                    *e = it.received_at;
                }
            }
            last.into_iter().collect()
        }
    };
    order.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    if !pinned_first {
        return Ok(order);
    }
    // Pinned conversations (one of their messages in the folder is pinned) first, as in the message list.
    let pinned = state.store.pinned_item_ids(account.id, folder).await.map_err(store_error)?;
    if !pinned.is_empty() {
        let items = state.store.items_by_ids(account.id, &pinned).await.map_err(store_error)?;
        let convs: HashSet<[u8; 16]> = items.values().map(conv_of).collect();
        order.sort_by_key(|(c, _)| !convs.contains(c));
    }
    Ok(order)
}

/// `GET /me/mailFolders/{id}/conversations`: `$top` (default 50, at most 200) and `$skip`; each conversation with
/// the newest of its messages in the folder (`message`, the list's message shape), the counts of the folder and of
/// the whole conversation, its senders, flag, categories and the ids of its messages in the folder. `$filter` and
/// `$orderby` as in [`crate::view`], but for the columns conversations do not have: under a filter the folder's part of
/// a conversation is its matching messages; a list by size or importance has the conversations' `size` / `importance`.
pub async fn list(state: &AppState, account: &Account, folder: &str, query: &str) -> Response {
    let (top, skip) = tri!(api::paging_with(query, DEFAULT_TOP, MAX_TOP));
    let tree = tri!(api::tree(state, account).await);
    let Some(f) = listed_folder(&tree, folder) else {
        return error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The folder does not exist.");
    };
    // Focused / Other: the conversations that have a message of that class in the folder (`messages::list`).
    let view = tri!(View::parse(query));
    if !view.column.of_conversations() {
        return error(StatusCode::BAD_REQUEST, "BadRequest", "Conversations cannot be ordered by this $orderby.");
    }
    let class = view.other;
    let (page, mut lines, total) = if view.is_plain() {
        let order = tri!(folder_order(state, account, f.id, class, view.pinned_first(f)).await);
        (order.iter().skip(skip).take(top).map(|(c, _)| *c).collect::<Vec<[u8; 16]>>(), HashMap::new(), order.len())
    } else {
        let lines = tri!(crate::view::conversation_lines(state, account, f, &view).await);
        let total = lines.len();
        let shown: Vec<_> = lines.into_iter().skip(skip).take(top).collect();
        (shown.iter().map(|l| l.id).collect(), shown.into_iter().map(|l| (l.id, l)).collect::<HashMap<_, _>>(), total)
    };
    let members = match state.store.items_by_conversations(account.id, &page).await {
        Ok(m) => m,
        Err(e) => return store_error(e),
    };
    let in_scope = scope(&tree, Some(f.id), false);
    let ignored = tri!(state.store.ignored_conversations(account.id).await.map_err(store_error));
    let mut value = Vec::with_capacity(page.len());
    for conv in &page {
        // Under a filter: the messages that match it.
        let line = lines.remove(conv);
        let all: Vec<&Item> = members.get(conv).map(|v| v.iter().filter(|i| is_mail(i) && in_scope.contains(&i.folder_id)).collect()).unwrap_or_default();
        let mut here: Vec<&Item> = all.iter().copied().filter(|i| i.folder_id == f.id && class.is_none_or(|o| ex_store::focused::is_other(i) == o) && line.as_ref().is_none_or(|l| l.messages.contains(&i.id))).collect();
        // A message that left the folder since the order was read.
        if here.is_empty() {
            continue;
        }
        here.sort_by(newest_first);
        let mut everywhere = all.clone();
        everywhere.sort_by(newest_first);
        let mut row = tri!(messages::summary_of(state, here[0]).await);
        let mut senders: Vec<String> = Vec::new();
        // Names from the messages' headers (cached per blob), the index's address otherwise.
        for it in everywhere.iter().take(MAX_SENDER_READS) {
            let from = tri!(messages::list_fields_of(state, it).await).and_then(|lf| lf.from.clone());
            let Some(a) = from.or_else(|| parse_index_addr(&it.from_addr)) else { continue };
            let name = if a.name.is_empty() { a.address } else { a.name };
            if !senders.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
                senders.push(name);
            }
            if senders.len() >= MAX_SENDERS {
                break;
            }
        }
        let mut cats: Vec<&str> = Vec::new();
        for it in &here {
            for c in messages::categories(it) {
                if !cats.iter().any(|x| x.eq_ignore_ascii_case(c)) {
                    cats.push(c);
                }
            }
        }
        let has_attachments = row["hasAttachments"] == true;
        let mut any_attachments = has_attachments;
        if !any_attachments {
            for it in here.iter().skip(1).take(20) {
                if tri!(messages::list_fields_of(state, it).await).is_some_and(|lf| lf.has_attachments) {
                    any_attachments = true;
                    break;
                }
            }
        }
        // The row is the conversation: its flag and categories are those of all its messages in the folder.
        let status = if here.iter().any(|i| i.flags.contains(Flags::FLAGGED)) {
            "flagged"
        } else if here.iter().any(|i| i.flags.contains(Flags::FLAG_COMPLETE)) {
            "complete"
        } else {
            "notFlagged"
        };
        row["flag"] = json!({ "flagStatus": status });
        row["isPinned"] = json!(here.iter().any(|i| i.flags.contains(Flags::PINNED)));
        row["isIgnored"] = json!(ignored.contains(conv));
        row["categories"] = json!(cats);
        let mut out = json!({
            "id": hex(conv),
            "topic": ex_store::conversation::topic(&here[0].subject),
            "lastDeliveredDateTime": here[0].received_at.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            "hasAttachments": any_attachments,
            "uniqueSenders": senders,
            "messageCount": here.len(),
            "isPinned": row["isPinned"],
            "isIgnored": row["isIgnored"],
            "unreadCount": here.iter().filter(|i| !i.flags.contains(Flags::SEEN)).count(),
            "globalMessageCount": everywhere.len(),
            "globalUnreadCount": everywhere.iter().filter(|i| !i.flags.contains(Flags::SEEN)).count(),
            "messageIds": here.iter().take(MAX_ROW_IDS).map(|i| i.id.to_string()).collect::<Vec<_>>(),
            "message": row,
        });
        if let Some(n) = line.as_ref().and_then(|l| l.size) {
            out["size"] = json!(n);
        }
        if let Some(i) = line.as_ref().and_then(|l| l.importance) {
            out["importance"] = json!(i);
        }
        value.push(out);
    }
    let mut body = json!({ "value": value, "@odata.count": total });
    if skip + top < total {
        body["@odata.nextLink"] = json!(format!("/mail/api/v1/me/mailFolders/{}/conversations?$top={top}&$skip={}{}", f.id, skip + top, view.link()));
    }
    ok_json(body)
}

/// `GET /me/conversations/{id}/messages`: the conversation's messages in the listed mail folders, newest first, in
/// the list's message shape (with `internetMessageId` / `parentInternetMessageId`, the thread's nodes). `folderId`:
/// the folder the conversation is read from (its messages count even in Deleted Items or Junk Email). `$top` (default
/// 50, at most 100), `$skip`. 404 when none of its messages is reachable.
pub async fn messages(state: &AppState, account: &Account, id: &str, query: &str) -> Response {
    let Some(conv) = parse_id(id) else { return not_found() };
    let (top, skip) = tri!(api::paging_with(query, DEFAULT_MESSAGES, MAX_MESSAGES));
    let tree = tri!(api::tree(state, account).await);
    let context = query_param(query, "folderId").and_then(|f| listed_folder(&tree, &f).map(|f| f.id));
    // Settings > Mail > Message list > "Show deleted items" (OWA's HideDeletedItems off): the client asks for them.
    let in_scope = scope(&tree, context, query_param(query, "includeDeleted").as_deref() == Some("true"));
    let found = match state.store.items_by_conversation(account.id, &conv).await {
        Ok(f) => f,
        Err(e) => return store_error(e),
    };
    let mut items: Vec<&Item> = found.iter().filter(|i| is_mail(i) && in_scope.contains(&i.folder_id)).collect();
    if items.is_empty() {
        return not_found();
    }
    items.sort_by(newest_first);
    let mut value = Vec::new();
    let ignored = tri!(state.store.ignored_conversations(account.id).await.map_err(store_error)).contains(&conv);
    for it in items.iter().skip(skip).take(top) {
        let mut v = tri!(messages::summary_of(state, it).await);
        v["isIgnored"] = json!(ignored);
        value.push(v);
    }
    let mut body = json!({ "value": value, "@odata.count": items.len() });
    if skip + top < items.len() {
        let folder = context.map(|c| format!("&folderId={c}")).unwrap_or_default();
        body["@odata.nextLink"] = json!(format!("/mail/api/v1/me/conversations/{id}/messages?$top={top}&$skip={}{folder}", skip + top));
    }
    ok_json(body)
}

/// `POST /me/conversations/{id}/ignore` with `{"ignore": true|false}`: Outlook's Ignore / Stop ignoring. Ignoring moves the
/// messages of the conversation to Deleted Items and puts every new one there; stopping puts the ones in Deleted Items back in the
/// Inbox.
pub async fn ignore(state: &AppState, account: &Account, id: &str, body: axum::body::Body) -> Response {
    let Some(conv) = parse_id(id) else { return not_found() };
    let o = tri!(messages::json_body(body).await);
    let Some(enable) = o.get("ignore").and_then(|v| v.as_bool()) else {
        return error(StatusCode::BAD_REQUEST, "BadRequest", "ignore must be true or false.");
    };
    let found = match state.store.items_by_conversation(account.id, &conv).await {
        Ok(f) => f,
        Err(e) => return store_error(e),
    };
    let tree = tri!(api::tree(state, account).await);
    let reachable = found.iter().any(|i| is_mail(i) && tree.listed.iter().any(|l| l.id == i.folder_id));
    if !reachable && enable {
        return not_found();
    }
    let topic = found.iter().find(|i| is_mail(i)).map(|i| ex_store::conversation::topic(&i.subject)).unwrap_or_default();
    match state.store.set_conversation_always_delete(account.id, &conv, &topic, enable, true).await {
        Ok(moved) => ok_json(json!({ "id": id, "isIgnored": enable, "movedCount": moved })),
        Err(e) => store_error(e),
    }
}

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The conversation does not exist.")
}

fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').filter_map(|p| p.split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned()).filter(|v| !v.is_empty() && v.len() <= 64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_32_hex_digits() {
        let id = [0xAB; 16];
        assert_eq!(parse_id(&hex(&id)), Some(id));
        assert_eq!(parse_id("ab"), None);
        assert_eq!(parse_id(&"zz".repeat(16)), None);
        assert_eq!(parse_id(&"é".repeat(16)), None);
    }
}
