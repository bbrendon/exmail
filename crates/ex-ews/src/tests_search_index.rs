//! The full-text candidate index must never change what a search finds: over a generated corpus the matcher run on the
//! index candidates gives the same items as the matcher run on every item, for ordinary and hostile queries, with the
//! index complete, partly built and after the items changed.

use crate::mime;
use crate::ops::query::QueryTerms;
use crate::tests::{call, env};
use ex_store::{Flags, FolderRole, Item, Store};
use std::collections::HashSet;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a>(&mut self, v: &[&'a str]) -> &'a str {
        v[self.below(v.len())]
    }
}

const WORDS: &[&str] = &[
    "meeting", "Meeting", "budget", "Budget2026", "invoice", "inv0ice", "Résumé", "resume", "naïve", "Müller", "MÜLLER", "muller", "straße", "strasse",
    "日本語テスト", "東京", "ΣΟΦΟΣ", "οδυσσεύς", "İstanbul", "istanbul", "ﬁnance", "finance", "hello.world", "foo_bar", "a-b-c", "x1", "ünï", "ǅ", "Ⅻ", "٣٤٥", "e\u{301}cole",
    "zebra", "zebrafish", "project", "projection", "quarterly", "report", "Reports", "re:", "fwd", "AND", "and", "or", "not", "near", "NEAR", "\"quoted\"", "50%", "tab\tsep",
    "alice@example.test", "bob@example.test", "carol", "dave", "😀", "ok", "supercalifragilisticexpialidocious_and_a_very_long_word_that_goes_on_and_on_beyond_sixty_four_bytes",
];

fn phrase(r: &mut Rng, n: usize) -> String {
    (0..n).map(|_| r.pick(WORDS)).collect::<Vec<_>>().join(" ")
}

fn message(r: &mut Rng, i: usize) -> Vec<u8> {
    let n = 1 + r.below(4);
    let subject = phrase(r, n).replace(['\r', '\n', '\t'], " ");
    let from = format!("{} <{}@example.test>", r.pick(&["Alice", "Bob", "Carol", "Müller", "José"]), r.pick(&["alice", "bob", "carol", "ext"]));
    let to = format!("{}@example.test", r.pick(&["bob", "dave", "team"]));
    let n = 2 + r.below(30);
    let body = phrase(r, n).replace(['\r', '\n'], " ");
    let kind = r.below(3);
    let mut m = format!("From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nMessage-ID: <{i}@example.test>\r\nMIME-Version: 1.0\r\n");
    match kind {
        0 => m.push_str(&format!("Content-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n")),
        1 => m.push_str(&format!("Content-Type: text/html; charset=utf-8\r\n\r\n<html><body><p>{}</p><p>x&amp;y &lt;{}&gt;</p></body></html>\r\n", body.replace('&', "&amp;").replace('<', "&lt;"), phrase(r, 2).replace(['&', '<'], ""))),
        _ => {
            let name = format!("{}.pdf", r.pick(&["plan", "Quarterly", "Bericht", "scan"]));
            m.push_str(&format!(
                "Content-Type: multipart/mixed; boundary=\"B\"\r\n\r\n--B\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n--B\r\nContent-Type: application/pdf; name=\"{name}\"\r\nContent-Disposition: attachment; filename=\"{name}\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQK\r\n--B--\r\n"
            ));
        }
    }
    m.into_bytes()
}

/// Queries: single words and prefixes of corpus words, infixes, phrases cut anywhere, and hostile text.
fn queries(r: &mut Rng) -> Vec<String> {
    let mut q: Vec<String> = Vec::new();
    for _ in 0..30 {
        let w = r.pick(WORDS).to_lowercase();
        let chars: Vec<char> = w.chars().collect();
        let (a, b) = (r.below(chars.len()), r.below(chars.len()) + 1);
        let (a, b) = (a.min(b - 1), b.max(a + 1).min(chars.len()));
        let slice: String = chars[a..b].iter().collect();
        match r.below(6) {
            0 => q.push(w),
            1 => q.push(chars[..b].iter().collect()),
            2 => q.push(slice),
            3 => q.push(format!("{} {}", r.pick(WORDS), r.pick(WORDS))),
            4 => q.push(format!("\"{} {}\"", r.pick(WORDS).replace('"', ""), r.pick(WORDS).replace('"', ""))),
            _ => q.push(format!("\"{}\"", slice.replace('"', ""))),
        }
    }
    // Phrases that start and end inside words and cross punctuation.
    q.extend(["\"eeting bud\"", "\"ort re\"", "\"hello.wor\"", "\"o.world\"", "\"foo_b\"", "\"a-b\"", "\"-b-\"", "\"b-c\"", "\" budget \"", "\"re: \"", "\"@example\"", "\"le.te\"", "\"x&y\"", "\"y <\"", "\"50%\""].map(String::from));
    // Hostile text: FTS5 syntax, SQL, control characters, empty and huge input.
    q.extend(
        [
            "NEAR(meeting budget)", "meeting NEAR/3 budget", "meeting OR budget", "meeting AND NOT budget", "-meeting", "^meeting", "meeting*", "*", "\"", "\"\"", "\"\"\"", "\"meeting",
            "body:meeting", "{body}: meeting", "item_fts:meeting", "(meeting", "meeting)", "'; DROP TABLE item; --", "\" OR 1=1 --", "meeting\u{0}budget", "\u{0}", "%", "_", "\\", "meeting\u{7f}", "kind:meeting",
            "from:alice subject:budget", "name:\"quarterly report\"", "ΣΟΦΟΣ", "οδυσσεύς", "σ", "ς", "İSTANBUL", "e\u{301}c", "😀", "ǅ", "Ⅻ", "٣٤",
        ]
        .map(String::from),
    );
    q.push("x".repeat(100_000));
    q.push(WORDS.iter().take(40).copied().collect::<Vec<_>>().join(" "));
    q.push(format!("\"{}\"", WORDS.iter().take(40).copied().collect::<Vec<_>>().join(" ").replace('"', "")));
    q.push("a ".repeat(300));
    q
}

fn doc_of(store: &Store, rt: &tokio::runtime::Handle, it: &Item) -> Option<mime::MimeDoc> {
    it.blob.as_ref()?;
    let raw = tokio::task::block_in_place(|| rt.block_on(store.item_content(it))).ok()?;
    Some(mime::parse_doc(&raw, false))
}

/// Compares scan and candidate search for every query over the items of `folders` of `account`.
async fn assert_same(store: &Store, account: i64, folders: &[i64], rng: &mut Rng, expect_index: bool, label: &str) {
    let mut items = Vec::new();
    for f in folders {
        items.extend(store.items(account, *f).await.unwrap());
    }
    let rt = tokio::runtime::Handle::current();
    let docs: Vec<Option<mime::MimeDoc>> = items.iter().map(|it| doc_of(store, &rt, it)).collect();
    let (mut used_index, mut narrowed) = (0, 0);
    for q in queries(rng) {
        let Some(terms) = QueryTerms::parse(&q) else { continue };
        let scan: HashSet<i64> = items.iter().zip(&docs).filter(|(it, d)| terms.matches_item(it, d.as_ref())).map(|(it, _)| it.id).collect();
        let own: HashSet<i64> = items.iter().map(|i| i.id).collect();
        let cand = store.search_candidates(account, folders, &terms.index_terms()).await.unwrap();
        let Some(cand) = cand else { continue };
        used_index += 1;
        narrowed += usize::from(cand.len() < items.len() / 2);
        assert!(cand.is_subset(&own), "{label}: candidates of another mailbox or folder for {q:?}");
        let via: HashSet<i64> = items.iter().zip(&docs).filter(|(it, d)| cand.contains(&it.id) && terms.matches_item(it, d.as_ref())).map(|(it, _)| it.id).collect();
        assert_eq!(via, scan, "{label}: query {q:?}");
        // The large-folder path (no body parsed) is a subset of the candidates too.
        for it in &items {
            if terms.matches_item(it, None) {
                assert!(cand.contains(&it.id), "{label}: summary match missing from candidates for {q:?}");
            }
        }
    }
    if expect_index {
        assert!(used_index > 30 && narrowed > 10, "{label}: the index was hardly used ({used_index} queries, {narrowed} narrowed)");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn candidates_never_change_a_search() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_with(dir.path(), ex_store::StoreOptions { no_background_index: true, ..Default::default() }).await.unwrap();
    let a = store.create_account("alice@example.test", "Alice", None).await.unwrap();
    let b = store.create_account("bob@example.test", "Bob", None).await.unwrap();
    let inbox = store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let sent = store.folder_by_role(a.id, FolderRole::SentItems).await.unwrap();
    let b_inbox = store.folder_by_role(b.id, FolderRole::Inbox).await.unwrap();
    let mut r = Rng(0x9E3779B97F4A7C15);
    let mut ids = Vec::new();
    for i in 0..250 {
        let raw = message(&mut r, i);
        let folder = if i % 5 == 0 { sent.id } else { inbox.id };
        ids.push(store.append_message(a.id, folder, &raw, Flags::default(), &[], None).await.unwrap().id);
        // The other mailbox gets the same text: its candidates must never show up for alice.
        store.append_message(b.id, b_inbox.id, &raw, Flags::default(), &[], None).await.unwrap();
    }
    for i in 0..20 {
        let subject = phrase(&mut r, 2);
        store.create_item(a.id, inbox.id, ex_store::NewItem { item_class: "IPM.Contact".into(), subject: subject.clone(), props: serde_json::json!({"n": i}), ..Default::default() }).await.unwrap();
    }

    // Index off: nothing to ask.
    let t = QueryTerms::parse("meeting").unwrap();
    assert!(store.search_candidates(a.id, &[inbox.id], &t.index_terms()).await.unwrap().is_none());

    // Index on, nothing indexed yet except what the writers do: all pending is a scan.
    crate::enable_search_index(&store).await.unwrap();
    assert!(store.search_candidates(a.id, &[inbox.id], &t.index_terms()).await.unwrap().is_none(), "mostly pending: scan");
    assert_same(&store, a.id, &[inbox.id, sent.id], &mut r, false, "pending").await;

    // Partly built: 30 % of the items indexed, the rest pending (always candidates).
    let (n, last) = store.index_pending(0, 130).await.unwrap();
    assert!(n > 0 && last.is_some());
    assert_same(&store, a.id, &[inbox.id, sent.id], &mut r, false, "partial").await;

    // Complete.
    let mut after = 0;
    while let (_, Some(last)) = store.index_pending(after, 100).await.unwrap() {
        after = last;
    }
    let p = store.text_index_progress(a.id, &[inbox.id, sent.id]).await.unwrap();
    assert_eq!(p.pending, 0);
    assert_same(&store, a.id, &[inbox.id, sent.id], &mut r, true, "complete").await;
    // Scoped to the folder: the sent folder's messages are not candidates for the inbox.
    let c = store.search_candidates(a.id, &[sent.id], &QueryTerms::parse("a").unwrap().index_terms()).await.unwrap().unwrap();
    assert!(c.iter().all(|id| ids.contains(id)));

    // Changes: new content, subject edit, move, delete; writers index in the same transaction.
    let raw = b"From: x@example.test\r\nSubject: zzqx newsubject\r\n\r\nbody uniqueword9 here\r\n";
    store.replace_message_content(a.id, ids[1], raw).await.unwrap();
    store.replace_message_content(a.id, ids[2], b"From: x@example.test\r\nSubject: other\r\n\r\ngone\r\n").await.unwrap();
    store.move_item(a.id, ids[3], sent.id).await.unwrap();
    store.delete_item(a.id, ids[4]).await.unwrap();
    let appended = store.append_message(a.id, inbox.id, raw, Flags::default(), &[], None).await.unwrap();
    let find = |w: &str| QueryTerms::parse(w).unwrap().index_terms();
    let hits = store.search_candidates(a.id, &[inbox.id, sent.id], &find("uniqueword9")).await.unwrap().unwrap();
    assert!(hits.contains(&ids[1]) && hits.contains(&appended.id), "{hits:?}");
    assert!(!hits.contains(&ids[2]));
    assert_same(&store, a.id, &[inbox.id, sent.id], &mut r, true, "after changes").await;

    // Items without a row (the move keeps the row; a changed subject drops it) stay candidates until indexed.
    store.update_message(a.id, ids[6], ex_store::MessageUpdate { subject: Some("renamed".into()), ..Default::default() }).await.unwrap();
    assert_same(&store, a.id, &[inbox.id, sent.id], &mut r, true, "after update").await;

    // The other mailbox is untouched by all of this and sees only its own rows.
    assert_same(&store, b.id, &[b_inbox.id], &mut r, false, "other mailbox").await;
    assert!(store.search_candidates(b.id, &[inbox.id], &find("uniqueword9")).await.unwrap().is_none_or(|c| c.is_empty()), "alice's folder through bob's account");
}

#[tokio::test]
async fn a_changed_index_version_rebuilds() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_with(dir.path(), ex_store::StoreOptions { no_background_index: true, ..Default::default() }).await.unwrap();
    let a = store.create_account("alice@example.test", "Alice", None).await.unwrap();
    let inbox = store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    store.append_message(a.id, inbox.id, b"Subject: hello\r\n\r\nx\r\n", Flags::default(), &[], None).await.unwrap();
    store.enable_text_index(1, |_, _, _, _| "hello".into()).await.unwrap();
    store.index_pending(0, 10).await.unwrap();
    assert_eq!(store.text_index_progress(a.id, &[inbox.id]).await.unwrap().pending, 0);
    drop(store);
    let store = Store::open_with(dir.path(), ex_store::StoreOptions { no_background_index: true, ..Default::default() }).await.unwrap();
    store.enable_text_index(2, |_, _, _, _| "hello".into()).await.unwrap();
    assert_eq!(store.text_index_progress(a.id, &[inbox.id]).await.unwrap().pending, 1, "another version: the index is dropped");
    store.index_pending(0, 10).await.unwrap();
    assert_eq!(store.text_index_progress(a.id, &[inbox.id]).await.unwrap().pending, 0);
}

/// FindItem with a QueryString answers the same with the index as without it.
#[tokio::test]
async fn find_item_answers_the_same_with_the_index() {
    let e = env().await;
    let store = e.state.store.clone();
    let a = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let mut r = Rng(42);
    for i in 0..150 {
        store.append_message(a.id, inbox.id, &message(&mut r, i), Flags::default(), &[], None).await.unwrap();
    }
    let find = |q: &str| {
        format!(
            r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds><m:QueryString>{}</m:QueryString></m:FindItem>"#,
            q.replace('&', "&amp;").replace('<', "&lt;")
        )
    };
    let probes = ["meeting", "bud", "\"eeting bud\"", "Müller", "zebra projection", "NEAR(meeting budget)", "quarterly.pdf", "\"re: \"", "日本", "'; DROP TABLE item; --"];
    let mut before = Vec::new();
    for q in probes {
        before.push(call(&e, &find(q)).await.1);
    }
    crate::enable_search_index(&store).await.unwrap();
    let mut after = 0;
    while let (_, Some(last)) = store.index_pending(after, 100).await.unwrap() {
        after = last;
    }
    for (q, was) in probes.iter().zip(&before) {
        assert_eq!(&call(&e, &find(q)).await.1, was, "query {q:?}");
    }
}

/// FindConversation with a QueryString answers the same with the index as without it: two identical mailboxes get the same
/// changes, only one has the index, and their answers are compared after every step.
#[tokio::test]
async fn find_conversation_answers_the_same_with_the_index() {
    let (plain, indexed) = (env().await, env().await);
    let mut stores = Vec::new();
    for e in [&plain, &indexed] {
        let store = e.state.store.clone();
        let a = store.account_by_address("alice@example.test").await.unwrap().unwrap();
        let inbox = store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
        let sent = store.folder_by_role(a.id, FolderRole::SentItems).await.unwrap();
        let mut r = Rng(43);
        let mut ids = Vec::new();
        for i in 0..150 {
            ids.push(store.append_message(a.id, inbox.id, &message(&mut r, i), Flags::default(), &[], None).await.unwrap().id);
        }
        stores.push((store, a.id, inbox.id, sent.id, ids));
    }
    let find = |q: &str| {
        format!(
            r#"<m:FindConversation Traversal="Shallow"><m:ConversationShape><t:BaseShape>IdOnly</t:BaseShape></m:ConversationShape><m:ParentFolderId><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderId><m:QueryString>{}</m:QueryString></m:FindConversation>"#,
            q.replace('&', "&amp;").replace('<', "&lt;")
        )
    };
    let probes = ["meeting", "bud", "\"eeting bud\"", "Müller", "zebra projection", "NEAR(meeting budget)", "quarterly.pdf", "\"re: \"", "日本", "'; DROP TABLE item; --", "uniqueword9", "\"", "kind:meeting", "zzqx"];
    let compare = |label: &'static str| {
        let (plain, indexed, find) = (&plain, &indexed, &find);
        async move {
            let mut found = 0;
            for q in probes {
                let (was, now) = (call(plain, &find(q)).await.1, call(indexed, &find(q)).await.1);
                assert_eq!(was, now, "{label}: query {q:?}");
                found += usize::from(was.contains("<t:ConversationId"));
            }
            found
        }
    };
    assert!(compare("scan").await > 5, "the probes find conversations");
    let index = &stores[1].0;
    crate::enable_search_index(index).await.unwrap();
    compare("pending").await;
    index.index_pending(0, 60).await.unwrap();
    compare("partial").await;
    let mut after = 0;
    while let (_, Some(last)) = index.index_pending(after, 100).await.unwrap() {
        after = last;
    }
    compare("complete").await;
    // The same changes to both: new content, a move, a delete, a new message, a subject edit.
    for (store, a, inbox, sent, ids) in &stores {
        store.replace_message_content(*a, ids[1], b"From: x@example.test\r\nSubject: zzqx newsubject\r\n\r\nbody uniqueword9 here\r\n").await.unwrap();
        store.replace_message_content(*a, ids[2], b"From: x@example.test\r\nSubject: other\r\n\r\ngone\r\n").await.unwrap();
        store.move_item(*a, ids[3], *sent).await.unwrap();
        store.delete_item(*a, ids[4]).await.unwrap();
        store.append_message(*a, *inbox, b"From: x@example.test\r\nSubject: zzqx again\r\n\r\nuniqueword9\r\n", Flags::default(), &[], None).await.unwrap();
        store.update_message(*a, ids[6], ex_store::MessageUpdate { subject: Some("renamed budget".into()), ..Default::default() }).await.unwrap();
    }
    assert!(compare("after changes").await > 6);
    let (_, text) = (0, call(&indexed, &find("uniqueword9")).await.1);
    assert!(text.contains("<t:ConversationId"), "a replaced message is found by its new text");
}

/// A folder over the old (exmail's own) limit of 5,000 items for parsing bodies: FindItem used to search only the summary
/// there. Exchange has no such limit, so a body word is found with and without the index, and a word that is nowhere
/// finds nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_folders_are_searched_through_the_index() {
    let e = env().await;
    let store = e.state.store.clone();
    let a = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let mut want = Vec::new();
    for i in 0..5200 {
        let body = if i % 1000 == 7 { "needleinbody here" } else { "ordinary text" };
        let m = format!("From: s@example.test\r\nTo: alice@example.test\r\nSubject: topic {i}\r\nMessage-ID: <{i}@l>\r\n\r\n{body}\r\n");
        let it = store.append_message(a.id, inbox.id, m.as_bytes(), Flags::default(), &[], None).await.unwrap();
        if i % 1000 == 7 {
            want.push(it.id);
        }
    }
    let find = |q: &str| {
        format!(
            r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds><m:QueryString>{q}</m:QueryString></m:FindItem>"#
        )
    };
    let count = |t: &str| t.matches("<t:ItemId ").count();
    // No index: every body is looked at.
    assert_eq!(count(&call(&e, &find("needleinbody")).await.1), want.len());
    assert_eq!(count(&call(&e, &find("topic 4000")).await.1), 1);
    crate::enable_search_index(&store).await.unwrap();
    // Mostly pending: scanned.
    assert_eq!(count(&call(&e, &find("needleinbody")).await.1), want.len());
    let mut after = 0;
    while let (_, Some(last)) = store.index_pending(after, 100).await.unwrap() {
        after = last;
    }
    // Indexed: the same result as a scan that parses every body.
    assert_eq!(count(&call(&e, &find("needleinbody")).await.1), want.len());
    assert_eq!(count(&call(&e, &find("needleinbody topic")).await.1), want.len());
    assert_eq!(count(&call(&e, &find("\"needleinbody here\"")).await.1), want.len());
    assert_eq!(count(&call(&e, &find("needleinbodyx")).await.1), 0);
    assert_eq!(count(&call(&e, &find("topic 4000")).await.1), 1);
    // Only the rows the index names are read, not the folder (a search over a mailbox of 100,000 messages took 19 s).
    let conversations = r#"<m:FindConversation Traversal="Shallow"><m:ConversationShape><t:BaseShape>IdOnly</t:BaseShape></m:ConversationShape><m:ParentFolderId><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderId><m:QueryString>needleinbody</m:QueryString></m:FindConversation>"#;
    for (name, request, hit) in [("FindItem", find("needleinbody"), "<t:ItemId "), ("FindConversation", conversations.to_owned(), "<t:ConversationId ")] {
        ex_store::ITEM_ROWS_LOADED.store(0, std::sync::atomic::Ordering::Relaxed);
        let (_, text) = call(&e, &request).await;
        let rows = ex_store::ITEM_ROWS_LOADED.load(std::sync::atomic::Ordering::Relaxed);
        assert!(text.contains(hit), "{name}: {text}");
        assert!(rows <= 10 * want.len() as u64, "{name} read {rows} item rows");
    }
    // A common word: FindCountLimit.
    assert_eq!(count(&call(&e, &find("ordinary")).await.1), 1000);
}

/// More index candidates than the old parse limit (20,000): none is dropped, the total is that of the scan.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn candidates_beyond_the_old_parse_limit_are_all_looked_at() {
    let e = env().await;
    let store = e.state.store.clone();
    let a = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    const N: usize = 20_300;
    for i in 0..N {
        let body = if i % 5000 == 3 { "needleinbody commonword" } else { "commonword" };
        let m = format!("From: s@example.test\r\nTo: alice@example.test\r\nSubject: t{i}\r\nMessage-ID: <{i}@l>\r\n\r\n{body}\r\n");
        store.append_message(a.id, inbox.id, m.as_bytes(), Flags::default(), &[], None).await.unwrap();
    }
    let find = |q: &str| {
        format!(
            r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds><m:QueryString>{q}</m:QueryString></m:FindItem>"#
        )
    };
    let total = |t: &str| t.split("TotalItemsInView=\"").nth(1).and_then(|r| r.split('"').next()).and_then(|n| n.parse::<usize>().ok()).unwrap();
    crate::enable_search_index(&store).await.unwrap();
    let mut after = 0;
    while let (_, Some(last)) = store.index_pending(after, 500).await.unwrap() {
        after = last;
    }
    // Every message is a candidate of "commonword"; all of them match.
    assert_eq!(total(&call(&e, &find("commonword")).await.1), N);
    assert_eq!(total(&call(&e, &find("needleinbody")).await.1), N.div_ceil(5000));
}

/// Measurement, not a check: `cargo test --release -p ex-ews --lib bench_index -- --ignored --nocapture`.
/// 67,000 messages: 62,000 in the inbox (a mailbox the size of a real migrated one), 5,000 in the sent folder. FindItem and
/// FindConversation search the sent folder, FindItem the inbox. Prints the peak resident memory of each search.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn bench_index() {
    let e = env().await;
    let store = e.state.store.clone();
    let a = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let root = store.folder_by_role(a.id, FolderRole::MsgFolderRoot).await.unwrap();
    let inbox = store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let sent = store.folder_by_role(a.id, FolderRole::SentItems).await.unwrap();
    let mut r = Rng(7);
    // A vocabulary of 20,000 words, skewed use, bodies of 600 words (about 4 KB).
    let vocab: Vec<String> = (0..20_000).map(|i| format!("w{}x{}", i, ["a", "bc", "def", "ghij"][i % 4])).collect();
    let mut others = Vec::new();
    others.push(store.create_folder(a.id, root.id, "bench0", "IPF.Note").await.unwrap().id);
    let t = std::time::Instant::now();
    // A word of one message in the middle of the inbox (the vocabulary's last words are never drawn).
    let mut rare = String::new();
    for i in 0..67_000usize {
        let body: Vec<&str> = (0..600).map(|_| vocab[(r.below(20_000) * r.below(20_000)) / 20_000].as_str()).collect();
        if i == 31_337 {
            // The word with the highest index of this body: the skewed draw makes those the rarest.
            rare = body.iter().max_by_key(|w| w[1..].split('x').next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(0)).unwrap().to_string();
        }
        let raw = format!(
            "From: s{}@example.test\r\nTo: alice@example.test\r\nSubject: topic {} {}\r\nMessage-ID: <{i}@b>\r\nContent-Type: text/plain\r\n\r\n{}\r\n",
            i % 300,
            vocab[i % 2000],
            vocab[(i * 7) % 3000],
            body.join(" ")
        );
        let folder = match i {
            0..62_000 => inbox.id,
            62_000..67_000 => sent.id,
            _ => others[0],
        };
        store.append_message(a.id, folder, raw.as_bytes(), Flags::default(), &[], None).await.unwrap();
    }
    println!("generated 67000 messages in {:?}", t.elapsed());
    let item = |folder: &str, q: &str| {
        format!(
            r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="{folder}"/></m:ParentFolderIds><m:QueryString>{q}</m:QueryString></m:FindItem>"#
        )
    };
    let conv = |folder: &str, q: &str| {
        format!(
            r#"<m:FindConversation Traversal="Shallow"><m:ConversationShape><t:BaseShape>IdOnly</t:BaseShape></m:ConversationShape><m:ParentFolderId><t:DistinguishedFolderId Id="{folder}"/></m:ParentFolderId><m:QueryString>{q}</m:QueryString></m:FindConversation>"#
        )
    };
    let queries = [("rare body word", rare.clone()), ("prefix w1", "w1".to_owned()), ("two words", format!("{} {}", vocab[5], vocab[77])), ("subject word", vocab[1234].clone())];
    // (label, request builder, folder, the answer is the same with the index)
    type Req<'a> = (&'a str, &'a dyn Fn(&str, &str) -> String, &'a str, bool);
    let kinds: [Req; 3] = [("FindItem sent (5,000)", &item, "sentitems", true), ("FindConversation sent (5,000)", &conv, "sentitems", true), ("FindItem inbox (62,000)", &item, "inbox", true)];
    // Peak resident memory (MB) since the last reset: a thread samples VmRSS of /proc/self/status every 2 ms.
    static PEAK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    fn rss() -> u64 {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| s.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok()))
            .unwrap_or(0)
            >> 10
    }
    std::thread::spawn(|| loop {
        PEAK.fetch_max(rss(), std::sync::atomic::Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(2));
    });
    let peak = || PEAK.load(std::sync::atomic::Ordering::Relaxed);
    let reset_peak = || PEAK.store(rss(), std::sync::atomic::Ordering::Relaxed);
    let mut scan = Vec::new();
    for (_, f, folder, _) in &kinds {
        for (_, q) in &queries {
            reset_peak();
            let t = std::time::Instant::now();
            let (_, text) = call(&e, &f(folder, q)).await;
            scan.push((t.elapsed(), text.len(), peak()));
        }
    }
    let dir = e.state.config.data_dir.clone();
    let size = || {
        let len = |n: &str| std::fs::metadata(dir.join(n)).map(|m| m.len()).unwrap_or(0);
        (len("store.db") + len("store.db-wal")) >> 20
    };
    let before = size();
    crate::enable_search_index(&store).await.unwrap();
    let t = std::time::Instant::now();
    let mut after = 0;
    while let (_, Some(last)) = store.index_pending(after, 100).await.unwrap() {
        after = last;
    }
    println!("indexed in {:?}", t.elapsed());
    println!("store.db + wal: {} MB before the index, {} MB with it", before, size());
    let mut n = 0;
    for (label, f, folder, same) in &kinds {
        for (name, q) in &queries {
            let (was, len, was_peak) = scan[n];
            n += 1;
            reset_peak();
            let t = std::time::Instant::now();
            let (_, text) = call(&e, &f(folder, q)).await;
            let now_peak = peak();
            if *same {
                assert_eq!(text.len(), len);
            }
            println!("{label:>30} {name:>16}: scan {was:?} -> index {:?} (answer {} -> {} bytes, peak RSS {} -> {} MB)", t.elapsed(), len, text.len(), was_peak, now_peak);
        }
    }
}
