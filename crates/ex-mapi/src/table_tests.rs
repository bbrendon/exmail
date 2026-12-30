//! Contents table behaviour that follows the original store: default order, sort validation, categorized views,
//! restrictions on properties the schema does not accept.

use crate::props::{PropTag, PropValue, pt};
use crate::ptags as t;
use crate::scenario_tests::*;
use crate::table::{EC_INVALID_COLLAPSE_STATE, EC_NOT_EXPANDED, EC_NOT_COLLAPSED, EC_TOO_COMPLEX, Source, TableObj};
use crate::tests::env;
use crate::wire::{Reader, Writer};
use crate::{ropids as id, props::Style};

const INST_ID: PropTag = t::INST_ID;
const ROW_TYPE: PropTag = PropTag::new(0x0FF5, pt::LONG);
const COUNT: PropTag = PropTag::new(0x3602, pt::LONG);

/// A SortTable ROP with several keys.
fn sort_many(idx: u8, keys: &[(PropTag, u8)], categories: u16, expanded: u16) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::SORT_TABLE, idx, None);
    w.u8(0).u16(keys.len() as u16).u16(categories).u16(expanded);
    for (tag, order) in keys {
        w.u32(tag.0).u8(*order);
    }
    w.into_vec()
}

fn simple_u64(rop: u8, idx: u8, v: u64) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, rop, idx, None);
    w.u64(v);
    w.into_vec()
}

fn rewind(idx: u8) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::SEEK_ROW, idx, None);
    w.u8(0).i32(0).u8(1);
    w.into_vec()
}

fn result_code(out: &[u8], rop: u8) -> u32 {
    let mut r = Reader::new(out);
    Rsp::next(&mut r, rop).code
}

/// Opens the Inbox contents table with `cols` on handle 2 of a fresh session.
async fn open_inbox_table<'a>(e: &'a crate::tests::Env, cols: &[PropTag]) -> Ol<'a> {
    let mut ol = Ol::start(e, ALICE).await;
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(contents_table(1, 2, 0));
    req.extend(set_columns(2, cols));
    ol.exec(req).await;
    ol
}

#[tokio::test]
async fn a_contents_table_nobody_sorted_lists_the_newest_message_first() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    seed_inbox(&e, acct).await;
    let cols = [t::SUBJECT];
    let mut ol = open_inbox_table(&e, &cols).await;
    let (_, rows) = parse_rows(&ol.exec(query_rows(2, true, 10)).await, &cols);
    let subjects: Vec<String> = rows.iter().map(|r| text(&r[0])).collect();
    assert_eq!(subjects, ["Echo invoice", "Delta notes", "Charlie report", "Bravo invoice", "Alpha report"]);
}

#[tokio::test]
async fn ties_in_a_sort_break_in_the_direction_of_the_first_key() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    seed_inbox(&e, acct).await;
    let cols = [t::SUBJECT];
    for (descending, expect_first) in [(0u8, "Alpha report"), (1u8, "Echo invoice")] {
        let mut ol = open_inbox_table(&e, &cols).await;
        // Every message has the same sender name: only the tie-breaker orders them.
        ol.exec(sort_many(2, &[(t::SENDER_NAME, descending)], 0, 0)).await;
        let (_, rows) = parse_rows(&ol.exec(query_rows(2, true, 1)).await, &cols);
        assert_eq!(text(&rows[0][0]), expect_first);
    }
}

#[tokio::test]
async fn sorting_by_the_subject_fails_when_the_table_is_read() {
    // The subject is computed from prefix and normalized subject; the query planner finds no index
    // (QueryPlanner "Failed to build a query plan", ecTooComplex). The lab answers SortTable fine and QueryRows with it.
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    seed_inbox(&e, acct).await;
    let cols = [t::SUBJECT];
    let mut ol = open_inbox_table(&e, &cols).await;
    assert_eq!(result_code(&ol.exec(sort_many(2, &[(t::SUBJECT, 0)], 0, 0)).await, id::SORT_TABLE), 0);
    assert_eq!(result_code(&ol.exec(query_rows(2, true, 5)).await, id::QUERY_ROWS), EC_TOO_COMPLEX);
    let mut w = Writer::new();
    hdr(&mut w, id::QUERY_POSITION, 2, None);
    assert_eq!(result_code(&ol.exec(w.into_vec()).await, id::QUERY_POSITION), EC_TOO_COMPLEX);
    // Another sort order makes the table readable again.
    assert_eq!(result_code(&ol.exec(sort_many(2, &[(t::NORMALIZED_SUBJECT, 0)], 0, 0)).await, id::SORT_TABLE), 0);
    let (_, rows) = parse_rows(&ol.exec(query_rows(2, true, 5)).await, &cols);
    assert_eq!(rows.len(), 5);
}

#[test]
fn sort_requests_are_validated_like_the_original() {
    let table = TableObj::new(Source::Contents { folder: 1, associated: false });
    let k = |tag: PropTag, order: u8| (tag, order);
    let parse = |raw: &[(PropTag, u8)], c: usize, x: usize| crate::rop_table::parse_sort_for_test(&table, raw, c, x);
    // More than six keys.
    let many: Vec<_> = (0..7).map(|i| k(PropTag::new(0x6000 + i, pt::LONG), 0)).collect();
    assert_eq!(parse(&many, 0, 0), Err(EC_TOO_COMPLEX));
    // Categories need keys, expanded counts need categories.
    assert_eq!(parse(&[k(t::SENDER_NAME, 0)], 2, 0), Err(EC_TOO_COMPLEX));
    assert_eq!(parse(&[k(t::SENDER_NAME, 0)], 1, 2), Err(crate::props::ec::INVALID_PARAMETER));
    // Five category levels are too many headers.
    let five: Vec<_> = (0..5).map(|i| k(PropTag::new(0x6000 + i, pt::LONG), 0)).collect();
    assert_eq!(parse(&five, 5, 0), Err(EC_TOO_COMPLEX));
    // A multi-valued key needs the MVI flag; the flag alone is invalid.
    assert_eq!(parse(&[k(PropTag::new(0x6001, pt::UNICODE | pt::MV), 0)], 0, 0), Err(EC_TOO_COMPLEX));
    assert_eq!(parse(&[k(PropTag::new(0x6001, pt::UNICODE | pt::MVI), 0)], 0, 0), Err(crate::props::ec::INVALID_PARAMETER));
    // Unspecified types never sort.
    assert_eq!(parse(&[k(PropTag::new(0x6001, pt::UNSPECIFIED), 0)], 0, 0), Err(crate::props::ec::INVALID_PARAMETER));
    // A header override must follow a category key.
    assert_eq!(parse(&[k(t::SENDER_NAME, 0), k(t::MESSAGE_SIZE, 4)], 0, 0), Err(EC_TOO_COMPLEX));
    let ok = parse(&[k(t::SENDER_NAME, 0), k(t::MESSAGE_SIZE, 4), k(t::NORMALIZED_SUBJECT, 0)], 1, 0).unwrap().unwrap();
    assert_eq!(ok.0.len(), 2, "the override is not a sort key");
    assert_eq!(ok.1.as_ref().unwrap().count, 1);
    assert!(ok.1.unwrap().overrides[0].is_some());
    // No keys: nothing changes.
    assert_eq!(parse(&[], 0, 0), Ok(None));
}

#[tokio::test]
async fn categorized_view_has_header_rows_that_expand_and_collapse() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    seed_inbox(&e, acct).await;
    let cols = [t::SUBJECT, ROW_TYPE, COUNT, INST_ID, t::PARENT_FOLDER_ID, PropTag::new(0x6748, pt::I8)];
    let mut ol = open_inbox_table(&e, &cols).await;
    // One category (the sender), collapsed.
    let keys = [(t::SENDER_NAME, 0u8), (t::NORMALIZED_SUBJECT, 0)];
    assert_eq!(result_code(&ol.exec(sort_many(2, &keys, 1, 0)).await, id::SORT_TABLE), 0);
    ol.exec(rewind(2)).await;
    let (_, rows) = parse_rows(&ol.exec(query_rows(2, true, 50)).await, &cols);
    assert_eq!(rows.len(), 1, "only the header");
    assert_eq!(val(&rows[0][1]), &PropValue::I32(4), "collapsed header");
    assert_eq!(val(&rows[0][2]), &PropValue::I32(5), "five messages below");
    // The view's folder.
    let inbox = PropValue::I64(crate::ids::fid_for_folder_row(crate::scenario_tests::inbox_row(&e, acct).await).raw() as i64);
    assert_eq!((val(&rows[0][4]), val(&rows[0][5])), (&inbox, &inbox));
    let PropValue::I64(cat) = *val(&rows[0][3]) else { panic!() };
    // Expand: five rows appear.
    let mut w = Writer::new();
    hdr(&mut w, id::EXPAND_ROW, 2, None);
    w.u16(0).u64(0x1234);
    assert_eq!(result_code(&ol.exec(w.into_vec()).await, id::EXPAND_ROW), crate::props::ec::NOT_FOUND, "unknown category");
    let mut w = Writer::new();
    hdr(&mut w, id::EXPAND_ROW, 2, None);
    w.u16(0).u64(cat as u64);
    let out = ol.exec(w.into_vec()).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::EXPAND_ROW);
    assert_eq!(rsp.code, 0);
    assert_eq!(rsp.r.clone().u32().unwrap(), 5);
    ol.exec(rewind(2)).await;
    let (_, rows) = parse_rows(&ol.exec(query_rows(2, true, 50)).await, &cols);
    assert_eq!(rows.len(), 6);
    assert_eq!(val(&rows[0][1]), &PropValue::I32(3), "expanded header");
    assert_eq!(val(&rows[1][1]), &PropValue::I32(1), "leaf row");
    assert_eq!(text(&rows[1][0]), "Alpha report");
    // Expanding twice is refused.
    let mut w = Writer::new();
    hdr(&mut w, id::EXPAND_ROW, 2, None);
    w.u16(0).u64(cat as u64);
    assert_eq!(result_code(&ol.exec(w.into_vec()).await, id::EXPAND_ROW), EC_NOT_COLLAPSED);
    // The collapse state remembers the expansion; collapsing and setting it brings the leaves back.
    let mut w = Writer::new();
    hdr(&mut w, id::GET_COLLAPSE_STATE, 2, None);
    w.u64(cat as u64).u32(0);
    let out = ol.exec(w.into_vec()).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::GET_COLLAPSE_STATE);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    let n = b.u16().unwrap() as usize;
    let state = b.bytes(n).unwrap().to_vec();
    let out = ol.exec(simple_u64(id::COLLAPSE_ROW, 2, cat as u64)).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::COLLAPSE_ROW);
    assert_eq!((rsp.code, rsp.r.clone().u32().unwrap()), (0, 5));
    assert_eq!(result_code(&ol.exec(simple_u64(id::COLLAPSE_ROW, 2, cat as u64)).await, id::COLLAPSE_ROW), EC_NOT_EXPANDED);
    ol.exec(rewind(2)).await;
    let (_, rows) = parse_rows(&ol.exec(query_rows(2, true, 50)).await, &cols);
    assert_eq!(rows.len(), 1);
    let mut w = Writer::new();
    hdr(&mut w, id::SET_COLLAPSE_STATE, 2, None);
    w.u16(state.len() as u16).bytes(&state);
    assert_eq!(result_code(&ol.exec(w.into_vec()).await, id::SET_COLLAPSE_STATE), 0);
    ol.exec(rewind(2)).await;
    let (_, rows) = parse_rows(&ol.exec(query_rows(2, true, 50)).await, &cols);
    assert_eq!(rows.len(), 6, "state restored");
    // A damaged state is refused.
    let mut w = Writer::new();
    hdr(&mut w, id::SET_COLLAPSE_STATE, 2, None);
    w.u16(4).bytes(&[1, 2, 3, 4]);
    assert_eq!(result_code(&ol.exec(w.into_vec()).await, id::SET_COLLAPSE_STATE), EC_INVALID_COLLAPSE_STATE);
    // A plain sort removes the categories again.
    ol.exec(sort_many(2, &[(t::NORMALIZED_SUBJECT, 0)], 0, 0)).await;
    ol.exec(rewind(2)).await;
    let (_, rows) = parse_rows(&ol.exec(query_rows(2, true, 50)).await, &cols);
    assert_eq!(rows.len(), 5);
}

#[tokio::test]
async fn restrictions_the_store_cannot_evaluate_are_refused() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    seed_inbox(&e, acct).await;
    let cols = [t::SUBJECT];
    let mut ol = open_inbox_table(&e, &cols).await;
    let ns = 0x8004_0102;
    // A property id in the named range nobody registered.
    let r = property_restriction(4, PropTag::new(0x9ABC, pt::UNICODE), &PropValue::Unicode("x".into()));
    assert_eq!(result_code(&ol.exec(restrict(2, &r)).await, id::RESTRICT), ns);
    // A property the schema defines with another type.
    let r = property_restriction(4, PropTag::new(0x0037, pt::LONG), &PropValue::I32(5));
    assert_eq!(result_code(&ol.exec(restrict(2, &r)).await, id::RESTRICT), ns);
    let r = property_restriction(4, PropTag::new(0x3A40, pt::UNICODE), &PropValue::Unicode("x".into()));
    assert_eq!(result_code(&ol.exec(restrict(2, &r)).await, id::RESTRICT), ns);
    // The right type, and an id the store knows nothing about, are fine.
    let r = property_restriction(4, t::SUBJECT, &PropValue::Unicode("Alpha report".into()));
    assert_eq!(result_code(&ol.exec(restrict(2, &r)).await, id::RESTRICT), 0);
    let r = property_restriction(4, PropTag::new(0x7777, pt::UNICODE), &PropValue::Unicode("x".into()));
    assert_eq!(result_code(&ol.exec(restrict(2, &r)).await, id::RESTRICT), 0);
    let _ = Style::Rop;
}
