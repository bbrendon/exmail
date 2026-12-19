//! A contents table kept up to date from the folder's changes shows the same rows as one loaded from scratch, after
//! random additions, flag changes, moves and deletions, for several sort orders and a restriction.

use crate::ptags as t;
use crate::scenario_tests::{Ol, account_id, contents_table, content_restriction, hdr, inbox_row, mail, open_folder, query_rows, restrict, set_columns, sort_table, ALICE};
use crate::tests::env;
use crate::wire::Writer;
use crate::ropids as id;
use ex_store::{Flags, FolderRole};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn rewind(idx: u8) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::SEEK_ROW, idx, None);
    w.u8(0).i32(0).u8(1);
    w.into_vec()
}

/// What the table at `idx` lists, as the bytes of one QueryRows from the first row.
async fn rows_of(ol: &mut Ol<'_>, idx: u8) -> Vec<u8> {

    let mut req = rewind(idx);
    req.extend(query_rows(idx, true, 500));
    let out = ol.exec(req).await;
    // Skip the SeekRow response (rop, index, result, position) and the QueryRows handle index.
    assert!(out.len() > 13, "short response {out:?}");
    // Without the rop id and handle index; notifications may follow the response.
    out[13..].to_vec()
}

#[tokio::test]
async fn a_patched_contents_table_equals_a_loaded_one() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = inbox_row(&e, acct).await;
    let archive = e.state.store.folder_by_role(acct, FolderRole::Archive).await.unwrap().id;
    let mut ol = Ol::start(&e, ALICE).await;
    let mut r = Rng(0x2545_f491_4f6c_dd1d);
    let cols = [t::MID, t::SUBJECT, t::MESSAGE_FLAGS, t::MESSAGE_DELIVERY_TIME];
    let base = chrono::Utc::now() - chrono::Duration::days(300);
    let mut ids: Vec<i64> = Vec::new();
    let mut n = 0i64;
    for sort in 0..4 {
        for i in 0..60 {
            n += 1;
            let raw = mail("Dave <dave@example.test>", "alice@example.test", &format!("{} report {}", ["Alpha", "Bravo", "Charlie"][i % 3], i), "x");
            let at = base + chrono::Duration::hours(r.below(5000) as i64);
            let flags = if r.below(3) == 0 { Flags::SEEN } else { Flags::default() };
            ids.push(e.state.store.append_message(acct, inbox, &raw, flags, &[], Some(at)).await.unwrap().id);
        }
        // The long-lived table: columns, the sort, maybe a restriction, read once so that it is loaded.
        let setup = |idx: u8| {
            let mut req = contents_table(1, idx, 0);
            req.extend(set_columns(idx, &cols));
            match sort {
                1 => req.extend(sort_table(idx, t::MESSAGE_SIZE, false)),
                2 => req.extend(sort_table(idx, t::MESSAGE_DELIVERY_TIME, false)),
                3 => {
                    req.extend(sort_table(idx, t::MESSAGE_FLAGS, true));
                    req.extend(restrict(idx, &content_restriction(t::SUBJECT, "report 1")));
                }
                _ => {}
            }
            req
        };
        let mut req = open_folder(0, 1, ol.inbox());
        req.extend(setup(2));
        ol.exec(req).await;
        let _ = rows_of(&mut ol, 2).await;
        let patches = || crate::table::PATCHED.with(|c| c.get()) + crate::table::LAZY_PATCHED.with(|c| c.get());
        let before = patches();
        for round in 0..12 {
            // A few random changes.
            for _ in 0..1 + r.below(5) {
                n += 1;
                match r.below(6) {
                    0 | 1 => {
                        let raw = mail("Eve <eve@example.test>", "alice@example.test", &format!("Bravo report {n}"), "y");
                        let at = base + chrono::Duration::hours(r.below(5000) as i64);
                        ids.push(e.state.store.append_message(acct, inbox, &raw, Flags::default(), &[], Some(at)).await.unwrap().id);
                    }
                    2 => {
                        let id = ids[r.below(ids.len())];
                        if let Ok(it) = e.state.store.item(acct, id).await {
                            let _ = e.state.store.set_flags(acct, id, it.flags.with(Flags::SEEN), None).await;
                        }
                    }
                    3 => {
                        let id = ids[r.below(ids.len())];
                        if let Ok(it) = e.state.store.item(acct, id).await {
                            let to = if it.folder_id == inbox { archive } else { inbox };
                            let _ = e.state.store.move_item(acct, id, to).await;
                        }
                    }
                    4 => {
                        let _ = e.state.store.delete_item(acct, ids[r.below(ids.len())]).await;
                    }
                    _ => {
                        let _ = e.state.store.purge_item(acct, ids[r.below(ids.len())]).await;
                    }
                }
            }
            // A change in another folder must not matter.
            if round % 4 == 0 {
                let id = ids[r.below(ids.len())];
                let _ = e.state.store.set_flags(acct, id, Flags::SEEN, None).await;
            }
            let patched = rows_of(&mut ol, 2).await;
            // The same table loaded from scratch.
            ol.exec(setup(3)).await;
            let loaded = rows_of(&mut ol, 3).await;
            ol.exec(vec![id::RELEASE, 0, 3]).await;
            assert!(patched.starts_with(&loaded), "sort {sort} round {round}");
            assert!(patched.len() > 20);
        }
        assert!(patches() > before, "the table was patched, not reloaded, in sort {sort}");
        ol.exec(vec![id::RELEASE, 0, 2]).await;
        // Start the next sort order from the same mailbox.
    }
}
