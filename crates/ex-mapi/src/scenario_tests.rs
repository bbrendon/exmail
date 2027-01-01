//! Outlook online-mode scenarios over real MAPI/HTTP requests, plus ROP and table engine tests.

use crate::ptags as t;
use crate::tests::{EMSMDB, Env, connect, env, execute_body, logon_rop, mapi};
use crate::{
    ext::{self, Encoding, RopBuffer},
    ids::{StoreId, fid_for_folder_row, mid_for_item_row},
    props::{Cell, PropTag, PropValue, Style, ec, pt, read_row},
    rop::INVALID_HANDLE,
    ropids as id,
    wire::{Reader, Writer},
};
use chrono::{TimeZone, Utc};
use ex_store::{Flags, FolderRole};

pub(crate) const ALICE: &str = "alice@example.test";
pub(crate) const BOB: &str = "bob@example.test";

/// An Outlook-like client: one HTTP session, a client-side handle table, helpers to build ROP requests.
pub(crate) struct Ol<'a> {
    pub(crate) e: &'a Env,
    pub(crate) user: &'static str,
    pub(crate) ctx: String,
    pub(crate) seq: String,
    pub(crate) hs: Vec<u32>,
    pub(crate) fids: Vec<StoreId>,
}

/// A parsed response ROP: id, handle index, result, and the reader positioned at the body.
pub(crate) struct Rsp<'a> {
    pub(crate) r: Reader<'a>,
    pub(crate) code: u32,
}

impl<'a> Rsp<'a> {
    pub(crate) fn next(r: &mut Reader<'a>, expect: u8) -> Rsp<'a> {
        let rop = r.u8().unwrap();
        assert_eq!(rop, expect, "response rop id");
        let _idx = r.u8().unwrap();
        let code = r.u32().unwrap();
        Rsp { r: r.clone(), code }
    }
}

impl<'a> Ol<'a> {
    pub(crate) async fn start(e: &'a Env, user: &'static str) -> Ol<'a> {
        let (ctx, seq) = connect(e, user).await;
        let mut ol = Ol { e, user, ctx, seq, hs: vec![INVALID_HANDLE; 12], fids: Vec::new() };
        let out = ol.exec(logon_rop()).await;
        let mut r = Reader::new(&out);
        assert_eq!((r.u8().unwrap(), r.u8().unwrap(), r.u32().unwrap()), (id::LOGON, 0, 0));
        r.u8().unwrap();
        for _ in 0..13 {
            ol.fids.push(StoreId::read(&mut r).unwrap());
        }
        ol
    }

    /// Executes ROPs with the current handle table; returns the response ROP bytes.
    pub(crate) async fn exec(&mut self, rops: Vec<u8>) -> Vec<u8> {
        let body = execute_body(rops, self.hs.clone(), 0, Encoding::PLAIN);
        let r = mapi(self.e, self.user, EMSMDB, "Execute", &[("MapiContext", &self.ctx), ("MapiSequence", &self.seq)], body).await;
        assert_eq!(r.code(), 0, "execute response code");
        self.seq = r.cookie("MapiSequence");
        let (_, body) = r.split();
        let mut b = Reader::new(body);
        assert_eq!((b.u32().unwrap(), b.u32().unwrap(), b.u32().unwrap()), (0, 0, 0));
        let n = b.u32().unwrap() as usize;
        let chain = b.bytes(n).unwrap();
        let payload = ext::parse_chain(chain).unwrap().concat();
        let rb = RopBuffer::parse(&payload).unwrap();
        self.hs = rb.handles;
        rb.rops
    }

    /// Executes a request of several chained extended buffers: `first` with the handle table, then every one of `later`
    /// as a buffer of its own (`RopSize` and one ROP, no table). Returns the error code and the response ROP bytes.
    pub(crate) async fn exec_chained(&mut self, first: Vec<u8>, later: Vec<Vec<u8>>) -> (u32, Vec<u8>) {
        let mut bufs = vec![RopBuffer { rops: first, handles: self.hs.clone() }.encode()];
        bufs.extend(later.into_iter().map(|rops| RopBuffer { rops, handles: Vec::new() }.encode()));
        let chain = ext::build_chain(&bufs, Encoding::PLAIN).unwrap();
        let mut w = Writer::new();
        w.u32(0).u32(chain.len() as u32).bytes(&chain).u32(0x10000).u32(0);
        let r = mapi(self.e, self.user, EMSMDB, "Execute", &[("MapiContext", &self.ctx), ("MapiSequence", &self.seq)], w.into_vec()).await;
        assert_eq!(r.code(), 0, "execute response code");
        self.seq = r.cookie("MapiSequence");
        let (_, body) = r.split();
        let mut b = Reader::new(body);
        b.u32().unwrap();
        let error = b.u32().unwrap();
        b.u32().unwrap();
        let n = b.u32().unwrap() as usize;
        if error != 0 {
            return (error, Vec::new());
        }
        let rb = RopBuffer::parse(&ext::parse_chain(b.bytes(n).unwrap()).unwrap().concat()).unwrap();
        assert_eq!(rb.handles.len(), self.hs.len(), "the handle table comes back as it was sent");
        self.hs = rb.handles;
        (error, rb.rops)
    }

    pub(crate) fn inbox(&self) -> StoreId {
        self.fids[4]
    }
}

pub(crate) fn hdr(w: &mut Writer, rop: u8, in_idx: u8, out_idx: Option<u8>) {
    w.u8(rop).u8(0).u8(in_idx);
    if let Some(o) = out_idx {
        w.u8(o);
    }
}

pub(crate) fn open_folder(in_idx: u8, out_idx: u8, fid: StoreId) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::OPEN_FOLDER, in_idx, Some(out_idx));
    fid.write(&mut w);
    w.u8(0);
    w.into_vec()
}

/// RopCreateFolder of a generic folder under the handle `parent`; returns the folder's FID.
async fn create_generic_folder(ol: &mut Ol<'_>, parent: u8, out: u8, name: &str) -> StoreId {
    let mut cf = Writer::new();
    hdr(&mut cf, id::CREATE_FOLDER, parent, Some(out));
    cf.u8(1).u8(1).u8(0).u8(0).utf16z(name).utf16z("");
    let out = ol.exec(cf.into_vec()).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::CREATE_FOLDER);
    assert_eq!(rsp.code, 0, "CreateFolder {name} failed");
    let mut b = rsp.r;
    let fid = StoreId::read(&mut b).unwrap();
    assert_eq!(b.u8().unwrap(), 0, "{name} is not an existing folder");
    fid
}

pub(crate) fn contents_table(in_idx: u8, out_idx: u8, flags: u8) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::GET_CONTENTS_TABLE, in_idx, Some(out_idx));
    w.u8(flags);
    w.into_vec()
}

pub(crate) fn hierarchy_table(in_idx: u8, out_idx: u8, flags: u8) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::GET_HIERARCHY_TABLE, in_idx, Some(out_idx));
    w.u8(flags);
    w.into_vec()
}

pub(crate) fn set_columns(idx: u8, cols: &[PropTag]) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::SET_COLUMNS, idx, None);
    w.u8(0).u16(cols.len() as u16);
    for c in cols {
        w.u32(c.0);
    }
    w.into_vec()
}

pub(crate) fn sort_table(idx: u8, tag: PropTag, descending: bool) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::SORT_TABLE, idx, None);
    w.u8(0).u16(1).u16(0).u16(0).u32(tag.0).u8(u8::from(descending));
    w.into_vec()
}

pub(crate) fn query_rows(idx: u8, forward: bool, count: u16) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::QUERY_ROWS, idx, None);
    w.u8(0).u8(u8::from(forward)).u16(count);
    w.into_vec()
}

pub(crate) fn restrict(idx: u8, restriction: &[u8]) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::RESTRICT, idx, None);
    w.u8(0).u16(restriction.len() as u16).bytes(restriction);
    w.into_vec()
}

pub(crate) fn property_restriction(relop: u8, tag: PropTag, v: &PropValue) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(4).u8(relop).u32(tag.0);
    v.write_tagged(&mut w, tag.id(), Style::Rop);
    w.into_vec()
}

pub(crate) fn content_restriction(tag: PropTag, text: &str) -> Vec<u8> {
    let mut w = Writer::new();
    // Substring, ignore case.
    w.u8(3).u32(0x0001_0001).u32(tag.0);
    PropValue::Unicode(text.into()).write_tagged(&mut w, tag.id(), Style::Rop);
    w.into_vec()
}

pub(crate) fn get_props(idx: u8, tags: &[PropTag]) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::GET_PROPERTIES_SPECIFIC, idx, None);
    w.u16(0).u16(1).u16(tags.len() as u16);
    for g in tags {
        w.u32(g.0);
    }
    w.into_vec()
}

pub(crate) fn set_props(idx: u8, props: &[(PropTag, PropValue)]) -> Vec<u8> {
    let mut body = Writer::new();
    body.u16(props.len() as u16);
    for (tag, v) in props {
        v.write_tagged(&mut body, tag.id(), Style::Rop);
    }
    let mut w = Writer::new();
    hdr(&mut w, id::SET_PROPERTIES, idx, None);
    w.u16(body.len() as u16).bytes(body.as_slice());
    w.into_vec()
}

pub(crate) fn open_message(in_idx: u8, out_idx: u8, fid: StoreId, mid: StoreId) -> Vec<u8> {
    open_message_mode(in_idx, out_idx, fid, mid, 0)
}

/// RopOpenMessage with an OpenModeFlags value (0 read-only, 1 read-write, 3 best access).
pub(crate) fn open_message_mode(in_idx: u8, out_idx: u8, fid: StoreId, mid: StoreId, mode: u8) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::OPEN_MESSAGE, in_idx, Some(out_idx));
    w.u16(0x04E4);
    fid.write(&mut w);
    w.u8(mode);
    mid.write(&mut w);
    w.into_vec()
}

fn open_stream(in_idx: u8, out_idx: u8, tag: PropTag, mode: u8) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::OPEN_STREAM, in_idx, Some(out_idx));
    w.u32(tag.0).u8(mode);
    w.into_vec()
}

fn read_stream(idx: u8, n: u16) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::READ_STREAM, idx, None);
    w.u16(n);
    w.into_vec()
}

pub(crate) fn create_message(in_idx: u8, out_idx: u8, fid: StoreId) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::CREATE_MESSAGE, in_idx, Some(out_idx));
    w.u16(0x04E4);
    fid.write(&mut w);
    w.u8(0);
    w.into_vec()
}

pub(crate) fn save_changes(resp_idx: u8, in_idx: u8) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(id::SAVE_CHANGES_MESSAGE).u8(0).u8(resp_idx).u8(in_idx).u8(0x0C);
    w.into_vec()
}

/// A ModifyRecipients request with one SMTP recipient per `(row id, type, name, address)`.
pub(crate) fn modify_recipients(idx: u8, rows: &[(u32, u8, &str, &str)]) -> Vec<u8> {
    let cols = [PropTag::new(0x3001, pt::UNICODE), PropTag::new(0x3003, pt::UNICODE)];
    let mut w = Writer::new();
    hdr(&mut w, id::MODIFY_RECIPIENTS, idx, None);
    w.u16(cols.len() as u16);
    for c in cols {
        w.u32(c.0);
    }
    w.u16(rows.len() as u16);
    for (row_id, ty, name, addr) in rows {
        let mut row = Writer::new();
        row.u16(0x0003 | 0x0008 | 0x0010 | 0x0200).utf16z(addr).utf16z(name);
        row.u16(cols.len() as u16);
        crate::props::write_row(&mut row, &cols, &[Cell::Value(PropValue::Unicode((*name).into())), Cell::Value(PropValue::Unicode((*addr).into()))], Style::Rop);
        w.u32(*row_id).u8(*ty).u16(row.len() as u16).bytes(row.as_slice());
    }
    w.into_vec()
}

pub(crate) fn simple(rop: u8, idx: u8, extra: &[u8]) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, rop, idx, None);
    w.bytes(extra);
    w.into_vec()
}

pub(crate) fn mid_list(mids: &[StoreId]) -> Vec<u8> {
    let mut w = Writer::new();
    w.u16(mids.len() as u16);
    for m in mids {
        m.write(&mut w);
    }
    w.into_vec()
}

pub(crate) fn lid_of(d: &crate::named::NamedDef) -> u32 {
    d.lid.unwrap_or(0)
}

pub(crate) fn delivery(y: i32, m: u32, d: u32) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, 12, 0, 0).unwrap()
}

pub(crate) fn mail(from: &str, to: &str, subject: &str, body: &str) -> Vec<u8> {
    format!("From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nDate: Mon, 02 Jan 2023 12:00:00 +0000\r\nMessage-ID: <{}@x.test>\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n", subject.replace(' ', "-")).into_bytes()
}

pub(crate) async fn account_id(e: &Env, addr: &str) -> i64 {
    e.state.store.account_by_address(addr).await.unwrap().unwrap().id
}

pub(crate) async fn inbox_row(e: &Env, acct: i64) -> i64 {
    e.state.store.folder_by_role(acct, FolderRole::Inbox).await.unwrap().id
}

/// Reads `rows` property rows with `cols` from a QueryRows response.
pub(crate) fn parse_rows(out: &[u8], cols: &[PropTag]) -> (u8, Vec<Vec<Cell>>) {
    let mut r = Reader::new(out);
    let rsp = Rsp::next(&mut r, id::QUERY_ROWS);
    assert_eq!(rsp.code, 0);
    let mut r = rsp.r;
    let origin = r.u8().unwrap();
    let n = r.u16().unwrap();
    let rows = (0..n).map(|_| read_row(&mut r, cols, Style::Rop).unwrap()).collect();
    (origin, rows)
}

pub(crate) fn val(c: &Cell) -> &PropValue {
    match c {
        Cell::Value(v) => v,
        other => panic!("expected a value, got {other:?}"),
    }
}

pub(crate) fn text(c: &Cell) -> String {
    val(c).as_str().unwrap().to_owned()
}

/// Seeds five Inbox messages with ascending delivery dates and returns their item rows.
pub(crate) async fn seed_inbox(e: &Env, acct: i64) -> Vec<i64> {
    let inbox = inbox_row(e, acct).await;
    let mut ids = Vec::new();
    for (i, (subject, body)) in [("Alpha report", "first body"), ("Bravo invoice", "second body"), ("Charlie report", "third body"), ("Delta notes", "fourth body"), ("Echo invoice", "fifth body")].iter().enumerate() {
        let raw = mail("Carol <carol@example.test>", "alice@example.test", subject, body);
        let it = e.state.store.append_message(acct, inbox, &raw, Flags::default(), &[], Some(delivery(2023, 1, 10 + i as u32))).await.unwrap();
        ids.push(it.id);
    }
    ids
}

// ---- scenarios ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn inbox_contents_table_sorted_by_delivery_time_descending() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    seed_inbox(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;

    // Open the Inbox from the logon object and read the hierarchy of the IPM subtree.
    let out = ol.exec(open_folder(0, 1, ol.inbox())).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::OPEN_FOLDER);
    assert_eq!(rsp.code, 0);
    assert_ne!(ol.hs[1], INVALID_HANDLE);

    let cols = [t::MID, t::SUBJECT, t::MESSAGE_FLAGS, t::MESSAGE_DELIVERY_TIME, t::SENDER_NAME, t::HAS_ATTACHMENTS, t::MESSAGE_CLASS];
    let mut req = contents_table(1, 2, 0);
    req.extend(set_columns(2, &cols));
    req.extend(sort_table(2, t::MESSAGE_DELIVERY_TIME, true));
    req.extend(query_rows(2, true, 50));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::GET_CONTENTS_TABLE);
    assert_eq!(rsp.code, 0);
    assert_eq!(rsp.r.clone().u32().unwrap(), 5, "row count");
    r.skip(4).unwrap();
    assert_eq!(Rsp::next(&mut r, id::SET_COLUMNS).code, 0);
    r.skip(1).unwrap();
    assert_eq!(Rsp::next(&mut r, id::SORT_TABLE).code, 0);
    r.skip(1).unwrap();
    let rest = r.rest();
    let (origin, rows) = parse_rows(rest, &cols);
    assert_eq!(origin, 2, "cursor reached the end");
    let subjects: Vec<String> = rows.iter().map(|r| text(&r[1])).collect();
    assert_eq!(subjects, ["Echo invoice", "Delta notes", "Charlie report", "Bravo invoice", "Alpha report"]);
    // Unread, no attachment, IPM.Note from Carol.
    assert_eq!(val(&rows[0][2]), &PropValue::I32(0x02));
    assert_eq!(text(&rows[0][4]), "Carol");
    assert_eq!(val(&rows[0][5]), &PropValue::Bool(false));
    assert_eq!(text(&rows[0][6]), "IPM.Note");
    // MIDs are distinct and decode to the store's item rows.
    let mids: Vec<i64> = rows.iter().map(|r| match val(&r[0]) {
        PropValue::I64(n) => *n,
        o => panic!("{o:?}"),
    }).collect();
    assert_eq!(mids.iter().collect::<std::collections::HashSet<_>>().len(), 5);
    // The delivery time of the newest message is the one appended.
    assert_eq!(val(&rows[0][3]), &PropValue::SysTime(crate::pv::filetime(delivery(2023, 1, 14))));
}

#[tokio::test]
async fn table_restrictions_bookmarks_seek_find_and_backward_reads() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    seed_inbox(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let cols = [t::SUBJECT];
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(contents_table(1, 2, 0));
    req.extend(set_columns(2, &cols));
    req.extend(sort_table(2, t::NORMALIZED_SUBJECT, false));
    ol.exec(req).await;

    // Ascending by subject, read the first two, then the cursor sits at 2.
    let out = ol.exec(query_rows(2, true, 2)).await;
    let (origin, rows) = parse_rows(&out, &cols);
    assert_eq!((origin, rows.len()), (1, 2));
    assert_eq!(text(&rows[0][0]), "Alpha report");

    // Bookmark at row 2 (Charlie), move on, seek back to the bookmark.
    let out = ol.exec(simple(id::CREATE_BOOKMARK, 2, &[])).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::CREATE_BOOKMARK);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    let n = b.u16().unwrap() as usize;
    let bookmark = b.bytes(n).unwrap().to_vec();
    ol.exec(query_rows(2, true, 2)).await;
    let mut req = Writer::new();
    hdr(&mut req, id::SEEK_ROW_BOOKMARK, 2, None);
    req.u16(bookmark.len() as u16).bytes(&bookmark).i32(1).u8(1);
    let out = ol.exec(req.into_vec()).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::SEEK_ROW_BOOKMARK);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    assert_eq!((b.u8().unwrap(), b.u8().unwrap(), b.i32().unwrap()), (0, 0, 1));
    let (_, rows) = parse_rows(&ol.exec(query_rows(2, true, 1)).await, &cols);
    assert_eq!(text(&rows[0][0]), "Delta notes");

    // Backward read from the cursor (after Delta): the window before it, in natural order.
    let (origin, rows) = parse_rows(&ol.exec(query_rows(2, false, 2)).await, &cols);
    assert_eq!(rows.iter().map(|r| text(&r[0])).collect::<Vec<_>>(), ["Charlie report", "Delta notes"]);
    assert_eq!(origin, 1);

    // QueryPosition and SeekRow from the end.
    let mut req = Writer::new();
    hdr(&mut req, id::SEEK_ROW, 2, None);
    req.u8(2).i32(-1).u8(1);
    let out = ol.exec(req.into_vec()).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::SEEK_ROW);
    let mut b = rsp.r;
    assert_eq!((b.u8().unwrap(), b.i32().unwrap()), (0, -1));
    let out = ol.exec(simple(id::QUERY_POSITION, 2, &[])).await;
    let mut r = Reader::new(&out);
    let mut b = Rsp::next(&mut r, id::QUERY_POSITION).r;
    assert_eq!((b.u32().unwrap(), b.u32().unwrap()), (4, 5));

    // FindRow from the beginning with a content restriction.
    let mut req = Writer::new();
    hdr(&mut req, id::FIND_ROW, 2, None);
    let res = content_restriction(t::SUBJECT, "invoice");
    req.u8(0).u16(res.len() as u16).bytes(&res).u8(0).u16(0);
    let out = ol.exec(req.into_vec()).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::FIND_ROW);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    assert_eq!((b.u8().unwrap(), b.u8().unwrap()), (0, 1));
    let row = read_row(&mut b, &cols, Style::Rop).unwrap();
    assert_eq!(text(&row[0]), "Bravo invoice");

    // Restrict to subjects containing "report", seek to the start and read: two rows.
    ol.exec(restrict(2, &content_restriction(t::SUBJECT, "report"))).await;
    let mut req = Writer::new();
    hdr(&mut req, id::SEEK_ROW, 2, None);
    req.u8(0).i32(0).u8(1);
    let mut req = req.into_vec();
    req.extend(query_rows(2, true, 10));
    let out = ol.exec(req).await;
    let (_, rows) = parse_rows(&out[11..], &cols);
    assert_eq!(rows.iter().map(|r| text(&r[0])).collect::<Vec<_>>(), ["Alpha report", "Charlie report"]);

    // A property restriction on the flags (unread) keeps all; an impossible one empties the table.
    let impossible = property_restriction(4, t::MESSAGE_FLAGS, &PropValue::I32(0x7F));
    ol.exec(restrict(2, &impossible)).await;
    let out = ol.exec(simple(id::QUERY_POSITION, 2, &[])).await;
    let mut r = Reader::new(&out);
    let mut b = Rsp::next(&mut r, id::QUERY_POSITION).r;
    assert_eq!((b.u32().unwrap(), b.u32().unwrap()), (0, 0));
    // Removing the restriction brings everything back.
    ol.exec(restrict(2, &[])).await;
    let out = ol.exec(simple(id::QUERY_POSITION, 2, &[])).await;
    let mut r = Reader::new(&out);
    let mut b = Rsp::next(&mut r, id::QUERY_POSITION).r;
    let (_num, den) = (b.u32().unwrap(), b.u32().unwrap());
    assert_eq!(den, 5);
}

/// What Outlook asks the logon object before it synchronizes (lab: tests/live/mapi_replay.py): WantUnicode is 0, the string tag
/// is PtypString and still comes back as UTF-16; the replid/GUID map, the mailbox DS GUID and the indexing flag exist.
#[tokio::test]
async fn logon_properties_outlook_reads_before_the_sync() {
    let e = env().await;
    let ol = &mut Ol::start(&e, ALICE).await;
    let tags = [PropTag::new(0x661C, pt::UNICODE), PropTag::new(0x6638, pt::BINARY), PropTag::new(0x6707, pt::BINARY), PropTag::new(0x0E5C, pt::BOOLEAN), PropTag::new(0x3001, pt::UNSPECIFIED)];
    let mut w = Writer::new();
    hdr(&mut w, id::GET_PROPERTIES_SPECIFIC, 0, None);
    w.u16(0).u16(0).u16(tags.len() as u16);
    for g in &tags {
        w.u32(g.0);
    }
    let out = ol.exec(w.into_vec()).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    let row = read_row(&mut b, &tags, Style::Rop).unwrap();
    assert!(matches!(val(&row[0]), PropValue::Unicode(s) if !s.is_empty()), "{:?}", row[0]);
    match val(&row[1]) {
        PropValue::Binary(m) => {
            assert_eq!(m.len(), 18);
            assert_eq!(&m[..2], &[1, 0]);
        }
        o => panic!("{o:?}"),
    }
    assert!(matches!(val(&row[2]), PropValue::Binary(g) if g.len() == 16));
    assert_eq!(val(&row[3]), &PropValue::Bool(true));
    // PtypUnspecified with WantUnicode 0: the 8-bit type.
    assert!(matches!(val(&row[4]), PropValue::Str8(_)), "{:?}", row[4]);
}

#[tokio::test]
async fn hierarchy_table_lists_the_folder_tree_with_depth() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let ol = &mut Ol::start(&e, ALICE).await;
    let ipm = ol.fids[3];
    let cols = [t::DISPLAY_NAME, t::FOLDER_ID, t::CONTENT_COUNT, t::SUBFOLDERS, t::CONTAINER_CLASS];
    let mut req = open_folder(0, 1, ipm);
    req.extend(hierarchy_table(1, 2, 0));
    req.extend(set_columns(2, &cols));
    req.extend(query_rows(2, true, 100));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    Rsp::next(&mut r, id::GET_HIERARCHY_TABLE);
    r.skip(4).unwrap();
    Rsp::next(&mut r, id::SET_COLUMNS);
    r.skip(1).unwrap();
    let (_, rows) = parse_rows(r.rest(), &cols);
    let names: Vec<String> = rows.iter().map(|r| text(&r[0])).collect();
    for want in ["Inbox", "Drafts", "Sent Items", "Deleted Items", "Calendar", "Contacts", "Tasks", "Notes"] {
        assert!(names.iter().any(|n| n == want), "{want} missing from {names:?}");
    }
    // Internal folders such as Common Views are not under the IPM subtree, and IMAP-hidden ones stay hidden.
    assert!(!names.iter().any(|n| n == "Common Views"));
    let _ = acct;
}

#[tokio::test]
async fn open_message_and_read_the_body_by_property_and_by_stream() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let mid = mid_for_item_row(ids[0]);
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(open_message(0, 2, ol.inbox(), mid));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    let rsp = Rsp::next(&mut r, id::OPEN_MESSAGE);
    assert_eq!(rsp.code, 0, "OpenMessage");
    let mut b = rsp.r;
    assert_eq!(b.u8().unwrap(), 1, "HasNamedProperties");
    // Subject prefix: none, normalized subject: the whole subject, in "reduced Unicode" (type 3) as on the lab.
    assert_eq!(b.u8().unwrap(), 1);
    assert_eq!(b.u8().unwrap(), 3);
    assert_eq!(b.cstr().unwrap(), b"Alpha report");
    assert_eq!(b.u16().unwrap(), 1, "one recipient");

    let tags = [t::SUBJECT, t::BODY, t::SENDER_NAME, t::SENDER_EMAIL_ADDRESS, t::SENDER_SMTP_ADDRESS, t::DISPLAY_TO, t::IMPORTANCE, t::CHANGE_KEY, t::NATIVE_BODY, t::INTERNET_MESSAGE_ID];
    let out = ol.exec(get_props(2, &tags)).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    let row = read_row(&mut b, &tags, Style::Rop).unwrap();
    assert_eq!(text(&row[0]), "Alpha report");
    assert_eq!(text(&row[1]).trim_end(), "first body");
    assert_eq!(text(&row[2]), "Carol");
    assert_eq!(text(&row[4]), "carol@example.test");
    assert_eq!(text(&row[5]), "alice@example.test");
    assert_eq!(val(&row[6]), &PropValue::I32(1));
    // CHANGE_KEY: 16-byte GUID plus a 6-byte big-endian counter.
    match val(&row[7]) {
        PropValue::Binary(b) => assert_eq!(b.len(), 22),
        o => panic!("{o:?}"),
    }
    assert_eq!(val(&row[8]), &PropValue::I32(1));

    // The body through a stream (UTF-16LE, no terminator).
    let mut req = open_stream(2, 3, t::BODY, 0);
    req.extend(read_stream(3, 4096));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::OPEN_STREAM);
    assert_eq!(rsp.code, 0);
    let size = rsp.r.clone().u32().unwrap() as usize;
    r.skip(4).unwrap();
    let rsp = Rsp::next(&mut r, id::READ_STREAM);
    let mut b = rsp.r;
    let n = b.u16().unwrap() as usize;
    assert_eq!(n, size);
    let data = b.bytes(n).unwrap();
    let units: Vec<u16> = data.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    assert_eq!(String::from_utf16(&units).unwrap().trim_end(), "first body");

    // Exchange (RopHandler.OpenStream): a folder streams Binary properties only, an unknown open mode is not
    // supported, and OpenSoftDeleted needs Create or ReadWrite (the lab: PR_SECURITY_DESCRIPTOR_AS_XML on a folder).
    for (idx, tag, mode, code) in [
        (1, PropTag::new(0x0E6A, pt::UNICODE), 0, crate::rop::EC_NO_SUPPORT),
        (2, t::BODY, 4, crate::rop::EC_ACCESS_DENIED),
        (2, t::BODY, 8, crate::rop::EC_NO_SUPPORT),
        // The input is a server object that is not a property bag (the stream opened above): ecNotSupported.
        (3, t::BODY, 0, crate::rop::EC_NO_SUPPORT),
    ] {
        let out = ol.exec(open_stream(idx, 5, tag, mode)).await;
        assert_eq!(Rsp::next(&mut Reader::new(&out), id::OPEN_STREAM).code, code, "{tag:?} mode {mode}");
    }

    // A request for a missing item fails cleanly.
    let bad = mid_for_item_row(9999);
    let out = ol.exec(open_message(0, 4, ol.inbox(), bad)).await;
    assert_eq!(&out[2..6], &crate::rop::EC_NOT_FOUND.to_le_bytes());
}

/// Outlook's online-mode send (recorded against the lab): GetAddressTypes, GetTransportFolder (the Outbox), the message
/// created there, then TransportSend, which answers the sender properties and the submit time.
#[tokio::test]
async fn transport_folder_address_types_and_transport_send() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let outbox_fid = fid_for_folder_row(e.state.store.folder_by_role(alice, FolderRole::Outbox).await.unwrap().id);

    let out = ol.exec(simple(id::SET_SPOOLER, 0, &[])).await;
    assert_eq!(Rsp::next(&mut Reader::new(&out), id::SET_SPOOLER).code, 0, "SetSpooler");

    let mut req = simple(id::GET_ADDRESS_TYPES, 0, &[]);
    req.extend(simple(id::SET_TRANSPORT, 0, &[]));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::GET_ADDRESS_TYPES).code, 0);
    assert_eq!(r.u16().unwrap(), 3);
    let n = r.u16().unwrap() as usize;
    assert_eq!(r.bytes(n).unwrap(), b"EX\0SMTP\0X400\0");
    assert_eq!(Rsp::next(&mut r, id::SET_TRANSPORT).code, 0);
    assert_eq!(StoreId::read(&mut r).unwrap(), outbox_fid, "the transport folder is the Outbox");

    let mut req = create_message(0, 1, outbox_fid);
    req.extend(set_props(1, &[
        (t::MESSAGE_CLASS, PropValue::Unicode("IPM.Note".into())),
        (t::SUBJECT, PropValue::Unicode("Sent with TransportSend".into())),
        (t::BODY, PropValue::Unicode("hello".into())),
    ]));
    req.extend(modify_recipients(1, &[(0, 1, "Bob", BOB)]));
    req.extend(simple(id::TRANSPORT_SEND, 1, &[]));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::CREATE_MESSAGE).code, 0);
    r.skip(1).unwrap();
    assert_eq!(Rsp::next(&mut r, id::SET_PROPERTIES).code, 0);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::MODIFY_RECIPIENTS).code, 0);
    assert_eq!(Rsp::next(&mut r, id::TRANSPORT_SEND).code, 0, "TransportSend");
    assert_eq!(r.u8().unwrap(), 0, "properties are returned");
    let n = r.u16().unwrap();
    let mut tags = Vec::new();
    let mut vals = Vec::new();
    for _ in 0..n {
        let tag = r.u32().unwrap();
        tags.push(tag);
        vals.push(PropValue::read(&mut r, (tag & 0xFFFF) as u16, Style::Rop).unwrap());
    }
    assert_eq!(tags, [0x0C1A_001F, 0x0C19_0102, 0x0C1D_0102, 0x0042_001F, 0x0041_0102, 0x003B_0102, 0x0048_0040]);
    // The lab: an address book entry id and an `EX:` search key, both with the DN in upper case. Outlook files its Sent
    // Items copy with them beside the EX address; a one-off SMTP entry id there shows the DN in the From line.
    let dn = ex_core::ids::legacy_dn(ALICE).to_ascii_uppercase();
    let key = [b"EX:", dn.as_bytes(), b"\0"].concat();
    for (id_at, key_at) in [(1, 2), (4, 5)] {
        assert_eq!(vals[id_at], PropValue::Binary(crate::ids::address_book_entry_id(&dn)));
        assert_eq!(vals[key_at], PropValue::Binary(key.clone()));
    }
    let mut got = Vec::new();
    for _ in 0..50 {
        got = e.state.store.items(bob, inbox_row(&e, bob).await).await.unwrap();
        if !got.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(got.len(), 1, "delivered to Bob");
    assert_eq!(got[0].subject, "Sent with TransportSend");
    let store = &e.state.store;
    // Exchange's store deletes it outright (TopMessage.Delete): it is not in Recoverable Items either.
    let deletions = store.special_folder(alice, "rdeletions").await.unwrap().id;
    // After the MAPI logon Conversation History is no longer hidden (Store::reveal_logon_folders). Exchange never creates the
    // Sync Issues tree (`DefaultFoldersCatalog`: FolderNoCreator): Outlook creates it on first use and writes 0x36D8.
    for key in ["syncissues", "conflicts", "localfailures", "serverfailures"] {
        assert!(store.special_folder(alice, key).await.is_err(), "{key}");
    }
    assert!(!store.folder_by_role(alice, ex_store::FolderRole::ConversationHistory).await.unwrap().hidden);
    for (name, f) in [
        ("Outbox", store.folder_by_role(alice, FolderRole::Outbox).await.unwrap().id),
        ("Sent Items", store.folder_by_role(alice, FolderRole::SentItems).await.unwrap().id),
        ("Deletions", deletions),
    ] {
        assert!(!store.items(alice, f).await.unwrap().iter().any(|i| i.subject == "Sent with TransportSend"), "{name}");
    }
}

/// It is stored with the message and survives the save.
#[tokio::test]
async fn new_message_has_a_search_key_from_creation() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let drafts_fid = fid_for_folder_row(e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id);
    let key_of = |out: Vec<u8>, rop: u8| {
        let mut r = Reader::new(&out);
        if rop == id::CREATE_MESSAGE {
            assert_eq!(Rsp::next(&mut r, id::CREATE_MESSAGE).code, 0);
            r.skip(1).unwrap();
        }
        let rsp = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC);
        assert_eq!(rsp.code, 0);
        let mut b = rsp.r;
        let row = read_row(&mut b, &[t::SEARCH_KEY], Style::Rop).unwrap();
        match val(&row[0]) {
            PropValue::Binary(k) => k.clone(),
            o => panic!("search key: {o:?}"),
        }
    };
    let mut req = create_message(0, 1, drafts_fid);
    req.extend(get_props(1, &[t::SEARCH_KEY]));
    let before = key_of(ol.exec(req).await, id::CREATE_MESSAGE);
    // The creation time is there before the first save too.
    let out = ol.exec(get_props(1, &[t::CREATION_TIME])).await;
    let rsp = Rsp::next(&mut Reader::new(&out), id::GET_PROPERTIES_SPECIFIC);
    let mut b = rsp.r;
    let row = read_row(&mut b, &[t::CREATION_TIME], Style::Rop).unwrap();
    assert!(matches!(val(&row[0]), PropValue::SysTime(_)), "creation time of an unsaved message: {:?}", row[0]);
    assert_eq!(before.len(), 16);
    let out = ol.exec(save_changes(1, 1)).await;
    assert_eq!(Rsp::next(&mut Reader::new(&out), id::SAVE_CHANGES_MESSAGE).code, 0);
    let after = key_of(ol.exec(get_props(1, &[t::SEARCH_KEY])).await, id::GET_PROPERTIES_SPECIFIC);
    assert_eq!(after, before, "the search key given at creation is kept");

    // A second new message gets a different key.
    let other = key_of(ol.exec([create_message(0, 2, drafts_fid), get_props(2, &[t::SEARCH_KEY])].concat()).await, id::CREATE_MESSAGE);
    assert_ne!(other, before);
}

#[tokio::test]
async fn create_a_draft_save_submit_to_a_local_user() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let drafts_row = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let drafts_fid = fid_for_folder_row(drafts_row);

    let mut req = create_message(0, 1, drafts_fid);
    req.extend(set_props(1, &[
        (t::MESSAGE_CLASS, PropValue::Unicode("IPM.Note".into())),
        (t::SUBJECT, PropValue::Unicode("Lunch tomorrow?".into())),
        (t::BODY, PropValue::Unicode("Shall we meet at noon?".into())),
        (t::MESSAGE_FLAGS, PropValue::I32(0x08)),
    ]));
    req.extend(modify_recipients(1, &[(0, 1, "Bob", BOB)]));
    req.extend(save_changes(1, 1));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::CREATE_MESSAGE).code, 0);
    r.skip(1).unwrap();
    let rsp = Rsp::next(&mut r, id::SET_PROPERTIES);
    assert_eq!(rsp.code, 0);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::MODIFY_RECIPIENTS).code, 0);
    let rsp = Rsp::next(&mut r, id::SAVE_CHANGES_MESSAGE);
    assert_eq!(rsp.code, 0, "SaveChangesMessage");
    // The draft is in Drafts, flagged as a draft, with the recipient.
    let items = e.state.store.items(alice, drafts_row).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].subject, "Lunch tomorrow?");
    assert!(items[0].flags.contains(Flags::DRAFT));
    assert!(items[0].to_addrs.contains("bob@example.test"));
    assert!(e.state.store.items(bob, inbox_row(&e, bob).await).await.unwrap().is_empty());

    // Submit: the message reaches Bob's Inbox and moves to Alice's Sent Items.
    let out = ol.exec(simple(id::SUBMIT_MESSAGE, 1, &[0])).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::SUBMIT_MESSAGE).code, 0, "SubmitMessage");
    let mut got = Vec::new();
    for _ in 0..50 {
        got = e.state.store.items(bob, inbox_row(&e, bob).await).await.unwrap();
        if !got.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(got.len(), 1, "delivered to Bob");
    assert_eq!(got[0].subject, "Lunch tomorrow?");
    let sent = e.state.store.folder_by_role(alice, FolderRole::SentItems).await.unwrap().id;
    let in_sent = e.state.store.items(alice, sent).await.unwrap();
    assert_eq!(in_sent.len(), 1);
    assert!(!in_sent[0].flags.contains(Flags::DRAFT));
    assert!(e.state.store.items(alice, drafts_row).await.unwrap().is_empty());

    // Bob sees it through MAPI too.
    let mut bob_ol = Ol::start(&e, BOB).await;
    let cols = [t::SUBJECT, t::SENDER_NAME, t::MESSAGE_FLAGS];
    let mut req = open_folder(0, 1, bob_ol.inbox());
    req.extend(contents_table(1, 2, 0));
    req.extend(set_columns(2, &cols));
    req.extend(query_rows(2, true, 10));
    let out = bob_ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    Rsp::next(&mut r, id::GET_CONTENTS_TABLE);
    r.skip(4).unwrap();
    Rsp::next(&mut r, id::SET_COLUMNS);
    r.skip(1).unwrap();
    let (_, rows) = parse_rows(r.rest(), &cols);
    assert_eq!(rows.len(), 1);
    assert_eq!(text(&rows[0][0]), "Lunch tomorrow?");
    assert_eq!(text(&rows[0][1]), "Alice Example");
}

/// Outlook saves a composed, never saved message by copying it into a new Drafts message with FastTransfer
/// (CopyTo on the message in memory, then Destination PutBuffer and SaveChangesMessage).
#[tokio::test]
async fn copy_to_of_an_unsaved_message_fills_a_new_message_that_saves_with_properties_and_recipients() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let drafts_row = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let drafts_fid = fid_for_folder_row(drafts_row);

    // The unsaved message (handle slot 2) with properties and a recipient; copy it (slot 3).
    let mut req = open_folder(0, 1, drafts_fid);
    req.extend(create_message(1, 2, drafts_fid));
    req.extend(set_props(2, &[
        (t::MESSAGE_CLASS, PropValue::Unicode("IPM.Note".into())),
        (t::SUBJECT, PropValue::Unicode("Never saved".into())),
        (t::BODY, PropValue::Unicode("Body written in the compose window".into())),
    ]));
    req.extend(modify_recipients(2, &[(0, 1, "Bob", BOB)]));
    let mut cp = Writer::new();
    hdr(&mut cp, id::FAST_TRANSFER_SOURCE_COPY_TO, 2, Some(3));
    cp.u8(0).u32(0x2000).u8(0x0B).u16(0);
    req.extend(cp.into_vec());
    let mut gb = Writer::new();
    hdr(&mut gb, id::FAST_TRANSFER_SOURCE_GET_BUFFER, 3, None);
    gb.u16(0xBABE).u16(0xFFFF);
    req.extend(gb.into_vec());
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::OPEN_FOLDER).code, 0);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::CREATE_MESSAGE).code, 0);
    r.skip(1).unwrap();
    assert_eq!(Rsp::next(&mut r, id::SET_PROPERTIES).code, 0);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::MODIFY_RECIPIENTS).code, 0);
    assert_eq!(Rsp::next(&mut r, id::FAST_TRANSFER_SOURCE_COPY_TO).code, 0, "CopyTo of an unsaved message");
    let mut rsp = Rsp::next(&mut r, id::FAST_TRANSFER_SOURCE_GET_BUFFER);
    assert_eq!(rsp.code, 0);
    let (status, _done, _total, _) = (rsp.r.u16().unwrap(), rsp.r.u16().unwrap(), rsp.r.u16().unwrap(), rsp.r.u8().unwrap());
    assert_eq!(status, 3, "the whole stream fits one buffer");
    let n = rsp.r.u16().unwrap() as usize;
    let stream = rsp.r.bytes(n).unwrap().to_vec();
    assert!(!stream.is_empty());

    // Nothing was saved yet.
    assert!(e.state.store.items(alice, drafts_row).await.unwrap().is_empty());

    // The destination: a new Drafts message (slot 4) configured for CopyTo (slot 5), fed the stream, then saved.
    let mut req = create_message(1, 4, drafts_fid);
    let mut cf = Writer::new();
    hdr(&mut cf, id::FAST_TRANSFER_DESTINATION_CONFIGURE, 4, Some(5));
    cf.u8(1).u8(0);
    req.extend(cf.into_vec());
    for piece in stream.chunks(41) {
        let mut pb = Writer::new();
        hdr(&mut pb, id::FAST_TRANSFER_DESTINATION_PUT_BUFFER, 5, None);
        pb.u16(piece.len() as u16).bytes(piece);
        req.extend(pb.into_vec());
    }
    req.extend(save_changes(6, 4));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::CREATE_MESSAGE);
    r.skip(1).unwrap();
    assert_eq!(Rsp::next(&mut r, id::FAST_TRANSFER_DESTINATION_CONFIGURE).code, 0);
    for _ in stream.chunks(41) {
        let rsp = Rsp::next(&mut r, id::FAST_TRANSFER_DESTINATION_PUT_BUFFER);
        assert_eq!(rsp.code, 0, "PutBuffer");
        r = rsp.r;
        r.skip(2 + 2 + 2 + 1 + 2).unwrap();
    }
    let rsp = Rsp::next(&mut r, id::SAVE_CHANGES_MESSAGE);
    assert_eq!(rsp.code, 0, "SaveChangesMessage of the destination");

    let items = e.state.store.items(alice, drafts_row).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].subject, "Never saved");
    assert!(items[0].to_addrs.contains("bob@example.test"));
    let doc = crate::mimeview::MimeDoc::parse(&e.state.store.item_content(&items[0]).await.unwrap());
    assert!(doc.text.as_deref().unwrap_or_default().contains("Body written in the compose window"));
    assert_eq!(doc.to.len(), 1);
}

#[tokio::test]
async fn mark_read_move_to_deleted_items_and_delete() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let mid = |i: usize| mid_for_item_row(ids[i]);
    let deleted_fid = ol.fids[7];

    // Mark read through the message object.
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(open_message(0, 2, ol.inbox(), mid(0)));
    req.extend({
        let mut w = Writer::new();
        w.u8(id::SET_MESSAGE_READ_FLAG).u8(0).u8(2).u8(2).u8(0);
        w.into_vec()
    });
    let out = ol.exec(req).await;
    assert!(out.windows(1).count() > 0);
    let it = e.state.store.item(acct, ids[0]).await.unwrap();
    assert!(it.flags.contains(Flags::SEEN));

    // Move message 1 to Deleted Items, then hard delete it from there.
    let mut req = open_folder(0, 3, deleted_fid);
    let mut mv = Writer::new();
    mv.u8(id::MOVE_COPY_MESSAGES).u8(0).u8(1).u8(3);
    mv.bytes(&mid_list(&[mid(1)]));
    mv.u8(0).u8(0);
    req.extend(mv.into_vec());
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    let rsp = Rsp::next(&mut r, id::MOVE_COPY_MESSAGES);
    assert_eq!(rsp.code, 0);
    assert_eq!(rsp.r.clone().u8().unwrap(), 0, "no partial completion");
    let del_row = e.state.store.folder_by_role(acct, FolderRole::DeletedItems).await.unwrap().id;
    assert_eq!(e.state.store.item(acct, ids[1]).await.unwrap().folder_id, del_row);

    let mut dm = Writer::new();
    dm.u8(id::DELETE_MESSAGES).u8(0).u8(3).u8(0).u8(0);
    dm.bytes(&mid_list(&[mid(1)]));
    let out = ol.exec(dm.into_vec()).await;
    assert_eq!(&out[2..6], &[0, 0, 0, 0]);
    let deletions = e.state.store.dumpster_folder(acct, ex_store::DumpsterFolder::Deletions).await.unwrap();
    let gone = e.state.store.item(acct, ids[1]).await.unwrap();
    assert_eq!(gone.folder_id, deletions.id);
    assert_eq!(e.state.store.dumpster_items(acct, ex_store::DumpsterFolder::Deletions).await.unwrap().len(), 1);
    // A delete of something that is not in the folder is not an error and deletes nothing.
    let mut dm = Writer::new();
    dm.u8(id::DELETE_MESSAGES).u8(0).u8(3).u8(0).u8(0);
    dm.bytes(&mid_list(&[mid(2)]));
    ol.exec(dm.into_vec()).await;
    assert!(e.state.store.item(acct, ids[2]).await.is_ok());
}

/// Exchange (lab, `mapi_diff.py` scenario `recoverable_items`): RopDeleteMessages is a soft delete (the message is listed in
/// Recoverable Items\\Deletions), RopHardDeleteMessages destroys it, and a delete inside Recoverable Items destroys it.
#[tokio::test]
async fn soft_delete_goes_to_recoverable_items_and_hard_delete_destroys() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let mid = |i: usize| mid_for_item_row(ids[i]);
    let store = &e.state.store;
    let deletions = store.dumpster_folder(acct, ex_store::DumpsterFolder::Deletions).await.unwrap();

    let mut req = open_folder(0, 1, ol.inbox());
    let mut dm = Writer::new();
    dm.u8(id::DELETE_MESSAGES).u8(0).u8(1).u8(0).u8(0);
    dm.bytes(&mid_list(&[mid(0)]));
    req.extend(dm.into_vec());
    let mut dm = Writer::new();
    dm.u8(id::HARD_DELETE_MESSAGES).u8(0).u8(1).u8(0).u8(0);
    dm.bytes(&mid_list(&[mid(1)]));
    req.extend(dm.into_vec());
    ol.exec(req).await;
    assert_eq!(store.item(acct, ids[0]).await.unwrap().folder_id, deletions.id, "soft delete keeps the message in Deletions");
    assert!(store.item(acct, ids[1]).await.is_err(), "hard delete destroys the message");
    let kept = store.dumpster_items(acct, ex_store::DumpsterFolder::Deletions).await.unwrap();
    assert_eq!(kept.len(), 1);

    // The message in Deletions has PidTagDeletedOn and is listed by the Deletions folder's contents table.
    let dele_fid = fid_for_folder_row(deletions.id);
    let cols = [t::SUBJECT, t::DELETED_ON];
    let mut req = open_folder(0, 2, dele_fid);
    req.extend(contents_table(2, 3, 0));
    req.extend(set_columns(3, &cols));
    req.extend(query_rows(3, true, 10));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    Rsp::next(&mut r, id::GET_CONTENTS_TABLE);
    r.skip(4).unwrap();
    Rsp::next(&mut r, id::SET_COLUMNS);
    r.skip(1).unwrap();
    let (_, rows) = parse_rows(r.rest(), &cols);
    assert_eq!(rows.len(), 1);
    assert!(matches!(rows[0][1], Cell::Value(PropValue::SysTime(_))), "{:?}", rows[0][1]);

    // A soft delete inside Recoverable Items destroys the message (no Purges entry).
    let mut dm = Writer::new();
    dm.u8(id::DELETE_MESSAGES).u8(0).u8(2).u8(0).u8(0);
    dm.bytes(&mid_list(&[mid(0)]));
    ol.exec(dm.into_vec()).await;
    assert!(store.item(acct, ids[0]).await.is_err());
    assert!(store.dumpster_items(acct, ex_store::DumpsterFolder::Purges).await.unwrap().is_empty());
}

#[tokio::test]
async fn appointment_saved_with_prefix_and_normalized_subject_gets_the_subject() {
    // Outlook (online) saves a new appointment with PidTagSubjectPrefix '' and PidTagNormalizedSubject, no PidTagSubject.
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let cal_row = e.state.store.folder_by_role(acct, FolderRole::Calendar).await.unwrap().id;
    let cal_fid = fid_for_folder_row(cal_row);
    let mut req = create_message(0, 1, cal_fid);
    req.extend(set_props(1, &[(t::MESSAGE_CLASS, PropValue::Unicode("IPM.Appointment".into()))]));
    req.extend(set_props(1, &[
        (PropTag::new(0x003D, pt::UNICODE), PropValue::Unicode(String::new())),
        (PropTag::new(0x0E1D, pt::UNICODE), PropValue::Unicode("Recorded appointment".into())),
    ]));
    req.extend(save_changes(1, 1));
    ol.exec(req).await;
    let items = e.state.store.items(acct, cal_row).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].subject, "Recorded appointment");
    assert_eq!(ex_pim::CalendarItem::from_props(&items[0].props).subject, "Recorded appointment");
    // Neither part is kept in the overlay, so a later subject change is not shadowed by it.
    let ov = e.state.store.item_overlay(acct, items[0].id).await.unwrap();
    assert!(!ov.iter().any(|p| matches!(p.tag >> 16, 0x0E1D | 0x003D)), "{ov:?}");
}

#[tokio::test]
async fn appointment_saved_with_an_html_body_keeps_it_as_its_native_body() {
    // Outlook (online) writes an appointment's body as PidTagHtml only (a stream on the new message).
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let cal_row = e.state.store.folder_by_role(acct, FolderRole::Calendar).await.unwrap().id;
    let cal_fid = fid_for_folder_row(cal_row);
    let html = "<html><body><p>Agenda for the test.</p></body></html>";
    let mut req = create_message(0, 1, cal_fid);
    req.extend(set_props(1, &[(t::MESSAGE_CLASS, PropValue::Unicode("IPM.Appointment".into())), (t::SUBJECT, PropValue::Unicode("With body".into()))]));
    req.extend(set_props(1, &[(PropTag::new(0x1013, pt::BINARY), PropValue::Binary(html.as_bytes().to_vec()))]));
    req.extend(save_changes(1, 1));
    ol.exec(req).await;
    let items = e.state.store.items(acct, cal_row).await.unwrap();
    assert_eq!(items.len(), 1);
    let c = ex_pim::CalendarItem::from_props(&items[0].props);
    let body = c.body.expect("body");
    assert_eq!(body.kind, ex_pim::BodyKind::Html);
    assert!(body.text.contains("Agenda for the test."));
    assert!(!e.state.store.item_overlay(acct, items[0].id).await.unwrap().iter().any(|p| p.tag >> 16 == 0x1013));

    // Read back: the HTML is the native body (PidTagNativeBody 3) and GetProps of PidTagHtml alone returns it.
    let mut req = open_folder(0, 2, cal_fid);
    req.extend(open_message(2, 3, cal_fid, mid_for_item_row(items[0].id)));
    ol.exec(req).await;
    let tags = [PropTag::new(0x1013, pt::BINARY)];
    let out = ol.exec(get_props(3, &tags)).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    let row = read_row(&mut b, &tags, Style::Rop).unwrap();
    assert!(matches!(val(&row[0]), PropValue::Binary(h) if String::from_utf8_lossy(h).contains("Agenda for the test.")), "{:?}", row[0]);
    let tags = [PropTag::new(0x1016, pt::LONG)];
    let out = ol.exec(get_props(3, &tags)).await;
    let mut r = Reader::new(&out);
    let mut b = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC).r;
    let row = read_row(&mut b, &tags, Style::Rop).unwrap();
    assert_eq!(val(&row[0]), &PropValue::I32(3));
}

#[tokio::test]
async fn calendar_item_created_through_mapi_is_a_pim_calendar_item() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let cal_row = e.state.store.folder_by_role(acct, FolderRole::Calendar).await.unwrap().id;
    let cal_fid = fid_for_folder_row(cal_row);

    // Resolve the named properties like Outlook does.
    use crate::named_defs::{self as nd, set};
    let names = [
        (set::PSETID_APPOINTMENT, lid_of(&nd::LID_APPOINTMENT_START_WHOLE)),
        (set::PSETID_APPOINTMENT, lid_of(&nd::LID_APPOINTMENT_END_WHOLE)),
        (set::PSETID_APPOINTMENT, lid_of(&nd::LID_LOCATION)),
    ];
    let mut w = Writer::new();
    hdr(&mut w, id::GET_PROPERTY_IDS_FROM_NAMES, 0, None);
    w.u8(0x02).u16(names.len() as u16);
    for (g, lid) in &names {
        w.u8(0).guid(g).u32(*lid);
    }
    let out = ol.exec(w.into_vec()).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::GET_PROPERTY_IDS_FROM_NAMES);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    assert_eq!(b.u16().unwrap(), 3);
    let ids: Vec<u16> = (0..3).map(|_| b.u16().unwrap()).collect();
    assert!(ids.iter().all(|i| *i >= 0x8000));

    let start = delivery(2024, 5, 6);
    let end = start + chrono::Duration::hours(1);
    let mut req = create_message(0, 1, cal_fid);
    req.extend(set_props(1, &[
        (t::MESSAGE_CLASS, PropValue::Unicode("IPM.Appointment".into())),
        (t::SUBJECT, PropValue::Unicode("Planning".into())),
        (PropTag::new(ids[0], pt::SYSTIME), PropValue::SysTime(crate::pv::filetime(start))),
        (PropTag::new(ids[1], pt::SYSTIME), PropValue::SysTime(crate::pv::filetime(end))),
        (PropTag::new(ids[2], pt::UNICODE), PropValue::Unicode("Room 4".into())),
        (t::BODY, PropValue::Unicode("Agenda".into())),
    ]));
    req.extend(save_changes(1, 1));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::CREATE_MESSAGE);
    r.skip(1).unwrap();
    Rsp::next(&mut r, id::SET_PROPERTIES);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::SAVE_CHANGES_MESSAGE).code, 0);

    // The store (and so EWS and ActiveSync) sees a calendar item.
    let items = e.state.store.items(acct, cal_row).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].item_class, "IPM.Appointment");
    assert!(items[0].blob.is_none());
    let c = ex_pim::CalendarItem::from_props(&items[0].props);
    assert_eq!(c.subject, "Planning");
    assert_eq!(c.location, "Room 4");
    assert_eq!(c.start, Some(start));
    assert_eq!(c.end, Some(end));
    // And MAPI reads it back through the same properties.
    let mid = mid_for_item_row(items[0].id);
    let mut req = open_folder(0, 2, cal_fid);
    req.extend(open_message(0, 3, cal_fid, mid));
    req.extend(get_props(3, &[PropTag::new(ids[2], pt::UNICODE), t::SUBJECT, t::MESSAGE_CLASS]));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    let rsp = Rsp::next(&mut r, id::OPEN_MESSAGE);
    assert_eq!(rsp.code, 0);
    // Skip the OpenMessage tail by finding the next response.
    let rest = r.rest();
    let pos = rest.windows(6).position(|w| w[0] == id::GET_PROPERTIES_SPECIFIC && w[2..6] == [0, 0, 0, 0]).expect("GetPropertiesSpecific response");
    let mut b = Reader::new(&rest[pos + 6..]);
    let row = read_row(&mut b, &[PropTag::new(ids[2], pt::UNICODE), t::SUBJECT, t::MESSAGE_CLASS], Style::Rop).unwrap();
    assert_eq!(text(&row[0]), "Room 4");
    assert_eq!(text(&row[1]), "Planning");
    assert_eq!(text(&row[2]), "IPM.Appointment");
}

#[tokio::test]
async fn smtp_delivered_message_shows_correct_mapi_properties() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = inbox_row(&e, acct).await;
    let raw = b"From: \"Dr. No\" <no@evil.test>\r\nTo: Alice Example <alice@example.test>, other@example.test\r\nCc: cc@example.test\r\nSubject: RE: Quarterly numbers\r\nDate: Tue, 03 Jan 2023 08:30:00 +0000\r\nMessage-ID: <abc@evil.test>\r\nImportance: high\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=XX\r\n\r\n--XX\r\nContent-Type: text/plain\r\n\r\nSee attached.\r\n--XX\r\nContent-Type: application/pdf; name=\"q.pdf\"\r\nContent-Disposition: attachment; filename=\"q.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nSGVsbG8=\r\n--XX--\r\n";
    let it = e.state.store.append_message(acct, inbox, raw, Flags::default(), &["Blue".to_owned()], Some(delivery(2023, 1, 3))).await.unwrap();
    let mut ol = Ol::start(&e, ALICE).await;
    let mid = mid_for_item_row(it.id);
    let tags = [t::SUBJECT_PREFIX, t::NORMALIZED_SUBJECT, t::SENDER_NAME, t::SENDER_SMTP_ADDRESS, t::DISPLAY_TO, t::HAS_ATTACHMENTS, t::MESSAGE_FLAGS, t::IMPORTANCE, t::MESSAGE_SIZE, t::INTERNET_MESSAGE_ID];
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(open_message(0, 2, ol.inbox(), mid));
    ol.exec(req).await;
    let out = ol.exec(get_props(2, &tags)).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC);
    let mut b = rsp.r;
    let row = read_row(&mut b, &tags, Style::Rop).unwrap();
    assert_eq!(text(&row[0]), "RE: ");
    assert_eq!(text(&row[1]), "Quarterly numbers");
    assert_eq!(text(&row[2]), "Dr. No");
    assert_eq!(text(&row[3]), "no@evil.test");
    assert_eq!(text(&row[4]), "Alice Example; other@example.test");
    assert_eq!(val(&row[5]), &PropValue::Bool(true));
    assert_eq!(val(&row[6]), &PropValue::I32(0x02 | 0x10), "unmodified | hasattach, unread");
    assert_eq!(val(&row[7]), &PropValue::I32(2));
    match val(&row[8]) {
        PropValue::I32(n) => {
            assert_eq!(i64::from(*n), e.state.store.message_size(acct, it.id).await.unwrap());
            assert!(*n as usize > raw.len());
        }
        o => panic!("{o:?}"),
    }
    assert_eq!(text(&row[9]), "<abc@evil.test>");

    // The contents table reads the same value (in bulk).
    let cols = [t::MID, t::MESSAGE_SIZE, PropTag::new(0x0E08, pt::I8)];
    let mut req = contents_table(1, 3, 0);
    req.extend(set_columns(3, &cols));
    req.extend(query_rows(3, true, 10));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::GET_CONTENTS_TABLE);
    r.skip(4).unwrap();
    Rsp::next(&mut r, id::SET_COLUMNS);
    r.skip(1).unwrap();
    let (_, rows) = parse_rows(r.rest(), &cols);
    let stored = e.state.store.message_size(acct, it.id).await.unwrap();
    assert_eq!(val(&rows[0][1]), &PropValue::I32(stored as i32));
    assert_eq!(val(&rows[0][2]), &PropValue::I64(stored));
}

#[tokio::test]
async fn set_properties_on_a_message_keeps_the_mime_and_stores_the_rest_in_the_overlay() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, acct).await;
    let before = e.state.store.item(acct, ids[0]).await.unwrap();
    let raw_before = e.state.store.item_content(&before).await.unwrap();
    let mut ol = Ol::start(&e, ALICE).await;
    let mid = mid_for_item_row(ids[0]);
    // FLAG_STATUS (flagged), an arbitrary stored property, then save.
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(open_message_mode(0, 2, ol.inbox(), mid, 1));
    req.extend(set_props(2, &[(PropTag::new(0x1090, pt::LONG), PropValue::I32(2)), (PropTag::new(0x6001, pt::UNICODE), PropValue::Unicode("custom".into()))]));
    req.extend(save_changes(2, 2));
    let out = ol.exec(req).await;
    assert!(out.len() > 10);
    let after = e.state.store.item(acct, ids[0]).await.unwrap();
    assert!(after.flags.contains(Flags::FLAGGED));
    // A property-only change does not rewrite the message content.
    assert_eq!(after.blob, before.blob);
    assert_eq!(e.state.store.item_content(&after).await.unwrap(), raw_before);
    let ov = e.state.store.item_overlay(acct, ids[0]).await.unwrap();
    assert_eq!(ov.len(), 1);
    assert_eq!(ov[0].tag >> 16, 0x6001);
}

#[tokio::test]
async fn flag_status_complete_is_kept_as_complete_not_as_flagged() {
    // PidTagFlagStatus 1 (complete): the message is not `\Flagged`; a client that clears the property clears it.
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let mid = mid_for_item_row(ids[0]);
    for (status, want) in [(2, 2), (1, 1), (0, 0)] {
        let mut req = open_folder(0, 1, ol.inbox());
        req.extend(open_message_mode(0, 2, ol.inbox(), mid, 1));
        req.extend(set_props(2, &[(PropTag::new(0x1090, pt::LONG), PropValue::I32(status))]));
        req.extend(save_changes(2, 2));
        ol.exec(req).await;
        let after = e.state.store.item(acct, ids[0]).await.unwrap();
        assert_eq!(after.flags.follow_up_status(), want);
        assert_eq!(after.flags.contains(Flags::FLAGGED), want == 2);
    }
}

#[tokio::test]
async fn set_properties_with_one_boolean_parses_and_the_save_after_it_runs() {
    // Outlook saves a new appointment with SetProperties holding a single boolean (5 bytes: tag and value), then
    // SaveChangesMessage in the same request; both must run.
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let mid = mid_for_item_row(ids[0]);
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(open_message_mode(0, 2, ol.inbox(), mid, 1));
    req.extend(set_props(2, &[(PropTag::new(0x6002, pt::BOOLEAN), PropValue::Bool(true))]));
    req.extend(save_changes(2, 2));
    ol.exec(req).await;
    let ov = e.state.store.item_overlay(acct, ids[0]).await.unwrap();
    assert!(ov.iter().any(|p| p.tag >> 16 == 0x6002), "{ov:?}");
}

#[tokio::test]
async fn notifications_new_mail_is_reported_after_register_notification() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = inbox_row(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    // RegisterNotification: NewMail | Created | Modified | Deleted for the whole store.
    let mut w = Writer::new();
    w.u8(id::REGISTER_NOTIFICATION).u8(0).u8(0).u8(1).u16(0x0002 | 0x0004 | 0x0008 | 0x0010).u8(1);
    let out = ol.exec(w.into_vec()).await;
    assert_eq!(&out[2..6], &[0, 0, 0, 0]);
    assert_ne!(ol.hs[1], INVALID_HANDLE);
    let nh = ol.hs[1];

    let raw = mail("Dave <dave@example.test>", "alice@example.test", "Fresh mail", "hello");
    e.state.store.append_message(acct, inbox, &raw, Flags::default(), &[], None).await.unwrap();
    // Let the session's pump see the store event, then wait like Outlook does.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let mut w = Writer::new();
    w.u32(0).u32(0);
    let resp = mapi(&e, ALICE, EMSMDB, "NotificationWait", &[("MapiContext", &ol.ctx)], w.into_vec()).await;
    assert_eq!(resp.code(), 0);
    let (_, body) = resp.split();
    let mut b = Reader::new(body);
    assert_eq!((b.u32().unwrap(), b.u32().unwrap()), (0, 0));
    assert_eq!(b.u32().unwrap(), 1, "EventPending");

    // The next Execute carries RopNotify.
    let out = ol.exec(vec![]).await;
    let mut r = Reader::new(&out);
    assert_eq!(r.u8().unwrap(), id::NOTIFY);
    assert_eq!(r.u32().unwrap(), nh);
    assert_eq!(r.u8().unwrap(), 0);
    let flags = r.u16().unwrap();
    assert!(flags & 0x8000 != 0 && flags & 0x0004 != 0 || flags & 0x0002 != 0, "flags {flags:#x}");
    let _ = (ec::SUCCESS, Style::Rop);
}

/// The hierarchy table columns cached-mode Outlook sets on the deep root hierarchy table it watches (lab
/// cached-first-sync 12:36:06.718): FolderId, DisplayName, Subfolders, ParentFolderId, 0x36E0, DeletedCountTotal,
/// LocalCommitTimeMax, FolderFlags, HierRev, ContentCount, ContentUnreadCount.
const OUTLOOK_HIER_COLS: [u32; 11] = [0x6748_0014, 0x3001_001F, 0x360A_000B, 0x6749_0014, 0x36E0_0102, 0x670B_0003, 0x670A_0040, 0x66A8_0003, 0x4082_0040, 0x3602_0003, 0x3603_0003];

/// One RopNotify of a response, as far as these tests read them.
#[derive(Debug)]
enum Note {
    NewMail { handle: u32, fid: StoreId, class: String },
    Row { handle: u32, event: u16, fid: StoreId, row: Vec<Cell> },
}

/// Reads the RopNotify list a response ends with (NewMail and table row events; anything else fails the test).
fn notes(out: &[u8], cols: &[PropTag]) -> Vec<Note> {
    let mut r = Reader::new(out);
    let mut v = Vec::new();
    while r.remaining() > 0 {
        assert_eq!(r.u8().unwrap(), id::NOTIFY, "a RopNotify");
        let handle = r.u32().unwrap();
        r.u8().unwrap();
        let flags = r.u16().unwrap();
        if flags & 0x0100 != 0 {
            let event = r.u16().unwrap();
            assert_eq!(event, 5, "row modified");
            let fid = StoreId::read(&mut r).unwrap();
            r.skip(8 + 4 + 8 + 8 + 4).unwrap();
            let n = r.u16().unwrap() as usize;
            let mut row = Reader::new(r.bytes(n).unwrap());
            v.push(Note::Row { handle, event, fid, row: read_row(&mut row, cols, Style::Rop).unwrap() });
        } else if flags & 0x0FFF == 0x0002 {
            let fid = StoreId::read(&mut r).unwrap();
            r.skip(8 + 4).unwrap();
            assert_eq!(r.u8().unwrap(), 1, "unicode class");
            v.push(Note::NewMail { handle, fid, class: r.utf16z().unwrap() });
        } else {
            panic!("unexpected notification {flags:#06x}");
        }
    }
    v
}

fn filetime_of(c: &Cell) -> i64 {
    match val(c) {
        PropValue::SysTime(t) => *t as i64,
        other => panic!("not a time: {other:?}"),
    }
}

/// Cached-mode Outlook learns about new mail from the deep hierarchy table it keeps open: a delivery is a
/// RowModified of the Inbox whose PidTagLocalCommitTimeMax moved (and a NewMail on its store registration).
#[tokio::test]
async fn smtp_delivery_moves_the_inbox_row_of_outlooks_hierarchy_table() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = inbox_row(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    // Lab bytes: RegisterNotification NewMail, whole store; the deep hierarchy table of the root (0x84).
    let out = ol.exec(vec![id::REGISTER_NOTIFICATION, 0, 0, 1, 0x02, 0x00, 0x01]).await;
    assert_eq!(&out[2..6], &[0, 0, 0, 0]);
    let reg = ol.hs[1];
    let cols: Vec<PropTag> = OUTLOOK_HIER_COLS.iter().map(|t| PropTag(*t)).collect();
    let mut req = open_folder(0, 2, ol.fids[0]);
    req.extend(hierarchy_table(2, 3, 0x84));
    req.extend(set_columns(3, &cols));
    ol.exec(req).await;
    let table = ol.hs[3];
    let (_, rows) = parse_rows(&ol.exec(query_rows(3, true, 0x1000)).await, &cols);
    let inbox_fid = fid_for_folder_row(inbox);
    let before = rows.iter().find(|r| *val(&r[0]) == PropValue::I64(inbox_fid.raw() as i64)).expect("Inbox row");
    let commit_before = filetime_of(&before[6]);
    assert_eq!(*val(&before[5]), PropValue::I32(0), "DeletedCountTotal");
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    // A message from Bob, through the transport's local delivery.
    let bob = e.state.store.account_by_address(BOB).await.unwrap().unwrap();
    let raw = mail("Bob <bob@example.test>", "alice@example.test", "Delivered", "hello");
    ex_smtp::submit(&e.state, &bob, &raw, &[ALICE.to_string()]).await.unwrap();

    let mut w = Writer::new();
    w.u32(0).u32(0);
    let resp = mapi(&e, ALICE, EMSMDB, "NotificationWait", &[("MapiContext", &ol.ctx)], w.into_vec()).await;
    let (_, body) = resp.split();
    let mut b = Reader::new(body);
    assert_eq!((b.u32().unwrap(), b.u32().unwrap(), b.u32().unwrap()), (0, 0, 1), "EventPending");

    let out = ol.exec(vec![]).await;
    let ns = notes(&out, &cols);
    assert!(ns.iter().any(|n| matches!(n, Note::NewMail { handle, fid, class } if *handle == reg && *fid == inbox_fid && class == "IPM.NOTE")), "{ns:?}");
    let row = ns
        .iter()
        .find_map(|n| match n {
            Note::Row { handle, event: 5, fid, row } if *handle == table && *fid == inbox_fid => Some(row),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no Inbox row event: {ns:?}"));
    assert_eq!(*val(&row[9]), PropValue::I32(1), "content count");
    assert_eq!(*val(&row[10]), PropValue::I32(1), "unread count");
    assert!(filetime_of(&row[6]) > commit_before, "LocalCommitTimeMax moved with the delivery");
    assert_eq!(*val(&row[5]), PropValue::I32(0), "nothing was deleted");
    let commit_delivered = filetime_of(&row[6]);

    // The message leaves the Inbox (moved to Deleted Items): one more in DeletedCountTotal, a later commit time.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let item = e.state.store.items(acct, inbox).await.unwrap().pop().unwrap();
    let deleted = e.state.store.folder_by_role(acct, FolderRole::DeletedItems).await.unwrap();
    e.state.store.move_item(acct, item.id, deleted.id).await.unwrap();
    let mut w = Writer::new();
    w.u32(0).u32(0);
    mapi(&e, ALICE, EMSMDB, "NotificationWait", &[("MapiContext", &ol.ctx)], w.into_vec()).await;
    let ns = notes(&ol.exec(vec![]).await, &cols);
    let row = ns
        .iter()
        .find_map(|n| match n {
            Note::Row { handle, fid, row, .. } if *handle == table && *fid == inbox_fid => Some(row),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no Inbox row event: {ns:?}"));
    assert_eq!(*val(&row[9]), PropValue::I32(0));
    assert_eq!(*val(&row[5]), PropValue::I32(1), "DeletedCountTotal");
    assert!(filetime_of(&row[6]) > commit_delivered);
}

#[tokio::test]
async fn folders_can_be_created_renamed_moved_and_deleted() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let ipm = ol.fids[3];
    let mut req = open_folder(0, 1, ipm);
    let mut cf = Writer::new();
    hdr(&mut cf, id::CREATE_FOLDER, 1, Some(2));
    cf.u8(1).u8(1).u8(0).u8(0).utf16z("Projects").utf16z("");
    req.extend(cf.into_vec());
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    let rsp = Rsp::next(&mut r, id::CREATE_FOLDER);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    let fid = StoreId::read(&mut b).unwrap();
    assert_eq!(b.u8().unwrap(), 0, "not existing");
    let folders = e.state.store.folders(acct).await.unwrap();
    assert!(folders.iter().any(|f| f.display_name == "Projects"));

    // The same name again: ecDuplicateName; with OpenExisting the same folder.
    let mut cf = Writer::new();
    hdr(&mut cf, id::CREATE_FOLDER, 1, Some(3));
    cf.u8(1).u8(1).u8(0).u8(0).utf16z("projects").utf16z("");
    let out = ol.exec(cf.into_vec()).await;
    assert_eq!(&out[2..6], &0x8004_0604u32.to_le_bytes());
    let mut cf = Writer::new();
    hdr(&mut cf, id::CREATE_FOLDER, 1, Some(3));
    cf.u8(1).u8(1).u8(1).u8(0).utf16z("projects").utf16z("");
    let out = ol.exec(cf.into_vec()).await;
    let mut r = Reader::new(&out);
    let mut b = Rsp::next(&mut r, id::CREATE_FOLDER).r;
    assert_eq!(StoreId::read(&mut b).unwrap(), fid);
    assert_eq!(b.u8().unwrap(), 1);

    // Delete it again.
    let mut df = Writer::new();
    hdr(&mut df, id::DELETE_FOLDER, 1, None);
    df.u8(0x05);
    fid.write(&mut df);
    let out = ol.exec(df.into_vec()).await;
    assert_eq!(&out[2..6], &[0, 0, 0, 0]);
    assert!(!e.state.store.folders(acct).await.unwrap().iter().any(|f| f.display_name == "Projects"));
}

/// Outlook then writes their entry ids into PidTagAdditionalRenEntryIds of the root and the Inbox,
/// element 0 Conflicts, 1 Sync Issues (`Ex12MultivalueEntryIdStrategyForSyncIssue`), 2 Local Failures, 3 Server Failures.
#[tokio::test]
async fn outlook_creates_the_sync_issues_tree_and_records_it_in_additional_ren_entry_ids() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    for key in ["syncissues", "conflicts", "localfailures", "serverfailures"] {
        assert!(e.state.store.special_folder(acct, key).await.is_err(), "{key} must not exist in a fresh mailbox");
    }
    // Outlook creates the tree below "Top of Information Store" (handle 2 is the new folder each time).
    let ipm = ol.fids[3];
    let mut req = open_folder(0, 1, ipm);
    let sync_fid = {
        let mut cf = Writer::new();
        hdr(&mut cf, id::CREATE_FOLDER, 1, Some(2));
        cf.u8(1).u8(1).u8(0).u8(0).utf16z("Sync Issues").utf16z("");
        req.extend(cf.into_vec());
        let out = ol.exec(req).await;
        let mut r = Reader::new(&out);
        Rsp::next(&mut r, id::OPEN_FOLDER);
        r.skip(2).unwrap();
        let rsp = Rsp::next(&mut r, id::CREATE_FOLDER);
        assert_eq!(rsp.code, 0, "CreateFolder Sync Issues");
        let mut b = rsp.r;
        let fid = StoreId::read(&mut b).unwrap();
        assert_eq!(b.u8().unwrap(), 0);
        fid
    };
    let conflicts_fid = create_generic_folder(&mut ol, 2, 3, "Conflicts").await;
    let local_fid = create_generic_folder(&mut ol, 2, 3, "Local Failures").await;
    let server_fid = create_generic_folder(&mut ol, 2, 3, "Server Failures").await;
    // The FIDs CreateFolder returned name the rows in the store (entry ids are built from them).
    let rows = e.state.store.folders_all(acct).await.unwrap();
    let row_of = |fid: StoreId| crate::ids::folder_from_fid(fid).and_then(|r| rows.iter().find(|f| f.id == r)).unwrap().id;
    let (sync, conflicts, local, server) = (row_of(sync_fid), row_of(conflicts_fid), row_of(local_fid), row_of(server_fid));
    // Folder entry ids are built from the same deterministic mailbox identity the logon uses.
    let identity = crate::ids::MailboxIdentity::new(acct, ALICE, "Alice", "mail.example.test");
    let entry = |row: i64| identity.folder_entry_id(fid_for_folder_row(row));
    let list = PropValue::MvBinary(vec![entry(conflicts), entry(sync), entry(local), entry(server), vec![], vec![]]);
    // Outlook stamps the pointers on the mailbox root and on the Inbox.
    for fid in [ol.fids[0], ol.inbox()] {
        let mut req = open_folder(0, 1, fid);
        req.extend(set_props(1, &[(t::ADDITIONAL_REN_ENTRY_IDS, list.clone())]));
        let out = ol.exec(req).await;
        let mut r = Reader::new(&out);
        Rsp::next(&mut r, id::OPEN_FOLDER);
        r.skip(2).unwrap();
        assert_eq!(Rsp::next(&mut r, id::SET_PROPERTIES).code, 0, "SetProperties 0x36D8");
    }
    for (key, id) in [("syncissues", sync), ("conflicts", conflicts), ("localfailures", local), ("serverfailures", server)] {
        assert_eq!(e.state.store.special_folder(acct, key).await.unwrap().id, id, "{key}");
    }
}

/// The value of one folder property over ROP GetPropertiesSpecific; `None` when it is not there (ecNotFound).
async fn folder_prop(ol: &mut Ol<'_>, fid: StoreId, tag: PropTag) -> Option<PropValue> {
    let mut req = open_folder(0, 1, fid);
    req.extend(get_props(1, &[tag]));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    let rsp = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC);
    assert_eq!(rsp.code, 0, "GetPropertiesSpecific {:#06x}", tag.0);
    let mut b = rsp.r;
    match &read_row(&mut b, &[tag], Style::Rop).unwrap()[0] {
        Cell::Value(v) => Some(v.clone()),
        Cell::Error(e) if *e == ec::NOT_FOUND => None,
        other => panic!("{:#06x}: {other:?}", tag.0),
    }
}

/// The blocks of PidTagAdditionalRenEntryIdsEx, `(persist id, entry id)`, in blob order. `Ex12ExRenEntryParser.ToBlock`:
/// persist id, block size, then the elements (element id 1 = entry id, its length, the bytes).
fn ex12_blocks(v: &PropValue) -> Vec<(u16, Vec<u8>)> {
    let PropValue::Binary(b) = v else { panic!("not a binary value: {v:?}") };
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        assert!(i + 4 <= b.len(), "truncated block header");
        let persist = u16::from_le_bytes([b[i], b[i + 1]]);
        let size = u16::from_le_bytes([b[i + 2], b[i + 3]]) as usize;
        assert!(i + 4 + size <= b.len(), "truncated block");
        let block = &b[i + 4..i + 4 + size];
        assert_eq!(u16::from_le_bytes([block[0], block[1]]), 1, "element id (entry id)");
        let len = u16::from_le_bytes([block[2], block[3]]) as usize;
        assert_eq!(len + 4, size, "block size covers the element");
        assert_eq!(len, 46, "folder entry id");
        out.push((persist, block[4..4 + len].to_vec()));
        i += 4 + size;
    }
    out
}

/// The
/// lab value is three 54-byte blocks on the root and the Inbox: To-Do Search (0x8004), XrmProjects (0x800E), Conversation
/// Action Settings (0x8006). `Ex12ExRenEntryParser.InsertEntryBlock` prepends every new block, so the folder created last
/// (Conversation Action Settings and XrmProjects are created at logon in catalog order, the To-Do Search later) is first.
#[tokio::test]
async fn additional_ren_entry_ids_ex_has_the_lab_blocks_on_root_and_inbox() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let identity = crate::ids::MailboxIdentity::new(acct, ALICE, "Alice", "mail.example.test");
    let rows = e.state.store.folders_all(acct).await.unwrap();
    let row_of = |key: &str| rows.iter().find(|f| f.special.as_deref() == Some(key)).unwrap().id;
    let entry = |row: i64| identity.folder_entry_id(fid_for_folder_row(row));
    let (xrm, conv) = (entry(row_of("xrmprojects")), entry(row_of("convactionsettings")));

    // A fresh mailbox: the two Ex12 default folders Exchange creates at logon, 54 bytes each (46-byte entry ids).
    for fid in [ol.fids[0], ol.inbox()] {
        let v = folder_prop(&mut ol, fid, t::ADDITIONAL_REN_ENTRY_IDS_EX).await.expect("0x36D9");
        assert_eq!(ex12_blocks(&v), vec![(0x800E, xrm.clone()), (0x8006, conv.clone())]);
        let PropValue::Binary(b) = &v else { unreachable!() };
        assert_eq!(b.len(), 108);
    }

    // The Reminders assistant creates the To-Do Search search folder (`DefaultFolderType.ToDoSearch`,
    // `AlwaysDeferInitialization`, `DefaultFolderCreator(Configuration)`); its block goes in front.
    let finder = e.state.store.special_folder(acct, "finder").await.unwrap();
    let todo = e.state.store.create_search_folder(acct, finder.id, "To-Do Search").await.unwrap();
    for fid in [ol.fids[0], ol.inbox()] {
        let v = folder_prop(&mut ol, fid, t::ADDITIONAL_REN_ENTRY_IDS_EX).await.expect("0x36D9");
        assert_eq!(ex12_blocks(&v), vec![(0x8004, entry(todo.id)), (0x800E, xrm.clone()), (0x8006, conv.clone())]);
        let PropValue::Binary(b) = &v else { unreachable!() };
        assert_eq!(b.len(), 162, "3 blocks of 54 bytes, no terminator block");
    }
}

#[tokio::test]
async fn additional_ren_entry_ids_has_the_lab_value_on_root_and_inbox() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let identity = crate::ids::MailboxIdentity::new(acct, ALICE, "Alice", "mail.example.test");
    let junk_row = e.state.store.folder_by_role(acct, FolderRole::JunkEmail).await.unwrap().id;
    let junk = identity.folder_entry_id(fid_for_folder_row(junk_row));
    for fid in [ol.fids[0], ol.inbox()] {
        let v = folder_prop(&mut ol, fid, t::ADDITIONAL_REN_ENTRY_IDS).await.expect("0x36D8");
        let PropValue::MvBinary(list) = &v else { panic!("not MV binary: {v:?}") };
        assert_eq!(list.len(), 6, "AdditionalRenEntryIdIndex: Conflicts, SyncIssues, LocalFailures, ServerFailures, JunkEMail, MoveStamp");
        assert!(list[0..4].iter().all(|e| e.is_empty()), "fresh mailbox: no sync issue folders");
        assert_eq!(list[4], junk);
        assert_eq!(list[5].len(), 4, "JunkEmailRule.GetJunkMoveStamp: ComputeCRC.Compute(0, the junk folder entry id)");
    }
}

#[tokio::test]
async fn hostile_requests_do_not_panic_or_desynchronise() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    // Property and stream ROPs on handles that do not exist.
    let out = ol.exec(get_props(5, &[t::SUBJECT])).await;
    assert_eq!(&out[2..6], &crate::rop::EC_NULL_OBJECT.to_le_bytes());
    let out = ol.exec(read_stream(6, 10)).await;
    assert_eq!(&out[2..6], &crate::rop::EC_NULL_OBJECT.to_le_bytes());
    // A restriction with absurd nesting is refused, not recursed into.
    let mut deep = Vec::new();
    for _ in 0..200 {
        deep.extend([2u8]);
    }
    deep.extend([8u8, 0, 0, 0, 0, 0]);
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(contents_table(1, 2, 0));
    req.extend(restrict(2, &deep));
    let out = ol.exec(req).await;
    assert!(out.windows(4).any(|w| w == ec::INVALID_PARAMETER.to_le_bytes()));
    // QueryRows before SetColumns is ecNotInitialized (the lab), and SetColumns without columns ecInvalidParam.
    let out = ol.exec(query_rows(2, true, 1)).await;
    assert_eq!(&out[2..6], &0x0000_04B9u32.to_le_bytes());
    let out = ol.exec(set_columns(2, &[])).await;
    assert_eq!(&out[2..6], &ec::INVALID_PARAMETER.to_le_bytes());
    ol.exec(set_columns(2, &[t::SUBJECT])).await;
    // A QueryRows with a huge count returns what exists.
    let out = ol.exec(query_rows(2, true, 0xFFFF)).await;
    assert_eq!(&out[2..6], &[0, 0, 0, 0]);
    // Seeking with garbage origins.
    let mut w = Writer::new();
    hdr(&mut w, id::SEEK_ROW, 2, None);
    w.u8(9).i32(i32::MIN).u8(0);
    let out = ol.exec(w.into_vec()).await;
    assert_eq!(&out[2..6], &ec::INVALID_PARAMETER.to_le_bytes());
}

#[tokio::test]
async fn associated_messages_live_in_the_associated_contents_table() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = inbox_row(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    // Outlook stores its view settings as FAI messages in the Inbox.
    let mut cm = Writer::new();
    hdr(&mut cm, id::CREATE_MESSAGE, 1, Some(2));
    cm.u16(0x04E4);
    ol.inbox().write(&mut cm);
    cm.u8(1);
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(cm.into_vec());
    req.extend(set_props(2, &[
        (t::MESSAGE_CLASS, PropValue::Unicode("IPM.Microsoft.FolderDesign.NamedView".into())),
        (t::SUBJECT, PropValue::Unicode("Compact".into())),
        (PropTag::new(0x7001, pt::BINARY), PropValue::Binary(vec![1, 2, 3, 4])),
    ]));
    req.extend(save_changes(2, 2));
    let out = ol.exec(req).await;
    assert!(!out.is_empty());
    // Invisible to the other protocols and to the normal contents table, visible in the FAI table.
    assert!(e.state.store.items(acct, inbox).await.unwrap().is_empty());
    let cols = [t::SUBJECT, t::MESSAGE_CLASS, PropTag::new(0x7001, pt::BINARY)];
    let mut req = contents_table(1, 3, 0x02);
    req.extend(set_columns(3, &cols));
    req.extend(query_rows(3, true, 10));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::GET_CONTENTS_TABLE);
    // The Inbox also holds the Junk E-mail Rule message (`JunkEmailOptionsAssistant.EnsureJunkEmailRule`).
    assert_eq!(rsp.r.clone().u32().unwrap(), 2);
    r.skip(4).unwrap();
    Rsp::next(&mut r, id::SET_COLUMNS);
    r.skip(1).unwrap();
    let (_, rows) = parse_rows(r.rest(), &cols);
    let row = rows.iter().find(|r| matches!(&r[0], Cell::Value(PropValue::Unicode(s)) if s == "Compact")).expect("the view message");
    assert_eq!(text(&row[1]), "IPM.Microsoft.FolderDesign.NamedView");
    assert_eq!(val(&row[2]), &PropValue::Binary(vec![1, 2, 3, 4]));
    assert!(rows.iter().any(|r| matches!(&r[1], Cell::Value(PropValue::Unicode(s)) if s == "IPM.ExtendedRule.Message")));
}

#[tokio::test]
async fn another_mailboxs_folders_and_messages_are_out_of_reach() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, alice).await;
    let alice_inbox = fid_for_folder_row(inbox_row(&e, alice).await);
    let alice_mid = mid_for_item_row(ids[0]);
    let mut bob = Ol::start(&e, BOB).await;
    let bob_inbox = bob.inbox();

    // Open Alice's Inbox by its folder id.
    let out = bob.exec(open_folder(0, 1, alice_inbox)).await;
    let mut r = Reader::new(&out);
    assert_ne!(Rsp::next(&mut r, id::OPEN_FOLDER).code, 0, "OpenFolder on another mailbox's folder");

    // Open Alice's message, naming her Inbox and naming Bob's own Inbox.
    for fid in [alice_inbox, bob_inbox] {
        let out = bob.exec(open_message(0, 2, fid, alice_mid)).await;
        let mut r = Reader::new(&out);
        assert_ne!(Rsp::next(&mut r, id::OPEN_MESSAGE).code, 0, "OpenMessage on another mailbox's message");
    }

    // Delete, move and mark read Alice's messages from Bob's own Inbox handle.
    let mut req = open_folder(0, 3, bob_inbox);
    let mut dm = Writer::new();
    dm.u8(id::DELETE_MESSAGES).u8(0).u8(3).u8(0).u8(0);
    dm.bytes(&mid_list(&[alice_mid]));
    req.extend(dm.into_vec());
    bob.exec(req).await;
    let mut req = open_folder(0, 3, bob_inbox);
    req.extend(open_folder(0, 4, bob.fids[7]));
    let mut mv = Writer::new();
    mv.u8(id::MOVE_COPY_MESSAGES).u8(0).u8(3).u8(4);
    mv.bytes(&mid_list(&[mid_for_item_row(ids[1])]));
    mv.u8(0).u8(1); // copy
    req.extend(mv.into_vec());
    bob.exec(req).await;

    let alice_inbox_row = inbox_row(&e, alice).await;
    for id in &ids {
        let it = e.state.store.item(alice, *id).await.expect("Alice's message still exists");
        assert_eq!(it.folder_id, alice_inbox_row, "not moved");
        assert!(!it.flags.contains(Flags::SEEN), "not marked read");
    }
    let bob_acct = account_id(&e, BOB).await;
    for role in [FolderRole::Inbox, FolderRole::DeletedItems] {
        let f = e.state.store.folder_by_role(bob_acct, role).await.unwrap();
        assert!(e.state.store.items(bob_acct, f.id).await.unwrap().is_empty(), "nothing copied into Bob's {role:?}");
    }
}

#[tokio::test]
async fn a_message_opened_read_only_refuses_writes_with_ecerror() {
    // Lab (mapi_diff sync_incremental): SetProperties and SaveChangesMessage on a ReadOnly open fail with ecError.
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let mid = mid_for_item_row(ids[0]);
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(open_message(0, 2, ol.inbox(), mid));
    req.extend(set_props(2, &[(t::SUBJECT, PropValue::Unicode("changed".into()))]));
    req.extend(save_changes(2, 2));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    let rest = r.rest();
    let at = |rop: u8| rest.windows(6).position(|w| w[0] == rop && w[2..6] == 0x8000_4005u32.to_le_bytes());
    assert!(at(id::SET_PROPERTIES).is_some(), "SetProperties -> ecError");
    assert!(at(id::SAVE_CHANGES_MESSAGE).is_some(), "SaveChangesMessage -> ecError");
    assert_eq!(e.state.store.item(acct, ids[0]).await.unwrap().subject, "Alpha report");
}

#[tokio::test]
async fn a_search_folder_lists_the_matches_of_its_scope_and_can_be_deleted() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    seed_inbox(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let root = ol.fids[0];
    let inbox = ol.inbox();

    // CreateFolder type 2 below the root: ecSuccess, never an existing folder; the name is taken afterwards.
    let create = |name: &str, open_existing: u8| {
        let mut cf = Writer::new();
        hdr(&mut cf, id::CREATE_FOLDER, 1, Some(2));
        cf.u8(2).u8(1).u8(open_existing).u8(0).utf16z(name).utf16z("");
        let mut req = open_folder(0, 1, root);
        req.extend(cf.into_vec());
        req
    };
    let out = ol.exec(create("Reminders", 0)).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    let rsp = Rsp::next(&mut r, id::CREATE_FOLDER);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    let fid = StoreId::read(&mut b).unwrap();
    assert_eq!(b.u8().unwrap(), 0);
    let out = ol.exec(create("Reminders", 0)).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::CREATE_FOLDER).code, 0x8004_0604);

    // No criteria yet: GetSearchCriteria is ecNotInitialized.
    let get = |idx: u8| {
        let mut w = Writer::new();
        hdr(&mut w, id::GET_SEARCH_CRITERIA, idx, None);
        w.u8(1).u8(1).u8(1);
        w.into_vec()
    };
    let mut req = open_folder(0, 1, fid);
    req.extend(get(1));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::GET_SEARCH_CRITERIA).code, 0x8004_0605);

    // SetSearchCriteria: subject contains "invoice", scope = Inbox.
    let mut restriction = Writer::new();
    restriction.u8(0x03).u32(0x0001_0001).u32(0x0037_001F).u32(0x0037_001F).utf16z("invoice");
    let restriction = restriction.into_vec();
    let mut set = Writer::new();
    hdr(&mut set, id::SET_SEARCH_CRITERIA, 1, None);
    set.u16(restriction.len() as u16).bytes(&restriction).u16(1);
    inbox.write(&mut set);
    set.u32(0);
    let mut req = open_folder(0, 1, fid);
    req.extend(set.into_vec());
    req.extend(get(1));
    req.extend(contents_table(1, 2, 0));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::SET_SEARCH_CRITERIA).code, 0);
    let rsp = Rsp::next(&mut r, id::GET_SEARCH_CRITERIA);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    assert_eq!(b.u16().unwrap() as usize, restriction.len());
    b.skip(restriction.len()).unwrap();
    b.u8().unwrap();
    assert_eq!(b.u16().unwrap(), 1);
    assert_eq!(StoreId::read(&mut b).unwrap(), inbox);
    let state = b.u32().unwrap();
    assert_eq!(state & 1, 1, "running");
    assert_eq!(state & 2, 0, "population finished");
    r.skip(2 + restriction.len() + 1 + 2 + 8 + 4).unwrap();
    let rsp = Rsp::next(&mut r, id::GET_CONTENTS_TABLE);
    assert_eq!(rsp.r.clone().u32().unwrap(), 2, "Bravo invoice and Echo invoice");

    // The search folder appears as FolderType 2 and goes away with DeleteFolder.
    assert!(e.state.store.search_criteria(acct, fid_row(fid)).await.unwrap().is_some());
    let mut df = Writer::new();
    hdr(&mut df, id::DELETE_FOLDER, 1, None);
    df.u8(0x01);
    fid.write(&mut df);
    let mut req = open_folder(0, 1, root);
    req.extend(df.into_vec());
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::DELETE_FOLDER).code, 0);
    assert!(e.state.store.search_criteria(acct, fid_row(fid)).await.unwrap().is_none());
}

#[tokio::test]
async fn reminders_and_todo_search_are_not_created_with_the_mailbox_and_open_existing_reopens_the_search_folder() {
    // StoreObjectType.SearchFolder: they are created on first use, never with the mailbox. A plain folder of that name would
    // make Outlook's CreateFolder(OpenExisting) open a generic folder instead of a search folder.
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    seed_inbox(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let root = ol.fids[0];
    for f in e.state.store.folders_all(acct).await.unwrap() {
        assert!(!["Reminders", "To-Do Search"].contains(&f.display_name.as_str()), "{} exists in a fresh mailbox", f.display_name);
    }
    let create = |open_existing: u8| {
        let mut cf = Writer::new();
        hdr(&mut cf, id::CREATE_FOLDER, 1, Some(2));
        cf.u8(2).u8(1).u8(open_existing).u8(0).utf16z("Reminders").utf16z("");
        let mut req = open_folder(0, 1, root);
        req.extend(cf.into_vec());
        req
    };
    let mut ids = Vec::new();
    for open_existing in [0u8, 1, 1] {
        let out = ol.exec(create(open_existing)).await;
        let mut r = Reader::new(&out);
        Rsp::next(&mut r, id::OPEN_FOLDER);
        r.skip(2).unwrap();
        let rsp = Rsp::next(&mut r, id::CREATE_FOLDER);
        assert_eq!(rsp.code, 0);
        let mut b = rsp.r;
        ids.push(StoreId::read(&mut b).unwrap());
        assert_eq!(b.u8().unwrap(), 0, "IsExistingFolder is 0 for a search folder");
    }
    assert!(ids.iter().all(|i| *i == ids[0]));
    let folders = e.state.store.folders_all(acct).await.unwrap();
    assert_eq!(folders.iter().filter(|f| f.display_name == "Reminders").count(), 1);
}

fn fid_row(f: StoreId) -> i64 {
    crate::ids::folder_from_fid(f).unwrap()
}

#[tokio::test]
async fn a_search_folder_restricts_on_the_parent_server_id_like_outlooks_reminders_folder() {
    // Exchange accepts PidTagParentSvrId (PtypServerId) in comparisons of search criteria (lab: Outlook's Reminders and
    // To-Do searches use it); only Exist and Size restrictions on it are ecTooComplex.
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    seed_inbox(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let root = ol.fids[0];
    let inbox = ol.inbox();
    let server_id = |f: StoreId| {
        let mut w = Writer::new();
        w.u8(1);
        f.write(&mut w);
        w.u64(0);
        w.u32(0);
        w.into_vec()
    };
    let prop = |op: u8, f: StoreId| {
        let sid = server_id(f);
        let mut w = Writer::new();
        w.u8(0x04).u8(op).u32(0x0E09_00FB).u32(0x0E09_00FB).u16(sid.len() as u16).bytes(&sid);
        w.into_vec()
    };
    let subject_invoice = {
        let mut w = Writer::new();
        w.u8(0x03).u32(0x0001_0001).u32(0x0037_001F).u32(0x0037_001F).utf16z("invoice");
        w.into_vec()
    };
    let and = |parts: &[Vec<u8>]| {
        let mut w = Writer::new();
        w.u8(0).u16(parts.len() as u16);
        for p in parts {
            w.bytes(p);
        }
        w.into_vec()
    };
    let mut cf = Writer::new();
    hdr(&mut cf, id::CREATE_FOLDER, 1, Some(2));
    cf.u8(2).u8(1).u8(0).u8(0).utf16z("Reminders").utf16z("");
    let mut req = open_folder(0, 1, root);
    req.extend(cf.into_vec());
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    let fid = StoreId::read(&mut Rsp::next(&mut r, id::CREATE_FOLDER).r).unwrap();

    let count_for = |restriction: Vec<u8>| {
        let mut set = Writer::new();
        hdr(&mut set, id::SET_SEARCH_CRITERIA, 1, None);
        set.u16(restriction.len() as u16).bytes(&restriction).u16(1);
        inbox.write(&mut set);
        set.u32(0);
        let mut req = open_folder(0, 1, fid);
        req.extend(set.into_vec());
        req.extend(contents_table(1, 2, 0));
        req
    };
    // Not in the inbox: nothing; in the inbox: both invoices.
    for (op, expected) in [(5u8, 0u32), (4u8, 2u32)] {
        let out = ol.exec(count_for(and(&[prop(op, inbox), subject_invoice.clone()]))).await;
        let mut r = Reader::new(&out);
        Rsp::next(&mut r, id::OPEN_FOLDER);
        r.skip(2).unwrap();
        assert_eq!(Rsp::next(&mut r, id::SET_SEARCH_CRITERIA).code, 0, "accepted");
        let rsp = Rsp::next(&mut r, id::GET_CONTENTS_TABLE);
        assert_eq!(rsp.r.clone().u32().unwrap(), expected, "op {op}");
    }
    // Exist on the computed tag stays ecTooComplex.
    let mut exist = Writer::new();
    exist.u8(0x08).u32(0x0E09_00FB);
    let out = ol.exec(count_for(exist.into_vec())).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::SET_SEARCH_CRITERIA).code, 0x8004_0117);
}

/// IPM subtree except Deleted Items, Drafts, Junk, Outbox and the sync issue folders.
#[tokio::test]
async fn all_tagged_items_lists_items_with_hashtags_outside_the_excluded_folders() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, acct).await;
    let store = &e.state.store;
    let key = ex_store::NamedPropKey::Name { guid: uuid::Uuid::from_u128(0x0002032900000000c000000000000046), name: "Hashtags".into() };
    let nid = store.named_property_ids(acct, &[key], true).await.unwrap()[0].unwrap();
    let tag = |item: i64| {
        let store = store.clone();
        async move { store.set_item_overlay(acct, item, &[crate::pv::to_blob(nid, &PropValue::MvUnicode(vec!["#plan".into()]))], &[]).await.unwrap() }
    };
    tag(ids[0]).await;
    tag(ids[1]).await;
    // One of the tagged items is moved to Deleted Items: no longer listed.
    let deleted = store.folder_by_role(acct, FolderRole::DeletedItems).await.unwrap().id;
    store.move_item(acct, ids[1], deleted).await.unwrap();
    let folder = store.default_folder_on_demand(acct, "alltaggeditems").await.unwrap().unwrap();
    let mut ol = Ol::start(&e, ALICE).await;
    let out = ol.exec([open_folder(0, 1, fid_for_folder_row(folder.id)), contents_table(1, 2, 0)].concat()).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    let rsp = Rsp::next(&mut r, id::GET_CONTENTS_TABLE);
    assert_eq!(rsp.r.clone().u32().unwrap(), 1);
}

#[tokio::test]
async fn document_centric_conversations_lists_inbox_items_with_the_document_flags() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, acct).await;
    let store = &e.state.store;
    let key = ex_store::NamedPropKey::Name { guid: uuid::Uuid::from_u128(0x0006200800000000c000000000000046), name: "ExchangeApplicationFlags".into() };
    let nid = store.named_property_ids(acct, &[key], true).await.unwrap()[0].unwrap();
    let flag = |item: i64, v: i32| {
        let store = store.clone();
        async move { store.set_item_overlay(acct, item, &[crate::pv::to_blob(nid, &PropValue::I32(v))], &[]).await.unwrap() }
    };
    flag(ids[0], 0x0040_0000).await;
    flag(ids[1], 0x0080_0001).await;
    // Other application flags only: not listed.
    flag(ids[2], 0x0000_0001).await;
    let folder = store.default_folder_on_demand(acct, "documentcentricconversations").await.unwrap().unwrap();
    let mut ol = Ol::start(&e, ALICE).await;
    let out = ol.exec([open_folder(0, 1, fid_for_folder_row(folder.id)), contents_table(1, 2, 0)].concat()).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    let rsp = Rsp::next(&mut r, id::GET_CONTENTS_TABLE);
    assert_eq!(rsp.r.clone().u32().unwrap(), 2);
}

/// Exchange keeps a recipient's properties as the client wrote them (RecipientTranslator): Outlook adds an address book
/// recipient as an Exchange (EX) row with its legacy DN and AB entry ID, and after SaveChanges it reloads the message
/// (ReloadCachedInformation) and gets the same recipient back. Answered as an SMTP one-off, Outlook refused to send a
/// reopened draft ("information about one or more recipients could not be obtained from the address book").
#[tokio::test]
async fn an_exchange_recipient_reads_back_as_written() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let drafts_fid = fid_for_folder_row(e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id);
    let dn = "/o=First Organization/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=bob";
    let ab_entry_id: Vec<u8> = [&[0u8, 0, 0, 0, 0xDC, 0xA7, 0x40, 0xC8][..], dn.as_bytes(), &[0]].concat();

    // Outlook writes the AB entry ID as PidTagRecipientEntryId, not PidTagEntryId.
    let cols = [PropTag::new(0x5FF7, pt::BINARY), PropTag::new(0x39FE, pt::UNICODE), PropTag::new(0x3A40, pt::BOOLEAN), PropTag::new(0x0FFE, pt::LONG)];
    let mut req = create_message(0, 1, drafts_fid);
    req.extend(set_props(1, &[(t::MESSAGE_CLASS, PropValue::Unicode("IPM.Note".into())), (t::SUBJECT, PropValue::Unicode("EX recipient".into()))]));
    let mut w = Writer::new();
    w.u8(id::MODIFY_RECIPIENTS).u8(0).u8(1).u16(cols.len() as u16);
    for c in cols {
        w.u32(c.0);
    }
    let mut row = Writer::new();
    // Exchange address (1), display name (0x10), transmittable same as display (0x40), Unicode (0x200), simple name (0x400).
    row.u16(0x0001 | 0x0010 | 0x0040 | 0x0200 | 0x0400).u8(0).u8(0).bytes(dn.as_bytes()).u8(0).utf16z("Bob Builder").utf16z("bob");
    row.u16(cols.len() as u16);
    let cells = [
        Cell::Value(PropValue::Binary(ab_entry_id.clone())),
        Cell::Value(PropValue::Unicode(BOB.into())),
        Cell::Value(PropValue::Bool(true)),
        Cell::Value(PropValue::I32(6)),
    ];
    crate::props::write_row(&mut row, &cols, &cells, Style::Rop);
    w.u16(1).u32(0).u8(1).u16(row.len() as u16).bytes(row.as_slice());
    req.extend(w.into_vec());
    req.extend(save_changes(1, 1));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::CREATE_MESSAGE).code, 0);
    r.skip(1).unwrap();
    assert_eq!(Rsp::next(&mut r, id::SET_PROPERTIES).code, 0);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::MODIFY_RECIPIENTS).code, 0);
    assert_eq!(Rsp::next(&mut r, id::SAVE_CHANGES_MESSAGE).code, 0);
    r.skip(1).unwrap();
    let mid = StoreId::read(&mut r).unwrap();

    // The message object's recipient columns are those of the client's ModifyRecipients, and the row flags come from the stored properties as on the lab (0x06D1).
    let out = ol.exec(simple(id::RELOAD_CACHED_INFORMATION, 1, &[0, 0])).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::RELOAD_CACHED_INFORMATION).code, 0);
    let value = check_exchange_recipient(&mut r, dn, &cols);
    assert_eq!(value(0x5FF7), Some(PropValue::Binary(ab_entry_id.clone())));
    assert_eq!(value(0x39FE), Some(PropValue::Unicode(BOB.into())));

    // A later session opens the saved draft: no recipient columns (a new message object, as on the lab), the
    // recipient is still the one the client wrote.
    let mut ol = Ol::start(&e, ALICE).await;
    let out = ol.exec(open_message_mode(0, 1, drafts_fid, mid, 1)).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::OPEN_MESSAGE).code, 0);
    let _ = check_exchange_recipient(&mut r, dn, &[]);

    // Asking for columns (a ModifyRecipients without rows) shows the stored values.
    let ask = [PropTag::new(0x0FFF, pt::BINARY), PropTag::new(0x300B, pt::BINARY), PropTag::new(0x3002, pt::UNICODE), PropTag::new(0x3003, pt::UNICODE), PropTag::new(0x3A20, pt::UNICODE)];
    let mut w = Writer::new();
    w.u8(id::MODIFY_RECIPIENTS).u8(0).u8(1).u16(ask.len() as u16);
    for c in ask {
        w.u32(c.0);
    }
    w.u16(0);
    let mut req = w.into_vec();
    req.extend(simple(id::RELOAD_CACHED_INFORMATION, 1, &[0, 0]));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::MODIFY_RECIPIENTS).code, 0);
    assert_eq!(Rsp::next(&mut r, id::RELOAD_CACHED_INFORMATION).code, 0);
    let value = check_exchange_recipient(&mut r, dn, &ask);
    assert_eq!(value(0x0FFF), Some(PropValue::Binary(ab_entry_id.clone())), "the AB entry ID as written");
    assert_eq!(value(0x300B), Some(PropValue::Binary([b"EX:", dn.to_ascii_uppercase().as_bytes(), b"\0"].concat())));
    assert_eq!(value(0x3002), Some(PropValue::Unicode("EX".into())));
    assert_eq!(value(0x3003), Some(PropValue::Unicode(dn.into())));
    assert_eq!(value(0x3A20), Some(PropValue::Unicode("Bob Builder".into())), "transmittable name: the display name");

    // Fewer columns than before is a format error (RecipientTranslator.VerifyNewExtraPropertyTags).
    let mut w = Writer::new();
    w.u8(id::MODIFY_RECIPIENTS).u8(0).u8(1).u16(1).u32(ask[0].0).u16(0);
    let out = ol.exec(w.into_vec()).await;
    assert_eq!(Rsp::next(&mut Reader::new(&out), id::MODIFY_RECIPIENTS).code, ec::RPC_FORMAT);
}

/// Reads the rest of an OpenMessage or ReloadCachedInformation answer: one To recipient, an Exchange row for `dn`
/// with the columns `cols`. Returns a lookup of the row's column values.
fn check_exchange_recipient(r: &mut Reader<'_>, dn: &str, cols: &[PropTag]) -> impl Fn(u16) -> Option<PropValue> {
    r.skip(1).unwrap(); // HasNamedProperties
    for _ in 0..2 {
        match r.u8().unwrap() {
            4 => drop(r.utf16z().unwrap()),
            2 | 3 => drop(r.cstr().unwrap()),
            _ => {}
        }
    }
    assert_eq!(r.u16().unwrap(), 1, "recipient count");
    let ncols = r.u16().unwrap() as usize;
    let tags: Vec<PropTag> = (0..ncols).map(|_| PropTag(r.u32().unwrap())).collect();
    assert_eq!(tags, cols, "recipient columns");
    assert_eq!(r.u8().unwrap(), 1, "row count");
    assert_eq!(r.u8().unwrap(), 1, "recipient type To");
    r.skip(4).unwrap(); // code page, reserved
    let size = r.u16().unwrap() as usize;
    let mut row = r.sub(size).unwrap();
    let flags = row.u16().unwrap();
    assert_eq!(flags, 0x06D1, "EX, display name, responsibility, transmittable same as display, unicode, simple name");
    assert_eq!((row.u8().unwrap(), row.u8().unwrap()), (0, 0), "prefix length, display type");
    assert_eq!(row.cstr().unwrap(), dn.as_bytes());
    assert_eq!(row.utf16z().unwrap(), "Bob Builder");
    assert_eq!(row.utf16z().unwrap(), "bob");
    assert_eq!(row.u16().unwrap() as usize, tags.len());
    let cells = crate::props::read_row(&mut row, &tags, Style::Rop).unwrap();
    move |id: u16| tags.iter().zip(&cells).find(|(t, _)| t.id() == id).and_then(|(_, c)| if let Cell::Value(v) = c { Some(v.clone()) } else { None })
}

#[tokio::test]
async fn a_draft_saved_without_a_sender_has_none_until_the_client_sets_one() {
    // The lab answers ecNotFound for the sender and sent-representing properties of a draft Outlook saved, and
    // Outlook sets them itself when it sends (lab recording of a reopened draft's send).
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let drafts_fid = fid_for_folder_row(e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id);
    let mut ol = Ol::start(&e, ALICE).await;
    let mut req = create_message(0, 1, drafts_fid);
    req.extend(set_props(1, &[(t::MESSAGE_CLASS, PropValue::Unicode("IPM.Note".into())), (t::SUBJECT, PropValue::Unicode("no sender".into()))]));
    req.extend(save_changes(1, 1));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::CREATE_MESSAGE).code, 0);
    r.skip(1).unwrap();
    assert_eq!(Rsp::next(&mut r, id::SET_PROPERTIES).code, 0);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::SAVE_CHANGES_MESSAGE).code, 0);
    r.skip(1).unwrap();
    let mid = StoreId::read(&mut r).unwrap();

    let sender = [PropTag::new(0x0C1A, pt::UNICODE), PropTag::new(0x0C1F, pt::UNICODE), PropTag::new(0x0C1E, pt::UNICODE), PropTag::new(0x0042, pt::UNICODE), PropTag::new(0x0065, pt::UNICODE), PropTag::new(0x5D01, pt::UNICODE)];
    let read = |cells: &[Cell]| cells.iter().map(|c| matches!(c, Cell::Error(_))).collect::<Vec<_>>();
    let mut ol = Ol::start(&e, ALICE).await;
    let out = ol.exec(open_message_mode(0, 1, drafts_fid, mid, 1)).await;
    assert_eq!(Rsp::next(&mut Reader::new(&out), id::OPEN_MESSAGE).code, 0);
    let out = ol.exec(get_props(1, &sender)).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC);
    let mut b = rsp.r;
    let cells = read_row(&mut b, &sender, Style::Rop).unwrap();
    assert_eq!(read(&cells), vec![true; sender.len()], "no sender properties: {cells:?}");

    // Outlook sets the sender when it sends; then the message has one.
    let me = "/o=First Organization/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=alice";
    let mut req = set_props(1, &[(PropTag::new(0x0C1A, pt::UNICODE), PropValue::Unicode("Alice".into())), (PropTag::new(0x0C1E, pt::UNICODE), PropValue::Unicode("EX".into())), (PropTag::new(0x0C1F, pt::UNICODE), PropValue::Unicode(me.into()))]);
    req.extend(save_changes(1, 1));
    req.extend(get_props(1, &sender[..1]));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::SET_PROPERTIES).code, 0);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::SAVE_CHANGES_MESSAGE).code, 0);
    r.skip(1).unwrap();
    StoreId::read(&mut r).unwrap();
    let rsp = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC);
    let mut b = rsp.r;
    let cells = read_row(&mut b, &sender[..1], Style::Rop).unwrap();
    assert!(matches!(&cells[0], Cell::Value(_)), "a sender once the client set one: {cells:?}");
}

/// The RopNotify entries of an Execute response: (handle, flags, the rest of the notification up to the next one).
fn notifies(out: &[u8]) -> Vec<(u32, u16, Vec<u8>)> {
    let mut v = Vec::new();
    let mut i = 0;
    while let Some(p) = out[i..].iter().position(|b| *b == id::NOTIFY) {
        let s = i + p;
        if s + 8 > out.len() {
            break;
        }
        let h = u32::from_le_bytes(out[s + 1..s + 5].try_into().unwrap());
        let flags = u16::from_le_bytes([out[s + 6], out[s + 7]]);
        let next = out[s + 8..].iter().position(|b| *b == id::NOTIFY).map_or(out.len(), |q| s + 8 + q);
        v.push((h, flags, out[s + 8..next].to_vec()));
        i = s + 8;
    }
    v
}

#[tokio::test]
async fn a_contents_table_reports_its_row_changes_on_its_own_handle() {
    // Exchange (MapiViewMessage.OnNotification): a contents table opened without NoNotifications gets RowAdded with
    // the row in its columns and the row before it, and RowDeleted, on the table's handle (lab: flags 0x8100).
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, acct).await;
    let inbox = inbox_row(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let out = ol.exec(open_folder(0, 1, ol.inbox())).await;
    assert_eq!(Rsp::next(&mut Reader::new(&out), id::OPEN_FOLDER).code, 0);
    let cols = [t::MID, t::SUBJECT];
    let mut req = contents_table(1, 2, 0);
    req.extend(set_columns(2, &cols));
    req.extend(sort_table(2, t::MESSAGE_DELIVERY_TIME, true));
    req.extend(query_rows(2, true, 50));
    ol.exec(req).await;
    let table = ol.hs[2];

    // Between Delta (the 13th) and Charlie (the 12th).
    let raw = mail("Dave <dave@example.test>", "alice@example.test", "Fresh mail", "hello");
    let it = e.state.store.append_message(acct, inbox, &raw, Flags::default(), &[], Some(delivery(2023, 1, 12) + chrono::Duration::hours(1))).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let out = ol.exec(vec![]).await;
    let n = notifies(&out);
    assert_eq!(n.len(), 1, "{n:?}");
    let (h, flags, body) = &n[0];
    assert_eq!((*h, *flags), (table, 0x8100));
    let mut b = Reader::new(body);
    assert_eq!(b.u16().unwrap(), 3, "RowAdded");
    assert_eq!(StoreId::read(&mut b).unwrap(), ol.inbox());
    assert_eq!(StoreId::read(&mut b).unwrap(), crate::ids::mid_for_item_row(it.id));
    assert_eq!(b.u32().unwrap(), 0);
    assert_eq!(StoreId::read(&mut b).unwrap(), ol.inbox(), "previous row's folder");
    assert_eq!(StoreId::read(&mut b).unwrap(), crate::ids::mid_for_item_row(ids[3]), "previous row: Delta");
    assert_eq!(b.u32().unwrap(), 0);
    let size = usize::from(b.u16().unwrap());
    let row = b.bytes(size).unwrap();
    let cells = read_row(&mut Reader::new(row), &cols, Style::Rop).unwrap();
    assert_eq!(text(&cells[1]), "Fresh mail");
    assert!(b.rest().is_empty());

    e.state.store.delete_item(acct, it.id).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let out = ol.exec(vec![]).await;
    let n = notifies(&out);
    assert_eq!(n.len(), 1, "{n:?}");
    let (h, flags, body) = &n[0];
    assert_eq!((*h, *flags), (table, 0x8100));
    let mut b = Reader::new(body);
    assert_eq!(b.u16().unwrap(), 4, "RowDeleted");
    assert_eq!(StoreId::read(&mut b).unwrap(), ol.inbox());
    assert_eq!(StoreId::read(&mut b).unwrap(), crate::ids::mid_for_item_row(it.id));
    assert_eq!(b.u32().unwrap(), 0);
    assert!(b.rest().is_empty());

    // A later change does not repeat the deletion the table was told about (the tombstone is older than the baseline).
    e.state.store.append_message(acct, inbox, &raw, Flags::default(), &[], Some(delivery(2023, 1, 12) + chrono::Duration::hours(2))).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let n = notifies(&ol.exec(vec![]).await);
    assert_eq!(n.len(), 1, "{n:?}");
    assert_eq!(u16::from_le_bytes([n[0].2[0], n[0].2[1]]), 3, "only RowAdded");

    // A table opened with NoNotifications hears nothing.
    let out = ol.exec(simple(id::RELEASE, 2, &[])).await;
    let _ = out;
    ol.exec(contents_table(1, 2, 0x10)).await;
    e.state.store.append_message(acct, inbox, &raw, Flags::default(), &[], None).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(notifies(&ol.exec(vec![]).await).is_empty());
}

#[tokio::test]
async fn a_table_row_notification_over_64_kib_is_dropped_not_sent_as_table_changed() {
    // Exchange (`NotificationHandler`): a row notification that does not fit an empty response is dropped ("DROPPED TOO
    // LARGE") unless the table may shed its longest value (NoColumnTruncation, which exmail's tables never have).
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let _ = seed_inbox(&e, acct).await;
    let inbox = inbox_row(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    ol.exec(open_folder(0, 1, ol.inbox())).await;
    // 300 subject columns of 255 characters: a row of about 150 KB.
    let mut cols = vec![t::MID];
    cols.extend(std::iter::repeat_n(t::SUBJECT, 300));
    let mut req = contents_table(1, 2, 0);
    req.extend(set_columns(2, &cols));
    req.extend(sort_table(2, t::MESSAGE_DELIVERY_TIME, true));
    req.extend(query_rows(2, true, 50));
    ol.exec(req).await;
    let long = "x".repeat(400);
    let raw = mail("Dave <dave@example.test>", "alice@example.test", &long, "hello");
    e.state.store.append_message(acct, inbox, &raw, Flags::default(), &[], None).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(notifies(&ol.exec(vec![]).await).is_empty(), "dropped, and not replaced by a TableChanged");
}

#[tokio::test]
async fn a_hierarchy_table_reports_a_folder_whose_contents_changed_as_modified() {
    // Exchange (MapiViewFolder.OnNotification): the folder's ObjectModified is RowModified for the hierarchy tables
    // that list it; the lab sends it with the Message and SearchFolder modifiers (0xC100) and a zero message id.
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = inbox_row(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let ipm = ol.fids[3];
    let cols = [PropTag::new(0x6748, pt::I8), t::DISPLAY_NAME];
    let mut req = open_folder(0, 1, ipm);
    req.extend(hierarchy_table(1, 2, 0));
    req.extend(set_columns(2, &cols));
    req.extend(query_rows(2, true, 50));
    ol.exec(req).await;
    let table = ol.hs[2];

    let raw = mail("Dave <dave@example.test>", "alice@example.test", "Fresh mail", "hello");
    e.state.store.append_message(acct, inbox, &raw, Flags::default(), &[], None).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let out = ol.exec(vec![]).await;
    let n = notifies(&out);
    assert_eq!(n.len(), 1, "{n:?}");
    let (h, flags, body) = &n[0];
    assert_eq!((*h, *flags), (table, 0xC100));
    let mut b = Reader::new(body);
    assert_eq!(b.u16().unwrap(), 5, "RowModified");
    assert_eq!(StoreId::read(&mut b).unwrap(), ol.inbox());
    assert_eq!(b.u64().unwrap(), 0, "no message");
    assert_eq!(b.u32().unwrap(), 0);
    b.skip(8 + 8 + 4).unwrap();
    let size = usize::from(b.u16().unwrap());
    let cells = read_row(&mut Reader::new(b.bytes(size).unwrap()), &cols, Style::Rop).unwrap();
    assert_eq!(text(&cells[1]), "Inbox");
}

#[tokio::test]
async fn an_unsupported_rop_does_not_end_the_batch() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    // These ROPs exist in the RopId enum and have a request parser, but this server does not implement
    // them. Each must be skipped by its exact input size and answered with ecNotSupported, so the ROPs after it in
    // the same buffer still run.
    let mut w = Writer::new();
    // RopProgress 0x50 (LogonId, InputHandleIndex, WantCancel): Exchange answers ecNotSupported when the logon has no
    // asynchronous operation running, and the request still has to be skipped by its size.
    w.u8(id::PROGRESS).u8(0).u8(0).u8(0);
    // RopGetStoreState: a request this server does implement.
    w.u8(id::GET_STORE_STATE).u8(0).u8(0);
    let out = ol.exec(w.into_vec()).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::PROGRESS);
    assert_eq!(rsp.code, ec::NOT_SUPPORTED, "Progress without an async operation must answer ecNotSupported");
    let rsp = Rsp::next(&mut r, id::GET_STORE_STATE);
    assert_eq!(rsp.code, 0, "the ROP after the unsupported ones must still run");
}

// ---- conversation properties --------------------------------------------------------------------------------

#[tokio::test]
async fn conversation_properties_of_a_delivered_message() {
    use base64::Engine;
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = inbox_row(&e, acct).await;
    // A reply: one child block after the 22 byte header.
    let mut index = vec![1u8, 1, 2, 3, 4, 5];
    index.extend(0x10u8..0x20);
    index.extend([9, 9, 9, 9, 9]);
    let thread = base64::engine::general_purpose::STANDARD.encode(&index);
    let raw = format!("From: Carol <carol@example.test>\r\nTo: alice@example.test\r\nSubject: RE: Budget plan\r\nThread-Index: {thread}\r\nDate: Tue, 03 Jan 2023 08:30:00 +0000\r\n\r\nbody\r\n");
    let it = e.state.store.append_message(acct, inbox, raw.as_bytes(), Flags::default(), &[], Some(delivery(2023, 1, 3))).await.unwrap();
    let plain = mail("Carol <carol@example.test>", "alice@example.test", "Budget plan", "first");
    let it2 = e.state.store.append_message(acct, inbox, &plain, Flags::default(), &[], Some(delivery(2023, 1, 4))).await.unwrap();
    let mut ol = Ol::start(&e, ALICE).await;
    let tags = [t::CONVERSATION_TOPIC, t::CONVERSATION_INDEX, t::CONVERSATION_ID, t::CONVERSATION_INDEX_TRACKING];
    let want_id = ex_store::conversation::hash_topic("Budget plan").to_vec();

    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(open_message(0, 2, ol.inbox(), mid_for_item_row(it.id)));
    req.extend(open_message(0, 3, ol.inbox(), mid_for_item_row(it2.id)));
    ol.exec(req).await;
    let out = ol.exec(get_props(2, &tags)).await;
    let mut r = Reader::new(&out);
    let mut b = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC).r;
    let row = read_row(&mut b, &tags, Style::Rop).unwrap();
    assert_eq!(text(&row[0]), "Budget plan", "the topic is the normalized subject");
    assert_eq!(val(&row[1]), &PropValue::Binary(index.clone()), "the Thread-Index header is the stored index");
    assert_eq!(val(&row[2]), &PropValue::Binary(want_id.clone()), "no tracking: the id is the topic hash");
    assert!(!matches!(row[3], Cell::Value(_)), "ConversationIndexTracking is absent: {:?}", row[3]);
    // The same topic names the same conversation, and a message without a Thread-Index gets a new 22 byte index.
    let out = ol.exec(get_props(3, &tags)).await;
    let mut r = Reader::new(&out);
    let mut b = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC).r;
    let row2 = read_row(&mut b, &tags, Style::Rop).unwrap();
    assert_eq!(val(&row2[2]), &PropValue::Binary(want_id.clone()));
    match val(&row2[1]) {
        PropValue::Binary(v) => assert!(v.len() == 22 && v[0] == 1),
        o => panic!("{o:?}"),
    }

    // The contents table serves the same values.
    let mut req = contents_table(1, 4, 0);
    req.extend(set_columns(4, &tags));
    req.extend(query_rows(4, true, 10));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::GET_CONTENTS_TABLE);
    r.skip(4).unwrap();
    Rsp::next(&mut r, id::SET_COLUMNS);
    r.skip(1).unwrap();
    let (_, rows) = parse_rows(r.rest(), &tags);
    assert_eq!(rows.len(), 2);
    for row in &rows {
        assert_eq!(text(&row[0]), "Budget plan");
        assert_eq!(val(&row[2]), &PropValue::Binary(want_id.clone()));
    }
    assert!(rows.iter().any(|r| val(&r[1]) == &PropValue::Binary(index.clone())));
}

/// PidTagConversationIndex is stored (`SetMessageConversationIndex`), and with PidTagConversationIndexTracking true the
/// id is the GUID inside that index (`FabricateConversationId`).
#[tokio::test]
async fn client_set_conversation_index_and_tracking_drive_the_conversation_id() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let mid = mid_for_item_row(ids[0]);
    let mut index = vec![1u8, 7, 7, 7, 7, 7];
    index.extend(0xA0u8..0xB0);
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(open_message_mode(0, 2, ol.inbox(), mid, 1));
    ol.exec(req).await;
    let out = ol.exec(set_props(2, &[(t::CONVERSATION_ID, PropValue::Binary(vec![5; 16])), (t::CONVERSATION_INDEX, PropValue::Binary(index.clone())), (t::CONVERSATION_INDEX_TRACKING, PropValue::Bool(true))])).await;
    let mut r = Reader::new(&out);
    let mut b = Rsp::next(&mut r, id::SET_PROPERTIES).r;
    assert_eq!(b.u16().unwrap(), 1, "one problem");
    assert_eq!(b.u16().unwrap(), 0, "index of the first property");
    assert_eq!(b.u32().unwrap(), t::CONVERSATION_ID.0);
    assert_eq!(b.u32().unwrap(), 0x8007_0005, "ecAccessDenied");
    ol.exec(save_changes(2, 2)).await;

    // A new session reads what was saved.
    let mut ol = Ol::start(&e, ALICE).await;
    let tags = [t::CONVERSATION_INDEX, t::CONVERSATION_ID, t::CONVERSATION_INDEX_TRACKING];
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(open_message(0, 2, ol.inbox(), mid));
    ol.exec(req).await;
    let out = ol.exec(get_props(2, &tags)).await;
    let mut r = Reader::new(&out);
    let mut b = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC).r;
    let row = read_row(&mut b, &tags, Style::Rop).unwrap();
    assert_eq!(val(&row[0]), &PropValue::Binary(index.clone()));
    assert_eq!(val(&row[1]), &PropValue::Binary(index[6..22].to_vec()), "tracking: the GUID of the index");
    assert_eq!(val(&row[2]), &PropValue::Bool(true));
}

#[tokio::test]
async fn an_appointment_written_outside_mapi_shows_location_reminder_and_global_object_id() {
    // Exchange registers the names of an appointment's properties when the first writer (EWS) uses them and
    // CalendarItemBase exposes GlobalObjectId / CleanGlobalObjectId; a client resolves the names without the create
    // flag and must find the values.
    use crate::named::NamedDef;
    use crate::named_defs as nd;
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let cal = e.state.store.folder_by_role(acct, FolderRole::Calendar).await.unwrap().id;
    let c = ex_pim::CalendarItem {
        uid: "ews-made-1@example.test".into(),
        subject: "Planning".into(),
        start: Some(Utc.with_ymd_and_hms(2027, 3, 3, 10, 0, 0).unwrap()),
        end: Some(Utc.with_ymd_and_hms(2027, 3, 3, 11, 0, 0).unwrap()),
        location: "Room 4".into(),
        reminder_minutes: Some(30),
        ..Default::default()
    };
    let it = e
        .state
        .store
        .create_item(acct, cal, ex_store::NewItem { item_class: "IPM.Appointment".into(), subject: "Planning".into(), props: c.to_props(), flags: Flags::default(), keywords: vec![] })
        .await
        .unwrap();
    let mut ol = Ol::start(&e, ALICE).await;
    let defs: [&NamedDef; 4] = [&nd::LID_LOCATION, &nd::LID_REMINDER_SET, &nd::LID_GLOBAL_OBJECT_ID, &nd::LID_CLEAN_GLOBAL_OBJECT_ID];
    let mut w = Writer::new();
    hdr(&mut w, id::GET_PROPERTY_IDS_FROM_NAMES, 0, None);
    w.u8(0).u16(defs.len() as u16);
    for d in defs {
        let ex_store::NamedPropKey::Lid { guid, lid } = d.key() else { panic!() };
        w.u8(0).guid(&guid).u32(lid);
    }
    let out = ol.exec(w.into_vec()).await;
    let mut r = Reader::new(&out);
    let mut rsp = Rsp::next(&mut r, id::GET_PROPERTY_IDS_FROM_NAMES);
    assert_eq!(rsp.code, 0);
    assert_eq!(rsp.r.u16().unwrap(), 4);
    let tags: Vec<PropTag> = defs.iter().map(|d| PropTag::new(rsp.r.u16().unwrap(), d.ptype)).collect();
    assert!(tags.iter().all(|t| t.id() != 0), "the names are registered: {tags:?}");
    let fid = fid_for_folder_row(cal);
    let mut req = open_folder(0, 1, fid);
    req.extend(open_message(0, 2, fid, mid_for_item_row(it.id)));
    req.extend(get_props(2, &tags));
    let out = ol.exec(req).await;
    // The response of GetProps follows the OpenMessage one.
    let at = out.windows(2).rposition(|p| p == [id::GET_PROPERTIES_SPECIFIC, 2]).expect("GetProps response");
    let mut r = Reader::new(&out[at..]);
    let mut rsp = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC);
    assert_eq!(rsp.code, 0);
    let row = read_row(&mut rsp.r, &tags, Style::Rop).unwrap();
    assert_eq!(text(&row[0]), "Room 4");
    assert_eq!(val(&row[1]), &PropValue::Bool(true));
    let goid = |c: &Cell| match val(c) {
        PropValue::Binary(b) => ex_cal::goid::GlobalObjectId::parse(b).unwrap(),
        v => panic!("{v:?}"),
    };
    assert_eq!(goid(&row[2]).uid(), "ews-made-1@example.test");
    assert_eq!(goid(&row[3]).uid(), "ews-made-1@example.test");
}

/// Alice saves a draft to Bob as a Bcc recipient only, with a deferred send time one hour ahead (and, optionally,
/// PidTagDeleteAfterSubmit), then submits it. Returns Alice's and Bob's account ids and the time.
async fn submit_deferred(e: &Env, ol: &mut Ol<'_>, delete_after: bool) -> (i64, i64, chrono::DateTime<Utc>) {
    let alice = account_id(e, ALICE).await;
    let bob = account_id(e, BOB).await;
    let drafts_row = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let at = Utc::now() + chrono::Duration::hours(1);
    let mut props = vec![
        (t::MESSAGE_CLASS, PropValue::Unicode("IPM.Note".into())),
        (t::SUBJECT, PropValue::Unicode("Scheduled".into())),
        (t::BODY, PropValue::Unicode("later".into())),
        (t::MESSAGE_FLAGS, PropValue::I32(0x08)),
        (PropTag::new(0x3FEF, pt::SYSTIME), PropValue::SysTime(crate::pv::filetime(at))),
    ];
    if delete_after {
        props.push((t::DELETE_AFTER_SUBMIT, PropValue::Bool(true)));
    }
    let mut req = create_message(0, 1, fid_for_folder_row(drafts_row));
    req.extend(set_props(1, &props));
    req.extend(modify_recipients(1, &[(0, 3, "Bob", BOB)]));
    req.extend(save_changes(1, 1));
    ol.exec(req).await;
    let out = ol.exec(simple(id::SUBMIT_MESSAGE, 1, &[0])).await;
    assert_eq!(Rsp::next(&mut Reader::new(&out), id::SUBMIT_MESSAGE).code, 0, "SubmitMessage");
    (alice, bob, at)
}

async fn count_in(e: &Env, acct: i64, role: FolderRole) -> usize {
    let f = e.state.store.folder_by_role(acct, role).await.unwrap().id;
    e.state.store.items(acct, f).await.unwrap().len()
}

#[tokio::test]
async fn submit_with_a_deferred_time_is_held_then_sent_to_the_bcc_recipient() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let (alice, bob, at) = submit_deferred(&e, &mut ol, false).await;
    assert_eq!(count_in(&e, alice, FolderRole::Outbox).await, 1, "held in the Outbox");
    assert_eq!(count_in(&e, alice, FolderRole::SentItems).await, 0);
    assert_eq!(ex_smtp::deferred::send_due(&e.state, Utc::now()).await, 0);
    assert_eq!(count_in(&e, bob, FolderRole::Inbox).await, 0);

    assert_eq!(ex_smtp::deferred::send_due(&e.state, at + chrono::Duration::minutes(1)).await, 1);
    assert_eq!(count_in(&e, bob, FolderRole::Inbox).await, 1, "the Bcc recipient got it");
    assert_eq!(count_in(&e, alice, FolderRole::Outbox).await, 0);
    assert_eq!(count_in(&e, alice, FolderRole::SentItems).await, 1);
    assert_eq!(ex_smtp::deferred::send_due(&e.state, at + chrono::Duration::hours(2)).await, 0);
}

#[tokio::test]
async fn a_held_message_the_client_removed_or_changed_is_not_sent() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let (alice, bob, at) = submit_deferred(&e, &mut ol, false).await;
    let outbox = e.state.store.folder_by_role(alice, FolderRole::Outbox).await.unwrap().id;
    let item = e.state.store.items(alice, outbox).await.unwrap().remove(0);
    // Cancel by deleting the Outbox item.
    e.state.store.purge_item(alice, item.id).await.unwrap();
    assert_eq!(ex_smtp::deferred::send_due(&e.state, at + chrono::Duration::minutes(1)).await, 0);
    assert_eq!(count_in(&e, bob, FolderRole::Inbox).await, 0);

    // Cancel by clearing the time (the message is opened and edited).
    let (alice, bob, at) = submit_deferred(&e, &mut ol, false).await;
    let item = e.state.store.items(alice, outbox).await.unwrap().remove(0);
    e.state.store.set_item_overlay(alice, item.id, &[], &[0x3FEF]).await.unwrap();
    assert_eq!(ex_smtp::deferred::send_due(&e.state, at + chrono::Duration::minutes(1)).await, 0);
    assert_eq!(count_in(&e, bob, FolderRole::Inbox).await, 0);
}

#[tokio::test]
async fn a_held_message_with_delete_after_submit_keeps_no_sent_copy() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let (alice, bob, at) = submit_deferred(&e, &mut ol, true).await;
    assert_eq!(ex_smtp::deferred::send_due(&e.state, at + chrono::Duration::minutes(1)).await, 1);
    assert_eq!(count_in(&e, bob, FolderRole::Inbox).await, 1);
    assert_eq!(count_in(&e, alice, FolderRole::SentItems).await, 0);
    assert_eq!(count_in(&e, alice, FolderRole::Outbox).await, 0);
}

/// Under a hold RopHardDeleteMessages keeps the message in Recoverable Items\Purges; a second one there is refused as a
/// partial completion with the message still in place.
#[tokio::test]
async fn a_hold_keeps_a_hard_delete_in_purges() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, acct).await;
    let store = &e.state.store;
    store.set_attr(acct, ex_store::quota::attrs::LITIGATION_HOLD, "true", ex_store::Source::Local).await.unwrap();
    let mut ol = Ol::start(&e, ALICE).await;
    let mid = mid_for_item_row(ids[0]);
    let purges = store.dumpster_folder(acct, ex_store::DumpsterFolder::Purges).await.unwrap();

    let mut req = open_folder(0, 1, ol.inbox());
    let mut dm = Writer::new();
    dm.u8(id::HARD_DELETE_MESSAGES).u8(0).u8(1).u8(0).u8(0);
    dm.bytes(&mid_list(&[mid]));
    req.extend(dm.into_vec());
    ol.exec(req).await;
    assert_eq!(store.item(acct, ids[0]).await.unwrap().folder_id, purges.id);

    let mut req = open_folder(0, 2, fid_for_folder_row(purges.id));
    let mut dm = Writer::new();
    dm.u8(id::HARD_DELETE_MESSAGES).u8(0).u8(2).u8(0).u8(0);
    dm.bytes(&mid_list(&[mid]));
    req.extend(dm.into_vec());
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    let rsp = Rsp::next(&mut r, id::HARD_DELETE_MESSAGES);
    assert_eq!(rsp.code, 0);
    assert_eq!(rsp.r.clone().u8().unwrap(), 1, "partial completion");
    assert_eq!(store.item(acct, ids[0]).await.unwrap().folder_id, purges.id);
}

/// A save from a MAPI client versions a tracked change under a litigation hold and is refused inside Recoverable Items.
#[tokio::test]
async fn a_hold_versions_a_mapi_change() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, acct).await;
    let store = &e.state.store;
    store.set_attr(acct, ex_store::quota::attrs::LITIGATION_HOLD, "true", ex_store::Source::Local).await.unwrap();
    let subject = |s: &str| ex_store::PropBlob { tag: 0x0037_001F, value: s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect() };
    let importance = ex_store::PropBlob { tag: 0x0017_0003, value: 2i32.to_le_bytes().to_vec() };
    let versions = store.dumpster_folder(acct, ex_store::DumpsterFolder::Versions).await.unwrap().id;
    store.set_item_overlay(acct, ids[0], std::slice::from_ref(&importance), &[]).await.unwrap();
    assert!(store.items(acct, versions).await.unwrap().is_empty());
    store.set_item_overlay(acct, ids[0], &[subject("changed")], &[]).await.unwrap();
    assert_eq!(store.items(acct, versions).await.unwrap().len(), 1);
    let kept = store.items(acct, versions).await.unwrap()[0].id;
    let refused = store.set_item_overlay(acct, kept, &[subject("again")], &[]).await;
    assert!(matches!(refused, Err(ex_store::Error::DumpsterUpdate(_))), "{:?}", refused.map(|i| i.id));
}

/// "Never Delete" from desktop
/// PidTagRetentionFlags with the explicit bit. The assistant takes both as set by the user.
#[tokio::test]
async fn never_delete_as_outlook_writes_it_keeps_messages() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let store = &e.state.store;
    let shell = ex_directory::shell::Env {
        hostname: e.state.config.hostname.clone(),
        domains: e.state.config.domains.clone(),
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    for args in [
        &["New-RetentionPolicyTag", "all30", "-Type", "All", "-RetentionEnabled", "$true", "-AgeLimitForRetention", "30", "-RetentionAction", "DeleteAndAllowRecovery"][..],
        &["New-RetentionPolicyTag", "keep", "-Type", "Personal", "-RetentionEnabled", "$false", "-RetentionAction", "DeleteAndAllowRecovery"],
        &["New-RetentionPolicy", "p", "-RetentionPolicyTagLinks", "all30,keep"],
        &["Set-Mailbox", "alice", "-RetentionPolicy", "p"],
    ] {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        ex_directory::shell::run(store, &shell, &args, &mut Vec::new(), &mut Vec::new()).await.unwrap();
    }
    let keep = ex_directory::retention::load_tags(store).await.unwrap().into_iter().find(|t| t.name == "keep").unwrap().retention_uuid();
    let ids = seed_inbox(&e, acct).await;
    let inbox = inbox_row(&e, acct).await;
    let kept = store.create_folder(acct, inbox, "Kept", "IPF.Note").await.unwrap().id;
    let raw = mail("Carol <carol@example.test>", "alice@example.test", "in the folder", "x");
    let inside = store.append_message(acct, kept, &raw, Flags::default(), &[], Some(delivery(2023, 1, 2))).await.unwrap().id;
    let tag = (PropTag::new(0x3019, pt::BINARY), PropValue::Binary(keep.to_bytes_le().to_vec()));
    let period = (PropTag::new(0x301A, pt::LONG), PropValue::I32(0));
    let flags = (PropTag::new(0x301D, pt::LONG), PropValue::I32(1));

    let mut ol = Ol::start(&e, ALICE).await;
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(open_message_mode(0, 2, ol.inbox(), mid_for_item_row(ids[0]), 1));
    req.extend(set_props(2, &[tag.clone(), period.clone()]));
    req.extend(save_changes(2, 2));
    req.extend(open_folder(0, 3, StoreId::from_wire(crate::ids::fid_for_folder_row(kept).to_wire())));
    req.extend(set_props(3, &[flags, tag, period]));
    ol.exec(req).await;

    for _ in 0..2 {
        ex_directory::mrm::run_mailbox(store, acct, Utc::now()).await.unwrap();
    }
    let left = |f: i64| async move { store.items(acct, f).await.unwrap().iter().map(|i| i.id).collect::<Vec<_>>() };
    assert_eq!(left(inbox).await, [ids[0]], "only the message marked Never Delete stays in the Inbox");
    assert_eq!(left(kept).await, [inside]);
    for item in [ids[0], inside] {
        assert_eq!(store.item_retention(acct, item).await.unwrap().policy_tag, Some(keep));
    }
}

/// The personal archive tags as a client writes them over MAPI (PidTagArchiveTag 0x3018, PidTagArchivePeriod 0x301E,
/// PidTagRetentionFlags with the explicit archive bit on a folder) are what the assistant moves by.
#[tokio::test]
async fn archive_tags_written_over_mapi_move_messages() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let store = &e.state.store;
    let shell = ex_directory::shell::Env {
        hostname: e.state.config.hostname.clone(),
        domains: e.state.config.domains.clone(),
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    for args in [&["Enable-Mailbox", "alice", "-Archive"][..], &["Set-Mailbox", "alice", "-RetentionPolicy", "Default MRM Policy"]] {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        ex_directory::shell::run(store, &shell, &args, &mut Vec::new(), &mut Vec::new()).await.unwrap();
    }
    let ids = seed_inbox(&e, acct).await;
    let inbox = inbox_row(&e, acct).await;
    let never = store.create_folder(acct, inbox, "Stay", "IPF.Note").await.unwrap().id;
    let raw = mail("Carol <carol@example.test>", "alice@example.test", "in the folder", "x");
    let inside = store.append_message(acct, never, &raw, Flags::default(), &[], Some(delivery(2023, 1, 2))).await.unwrap().id;
    let guid = |g: &str| PropValue::Binary(uuid::Uuid::parse_str(g).unwrap().to_bytes_le().to_vec());
    let tag = |g: &str| (PropTag::new(0x3018, pt::BINARY), guid(g));
    let period = |d: i32| (PropTag::new(0x301E, pt::LONG), PropValue::I32(d));
    let explicit = (PropTag::new(0x301D, pt::LONG), PropValue::I32(0x10));

    let mut ol = Ol::start(&e, ALICE).await;
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(open_message_mode(0, 2, ol.inbox(), mid_for_item_row(ids[0]), 1));
    req.extend(set_props(2, &[tag("c6c9ad12-9e46-4b29-a053-e1ea189ab0cc"), period(0)]));
    req.extend(save_changes(2, 2));
    req.extend(open_folder(0, 3, StoreId::from_wire(crate::ids::fid_for_folder_row(never).to_wire())));
    req.extend(set_props(3, &[tag("c6c9ad12-9e46-4b29-a053-e1ea189ab0cc"), period(0), explicit]));
    ol.exec(req).await;

    ex_directory::mrm::run_mailbox(store, acct, Utc::now()).await.unwrap();
    let left = |f: i64| async move { store.items(acct, f).await.unwrap().iter().map(|i| i.id).collect::<Vec<_>>() };
    assert_eq!(left(inbox).await, [ids[0]], "only the message tagged never stays in the Inbox");
    assert_eq!(left(never).await, [inside]);
}
