//! FindConversation and GetConversationItems.
//!
//! Exchange (`Microsoft.Exchange.Services.Core.FindConversation`, `GetConversationItems`) answers from the store's
//! conversation view: every message has a conversation id, and the conversation of a folder row aggregates the
//! folder's messages (`MessageCount`, `UnreadCount`, `ItemIds`, ...) next to the same numbers for the whole mailbox
//! (`Global*`). exmail has no conversation view: [`ex_store::conversation`] names the conversation of a message by its
//! subject, and this module aggregates the folder's items and the mailbox's items per conversation on the fly.
//!
//! `GetConversationItems` returns the conversation as nodes, one per distinct Internet message id, linked by
//! `In-Reply-To`; the same message in two folders (a mail to oneself, a copy in Sent Items) is two items of one node.

use super::{close, error_message, open, require, typed_children};
use crate::{
    Ctx, access,
    error::{EwsError, R},
    ids,
    mime::{self, MimeDoc},
    render::{self, ItemKind, Shape, resolve_folder},
    xml::{NS_M, NS_T, Node, Out},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use chrono::{DateTime, Utc};
use ex_store::{Flags, FolderRole, Item};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

/// `FindCountLimit`.
const FIND_LIMIT: usize = 1000;
/// Items a conversation of `GetConversationItems` returns at most when the request names no limit.
const DEFAULT_MAX_ITEMS: usize = 20;
/// `ConversationItemSchema` text properties are cut here (the conversation preview is the start of the body).
const PREVIEW_CHARS: usize = 255;

/// Properties of the `Default` conversation shape (`ConversationSchema`, `AllProperties` minus the removed ones).
const DEFAULT: &[&str] = &[
    "conversationid", "conversationtopic", "uniquerecipients", "globaluniquerecipients", "uniqueunreadsenders",
    "globaluniqueunreadsenders", "uniquesenders", "globaluniquesenders", "lastdeliverytime", "globallastdeliverytime", "categories",
    "globalcategories", "flagstatus", "globalflagstatus", "hasattachments", "globalhasattachments", "hasirm", "globalhasirm",
    "messagecount", "globalmessagecount", "unreadcount", "globalunreadcount", "size", "globalsize", "itemclasses",
    "globalitemclasses", "importance", "globalimportance", "itemids", "globalitemids", "lastmodifiedtime", "instancekey", "preview",
    "iconindex", "globaliconindex", "draftitemids",
];

struct CShape {
    base: render::Base,
    add: HashSet<String>,
}

impl CShape {
    fn parse(n: Option<&Node>) -> R<Self> {
        let s = Shape::parse(n, true)?;
        // `conversation:Topic` of the named shapes is `conversation:ConversationTopic` in the EWS names.
        let add = s.add.iter().map(|u| u.strip_prefix("conversation:").unwrap_or(u).to_owned()).collect();
        Ok(Self { base: s.base, add })
    }

    fn has(&self, name: &str) -> bool {
        // `ConversationId` and the topic belong to every shape.
        let always = name == "conversationid";
        always
            || self.add.contains(name)
            || match self.base {
                render::Base::All => true,
                render::Base::Default => DEFAULT.contains(&name),
                render::Base::IdOnly => false,
            }
    }
}

/// The messages of one conversation in one scope (a folder, or the mailbox), newest first.
struct Scope<'a> {
    items: Vec<&'a Item>,
}

/// What the aggregation needs from the MIME of a message.
#[derive(Default)]
struct Digest {
    sender: String,
    recipients: Vec<String>,
    has_attachments: bool,
    importance: u8,
    preview: String,
}

fn display(p: &mime::Person) -> String {
    if p.name.is_empty() { p.email.clone() } else { p.name.clone() }
}

fn digest_of(item: &Item, doc: Option<&MimeDoc>) -> Digest {
    let Some(d) = doc else {
        return Digest { sender: item.from_addr.clone(), importance: 1, ..Default::default() };
    };
    let text = match (&d.text, &d.html) {
        (Some(t), _) if !(d.text_converted && d.html.is_some()) => t.clone(),
        (_, Some(h)) => crate::htmltext::html_to_text(h),
        _ => String::new(),
    };
    let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
    Digest {
        sender: d.from.as_ref().map(display).unwrap_or_else(|| item.from_addr.clone()),
        recipients: d.to.iter().map(display).collect(),
        has_attachments: d.has_visible_attachments(),
        importance: match d.importance.as_deref() {
            Some("High") => 2,
            Some("Low") => 0,
            _ => 1,
        },
        preview: text.chars().take(PREVIEW_CHARS).collect(),
    }
}

fn importance_name(i: u8) -> &'static str {
    match i {
        0 => "Low",
        2 => "High",
        _ => "Normal",
    }
}

fn newest_first(a: &&Item, b: &&Item) -> Ordering {
    b.received_at.cmp(&a.received_at).then(b.id.cmp(&a.id))
}

pub(super) fn is_message(it: &Item) -> bool {
    render::kind_of(&it.item_class) == ItemKind::Message
}

/// The messages of one conversation in the mail folders that belong to the mailbox's conversations (`Global*` members),
/// found by the stored conversation id.
pub(super) async fn conversation_members(ctx: &Ctx, ignore: &HashSet<i64>, conv: &[u8; 16]) -> R<Vec<Item>> {
    let folders: HashSet<i64> = scoped_folders(ctx, ignore).await?.into_iter().map(|f| f.id).collect();
    Ok(ctx.store().items_by_conversation(ctx.aid(), conv).await?.into_iter().filter(|i| folders.contains(&i.folder_id) && is_message(i)).collect())
}

/// [`conversation_members`] of several conversations.
async fn conversations_members(ctx: &Ctx, ignore: &HashSet<i64>, convs: &[[u8; 16]]) -> R<HashMap<[u8; 16], Vec<Item>>> {
    let folders: HashSet<i64> = scoped_folders(ctx, ignore).await?.into_iter().map(|f| f.id).collect();
    let mut found = ctx.store().items_by_conversations(ctx.aid(), convs).await?;
    for items in found.values_mut() {
        items.retain(|i| folders.contains(&i.folder_id) && is_message(i));
    }
    Ok(found)
}

/// The mail folders whose messages belong to the conversations of the mailbox: everything except Deleted Items, Junk
/// Email, the Recoverable Items tree and the internal folders outside the IPM subtree. The internal folders inside it (Sync
/// Issues and its Conflicts / Local Failures / Server Failures, where Outlook saves its synchronization logs) are IPM folders.
// The store adds a message to a conversation unless its folder is a non-IPM folder (`Conversations.MessageIsInNonIpmFolder`,
// `Folder.IsIpmFolder`: PidTagIPMFolder, inherited from the parent at `Folder.Create`), and `ConversationMembersQuery` reads
// the members mailbox-wide; so GetConversationItems opens a conversation listed in Sync Issues.
async fn scoped_folders(ctx: &Ctx, ignore: &HashSet<i64>) -> R<Vec<ex_store::Folder>> {
    let all = ctx.store().folders_all(ctx.aid()).await?;
    let ipm_root = all.iter().find(|f| f.role.0 == Some(FolderRole::MsgFolderRoot)).map(|f| f.id);
    let parent: HashMap<i64, Option<i64>> = all.iter().map(|f| (f.id, f.parent_id)).collect();
    let in_ipm_subtree = |f: &ex_store::Folder| {
        let mut at = f.parent_id;
        for _ in 0..64 {
            match at {
                Some(p) if Some(p) == ipm_root => return true,
                Some(p) => at = parent.get(&p).copied().flatten(),
                None => return false,
            }
        }
        false
    };
    let mut out = Vec::new();
    for f in all.iter().filter(|f| f.special.is_none() || (!f.is_search() && in_ipm_subtree(f))) {
        let skip = f.hidden
            || ignore.contains(&f.id)
            || matches!(f.role.0, Some(FolderRole::DeletedItems | FolderRole::JunkEmail | FolderRole::Calendar | FolderRole::Contacts | FolderRole::Tasks | FolderRole::Notes | FolderRole::Journal))
            || render::is_dumpster(f);
        if skip || access::require(ctx, f, access::need::READ).await.is_err() {
            continue;
        }
        out.push(f.clone());
    }
    Ok(out)
}

/// Parsed MIME per item id, loaded on first use.
struct Docs<'a> {
    ctx: &'a Ctx,
    cache: HashMap<i64, Option<MimeDoc>>,
}

impl<'a> Docs<'a> {
    fn new(ctx: &'a Ctx) -> Self {
        Self { ctx, cache: HashMap::new() }
    }

    async fn get(&mut self, item: &Item) -> Option<&MimeDoc> {
        if !self.cache.contains_key(&item.id) {
            let doc = match (&item.blob, self.ctx.store().item_content(item).await) {
                (Some(_), Ok(raw)) => {
                    let mut d = mime::parse_item(&raw, &item.item_class, false);
                    render::rtf_body_into(self.ctx, item, &mut d).await;
                    Some(d)
                }
                _ => None,
            };
            self.cache.insert(item.id, doc);
        }
        self.cache.get(&item.id).and_then(Option::as_ref)
    }
}

struct Conv<'a> {
    id: [u8; 16],
    topic: String,
    folder: Scope<'a>,
}

fn write_strings(o: &mut Out, name: &str, v: &[String]) {
    if v.is_empty() {
        return;
    }
    o.start(name, &[]);
    for s in v {
        o.el("t:String", s);
    }
    o.end(name);
}

fn write_item_ids(ctx: &Ctx, o: &mut Out, name: &str, items: &[&Item]) {
    if items.is_empty() {
        return;
    }
    o.start(name, &[]);
    for it in items {
        render::write_item_id(ctx, o, "t:ItemId", it);
    }
    o.end(name);
}

fn distinct(v: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    v.into_iter().filter(|s| !s.is_empty() && seen.insert(s.to_lowercase())).collect()
}

fn icon_of(items: &[&Item]) -> Option<&'static str> {
    if items.iter().any(|i| i.flags.contains(Flags::ANSWERED)) {
        Some("MailReplied")
    } else if items.iter().any(|i| i.flags.contains(Flags::FORWARDED)) {
        Some("MailForwarded")
    } else {
        None
    }
}

fn flag_of(items: &[&Item]) -> Option<&'static str> {
    // `ConversationFlagStatus` (NotFlagged, Flagged, Complete): the store aggregates the members' PidTagFlagStatus (2 flagged, 1 complete).
    if items.iter().any(|i| i.flags.contains(Flags::FLAGGED)) {
        Some("Flagged")
    } else {
        items.iter().any(|i| i.flags.contains(Flags::FLAG_COMPLETE)).then_some("Complete")
    }
}

/// The aggregate members of one scope. `global` selects the `Global*` element names.
struct Agg {
    senders: Vec<String>,
    unread_senders: Vec<String>,
    recipients: Vec<String>,
    last: Option<DateTime<Utc>>,
    /// The latest modification time of the items, read only when asked for (`aggregate`'s `modified`).
    modified: Option<DateTime<Utc>>,
    has_attachments: bool,
    count: usize,
    unread: usize,
    size: i64,
    classes: Vec<String>,
    importance: u8,
    categories: Vec<String>,
}

/// `modified`: also read the items' stored modification times (an extra query per item).
async fn aggregate(items: &[&Item], docs: &mut Docs<'_>, modified: bool) -> Agg {
    let mut a = Agg {
        senders: vec![],
        unread_senders: vec![],
        recipients: vec![],
        last: None,
        modified: None,
        has_attachments: false,
        count: items.len(),
        unread: 0,
        size: 0,
        classes: vec![],
        importance: 1,
        categories: vec![],
    };
    let (mut senders, mut unread_senders, mut recipients) = (vec![], vec![], vec![]);
    let times = if modified { docs.ctx.store().item_times_many(docs.ctx.aid(), &items.iter().map(|i| i.id).collect::<Vec<_>>()).await.unwrap_or_default() } else { Default::default() };
    // The conversation's Size sums the items' `ItemSchema.Size` (the stored message size).
    let sizes = docs.ctx.store().message_sizes(docs.ctx.aid(), &items.iter().map(|i| i.id).collect::<Vec<_>>()).await.unwrap_or_default();
    for it in items {
        let dg = digest_of(it, docs.get(it).await);
        let unread = !it.flags.contains(Flags::SEEN) && !it.flags.contains(Flags::DRAFT);
        if unread {
            a.unread += 1;
            unread_senders.push(dg.sender.clone());
        }
        senders.push(dg.sender);
        recipients.extend(dg.recipients);
        a.has_attachments |= dg.has_attachments;
        a.importance = a.importance.max(dg.importance);
        a.size += sizes.get(&it.id).copied().unwrap_or(it.size);
        a.last = a.last.max(Some(it.received_at));
        if modified {
            // StoreObjectSchema.LastModifiedTime of the items.
            let m = times.get(&it.id).map_or(it.received_at, |t| t.modified);
            a.modified = a.modified.max(Some(m));
        }
        a.classes.push(it.item_class.clone());
        a.categories.extend(render::visible_categories(it).into_iter().map(str::to_owned));
    }
    a.senders = distinct(senders);
    a.unread_senders = distinct(unread_senders);
    a.recipients = distinct(recipients);
    a.classes = distinct(a.classes);
    a.categories = distinct(a.categories);
    a
}

fn bool_text(b: bool) -> &'static str {
    if b { "true" } else { "false" }
}

fn text_of(ctx: &Ctx, v: &DateTime<Utc>) -> String {
    ctx.tz.xsd(*v)
}

/// One `t:Conversation` of the response.
async fn write_conversation(ctx: &Ctx, o: &mut Out, shape: &CShape, conv: &Conv<'_>, all: &[&Item], docs: &mut Docs<'_>) {
    let folder = &conv.folder.items;
    let f = aggregate(folder, docs, shape.has("lastmodifiedtime")).await;
    let g = aggregate(all, docs, false).await;
    o.start("t:Conversation", &[]);
    o.empty("t:ConversationId", &[("Id", &ids::encode_conversation(&ctx.ids, &conv.id))]);
    if shape.has("conversationtopic") {
        o.el("t:ConversationTopic", &conv.topic);
    }
    if shape.has("uniquerecipients") {
        write_strings(o, "t:UniqueRecipients", &f.recipients);
    }
    if shape.has("globaluniquerecipients") {
        write_strings(o, "t:GlobalUniqueRecipients", &g.recipients);
    }
    if shape.has("uniqueunreadsenders") {
        write_strings(o, "t:UniqueUnreadSenders", &f.unread_senders);
    }
    if shape.has("globaluniqueunreadsenders") {
        write_strings(o, "t:GlobalUniqueUnreadSenders", &g.unread_senders);
    }
    if shape.has("uniquesenders") {
        write_strings(o, "t:UniqueSenders", &f.senders);
    }
    if shape.has("globaluniquesenders") {
        write_strings(o, "t:GlobalUniqueSenders", &g.senders);
    }
    if shape.has("lastdeliverytime")
        && let Some(t) = &f.last
    {
        o.el("t:LastDeliveryTime", &text_of(ctx, t));
    }
    if shape.has("globallastdeliverytime")
        && let Some(t) = &g.last
    {
        o.el("t:GlobalLastDeliveryTime", &text_of(ctx, t));
    }
    if shape.has("categories") {
        write_strings(o, "t:Categories", &f.categories);
    }
    if shape.has("globalcategories") {
        write_strings(o, "t:GlobalCategories", &g.categories);
    }
    if shape.has("flagstatus")
        && let Some(s) = flag_of(folder)
    {
        o.el("t:FlagStatus", s);
    }
    if shape.has("globalflagstatus")
        && let Some(s) = flag_of(all)
    {
        o.el("t:GlobalFlagStatus", s);
    }
    if shape.has("hasattachments") {
        o.el("t:HasAttachments", bool_text(f.has_attachments));
    }
    if shape.has("globalhasattachments") {
        o.el("t:GlobalHasAttachments", bool_text(g.has_attachments));
    }
    if shape.has("messagecount") {
        o.el("t:MessageCount", &f.count.to_string());
    }
    if shape.has("globalmessagecount") {
        o.el("t:GlobalMessageCount", &g.count.to_string());
    }
    if shape.has("unreadcount") {
        o.el("t:UnreadCount", &f.unread.to_string());
    }
    if shape.has("globalunreadcount") {
        o.el("t:GlobalUnreadCount", &g.unread.to_string());
    }
    if shape.has("size") {
        o.el("t:Size", &f.size.clamp(0, i64::from(i32::MAX)).to_string());
    }
    if shape.has("globalsize") {
        o.el("t:GlobalSize", &g.size.clamp(0, i64::from(i32::MAX)).to_string());
    }
    if shape.has("itemclasses") && !f.classes.is_empty() {
        write_strings(o, "t:ItemClasses", &f.classes);
    }
    if shape.has("globalitemclasses") && !g.classes.is_empty() {
        write_strings(o, "t:GlobalItemClasses", &g.classes);
    }
    if shape.has("importance") {
        o.el("t:Importance", importance_name(f.importance));
    }
    if shape.has("globalimportance") {
        o.el("t:GlobalImportance", importance_name(g.importance));
    }
    if shape.has("itemids") {
        write_item_ids(ctx, o, "t:ItemIds", folder);
    }
    if shape.has("globalitemids") {
        write_item_ids(ctx, o, "t:GlobalItemIds", all);
    }
    if shape.has("lastmodifiedtime")
        && let Some(t) = &f.modified
    {
        o.el("t:LastModifiedTime", &text_of(ctx, t));
    }
    if shape.has("instancekey")
        && let Some(first) = folder.first()
    {
        o.el("t:InstanceKey", &B64.encode(render::instance_key(first)));
    }
    if shape.has("preview")
        && let Some(first) = folder.first()
    {
        o.el("t:Preview", &digest_of(first, docs.get(first).await).preview);
    }
    if shape.has("iconindex")
        && let Some(i) = icon_of(folder)
    {
        o.el("t:IconIndex", i);
    }
    if shape.has("globaliconindex")
        && let Some(i) = icon_of(all)
    {
        o.el("t:GlobalIconIndex", i);
    }
    if shape.has("draftitemids") {
        let drafts: Vec<&Item> = all.iter().copied().filter(|i| i.flags.contains(Flags::DRAFT)).collect();
        write_item_ids(ctx, o, "t:DraftItemIds", &drafts);
    }
    if shape.has("hasirm") {
        o.el("t:HasIrm", "false");
    }
    if shape.has("globalhasirm") {
        o.el("t:GlobalHasIrm", "false");
    }
    o.end("t:Conversation");
}

/// Sort key of a conversation for a `conversation:*` field.
fn conv_key(name: &str, c: &Conv<'_>, agg: &Agg) -> Key {
    match name {
        "lastmodifiedtime" => Key::Time(agg.modified),
        "lastdeliverytime" | "lastdeliveryorrenewtime" => Key::Time(agg.last),
        "conversationtopic" | "topic" => Key::Str(c.topic.to_lowercase()),
        "uniquesenders" => Key::Str(agg.senders.first().map(|s| s.to_lowercase()).unwrap_or_default()),
        "uniquerecipients" => Key::Str(agg.recipients.first().map(|s| s.to_lowercase()).unwrap_or_default()),
        "size" => Key::Num(agg.size),
        "messagecount" => Key::Num(agg.count as i64),
        "unreadcount" => Key::Num(agg.unread as i64),
        "hasattachments" => Key::Num(i64::from(agg.has_attachments)),
        "importance" => Key::Num(i64::from(agg.importance)),
        "flagstatus" => Key::Num(i64::from(flag_of(&c.folder.items).is_some())),
        _ => Key::Time(agg.last),
    }
}

#[derive(PartialEq, PartialOrd)]
enum Key {
    Time(Option<DateTime<Utc>>),
    Str(String),
    Num(i64),
}

/// Applies `ViewFilter` and `QueryString` to the folder's items. `None` view filters keep everything.
///
/// `candidates` (from the full-text index, see `Store::search_candidates`) are the only items the query can find; the query's own
/// matcher still decides over them, so the answer is the one of a scan of the whole folder.
async fn filter_items<'a>(
    ctx: &Ctx,
    items: &'a [Item],
    view: &str,
    query: Option<&super::query::QueryTerms>,
    candidates: Option<&HashSet<i64>>,
    docs: &mut Docs<'_>,
) -> Vec<&'a Item> {
    let me = ctx.acct.primary_address.to_lowercase();
    let mut out = Vec::new();
    for it in items.iter().filter(|i| is_message(i)) {
        if query.is_some() && candidates.is_some_and(|c| !c.contains(&it.id)) {
            continue;
        }
        let keep = match view {
            "Unread" => !it.flags.contains(Flags::SEEN),
            "Flagged" => it.flags.contains(Flags::FLAGGED),
            "HasAttachment" => docs.get(it).await.is_some_and(|d| d.has_visible_attachments()),
            "ToOrCcMe" => docs.get(it).await.is_some_and(|d| d.to.iter().chain(&d.cc).any(|p| p.email.eq_ignore_ascii_case(&me))),
            _ => true,
        };
        if !keep {
            continue;
        }
        if let Some(q) = query {
            let doc = docs.get(it).await;
            if !q.matches_item(it, doc) {
                continue;
            }
        }
        out.push(it);
    }
    out
}

fn single_message(name: &str, r: R<String>) -> String {
    let mut o = Out::new();
    let el = format!("m:{name}");
    match r {
        Ok(content) => {
            o.start(&el, &[("xmlns:m", NS_M), ("xmlns:t", NS_T), ("ResponseClass", "Success")]);
            o.el("m:ResponseCode", "NoError");
            o.raw(&content);
        }
        Err(e) => {
            o.start(&el, &[("xmlns:m", NS_M), ("xmlns:t", NS_T), ("ResponseClass", "Error")]);
            o.el("m:MessageText", &e.message);
            o.el("m:ResponseCode", e.code);
            o.el("m:DescriptiveLinkKey", "0");
        }
    }
    o.end(&el);
    o.finish()
}

/// `FindConversation`.
pub async fn find_conversation(ctx: &Ctx, req: &Node) -> R<String> {
    Ok(single_message("FindConversationResponse", find(ctx, req).await))
}

async fn find(ctx: &Ctx, req: &Node) -> R<String> {
    let parent = require(req.m("ParentFolderId"), "ParentFolderId")?;
    let target = parent.children.iter().find(|c| c.ns == NS_T).ok_or_else(|| EwsError::new("ErrorInvalidFolderId"))?;
    let shape = CShape::parse(req.m("ConversationShape"))?;
    let view = req.attr("ViewFilter").unwrap_or("All");
    let query = req.m("QueryString").and_then(|q| super::query::QueryTerms::parse(q.trimmed()));
    // A traversal or a mailbox scope is only valid together with a query string.
    if req.attr("Traversal").is_some() && query.is_none() {
        return Err(EwsError::msg("ErrorInvalidOperation", "You can use traversal with a query string or category filter only."));
    }
    if req.m("MailboxScope").is_some() && query.is_none() {
        return Err(EwsError::msg("ErrorInvalidOperation", "You can use mailbox scope with a query string only."));
    }
    let sorts: Vec<(String, bool)> = req
        .m("SortOrder")
        .map(|s| {
            s.all(NS_T, "FieldOrder")
                .filter_map(|f| {
                    let uri = f.children.iter().find(|c| c.name == "FieldURI")?.attr("FieldURI")?.to_ascii_lowercase();
                    Some((uri.rsplit(':').next().unwrap_or(&uri).to_owned(), f.attr("Order") == Some("Descending")))
                })
                .collect()
        })
        .unwrap_or_default();
    let indexed = req.m("IndexedPageItemView");

    let (fctx, folder) = resolve_folder(ctx, target, access::need::READ).await?;
    // Conversations are listed in the mailbox the folder is in.
    let offset = indexed.and_then(|v| v.attr("Offset")).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
    let count = indexed.and_then(|v| v.attr("MaxEntriesReturned")).and_then(|s| s.parse::<usize>().ok()).unwrap_or(FIND_LIMIT).min(FIND_LIMIT);
    // The default listing (newest conversation first, no text query) reads the page's conversations only.
    let fast = if query.is_none() { fast_page(&fctx, &folder, view, &sorts, offset, count).await? } else { None };
    // `candidates`: the messages of the folder whose text can match the query, from the full-text index (`None`: look at them all).
    let (items, fast_total, candidates) = match (fast, &query) {
        (Some((total, items)), _) => (items, Some(total), None),
        (None, Some(q)) if !render::is_todo_search(&folder) => {
            let (items, candidates) = super::query::items_for_query(&fctx, folder.id, q).await?;
            (items, None, candidates)
        }
        (None, _) => (fctx.store().items(fctx.aid(), folder.id).await?, None, None),
    };
    let mut docs = Docs::new(&fctx);
    let filtered = filter_items(&fctx, &items, view, query.as_ref(), candidates.as_ref(), &mut docs).await;

    // Group the folder's items by conversation.
    let mut order: Vec<[u8; 16]> = Vec::new();
    let mut groups: HashMap<[u8; 16], Vec<&Item>> = HashMap::new();
    for it in filtered {
        let id = ex_store::conversation::id(&it.subject);
        if !groups.contains_key(&id) {
            order.push(id);
        }
        groups.entry(id).or_default().push(it);
    }
    let mut convs: Vec<Conv<'_>> = Vec::new();
    for id in order {
        let mut items = groups.remove(&id).unwrap_or_default();
        items.sort_by(newest_first);
        let topic = items.first().map(|i| ex_store::conversation::topic(&i.subject)).unwrap_or_default();
        convs.push(Conv { id, topic, folder: Scope { items } });
    }

    // Sort: the sort keys are properties of the folder aggregate.
    let keys: Vec<(String, bool)> = if sorts.is_empty() { vec![("lastdeliverytime".into(), true)] } else { sorts };
    let mut keyed: Vec<(Vec<Key>, Conv<'_>)> = Vec::new();
    for c in convs {
        let agg = aggregate(&c.folder.items, &mut docs, keys.iter().any(|(k, _)| k == "lastmodifiedtime")).await;
        keyed.push((keys.iter().map(|(k, _)| conv_key(k, &c, &agg)).collect(), c));
    }
    keyed.sort_by(|a, b| {
        for (i, (_, desc)) in keys.iter().enumerate() {
            let ord = a.0[i].partial_cmp(&b.0[i]).unwrap_or(Ordering::Equal);
            let ord = if *desc { ord.reverse() } else { ord };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        a.1.id.cmp(&b.1.id)
    });
    let total = fast_total.unwrap_or(keyed.len());
    let start = offset.min(total);
    // `items` of a fast listing holds the page's conversations only: nothing is left to skip.
    let page: Vec<Conv<'_>> = keyed.into_iter().skip(if fast_total.is_some() { 0 } else { start }).take(count).map(|(_, c)| c).collect();
    let shown = page.len();

    // The mailbox-wide numbers only for the conversations on the page.
    let wants_global = shape.add.iter().any(|n| n.starts_with("global") || n == "draftitemids") || !matches!(shape.base, render::Base::IdOnly);
    let everything: HashMap<[u8; 16], Vec<Item>> =
        if wants_global { conversations_members(&fctx, &HashSet::new(), &page.iter().map(|c| c.id).collect::<Vec<_>>()).await? } else { HashMap::new() };
    let by_conv: HashMap<[u8; 16], Vec<&Item>> = everything.iter().map(|(k, v)| (*k, v.iter().collect())).collect();

    let mut o = Out::new();
    o.start("m:Conversations", &[]);
    for c in &page {
        let mut all = by_conv.get(&c.id).cloned().unwrap_or_default();
        // A conversation of the page whose folder items were found by a query still shows all of the folder's messages.
        for it in &c.folder.items {
            if !all.iter().any(|a| a.id == it.id) {
                all.push(it);
            }
        }
        all.sort_by(newest_first);
        write_conversation(&fctx, &mut o, &shape, c, &all, &mut docs).await;
    }
    o.end("m:Conversations");
    o.el("m:TotalConversationsInView", &total.to_string());
    o.el("m:IndexedOffset", &(start + shown).to_string());
    Ok(o.finish())
}

/// The folder's conversations newest first, without reading the folder: `(TotalConversationsInView, the messages of the
/// folder in the conversations of the page)`. `None` when the request is not the plain listing (other sort keys, view
/// filters that read the message, conversations not stored yet); the caller then reads the whole folder.
/// The order is `find`'s: the latest delivery time of the folder's messages of the conversation, ties by conversation id.
async fn fast_page(ctx: &Ctx, folder: &ex_store::Folder, view: &str, sorts: &[(String, bool)], offset: usize, count: usize) -> R<Option<(usize, Vec<Item>)>> {
    if !matches!(view, "All" | "Unread" | "Flagged") {
        return Ok(None);
    }
    let desc = match sorts {
        [] => true,
        [(k, d)] if k == "lastdeliverytime" || k == "lastdeliveryorrenewtime" => *d,
        _ => return Ok(None),
    };
    let keep = |flags: Flags| match view {
        "Unread" => !flags.contains(Flags::SEEN),
        "Flagged" => flags.contains(Flags::FLAGGED),
        _ => true,
    };
    let conv_view = match view {
        "Unread" => ex_store::ConvView::Unread,
        "Flagged" => ex_store::ConvView::Flagged,
        _ => ex_store::ConvView::All,
    };
    let Some(last) = ctx.store().folder_conversation_last(ctx.aid(), folder.id, conv_view).await? else { return Ok(None) };
    let mut order: Vec<([u8; 16], DateTime<Utc>)> = last.into_iter().collect();
    order.sort_by(|a, b| {
        let ord = a.1.cmp(&b.1);
        let ord = if desc { ord.reverse() } else { ord };
        ord.then(a.0.cmp(&b.0))
    });
    let total = order.len();
    let mut items = Vec::new();
    let wanted: Vec<[u8; 16]> = order.iter().skip(offset.min(total)).take(count).map(|(c, _)| *c).collect();
    for it in ctx.store().items_by_conversations(ctx.aid(), &wanted).await?.into_values().flatten() {
        if it.folder_id == folder.id && is_message(&it) && keep(it.flags) {
            items.push(it);
        }
    }
    Ok(Some((total, items)))
}

/// Sort order of the nodes (`ConversationNodeSortOrder`).
#[derive(Clone, Copy, PartialEq)]
enum NodeOrder {
    Ascending,
    Descending,
}

struct Node2<'a> {
    message_id: String,
    parent: Option<String>,
    items: Vec<&'a Item>,
}

fn internet_id(it: &Item) -> String {
    match &it.message_id {
        Some(m) => format!("<{}>", m.trim_matches(['<', '>'])),
        None => format!("<{}@exmail.invalid>", it.id),
    }
}

/// `GetConversationItems`.
pub async fn get_conversation_items(ctx: &Ctx, req: &Node) -> R<String> {
    let shape = Shape::parse(Some(require(req.m("ItemShape"), "ItemShape")?), false)?;
    let max_items = req.m("MaxItemsToReturn").and_then(|n| n.trimmed().parse::<usize>().ok()).unwrap_or(DEFAULT_MAX_ITEMS).max(1);
    let order = match req.m("SortOrder").map(|n| n.trimmed()) {
        Some("DateOrderAscending" | "TreeOrderAscending") => NodeOrder::Ascending,
        _ => NodeOrder::Descending,
    };
    let mut ignore = HashSet::new();
    if let Some(f) = req.m("FoldersToIgnore") {
        for n in typed_children(Some(f)) {
            if let Ok((_, folder)) = resolve_folder(ctx, n, access::need::VISIBLE).await {
                ignore.insert(folder.id);
            }
        }
    }
    let wanted = require(req.m("Conversations"), "Conversations")?;
    let mut o = Out::new();
    open(&mut o, "GetConversationItems");
    for c in wanted.all(NS_T, "Conversation") {
        let r = one_conversation(ctx, c, &shape, max_items, order, &ignore).await;
        match r {
            Ok(x) => {
                o.start("m:GetConversationItemsResponseMessage", &[("ResponseClass", "Success")]);
                o.el("m:ResponseCode", "NoError");
                o.raw(&x);
                o.end("m:GetConversationItemsResponseMessage");
            }
            Err(e) => error_message(&mut o, "GetConversationItemsResponseMessage", &e),
        }
    }
    close(&mut o, "GetConversationItems");
    Ok(o.finish())
}

async fn one_conversation(ctx: &Ctx, c: &Node, shape: &Shape, max_items: usize, order: NodeOrder, ignore: &HashSet<i64>) -> R<String> {
    let id_node = require(c.t("ConversationId"), "ConversationId")?;
    let (guid, conv) = ids::decode_conversation(id_node.attr("Id").unwrap_or_default())?;
    let tctx = access::mailbox_by_guid(ctx, &guid).await?;
    let everything = conversation_members(&tctx, ignore, &conv).await?;
    let mut members: Vec<&Item> = everything.iter().collect();
    if members.is_empty() {
        // A conversation that has no message in the mailbox does not exist.
        return Err(EwsError::new("ErrorItemNotFound"));
    }
    members.sort_by(newest_first);
    let mut docs = Docs::new(&tctx);
    // One node per Internet message id; the parent is what the message replies to.
    let mut nodes: Vec<Node2<'_>> = Vec::new();
    for it in &members {
        let mid = internet_id(it);
        let parent = docs.get(it).await.and_then(|d| d.in_reply_to.clone()).map(|p| format!("<{}>", p.trim().trim_matches(['<', '>'])));
        match nodes.iter_mut().find(|n| n.message_id == mid) {
            Some(n) => n.items.push(it),
            None => nodes.push(Node2 { message_id: mid, parent, items: vec![it] }),
        }
    }
    nodes.sort_by(|a, b| {
        let t = |n: &Node2<'_>| n.items.iter().map(|i| (i.received_at, i.id)).max();
        let ord = t(a).cmp(&t(b));
        if order == NodeOrder::Descending { ord.reverse() } else { ord }
    });
    // At most `max_items` items in all, whole nodes first.
    let mut budget = max_items;
    let mut x = Out::new();
    x.start("m:Conversation", &[]);
    x.empty("t:ConversationId", &[("Id", &ids::encode_conversation(&tctx.ids, &conv))]);
    x.el("t:SyncState", &sync_state(&members));
    x.start("t:ConversationNodes", &[]);
    for n in &nodes {
        if budget == 0 {
            break;
        }
        x.start("t:ConversationNode", &[]);
        x.el("t:InternetMessageId", &n.message_id);
        if let Some(p) = &n.parent {
            x.el("t:ParentInternetMessageId", p);
        }
        x.start("t:Items", &[]);
        for it in n.items.iter().take(budget) {
            render::write_item(&tctx, &mut x, it, shape).await?;
        }
        budget = budget.saturating_sub(n.items.len());
        x.end("t:Items");
        x.end("t:ConversationNode");
    }
    x.end("t:ConversationNodes");
    // The OWA client keeps the sync state only when it holds all of them
    // (`ConversationItemParts.ProcessResponseConversationOnSuccess`), and offers "load more" otherwise.
    x.el("t:TotalConversationNodesCount", &nodes.len().to_string());
    x.end("m:Conversation");
    Ok(x.finish())
}

/// The `SyncState` of a conversation: the ids and change numbers of its messages (opaque to the client).
fn sync_state(members: &[&Item]) -> String {
    let mut b = vec![1u8];
    for it in members {
        b.extend_from_slice(&(it.id as u64).to_be_bytes());
        b.extend_from_slice(&(it.modseq as u64).to_be_bytes());
    }
    B64.encode(b)
}
