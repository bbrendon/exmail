//! The full-text candidate index must never change what an ActiveSync search finds: over a generated corpus the matcher
//! run on the items the index does not rule out gives the same items as the matcher run on every item, for ordinary and
//! hostile queries, with the index pending, partly built, complete and after the items changed.

use crate::folders::Class;
use crate::search::{FreeText, haystack, skipped_by_index};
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
    "meeting", "Meeting", "budget", "Budget2026", "invoice", "inv0ice", "Résumé", "resume", "naïve", "Müller", "MÜLLER", "straße", "strasse", "日本語テスト", "ΣΟΦΟΣ",
    "İstanbul", "istanbul", "ﬁnance", "finance", "hello.world", "foo_bar", "a-b-c", "x1", "ünï", "e\u{301}cole", "zebra", "zebrafish", "project", "projection", "quarterly",
    "report", "re:", "AND", "or", "not", "near", "\"quoted\"", "50%", "alice@example.test", "bob@example.test", "carol", "😀", "ok",
    "supercalifragilisticexpialidocious_and_a_very_long_word_that_goes_on_and_on_beyond_sixty_four_bytes",
];

fn phrase(r: &mut Rng, n: usize) -> String {
    (0..n).map(|_| r.pick(WORDS)).collect::<Vec<_>>().join(" ")
}

fn message(r: &mut Rng, i: usize) -> Vec<u8> {
    let n = 1 + r.below(3);
    let subject = phrase(r, n).replace(['\r', '\n', '\t'], " ");
    let from = format!("{} <{}@example.test>", r.pick(&["Alice", "Bob", "Müller", "José"]), r.pick(&["alice", "bob", "ext"]));
    let n = 2 + r.below(20);
    let body = phrase(r, n).replace(['\r', '\n'], " ");
    let mut m = format!("From: {from}\r\nTo: bob@example.test\r\nSubject: {subject}\r\nMessage-ID: <{i}@example.test>\r\nMIME-Version: 1.0\r\n");
    match r.below(4) {
        0 => m.push_str(&format!("Content-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n")),
        1 => m.push_str(&format!("Content-Type: text/html; charset=utf-8\r\n\r\n<html><body><p>{}</p></body></html>\r\n", body.replace('&', "&amp;").replace('<', "&lt;"))),
        2 => {
            let name = format!("{}.pdf", r.pick(&["plan", "Quarterly", "Bericht"]));
            m.push_str(&format!(
                "Content-Type: multipart/mixed; boundary=\"B\"\r\n\r\n--B\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n--B\r\nContent-Type: application/pdf; name=\"{name}\"\r\nContent-Disposition: attachment; filename=\"{name}\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQK\r\n--B--\r\n"
            ));
        }
        // Several text parts: ActiveSync reads up to four of them, FindItem only the first.
        _ => {
            let second = phrase(r, 3).replace(['\r', '\n'], " ");
            m.push_str(&format!(
                "Content-Type: multipart/mixed; boundary=\"B\"\r\n\r\n--B\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n--B\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nsecondpart {second}\r\n--B--\r\n"
            ));
        }
    }
    m.into_bytes()
}

fn queries(r: &mut Rng) -> Vec<String> {
    let mut q: Vec<String> = Vec::new();
    for _ in 0..40 {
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
    q.extend(["secondpart", "secondpart budget", "\"econdpart me\"", "\"eeting bud\"", "\"hello.wor\"", "\"a-b\"", "\" budget \"", "\"re: \"", "\"@example\"", "kind:meeting", "plan", "quarterly.pdf"].map(String::from));
    q.extend(
        [
            "NEAR(meeting budget)", "meeting OR budget", "-meeting", "meeting*", "*", "\"", "\"\"", "\"meeting", "body:meeting", "item_fts:meeting", "(meeting", "'; DROP TABLE item; --",
            "\" OR 1=1 --", "meeting\u{0}budget", "\u{0}", "%", "\\", "ΣΟΦΟΣ", "σ", "ς", "İSTANBUL", "e\u{301}c", "😀",
        ]
        .map(String::from),
    );
    q.push("x".repeat(100_000));
    q.push(WORDS.iter().take(40).copied().collect::<Vec<_>>().join(" "));
    q.push("a ".repeat(300));
    q
}

fn class_of(it: &Item) -> Class {
    crate::search::item_class(&it.item_class).unwrap_or(Class::Email)
}

/// Compares the scan with the candidate search for every query over the items of `folders` of `account`.
async fn assert_same(store: &Store, account: i64, folders: &[i64], rng: &mut Rng, expect_index: bool, label: &str) {
    let mut items = Vec::new();
    for f in folders {
        items.extend(store.items(account, *f).await.unwrap());
    }
    let mut hay = Vec::new();
    for it in &items {
        let class = class_of(it);
        let raw = if class == Class::Email && it.blob.is_some() { store.item_content(it).await.ok() } else { None };
        hay.push(haystack(it, raw.as_deref()));
    }
    let own: HashSet<i64> = items.iter().map(|i| i.id).collect();
    let (mut used, mut narrowed) = (0, 0);
    for q in queries(rng) {
        let Some(ft) = FreeText::parse(&q) else { continue };
        let scan: HashSet<i64> = items.iter().zip(&hay).filter(|(_, h)| ft.matches(h)).map(|(it, _)| it.id).collect();
        // The index is asked per folder, as the search does.
        let mut via = HashSet::new();
        for f in folders {
            let cand = store.search_candidates(account, &[*f], &ft.index_terms()).await.unwrap();
            if let Some(c) = &cand {
                used += 1;
                assert!(c.is_subset(&own), "{label}: candidates of another mailbox or folder for {q:?}");
                narrowed += usize::from(c.len() < items.len() / 2);
            }
            for (it, h) in items.iter().zip(&hay) {
                if it.folder_id == *f && !skipped_by_index(class_of(it), it, cand.as_ref()) && ft.matches(h) {
                    via.insert(it.id);
                }
            }
        }
        assert_eq!(via, scan, "{label}: query {q:?}");
    }
    if expect_index {
        assert!(used > 30 && narrowed > 10, "{label}: the index was hardly used ({used} lookups, {narrowed} narrowed)");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn candidates_never_change_an_activesync_search() {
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
        store.append_message(b.id, b_inbox.id, &raw, Flags::default(), &[], None).await.unwrap();
    }
    // Items without MIME content: their text is in the properties, so the index never rules them out.
    for i in 0..20 {
        let subject = phrase(&mut r, 2);
        store
            .create_item(a.id, inbox.id, ex_store::NewItem { item_class: "IPM.Contact".into(), subject, props: serde_json::json!({"Notes": format!("zzcontact{i} {}", phrase(&mut r, 3))}), ..Default::default() })
            .await
            .unwrap();
        store
            .create_item(a.id, inbox.id, ex_store::NewItem { item_class: "IPM.Note".into(), subject: phrase(&mut r, 2), props: serde_json::json!({"Body": format!("zznoblob{i}")}), ..Default::default() })
            .await
            .unwrap();
    }

    let first = FreeText::parse("zzcontact3").unwrap();
    assert!(store.search_candidates(a.id, &[inbox.id], &first.index_terms()).await.unwrap().is_none(), "index off");
    crate::search::enable_search_index(&store).await.unwrap();
    assert!(store.search_candidates(a.id, &[inbox.id], &first.index_terms()).await.unwrap().is_none(), "mostly pending: scan");
    assert_same(&store, a.id, &[inbox.id, sent.id], &mut r, false, "pending").await;

    let (n, last) = store.index_pending(0, 130).await.unwrap();
    assert!(n > 0 && last.is_some());
    assert_same(&store, a.id, &[inbox.id, sent.id], &mut r, false, "partial").await;

    let mut after = 0;
    while let (_, Some(last)) = store.index_pending(after, 100).await.unwrap() {
        after = last;
    }
    assert_eq!(store.text_index_progress(a.id, &[inbox.id, sent.id]).await.unwrap().pending, 0);
    assert_same(&store, a.id, &[inbox.id, sent.id], &mut r, true, "complete").await;

    // The text of a later part of a message is in the index (FindItem alone would not have it).
    let c = store.search_candidates(a.id, &[inbox.id, sent.id], &FreeText::parse("secondpart").unwrap().index_terms()).await.unwrap().unwrap();
    assert!(!c.is_empty());

    // Changes: new content, move, delete, new message, edit of the summary.
    let raw = b"From: x@example.test\r\nSubject: zzqx newsubject\r\n\r\nbody uniqueword9 here\r\n";
    store.replace_message_content(a.id, ids[1], raw).await.unwrap();
    store.replace_message_content(a.id, ids[2], b"From: x@example.test\r\nSubject: other\r\n\r\ngone\r\n").await.unwrap();
    store.move_item(a.id, ids[3], sent.id).await.unwrap();
    store.delete_item(a.id, ids[4]).await.unwrap();
    let appended = store.append_message(a.id, inbox.id, raw, Flags::default(), &[], None).await.unwrap();
    let hits = store.search_candidates(a.id, &[inbox.id, sent.id], &FreeText::parse("uniqueword9").unwrap().index_terms()).await.unwrap().unwrap();
    assert!(hits.contains(&ids[1]) && hits.contains(&appended.id), "{hits:?}");
    assert!(!hits.contains(&ids[2]));
    assert_same(&store, a.id, &[inbox.id, sent.id], &mut r, true, "after changes").await;
    store.update_message(a.id, ids[6], ex_store::MessageUpdate { subject: Some("renamed".into()), ..Default::default() }).await.unwrap();
    assert_same(&store, a.id, &[inbox.id, sent.id], &mut r, true, "after update").await;

    assert_same(&store, b.id, &[b_inbox.id], &mut r, false, "other mailbox").await;
    assert!(store.search_candidates(b.id, &[inbox.id], &FreeText::parse("uniqueword9").unwrap().index_terms()).await.unwrap().is_none_or(|c| c.is_empty()), "alice's folder through bob's account");
}

/// Measurement, not a check: `cargo test --release -p ex-eas --lib bench_index -- --ignored --nocapture`.
/// 50,000 messages in ten folders; ActiveSync Search over the whole mailbox.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn bench_index() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_with(dir.path(), ex_store::StoreOptions { no_background_index: true, ..Default::default() }).await.unwrap();
    let a = store.create_account("alice@example.test", "Alice", None).await.unwrap();
    let root = store.folder_by_role(a.id, FolderRole::MsgFolderRoot).await.unwrap();
    let inbox = store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let mut r = Rng(7);
    let vocab: Vec<String> = (0..20_000).map(|i| format!("w{}x{}", i, ["a", "bc", "def", "ghij"][i % 4])).collect();
    let mut folders = vec![inbox.id];
    for f in 0..9 {
        folders.push(store.create_folder(a.id, root.id, &format!("bench{f}"), "IPF.Note").await.unwrap().id);
    }
    let t = std::time::Instant::now();
    for i in 0..50_000usize {
        let body: Vec<&str> = (0..150).map(|_| vocab[(r.below(20_000) * r.below(20_000)) / 20_000].as_str()).collect();
        let raw = format!(
            "From: s{}@example.test\r\nTo: alice@example.test\r\nSubject: topic {} {}\r\nMessage-ID: <{i}@b>\r\nContent-Type: text/plain\r\n\r\n{}\r\n",
            i % 300,
            vocab[i % 2000],
            vocab[(i * 7) % 3000],
            body.join(" ")
        );
        store.append_message(a.id, folders[i % 10], raw.as_bytes(), Flags::default(), &[], None).await.unwrap();
    }
    println!("generated 50000 messages in {:?}", t.elapsed());
    let queries = [("rare body word", vocab[19_999].clone()), ("prefix w1", "w1".to_owned()), ("two words", format!("{} {}", vocab[5], vocab[77])), ("subject word", vocab[1234].clone())];
    // What ActiveSync's scan does per folder, without and with the index.
    let run = |use_index: bool| {
        let store = store.clone();
        let folders = folders.clone();
        let queries = queries.clone();
        async move {
            let mut out = Vec::new();
            for (name, q) in &queries {
                let ft = FreeText::parse(q).unwrap();
                let t = std::time::Instant::now();
                let mut found = 0;
                for f in &folders {
                    let items = store.items(a.id, *f).await.unwrap();
                    let cand = if use_index { store.search_candidates(a.id, &[*f], &ft.index_terms()).await.unwrap() } else { None };
                    for it in items {
                        if skipped_by_index(Class::Email, &it, cand.as_ref()) {
                            continue;
                        }
                        let raw = store.item_content(&it).await.ok();
                        found += usize::from(ft.matches(&haystack(&it, raw.as_deref())));
                    }
                }
                out.push((*name, t.elapsed(), found));
            }
            out
        }
    };
    let scan = run(false).await;
    crate::search::enable_search_index(&store).await.unwrap();
    let t = std::time::Instant::now();
    let mut after = 0;
    while let (_, Some(last)) = store.index_pending(after, 100).await.unwrap() {
        after = last;
    }
    println!("indexed in {:?}", t.elapsed());
    let idx = run(true).await;
    for ((name, was, n), (_, now, m)) in scan.iter().zip(&idx) {
        assert_eq!(n, m);
        println!("{name:>16}: scan {was:?} -> index {now:?} ({n} found)");
    }
}
