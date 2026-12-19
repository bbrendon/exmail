//! A contents table that reads only the rows it returns (ids from the store's index, messages when a ROP needs them)
//! answers every table ROP like one loaded in full, over random sequences of ROPs and changes of the folder.

use crate::props::{PropTag, PropValue, pt};
use crate::ptags as t;
use crate::scenario_tests::{ALICE, Ol, account_id, content_restriction, contents_table, hdr, inbox_row, mail, open_folder, query_rows, set_columns, sort_table};
use crate::tests::env;
use crate::wire::Writer;
use crate::ropids as id;
use ex_store::{Flags, FolderRole, NewMessage};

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

fn seek_row(idx: u8, origin: u8, offset: i32) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::SEEK_ROW, idx, None);
    w.u8(origin).i32(offset).u8(1);
    w.into_vec()
}

fn seek_fractional(idx: u8, num: u32, den: u32) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::SEEK_ROW_FRACTIONAL, idx, None);
    w.u32(num).u32(den);
    w.into_vec()
}

fn simple(rop: u8, idx: u8) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, rop, idx, None);
    w.into_vec()
}

fn bookmark_rop(rop: u8, idx: u8, bm: u32, offset: Option<i32>) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, rop, idx, None);
    w.u16(4).u32(bm);
    if let Some(o) = offset {
        w.i32(o).u8(1);
    }
    w.into_vec()
}

fn find_row(idx: u8, needle: &str, backward: bool, origin: u8, bm: Option<u32>) -> Vec<u8> {
    let res = content_restriction(t::SUBJECT, needle);
    let mut w = Writer::new();
    hdr(&mut w, id::FIND_ROW, idx, None);
    w.u8(u8::from(backward)).u16(res.len() as u16).bytes(&res);
    match bm {
        Some(b) => {
            w.u8(0xFF).u16(4).u32(b);
        }
        None => {
            w.u8(origin).u16(0);
        }
    }
    w.into_vec()
}

/// The response of one ROP without its handle index (the two tables sit at different indexes).
async fn one(ol: &mut Ol<'_>, rop: Vec<u8>) -> Vec<u8> {
    let out = ol.exec(rop).await;
    let mut v = vec![out[0]];
    v.extend_from_slice(&out[2..]);
    v
}

#[tokio::test]
async fn a_lazy_contents_table_answers_like_a_loaded_one() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = inbox_row(&e, acct).await;
    let archive = e.state.store.folder_by_role(acct, FolderRole::Archive).await.unwrap().id;
    let mut ol = Ol::start(&e, ALICE).await;
    let mut r = Rng(0x9e37_79b9_7f4a_7c15);
    let extra = PropTag::new(0x6001, pt::UNICODE);
    let cols = [t::MID, t::SUBJECT, t::MESSAGE_FLAGS, t::MESSAGE_DELIVERY_TIME, t::MESSAGE_SIZE, extra];
    let base = chrono::Utc::now() - chrono::Duration::days(100);
    let mut ids: Vec<i64> = Vec::new();
    let mut n = 0i64;
    let mut notified = 0;
    let before_lazy = crate::table::LAZY_LOADS.with(|c| c.get());
    let before_patched = crate::table::LAZY_PATCHED.with(|c| c.get());
    // sort: 0 none, 1 delivery time descending, 2 delivery time ascending.
    for sort in 0..3 {
        for _ in 0..70 {
            n += 1;
            let raw = mail("Dave <dave@example.test>", "alice@example.test", &format!("{} report {n}", ["Alpha", "Bravo", "Charlie"][r.below(3)]), "x");
            // Few distinct delivery times: many messages arrive at the same instant.
            let at = base + chrono::Duration::hours(r.below(25) as i64);
            let flags = if r.below(3) == 0 { Flags::SEEN } else { Flags::default() };
            ids.push(e.state.store.append_message(acct, inbox, &raw, flags, &[], Some(at)).await.unwrap().id);
        }
        // Messages that are not listed: FAI.
        for k in 0..3 {
            e.state.store.create_message(acct, inbox, NewMessage { item_class: "IPM.Configuration.Test".into(), subject: format!("cfg {k}"), associated: true, ..Default::default() }).await.unwrap();
        }
        // The two tables: one lazy, one made to be loaded in full.
        let setup = |idx: u8| {
            let mut req = contents_table(1, idx, 0);
            req.extend(set_columns(idx, &cols));
            match sort {
                1 => req.extend(sort_table(idx, t::MESSAGE_DELIVERY_TIME, true)),
                2 => req.extend(sort_table(idx, t::MESSAGE_DELIVERY_TIME, false)),
                _ => {}
            }
            req
        };
        let mut req = open_folder(0, 1, ol.inbox());
        req.extend(setup(2));
        ol.exec(req).await;
        crate::table::FORCE_FULL.with(|f| f.set(true));
        ol.exec(setup(3)).await;
        crate::table::FORCE_FULL.with(|f| f.set(false));
        let mut bookmarks: Vec<u32> = Vec::new();
        for step in 0..160 {
            // A burst larger than a lazy table patches in place: it reads the ids again (and agrees with the loaded table).
            if step == 90 {
                for _ in 0..20 {
                    n += 1;
                    let raw = mail("Eve <eve@example.test>", "alice@example.test", &format!("Charlie report {n}"), "z");
                    let at = base + chrono::Duration::hours(r.below(25) as i64);
                    ids.push(e.state.store.append_message(acct, inbox, &raw, Flags::default(), &[], Some(at)).await.unwrap().id);
                }
            }
            // Changes in the folder every few steps.
            if r.below(4) == 0 {
                for _ in 0..1 + r.below(4) {
                    n += 1;
                    match r.below(8) {
                        0 | 1 => {
                            let raw = mail("Eve <eve@example.test>", "alice@example.test", &format!("Bravo report {n}"), "y");
                            let at = base + chrono::Duration::hours(r.below(25) as i64);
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
                        5 => {
                            let _ = e.state.store.purge_item(acct, ids[r.below(ids.len())]).await;
                        }
                        6 => {
                            let id = ids[r.below(ids.len())];
                            let _ = e.state.store.set_item_overlay(acct, id, &[crate::pv::to_blob(0x6001, &PropValue::Unicode(format!("tag {n}")))], &[]).await;
                        }
                        _ => {
                            // A message of another folder changes: nothing for this table.
                            let id = ids[r.below(ids.len())];
                            let _ = e.state.store.set_flags(acct, id, Flags::SEEN.with(Flags::FLAGGED), None).await;
                        }
                    }
                }
            }
            // The notifications of the two tables (the lazy one's first), compared apart from the table's handle.
            let (h2, h3) = (ol.hs[2].to_le_bytes(), ol.hs[3].to_le_bytes());
            let mut notes = ol.exec(vec![]).await;
            if !notes.is_empty() {
                let mask = |v: &mut Vec<u8>, h: [u8; 4]| {
                    let mut i = 0;
                    while i + 4 <= v.len() {
                        if v[i..i + 4] == h {
                            v[i..i + 4].fill(0);
                        }
                        i += 1;
                    }
                };
                mask(&mut notes, h2);
                mask(&mut notes, h3);
                assert_eq!(notes.len() % 2, 0, "sort {sort} step {step}: notifications {notes:?}");
                let (a, b) = notes.split_at(notes.len() / 2);
                assert_eq!(a, b, "sort {sort} step {step}: notifications");
                notified += 1;
            }
            let op = r.below(14);
            let build = |idx: u8, r: &mut Rng, bookmarks: &[u32], pick: &[usize]| -> Vec<u8> {
                let _ = r;
                match op {
                    0 | 1 => query_rows(idx, true, 1 + pick[0] as u16 % 90),
                    2 => query_rows(idx, false, 1 + pick[0] as u16 % 90),
                    3 => seek_row(idx, (pick[0] % 3) as u8, pick[1] as i32 % 160 - 70),
                    4 => seek_fractional(idx, pick[0] as u32 % 10, 1 + pick[1] as u32 % 10),
                    5 => simple(id::QUERY_POSITION, idx),
                    6 => simple(id::CREATE_BOOKMARK, idx),
                    7 => match bookmarks.get(pick[0] % bookmarks.len().max(1)) {
                        Some(b) => bookmark_rop(id::SEEK_ROW_BOOKMARK, idx, *b, Some(pick[1] as i32 % 80 - 40)),
                        None => simple(id::QUERY_POSITION, idx),
                    },
                    8 | 9 => {
                        let needle = ["Alpha", "Bravo", "Charlie", "report 1", "zzz", "report 5"][pick[2] % 6];
                        let bm = (pick[3].is_multiple_of(3)).then(|| bookmarks.get(pick[0] % bookmarks.len().max(1)).copied()).flatten();
                        find_row(idx, needle, pick[1].is_multiple_of(2), (pick[0] % 3) as u8, bm)
                    }
                    10 => match bookmarks.get(pick[0] % bookmarks.len().max(1)) {
                        Some(b) => bookmark_rop(id::FREE_BOOKMARK, idx, *b, None),
                        None => simple(id::QUERY_POSITION, idx),
                    },
                    // SortTable by delivery time, either direction, on a table that may be lazy: the same rows backwards.
                    12 | 13 => sort_table(idx, t::MESSAGE_DELIVERY_TIME, pick[0].is_multiple_of(2)),
                    _ => query_rows(idx, true, 50),
                }
            };
            let pick: Vec<usize> = (0..4).map(|_| r.below(1000)).collect();
            let lazy = one(&mut ol, build(2, &mut r, &bookmarks, &pick)).await;
            let full = one(&mut ol, build(3, &mut r, &bookmarks, &pick)).await;
            assert_eq!(lazy, full, "sort {sort} step {step} op {op}");
            if op == 6 && lazy[1..5] == [0, 0, 0, 0] {
                bookmarks.push(u32::from_le_bytes(lazy[7..11].try_into().unwrap()));
            }
            if op == 10 && !bookmarks.is_empty() {
                bookmarks.remove(pick[0] % bookmarks.len());
            }
        }
        ol.exec(vec![id::RELEASE, 0, 2]).await;
        ol.exec(vec![id::RELEASE, 0, 3]).await;
    }
    assert!(crate::table::LAZY_LOADS.with(|c| c.get()) > before_lazy, "the tables were lazy");
    assert!(crate::table::LAZY_PATCHED.with(|c| c.get()) > before_patched + 20, "the lazy table was patched from the folder's changes, not read again");
    assert!(notified > 10, "notifications were compared ({notified})");
}
