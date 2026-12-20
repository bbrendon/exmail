//! `/me/mailFolders/{id}/messages` and `/me/messages/{id}`: the messages of the mailbox, shaped like Microsoft
//! Graph's `message` resource.
//!
//! Every call is scoped by the session's account, and a message is reachable only while it sits in a folder the
//! client lists (`api::is_listed`): calendar, contacts and task items, folder-associated items and Recoverable Items
//! are not messages of this API.
//!
//! Bodies: HTML goes through the same filter as OWA's (`ex_owa::htmlfilter::filter`: no scripts, handlers, active
//! content or styles that load anything) with external images blocked; images of the message itself (`cid:`) are
//! inlined as `data:` URIs first, so they show without another request. Plain text is sent as text and escaped by
//! the client.

use crate::api::{self, Tree, error, ok_json, store_error};
use crate::view::View;
use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use ex_http::AppState;
use chrono::{DateTime, Utc};
use ex_store::followup::FollowUp;
use ex_store::{Account, Flags, FolderRole, Item};
use mail_parser::{Message, MessageParser, MessagePart, PartKind};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// `$top` default and ceiling of a message list (a row reads at most the first [`LIST_PREFIX`] bytes of a message
/// whose fields are not cached).
pub(crate) const DEFAULT_TOP: usize = 50;
pub(crate) const MAX_TOP: usize = 200;
/// Largest PATCH or move body.
const MAX_BODY: usize = 16 << 10;
/// Characters of `bodyPreview` (Exchange's `PidTagPreview` is 255).
const PREVIEW_CHARS: usize = 255;
/// Most bytes of a message's own images inlined into its HTML body as `data:` URIs.
const MAX_INLINE_IMAGES: usize = 8 << 20;

// ---------------------------------------------------------------------------------------------- parsing

#[derive(Clone)]
pub(crate) struct Addr {
    pub(crate) name: String,
    pub(crate) address: String,
}

pub(crate) fn addr_json(a: &Addr) -> Value {
    json!({ "emailAddress": { "name": a.name, "address": a.address } })
}

pub(crate) fn people(list: Option<mail_parser::AddressList<'_>>) -> Vec<Addr> {
    list.map(|l| {
        l.mailboxes()
            .filter_map(|m| m.address().map(|a| Addr { name: m.name().unwrap_or_default().to_owned(), address: a.to_owned() }))
            .collect()
    })
    .unwrap_or_default()
}

/// `Name <addr>` or `addr`, as the item index keeps the first sender.
pub(crate) fn parse_index_addr(s: &str) -> Option<Addr> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    match (s.rfind('<'), s.rfind('>')) {
        (Some(l), Some(r)) if l < r => Some(Addr { name: s[..l].trim().trim_matches('"').to_owned(), address: s[l + 1..r].trim().to_owned() }),
        _ => Some(Addr { name: String::new(), address: s.to_owned() }),
    }
}

/// `PidTagImportance` by Graph's names: 0 low, 1 normal, 2 high.
pub(crate) fn importance_name(n: i64) -> &'static str {
    match n {
        0 => "low",
        2 => "high",
        _ => "normal",
    }
}

/// Graph's `importance` from `Importance` or, failing that, `X-Priority` (1-2 high, 4-5 low).
fn importance(msg: &Message<'_>) -> &'static str {
    let h = |n: &str| header_value(msg.raw(), n);
    if let Some(v) = h("Importance") {
        match v.trim().to_ascii_lowercase().as_str() {
            "high" => return "high",
            "low" => return "low",
            _ => {}
        }
    }
    if let Some(v) = h("X-Priority") {
        match v.trim().chars().next() {
            Some('1' | '2') => return "high",
            Some('4' | '5') => return "low",
            _ => {}
        }
    }
    "normal"
}

/// The first value of a top-level header (folded lines joined), from the raw header block.
pub(crate) fn header_value(raw: &[u8], name: &str) -> Option<String> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").or_else(|| raw.windows(2).position(|w| w == b"\n\n")).unwrap_or(raw.len());
    let head = String::from_utf8_lossy(&raw[..end]);
    let mut found: Option<String> = None;
    for line in head.split('\n') {
        let line = line.trim_end_matches('\r');
        if line.starts_with([' ', '\t']) {
            if let Some(v) = found.as_mut() {
                v.push(' ');
                v.push_str(line.trim());
            }
            continue;
        }
        if found.is_some() {
            break;
        }
        if let Some((n, v)) = line.split_once(':')
            && n.trim().eq_ignore_ascii_case(name)
        {
            found = Some(v.trim().to_owned());
        }
    }
    found
}

/// The text shown under the subject: the start of the body with runs of white space folded.
fn preview(msg: &Message<'_>) -> String {
    let text = msg.body_preview(PREVIEW_CHARS * 4).unwrap_or_default();
    let mut out = String::new();
    for w in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    out.chars().take(PREVIEW_CHARS).collect()
}

/// An attachment the client lists: a part of `attachments()` that is not an inline part of the body (a part with a
/// `Content-ID` marked inline or inside `multipart/related`). Exchange hides those the same way
/// (`ItemSchema.IsAttachmentHidden` is the attachment's `IsInline`).
fn is_listed_attachment(p: &MessagePart<'_>) -> bool {
    let related = p.parent().and_then(|m| m.content_type()).is_some_and(|c| c.subtype().is_some_and(|s| s.eq_ignore_ascii_case("related")));
    !(p.content_id().is_some() && (p.is_inline() || related))
}

pub(crate) fn listed_attachments<'m>(msg: &'m Message<'_>) -> Vec<MessagePart<'m>> {
    msg.root().attachments().filter(is_listed_attachment).collect()
}

/// An attachment of a message as the API names it.
pub(crate) struct AttPart<'m> {
    /// Its id: a digest of what the attachment is (name, type, `Content-ID`, content) and of how many equal ones come
    /// before it, as a decimal number below 2^53 (exact in JavaScript). Unlike part numbers, it stays the same when a
    /// draft is rebuilt around it.
    pub(crate) id: String,
    pub(crate) part: MessagePart<'m>,
    /// Listed (`GET .../attachments`); otherwise an image of the body (inline, with a `Content-ID`).
    pub(crate) listed: bool,
}

/// The content of an attachment: decoded, or the nested message as it stands.
pub(crate) fn attachment_data(p: &MessagePart<'_>) -> Vec<u8> {
    if let PartKind::Message(_) = p.kind() { p.raw_body().to_vec() } else { p.decoded().into_owned() }
}

/// Every attachment of a message with its id: the listed ones, then the images of the body, each part once.
pub(crate) fn attachment_parts<'m>(msg: &'m Message<'_>) -> Vec<AttPart<'m>> {
    use sha2::{Digest, Sha256};
    let root = msg.root();
    let images = root.parts().filter(|p| p.content_id().is_some() && p.is_inline() && matches!(p.kind(), PartKind::Binary | PartKind::InlineBinary));
    let mut seen: Vec<u32> = Vec::new();
    let mut keys: Vec<Vec<u8>> = Vec::new();
    let mut out = Vec::new();
    for p in root.attachments().chain(images) {
        if seen.contains(&p.id()) {
            continue;
        }
        seen.push(p.id());
        let mut h = Sha256::new();
        for f in [p.attachment_name().unwrap_or_default(), &content_type_of(&p), p.content_id().unwrap_or_default()] {
            h.update(f.as_bytes());
            h.update([0]);
        }
        h.update(attachment_data(&p));
        let key = h.finalize();
        let repeat = keys.iter().filter(|k| k[..] == key[..]).count();
        keys.push(key.to_vec());
        let mut h = Sha256::new();
        h.update(key);
        h.update((repeat as u64).to_be_bytes());
        let d = h.finalize();
        let id = (u64::from_be_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]) & ((1 << 53) - 1)).to_string();
        out.push(AttPart { id, listed: is_listed_attachment(&p), part: p });
    }
    out
}

pub(crate) fn content_type_of(p: &MessagePart<'_>) -> String {
    p.content_type()
        .map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream")))
        .unwrap_or_else(|| "application/octet-stream".into())
        .to_ascii_lowercase()
}

pub(crate) fn attachment_name(p: &MessagePart<'_>) -> String {
    match p.attachment_name() {
        Some(n) if !n.trim().is_empty() => n.trim().to_owned(),
        _ if matches!(p.kind(), PartKind::Message(_)) => "message.eml".into(),
        _ => "attachment".into(),
    }
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

// ---------------------------------------------------------------------------------------------- JSON

/// What the list shows of a message's MIME. Derived from the first [`LIST_PREFIX`] bytes of the message and cached
/// by the blob hash (content-addressed, so an entry never goes stale).
pub(crate) struct ListFields {
    pub(crate) from: Option<Addr>,
    pub(crate) to: Vec<Addr>,
    pub(crate) cc: Vec<Addr>,
    /// `X-Mentions` and `X-AtAllMention`.
    mentions: Option<String>,
    at_all: bool,
    preview: String,
    pub(crate) has_attachments: bool,
    importance: &'static str,
    /// The first listed attachments within the prefix (Outlook's attachment previews under a list row).
    previews: Vec<Preview>,
    /// `In-Reply-To`: the message this one answers (the parent node of a conversation thread).
    in_reply_to: Option<String>,
}

/// Characters of the recipients' names kept for sorting (`PidTagDisplayTo` is cut as well).
const MAX_DISPLAY_TO: usize = 255;

impl ListFields {
    /// `X-Mentions` names this address.
    pub(crate) fn mentions_address(&self, address: &str) -> bool {
        self.mentions.as_deref().is_some_and(|m| m.to_lowercase().contains(address))
    }

    /// What the list sorts and filters on (`view`), from the same values the row shows.
    pub(crate) fn facts(&self) -> ex_store::ListFacts {
        let name = |a: &Addr| if a.name.trim().is_empty() { a.address.clone() } else { a.name.trim().to_owned() };
        let lines = |l: Vec<String>| l.iter().map(|a| a.trim().to_lowercase()).filter(|a| !a.is_empty() && !a.contains('\n')).collect::<Vec<_>>().join("\n");
        ex_store::ListFacts {
            from_name: self.from.as_ref().map(name).unwrap_or_default(),
            to_names: self.to.iter().map(name).collect::<Vec<_>>().join("; ").chars().take(MAX_DISPLAY_TO).collect(),
            importance: match self.importance {
                "low" => 0,
                "high" => 2,
                _ => 1,
            },
            has_attachments: self.has_attachments,
            recipients: lines(self.to.iter().chain(&self.cc).map(|a| a.address.clone()).collect()),
            mentions: lines(self.mentions.iter().flat_map(|m| m.split(',')).map(str::to_owned).collect()),
            at_all: self.at_all,
        }
    }
}

/// An attachment chip of a list row: name and type, the size only when the whole message was read.
struct Preview {
    name: String,
    content_type: String,
    size: Option<usize>,
}

/// Attachment chips per list row (Outlook shows a few and "+n").
const MAX_PREVIEWS: usize = 5;
/// Longest attachment name of a chip, in characters.
const MAX_PREVIEW_NAME: usize = 120;

fn previews(msg: &Message<'_>, complete: bool) -> Vec<Preview> {
    listed_attachments(msg)
        .iter()
        .take(MAX_PREVIEWS)
        .map(|p| Preview {
            name: attachment_name(p).chars().take(MAX_PREVIEW_NAME).collect(),
            content_type: content_type_of(p),
            size: complete.then(|| p.decoded_len()),
        })
        .collect()
}

/// Bytes of a message read for its list row: the headers and the start of the body are all the row shows.
const LIST_PREFIX: usize = 64 << 10;
/// Most messages whose list fields are kept in memory (a few hundred bytes each).
const LIST_CACHE_CAP: usize = 20_000;

fn list_cache() -> &'static Mutex<HashMap<String, Arc<ListFields>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<ListFields>>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// `complete`: `msg` is the whole message, not a prefix of it. Of a prefix, an attachment that starts past the
/// prefix is not seen: a `multipart/mixed` message longer than the prefix is then taken to have one.
fn list_fields(msg: &Message<'_>, complete: bool) -> ListFields {
    let mixed = || {
        msg.root().content_type().is_some_and(|c| c.ctype().eq_ignore_ascii_case("multipart") && c.subtype().is_some_and(|s| s.eq_ignore_ascii_case("mixed")))
    };
    ListFields {
        from: people(msg.from()).into_iter().next(),
        to: people(msg.to()),
        cc: people(msg.cc()),
        mentions: header_value(msg.raw(), "X-Mentions"),
        at_all: header_value(msg.raw(), "X-AtAllMention").is_some_and(|v| v.eq_ignore_ascii_case("true")),
        preview: preview(msg),
        has_attachments: !listed_attachments(msg).is_empty() || (!complete && mixed()),
        importance: importance(msg),
        previews: previews(msg, complete),
        in_reply_to: header_value(msg.raw(), "In-Reply-To").and_then(|v| first_msg_id(&v)),
    }
}

/// The first `<id>` of a header value, with its brackets (as `internetMessageId`).
fn first_msg_id(v: &str) -> Option<String> {
    let start = v.find('<')?;
    let end = start + v[start..].find('>')?;
    let id = v[start + 1..end].trim();
    (!id.is_empty() && id.len() <= 998).then(|| format!("<{id}>"))
}

/// Categories of an item: its keywords without the protocol ones (`$Forwarded`, `\Seen`, ...), as EWS, EAS and MAPI
/// show them.
pub(crate) fn categories(item: &Item) -> Vec<&str> {
    item.keywords.iter().map(String::as_str).filter(|k| is_category(k)).collect()
}

/// A keyword that is a category, not a protocol one.
pub(crate) fn is_category(k: &str) -> bool {
    !k.starts_with('$') && !k.starts_with('\\')
}

/// The list fields read from the start of a message's content; `None`: the content is gone or is no message.
pub(crate) async fn read_list_fields(store: &ex_store::Store, hash: &str) -> ex_store::Result<Option<ListFields>> {
    let mut raw = match store.blobs().get_prefix(hash, LIST_PREFIX + 1).await {
        Ok(raw) => raw,
        Err(ex_store::Error::NotFound | ex_store::Error::Invalid(_)) => return Ok(None),
        Err(ex_store::Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let complete = raw.len() <= LIST_PREFIX;
    raw.truncate(LIST_PREFIX);
    Ok(MessageParser::default().parse(&raw[..]).map(|m| list_fields(&m, complete)))
}

/// The list fields of an item: from the cache, else from the start of its MIME. `None`: no MIME.
pub(crate) async fn list_fields_of(state: &AppState, item: &Item) -> Result<Option<Arc<ListFields>>, Response> {
    let Some(hash) = item.blob.as_deref() else { return Ok(None) };
    if let Some(f) = list_cache().lock().unwrap_or_else(|e| e.into_inner()).get(hash) {
        return Ok(Some(f.clone()));
    }
    let Some(fields) = read_list_fields(&state.store, hash).await.map_err(store_error)?.map(Arc::new) else { return Ok(None) };
    let mut cache = list_cache().lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= LIST_CACHE_CAP {
        cache.clear();
    }
    cache.insert(hash.to_owned(), fields.clone());
    Ok(Some(fields))
}

/// Graph's `followupFlag.flagStatus` of the follow-up state: `flagged`, `complete` or `notFlagged`.
pub(crate) fn flag_status(flags: Flags) -> &'static str {
    match flags.follow_up_status() {
        ex_store::followup::FLAGGED => "flagged",
        ex_store::followup::COMPLETE => "complete",
        _ => "notFlagged",
    }
}

/// The list fields of a message (Graph names): the index columns of the item and its [`ListFields`].
fn summary_json(item: &Item, f: Option<&ListFields>) -> Value {
    let from = f.and_then(|f| f.from.clone()).or_else(|| parse_index_addr(&item.from_addr));
    let to: Vec<Value> = f.map(|f| f.to.iter().map(addr_json).collect()).unwrap_or_default();
    let conv = item.conv_id.clone().unwrap_or_else(|| ex_store::conversation::id(&item.subject).to_vec());
    json!({
        "id": item.id.to_string(),
        "parentFolderId": item.folder_id.to_string(),
        "conversationId": hex(&conv),
        "subject": item.subject,
        "itemClass": item.item_class,
        "bodyPreview": f.map(|f| f.preview.as_str()).unwrap_or_default(),
        "from": from.as_ref().map(addr_json),
        "toRecipients": to,
        "receivedDateTime": item.received_at.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "sentDateTime": item.sent_at.map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string()),
        "isRead": item.flags.contains(Flags::SEEN),
        "isDraft": item.flags.contains(Flags::DRAFT),
        "flag": { "flagStatus": flag_status(item.flags) },
        "isPinned": item.flags.contains(Flags::PINNED),
        "hasAttachments": f.is_some_and(|f| f.has_attachments),
        "importance": f.map_or("normal", |f| f.importance),
        "attachmentPreviews": f.map(|f| f.previews.iter().map(|p| json!({ "name": p.name, "contentType": p.content_type, "size": p.size })).collect::<Vec<_>>()).unwrap_or_default(),
        "categories": categories(item),
        "inferenceClassification": crate::focused::class_name(ex_store::focused::is_other(item)),
        "internetMessageId": item.message_id.as_deref().map(|m| format!("<{}>", m.trim_matches(['<', '>']))),
        "parentInternetMessageId": f.and_then(|f| f.in_reply_to.clone()),
    })
}

/// `data:<type>;base64,<data>`, as [`inline_cid_images`] writes an image of the message into its HTML.
pub(crate) fn data_uri(ct: &str, data: &[u8]) -> String {
    use base64::Engine as _;
    format!("data:{ct};base64,{}", base64::engine::general_purpose::STANDARD.encode(data))
}

/// Replaces `cid:` references of the message's own images by `data:` URIs (bounded by [`MAX_INLINE_IMAGES`]).
fn inline_cid_images(html: &str, msg: &Message<'_>) -> String {
    let mut out = html.to_owned();
    let mut budget = MAX_INLINE_IMAGES;
    for p in msg.root().parts() {
        let Some(cid) = p.content_id().map(|c| c.trim().trim_matches(['<', '>'])) else { continue };
        let ct = content_type_of(&p);
        // SVG can carry script; the filter drops `data:image/svg` anyway.
        if cid.is_empty() || !ct.starts_with("image/") || ct.contains("svg") || !ct.bytes().all(|b| b.is_ascii_alphanumeric() || b"/.+-".contains(&b)) {
            continue;
        }
        let needle = format!("cid:{cid}");
        if !out.contains(&needle) {
            continue;
        }
        let data = p.decoded();
        if data.len() > budget {
            continue;
        }
        budget -= data.len();
        let uri = data_uri(&ct, &data);
        out = out.replace(&needle, &uri);
    }
    out
}

/// The full message: the list fields, the other recipients, the body and the attachment list.
pub(crate) fn full_json(item: &Item, msg: Option<&Message<'_>>, block_external: bool) -> Value {
    let fields = msg.map(|m| list_fields(m, true));
    let mut v = summary_json(item, fields.as_ref());
    let (body, blocked) = match msg {
        Some(m) if m.root().html_body().any(|p| matches!(p.kind(), PartKind::Html)) => {
            let html = m.body_html(0).unwrap_or_default();
            // A draft is the user's own text (and the original they answer): its images are not blocked, so the
            // editor shows what will be sent.
            let block = block_external && !item.flags.contains(Flags::DRAFT);
            let (clean, outcome) = ex_owa::htmlfilter::filter(&inline_cid_images(&html, m), block);
            (json!({ "contentType": "html", "content": clean }), outcome.blocked_images)
        }
        Some(m) => (json!({ "contentType": "text", "content": m.body_text(0).unwrap_or_default() }), false),
        None => (json!({ "contentType": "text", "content": "" }), false),
    };
    v["body"] = body;
    v["hasBlockedImages"] = json!(blocked);
    let list = |f: fn(&Message<'_>) -> Vec<Addr>| -> Vec<Value> { msg.map(|m| f(m).iter().map(addr_json).collect()).unwrap_or_default() };
    v["ccRecipients"] = json!(list(|m| people(m.cc())));
    v["bccRecipients"] = json!(list(|m| people(m.bcc())));
    v["replyTo"] = json!(list(|m| people(m.reply_to())));
    v["attachments"] = json!(msg.map(attachments_json).unwrap_or_default());
    if let Some(m) = msg {
        crate::compose::send_option_fields(&mut v, m);
    }
    crate::receipts::pending_field(&mut v, item);
    v
}

fn attachments_json(msg: &Message<'_>) -> Vec<Value> {
    attachment_parts(msg)
        .iter()
        .filter(|a| a.listed)
        .map(|a| {
            let p = &a.part;
            json!({
                "id": a.id,
                "name": attachment_name(p),
                "contentType": content_type_of(p),
                "size": p.decoded_len(),
                "isInline": false,
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------- lookup

pub(crate) fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The specified object was not found in the store.")
}

/// A message of the account in a listed folder, or the 404 answer.
pub(crate) async fn find(state: &AppState, account: &Account, tree: &Tree, id: &str) -> Result<Item, Response> {
    let Ok(id) = id.parse::<i64>() else { return Err(not_found()) };
    let item = match state.store.item(account.id, id).await {
        Ok(i) => i,
        Err(ex_store::Error::NotFound) => return Err(not_found()),
        Err(e) => return Err(store_error(e)),
    };
    if item.flags.contains(Flags::ASSOCIATED) || !tree.listed.iter().any(|f| f.id == item.folder_id) {
        return Err(not_found());
    }
    Ok(item)
}

/// The raw MIME of an item, or none (an item without MIME, or a blob that is gone).
pub(crate) async fn mime_of(state: &AppState, item: &Item) -> Result<Option<Vec<u8>>, Response> {
    if item.blob.is_none() {
        return Ok(None);
    }
    match state.store.item_content(item).await {
        Ok(raw) => Ok(Some(raw)),
        Err(ex_store::Error::NotFound | ex_store::Error::Invalid(_)) => Ok(None),
        Err(e) => Err(store_error(e)),
    }
}


pub(crate) async fn summary_of(state: &AppState, item: &Item) -> Result<Value, Response> {
    let fields = list_fields_of(state, item).await?;
    Ok(summary_json(item, fields.as_deref()))
}

// ---------------------------------------------------------------------------------------------- handlers

/// `GET /me/mailFolders/{id}/messages`: newest first, `$top` (default 50, at most 200) and `$skip`; `$filter` and
/// `$orderby` as in [`crate::view`] (a list by size has the messages' `size`).
///
/// With `$search` the folder's search results instead (`search::search`).
pub async fn list(state: &AppState, account: &Account, folder: &str, query: &str, headers: &axum::http::HeaderMap) -> Response {
    if crate::search::search_param(query).is_some() {
        return crate::search::search(state, account, Some(folder), query, headers).await;
    }
    if let Some(r) = crate::searchfolders::messages(state, account, folder, query).await {
        return r;
    }
    let (top, skip) = tri!(api::paging_with(query, DEFAULT_TOP, MAX_TOP));
    let tree = tri!(api::tree(state, account).await);
    let Some(f) = tree.find(folder).filter(|f| tree.listed.iter().any(|l| l.id == f.id)) else {
        return error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The folder does not exist.");
    };
    // The Focused / Other views of OWA filter on `InferenceClassification`.
    let view = tri!(View::parse(query));
    let mut sizes: HashMap<i64, i64> = HashMap::new();
    // One more than the page, to know whether a next page exists.
    let (items, more) = if view.is_plain() && (view.pinned_first(f) || view.other.is_none()) {
        let (from, n) = (skip as i64, top as i64 + 1);
        let page = if view.pinned_first(f) {
            // Pinned messages first, then newest first; Focused / Other filter as well.
            state.store.items_page_pinned_first_class(account.id, f.id, view.other, from, n).await
        } else {
            state.store.items_page_by_received(account.id, f.id, true, true, from, n).await
        };
        let items = tri!(page.map_err(store_error));
        let more = items.len() > top;
        (items, more)
    } else {
        let lines = tri!(crate::view::message_lines(state, account, f, &view).await);
        let page: Vec<_> = lines.iter().skip(skip).take(top).collect();
        sizes.extend(page.iter().filter_map(|l| Some((l.id, l.size?))));
        let ids: Vec<i64> = page.iter().map(|l| l.id).collect();
        let mut found = tri!(state.store.items_by_ids(account.id, &ids).await.map_err(store_error));
        // A message that left the folder since the order was read is left out.
        (ids.iter().filter_map(|id| found.remove(id)).filter(|i| i.folder_id == f.id).collect(), lines.len() > skip + top)
    };
    let mut value = Vec::with_capacity(top);
    // In Deleted Items an ignored conversation's messages are marked, for "Stop ignoring".
    let ignored = if f.role.0 == Some(FolderRole::DeletedItems) { tri!(state.store.ignored_conversations(account.id).await.map_err(store_error)) } else { Default::default() };
    for item in items.iter().take(top) {
        let mut v = tri!(summary_of(state, item).await);
        if !ignored.is_empty() {
            let conv = item.conv_id.as_deref().and_then(|b| <[u8; 16]>::try_from(b).ok()).unwrap_or_else(|| ex_store::conversation::id(&item.subject));
            v["isIgnored"] = json!(ignored.contains(&conv));
        }
        if let Some(n) = sizes.get(&item.id) {
            v["size"] = json!(n);
        }
        value.push(v);
    }
    let mut body = json!({ "value": value });
    if more {
        body["@odata.nextLink"] = json!(format!("/mail/api/v1/me/mailFolders/{}/messages?$top={top}&$skip={}{}", f.id, skip + top, view.link()));
    }
    ok_json(body)
}

/// `GET /me/messages/{id}`.
pub async fn get(state: &AppState, account: &Account, id: &str) -> Response {
    let tree = tri!(api::tree(state, account).await);
    let item = tri!(find(state, account, &tree, id).await);
    let raw = tri!(mime_of(state, &item).await);
    let msg = raw.as_deref().and_then(|r| MessageParser::default().parse(r));
    ok_json(full_json(&item, msg.as_ref(), crate::settings::block_external_content(state, account).await))
}

pub(crate) async fn json_body(body: Body) -> Result<serde_json::Map<String, Value>, Response> {
    let Ok(bytes) = axum::body::to_bytes(body, MAX_BODY).await else {
        return Err(error(StatusCode::PAYLOAD_TOO_LARGE, "RequestTooLarge", "Request body too large."));
    };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(o)) => Ok(o),
        _ => Err(error(StatusCode::BAD_REQUEST, "BadRequest", "Send a JSON object.")),
    }
}

/// Most categories of one message, and the longest category name (`Category` names are 1 to 255 characters).
const MAX_CATEGORIES: usize = 100;
const MAX_CATEGORY_NAME: usize = 255;

/// The fields of a PATCH body every message takes (not only drafts): `isRead`, `flag`, `isPinned` and `categories`.
#[derive(Default)]
pub(crate) struct FlagFields {
    read: Option<bool>,
    flag: Option<FollowUp>,
    pinned: Option<bool>,
    categories: Option<Vec<String>>,
    /// `reminderDateTime` (`Some(None)` removes it): PidLidReminderSet/Time of the message.
    reminder: Option<Option<DateTime<Utc>>>,
}

/// A Graph `dateTimeTimeZone` (`{"dateTime": "2026-12-10T08:00:00.0000000", "timeZone": "UTC"}`) as UTC; the zone is UTC or absent.
fn graph_time(v: Option<&Value>) -> Result<Option<DateTime<Utc>>, Response> {
    let bad = || error(StatusCode::BAD_REQUEST, "BadRequest", "flag dates must be dateTimeTimeZone values in UTC.");
    let Some(v) = v.filter(|v| !v.is_null()) else { return Ok(None) };
    let text = v.get("dateTime").and_then(Value::as_str).ok_or_else(bad)?;
    if v.get("timeZone").and_then(Value::as_str).is_some_and(|z| !z.eq_ignore_ascii_case("UTC")) {
        return Err(bad());
    }
    let t = text.trim().trim_end_matches('Z');
    chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M:%S%.f").map(|n| Some(n.and_utc())).map_err(|_| bad())
}

/// [`FlagFields`] of a PATCH body; each `None` when not given.
pub(crate) fn flag_fields(o: &serde_json::Map<String, Value>) -> Result<FlagFields, Response> {
    let read = match o.get("isRead") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(error(StatusCode::BAD_REQUEST, "BadRequest", "isRead must be true or false.")),
    };
    let pinned = match o.get("isPinned") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(error(StatusCode::BAD_REQUEST, "BadRequest", "isPinned must be true or false.")),
    };
    let flag = match o.get("flag") {
        None => None,
        // Graph `followupFlag`: `flagged` (with `startDateTime` and `dueDateTime`), `complete` (with `completedDateTime`), `notFlagged`.
        Some(f) => Some(match f.get("flagStatus").and_then(Value::as_str) {
            Some("flagged") => FollowUp::Flagged { start: graph_time(f.get("startDateTime"))?, due: graph_time(f.get("dueDateTime"))? },
            Some("complete") => FollowUp::Complete { time: graph_time(f.get("completedDateTime"))? },
            Some("notFlagged") => FollowUp::Clear,
            _ => return Err(error(StatusCode::BAD_REQUEST, "BadRequest", "flag.flagStatus must be flagged, complete or notFlagged.")),
        }),
    };
    let categories = match o.get("categories") {
        None => None,
        Some(Value::Array(a)) => {
            let mut out: Vec<String> = Vec::new();
            for c in a {
                let Some(c) = c.as_str().map(str::trim).filter(|c| !c.is_empty() && c.chars().count() <= MAX_CATEGORY_NAME && !c.starts_with(['$', '\\']) && !c.contains(',') && !c.chars().any(char::is_control)) else {
                    return Err(error(StatusCode::BAD_REQUEST, "BadRequest", "categories must be a list of category names."));
                };
                if !out.iter().any(|x| x.eq_ignore_ascii_case(c)) {
                    out.push(c.to_owned());
                }
            }
            if out.len() > MAX_CATEGORIES {
                return Err(error(StatusCode::BAD_REQUEST, "BadRequest", "Too many categories."));
            }
            Some(out)
        }
        Some(_) => return Err(error(StatusCode::BAD_REQUEST, "BadRequest", "categories must be a list of category names.")),
    };
    let reminder = match o.get("reminderDateTime") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => Some(graph_time(Some(v))?),
    };
    Ok(FlagFields { read, flag, pinned, categories, reminder })
}

/// Sets the read flag, the follow-up flag (flagged, complete or cleared, with the properties Exchange keeps for each), the pin
/// (`PidTagRenewTime`) and the categories every other client of the mailbox sees (categories are the item's keywords, the protocol
/// keywords kept, as ActiveSync's `apply_change` does); an unchanged item is not written.
pub(crate) async fn apply_flags(state: &AppState, account: &Account, item: Item, f: FlagFields) -> Result<Item, Response> {
    let mut flags = item.flags;
    if let Some(r) = f.read {
        flags = if r { flags.with(Flags::SEEN) } else { flags.without(Flags::SEEN) };
    }
    if let Some(fl) = &f.flag {
        flags = flags.with_follow_up(match fl {
            FollowUp::Flagged { .. } => ex_store::followup::FLAGGED,
            FollowUp::Complete { .. } => ex_store::followup::COMPLETE,
            FollowUp::Clear => ex_store::followup::NOT_FLAGGED,
        });
    }
    // A read mark of a message that asks for a receipt: what happens to the receipt depends on the user's option.
    let flags = crate::receipts::on_read(state, account, &item, flags).await;
    let keywords = f.categories.map(|cats| {
        let mut k: Vec<String> = item.keywords.iter().filter(|k| k.starts_with('$') || k.starts_with('\\')).cloned().collect();
        k.extend(cats);
        k
    });
    let same_keywords = keywords.as_ref().is_none_or(|k| *k == item.keywords);
    let mut item = item;
    if flags != item.flags || !same_keywords {
        item = state.store.set_flags(account.id, item.id, flags, if same_keywords { None } else { keywords.as_deref() }).await.map_err(mutation_error)?;
    }
    // The dates of a flag set or completed (`Item.SetFlag(start, due)`, `Item.CompleteFlag(time)`).
    if let Some(fl @ (FollowUp::Flagged { start: Some(_), .. } | FollowUp::Flagged { due: Some(_), .. } | FollowUp::Complete { time: Some(_) })) = f.flag {
        item = state.store.set_follow_up(account.id, item.id, fl).await.map_err(mutation_error)?;
    }
    if let Some(p) = f.pinned
        && p != item.flags.contains(Flags::PINNED)
    {
        item = state.store.set_pinned(account.id, item.id, p).await.map_err(mutation_error)?;
    }
    if let Some(r) = f.reminder {
        item = state.store.set_message_reminder(account.id, item.id, r).await.map_err(mutation_error)?;
    }
    Ok(item)
}

/// `PATCH /me/messages/{id}` with `isRead`, `flag.flagStatus` (`flagged` / `complete` / `notFlagged`), `isPinned` and/or `categories` only; the fields of a
/// draft go through `compose::patch`, which calls this for the rest.
pub(crate) async fn patch_flags(state: &AppState, account: &Account, id: &str, o: &serde_json::Map<String, Value>) -> Response {
    let fields = tri!(flag_fields(o));
    if let Some(c) = o.get("inferenceClassification") {
        tri!(crate::focused::apply_patch(state, account, id, c).await);
    }
    let tree = tri!(api::tree(state, account).await);
    let item = tri!(find(state, account, &tree, id).await);
    let item = tri!(apply_flags(state, account, item, fields).await);
    match summary_of(state, &item).await {
        Ok(v) => ok_json(v),
        Err(r) => r,
    }
}

/// `POST /me/messages/{id}/move` with `destinationId` (a folder id or well-known name): 201 with the message.
pub async fn move_to(state: &AppState, account: &Account, id: &str, body: Body) -> Response {
    let o = tri!(json_body(body).await);
    let Some(dest) = o.get("destinationId").and_then(Value::as_str).filter(|d| !d.is_empty() && d.len() <= 64) else {
        return error(StatusCode::BAD_REQUEST, "BadRequest", "destinationId is required.");
    };
    let tree = tri!(api::tree(state, account).await);
    let item = tri!(find(state, account, &tree, id).await);
    let listed = tree.find(dest).filter(|f| tree.listed.iter().any(|l| l.id == f.id)).map(|f| f.id);
    let dest = match listed {
        Some(d) => d,
        None if dest.eq_ignore_ascii_case("archive") => tri!(archive_folder(state, account, &tree).await),
        None => return error(StatusCode::BAD_REQUEST, "ErrorInvalidIdMalformed", "The destination folder does not exist."),
    };
    match state.store.move_item(account.id, item.id, dest).await {
        Ok(moved) => match summary_of(state, &moved).await {
            Ok(v) => {
                let mut r = ok_json(v);
                *r.status_mut() = StatusCode::CREATED;
                r
            }
            Err(r) => r,
        },
        Err(e) => mutation_error(e),
    }
}

/// The Archive folder, made on first use as Outlook's Archive command does: Exchange's Archive default folder is
/// created on demand (`DefaultFoldersCatalog`: `CanCreate`), and the store's hidden placeholder becomes it when a
/// folder "Archive" is created below the top of the information store (`Store::create_folder`).
pub(crate) async fn archive_folder(state: &AppState, account: &Account, tree: &Tree) -> Result<i64, Response> {
    let Some(root) = tree.root.as_ref() else {
        return Err(error(StatusCode::BAD_REQUEST, "ErrorInvalidIdMalformed", "The destination folder does not exist."));
    };
    match state.store.create_folder(account.id, root.id, "Archive", "IPF.Note").await {
        Ok(f) => Ok(f.id),
        // A user folder of that name is there already: Outlook archives into it.
        Err(ex_store::Error::Conflict(_)) => {
            let all = state.store.folders(account.id).await.map_err(store_error)?;
            all.iter()
                .find(|f| f.parent_id == Some(root.id) && !f.deleted && f.display_name.eq_ignore_ascii_case("Archive"))
                .map(|f| f.id)
                .ok_or_else(not_found)
        }
        Err(e) => Err(mutation_error(e)),
    }
}

/// `DELETE /me/messages/{id}`: like Outlook's Delete, into Deleted Items; from Deleted Items itself (or without
/// one) a delete for good, which in Exchange's store goes to Recoverable Items (`Store::delete_item`).
pub async fn delete(state: &AppState, account: &Account, id: &str) -> Response {
    let tree = tri!(api::tree(state, account).await);
    let item = tri!(find(state, account, &tree, id).await);
    let deleted_items = tree.listed.iter().find(|f| f.role.0 == Some(FolderRole::DeletedItems)).map(|f| f.id);
    let done = match deleted_items {
        Some(d) if d != item.folder_id => state.store.move_item(account.id, item.id, d).await.map(|_| ()),
        _ => state.store.delete_item(account.id, item.id).await,
    };
    match done {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => mutation_error(e),
    }
}

pub(crate) fn mutation_error(e: ex_store::Error) -> Response {
    match e {
        ex_store::Error::NotFound => not_found(),
        ex_store::Error::QuotaExceeded(_) => error(StatusCode::INSUFFICIENT_STORAGE, "ErrorQuotaExceeded", "The mailbox is over its quota."),
        e => store_error(e),
    }
}

/// `GET /me/messages/{id}/attachments`.
/// `POST /me/messages/{id}/copy` (Graph's message copy): Outlook's Copy to folder. The same folder rules as `move`; the
/// store's `copy_item` is `CoreFolder.CopyItems` (quota enforced). Answers the new message, 201.
pub async fn copy_to(state: &AppState, account: &Account, id: &str, body: Body) -> Response {
    let o = tri!(json_body(body).await);
    let Some(dest) = o.get("destinationId").and_then(Value::as_str).filter(|d| !d.is_empty() && d.len() <= 64) else {
        return error(StatusCode::BAD_REQUEST, "BadRequest", "destinationId is required.");
    };
    let tree = tri!(api::tree(state, account).await);
    let item = tri!(find(state, account, &tree, id).await);
    let listed = tree.find(dest).filter(|f| tree.listed.iter().any(|l| l.id == f.id)).map(|f| f.id);
    let dest = match listed {
        Some(d) => d,
        None if dest.eq_ignore_ascii_case("archive") => tri!(archive_folder(state, account, &tree).await),
        None => return error(StatusCode::BAD_REQUEST, "ErrorInvalidIdMalformed", "The destination folder does not exist."),
    };
    match state.store.copy_item(account.id, item.id, dest).await {
        Ok(copy) => match summary_of(state, &copy).await {
            Ok(v) => {
                let mut r = ok_json(v);
                *r.status_mut() = StatusCode::CREATED;
                r
            }
            Err(r) => r,
        },
        Err(e) => mutation_error(e),
    }
}

/// `GET /me/messages/{id}/$value` (Graph's MIME content): the message as an .eml download (Download > Download
/// message) and the source of View > View message source. Never rendered in the page's origin.
///
/// `?format=msg`: the message as an Outlook `.msg` file (Download > Download as MSG), built from the MAPI properties of the message
/// (`ex_mapi::msgfile`, a port of Exchange's `MsgStorageWriter`).
pub async fn mime_value(state: &AppState, account: &Account, id: &str, query: &str) -> Response {
    let tree = tri!(api::tree(state, account).await);
    let item = tri!(find(state, account, &tree, id).await);
    let msg = query.split('&').any(|p| p == "format=msg");
    if msg {
        return msg_value(state, account, item).await;
    }
    let Some(raw) = tri!(mime_of(state, &item).await) else { return not_found() };
    let name = file_stem(&item.subject);
    let mut r = Response::new(Body::from(raw));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("message/rfc822"));
    if let Ok(v) = HeaderValue::from_str(&content_disposition(&format!("{}.eml", name.trim()))) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("sandbox; default-src 'none'"));
    r
}

/// The file name a downloaded message gets: its subject without the characters a file name cannot hold.
fn file_stem(subject: &str) -> String {
    let name: String = subject.chars().filter(|c| !c.is_control() && !"\\/:*?\"<>|".contains(*c)).take(80).collect();
    if name.trim().is_empty() { "message".into() } else { name.trim().to_owned() }
}

async fn msg_value(state: &AppState, account: &Account, item: Item) -> Response {
    // The most a message may hold in this server (the SMTP limit); the file is bounded by it.
    let limit = ex_smtp::Limits::default().max_message_size.saturating_mul(2);
    let name = file_stem(&item.subject);
    let bytes = match ex_mapi::msgfile::export_item(state, account, item, limit).await {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(error = %e, "message export as .msg failed");
            return crate::api::error(StatusCode::INTERNAL_SERVER_ERROR, "ErrorInternalServerError", "The message couldn't be exported.");
        }
    };
    let mut r = Response::new(Body::from(bytes));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/vnd.ms-outlook"));
    if let Ok(v) = HeaderValue::from_str(&content_disposition(&format!("{name}.msg"))) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("sandbox; default-src 'none'"));
    r
}

pub async fn attachments(state: &AppState, account: &Account, id: &str) -> Response {
    let tree = tri!(api::tree(state, account).await);
    let item = tri!(find(state, account, &tree, id).await);
    let raw = tri!(mime_of(state, &item).await);
    let msg = raw.as_deref().and_then(|r| MessageParser::default().parse(r));
    ok_json(json!({ "value": msg.as_ref().map(attachments_json).unwrap_or_default() }))
}

/// `GET /me/messages/{id}/attachments/{aid}/$value`: the decoded content, always as a download.
pub async fn attachment_value(state: &AppState, account: &Account, id: &str, aid: &str) -> Response {
    let tree = tri!(api::tree(state, account).await);
    let item = tri!(find(state, account, &tree, id).await);
    let raw = tri!(mime_of(state, &item).await);
    let msg = raw.as_deref().and_then(|r| MessageParser::default().parse(r));
    let Some(msg) = msg else { return not_found() };
    let Some(part) = attachment_parts(&msg).into_iter().find(|a| a.listed && a.id == aid).map(|a| a.part) else { return not_found() };
    let data = attachment_data(&part);
    let mut r = Response::new(Body::from(data));
    let ct = content_type_of(&part);
    let ct = if ct.bytes().all(|b| b.is_ascii_alphanumeric() || b"/.+-".contains(&b)) { ct } else { "application/octet-stream".into() };
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_str(&ct).unwrap_or(HeaderValue::from_static("application/octet-stream")));
    if let Ok(v) = HeaderValue::from_str(&content_disposition(&attachment_name(&part))) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    // A download never renders in the page's origin, even if a browser ignored the disposition.
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("sandbox; default-src 'none'"));
    r
}

/// `attachment; filename="<ASCII fallback>"; filename*=UTF-8''<percent-encoded>` (RFC 6266), safe for any name.
pub(crate) fn content_disposition(name: &str) -> String {
    let fallback: String = name.chars().map(|c| if (c.is_ascii_graphic() && c != '"' && c != '\\' && c != '%') || c == ' ' { c } else { '_' }).collect();
    let encoded = percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC).to_string();
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disposition_is_header_safe() {
        let d = content_disposition("a\"b\r\nc.txt");
        assert!(!d.contains('\r') && !d.contains('\n'));
        assert!(d.starts_with("attachment; filename=\"a_b__c.txt\"; filename*=UTF-8''a%22b%0D%0Ac%2Etxt"), "{d}");
        assert!(HeaderValue::from_str(&content_disposition("Grüße.pdf")).is_ok());
    }

    #[test]
    fn index_addresses_parse() {
        let a = parse_index_addr("\"Bob B\" <bob@example.com>").unwrap();
        assert_eq!((a.name.as_str(), a.address.as_str()), ("Bob B", "bob@example.com"));
        let a = parse_index_addr("x@example.com").unwrap();
        assert_eq!((a.name.as_str(), a.address.as_str()), ("", "x@example.com"));
        assert!(parse_index_addr(" ").is_none());
    }

    #[test]
    fn importance_and_preview() {
        let raw = b"From: a@b.c\r\nX-Priority: 1 (Highest)\r\nSubject: s\r\n\r\n  hello\r\n\r\n   world  \r\n";
        let m = MessageParser::default().parse(raw).unwrap();
        assert_eq!(importance(&m), "high");
        assert_eq!(preview(&m), "hello world");
        let raw = b"From: a@b.c\r\nImportance: low\r\n\r\nx";
        assert_eq!(importance(&MessageParser::default().parse(raw).unwrap()), "low");
    }
}
