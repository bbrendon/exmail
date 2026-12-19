//! The `Find` command (EAS 16.1): instant search over mail (`MailBoxSearchCriterion`) and the GAL.

use crate::{
    Class, Ctx, Fail, Reply, Res,
    email::{self, display_names, format_addresses},
    misc::gal_matches,
    search::{self, Status},
    take_root,
};
use ex_store::Flags;
use ex_wbxml::{
    Element,
    tags::{airsync as a, email as em, email2 as em2, find as fi, gal, itemoperations as io},
};
use mail_parser::MessageParser;

/// Only a `Find/Status`.
fn find_status(n: i64) -> Reply {
    Reply::Xml(Element::new(fi::FIND).with(Element::text(fi::STATUS, n)))
}

/// `<min>-<max>` as `Range` carries it. The original parses with int.Parse without a guard.
fn parse_range(s: &str) -> Option<(usize, usize)> {
    let (lo, hi) = s.split_once('-')?;
    Some((lo.trim().parse().ok()?, hi.trim().parse().ok()?))
}

pub async fn find(ctx: &Ctx, body: Option<Element>) -> Res {
    let root = match take_root(body, fi::FIND, || find_status(2)) {
        Ok(r) => r,
        Err(res) => return res,
    };
    // Live: Find is answered from 16.1 only (12.1, 14.1 and 16.0 get Status 2), and a SearchId that is no GUID
    // is Status 2 for the GAL criterion as well.
    let guid_ok = root.text_of(fi::SEARCH_ID).is_some_and(|g| {
        let g = g.trim().trim_matches(['{', '}']);
        g.len() == 36 && g.char_indices().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() })
    });
    if ctx.version < 161 || !guid_ok {
        return Ok(find_status(2));
    }
    let Some(exec) = root.find(fi::EXECUTE_SEARCH) else { return Ok(find_status(5)) };
    if let Some(m) = exec.find(fi::MAIL_BOX_SEARCH_CRITERION) {
        return Ok(match mailbox(ctx, m).await {
            Ok(r) => r,
            Err(Ok(s)) => find_status(s.0),
            Err(Err(f)) => return Err(f),
        });
    }
    if let Some(g) = exec.find(fi::GAL_SEARCH_CRITERION) {
        return gal_search(ctx, g).await;
    }
    Ok(find_status(5))
}

type MbxErr = Result<Status, Fail>;

async fn mailbox(ctx: &Ctx, m: &Element) -> Result<Reply, MbxErr> {
    let fail = |n: i64| Err(Ok(Status(n)));
    // The folder id mapping must exist (a FolderSync has run), else Sync_InvalidSyncKey.
    if ctx.dev.device().await.map_err(|e| Err(e.into()))?.hier_key == 0 {
        return fail(3);
    }
    let opts = m.find(fi::OPTIONS);
    let (offset, count) = match opts.and_then(|o| o.text_of(fi::RANGE)) {
        Some(r) => match parse_range(r) {
            Some((lo, hi)) => (lo, hi.saturating_sub(lo)),
            None => return Err(Err(Fail::SERVER_ERROR)),
        },
        None => (0, search::MAX_RESULTS),
    };
    let deep = opts.is_some_and(|o| o.has(fi::DEEP_TRAVERSAL));
    let Some(q) = m.find(fi::QUERY) else { return Err(Err(Fail::SERVER_ERROR)) };
    if !q.text_of(a::CLASS).is_some_and(|c| c.eq_ignore_ascii_case("Email")) {
        return fail(2);
    }
    let collections: Vec<String> = q.text_of(a::COLLECTION_ID).filter(|c| !c.is_empty()).map(|c| vec![c.to_owned()]).unwrap_or_default();
    // An unknown collection is Sync_InvalidSyncKey; no collection
    // searches the whole mailbox; DeepTraversal adds the subfolders (a tree of more than 255 folders searches the
    // whole mailbox instead).
    let folders = if collections.is_empty() {
        search::scope_folders(ctx, &[], true).await
    } else {
        search::scope_folders(ctx, &collections, deep).await.map(|f| if f.len() > 255 { Vec::new() } else { f })
    };
    let mut folders = match folders {
        Ok(f) => f,
        Err(Ok(_)) => return fail(3),
        Err(Err(f)) => return Err(Err(f)),
    };
    if !collections.is_empty() && folders.is_empty() {
        folders = match search::scope_folders(ctx, &[], true).await {
            Ok(f) => f,
            Err(e) => return Err(e),
        };
    }
    let text = q.text_of(fi::FREE_TEXT).unwrap_or("");
    if text.is_empty() {
        return fail(2);
    }
    let hits = search::run(ctx, &folders, &[Class::Email], Some(text), usize::MAX).await.map_err(Err)?;
    let total = hits.len();
    let page = hits.iter().skip(offset).take(count);

    let mut resp = Element::new(fi::RESPONSE).with(Element::text(io::STORE, "Mailbox")).with(Element::text(fi::STATUS, 1));
    let mut n_rows = 0;
    for h in page {
        let Some(short) = ctx.dev.short_for_folder(h.folder.id).await.map_err(|e| Err(e.into()))? else {
            return fail(3);
        };
        let raw = ctx.store().item_content(&h.item).await.unwrap_or_default();
        let mut p = Element::new(fi::PROPERTIES);
        let msg = MessageParser::new().parse(&raw);
        let subject = msg.as_ref().and_then(|m| m.subject()).unwrap_or(&h.item.subject).to_owned();
        if !subject.trim().is_empty() {
            p.push(Element::text(em::SUBJECT, subject));
        }
        p.push(Element::text(em::DATE_RECEIVED, crate::email_date(h.item.received_at)));
        let names = email::directory_names(ctx, &raw).await;
        if let Some(m) = &msg {
            if let Some(v) = display_names(m.to(), &names) {
                p.push(Element::text(em::DISPLAY_TO, v));
            }
            if let Some(v) = display_names(m.cc(), &names) {
                p.push(Element::text(fi::DISPLAY_CC, v));
            }
            if let Some(v) = display_names(m.bcc(), &names) {
                p.push(Element::text(fi::DISPLAY_BCC, v));
            }
            p.push(Element::text(em::IMPORTANCE, email::importance(m)));
        } else {
            p.push(Element::text(em::IMPORTANCE, 1));
        }
        p.push(Element::text(em::READ, i32::from(h.item.flags.contains(Flags::SEEN))));
        p.push(Element::text(em2::IS_DRAFT, i32::from(h.item.flags.contains(Flags::DRAFT))));
        if let Some(m) = &msg {
            let body = m.body_text(0).map(|t| t.split_whitespace().collect::<Vec<_>>().join(" ")).unwrap_or_default();
            if !body.is_empty() {
                p.push(Element::text(fi::PREVIEW, body.chars().take(255).collect::<String>()));
            }
            p.push(Element::text(fi::HAS_ATTACHMENTS, i32::from(m.attachments().next().is_some())));
            if let Some(v) = format_addresses(m.from(), &names) {
                p.push(Element::text(em::FROM, v));
            }
        }
        resp.push(
            Element::new(fi::RESULT)
                .with(Element::text(a::CLASS, "Email"))
                // Live: the ServerId is empty (the original does not add the item to the id map).
                .with(Element::text(a::SERVER_ID, ""))
                .with(Element::text(a::COLLECTION_ID, &short))
                .with(p),
        );
        n_rows += 1;
    }
    if n_rows != 0 {
        resp.push(Element::text(fi::RANGE, format!("{offset}-{}", offset + n_rows - 1)));
        resp.push(Element::text(fi::TOTAL, total));
    }
    Ok(Reply::Xml(Element::new(fi::FIND).with(Element::text(fi::STATUS, 1)).with(resp)))
}

async fn gal_search(ctx: &Ctx, g: &Element) -> Res {
    let (min, max) = match g.find(fi::OPTIONS).and_then(|o| o.text_of(fi::RANGE)).filter(|r| !r.is_empty()) {
        Some(r) => match parse_range(r) {
            Some(v) => v,
            None => return Err(Fail::SERVER_ERROR),
        },
        None => (0, 100),
    };
    let query = g.text_of(fi::QUERY).unwrap_or("").trim();
    let mut resp = Element::new(fi::RESPONSE).with(Element::text(fi::STATUS, 1));
    // Ranges past MaxGALSearchResults and strings shorter than
    // MinGALSearchLength (4, except for a first character of the "other letter" category) give no results.
    let first = query.chars().next();
    let short_ok = query.chars().count() >= 4 || first.is_some_and(|c| c.is_alphabetic() && !c.is_lowercase() && !c.is_uppercase());
    let hits = if min >= 100 || query.is_empty() || !short_ok { Vec::new() } else { gal_matches(ctx, query).await? };
    let mut hits = hits;
    hits.sort_by_key(|a| a.display_name.to_lowercase());
    hits.truncate(100);
    let total = hits.len();
    let page: Vec<_> = hits.iter().skip(min).take(max.saturating_sub(min) + 1).collect();
    for a in &page {
        let alias = a.primary_address.split('@').next().unwrap_or("");
        resp.push(
            Element::new(fi::RESULT).with(
                Element::new(fi::PROPERTIES)
                    .with(Element::text(gal::DISPLAY_NAME, &a.display_name))
                    .with(Element::text(gal::ALIAS, alias))
                    .with(Element::text(gal::EMAIL_ADDRESS, &a.primary_address)),
            ),
        );
    }
    if page.is_empty() {
        resp.push(Element::new(fi::RESULT));
    } else {
        resp.push(Element::text(fi::RANGE, format!("{min}-{}", min + page.len() - 1)));
        resp.push(Element::text(fi::TOTAL, total));
    }
    Ok(Reply::Xml(Element::new(fi::FIND).with(Element::text(fi::STATUS, 1)).with(resp)))
}
