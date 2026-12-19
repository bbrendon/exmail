//! The bounded listings give the first rows of the unbounded ones.

use ex_store::fixture::{self, FixtureSpec};
use ex_store::{ChangeCursor, Flags, Store};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bounded_listings_equal_the_unbounded_ones() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let f = fixture::populate(&s, a.id, "bob@example.com", &FixtureSpec::small())
        .await
        .unwrap();
    let raw = b"From: x@example.test\r\nSubject: s\r\nMessage-ID: <a@t>\r\n\r\nb\r\n";
    let same_time = chrono::Utc::now();
    for _ in 0..5 {
        s.append_message(a.id, f.inbox, raw, Flags(0), &[], Some(same_time))
            .await
            .unwrap();
    }
    s.append_message(
        a.id,
        f.inbox,
        raw,
        Flags(Flags::ASSOCIATED.0),
        &[],
        Some(same_time),
    )
    .await
    .unwrap();
    let items = s.items(a.id, f.inbox).await.unwrap();
    assert_eq!(
        s.count_listed(a.id, f.inbox).await.unwrap() as usize,
        items.len()
    );
    for (desc, id_desc) in [(true, true), (true, false), (false, true), (false, false)] {
        let mut want = items.clone();
        want.sort_by(|x, y| {
            let t = x.received_at.cmp(&y.received_at);
            let t = if desc { t.reverse() } else { t };
            let i = x.id.cmp(&y.id);
            t.then(if id_desc { i.reverse() } else { i })
        });
        for (offset, limit) in [
            (0, 7),
            (3, 50),
            (items.len() as i64 - 2, 10),
            (items.len() as i64 + 5, 3),
            (0, 100000),
        ] {
            let got: Vec<i64> = s
                .items_page_by_received(a.id, f.inbox, desc, id_desc, offset, limit)
                .await
                .unwrap()
                .into_iter()
                .map(|i| i.id)
                .collect();
            let exp: Vec<i64> = want
                .iter()
                .skip(offset as usize)
                .take(limit as usize)
                .map(|i| i.id)
                .collect();
            assert_eq!(
                got, exp,
                "desc={desc} id_desc={id_desc} offset={offset} limit={limit}"
            );
        }
    }
    // Changes: deletes and moves leave tombstones.
    for it in items.iter().take(12).step_by(2) {
        s.delete_item(a.id, it.id).await.unwrap();
    }
    for it in items.iter().skip(20).take(5) {
        s.move_item(a.id, it.id, f.archive).await.unwrap();
    }
    for it in items.iter().skip(40).take(6) {
        s.set_flags(a.id, it.id, Flags::SEEN, None).await.unwrap();
    }
    let top = s.modseq(a.id).await.unwrap();
    for since in [0, 1, top / 3, top - 8, top, top + 3] {
        let all = s.changes(a.id, f.inbox, since).await.unwrap();
        // `changes` returns every tombstone of the folder whatever `since` is (the `?` / `?1` mix in its statement; see
        // `changes_limited`, which applies the since filter); compare with the tombstones after `since`.
        let mut merged: Vec<i64> = all
            .changed
            .iter()
            .map(|i| i.modseq)
            .chain(all.removed.iter().map(|t| t.modseq).filter(|m| *m > since))
            .collect();
        merged.sort();
        for limit in [1, 2, 5, 13, 1000] {
            let lim = s
                .changes_limited(a.id, f.inbox, since, limit)
                .await
                .unwrap();
            assert_eq!(lim.modseq, all.modseq);
            let mut m2: Vec<i64> = lim
                .changed
                .iter()
                .map(|i| i.modseq)
                .chain(lim.removed.iter().map(|t| t.modseq))
                .collect();
            m2.sort();
            let n = (limit as usize).min(merged.len());
            assert_eq!(
                merged[..n],
                m2[..n],
                "since={since} limit={limit} all={:?}/{:?} lim={:?}/{:?}",
                all.changed
                    .iter()
                    .map(|i| (i.id, i.modseq))
                    .collect::<Vec<_>>(),
                all.removed,
                lim.changed
                    .iter()
                    .map(|i| (i.id, i.modseq))
                    .collect::<Vec<_>>(),
                lim.removed
            );
            assert!(lim.changed.len() <= limit as usize && lim.removed.len() <= limit as usize);
        }
    }
}

/// `Store::changes_after` pages through a folder's changes without losing or repeating a row, including a group of
/// changed rows that share one change number (deleting a folder moves all its items to Recoverable Items with the
/// change number of the folder deletion).
#[tokio::test]
async fn changes_after_pages_cover_every_change_once() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let f = fixture::populate(&s, a.id, "bob@example.com", &FixtureSpec::small())
        .await
        .unwrap();
    // A folder whose deletion moves many items to Recoverable Items\Deletions in one transaction (one change
    // number for every moved row), then ordinary changes in the Inbox.
    let sub = s
        .create_folder(a.id, f.inbox, "Shared modseq", "IPF.Note")
        .await
        .unwrap();
    let raw = b"From: x@example.test\r\nSubject: s\r\nMessage-ID: <a@t>\r\n\r\nb\r\n";
    for _ in 0..12 {
        s.append_message(a.id, sub.id, raw, Flags::default(), &[], None)
            .await
            .unwrap();
    }
    s.delete_folder(a.id, sub.id).await.unwrap();
    for it in s
        .items_page_by_received(a.id, f.inbox, true, true, 0, 9)
        .await
        .unwrap()
    {
        s.delete_item(a.id, it.id).await.unwrap();
    }
    for it in s
        .items_page_by_received(a.id, f.inbox, true, true, 0, 7)
        .await
        .unwrap()
    {
        s.set_flags(a.id, it.id, Flags::SEEN.with(Flags::FLAGGED), None)
            .await
            .unwrap();
    }
    let deletions = s.special_folder(a.id, "rdeletions").await.unwrap();
    for (folder, since) in [
        (deletions.id, 0i64),
        (f.inbox, 0),
        (f.inbox, s.modseq(a.id).await.unwrap() / 2),
    ] {
        let all = s.changes(a.id, folder, 0).await.unwrap();
        let mut want_changed: Vec<(i64, i64)> = all
            .changed
            .iter()
            .filter(|i| i.modseq > since)
            .map(|i| (i.modseq, i.id))
            .collect();
        want_changed.sort_unstable();
        let mut want_removed: Vec<(i64, i64)> = all
            .removed
            .iter()
            .filter(|t| t.modseq > since)
            .map(|t| (t.modseq, t.item_id))
            .collect();
        want_removed.sort_unstable();
        for limit in [1i64, 2, 5, 1000] {
            let (mut changed, mut removed) = (Vec::new(), Vec::new());
            let (mut c, mut r) = (
                Some(ChangeCursor::before(since)),
                Some(ChangeCursor::before(since)),
            );
            let mut calls = 0;
            while c.is_some() || r.is_some() {
                calls += 1;
                assert!(calls < 10_000, "pagination does not end");
                let page = s.changes_after(a.id, folder, c, r, limit).await.unwrap();
                for it in &page.changed {
                    changed.push((it.modseq, it.id));
                    c = Some(ChangeCursor {
                        modseq: it.modseq,
                        id: it.id,
                    });
                }
                if page.changed.is_empty() {
                    c = None;
                }
                for tomb in &page.removed {
                    removed.push((tomb.modseq, tomb.item_id));
                    r = Some(ChangeCursor {
                        modseq: tomb.modseq,
                        id: tomb.item_id,
                    });
                }
                if page.removed.is_empty() {
                    r = None;
                }
            }
            changed.sort_unstable();
            removed.sort_unstable();
            assert_eq!(
                changed, want_changed,
                "folder {folder} since {since} limit {limit}"
            );
            assert_eq!(
                removed, want_removed,
                "folder {folder} since {since} limit {limit}"
            );
            // No page ever repeated a row: the sorted list has no adjacent duplicates either (ids are unique per
            // folder, and a tombstone's (modseq, item) is unique).
            assert!(changed.windows(2).all(|w| w[0] != w[1]));
            assert!(removed.windows(2).all(|w| w[0] != w[1]));
        }
    }
}
