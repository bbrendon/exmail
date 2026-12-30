//! ItemOperations (Fetch of items and attachments, EmptyFolderContents) and GetAttachment.

use crate::{
    Class, Ctx, Fail, Reply, Res, status_only, take_root,
    email::{self, Options},
    calatt, folders, pim,
};
use ex_wbxml::{
    Element,
    tags::{airsync as a, airsyncbase as ab, itemoperations as io},
};

/// The default mobile mailbox policy as the Provision answer states it (`AttachmentsEnabled` 1, an unlimited
/// `MaxAttachmentSize`); exmail has no per-user policy objects.
struct AttachmentPolicy {
    enabled: bool,
    max_size: Option<u64>,
}

const ATTACHMENT_POLICY: AttachmentPolicy = AttachmentPolicy { enabled: true, max_size: None };

/// What every operation of a device in quarantine is answered once its request has been parsed; the one that runs is the
/// fetch of the quarantine mail.
const QUARANTINED: i64 = 3;

/// `GlobalSettings.MaxDocumentDataSize`.
const MAX_DOCUMENT_DATA_SIZE: i64 = 10_240_000;

/// Resolves `<short>:<n>` to the raw MIME of an email item.
async fn mime_of(ctx: &Ctx, short: &str, n: i64) -> Result<Option<(ex_store::Item, Vec<u8>)>, Fail> {
    let Some(folder) = folders::resolve(ctx, short).await? else { return Ok(None) };
    let Some(item_id) = ctx.dev.item_for_n(short, n).await? else { return Ok(None) };
    let item = match ctx.store().item(ctx.aid(), item_id).await {
        Ok(i) if i.folder_id == folder.id => i,
        _ => return Ok(None),
    };
    let raw = ctx.store().item_content(&item).await.unwrap_or_default();
    Ok(Some((item, raw)))
}

/// Splits `<short>:<n>:<idx>`.
fn parse_file_ref(r: &str) -> Option<(String, i64, usize)> {
    let dec = r.replace("%3a", ":").replace("%3A", ":");
    let mut it = dec.rsplitn(3, ':');
    let idx = it.next()?.parse().ok()?;
    let n = it.next()?.parse().ok()?;
    Some((it.next()?.to_owned(), n, idx))
}

/// The file of a calendar attachment reference.
async fn calendar_attachment(ctx: &Ctx, r: &calatt::Reference) -> Option<(String, String, Vec<u8>)> {
    let item = ctx.store().item(ctx.aid(), r.item_id).await.ok()?;
    if !item.item_class.starts_with("IPM.Appointment") {
        return None;
    }
    calatt::attachment_of(&ex_pim::CalendarItem::from_props(&item.props), r)
}

async fn fetch_attachment(ctx: &Ctx, file_ref: &str) -> Result<Option<(String, String, Vec<u8>)>, Fail> {
    let Some((short, n, idx)) = parse_file_ref(file_ref) else { return Ok(None) };
    let Some((_, raw)) = mime_of(ctx, &short, n).await? else { return Ok(None) };
    Ok(email::attachment_bytes(&raw, idx))
}

pub async fn item_operations(ctx: &Ctx, body: Option<Element>) -> Res {
    let root = match take_root(body, io::ITEM_OPERATIONS, || status_only(io::ITEM_OPERATIONS, io::STATUS, 2)) {
        Ok(r) => r,
        Err(res) => return res,
    };
    // The schema wants at least one operation.
    if root.children.is_empty() {
        return Ok(status_only(io::ITEM_OPERATIONS, io::STATUS, 2));
    }
    // More operations than MaxRetrievedItems (100) is status 11
    // without a Response.
    if root.children.len() > 100 {
        return Ok(finish(ctx, Element::new(io::ITEM_OPERATIONS).with(Element::text(io::STATUS, 11)), Vec::new()));
    }
    // itemoperations-request.xsd: a Fetch names its Store.
    if root.find_all(io::FETCH).any(|f| !f.has(io::STORE)) {
        return Ok(status_only(io::ITEM_OPERATIONS, io::STATUS, 2));
    }
    // Live: a Move that breaks the schema fails the whole command with status 2.
    if root.find_all(io::MOVE).any(|m| !move_schema_ok(m)) {
        return Ok(status_only(io::ITEM_OPERATIONS, io::STATUS, 2));
    }
    // Live: a Fetch whose Options break the schema fails the whole command with status 2; a Schema that lists one
    // property twice is a server error (the dictionary Add of MailboxSchemaOptionsParser.ParseSchemaTags), 110.
    for f in root.find_all(io::FETCH) {
        if let Err(status) = fetch_options_ok(f) {
            return Ok(status_only(io::ITEM_OPERATIONS, io::STATUS, status));
        }
    }
    let mut resp = Element::new(io::RESPONSE);
    // The attachment contents of a multipart answer, numbered from 1 (part 0 is the WBXML document).
    let mut parts: Vec<Vec<u8>> = Vec::new();
    for op in &root.children {
        match op.tag {
            t if t == io::FETCH => resp.push(fetch(ctx, op, &mut parts).await?),
            t if t == io::EMPTY_FOLDER_CONTENTS => resp.push(empty_folder(ctx, op).await?),
            t if t == io::MOVE => resp.push(move_conversation(ctx, op).await?),
            t if t == io::RUN_RULE => return Err(Fail::new(axum::http::StatusCode::OK, 2)),
            _ => {}
        }
    }
    let mut out = Element::new(io::ITEM_OPERATIONS).with(Element::text(io::STATUS, 1));
    if !resp.children.is_empty() {
        out.push(resp);
    }
    Ok(finish(ctx, out, parts))
}

/// The answer: the WBXML document, or with `MS-ASAcceptMultiPart: T` the multipart form - the part count, an
/// (offset, length) pair per part (all little-endian 32-bit), then the parts; part 0 is the document.
fn finish(ctx: &Ctx, doc: Element, parts: Vec<Vec<u8>>) -> Reply {
    if !ctx.accept_multipart {
        return Reply::Xml(doc);
    }
    let mut all = vec![ex_wbxml::encode(&doc)];
    all.extend(parts);
    let mut out = Vec::new();
    out.extend_from_slice(&(all.len() as u32).to_le_bytes());
    let mut offset = 4 + all.len() * 8;
    for p in &all {
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        out.extend_from_slice(&(p.len() as u32).to_le_bytes());
        offset += p.len();
    }
    for p in all {
        out.extend_from_slice(&p);
    }
    Reply::Binary(out, "application/vnd.ms-sync.multipart".to_owned())
}

// Itemoperations-request.xsd (Fetch/Options) and MailboxSchemaOptionsParser. Options may appear once and
// holds Schema, Range, UserName, Password, MIMESupport (0-2), BodyPreference (Type 1-4, TruncationSize unsigned),
// BodyPartPreference or RightsManagementSupport; a Schema is not empty and lists email, airsyncbase, calendar,
// contacts or contacts2 properties (lab: anything else is status 2).
fn fetch_options_ok(f: &Element) -> Result<(), i64> {
    use ex_wbxml::tags::rightsmanagement::RIGHTS_MANAGEMENT_SUPPORT;
    if f.find_all(io::OPTIONS).count() > 1 {
        return Err(2);
    }
    let Some(o) = f.find(io::OPTIONS) else { return Ok(()) };
    let mut duplicate = false;
    for c in &o.children {
        let ok = match c.tag {
            t if t == io::SCHEMA => {
                let mut seen: Vec<ex_wbxml::Tag> = Vec::new();
                !c.children.is_empty()
                    && c.children.iter().all(|e| {
                        duplicate |= seen.contains(&e.tag);
                        seen.push(e.tag);
                        matches!(e.tag.namespace(), Some("Email:" | "AirSyncBase:" | "Calendar:" | "Contacts:" | "Contacts2:"))
                    })
            }
            t if t == io::RANGE => crate::util::dotnet_range(c.as_str().unwrap_or("")) != Err(crate::util::RangeError::Schema),
            t if t == io::USER_NAME || t == io::PASSWORD => true,
            t if t == a::MIME_SUPPORT => matches!(c.as_str().unwrap_or(""), "0" | "1" | "2"),
            t if t == ab::BODY_PREFERENCE => {
                let typ_ok = c.as_str().is_none() && c.find(ab::TYPE).and_then(|t| t.as_str()).is_some_and(|v| matches!(v, "1" | "2" | "3" | "4"));
                typ_ok
                    && c.children.iter().all(|e| match e.tag {
                        t if t == ab::TYPE => true,
                        t if t == ab::TRUNCATION_SIZE => e.as_str().is_some_and(|v| v.parse::<u32>().is_ok()),
                        t if t == ab::ALL_OR_NONE => matches!(e.as_str().unwrap_or(""), "0" | "1"),
                        t if t == ab::PREVIEW => e.as_str().is_some_and(|v| v.parse::<u32>().is_ok_and(|n| n <= 255)),
                        _ => false,
                    })
            }
            t if t == ab::BODY_PART_PREFERENCE => true,
            t if t == RIGHTS_MANAGEMENT_SUPPORT => true,
            _ => false,
        };
        if !ok {
            return Err(2);
        }
    }
    if duplicate { Err(110) } else { Ok(()) }
}

// Itemoperations-request.xsd (Move is an `all` of ConversationId, DstFldId and Options/MoveAlways).
fn move_schema_ok(m: &Element) -> bool {
    let mut seen = Vec::new();
    for c in &m.children {
        if seen.contains(&c.tag) {
            return false;
        }
        seen.push(c.tag);
        let ok = match c.tag {
            t if t == io::CONVERSATION_ID => true,
            t if t == io::DST_FLD_ID => (1..=64).contains(&c.as_str().map_or(0, |s| s.chars().count())),
            t if t == io::OPTIONS => {
                let mut inner = Vec::new();
                c.children.iter().all(|o| {
                    let fresh = !inner.contains(&o.tag);
                    inner.push(o.tag);
                    o.tag == io::MOVE_ALWAYS && fresh
                })
            }
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    seen.contains(&io::CONVERSATION_ID) && seen.contains(&io::DST_FLD_ID)
}

/// `Move`: all the messages of a conversation go to a mail folder.
// The conversation is the one `Email2:ConversationId`
// names (here the hash of the normalised subject); `MoveAlways` would also add an inbox rule, which is not kept
// (TODO(live): the rule and the partial-success status 17).
async fn move_conversation(ctx: &Ctx, op: &Element) -> Result<Element, Fail> {
    let mut conversation: Option<Vec<u8>> = None;
    let mut echoed: Option<Vec<u8>> = None;
    let mut dst: Option<String> = None;
    let reply = |status: i64, id: &Option<Vec<u8>>, echo: &Option<Vec<u8>>| {
        let blob = id.clone().or_else(|| echo.clone());
        Element::new(io::MOVE).with(Element::text(io::STATUS, status)).with(match blob {
            Some(b) => Element::opaque(io::CONVERSATION_ID, b),
            None => Element::new(io::CONVERSATION_ID),
        })
    };
    // Parsing: any unknown child is status 2 (Sync_ProtocolVersionMismatch).
    let mut bad_id = false;
    for c in &op.children {
        match c.tag {
            t if t == io::CONVERSATION_ID => match c.bytes().filter(|b| !b.is_empty()) {
                Some(b) => {
                    echoed = Some(b.to_vec());
                    // ConversationId.Create: a blob of the wrong size is corrupt data (status 6).
                    if b.len() == 16 {
                        conversation = Some(b.to_vec());
                    } else {
                        bad_id = true;
                    }
                }
                None => return Ok(reply(2, &None, &None)),
            },
            t if t == io::DST_FLD_ID => dst = Some(c.as_str().unwrap_or("").to_owned()),
            t if t == io::OPTIONS => {
                for o in &c.children {
                    let ok = o.tag == io::MOVE_ALWAYS && matches!(o.as_str().unwrap_or(""), "" | "0" | "1");
                    if !ok {
                        return Ok(reply(2, &conversation, &echoed));
                    }
                }
            }
            _ => return Ok(reply(2, &conversation, &echoed)),
        }
    }
    if bad_id {
        return Ok(reply(6, &None, &echoed));
    }
    let (Some(conv), Some(dst)) = (conversation, dst.filter(|d| !d.is_empty())) else { return Ok(reply(2, &None, &echoed)) };
    let conv = Some(conv);
    if ctx.quarantined {
        return Ok(reply(QUARANTINED, &conv, &echoed));
    }
    let Some(folder) = folders::resolve(ctx, &dst).await? else { return Ok(reply(6, &conv, &echoed)) };
    // Live: any folder of the mailbox takes the conversation (a Calendar destination too: status 1).
    let want = conv.as_deref().unwrap_or_default();
    for f in ctx.store().folders(ctx.aid()).await? {
        if f.id == folder.id || f.deleted || f.hidden {
            continue;
        }
        for item in ctx.store().items(ctx.aid(), f.id).await? {
            let mail = !matches!(item.item_class.to_ascii_lowercase().as_str(), c if c.starts_with("ipm.appointment") || c.starts_with("ipm.contact") || c.starts_with("ipm.task") || c.starts_with("ipm.stickynote"));
            if mail && email::conversation_id(&item) == want {
                ctx.store().move_item(ctx.aid(), item.id, folder.id).await?;
            }
        }
    }
    Ok(reply(1, &conv, &echoed))
}

async fn fetch(ctx: &Ctx, f: &Element, parts: &mut Vec<Vec<u8>>) -> Result<Element, Fail> {
    let fail = |n: i64| Element::new(io::FETCH).with(Element::text(io::STATUS, n));
    let store = f.text_of(io::STORE).unwrap_or("");
    if store.eq_ignore_ascii_case("documentlibrary") {
        // A Fetch without LinkId is status 2. Links
        // (SharePoint, UNC) are not served by this server.
        if let Some(link) = f.text_of(ex_wbxml::tags::documentlibrary::LINK_ID).filter(|l| ctx.quarantined && !l.is_empty()) {
            return Ok(fail(QUARANTINED).with(Element::text(ex_wbxml::tags::documentlibrary::LINK_ID, link)));
        }
        return Ok(fail(if f.has(ex_wbxml::tags::documentlibrary::LINK_ID) { 9 } else { 2 }));
    }
    if !store.eq_ignore_ascii_case("mailbox") {
        return Ok(fail(9));
    }
    let mut opts = f.find(io::OPTIONS).map(Options::parse).unwrap_or_default();
    opts.fetch = true;

    if let Some(fr) = f.text_of(ab::FILE_REFERENCE) {
        // A malformed reference is 15, a missing attachment 6,
        // a range that does not fit 8, an empty attachment 10. Every error repeats the reference.
        let fail = |n: i64| fail(n).with(Element::text(ab::FILE_REFERENCE, fr));
        // The children are read in order: only
        // FileReference, Options and Store, and in Options only Range and RightsManagementSupport (0 or 1) are known,
        // everything else is status 2. The error answer repeats the reference only when it came before the bad child.
        let mut range = None;
        let mut seen_ref = false;
        for c in &f.children {
            let seen = seen_ref;
            let fail_so_far = |n: i64| if seen { fail(n) } else { Element::new(io::FETCH).with(Element::text(io::STATUS, n)) };
            match c.tag {
                t if t == ab::FILE_REFERENCE => seen_ref = true,
                t if t == io::STORE => {}
                t if t == io::OPTIONS => {
                    for o in &c.children {
                        match o.tag {
                            t if t == io::RANGE => match crate::util::dotnet_range(o.as_str().unwrap_or("")) {
                                Ok((s, e)) if s <= e => range = Some((i64::from(s), i64::from(e))),
                                // MinMoreThanMaxInAttachmentFetch: ObjectNotFound.
                                Ok(_) => return Ok(fail_so_far(8)),
                                Err(crate::util::RangeError::Overflow) => return Err(Fail::SERVER_ERROR),
                                Err(crate::util::RangeError::Schema) => return Ok(fail_so_far(2)),
                            },
                            t if t == ex_wbxml::tags::rightsmanagement::RIGHTS_MANAGEMENT_SUPPORT && matches!(o.as_str(), Some("0" | "1")) => {}
                            _ => return Ok(fail_so_far(2)),
                        }
                    }
                }
                _ => return Ok(fail_so_far(2)),
            }
        }
        if ctx.quarantined {
            return Ok(fail(QUARANTINED));
        }
        if !ATTACHMENT_POLICY.enabled {
            return Err(Fail::new(axum::http::StatusCode::FORBIDDEN, 130));
        }
        // FileReference starts with `HttpUtility.UrlEncode("16:E:")` (`16%3aE%3a`, case sensitive). Its reference is
        // `16:E:<event id>:<attachment id>` (AttachmentHelper.TryDecodeV16EntityFileReference); one that does not decode
        // is Sync_TooManyFolders (15), an event or attachment that is not there Sync_ClientServerConversion (6).
        let entity = if ctx.version >= 160 && fr.starts_with("16%3aE%3a") {
            match calatt::parse_reference(fr) {
                Err(true) => return Ok(fail(15)),
                Err(false) => return Ok(fail(6)),
                Ok(r) => Some(r),
            }
        } else {
            None
        };
        if entity.is_none() && parse_file_ref(fr).is_none() {
            return Ok(fail(15));
        }
        let found = match &entity {
            Some(r) => calendar_attachment(ctx, r).await,
            None => fetch_attachment(ctx, fr).await?,
        };
        let Some((_name, ctype, data)) = found else {
            return Ok(fail(6));
        };
        let total = data.len();
        // An attachment over the policy's MaxAttachmentSize is
        // DataTooLargeException (status 11).
        if ATTACHMENT_POLICY.max_size.is_some_and(|m| total as u64 > m) {
            return Ok(fail(11));
        }
        if total == 0 {
            return Ok(fail(10));
        }
        let mut props = Element::new(io::PROPERTIES);
        let data = match range {
            Some((s, e)) => {
                // A start past the end is ArgumentOutOfRange (8), a count above
                // MaxDocumentDataSize DataTooLarge (11); without a Range the whole attachment is the count.
                if s as usize >= total {
                    return Ok(fail(8));
                }
                if e - s + 1 > MAX_DOCUMENT_DATA_SIZE {
                    return Ok(fail(11));
                }
                let (s, e) = (s as usize, (e as usize).min(total - 1));
                props.push(Element::text(io::RANGE, format!("{s}-{e}")));
                props.push(Element::text(io::TOTAL, total));
                data[s..=e].to_vec()
            }
            None if total as i64 > MAX_DOCUMENT_DATA_SIZE => return Ok(fail(11)),
            None => data,
        };
        props.push(Element::text(ab::CONTENT_TYPE, ctype));
        if ctx.accept_multipart {
            parts.push(data);
            props.push(Element::text(io::PART, parts.len()));
        } else {
            // an inline string, not OPAQUE.
            props.push(Element::text(io::DATA, { use base64::Engine as _; base64::engine::general_purpose::STANDARD.encode(&data) }));
        }
        return Ok(Element::new(io::FETCH)
            .with(Element::text(io::STATUS, 1))
            .with(Element::text(ab::FILE_REFERENCE, fr))
            .with(props));
    }

    // The children are read in order and the first error ends the
    // parse; every error answer repeats the LongId, CollectionId and ServerId read up to that point, in that order.
    let mut long_id: Option<&str> = None;
    let mut cid: Option<&str> = None;
    let mut sid: Option<&str> = None;
    let mut remove_rm = false;
    let echo_with = |n: i64, long_id: Option<&str>, cid: Option<&str>, sid: Option<&str>| {
        let mut e = fail(n);
        if let Some(l) = long_id.filter(|l| !l.is_empty()) {
            e.push(Element::text(ex_wbxml::tags::search::LONG_ID, l));
        }
        if let Some(c) = cid.filter(|c| !c.is_empty()) {
            e.push(Element::text(a::COLLECTION_ID, c));
        }
        if let Some(s) = sid.filter(|s| !s.is_empty()) {
            e.push(Element::text(a::SERVER_ID, s));
        }
        e
    };
    for c in &f.children {
        match c.tag {
            t if t == ex_wbxml::tags::search::LONG_ID => long_id = Some(c.as_str().unwrap_or("")),
            t if t == a::SERVER_ID => sid = Some(c.as_str().unwrap_or("")),
            t if t == a::COLLECTION_ID => cid = Some(c.as_str().unwrap_or("")),
            // The same body type twice is a protocol error,
            // which ParseOptions turns into status 2 for this Fetch (lab).
            t if t == io::OPTIONS => {
                let types: Vec<_> = c.find_all(ab::BODY_PREFERENCE).filter_map(|p| p.text_of(ab::TYPE)).collect();
                if types.iter().enumerate().any(|(i, t)| types[..i].contains(t)) {
                    return Ok(echo_with(2, long_id, cid, sid));
                }
            }
            t if t == io::STORE => {}
            t if t == ex_wbxml::tags::rightsmanagement::REMOVE_RIGHTS_MANAGEMENT_PROTECTION => match c.as_str().unwrap_or("") {
                "" | "1" => remove_rm = true,
                "0" => remove_rm = false,
                // AirSyncPermanentException(logEvent) is HTTP 500 / ServerError: the whole command fails.
                _ => return Err(Fail::SERVER_ERROR),
            },
            _ => return Ok(echo_with(2, long_id, cid, sid)),
        }
    }
    let echo = |n: i64| echo_with(n, long_id, cid, sid);
    let ids_ok = match long_id {
        Some(_) => cid.is_none() && sid.is_none(),
        None => cid.is_some_and(|c| !c.is_empty()) && sid.is_some_and(|s| !s.is_empty()),
    };
    let rm_support = f.find(io::OPTIONS).and_then(|o| o.text_of(ex_wbxml::tags::rightsmanagement::RIGHTS_MANAGEMENT_SUPPORT)) == Some("1");
    if !ids_ok || (remove_rm && !rm_support) {
        return Ok(echo(2));
    }
    // A search result is fetched by its `LongId` (collection and item in one value).
    let long = match long_id {
        Some(l) => match crate::search::parse_long_id(l) {
            Some(v) => Some(v),
            // FormatException (Sync_ProtocolVersionMismatch, 2), one that is but names no object CorruptData (6).
            None if l.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_')) => return Ok(echo(6)),
            None => return Ok(echo(2)),
        },
        None => None,
    };
    let long_sid = long.as_ref().map(|(c, n)| format!("{c}:{n}"));
    let (cid, sid) = match (&long, &long_sid) {
        (Some((c, _)), Some(s)) => (c.as_str(), s.as_str()),
        _ => (cid.unwrap_or(""), sid.unwrap_or("")),
    };
    let fail = &echo;
    // A 16.1 self-contained ServerId needs no sync state, so the
    // CollectionId may be unknown or another folder's.
    let Some(crate::serverid::Found { item, folder, short: item_short }) = crate::serverid::find_item(ctx, cid, sid).await? else {
        return Ok(fail(6));
    };
    if ctx.quarantined && ctx.dev.abq_item().await? != Some(item.id) {
        return Ok(fail(QUARANTINED));
    }
    let n = ctx.dev.ensure_n(&item_short, item.id, ctx.version).await?;
    // The user is not IrmEnabled (this server has no
    // rights management): IRM_FeatureDisabled.
    if remove_rm {
        return Ok(fail(168));
    }
    let class = Class::of(&folder);
    let mut data = match class {
        Class::Email => {
            let raw = ctx.store().item_content(&item).await.unwrap_or_default();
            let names = email::directory_names(ctx, &raw).await;
            email::app_data_with_verb(&item, &raw, &opts, &item_short, n, ctx.version, true, email::last_verb_of(ctx, &item).await, email::flag_of(ctx, &item).await, &names, Some(ctx.account.primary_address.as_str()))
        }
        other => {
            let modified = if other == Class::Notes { pim::modified_time(ctx.store(), ctx.aid(), &item).await } else { item.received_at };
            pim::to_app_data_with(other, &item, opts.prefs.iter().any(|p| p.typ == 2), Some(&opts), ctx.version, Some((&ctx.account.display_name, &ctx.account.primary_address)), modified)
        }
    };
    // A
    // non-empty `Schema` in the Options keeps only the properties whose first tag (namespace + name) it lists; an
    // empty one filters nothing. Body, Attachments and the like are properties too and need to be listed.
    // (Several Schema elements add up.)
    let wanted: Vec<_> = f.find(io::OPTIONS).map(|o| o.find_all(io::SCHEMA).flat_map(|s| s.children.iter().map(|t| t.tag)).collect()).unwrap_or_default();
    if !wanted.is_empty() {
        data.children.retain(|c| wanted.contains(&c.tag));
    }
    // ServerId, Class, Properties.
    let mut out = Element::new(io::FETCH).with(Element::text(io::STATUS, 1));
    match long_id {
        Some(l) => out.push(Element::text(ex_wbxml::tags::search::LONG_ID, l)),
        None => {
            out.push(Element::text(a::COLLECTION_ID, cid));
            out.push(Element::text(a::SERVER_ID, sid));
        }
    }
    if ctx.accept_multipart
        && let Some(body) = data.children.iter_mut().find(|c| c.tag == ab::BODY)
        && let Some(slot) = body.children.iter().position(|c| c.tag == ab::DATA)
        && let Some(bytes) = body.children[slot].bytes().filter(|b| !b.is_empty()).map(<[u8]>::to_vec)
    {
        parts.push(bytes);
        body.children[slot] = Element::text(io::PART, parts.len());
    }
    Ok(out.with(Element::text(a::CLASS, class.name())).with(Element::new(io::PROPERTIES).with_all(data.children)))
}

async fn empty_folder(ctx: &Ctx, e: &Element) -> Result<Element, Fail> {
    let mut cid: Option<&str> = None;
    let mut delete_sub = false;
    let mut bad = false;
    for c in &e.children {
        match c.tag {
            t if t == a::COLLECTION_ID => cid = Some(c.as_str().unwrap_or("")),
            t if t == io::OPTIONS && c.children.len() == 1 && c.children[0].tag == io::DELETE_SUB_FOLDERS && c.children[0].children.is_empty() => delete_sub = true,
            _ => {
                bad = true;
                break;
            }
        }
    }
    let reply = |status: i64| {
        let mut r = Element::new(io::EMPTY_FOLDER_CONTENTS).with(Element::text(io::STATUS, status));
        if let Some(c) = cid.filter(|c| !c.is_empty()) {
            r.push(Element::text(a::COLLECTION_ID, c));
        }
        r
    };
    let Some(id) = cid.filter(|_| !bad) else { return Ok(reply(2)) };
    if ctx.quarantined {
        return Ok(reply(QUARANTINED));
    }
    // An id that names no folder of this device is 6 (FolderNotFound / InvalidIDs / ObjectNotFound).
    let Some(folder) = folders::resolve(ctx, id).await? else {
        return Ok(reply(6));
    };
    let (mut done, mut failed) = (0usize, 0usize);
    for item in ctx.store().items(ctx.aid(), folder.id).await? {
        match ctx.store().delete_item(ctx.aid(), item.id).await {
            Ok(()) => done += 1,
            Err(e) => {
                tracing::warn!(error = %e, "EmptyFolderContents: item not deleted");
                failed += 1;
            }
        }
    }
    if delete_sub {
        for sub in ctx.store().folders(ctx.aid()).await?.into_iter().filter(|f| f.parent_id == Some(folder.id) && !f.hidden) {
            // A well-known folder is not a "subfolder" that can be removed.
            if sub.role().is_some() {
                continue;
            }
            match ctx.store().delete_folder(ctx.aid(), sub.id).await {
                Ok(()) => done += 1,
                Err(e) => {
                    tracing::warn!(error = %e, "EmptyFolderContents: folder not deleted");
                    failed += 1;
                }
            }
        }
    }
    Ok(reply(match (done, failed) {
        (_, 0) => 1,
        (0, _) => 3,
        _ => 17,
    }))
}

/// EAS 2.5-12.1: `Cmd=GetAttachment&AttachmentName=<FileReference>`.
pub async fn get_attachment(ctx: &Ctx) -> Res {
    let Some(fr) = ctx.query.attachment_name.as_deref() else {
        return Err(Fail::BAD_REQUEST);
    };
    match fetch_attachment(ctx, fr).await? {
        Some((_, ctype, data)) => Ok(Reply::Binary(data, ctype)),
        None => Err(Fail::SERVER_ERROR),
    }
}
