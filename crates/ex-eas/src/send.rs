//! SendMail, SmartReply, SmartForward and MoveItems.
//!
//! Submission goes through `ex_smtp::submit` (send-as check, local delivery, outbound queue, Bcc
//! stripping); this module adds the Sent Items copy and composes the quoted/forwarded bodies for the
//! "smart" commands.

use crate::{Ctx, Fail, Reply, Res, folders, http::Cmd, take_root};
use ex_store::{Flags, FolderRole};
use ex_wbxml::{
    Element, Tag,
    tags::{airsyncbase as ab, composemail as cm, move_ as mv, rightsmanagement as rm},
};
use ex_smtp::{SubmitError, forward as content};
use mail_parser::MessageParser;

/// The `Source` of a SmartReply / SmartForward (14.0+ element, or the query parameters of 12.x), as sent.
#[derive(Default)]
struct Source {
    folder: Option<String>,
    item: Option<String>,
    long: Option<String>,
    instance: Option<String>,
}

struct Submission {
    client_id: Option<String>,
    save_in_sent: bool,
    mime: Vec<u8>,
    has_mime: bool,
    source: Source,
    replace_mime: bool,
    account_id: Option<String>,
    /// The request document (16.0+ SmartForward looks at which elements it carries).
    root: Option<Element>,
}

fn root_tag(cmd: Cmd) -> Tag {
    match cmd {
        Cmd::SmartReply => cm::SMART_REPLY,
        Cmd::SmartForward => cm::SMART_FORWARD,
        _ => cm::SEND_MAIL,
    }
}

/// Failure reply: the status travels in the body or as a bare HTTP error depending on the protocol version
/// (`Fail::in_body`), as in Exchange's `SetErrorResponse`.
// TODO(live): MessageHasNoRecipient and MessageRecipientUnresolved are 500 in SendMailBase (they were 400 here).
fn failure(status: i64) -> Res {
    let http = if matches!(status, 101..=105 | 107) {
        axum::http::StatusCode::BAD_REQUEST
    } else if matches!(status, 113 | 115) {
        axum::http::StatusCode::INSUFFICIENT_STORAGE
    } else {
        axum::http::StatusCode::INTERNAL_SERVER_ERROR
    };
    Err(Fail::new(http, u16::try_from(status).unwrap_or(0)))
}

/// The request against `SendMail-request.xsd` / `SmartReply-request.xsd` / `SmartForward-request.xsd`: every element
/// at most once (`xs:all`), the required ones present, lengths and the Source's content in range.
fn schema_ok(cmd: Cmd, root: &Element) -> bool {
    let smart = cmd != Cmd::SendMail;
    let forward = cmd == Cmd::SmartForward;
    let len = |e: &Element| e.as_str().map_or(0, |s| s.chars().count());
    let mut seen: Vec<Tag> = Vec::new();
    for c in &root.children {
        if seen.contains(&c.tag) {
            return false;
        }
        seen.push(c.tag);
        let ok = match c.tag {
            t if t == cm::CLIENT_ID => (1..=40).contains(&len(c)),
            t if t == cm::ACCOUNT_ID || t == cm::SAVE_IN_SENT_ITEMS || t == cm::MIME || t == rm::TEMPLATE_ID => true,
            t if t == cm::REPLACE_MIME => smart,
            t if t == cm::SOURCE => smart && source_schema_ok(c, forward),
            t if t == cm::IMPORTANCE => forward && matches!(c.as_str(), Some("0" | "1" | "2")),
            t if t == ab::BODY => forward,
            t if t == cm::FORWARDEES => forward && forwardees_schema_ok(c),
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    seen.contains(&cm::CLIENT_ID) && (forward || seen.contains(&cm::MIME)) && (!smart || seen.contains(&cm::SOURCE))
}

fn source_schema_ok(s: &Element, forward: bool) -> bool {
    let mut seen: Vec<Tag> = Vec::new();
    for c in &s.children {
        if seen.contains(&c.tag) {
            return false;
        }
        seen.push(c.tag);
        let n = c.as_str().map_or(0, |v| v.chars().count());
        let ok = match c.tag {
            t if t == cm::FOLDER_ID || t == cm::ITEM_ID => (1..=64).contains(&n),
            t if t == cm::LONG_ID => (1..=256).contains(&n),
            t if t == cm::INSTANCE_ID => !forward || n == 24,
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    true
}

fn forwardees_schema_ok(f: &Element) -> bool {
    f.children.iter().all(|e| {
        e.tag == cm::FORWARDEE && {
            let mut seen: Vec<Tag> = Vec::new();
            let all_ok = e.children.iter().all(|c| {
                let fresh = !seen.contains(&c.tag);
                seen.push(c.tag);
                fresh && (c.tag == cm::NAME || (c.tag == cm::EMAIL && !c.as_str().unwrap_or("").is_empty()))
            });
            all_ok && seen.contains(&cm::EMAIL)
        }
    })
}

fn parse_request(ctx: &Ctx, cmd: Cmd, doc: Option<Element>, raw: Option<Vec<u8>>) -> Result<Submission, Fail> {
    if let Some(root) = doc {
        if root.tag != root_tag(cmd) {
            return Err(Fail::BAD_REQUEST);
        }
        if !schema_ok(cmd, &root) {
            return Err(Fail::new(axum::http::StatusCode::BAD_REQUEST, 103));
        }
        let text = |p: &Element, t: Tag| p.text_of(t).map(str::to_owned);
        let source = root.find(cm::SOURCE).map_or_else(Source::default, |s| Source {
            folder: text(s, cm::FOLDER_ID),
            item: text(s, cm::ITEM_ID),
            long: s.text_of(cm::LONG_ID).map(|l| String::from_utf8_lossy(&crate::http::percent_decode(l)).into_owned()),
            instance: text(s, cm::INSTANCE_ID),
        });
        // A Mime element without content is an invalid document (live: SendMail/Status 102).
        let mime: Vec<u8> = root.find(cm::MIME).and_then(|m| m.bytes()).map(<[u8]>::to_vec).unwrap_or_default();
        if root.has(cm::MIME) && mime.is_empty() {
            return Err(Fail::new(axum::http::StatusCode::BAD_REQUEST, 102));
        }
        return Ok(Submission {
            client_id: text(&root, cm::CLIENT_ID),
            save_in_sent: root.has(cm::SAVE_IN_SENT_ITEMS),
            has_mime: root.has(cm::MIME),
            mime,
            source,
            replace_mime: root.has(cm::REPLACE_MIME),
            account_id: if ctx.version >= 141 { text(&root, cm::ACCOUNT_ID) } else { None },
            root: Some(root),
        });
    }
    // 12.x style: the body is the message, parameters are in the query. Without a body there is no root.
    let Some(raw) = raw else {
        return Err(Fail::BAD_REQUEST);
    };
    let q = &ctx.query;
    Ok(Submission {
        client_id: None,
        save_in_sent: q.save_in_sent,
        mime: raw,
        has_mime: true,
        source: Source { folder: q.collection_id.clone(), item: q.item_id.clone(), long: q.long_id.clone(), instance: q.occurrence.clone() },
        replace_mime: false,
        account_id: None,
        root: None,
    })
}

/// `Guid.TryParse`: the `N`, `D`, `B` and `P` forms.
fn is_guid(s: &str) -> bool {
    let inner = match (s.strip_prefix('{').and_then(|r| r.strip_suffix('}')), s.strip_prefix('(').and_then(|r| r.strip_suffix(')'))) {
        (Some(i), _) | (_, Some(i)) => i,
        _ => s,
    };
    let hex = |p: &str, n: usize| p.len() == n && p.bytes().all(|b| b.is_ascii_hexdigit());
    let parts: Vec<&str> = inner.split('-').collect();
    match parts.as_slice() {
        [n] => hex(n, 32),
        [a, b, c, d, e] => hex(a, 8) && hex(b, 4) && hex(c, 4) && hex(d, 4) && hex(e, 12),
        _ => false,
    }
}

// ---------------------------------------------------------------------- MIME helpers

/// Splits a message into unfolded header (name, value) pairs and the body bytes.
pub fn split_message(raw: &[u8]) -> (Vec<(String, String)>, &[u8]) {
    let (head_end, body_start) = match find_blank_line(raw) {
        Some(x) => x,
        None => (raw.len(), raw.len()),
    };
    let head = String::from_utf8_lossy(&raw[..head_end]);
    let mut out: Vec<(String, String)> = Vec::new();
    for line in head.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.starts_with([' ', '\t']) {
            if let Some(last) = out.last_mut() {
                last.1.push_str("\r\n");
                last.1.push_str(line);
            }
        } else if let Some((n, v)) = line.split_once(':') {
            out.push((n.trim().to_owned(), v.trim_start().to_owned()));
        }
    }
    (out, &raw[body_start..])
}

fn find_blank_line(raw: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i < raw.len() {
        if raw[i..].starts_with(b"\r\n\r\n") {
            return Some((i, i + 4));
        }
        if raw[i..].starts_with(b"\n\n") {
            return Some((i, i + 2));
        }
        i += 1;
    }
    None
}

/// The reply or forward: the client's message (its header, text and attachments) with the original's body below the text
/// and the original's pictures (reply) or attachments (forward). With `replace` (`ReplaceMime`) the client's content stands
/// alone. No header block is put above the original: a client that wants one sends it.
// Lab: tests/live/reply_forward_probe.py.
fn compose_smart(client_raw: &[u8], original_raw: &[u8], forward: bool, replace: bool) -> Option<Vec<u8>> {
    let parser = MessageParser::new();
    let client = parser.parse(client_raw)?;
    let (headers, _) = split_message(client_raw);
    let mut out = Vec::new();
    for (n, v) in &headers {
        let l = n.to_ascii_lowercase();
        let own = matches!(l.as_str(), "in-reply-to" | "references" | "thread-index" | "thread-topic");
        let content = l.starts_with("content-") || l == "mime-version";
        if !own && (replace || !content) {
            out.extend_from_slice(format!("{n}: {v}\r\n").as_bytes());
        }
    }
    out.extend_from_slice(content::thread_topic(client.subject().unwrap_or_default()).as_bytes());
    out.extend_from_slice(content::thread_headers(original_raw, chrono::Utc::now()).as_bytes());
    if replace {
        let at = find_blank_line(client_raw).map_or(client_raw.len(), |(_, body)| body);
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(&client_raw[at..]);
        return Some(out);
    }
    let orig = parser.parse(original_raw)?;
    let (new, old) = (content::Body::of(&client), content::Body::of(&orig));
    let text = new.text().trim_end();
    let html = new.fragment().or_else(|| {
        old.is_html().then(|| format!("<pre style=\"word-wrap:break-word; font-size:10.0pt; font-family:Tahoma; color:black\">{}\r\n</pre>\r\n", content::escape(text)))
    });
    let above = content::Above { html, text: if text.is_empty() { String::new() } else { format!("{text}\r\n\r\n") } };
    out.extend_from_slice(b"MIME-Version: 1.0\r\n");
    out.extend_from_slice(&content::entity(
        &above,
        &old,
        &[content::Source { message: &client, inline_only: false, calendar: true }, content::Source { message: &orig, inline_only: !forward, calendar: forward }],
    ));
    Some(out)
}

/// Maps an `ex_smtp::submit` error to an EAS status.
fn submit_status(err: &SubmitError) -> i64 {
    match err {
        SubmitError::NoRecipients => 119,       // MessageHasNoRecipient
        SubmitError::InvalidRecipient(_) => 116, // MessageRecipientUnresolved
        SubmitError::MessageTooLarge => 122,    // AttachmentIsTooLarge
        SubmitError::InvalidMessage(_) => 107,  // InvalidMIME
        // Send-as denied and temporary failures: MailSubmissionFailed.
        // TODO(live): confirm which status Exchange returns to an EAS client for a send-as failure
        // (120 MailSubmissionFailed vs 167 AccountSendDisabled).
        SubmitError::SendAsDenied | SubmitError::Temporary(_) => 120,
    }
}

pub async fn send(ctx: &Ctx, cmd: Cmd, doc: Option<Element>, raw: Option<Vec<u8>>) -> Res {
    let sub = parse_request(ctx, cmd, doc, raw)?;
    // Only a 16.0 SmartForward may come without a Mime element (its XSD).
    if sub.mime.is_empty() && !(cmd == Cmd::SmartForward && !sub.has_mime) {
        return failure(107);
    }
    // A ClientId that was sent before is MessagePreviouslySent.
    if let Some(cid) = &sub.client_id
        && !ctx.dev.record_client_id(cid).await? {
            return failure(118);
        }
    let result = send_inner(ctx, cmd, &sub).await;
    match result {
        // The message is sent first, then an AccountId that is no GUID is
        // InvalidAccountId (166).
        Ok(()) => match &sub.account_id {
            Some(a) if !is_guid(a) => failure(166),
            _ => Ok(Reply::Empty),
        },
        Err((status, _)) => {
            if let Some(cid) = &sub.client_id {
                // A failed submission may be retried with the same ClientId.
                ctx.dev.forget_client_id(cid).await?;
            }
            failure(status)
        }
    }
}

/// The Drafts save of SmartReply / SmartForward: a `QuotaExceededException` (StorageShutoff) there is not caught by
/// `SendMailBase.SendMessage` and ends as HTTP 507 / `MailboxQuotaExceeded` (113).
async fn drafts_quota(ctx: &Ctx) -> Result<(), (i64, String)> {
    match ctx.store().check_storage_shutoff(ctx.aid()).await {
        Err(ex_store::Error::QuotaExceeded(_)) => Err((113, "mailbox quota exceeded".into())),
        Err(e) => Err((110, e.to_string())),
        Ok(()) => Ok(()),
    }
}

/// The client's message as `SendMailBase.ParseMimeToMessage` takes it: a message, with at least one recipient.
// A message that cannot be converted is InvalidMIME (107), one without recipients
// MessageHasNoRecipient (119).
fn check_client_mime(mime: &[u8]) -> Result<(), (i64, String)> {
    let Some(m) = MessageParser::new().parse(mime) else {
        return Err((119, "no recipient".into()));
    };
    let count = |a: Option<mail_parser::AddressList<'_>>| a.map_or(0, |a| a.mailboxes().count());
    if count(m.to()) + count(m.cc()) + count(m.bcc()) == 0 {
        return Err((119, "no recipient".into()));
    }
    Ok(())
}

/// `yyyy-MM-ddTHH:mm:ss.fffZ` (14.0+) or `yyyyMMddHHmm` (12.x query parameter).
fn instance_ok(s: &str, legacy: bool) -> bool {
    use chrono::NaiveDateTime;
    if legacy {
        s.len() == 12 && s.bytes().all(|b| b.is_ascii_digit()) && NaiveDateTime::parse_from_str(s, "%Y%m%d%H%M").is_ok()
    } else {
        s.len() == 24 && NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.3fZ").is_ok()
    }
}

/// The source item of a SmartReply / SmartForward: `ParseXmlRequest` (and the 16.0 SmartForward rules), then
/// `GetSmartItemId` / `GetSmartItem`.
async fn resolve_source(ctx: &Ctx, cmd: Cmd, sub: &Submission) -> Result<ex_store::Item, (i64, String)> {
    let src = &sub.source;
    let legacy = ctx.version < 140;
    if legacy {
        // 12.x query parameters: 1..=256 characters (HTTP 500 / InvalidIDs).
        for v in [&src.folder, &src.item, &src.long].into_iter().flatten() {
            if v.is_empty() || v.chars().count() > 256 {
                return Err((106, "bad id length".into()));
            }
        }
    }
    if src.long.is_none() && src.item.is_none() {
        return Err((105, "NoMessageId".into()));
    }
    if src.long.is_some() && (src.item.is_some() || src.folder.is_some()) {
        return Err((105, "TooManyIds".into()));
    }
    if let Some(i) = &src.instance
        && !instance_ok(i, legacy)
    {
        return Err((104, "InvalidDateTimeFormat".into()));
    }
    if cmd == Cmd::SmartForward && ctx.version >= 160 {
        let root = sub.root.as_ref();
        let has = |t: Tag| root.is_some_and(|r| r.has(t));
        if sub.has_mime {
            if has(cm::IMPORTANCE) || has(ab::BODY) || has(cm::FORWARDEES) {
                return Err((178, "InvalidMimeTags".into()));
            }
        } else {
            if has(cm::SAVE_IN_SENT_ITEMS) || has(cm::REPLACE_MIME) || has(rm::TEMPLATE_ID) {
                return Err((178, "InvalidBodyTags".into()));
            }
            if !forward_params_ok(root) {
                return Err((179, "InvalidSmartForwardParameters".into()));
            }
        }
    }
    let no_item = || (150, "ItemNotFound".to_owned());
    // From 16.1 a self-contained ServerId names the item whatever FolderId is sent.
    if src.long.is_none()
        && ctx.version >= 161
        && let Some(sid) = src.item.as_deref().filter(|s| !s.contains(':'))
    {
        let found = crate::serverid::find_item(ctx, src.folder.as_deref().unwrap_or(""), sid).await.map_err(|e| (110, format!("{e:?}")))?;
        return found.map(|f| f.item).ok_or_else(no_item);
    }
    let (cid, n) = if let Some(long) = &src.long {
        if ctx.version < 120 {
            return Err((105, "LongIdSupportedinV12Only".into()));
        }
        crate::search::parse_long_id(long).ok_or((106, "InvalidLongId".to_owned()))?
    } else {
        let sid = src.item.as_deref().unwrap_or_default();
        let cid = match &src.folder {
            Some(c) => c.clone(),
            // No FolderId: the Inbox.
            None => {
                let inbox = ctx.store().folder_by_role(ctx.aid(), FolderRole::Inbox).await.map_err(|_| no_item())?;
                ctx.dev.ensure_short(inbox.id).await.map_err(|e| (110, e.to_string()))?
            }
        };
        let n: i64 = sid.split_once(':').and_then(|(_, n)| n.parse().ok()).ok_or_else(no_item)?;
        (cid, n)
    };
    let Some(folder) = folders::resolve(ctx, &cid).await.map_err(|_| (110, "folder".to_owned()))? else {
        // Below 16.1 a collection that was never synced has no sync state (SyncStateNotFound).
        return Err(if src.long.is_none() && ctx.version < 161 { (132, "SyncStateNotFound".into()) } else { no_item() });
    };
    let item_id = ctx.dev.item_for_n(&cid, n).await.map_err(|e| (110, e.to_string()))?.ok_or_else(no_item)?;
    let item = ctx.store().item(ctx.aid(), item_id).await.map_err(|_| no_item())?;
    if item.folder_id != folder.id {
        return Err(no_item());
    }
    Ok(item)
}

/// `EventParametersParser.ParseForward`: Forwardees are required; Importance and Body must parse.
fn forward_params_ok(root: Option<&Element>) -> bool {
    let Some(root) = root else { return false };
    if root.find(cm::FORWARDEES).is_none_or(|f| f.children.is_empty()) {
        return false;
    }
    if root.find(cm::IMPORTANCE).is_some_and(|i| !matches!(i.as_str(), Some("0" | "1" | "2"))) {
        return false;
    }
    match root.find(ab::BODY) {
        None => true,
        Some(b) => {
            !b.children.is_empty()
                && match b.text_of(ab::TYPE).filter(|t| !t.is_empty()).and_then(|t| t.trim().parse::<i64>().ok()) {
                    Some(0) => true,
                    Some(1 | 2) => b.text_of(ab::DATA).is_some_and(|d| !d.is_empty()),
                    _ => false,
                }
        }
    }
}

async fn send_inner(ctx: &Ctx, cmd: Cmd, sub: &Submission) -> Result<(), (i64, String)> {
    let store_err = |e: ex_store::Error| (110, e.to_string());
    let mut mime = sub.mime.clone();
    let mut source_item = None;
    if matches!(cmd, Cmd::SmartReply | Cmd::SmartForward) {
        if cmd == Cmd::SmartReply {
            check_client_mime(&sub.mime)?;
            drafts_quota(ctx).await?;
        }
        let item = resolve_source(ctx, cmd, sub).await?;
        if cmd == Cmd::SmartForward {
            if !sub.has_mime {
                // TODO(live): the Forwardees form (16.0) forwards a calendar item through the Entities `Forward`;
                // for a message the original code fails on the missing Mime. Neither is served here.
                return Err((110, "SmartForward without Mime".into()));
            }
            check_client_mime(&sub.mime)?;
            drafts_quota(ctx).await?;
        }
        let original = ctx.store().item_content(&item).await.map_err(store_err)?;
        mime = compose_smart(&sub.mime, &original, cmd == Cmd::SmartForward, sub.replace_mime).ok_or((107, "unparsable MIME".to_owned()))?;
        source_item = Some(item);
    }
    let mime = ex_smtp::sender_as_from(&mime);
    // Anything that is not a message simply has no recipients.
    if MessageParser::new().parse(&mime).is_none() {
        return Err((119, "no recipient".into()));
    }
    match ctx.store().check_send_quota(ctx.aid()).await {
        Err(ex_store::Error::QuotaExceeded(_)) => return Err((115, "send quota exceeded".into())),
        Err(e) => return Err(store_err(e)),
        Ok(()) => {}
    }
    // `submit` fills in a missing From, Date and Message-ID; the copy for Sent Items has them too.
    let mime = ex_smtp::submit(&ctx.state, &ctx.account, &mime, &[]).await.map_err(|e| {
        tracing::info!(error = %e, "EAS submission failed");
        (submit_status(&e), e.to_string())
    })?;
    if sub.save_in_sent {
        match ctx.store().folder_by_role(ctx.aid(), FolderRole::SentItems).await {
            Ok(sent) => {
                ctx.store().append_message(ctx.aid(), sent.id, &mime, Flags::SEEN, &[], None).await.map_err(store_err)?;
            }
            Err(e) => tracing::warn!(error = %e, "no Sent Items folder"),
        }
    } else if let Err(e) = ctx.store().keep_sent_without_copy(ctx.aid(), &mime).await {
        tracing::warn!(error = %e, "a sent message of a held mailbox was not kept");
    }
    if let Some(item) = source_item {
        // A calendar original is left alone.
        // (Before 12.0 SmartForward attaches the original instead of `CreateForward`, so nothing is stamped.)
        if !item.item_class.starts_with("IPM.Appointment") && (cmd == Cmd::SmartReply || ctx.version >= 120) {
            let verb = if cmd == Cmd::SmartForward { ex_store::last_verb::VERB_FORWARD } else { ex_store::last_verb::VERB_REPLY };
            if let Err(e) = ctx.store().mark_answered(ctx.aid(), item.id, verb, chrono::Utc::now()).await {
                tracing::warn!(error = %e, "could not mark the original as answered/forwarded");
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------- MoveItems

pub async fn move_items(ctx: &Ctx, body: Option<Element>) -> Res {
    let invalid = || Reply::Xml(Element::new(mv::MOVE_ITEMS).with(Element::new(mv::RESPONSE).with(Element::text(mv::STATUS, 5))));
    let root = match take_root(body, mv::MOVE_ITEMS, invalid) {
        Ok(r) => r,
        Err(res) => return res,
    };
    // moveitems-request.xsd: the three ids of every Move are 1..=64 characters.
    let id_ok = |m: &Element, t| m.text_of(t).is_some_and(|v| (1..=64).contains(&v.chars().count()));
    if root.find_all(mv::MOVE).any(|m| !(id_ok(m, mv::SRC_MSG_ID) && id_ok(m, mv::SRC_FLD_ID) && id_ok(m, mv::DST_FLD_ID))) {
        return Ok(invalid());
    }
    let _guard = ctx.db.lock(ctx.aid(), &ctx.dev.device_id).await;
    let mut out = Element::new(mv::MOVE_ITEMS);
    let mut any = false;
    for m in root.find_all(mv::MOVE) {
        any = true;
        let src_id = m.text_of(mv::SRC_MSG_ID).unwrap_or("");
        let (src_fld, dst_fld) = (m.text_of(mv::SRC_FLD_ID).unwrap_or(""), m.text_of(mv::DST_FLD_ID).unwrap_or(""));
        let (status, dst_id) = move_one(ctx, src_id, src_fld, dst_fld).await?;
        let mut r = Element::new(mv::RESPONSE).with(Element::text(mv::SRC_MSG_ID, src_id)).with(Element::text(mv::STATUS, status));
        if let Some(d) = dst_id {
            r.push(Element::text(mv::DST_MSG_ID, d));
        }
        out.push(r);
    }
    if !any {
        return Ok(invalid());
    }
    Ok(Reply::Xml(out))
}

/// Returns (status, destination ServerId). Statuses: 1 invalid source, 2 invalid destination, 3 success,
/// 4 same folder, 5 failure.
async fn move_one(ctx: &Ctx, src_id: &str, src_fld: &str, dst_fld: &str) -> Result<(i64, Option<String>), Fail> {
    // The source item and folder are judged first (1), then the
    // destination (2), then "same folder" (4), then whether the item really lives in the source folder (1).
    let Some((item_id, _)) = ctx.dev.item_for_sid(src_fld, src_id, ctx.version).await? else { return Ok((1, None)) };
    let Some(src_folder) = folders::resolve(ctx, src_fld).await? else { return Ok((1, None)) };
    let Some(dst_folder) = folders::resolve(ctx, dst_fld).await? else { return Ok((2, None)) };
    if src_folder.id == dst_folder.id {
        return Ok((4, None));
    }
    let item = match ctx.store().item(ctx.aid(), item_id).await {
        Ok(i) if i.folder_id == src_folder.id => i,
        _ => return Ok((1, None)),
    };
    if let Err(e) = ctx.store().move_item(ctx.aid(), item.id, dst_folder.id).await {
        tracing::warn!(error = %e, "MoveItems failed");
        return Ok((5, None));
    }
    // The
    // next Sync of the source reports a Delete for the item (the client still holds it there) and that of the
    // destination an Add, even though the client made the move itself.
    let (_, dst_sid) = ctx.dev.server_id(dst_fld, dst_folder.id, item.id, ctx.version).await?;
    Ok((3, Some(dst_sid)))
}
