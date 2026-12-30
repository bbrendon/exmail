//! The search calls of Outlook's search box: `StartSearchSession`, `GetSearchSuggestions`, `ExecuteSearch` and
//! `EndSearchSession`. Classic Outlook sends its searches here (it calls that server-assisted search); without them the
//! search of a cached mailbox finds nothing on the server.
//!
//! The answers are single messages, not a `ResponseMessages` list, and their elements have no prefix: Outlook's reader of
//! ExecuteSearch compares the names as written, so `m:SearchResults` would not be found.

use crate::{
    Ctx, access,
    error::{EwsError, R},
    ids, kql,
    mime::{self, MimeDoc, Person},
    render::{self, ItemKind},
    xml::{NS_M, NS_T, Node, Out},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use chrono::{DateTime, Utc};
use ex_rules::ids::{LongTermId, MailboxIdentity, fid_for_folder_row, folder_from_fid, mid_for_item_row};
use ex_rules::props::PropValue;
use ex_store::{Flags, Folder, FolderRole, Item};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

const MAX_FIRST_PAGE: usize = 25;
const MAX_NORMAL_PAGE: usize = 200;
const MAX_ROW_OFFSET: usize = 1000;
const MAX_PREVIEW: usize = 255;
const MAX_REFINERS: usize = 20;
const MAX_RESULTS_HINT: usize = 1000;

/// Longest a search looks at messages; it then answers what it found. Outlook waits five seconds.
const TIME_BUDGET: Duration = Duration::from_millis(3500);
/// Rows read at a time.
const SCAN_PAGE: usize = 200;
/// Messages looked at between two chances for other work.
const YIELD_EVERY: usize = 32;

fn invalid(text: String) -> EwsError {
    EwsError::msg("ErrorInvalidArgument", text)
}

/// `<op>Response`, the one message of the answer.
fn reply(op: &str, body: R<Option<String>>) -> R<String> {
    let name = format!("{op}Response");
    let mut o = Out::new();
    match body {
        Ok(content) => {
            o.start(&name, &[("ResponseClass", "Success"), ("xmlns", NS_M)]);
            o.el("ResponseCode", "NoError");
            if let Some(c) = content {
                o.raw(&c);
            }
        }
        Err(e) => {
            tracing::debug!(op, code = e.code, message = %e.message, "search refused");
            o.start(&name, &[("ResponseClass", "Error"), ("xmlns", NS_M)]);
            o.el("MessageText", &e.message);
            o.el("ResponseCode", e.code);
            o.el("DescriptiveLinkKey", "0");
        }
    }
    o.end(&name);
    Ok(o.finish())
}

/// The members of a flags value (`Keywords People`), without `None`.
fn flags_of(op: &Node, name: &str) -> Vec<String> {
    op.m(name).map(|n| n.trimmed().split([' ', ',']).filter(|s| !s.is_empty() && *s != "None").map(str::to_owned).collect()).unwrap_or_default()
}

fn text_of<'a>(op: &'a Node, name: &str) -> Option<&'a str> {
    op.m(name).map(Node::trimmed).filter(|t| !t.is_empty())
}

fn int_of(op: &Node, name: &str, default: i64) -> R<i64> {
    text_of(op, name).map_or(Ok(default), |t| t.parse().map_err(|_| EwsError::new("ErrorInvalidRequest")))
}

fn bool_of(op: &Node, name: &str) -> bool {
    text_of(op, name).and_then(crate::xml::parse_bool).unwrap_or(false)
}

fn check_session(op: &Node) -> R<()> {
    let id = text_of(op, "SearchSessionId").and_then(|t| uuid::Uuid::parse_str(t).ok()).unwrap_or_default();
    if id.is_nil() { Err(invalid(format!("The value specified for SessionId '{id}' is invalid"))) } else { Ok(()) }
}

/// Whether the ids of the answer are hex entry ids (what Outlook asks for) instead of EWS ids.
// The enumeration's first member is what a request without it has.
fn hex_ids(op: &Node) -> R<bool> {
    match text_of(op, "IdFormat").unwrap_or("EwsId") {
        "EwsId" => Ok(false),
        "HexEntryId" => Ok(true),
        f => Err(invalid(format!("The specified IdFormat '{f}' is not supported for this operation."))),
    }
}

fn scopes(op: &Node) -> R<Vec<&Node>> {
    let s: Vec<&Node> = op.m("SearchScope").map(|n| n.children.iter().collect()).unwrap_or_default();
    if s.is_empty() { Err(invalid("No search scope specified.".into())) } else { Ok(s) }
}

// Lab: the kinds below are
// turned on, the others are not.
fn validate_scopes(scopes: &[&Node]) -> R<()> {
    for s in scopes {
        let kind = s.name.strip_suffix("SearchScope").unwrap_or(&s.name);
        if !matches!(kind, "PrimaryMailbox" | "LargeArchive" | "SingleLargeArchive" | "Group" | "OneDrive") {
            return Err(EwsError::msg("ErrorSearchScopeDisabled", format!("The search scope '{kind}' is currently disabled.")));
        }
        if s.t("FolderScope").is_some_and(|f| f.children.is_empty()) {
            return Err(invalid(format!("The value specified for search scope '{kind}' is invalid.")));
        }
        if kind == "SingleLargeArchive" && s.t("FolderScope").is_none() && archive_guid(s).is_nil() {
            return Err(invalid("Mailbox guid should be part of archive mailbox search request if Folderscope is not specified in the search request.".into()));
        }
    }
    Ok(())
}

fn archive_guid(scope: &Node) -> uuid::Uuid {
    scope.t_text("MailboxGuid").and_then(|t| uuid::Uuid::parse_str(t.trim()).ok()).unwrap_or_default()
}

/// The archive mailbox the scope names; `None`: there is nothing to search (no archive, a group, OneDrive).
async fn archive_of(ctx: &Ctx, scope: &Node) -> R<Option<Ctx>> {
    let single = scope.name == "SingleLargeArchiveSearchScope";
    if !single && scope.name != "LargeArchiveSearchScope" {
        return Ok(None);
    }
    let link = ctx.store().archive_of(ctx.aid()).await?;
    let guid = archive_guid(scope);
    match link {
        Some(l) if !single || guid.is_nil() || guid == l.guid => Ok(Some(ctx.at_archive(ctx.store().account(l.archive_id).await?))),
        _ if !single => Ok(None),
        // Lab: these two errors.
        _ if !guid.is_nil() => Err(EwsError::msg("ErrorInvalidArchiveMailboxGuid", format!("Mailbox guid '{guid}' is not a guid of an archive mailbox."))),
        _ => Err(EwsError::msg("ErrorUserHasNoArchiveMailbox", "The specified user doesn't have an archive mailbox.")),
    }
}

pub async fn start_search_session(_ctx: &Ctx, op: &Node) -> R<String> {
    let check = || -> R<()> {
        check_session(op)?;
        if flags_of(op, "WarmupOptions").is_empty() {
            return Err(invalid("The specified WarmupOptions value 'None' is invalid. ".into()));
        }
        hex_ids(op)?;
        validate_scopes(&scopes(op)?)
    };
    // Nothing is kept for a session: every search stands alone.
    reply("StartSearchSession", check().map(|()| None))
}

pub async fn end_search_session(_ctx: &Ctx, _op: &Node) -> R<String> {
    // Lab: succeeds for a session that is not known, too.
    reply("EndSearchSession", Ok(None))
}

/// No suggestions: exmail keeps no query history (the lab's answer for a mailbox without one).
pub async fn get_search_suggestions(_ctx: &Ctx, op: &Node) -> R<String> {
    let run = || -> R<Option<String>> {
        check_session(op)?;
        if flags_of(op, "SuggestionTypes").is_empty() {
            return Err(invalid("The value specified for SuggestionType 'None' is invalid.".into()));
        }
        let max = int_of(op, "MaxSuggestionsCountPerSuggestionType", 5)?;
        if max < 0 {
            return Err(invalid(format!("The value specified for MaxSuggestionsCountPerSuggestionType '{max}' is invalid.")));
        }
        let mut o = Out::new();
        o.start("SearchSuggestions", &[]);
        o.el_attrs("TDSuggestionsBatchId", &[("xmlns", NS_T)], "1");
        o.el_attrs("TDSuggestionsInstanceId", &[("xmlns", NS_T)], &uuid::Uuid::new_v4().to_string());
        o.empty("Suggestions", &[("xmlns", NS_T)]);
        o.end("SearchSuggestions");
        Ok(Some(o.finish()))
    };
    reply("GetSearchSuggestions", run())
}

pub async fn execute_search(ctx: &Ctx, op: &Node) -> R<String> {
    let started = Instant::now();
    let r = Box::pin(run(ctx, op)).await;
    if let Ok((_, rows, partial)) = &r {
        // Counts only: the query text is the user's.
        tracing::debug!(rows, partial, ms = started.elapsed().as_millis() as u64, "ExecuteSearch");
    }
    reply("ExecuteSearch", r.map(|(x, _, _)| Some(x)))
}

struct Request {
    hex: bool,
    offset: usize,
    count: usize,
    preview: usize,
    include_deleted: bool,
    return_additional_ids: bool,
    refiners: Option<usize>,
    hint: usize,
    /// The class every result starts with; `None`: mail search, everything but contacts, files and chat messages.
    class: Option<&'static str>,
}

fn read_request(op: &Node) -> R<Request> {
    let hex = hex_ids(op)?;
    check_session(op)?;
    let scopes = scopes(op)?;
    if scopes.len() > 1 {
        // One mailbox, one scope: ExecuteSearchManager.ExecuteSearch refuses more without fan-out.
        return Err(invalid("Too many search scopes specified.".into()));
    }
    let number = |name: &str, label: &str, default: i64, min: i64| -> R<i64> {
        let n = int_of(op, name, default)?;
        if n < min { Err(invalid(format!("The value specified for {label} '{n}' is invalid."))) } else { Ok(n) }
    };
    let preview = number("MaxPreviewLength", "MaxLength", 255, 0)?;
    let count = number("ResultRowCount", "ResultRowCount", 25, 0)?;
    let offset = number("ResultRowOffset", "ResultRowOffset", 0, 0)?;
    let hint = number("MaxResultsCountHint", "MaxResultsCountHint", 250, -1)?;
    let types = flags_of(op, "ItemTypes");
    let class = match types.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => return Err(invalid("The value specified for ItemTypesFilter 'None'is invalid.".into())),
        ["Contacts"] => Some("ipm.contact"),
        ["Files"] => Some("ipm.file"),
        ["MessageItems"] => Some("ipm.note"),
        _ => None,
    };
    validate_scopes(&scopes)?;
    if types.iter().any(|t| t == "MailConversations") {
        // Outlook asks for items; Outlook on the web has its own service for conversations.
        return Err(EwsError::msg("ErrorInvalidOperation", "Conversation results are not supported by this server."));
    }
    if matches!(text_of(op, "SortOrder"), Some("Hybrid" | "Relevance")) {
        // Lab: on premises there is no ranking to sort by.
        return Err(EwsError::msg("ErrorInternalServerTransientError", "An internal server error occurred. Try again later., Search operation failed."));
    }
    let offset = usize::try_from(offset).unwrap_or(usize::MAX);
    Ok(Request {
        hex,
        offset,
        count: usize::try_from(count).unwrap_or(usize::MAX).min(if offset == 0 { MAX_FIRST_PAGE } else { MAX_NORMAL_PAGE }),
        preview: usize::try_from(preview).unwrap_or(usize::MAX).min(MAX_PREVIEW),
        include_deleted: bool_of(op, "IncludeDeleted"),
        return_additional_ids: bool_of(op, "ReturnAdditionalIds"),
        refiners: bool_of(op, "RetrieveRefiners").then_some(int_of(op, "MaxRefinersCountPerRefinerType", 20)?.clamp(0, MAX_REFINERS as i64) as usize),
        hint: usize::try_from(hint).unwrap_or(MAX_RESULTS_HINT).min(MAX_RESULTS_HINT),
        class,
    })
}

/// The folders the scope covers.
async fn scope_folders(ctx: &Ctx, scope: &Node, identity: &MailboxIdentity, req: &Request) -> R<Vec<i64>> {
    let mut all = render::visible_folders(ctx).await?;
    if access::full_access(ctx).await? {
        // Default folders the store keeps out of the EWS hierarchy until a client creates them (Archive, Conversation History,
        // the ones of an archive mailbox) can hold mail.
        let hidden = |f: &Folder| f.hidden && f.role().is_some();
        all.extend(ctx.store().folders_all(ctx.aid()).await?.into_iter().filter(hidden));
    }
    let root = ctx.store().folder_by_role(ctx.aid(), FolderRole::MsgFolderRoot).await?;
    let base: Folder = match scope.t("FolderScope").and_then(|f| f.children.first()) {
        None => root.clone(),
        Some(n) => {
            let mut n = n.clone();
            let id = n.attr("Id").unwrap_or_default().trim().to_owned();
            if n.name == "FolderId" && req.hex {
                let row = folder_of_hex(identity, &id).ok_or_else(|| EwsError::new("ErrorInvalidIdMalformed"))?;
                let f = ctx.store().folder(ctx.aid(), row).await.map_err(|_| EwsError::new("ErrorFolderNotFound"))?;
                access::require(ctx, &f, access::need::READ).await?;
                f
            } else {
                // The schema calls a distinguished id `WellKnownFolder` here.
                if n.name == "WellKnownFolder" {
                    n.name = "DistinguishedFolderId".into();
                }
                let (at, f) = render::resolve_folder(ctx, &n, access::need::READ).await?;
                if at.aid() != ctx.aid() {
                    return Err(EwsError::new("ErrorFolderNotFound"));
                }
                f
            }
        }
    };
    let from_root = base.id == root.id;
    // Lab: IsDeepTraversal decides about the folders below; the root itself holds no items.
    let deep = scope.t("IsDeepTraversal").and_then(|n| crate::xml::parse_bool(n.trimmed())).unwrap_or(false) || from_root;
    let mut wanted = vec![base.id];
    if deep {
        let mut below: HashMap<i64, Vec<&Folder>> = HashMap::new();
        for f in &all {
            if let Some(p) = f.parent_id {
                below.entry(p).or_default().push(f);
            }
        }
        let mut seen: HashSet<i64> = wanted.iter().copied().collect();
        let mut queue: VecDeque<i64> = VecDeque::from([base.id]);
        while let Some(p) = queue.pop_front() {
            for f in below.get(&p).into_iter().flatten() {
                if seen.insert(f.id) {
                    queue.push_back(f.id);
                    let left_out = from_root
                        && (matches!(f.role(), Some(FolderRole::JunkEmail | FolderRole::Calendar))
                            || f.role() == Some(FolderRole::DeletedItems) && !req.include_deleted
                            || matches!(f.special.as_deref(), Some("recipientcache" | "conflicts" | "useractivity" | "activitylogs")));
                    if !left_out {
                        wanted.push(f.id);
                    }
                }
            }
        }
    }
    Ok(wanted)
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    // 46 bytes for a folder; anything much longer is no entry id.
    if s.len() > 512 || !s.is_ascii() || !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02X}")).collect()
}

/// The folder of this mailbox an entry id names: the one MAPI gave the client.
fn folder_of_hex(identity: &MailboxIdentity, s: &str) -> Option<i64> {
    let b = unhex(s)?;
    if b.len() != 46 || b[4..20] != identity.folder_entry_id(fid_for_folder_row(1))[4..20] {
        return None;
    }
    let id = LongTermId::read(&mut ex_rules::wire::Reader::new(&b[22..46])).ok()?;
    folder_from_fid(identity.id_from_long_term(&id)?)
}

/// The refiners the client picked, as further restrictions.
fn refine(op: &Node, identity: &MailboxIdentity, folders: &mut Vec<i64>, all: &mut Vec<kql::Expr>, ctx: &Ctx) {
    for r in op.m("SearchRefiners").map(|n| n.children.as_slice()).unwrap_or_default().iter().take(64) {
        let Some(q) = r.t_text("RefinerQuery").and_then(|q| q.trim().strip_prefix("ShallowRefiner::SearchScope:")) else { continue };
        if let Some(id) = q.strip_prefix("folderid:") {
            let row = folder_of_hex(identity, id);
            folders.retain(|f| Some(*f) == row);
        } else if let Some(parsed) = kql::parse(q, &ctx.tz.zone(), Utc::now()) {
            all.push(parsed.root);
        }
    }
}

/// The items to look at, newest first. The order comes from an index; the rows are read a page at a time, so a word that
/// is in most messages of a large mailbox costs no more than a rare one.
struct Source {
    ids: std::vec::IntoIter<i64>,
    page: VecDeque<Item>,
    folders: HashSet<i64>,
}

impl Source {
    async fn open(ctx: &Ctx, folders: &[i64], query: &kql::Expr) -> R<Source> {
        let sets = query.index_sets();
        let mut found: Option<HashSet<i64>> = (!sets.is_empty()).then(HashSet::new);
        for set in &sets {
            let Some(so_far) = &mut found else { break };
            match ctx.store().search_candidates(ctx.aid(), folders, set).await.ok().flatten() {
                Some(ids) => so_far.extend(ids),
                None => found = None,
            }
        }
        if let Some(ids) = &mut found {
            ids.extend(ctx.store().search_beside_index(ctx.aid(), folders, &query.free_words()).await?);
        }
        let order = ctx.store().received_order(ctx.aid(), folders).await?;
        let ids: Vec<i64> = order.into_iter().map(|(_, id)| id).filter(|id| found.as_ref().is_none_or(|f| f.contains(id))).collect();
        Ok(Source { ids: ids.into_iter(), page: VecDeque::new(), folders: folders.iter().copied().collect() })
    }

    async fn next(&mut self, ctx: &Ctx) -> R<Option<Item>> {
        while self.page.is_empty() {
            let ids: Vec<i64> = self.ids.by_ref().take(SCAN_PAGE).collect();
            if ids.is_empty() {
                return Ok(None);
            }
            let mut rows = ctx.store().items_by_ids(ctx.aid(), &ids).await?;
            // An item may have been moved or deleted since the order was read.
            self.page = ids.iter().filter_map(|id| rows.remove(id)).filter(|i| self.folders.contains(&i.folder_id)).collect();
        }
        Ok(self.page.pop_front())
    }
}

struct Hit {
    item: Item,
    doc: Option<MimeDoc>,
}

async fn doc_of(ctx: &Ctx, item: &Item) -> Option<MimeDoc> {
    if item.blob.is_none() {
        // A task, note or appointment: its text is in the properties.
        let text = serde_json::from_value::<ex_pim::Body>(item.props.get("body")?.clone()).ok().map(|b| b.as_plain());
        let level = |name: &str| {
            let v = item.props.get(name)?.as_str()?;
            ["Low", "High", "Personal", "Private", "Confidential"].into_iter().find(|n| n.eq_ignore_ascii_case(v)).map(str::to_owned)
        };
        return Some(MimeDoc { text, importance: level("importance"), sensitivity: level("sensitivity"), ..Default::default() });
    }
    let raw = ctx.store().item_content(item).await.ok()?;
    Some(mime::parse_doc(&raw, false))
}

/// The answer's `SearchResults`, the number of rows and whether time ran out.
async fn run(ctx: &Ctx, op: &Node) -> R<(String, usize, bool)> {
    let req = read_request(op)?;
    let text = op.m("Query").map(|n| n.text.trim().to_owned()).unwrap_or_default();
    if req.offset > MAX_ROW_OFFSET {
        // Lab: that answer has no QueryId.
        let x = results(&[], false, None, None);
        let end = x.find("<QueryId").unwrap_or(x.len());
        return Ok((format!("{}</SearchResults>", &x[..end]), 0, false));
    }
    if text.is_empty() {
        return Ok((results(&[], true, None, None), 0, false));
    }
    let scope = scopes(op)?[0];
    let archive;
    let ctx = if scope.name == "PrimaryMailboxSearchScope" {
        ctx
    } else {
        archive = archive_of(ctx, scope).await?;
        match &archive {
            Some(a) => a,
            None => {
                let terms = kql::parse(&text, &ctx.tz.zone(), Utc::now()).map(|q| q.terms).unwrap_or_default();
                return Ok((results(&[], false, None, Some(&terms)), 0, false));
            }
        }
    };
    let identity = MailboxIdentity::new(ctx.acct.id, &ctx.acct.primary_address, &ctx.acct.display_name, &ctx.state.config.hostname);
    let mut folders = scope_folders(ctx, scope, &identity, &req).await?;
    // The dates of the query are in the time zone of the mailbox.
    let zone = ex_smtp::mailbox_zone(&ctx.state, ctx.aid()).await;
    // Lab: `*` alone and other text without a word find nothing.
    let Some(query) = kql::parse(&text, &zone, Utc::now()) else {
        return Ok((results(&[], req.count == 0, None, Some(&[])), 0, false));
    };
    let mut all = vec![query.root];
    refine(op, &identity, &mut folders, &mut all, ctx);
    let filter = kql::Expr::And(all);

    let deadline = Instant::now() + TIME_BUDGET;
    let wanted = if req.refiners.is_some() { (req.offset + req.count).max(req.hint) } else { req.offset + req.count };
    let mut source = Source::open(ctx, &folders, &filter).await?;
    let mut hits: Vec<Hit> = Vec::new();
    let mut found = 0usize;
    let mut looked = 0usize;
    let mut partial = false;
    let mut summary = Refiners::default();
    while found < wanted {
        let Some(item) = source.next(ctx).await? else { break };
        looked += 1;
        if looked.is_multiple_of(YIELD_EVERY) {
            tokio::task::yield_now().await;
        }
        if Instant::now() > deadline {
            partial = true;
            break;
        }
        if !class_wanted(&item.item_class, req.class) {
            continue;
        }
        let row = kql::Subject { item: &item, doc: None, size: item.size };
        let quick = filter.quick(&row);
        if quick == Some(false) {
            continue;
        }
        let on_page = (req.offset..req.offset + req.count).contains(&found);
        let doc = if quick.is_none() || on_page || req.refiners.is_some() { doc_of(ctx, &item).await } else { None };
        if quick.is_none() && !filter.matches(&kql::Subject { item: &item, doc: doc.as_ref(), size: item.size }) {
            continue;
        }
        if req.refiners.is_some() {
            summary.add(&item, doc.as_ref());
        }
        if on_page {
            hits.push(Hit { item, doc });
        }
        found += 1;
    }
    let rows = rows(ctx, &identity, &req, hits).await;
    let refiners = req.refiners.map(|max| summary.write(ctx, &identity, max));
    // A full page means that there may be more.
    let more = rows.len() == req.count;
    let n = rows.len();
    Ok((results(&rows, more, refiners, Some(&query.terms)), n, partial))
}

fn class_wanted(class: &str, only: Option<&str>) -> bool {
    let c = class.to_ascii_lowercase();
    match only {
        Some(p) => c.starts_with(p),
        None => !["ipm.contact", "ipm.file", "ipm.skypeteams.message"].iter().any(|p| c.starts_with(p)),
    }
}

/// `SearchResultsType` in the order the lab writes it.
fn results(rows: &[String], more: bool, refiners: Option<String>, terms: Option<&[String]>) -> String {
    let ns = [("xmlns", NS_T)];
    let mut o = Out::new();
    o.start("SearchResults", &[]);
    if !rows.is_empty() {
        o.start("Items", &ns);
        rows.iter().for_each(|r| o.raw(r));
        o.end("Items");
    }
    o.el_attrs("MoreResultsAvailable", &ns, if more { "true" } else { "false" });
    o.el_attrs("RefinerTelemetryBatchId", &ns, "0");
    if let Some(r) = refiners.filter(|r| !r.is_empty()) {
        o.start("SearchRefiners", &ns);
        o.raw(&r);
        o.end("SearchRefiners");
    }
    o.el_attrs("SearchResultsCount", &ns, &rows.len().to_string());
    o.el_attrs("TotalResultsCount", &ns, "0");
    match terms {
        Some([]) => o.empty("SearchTerms", &ns),
        Some(terms) => {
            o.start("SearchTerms", &ns);
            terms.iter().for_each(|t| o.el("SearchTerm", t));
            o.end("SearchTerms");
        }
        None => {}
    }
    o.empty("QueryId", &[("Id", &uuid::Uuid::new_v4().to_string()), ("xmlns", NS_T)]);
    o.end("SearchResults");
    o.finish()
}

/// The rows of the page.
async fn rows(ctx: &Ctx, identity: &MailboxIdentity, req: &Request, hits: Vec<Hit>) -> Vec<String> {
    let ids: Vec<i64> = hits.iter().map(|h| h.item.id).collect();
    let sizes = ctx.store().message_sizes(ctx.aid(), &ids).await.unwrap_or_default();
    let times = ctx.store().item_times_many(ctx.aid(), &ids).await.unwrap_or_default();
    let props = ctx.store().item_overlays_by_ids(ctx.aid(), &ids).await.unwrap_or_default();
    let mut out = Vec::with_capacity(hits.len());
    for Hit { item, doc } in hits {
        let mut doc = doc.unwrap_or_default();
        render::resolve_local_names(ctx, &mut doc).await;
        let kind = render::kind_of(&item.item_class);
        let message = kind == ItemKind::Message;
        let mut o = Out::new();
        o.start("Item", &[("xsi:type", item_type(kind, &item.item_class))]);
        write_ids(ctx, identity, req, &item, &mut o);
        o.el("ItemClass", &item.item_class);
        o.el("Subject", &item.subject);
        o.el("Sensitivity", doc.sensitivity.as_deref().unwrap_or("Normal"));
        o.el("DateTimeReceived", &ctx.tz.xsd(item.received_at));
        o.el("Size", &sizes.get(&item.id).copied().unwrap_or(item.size).clamp(0, i64::from(i32::MAX)).to_string());
        let categories = render::visible_categories(&item);
        if !categories.is_empty() {
            o.start("Categories", &[]);
            categories.iter().for_each(|c| o.el("String", c));
            o.end("Categories");
        }
        o.el("Importance", doc.importance.as_deref().unwrap_or("Normal"));
        o.bool_el("IsDraft", message && item.flags.contains(Flags::DRAFT));
        let (created, modified) = times.get(&item.id).map_or((item.received_at, item.received_at), |t| (t.created, t.modified));
        o.el("DateTimeSent", &ctx.tz.xsd(item.sent_at.unwrap_or(item.received_at)));
        o.el("DateTimeCreated", &ctx.tz.xsd(created));
        o.el("DisplayCc", &render::display_names(&doc.cc));
        o.el("DisplayTo", &render::display_names(&doc.to));
        o.bool_el("HasAttachments", doc.has_visible_attachments());
        let normalized = ex_store::conversation::topic(&item.subject);
        if !normalized.is_empty() {
            o.start("ExtendedProperty", &[]);
            o.empty("ExtendedFieldURI", &[("DistinguishedPropertySetId", "Common"), ("PropertyId", "3613"), ("PropertyType", "String")]);
            o.el("Value", &normalized);
            o.end("ExtendedProperty");
        }
        o.el("LastModifiedTime", &ctx.tz.xsd(modified));
        // Lab: a task has the conversation of an empty topic.
        let conversation = if message { render::conversation_id(&item) } else { ex_store::conversation::id("") };
        write_conversation(ctx, req, &conversation, &mut o);
        write_flag(ctx, &item, &mut o).await;
        let preview: String = render::preview_of(&doc).replace('\r', "").trim().chars().take(req.preview).collect();
        o.el("Preview", &preview);
        o.el("IconIndex", icon(ctx, &item, message).await);
        let key = match crate::extprops::value_in(props.get(&item.id).map_or(&[], Vec::as_slice), 0x300B, ex_rules::props::pt::BINARY) {
            Some(PropValue::Binary(b)) => b,
            _ => {
                // The key MAPI derives for a message that was given none (ex-mapi `view`).
                let mut k = identity.mailbox_guid.as_bytes().to_vec();
                k[8..].copy_from_slice(&mid_for_item_row(item.id).raw().to_le_bytes());
                k
            }
        };
        o.el("SearchKey", &B64.encode(key));
        o.el("SortKey", &ticks(item.received_at).to_string());
        if message {
            if let Some(s) = doc.sender.as_ref().or(doc.from.as_ref()) {
                write_person(ctx, "Sender", s, &mut o).await;
            }
            o.el("ConversationIndex", &B64.encode(render::conversation_index(&item)));
            if let Some(f) = &doc.from {
                write_person(ctx, "From", f, &mut o).await;
            }
            o.bool_el("IsRead", item.flags.contains(Flags::SEEN));
        }
        o.end("Item");
        out.push(o.finish());
    }
    out
}

/// `QueryResultSchema.ResultRank` of a search sorted by date: the received time in 100 ns since the year 1 (lab).
fn ticks(t: DateTime<Utc>) -> i64 {
    (t.timestamp() + 62_135_596_800) * 10_000_000 + i64::from(t.timestamp_subsec_nanos() / 100)
}

fn item_type(kind: ItemKind, class: &str) -> &'static str {
    match render::element_name(kind, class) {
        "MeetingRequest" => "MeetingRequestMessageType",
        "MeetingResponse" => "MeetingResponseMessageType",
        "MeetingCancellation" => "MeetingCancellationMessageType",
        "MeetingMessage" => "MeetingMessageType",
        "CalendarItem" => "CalendarItemType",
        "Contact" => "ContactItemType",
        "Task" => "TaskType",
        "DistributionList" => "DistributionListType",
        _ if class.to_ascii_lowercase().starts_with("ipm.post") => "PostItemType",
        _ => "Message",
    }
}

// Outlook drops a row without both ids and opens the message by
// the entry id, so it has to be the one MAPI gives out.
fn write_ids(ctx: &Ctx, identity: &MailboxIdentity, req: &Request, item: &Item, o: &mut Out) {
    let fid = fid_for_folder_row(item.folder_id);
    let entry = identity.message_entry_id(fid, mid_for_item_row(item.id));
    if req.hex {
        o.empty("ItemId", &[("Id", &hex(&entry))]);
        o.empty("ParentFolderId", &[("Id", &hex(&identity.folder_entry_id(fid)))]);
        return;
    }
    let id = ids::item_id(&ctx.ids, item);
    let key = ids::change_key(&ctx.ids.guid, ids::Kind::Item, item.modseq);
    if req.return_additional_ids {
        o.start("ItemId", &[("xsi:type", "SearchResultItemIdType"), ("Id", &id), ("ChangeKey", &key)]);
        o.el("EntryId", &B64.encode(entry));
        o.end("ItemId");
    } else {
        o.empty("ItemId", &[("Id", &id), ("ChangeKey", &key)]);
    }
    o.empty("ParentFolderId", &[("Id", &ids::encode(&ctx.ids, ids::Kind::Folder, item.folder_id, &[]))]);
}

fn write_conversation(ctx: &Ctx, req: &Request, id: &[u8; 16], o: &mut Out) {
    let text = if req.hex { hex(id) } else { ids::encode_conversation(&ctx.ids, id) };
    o.empty("ConversationId", &[("Id", &text)]);
}

/// `Flag`, only on an item that has or had one.
async fn write_flag(ctx: &Ctx, item: &Item, o: &mut Out) {
    use ex_store::followup::{COMPLETE, FLAGGED};
    let info = ctx.store().follow_up_info(ctx.aid(), item).await;
    let status = match info.status {
        FLAGGED => "Flagged",
        COMPLETE => "Complete",
        _ => return,
    };
    o.start("Flag", &[]);
    o.el("FlagStatus", status);
    let dates = [("StartDate", info.start), ("DueDate", info.due), ("CompleteDate", info.complete_date.or(info.complete_time).filter(|_| info.status == COMPLETE))];
    for (name, t) in dates {
        if let Some(t) = t {
            o.el(name, &ctx.tz.xsd(t));
        }
    }
    o.end("Flag");
}

async fn icon(ctx: &Ctx, item: &Item, message: bool) -> &'static str {
    if !message {
        return "Default";
    }
    match render::icon_index(item.flags, item.flags.contains(Flags::DRAFT)) {
        "Default" => "Default",
        icon => match render::last_verb_of(ctx, item.id).await {
            Some(ex_store::last_verb::VERB_FORWARD) => "MailForwarded",
            Some(_) => "MailReplied",
            None => icon,
        },
    }
}

/// `Sender` / `From`: the SMTP address, with the routing type of the address the message has (lab: `EX` for a mailbox of the
/// organisation).
async fn write_person(ctx: &Ctx, name: &str, p: &Person, o: &mut Out) {
    let local = matches!(ctx.store().account_by_address(&p.email).await, Ok(Some(_)));
    o.start(name, &[]);
    o.start("Mailbox", &[]);
    o.el("Name", if p.name.is_empty() { &p.email } else { &p.name });
    o.el("EmailAddress", &p.email);
    o.el("RoutingType", if local { "EX" } else { "SMTP" });
    o.end("Mailbox");
    o.end(name);
}

/// What the found messages have in common, to narrow the search by.
#[derive(Default)]
struct Refiners {
    attachments: [usize; 2],
    folders: Vec<(i64, usize)>,
}

impl Refiners {
    fn add(&mut self, item: &Item, doc: Option<&MimeDoc>) {
        self.attachments[usize::from(doc.is_some_and(MimeDoc::has_visible_attachments))] += 1;
        match self.folders.iter_mut().find(|(f, _)| *f == item.folder_id) {
            Some((_, n)) => *n += 1,
            None => self.folders.push((item.folder_id, 1)),
        }
    }

    fn write(&self, ctx: &Ctx, identity: &MailboxIdentity, max: usize) -> String {
        let mut o = Out::new();
        let open = |o: &mut Out, ty: &str, name: &str, query: String, count: usize| {
            o.start("SearchRefiner", &[("xsi:type", ty)]);
            o.el("RefinerType", name);
            o.start("Refiner", &[]);
            o.el("RefinerQuery", &format!("ShallowRefiner::SearchScope:{query}"));
            o.el("TDRefinerId", "0");
            o.end("Refiner");
            o.el("ResultCount", &count.to_string());
        };
        for (n, has) in self.attachments.iter().zip([false, true]).filter(|(n, _)| **n > 0).take(max) {
            open(&mut o, "AttachmentRefinerType", "HasAttachment", format!("hasattachment:{has}"), *n);
            o.bool_el("HasAttachment", has);
            o.end("SearchRefiner");
        }
        for (f, n) in self.folders.iter().take(max) {
            open(&mut o, "FolderRefinerType", "Folder", format!("folderid:{}", hex(&identity.folder_entry_id(fid_for_folder_row(*f)))), *n);
            o.empty("FolderId", &[("Id", &ids::encode(&ctx.ids, ids::Kind::Folder, *f, &[]))]);
            o.end("SearchRefiner");
        }
        o.finish()
    }
}
