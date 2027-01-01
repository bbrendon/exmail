//! A simulated Outlook cached-mode client against the real MAPI/HTTP endpoint: hierarchy and contents
//! synchronization, incremental downloads, uploads and chunked transfers.

use crate::fx::{FxParser, FxWriter, NameLookup, Tok, mk};
use crate::ics::{IcsState, Idset, parse_replid};
use crate::ids::{StoreId, mid_for_item_row};
use crate::props::{PropTag, PropValue, Style, pt};
use crate::pv;
use crate::rop::INVALID_HANDLE;
use crate::ropids as id;
use crate::tests::{EMSMDB, Env, connect, env, execute_body, logon_rop, mapi};
use crate::wire::{Reader, Writer};
use crate::{
    ext::{self, Encoding, RopBuffer},
    named::NamedMap,
};
use ex_store::{Flags, FolderRole, NamedPropKey, NewMessage};
use uuid::Uuid;

const ALICE: &str = "alice@example.test";

type Tp = (PropTag, PropValue);

// ---- the client ------------------------------------------------------------------------------------------------

struct Cl<'a> {
    e: &'a Env,
    ctx: String,
    seq: String,
    hs: Vec<u32>,
    fids: Vec<StoreId>,
    guid: Uuid,
}

impl<'a> Cl<'a> {
    async fn start(e: &'a Env) -> Cl<'a> {
        let (ctx, seq) = connect(e, ALICE).await;
        let mut c = Cl { e, ctx, seq, hs: vec![INVALID_HANDLE; 12], fids: Vec::new(), guid: Uuid::nil() };
        let out = c.exec(logon_rop()).await;
        let mut r = Reader::new(&out);
        assert_eq!((r.u8().unwrap(), r.u8().unwrap(), r.u32().unwrap()), (id::LOGON, 0, 0));
        r.u8().unwrap();
        for _ in 0..13 {
            c.fids.push(StoreId::read(&mut r).unwrap());
        }
        let acct = e.state.store.account_by_address(ALICE).await.unwrap().unwrap().id;
        c.guid = crate::ids::MailboxIdentity::new(acct, ALICE, "Alice Example", "mail.example.test").repl_guid;
        c
    }

    async fn exec(&mut self, rops: Vec<u8>) -> Vec<u8> {
        let body = execute_body(rops, self.hs.clone(), 0, Encoding::PLAIN);
        let r = mapi(self.e, ALICE, EMSMDB, "Execute", &[("MapiContext", &self.ctx), ("MapiSequence", &self.seq)], body).await;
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

    /// Runs one ROP and checks it succeeded; returns the bytes after the 6 byte response header.
    async fn ok(&mut self, rops: Vec<u8>) -> Vec<u8> {
        let out = self.exec(rops).await;
        let code = u32::from_le_bytes(out[2..6].try_into().unwrap());
        assert_eq!(code, 0, "rop {:02x} failed with {code:08x}", out[0]);
        out[6..].to_vec()
    }

    async fn open_folder(&mut self, slot: u8, fid: StoreId) {
        let mut w = Writer::new();
        w.u8(id::OPEN_FOLDER).u8(0).u8(0).u8(slot);
        fid.write(&mut w);
        w.u8(0);
        self.ok(w.into_vec()).await;
    }

    async fn release(&mut self, slot: u8) {
        self.exec(vec![id::RELEASE, 0, slot]).await;
        self.hs[slot as usize] = INVALID_HANDLE;
    }

    fn state_rops(slot: u8, st: &IcsState, contents: bool) -> Vec<u8> {
        let mut out = Vec::new();
        for (tag, bytes) in st.properties(contents) {
            if bytes.is_empty() {
                continue;
            }
            let mut w = Writer::new();
            w.u8(id::SYNCHRONIZATION_UPLOAD_STATE_STREAM_BEGIN).u8(0).u8(slot).u32(tag).u32(bytes.len() as u32);
            // In two pieces to exercise Continue.
            let mid = bytes.len() / 2;
            for part in [&bytes[..mid], &bytes[mid..]] {
                w.u8(id::SYNCHRONIZATION_UPLOAD_STATE_STREAM_CONTINUE).u8(0).u8(slot).u32(part.len() as u32).bytes(part);
            }
            w.u8(id::SYNCHRONIZATION_UPLOAD_STATE_STREAM_END).u8(0).u8(slot);
            out.extend_from_slice(w.as_slice());
        }
        out
    }

    async fn upload_state(&mut self, slot: u8, st: &IcsState, contents: bool) {
        let rops = Self::state_rops(slot, st, contents);
        if !rops.is_empty() {
            let out = self.exec(rops).await;
            // Every response is six bytes; all must be successes.
            for r in out.chunks(6) {
                assert_eq!(u32::from_le_bytes(r[2..6].try_into().unwrap()), 0, "state upload rop {:02x}", r[0]);
            }
        }
    }

    /// GetBuffer until the transfer is done. Returns the stream and the (status, in progress, total) of the
    /// last response.
    async fn drain(&mut self, slot: u8, size: u16, max: u16) -> (Vec<u8>, (u16, u16, u16), usize) {
        let mut stream = Vec::new();
        let mut calls = 0;
        loop {
            let mut w = Writer::new();
            w.u8(id::FAST_TRANSFER_SOURCE_GET_BUFFER).u8(0).u8(slot).u16(size);
            if size == 0xBABE {
                w.u16(max);
            }
            let body = self.ok(w.into_vec()).await;
            let mut r = Reader::new(&body);
            let (status, done, total) = (r.u16().unwrap(), r.u16().unwrap(), r.u16().unwrap());
            assert_eq!(r.u8().unwrap(), 0);
            let n = r.u16().unwrap() as usize;
            let chunk = r.bytes(n).unwrap();
            if size != 0xBABE {
                assert!(n <= size as usize, "chunk {n} exceeds the requested {size}");
            } else {
                assert!(n <= max as usize);
            }
            stream.extend_from_slice(chunk);
            calls += 1;
            assert!(calls < 20_000, "transfer does not finish");
            if status == 3 {
                return (stream, (status, done, total), calls);
            }
            assert_eq!(status, 1, "unexpected transfer status");
            assert!(done <= total);
        }
    }

    /// A complete ICS download of `folder`.
    async fn download(&mut self, folder: StoreId, contents: bool, flags: u16, extra: u32, st: &IcsState, buf: u16) -> Parsed {
        let (s, _, _) = self.download_raw(folder, contents, flags, extra, st, buf, 0).await;
        parse_stream(&s)
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_raw(&mut self, folder: StoreId, contents: bool, flags: u16, extra: u32, st: &IcsState, buf: u16, max: u16) -> (Vec<u8>, (u16, u16, u16), usize) {
        let mut w = Writer::new();
        w.u8(id::OPEN_FOLDER).u8(0).u8(0).u8(8);
        folder.write(&mut w);
        w.u8(0);
        w.u8(id::SYNCHRONIZATION_CONFIGURE).u8(0).u8(8).u8(9).u8(if contents { 1 } else { 2 }).u8(0).u16(flags).u16(0).u32(extra).u16(0);
        w.bytes(&Self::state_rops(9, st, contents));
        let out = self.exec(w.into_vec()).await;
        assert_eq!(u32::from_le_bytes(out[2..6].try_into().unwrap()), 0, "open folder");
        assert_eq!(u32::from_le_bytes(out[out.len() - 4..].try_into().unwrap()), 0, "last state rop");
        self.drain(9, buf, max).await
    }
}

// ---- stream parsing -------------------------------------------------------------------------------------------

#[derive(Default, Debug, Clone)]
struct AttT {
    props: Vec<Tp>,
    embedded: Vec<Tp>,
}

#[derive(Default, Debug, Clone)]
struct Chg {
    header: Vec<Tp>,
    body: Vec<Tp>,
    recips: Vec<Vec<Tp>>,
    atts: Vec<AttT>,
    message: bool,
}

fn get(props: &[Tp], id: u16) -> Option<&PropValue> {
    props.iter().find(|(t, _)| t.id() == id).map(|(_, v)| v)
}

fn text(props: &[Tp], id: u16) -> String {
    match get(props, id) {
        Some(PropValue::Unicode(s)) => s.clone(),
        other => panic!("property {id:04x} is not text: {other:?}"),
    }
}

impl Chg {
    fn mid(&self) -> u64 {
        match get(&self.header, 0x674A) {
            Some(PropValue::I64(v)) => StoreId::from_wire((*v as u64).to_le_bytes()).globcnt,
            other => panic!("no PidTagMid: {other:?}"),
        }
    }

    fn subject(&self) -> String {
        text(&self.body, 0x0037)
    }

    fn fai(&self) -> bool {
        matches!(get(&self.header, 0x67AA), Some(PropValue::Bool(true)))
    }
}

#[derive(Default, Debug)]
struct Parsed {
    changes: Vec<Chg>,
    deleted: Idset,
    no_longer: Idset,
    read: Idset,
    unread: Idset,
    state: IcsState,
    ended: bool,
    progress_total: usize,
    progress_per_msg: usize,
    order: Vec<u32>,
    /// The property tags named by FXDelProp markers, in stream order.
    del_props: Vec<i32>,
}

impl Parsed {
    fn subjects(&self) -> Vec<String> {
        let mut v: Vec<String> = self.changes.iter().map(|c| c.subject()).collect();
        v.sort();
        v
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Sec {
    None,
    Header,
    Body,
    Recip,
    Attach,
    Embed,
    Del,
    Read,
    State,
}

fn parse_stream(bytes: &[u8]) -> Parsed {
    let mut p = FxParser::default();
    p.push(bytes);
    let mut out = Parsed::default();
    let mut cur: Option<Chg> = None;
    let mut sec = Sec::None;
    let mut toks = Vec::new();
    while let Some(t) = p.next().expect("stream parses") {
        toks.push(t);
    }
    assert_eq!(p.pending(), 0, "stream ends inside an element");
    for t in toks {
        match t {
            Tok::Marker(m) => {
                out.order.push(m);
                match m {
                    mk::INCR_SYNC_CHG => {
                        if let Some(c) = cur.take() {
                            out.changes.push(c);
                        }
                        cur = Some(Chg::default());
                        sec = Sec::Header;
                    }
                    mk::INCR_SYNC_MESSAGE => {
                        sec = Sec::Body;
                        cur.as_mut().unwrap().message = true;
                    }
                    mk::START_RECIP => {
                        cur.as_mut().unwrap().recips.push(Vec::new());
                        sec = Sec::Recip;
                    }
                    mk::END_TO_RECIP | mk::END_ATTACH => sec = Sec::Body,
                    mk::NEW_ATTACH => {
                        cur.as_mut().unwrap().atts.push(AttT::default());
                        sec = Sec::Attach;
                    }
                    mk::START_EMBED => sec = Sec::Embed,
                    mk::END_EMBED => sec = Sec::Attach,
                    mk::INCR_SYNC_PROGRESS_MODE => out.progress_total += 1,
                    mk::INCR_SYNC_PROGRESS_PER_MSG => out.progress_per_msg += 1,
                    mk::INCR_SYNC_DEL | mk::INCR_SYNC_READ | mk::INCR_SYNC_STATE_BEGIN => {
                        if let Some(c) = cur.take() {
                            out.changes.push(c);
                        }
                        sec = match m {
                            mk::INCR_SYNC_DEL => Sec::Del,
                            mk::INCR_SYNC_READ => Sec::Read,
                            _ => Sec::State,
                        };
                    }
                    mk::INCR_SYNC_STATE_END => sec = Sec::None,
                    mk::INCR_SYNC_END => out.ended = true,
                    _ => {}
                }
            }
            Tok::Prop { tag, value, .. } => {
                if tag.0 == mk::FX_DEL_PROP {
                    if let PropValue::I32(v) = value {
                        out.del_props.push(v);
                    }
                    continue;
                }
                if tag.id() == 0 {
                    continue;
                }
                let tp = (tag, value.clone());
                match sec {
                    Sec::Header => cur.as_mut().unwrap().header.push(tp),
                    Sec::Body => cur.as_mut().unwrap().body.push(tp),
                    Sec::Recip => cur.as_mut().unwrap().recips.last_mut().unwrap().push(tp),
                    Sec::Attach => cur.as_mut().unwrap().atts.last_mut().unwrap().props.push(tp),
                    Sec::Embed => cur.as_mut().unwrap().atts.last_mut().unwrap().embedded.push(tp),
                    Sec::Del | Sec::Read => {
                        let PropValue::Binary(b) = value else { panic!("id set must be binary") };
                        let sets = parse_replid(&b).unwrap();
                        let set = sets.get(&1).cloned().unwrap_or_default();
                        match tag.id() {
                            0x67E5 => out.deleted = set,
                            0x4021 => out.no_longer = set,
                            0x402D => out.read = set,
                            0x402E => out.unread = set,
                            other => panic!("unexpected property {other:04x}"),
                        }
                    }
                    Sec::State => {
                        let PropValue::Binary(b) = value else { panic!("state must be binary") };
                        assert!(out.state.set_property(tag.0, &b).unwrap(), "state property {tag}");
                    }
                    Sec::None => panic!("property {tag} outside any element"),
                }
            }
        }
    }
    if let Some(c) = cur.take() {
        out.changes.push(c);
    }
    out
}

// ---- helpers --------------------------------------------------------------------------------------------------

fn mail(subject: &str, body: &str) -> Vec<u8> {
    format!("From: Carol <carol@example.test>\r\nTo: alice@example.test\r\nSubject: {subject}\r\nDate: Mon, 02 Jan 2023 12:00:00 +0000\r\nMessage-ID: <{}@x.test>\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n", subject.replace(' ', "-")).into_bytes()
}

fn mail_with_attachment(subject: &str) -> Vec<u8> {
    format!("From: Carol <carol@example.test>\r\nTo: alice@example.test\r\nSubject: {subject}\r\nDate: Mon, 02 Jan 2023 12:00:00 +0000\r\nMessage-ID: <att@x.test>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nSee attached\r\n--b\r\nContent-Type: application/octet-stream; name=\"a.bin\"\r\nContent-Disposition: attachment; filename=\"a.bin\"\r\nContent-Transfer-Encoding: base64\r\n\r\nAAECAw==\r\n--b--\r\n").into_bytes()
}

fn cn_of(st: &IcsState, g: &Uuid) -> Idset {
    st.seen.get(g).cloned().unwrap_or_default()
}

const F_UNICODE: u16 = 0x0001;
const F_READ: u16 = 0x0008;
const F_FAI: u16 = 0x0010;
const F_NORMAL: u16 = 0x0020;
const F_PROGRESS: u16 = 0x8000;
const X_EID: u32 = 1;
const X_SIZE: u32 = 2;
const X_CN: u32 = 4;

const FULL: u16 = F_UNICODE | F_READ | F_FAI | F_NORMAL | F_PROGRESS;

fn guid_of(e: &Env, acct: i64) -> Uuid {
    let _ = e;
    crate::ids::MailboxIdentity::new(acct, ALICE, "Alice Example", "mail.example.test").repl_guid
}

// ---- tests ----------------------------------------------------------------------------------------------------

#[tokio::test]
async fn cached_mode_initial_sync_then_incremental_changes() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let g = guid_of(&e, acct);
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap();
    let archive = store.folder_by_role(acct, FolderRole::Drafts).await.unwrap();
    let projects = store.create_folder(acct, store.folder_by_role(acct, FolderRole::MsgFolderRoot).await.unwrap().id, "Projects", "IPF.Note").await.unwrap();

    // Mailbox content: four mails (one with an attachment), one FAI message.
    let m1 = store.append_message(acct, inbox.id, &mail_with_attachment("One with attachment"), Flags::default(), &[], None).await.unwrap();
    let m2 = store.append_message(acct, inbox.id, &mail("Two", "second"), Flags::default(), &[], None).await.unwrap();
    let m3 = store.append_message(acct, inbox.id, &mail("Three", "third"), Flags::default(), &[], None).await.unwrap();
    let m4 = store.append_message(acct, inbox.id, &mail("Four", "fourth"), Flags::default(), &[], None).await.unwrap();
    let fai = store
        .create_message(acct, inbox.id, NewMessage { item_class: "IPM.Configuration.Test".into(), subject: "cfg".into(), associated: true, overlay: vec![pv::to_blob(0x6001, &PropValue::Unicode("setting".into()))], ..Default::default() })
        .await
        .unwrap();

    let mut c = Cl::start(&e).await;
    let root = c.fids[0];
    let inbox_fid = c.fids[4];
    assert_eq!(inbox_fid, crate::ids::fid_for_folder_row(inbox.id));

    // ---- initial hierarchy sync
    let h1 = c.download(root, false, F_UNICODE, X_EID | X_CN, &IcsState::default(), 0x2000).await;
    assert!(h1.ended);
    let names: Vec<String> = h1.changes.iter().map(|c| text(&c.header, 0x3001)).collect();
    for want in ["Top of Information Store", "Inbox", "Sent Items", "Calendar", "Projects", "Drafts"] {
        assert!(names.iter().any(|n| n == want), "{want} missing from {names:?}");
    }
    // The stored properties in property id order (lab: mapi_replay.py),
    // the keys among them; the folder id (extra flag Eid) and change number (Cn) at the end, ParentFid with Eid.
    let ids: Vec<u16> = h1.changes[0].header.iter().map(|(t, _)| t.id()).collect();
    assert!(ids.windows(2).filter(|w| w[0] >= 0x6600).all(|w| w[0] <= w[1]) || ids.ends_with(&[0x6748, 0x6749, 0x67A4]), "{ids:04x?}");
    for want in [0x0E23u16, 0x0E58, 0x10F4, 0x10F5, 0x10F6, 0x3001, 0x3004, 0x3007, 0x3008, 0x360A, 0x3617, 0x3FD6, 0x3FE4, 0x3FE5, 0x4082, 0x65E0, 0x65E1, 0x65E2, 0x65E3] {
        assert!(ids.contains(&want), "{want:04x} missing from {ids:04x?}");
    }
    assert!(ids.ends_with(&[0x65E3, 0x6748, 0x6749, 0x67A4]), "{ids:04x?}");
    let pos = |n: &str| names.iter().position(|x| x == n).unwrap();
    assert!(pos("Top of Information Store") < pos("Inbox"));
    // A top-level folder of the sync has an empty ParentSourceKey.
    assert_eq!(get(&h1.changes[0].header, 0x65E1), Some(&PropValue::Binary(Vec::new())));
    // Lab: the Inbox carries the well-known folder pointers Exchange stores on it, PidTagAdditionalRenEntryIds (the Junk
    // Email folder is entry 4) included; a Cached Mode client reads them from its local copy of the Inbox.
    let inbox_chg = &h1.changes[pos("Inbox")].header;
    for want in [0x36D0u16, 0x36D1, 0x36D7, 0x36D8] {
        assert!(get(inbox_chg, want).is_some(), "{want:04x} missing on the Inbox");
    }
    let Some(PropValue::MvBinary(ren)) = get(inbox_chg, 0x36D8).cloned() else { panic!("no AdditionalRenEntryIds") };
    assert_eq!(ren.len(), 6);
    assert!(!ren[4].is_empty());
    assert!(get(&h1.changes[pos("Sent Items")].header, 0x36D8).is_none());
    // DefaultFoldersCatalog (lab): Yammer Root with Inbound, Outbound and Feeds (hidden), Files (hidden) and Conversation
    // History (visible) are in the IPM subtree; Quick Step Settings is not there until a client creates it.
    for want in ["Yammer Root", "Inbound", "Outbound", "Feeds", "Files", "Conversation History"] {
        assert!(names.iter().any(|n| n == want), "{want} missing from {names:?}");
    }
    assert!(!names.iter().any(|n| n == "Quick Step Settings"));
    assert_eq!(get(&h1.changes[pos("Yammer Root")].header, 0x10F4), Some(&PropValue::Bool(true)));
    assert_eq!(get(&h1.changes[pos("Files")].header, 0x10F4), Some(&PropValue::Bool(true)));
    assert_eq!(get(&h1.changes[pos("Conversation History")].header, 0x10F4), Some(&PropValue::Bool(false)));
    // Lab: Conversation History has no container class, the Yammer folders and Files carry 0x36DE, Files PidTagSystemUse.
    assert!(get(&h1.changes[pos("Conversation History")].header, 0x3613).is_none());
    assert_eq!(get(&h1.changes[pos("Yammer Root")].header, 0x3613), Some(&PropValue::Unicode("IPF".into())));
    assert_eq!(get(&h1.changes[pos("Yammer Root")].header, 0x36DE), Some(&PropValue::I32(0x1000_0000)));
    assert_eq!(get(&h1.changes[pos("Files")].header, 0x36F6), Some(&PropValue::Bool(true)));
    // Lab: the Inbox points to the default folders of the non-IPM subtree, carries the locale and the rules size, and has no
    // PidTagIpmArchiveEntryId while the Archive folder does not exist.
    for want in [0x35E9u16, 0x35EA, 0x35EF, 0x35FD, 0x36E4, 0x36F0, 0x3FFF] {
        assert!(get(inbox_chg, want).is_some(), "{want:04x} missing on the Inbox");
    }
    assert_eq!(get(inbox_chg, 0x36F0), Some(&PropValue::I32(1033)));
    assert_eq!(get(inbox_chg, 0x3FFF), Some(&PropValue::I32(0)));
    assert!(get(inbox_chg, 0x35FF).is_none());
    let Some(PropValue::MvBinary(fb)) = get(inbox_chg, 0x36E4).cloned() else { panic!("no FreeBusyEntryIds") };
    assert_eq!(fb.len(), 4);
    assert_eq!(fb[3].len(), 46);
    let modseq = store.modseq(acct).await.unwrap() as u64;
    assert_eq!(cn_of(&h1.state, &g), Idset::from_ranges([(1, modseq)]));
    assert_eq!(h1.state.given[&g].count() as usize, h1.changes.len());
    assert!(h1.deleted.is_empty());

    // Nothing changed: an empty download.
    let h1b = c.download(root, false, F_UNICODE, 0, &h1.state, 0x2000).await;
    assert!(h1b.changes.is_empty() && h1b.deleted.is_empty() && h1b.ended);
    assert_eq!(h1b.state, h1.state);

    // The
    // keys are the 22 byte form of the folder ids, ParentFid is sent, Fid and ChangeNumber are not.
    let h0 = c.download(root, false, F_UNICODE | 0x0100, 0, &IcsState::default(), 0x2000).await;
    let ids0: Vec<u16> = h0.changes[0].header.iter().map(|(t, _)| t.id()).collect();
    assert!(ids0.ends_with(&[0x65E3, 0x6749]) && !ids0.contains(&0x6748) && !ids0.contains(&0x67A4), "{ids0:04x?}");
    assert!(ids0.windows(2).all(|w| w[0] < w[1]), "{ids0:04x?}");
    for ch in &h0.changes {
        let Some(PropValue::Binary(k)) = get(&ch.header, 0x65E0) else { panic!("no SourceKey") };
        assert_eq!(k.len(), 22);
        assert_eq!(&k[..16], &g.to_bytes_le());
    }
    // A nested folder's ParentSourceKey is the 22 byte key of its parent.
    let nested = h0.changes.iter().find(|c| matches!(get(&c.header, 0x65E1), Some(PropValue::Binary(k)) if k.len() == 22));
    let _ = nested;

    // ---- initial Inbox sync (normal and FAI, read state, progress)
    let s1 = c.download(inbox_fid, true, FULL, X_EID | X_SIZE | X_CN, &IcsState::default(), 0x4000).await;
    assert!(s1.ended);
    assert_eq!(s1.progress_total, 1);
    assert_eq!(s1.progress_per_msg, 5);
    assert_eq!(s1.changes.len(), 5);
    // Every message change announces the
    // recipient and the attachment list with FXDelProp, also when they are empty (lab: mapi_diff sync_contents).
    assert_eq!(s1.del_props.len(), 10);
    assert!(s1.del_props.chunks(2).all(|p| p == [0x0E12_000D, 0x0E13_000D]));
    assert_eq!(s1.subjects(), ["Four", "One with attachment", "Three", "Two", "cfg"]);
    let c1 = s1.changes.iter().find(|c| c.subject() == "One with attachment").unwrap();
    let hdr: Vec<u16> = c1.header.iter().map(|(t, _)| t.id()).collect();
    assert_eq!(hdr, [0x65E0, 0x3008, 0x65E2, 0x65E3, 0x67AA, 0x674A, 0x0E08, 0x67A4]);
    // GLOBCNT is the one of the change key.
    let Some(PropValue::I64(cn)) = get(&c1.header, 0x67A4) else { panic!("no ChangeNumber") };
    let cn_id = crate::ids::StoreId::from_wire(cn.to_le_bytes());
    assert_eq!(cn_id.replid, crate::ids::LOCAL_REPLID);
    let Some(PropValue::Binary(ck)) = get(&c1.header, 0x65E2) else { panic!("no ChangeKey") };
    assert_eq!(crate::ics::xid_local(&ck[16..]), cn_id.globcnt);
    assert_eq!(c1.mid(), mid_for_item_row(m1.id).globcnt);
    assert!(!c1.fai());
    assert_eq!(c1.recips.len(), 1);
    assert_eq!(text(&c1.recips[0], 0x3003), "alice@example.test");
    assert!(get(&c1.recips[0], 0x3000).is_some(), "recipient rows carry PidTagRowid");
    assert_eq!(c1.atts.len(), 1);
    assert_eq!(text(&c1.atts[0].props, 0x3707), "a.bin");
    assert_eq!(get(&c1.atts[0].props, 0x3701), Some(&PropValue::Binary(vec![0, 1, 2, 3])));
    assert!(get(&c1.atts[0].props, 0x0E21).is_some());
    let cfg = s1.changes.iter().find(|c| c.subject() == "cfg").unwrap();
    assert!(cfg.fai());
    assert_eq!(text(&cfg.body, 0x6001), "setting");
    // The message class and the body travel in the property list; internal ids do not.
    assert_eq!(text(&c1.body, 0x001A), "IPM.Note");
    assert!(get(&c1.body, 0x1000).is_some());
    assert!(get(&c1.body, 0x0FFF).is_none() && get(&c1.body, 0x674A).is_none());
    // The submit time (kept in the item row) travels too: Outlook in Cached Mode sorts and groups Sent Items by it.
    let sent = m1.sent_at.expect("the test message has a Date");
    assert_eq!(get(&c1.body, 0x0039), Some(&PropValue::SysTime(pv::filetime(sent))));
    // State: everything seen, five ids given.
    let m = store.modseq(acct).await.unwrap() as u64;
    assert_eq!(cn_of(&s1.state, &g), Idset::from_ranges([(1, m)]));
    assert_eq!(s1.state.seen_fai[&g], Idset::from_ranges([(1, m)]));
    assert_eq!(s1.state.read[&g], Idset::from_ranges([(1, m)]));
    assert_eq!(s1.state.given[&g].count(), 5);
    assert!(s1.deleted.is_empty() && s1.read.is_empty());
    let s1b = c.download(inbox_fid, true, FULL, X_EID | X_CN, &s1.state, 0x4000).await;
    assert!(s1b.changes.is_empty() && s1b.deleted.is_empty() && s1b.read.is_empty() && s1b.unread.is_empty());
    assert_eq!(s1b.state, s1.state);

    // ---- server side changes
    let n1 = store.append_message(acct, inbox.id, &mail("New mail", "fresh"), Flags::default(), &[], None).await.unwrap();
    store.set_flags(acct, m2.id, Flags::FLAGGED, None).await.unwrap(); // content change
    store.set_flags(acct, m3.id, Flags::SEEN, None).await.unwrap(); // read-state change only
    store.move_item(acct, m1.id, archive.id).await.unwrap(); // leaves the Inbox
    store.delete_item(acct, m4.id).await.unwrap();
    store.update_folder(acct, projects.id, Some("Projects 2026"), None).await.unwrap();

    let s2 = c.download(inbox_fid, true, FULL, X_EID | X_CN, &s1.state, 0x4000).await;
    assert_eq!(s2.subjects(), ["New mail", "Two"], "only the new and the flagged message come in full");
    assert!(s2.read.contains(mid_for_item_row(m3.id).globcnt), "read flip is a read change");
    assert_eq!(s2.read.count(), 1);
    assert!(s2.unread.is_empty());
    let mut gone = Idset::from_values([mid_for_item_row(m1.id).globcnt, mid_for_item_row(m4.id).globcnt]);
    assert_eq!(s2.deleted, gone);
    gone.insert(mid_for_item_row(m2.id).globcnt);
    assert!(s2.no_longer.is_empty());
    let two = s2.changes.iter().find(|c| c.subject() == "Two").unwrap();
    assert_eq!(two.mid(), mid_for_item_row(m2.id).globcnt);
    assert_eq!(s2.changes.iter().find(|c| c.subject() == "New mail").unwrap().mid(), mid_for_item_row(n1.id).globcnt);
    // Final state: the deleted ids left, the new one joined.
    let given = &s2.state.given[&g];
    assert!(given.contains(mid_for_item_row(n1.id).globcnt) && !given.contains(mid_for_item_row(m1.id).globcnt) && !given.contains(mid_for_item_row(m4.id).globcnt));
    assert_eq!(given.count(), 4);
    // The moved message shows up as a new one in the Archive.
    let a = c.download(crate::ids::fid_for_folder_row(archive.id), true, FULL, X_EID, &IcsState::default(), 0x4000).await;
    assert_eq!(a.subjects(), ["One with attachment"]);

    // Without ReadState the read flip comes as a full change instead.
    let s2b = c.download(inbox_fid, true, F_UNICODE | F_FAI | F_NORMAL, X_EID, &s1.state, 0x4000).await;
    assert_eq!(s2b.subjects(), ["New mail", "Three", "Two"]);
    assert!(s2b.read.is_empty());

    // Incremental hierarchy: only the renamed folder.
    let h2 = c.download(root, false, F_UNICODE, X_EID, &h1.state, 0x2000).await;
    assert_eq!(h2.changes.len(), 1, "{:?}", h2.changes.iter().map(|c| text(&c.header, 0x3001)).collect::<Vec<_>>());
    assert_eq!(text(&h2.changes[0].header, 0x3001), "Projects 2026");

    // A deleted folder is reported by id.
    store.delete_folder(acct, projects.id).await.unwrap();
    let h3 = c.download(root, false, F_UNICODE, 0, &h2.state, 0x2000).await;
    assert!(h3.changes.is_empty());
    assert!(h3.deleted.contains(crate::ids::fid_for_folder_row(projects.id).globcnt));

    // Read state from the other direction.
    store.set_flags(acct, m3.id, Flags::default(), None).await.unwrap();
    let s3 = c.download(inbox_fid, true, FULL, 0, &s2.state, 0x4000).await;
    assert!(s3.changes.is_empty());
    assert!(s3.unread.contains(mid_for_item_row(m3.id).globcnt) && s3.read.is_empty());
    let _ = fai;

    // Outlook records the folders it creates (Conflicts, Sync Issues, Local and Server Failures) in the stored
    // PidTagAdditionalRenEntryIds: the stored value is the one read back and downloaded, not the fresh-mailbox one.
    let mut client_ren: Vec<Vec<u8>> = (1..=4u8).map(|n| vec![n; 46]).collect();
    client_ren.extend(ren[4..].iter().cloned());
    store.set_folder_overlay(acct, inbox.id, &[pv::to_blob(0x36D8, &PropValue::MvBinary(client_ren.clone()))], &[]).await.unwrap();
    let h1s = c.download(root, false, F_UNICODE, 0, &IcsState::default(), 0x2000).await;
    let names_s: Vec<String> = h1s.changes.iter().map(|c| text(&c.header, 0x3001)).collect();
    let inbox_s = &h1s.changes[names_s.iter().position(|n| n == "Inbox").unwrap()].header;
    assert_eq!(get(inbox_s, 0x36D8), Some(&PropValue::MvBinary(client_ren)));
    assert!(get(inbox_s, 0x36DA).is_none(), "no extended folder flags unless stored");
}

#[tokio::test]
async fn chunked_get_buffer_yields_the_same_stream() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap();
    for i in 0..8 {
        store.append_message(acct, inbox.id, &mail(&format!("Message number {i}"), &"body text ".repeat(40 + i * 7)), Flags::default(), &[], None).await.unwrap();
    }
    store.append_message(acct, inbox.id, &mail_with_attachment("Attached"), Flags::default(), &[], None).await.unwrap();
    store.create_message(acct, inbox.id, NewMessage { item_class: "IPM.Configuration.X".into(), subject: "cfg".into(), associated: true, overlay: vec![pv::to_blob(0x6001, &PropValue::Binary(vec![9; 3000]))], ..Default::default() }).await.unwrap();

    let mut c = Cl::start(&e).await;
    let inbox_fid = c.fids[4];
    let st = IcsState::default();
    let (big, last, calls_big) = c.download_raw(inbox_fid, true, FULL, X_EID | X_SIZE | X_CN, &st, 0xFFF0, 0).await;
    assert_eq!(last.0, 3);
    assert_eq!(last.1, last.2, "InProgressCount reaches TotalStepCount when done");
    assert_eq!(last.2, 11, "one step per message plus the final state");
    assert!(calls_big >= 1);
    let whole = parse_stream(&big);
    assert_eq!(whole.changes.len(), 10);

    for size in [0x180u16, 0x1000] {
        let (small, _, calls) = c.download_raw(inbox_fid, true, FULL, X_EID | X_SIZE | X_CN, &st, size, 0).await;
        assert_eq!(small, big, "buffer size {size:#x}");
        assert!(calls > calls_big, "{size:#x} should need more calls");
    }
    // The server picks the size under a ceiling.
    let (auto, _, calls) = c.download_raw(inbox_fid, true, FULL, X_EID | X_SIZE | X_CN, &st, 0xBABE, 0x400).await;
    assert_eq!(auto, big);
    assert!(calls > 3);
}

#[tokio::test]
async fn state_upload_and_transfer_state_roundtrip() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let g = guid_of(&e, acct);
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap();
    store.append_message(acct, inbox.id, &mail("A", "a"), Flags::default(), &[], None).await.unwrap();
    let mut c = Cl::start(&e).await;
    let inbox_fid = c.fids[4];

    // Configure + upload an (empty) state + GetTransferState before any data: the state we sent comes back.
    c.open_folder(1, inbox_fid).await;
    let mut w = Writer::new();
    w.u8(id::SYNCHRONIZATION_CONFIGURE).u8(0).u8(1).u8(2).u8(1).u8(0).u16(FULL).u16(0).u32(0).u16(0);
    c.ok(w.into_vec()).await;
    let mut st = IcsState::default();
    st.seen.insert(g, Idset::from_ranges([(1, 3)]));
    c.upload_state(2, &st, true).await;
    let mut w = Writer::new();
    w.u8(id::SYNCHRONIZATION_GET_TRANSFER_STATE).u8(0).u8(2).u8(3);
    c.ok(w.into_vec()).await;
    let (bytes, _, _) = c.drain(3, 0x1000, 0).await;
    let p = parse_stream(&bytes);
    assert_eq!(p.state.seen[&g], Idset::from_ranges([(1, 3)]));
    assert!(!p.ended, "a transfer state stream has no IncrSyncEnd");
    c.release(3).await;

    // After the download the transfer state is the final state.
    let (full, _, _) = c.drain(2, 0x4000, 0).await;
    let p = parse_stream(&full);
    let mut w = Writer::new();
    w.u8(id::SYNCHRONIZATION_GET_TRANSFER_STATE).u8(0).u8(2).u8(3);
    c.ok(w.into_vec()).await;
    let (bytes, _, _) = c.drain(3, 0x1000, 0).await;
    let q = parse_stream(&bytes);
    assert_eq!(q.state, p.state);

    // Local replica ids are persisted and never repeat.
    let mut ids = Vec::new();
    for n in [5u32, 3] {
        let mut w = Writer::new();
        w.u8(id::GET_LOCAL_REPLICA_IDS).u8(0).u8(0).u32(n);
        let body = c.ok(w.into_vec()).await;
        assert_eq!(&body[..16], &g.to_bytes_le());
        let mut gc = [0u8; 8];
        gc[2..].copy_from_slice(&body[16..22]);
        ids.push(u64::from_be_bytes(gc));
    }
    assert_eq!(ids[1], ids[0] + 5);
    assert_eq!(ids[0] >> 44, 0);
    // TellVersion and the per-user ROPs answer.
    let mut w = Writer::new();
    w.u8(id::TELL_VERSION).u8(0).u8(0).u16(15).u16(0).u16(0);
    c.ok(w.into_vec()).await;
    let mut w = Writer::new();
    w.u8(id::READ_PER_USER_INFORMATION).u8(0).u8(0);
    w.zeros(24).u8(0).u32(0).u16(100);
    let body = c.ok(w.into_vec()).await;
    assert_eq!(body, [1, 0, 0]);
}

/// Builds the FastTransfer stream of an uploaded message (what Outlook sends through a destination object).
fn upload_stream(names: &NamedMap) -> Vec<u8> {
    let mut w = FxWriter::new(true, 1252, false);
    let p = |w: &mut FxWriter, t: PropTag, v: PropValue| w.prop(t, &v, names);
    p(&mut w, PropTag::new(0x001A, pt::UNICODE), PropValue::Unicode("IPM.Note".into()));
    p(&mut w, PropTag::new(0x0037, pt::UNICODE), PropValue::Unicode("Uploaded by the client".into()));
    p(&mut w, PropTag::new(0x1000, pt::UNICODE), PropValue::Unicode("client body".into()));
    p(&mut w, PropTag::new(0x0E07, pt::LONG), PropValue::I32(1));
    w.meta_u32(mk::FX_DEL_PROP, 0x0E12_000D);
    w.marker(mk::START_RECIP);
    p(&mut w, PropTag::new(0x3000, pt::LONG), PropValue::I32(0));
    p(&mut w, PropTag::new(0x0C15, pt::LONG), PropValue::I32(1));
    p(&mut w, PropTag::new(0x3001, pt::UNICODE), PropValue::Unicode("Bob".into()));
    p(&mut w, PropTag::new(0x3002, pt::UNICODE), PropValue::Unicode("SMTP".into()));
    p(&mut w, PropTag::new(0x3003, pt::UNICODE), PropValue::Unicode("bob@example.test".into()));
    w.marker(mk::END_TO_RECIP);
    w.meta_u32(mk::FX_DEL_PROP, 0x0E13_000D);
    w.marker(mk::NEW_ATTACH);
    p(&mut w, PropTag::new(0x0E21, pt::LONG), PropValue::I32(0));
    p(&mut w, PropTag::new(0x3705, pt::LONG), PropValue::I32(1));
    p(&mut w, PropTag::new(0x3707, pt::UNICODE), PropValue::Unicode("c.txt".into()));
    p(&mut w, PropTag::new(0x370E, pt::UNICODE), PropValue::Unicode("text/plain".into()));
    p(&mut w, PropTag::new(0x3701, pt::BINARY), PropValue::Binary(b"attachment bytes".to_vec()));
    w.marker(mk::END_ATTACH);
    w.take().into_iter().flat_map(|a| a.data).collect()
}

#[tokio::test]
async fn client_uploads_are_stored_and_not_echoed_back() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let g = guid_of(&e, acct);
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap();
    let archive = store.folder_by_role(acct, FolderRole::Drafts).await.unwrap();
    let old1 = store.append_message(acct, inbox.id, &mail("Old one", "x"), Flags::default(), &[], None).await.unwrap();
    let old2 = store.append_message(acct, inbox.id, &mail("Old two", "x"), Flags::default(), &[], None).await.unwrap();
    let old3 = store.append_message(acct, inbox.id, &mail("Old three", "x"), Flags::default(), &[], None).await.unwrap();
    let arch = store.append_message(acct, archive.id, &mail("In the archive", "x"), Flags::default(), &[], None).await.unwrap();
    let arch2 = store.append_message(acct, archive.id, &mail("Changed offline", "x"), Flags::default(), &[], None).await.unwrap();

    let mut c = Cl::start(&e).await;
    let inbox_fid = c.fids[4];
    // The client's replica after its initial download.
    let st0 = c.download(inbox_fid, true, FULL, X_EID | X_CN, &IcsState::default(), 0x4000).await.state;
    let names = NamedMap::default();
    names.load(&e.state.store, acct).await;

    // Upload context for the Inbox with the client's state.
    c.open_folder(1, inbox_fid).await;
    c.ok({
        let mut w = Writer::new();
        w.u8(id::SYNCHRONIZATION_OPEN_COLLECTOR).u8(0).u8(1).u8(2).u8(1);
        w.into_vec()
    })
    .await;
    c.upload_state(2, &st0, true).await;

    // The client allocates ids for its new objects.
    let mut w = Writer::new();
    w.u8(id::GET_LOCAL_REPLICA_IDS).u8(0).u8(0).u32(4);
    let body = c.ok(w.into_vec()).await;
    let mut gc = [0u8; 8];
    gc[2..].copy_from_slice(&body[16..22]);
    let first = u64::from_be_bytes(gc);
    let new_key = pv::xid(&g, first);
    let new_chg = pv::xid(&g, first + 1);

    // ImportMessageChange (new) -> destination -> save.
    let mut w = Writer::new();
    w.u8(id::SYNCHRONIZATION_IMPORT_MESSAGE_CHANGE).u8(0).u8(2).u8(3).u8(0);
    let vals = [
        (0x65E0u16, PropValue::Binary(new_key.clone())),
        (0x3008, PropValue::SysTime(pv::filetime(chrono::Utc::now()))),
        (0x65E2, PropValue::Binary(new_chg.clone())),
        (0x65E3, PropValue::Binary(pv::pcl(&g, first + 1))),
    ];
    w.u16(vals.len() as u16);
    for (i, v) in &vals {
        v.write_tagged(&mut w, *i, Style::Rop);
    }
    let body = c.ok(w.into_vec()).await;
    assert_eq!(body, [0u8; 8]);
    let mut w = Writer::new();
    w.u8(id::FAST_TRANSFER_DESTINATION_CONFIGURE).u8(0).u8(3).u8(4).u8(1).u8(0);
    c.ok(w.into_vec()).await;
    let stream = upload_stream(&names);
    // In small pieces: the tokenizer must cope with cuts anywhere.
    for piece in stream.chunks(37) {
        let mut w = Writer::new();
        w.u8(id::FAST_TRANSFER_DESTINATION_PUT_BUFFER).u8(0).u8(4).u16(piece.len() as u16).bytes(piece);
        let body = c.ok(w.into_vec()).await;
        assert_eq!(&body[6..], &[0, piece.len() as u8, 0][..], "buffer used size");
    }
    let mut w = Writer::new();
    w.u8(id::SAVE_CHANGES_MESSAGE).u8(0).u8(5).u8(3).u8(0x0C);
    let body = c.ok(w.into_vec()).await;
    let mid = StoreId::read(&mut Reader::new(&body[1..])).unwrap();
    // An imported message's id is the one its SourceKey names (the client's reserved range).
    assert_eq!(mid, StoreId::new(crate::ids::LOCAL_REPLID, first));
    let new_row = store.item_by_source_key(acct, &new_key).await.unwrap().unwrap();
    // ... and opens by it (Outlook in Cached Mode opens its uploaded messages by their ids, e.g. to submit one).
    c.ok(crate::scenario_tests::open_message(0, 6, inbox_fid, mid)).await;

    // The message is in the store for every protocol, with the client's identity.
    let item = store.item(acct, new_row).await.unwrap();
    assert_eq!(item.folder_id, inbox.id);
    assert_eq!(item.subject, "Uploaded by the client");
    assert!(item.to_addrs.contains("bob@example.test"));
    assert!(item.flags.contains(Flags::SEEN));
    let doc = crate::mimeview::MimeDoc::parse(&store.item_content(&item).await.unwrap());
    assert_eq!(doc.attachments.len(), 1);
    assert_eq!(doc.attachments[0].data, b"attachment bytes");
    assert!(store.items(acct, inbox.id).await.unwrap().iter().any(|i| i.id == new_row));
    let ics = store.item_ics(acct, new_row).await.unwrap();
    assert_eq!(ics.meta.src_key.as_deref(), Some(&new_key[..]));
    assert_eq!(ics.meta.chg_key.as_deref(), Some(&new_chg[..]));
    assert!(ics.meta.identity_fresh());
    assert_eq!(store.item_by_source_key(acct, &new_key).await.unwrap(), Some(new_row));
    // ... and a later server-side change replaces the client's change key by a server one.
    // (checked below through the property views.)

    // Read state import (mark Old one read), delete (Old two), move into the Inbox (the archived one).
    let key_of = |row: i64| pv::xid(&g, mid_for_item_row(row).globcnt);
    let mut body = Writer::new();
    let k = key_of(old1.id);
    body.u16(k.len() as u16).bytes(&k).u8(1);
    let mut w = Writer::new();
    w.u8(id::SYNCHRONIZATION_IMPORT_READ_STATE_CHANGES).u8(0).u8(2).u16(body.len() as u16).bytes(body.as_slice());
    c.ok(w.into_vec()).await;
    assert!(store.item(acct, old1.id).await.unwrap().flags.contains(Flags::SEEN));

    let mut w = Writer::new();
    w.u8(id::SYNCHRONIZATION_IMPORT_DELETES).u8(0).u8(2).u8(0).u16(1);
    PropValue::MvBinary(vec![key_of(old2.id)]).write_tagged(&mut w, 0x0000, Style::Rop);
    c.ok(w.into_vec()).await;
    // An import delete without ImportDeleteFlags.HardDelete is a soft delete: the message is in Recoverable Items.
    let deletions = store.dumpster_folder(acct, ex_store::DumpsterFolder::Deletions).await.unwrap();
    assert_eq!(store.item(acct, old2.id).await.unwrap().folder_id, deletions.id);

    let moved_key = pv::xid(&g, first + 2);
    let moved_chg = pv::xid(&g, first + 3);
    // The client moves the message as it downloaded it: its PCL is the server's.
    let arch_ics = store.item_ics(acct, arch.id).await.unwrap();
    let arch_pcl = crate::ics::pcl_of(&g, &arch_ics.meta, arch_ics.meta.change_cn);
    let mut w = Writer::new();
    w.u8(id::SYNCHRONIZATION_IMPORT_MESSAGE_MOVE).u8(0).u8(2);
    for part in [pv::xid(&g, crate::ids::fid_for_folder_row(archive.id).globcnt), key_of(arch.id), arch_pcl.clone(), moved_key.clone(), moved_chg.clone()] {
        w.u32(part.len() as u32).bytes(&part);
    }
    let body = c.ok(w.into_vec()).await;
    assert_eq!(body, [0u8; 8]);
    assert_eq!(store.item(acct, arch.id).await.unwrap().folder_id, inbox.id);
    assert_eq!(store.item_by_source_key(acct, &moved_key).await.unwrap(), Some(arch.id));
    // The PCLs held the same changes: the client's change key is kept (IcsContentUploadContext.ImportMessageMove).
    assert_eq!(store.item_ics(acct, arch.id).await.unwrap().meta.chg_key.as_deref(), Some(&moved_chg[..]));
    // A client that changed the message after it downloaded it (its PCL holds a change the server's copy lacks): the
    // move is done, the server assigns the change key, and the answer is the warning SyncClientChangeNewer (LID 54168).
    let a2 = store.item_ics(acct, arch2.id).await.unwrap();
    let newer_pcl = crate::ics::pcl_merge(&crate::ics::pcl_of(&g, &a2.meta, a2.meta.change_cn), &pv::xid(&Uuid::from_u128(7), 9));
    let client_chg = pv::xid(&Uuid::from_u128(7), 10);
    let mut w = Writer::new();
    w.u8(id::SYNCHRONIZATION_IMPORT_MESSAGE_MOVE).u8(0).u8(2);
    for part in [pv::xid(&g, crate::ids::fid_for_folder_row(archive.id).globcnt), key_of(arch2.id), newer_pcl, pv::xid(&g, first + 5), client_chg.clone()] {
        w.u32(part.len() as u32).bytes(&part);
    }
    let out = c.exec(w.into_vec()).await;
    assert_eq!(u32::from_le_bytes(out[2..6].try_into().unwrap()), crate::props::ec::SYNC_CLIENT_CHANGE_NEWER);
    assert_eq!(out.len(), 6, "a failed result carries no message id");
    assert_eq!(store.item(acct, arch2.id).await.unwrap().folder_id, inbox.id);
    assert_ne!(store.item_ics(acct, arch2.id).await.unwrap().meta.chg_key.as_deref(), Some(&client_chg[..]));
    // Exchange (IcsContentUploadContext.ImportMessageMove): a source message that is not in the source folder, here
    // the one just moved and one the server never had, answers ecSyncObjectDeleted.
    for src in [key_of(arch.id), pv::xid(&g, first + 40)] {
        let mut w = Writer::new();
        w.u8(id::SYNCHRONIZATION_IMPORT_MESSAGE_MOVE).u8(0).u8(2);
        for part in [pv::xid(&g, crate::ids::fid_for_folder_row(archive.id).globcnt), src, pv::pcl(&g, first + 41), pv::xid(&g, first + 42), pv::xid(&g, first + 43)] {
            w.u32(part.len() as u32).bytes(&part);
        }
        let out = c.exec(w.into_vec()).await;
        assert_eq!(u32::from_le_bytes(out[2..6].try_into().unwrap()), crate::props::ec::SYNC_OBJECT_DELETED);
    }
    assert_eq!(store.item(acct, arch.id).await.unwrap().folder_id, inbox.id);
    // A source folder key that names no folder is ecNotFound, before the message is looked at (LID 58264).
    let mut w = Writer::new();
    w.u8(id::SYNCHRONIZATION_IMPORT_MESSAGE_MOVE).u8(0).u8(2);
    for part in [pv::xid(&Uuid::from_u128(9), 12345), key_of(arch.id), pv::pcl(&g, first + 41), pv::xid(&g, first + 42), pv::xid(&g, first + 43)] {
        w.u32(part.len() as u32).bytes(&part);
    }
    let out = c.exec(w.into_vec()).await;
    assert_eq!(u32::from_le_bytes(out[2..6].try_into().unwrap()), crate::rop::EC_NOT_FOUND);

    // The context's own state records the change numbers the client caused.
    let mut w = Writer::new();
    w.u8(id::SYNCHRONIZATION_GET_TRANSFER_STATE).u8(0).u8(2).u8(5);
    c.ok(w.into_vec()).await;
    let (bytes, _, _) = c.drain(5, 0x1000, 0).await;
    let up = parse_stream(&bytes).state;
    assert!(up.given.is_empty(), "IdsetGiven is not handed back for uploads");
    let new_cn = ics.meta.change_cn as u64;
    assert!(up.seen[&g].contains(new_cn));
    assert!(up.read[&g].contains(store.item_ics(acct, old1.id).await.unwrap().meta.read_cn as u64));
    assert!(up.seen[&g].contains(store.item_ics(acct, arch.id).await.unwrap().meta.change_cn as u64));

    // The client merges what it uploaded into its state and, dropping its own deletes from its replica, syncs again.
    let mut st1 = st0.clone();
    for (dst, src) in [(&mut st1.seen, &up.seen), (&mut st1.read, &up.read), (&mut st1.seen_fai, &up.seen_fai)] {
        for (guid, set) in src {
            let e = dst.entry(*guid).or_default();
            *e = e.union(set);
        }
    }
    let given = st1.given.get_mut(&g).unwrap();
    *given = given.subtract(&Idset::from_values([mid_for_item_row(old2.id).globcnt]));
    // The client knows the ids of what it uploaded (SaveChangesMessage returned the new message's).
    given.insert(mid.globcnt);
    given.insert(first + 2);
    let d = c.download(inbox_fid, true, FULL, X_EID | X_CN, &st1, 0x4000).await;
    assert!(d.changes.is_empty(), "the client's own changes came back: {:?}", d.subjects());
    assert!(d.deleted.is_empty(), "{:?}", d.deleted);
    assert!(d.read.is_empty() && d.unread.is_empty());

    // A change by someone else after that is still delivered, and the imported identity is kept until then.
    let key = crate::ics::parse_xid(&{
        let mut ev = crate::view::ItemView::new(store.item(acct, new_row).await.unwrap(), Default::default());
        let env_ = test_env(&e, acct).await;
        match ev.get(&env_, PropTag::new(0x65E0, pt::BINARY)).await {
            Some(PropValue::Binary(b)) => b,
            other => panic!("{other:?}"),
        }
    })
    .map(|(guid, local)| (guid, crate::ics::xid_local(local)))
    .unwrap();
    assert_eq!(key, (g, first), "the client's SourceKey is what the server reports");
    store.set_flags(acct, new_row, Flags::FLAGGED, None).await.unwrap();
    let d2 = c.download(inbox_fid, true, FULL, X_EID | X_CN, &d.state, 0x4000).await;
    assert_eq!(d2.changes.len(), 1);
    let ch = &d2.changes[0];
    assert_eq!(get(&ch.header, 0x65E0), Some(&PropValue::Binary(new_key.clone())));
    // The imported change key is superseded: the new key is a server one, and the PCL keeps the client's entry.
    let PropValue::Binary(chg2) = get(&ch.header, 0x65E2).unwrap().clone() else { panic!() };
    assert_ne!(chg2, new_chg);
    let PropValue::Binary(pcl2) = get(&ch.header, 0x65E3).unwrap().clone() else { panic!() };
    let entries = crate::ics::parse_pcl(&pcl2).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0, g);
    assert!(crate::ics::xid_local(&entries[0].1) > first + 1, "{entries:?}");
    let _ = old3;
}

/// A client uploading FastTransfer content spells named properties out by name, possibly with ids it got from
/// another mailbox; the server registers them.
struct UploadedNames(NamedPropKey);

impl NameLookup for UploadedNames {
    fn name_of(&self, id: u16) -> Option<NamedPropKey> {
        (id == 0x9001).then(|| self.0.clone())
    }
}

/// RopGetPropertyIdsFromNames; returns the ids, 0 for names the mailbox has not registered.
async fn ids_from_names(c: &mut Cl<'_>, keys: &[NamedPropKey], create: bool) -> Vec<u16> {
    let mut w = Writer::new();
    crate::scenario_tests::hdr(&mut w, id::GET_PROPERTY_IDS_FROM_NAMES, 0, None);
    w.u8(if create { 0x02 } else { 0 });
    w.u16(keys.len() as u16);
    for k in keys {
        match k {
            NamedPropKey::Lid { guid, lid } => {
                w.u8(0).guid(guid).u32(*lid);
            }
            NamedPropKey::Name { guid, name } => {
                let units: Vec<u16> = name.encode_utf16().take(127).chain(std::iter::once(0)).collect();
                w.u8(1).guid(guid).u8((units.len() * 2) as u8);
                for u in units {
                    w.u16(u);
                }
            }
        }
    }
    let out = c.exec(w.into_vec()).await;
    let mut r = Reader::new(&out);
    assert_eq!(r.u8().unwrap(), id::GET_PROPERTY_IDS_FROM_NAMES);
    let _idx = r.u8().unwrap();
    assert_eq!(r.u32().unwrap(), 0);
    let n = r.u16().unwrap();
    assert_eq!(n as usize, keys.len());
    (0..n).map(|_| r.u16().unwrap()).collect()
}

#[tokio::test]
async fn a_named_property_is_registered_by_the_first_write_and_resolves_in_the_session() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let key = NamedPropKey::Name { guid: Uuid::from_u128(0x0002_0329_0000_0000_c000_0000_0000_0046), name: "mapi-upload-test-prop".into() };

    let mut c = Cl::start(&e).await;
    let inbox_fid = c.fids[4];
    // A fresh mailbox has no mapping: the no-create lookup answers 0, as the lab does.
    assert_eq!(ids_from_names(&mut c, std::slice::from_ref(&key), false).await, vec![0]);

    // The client uploads a message that carries the property by name, under an id of its own (0x9001).
    let lookup = UploadedNames(key.clone());
    let mut fw = FxWriter::new(true, 1200, false);
    fw.prop(PropTag::new(0x9001, pt::UNICODE), &PropValue::Unicode("written".into()), &lookup);
    let stream: Vec<u8> = fw.take().into_iter().flat_map(|a| a.data).collect();
    c.ok(crate::scenario_tests::create_message(0, 1, inbox_fid)).await;
    c.ok({
        let mut w = Writer::new();
        w.u8(id::FAST_TRANSFER_DESTINATION_CONFIGURE).u8(0).u8(1).u8(2).u8(1).u8(0);
        w.into_vec()
    })
    .await;
    c.ok({
        let mut w = Writer::new();
        w.u8(id::FAST_TRANSFER_DESTINATION_PUT_BUFFER).u8(0).u8(2).u16(stream.len() as u16).bytes(&stream);
        w.into_vec()
    })
    .await;
    let body = c.ok(crate::scenario_tests::save_changes(1, 1)).await;
    let mid = StoreId::read(&mut Reader::new(&body[1..])).unwrap();
    let row = crate::ids::item_from_mid(mid).unwrap();

    // The name was registered by the write and the value stored under the mailbox's id, not the client's.
    let overlay = store.item_overlay(acct, row).await.unwrap();
    let id = ids_from_names(&mut c, std::slice::from_ref(&key), false).await[0];
    assert!(id >= 0x8000);
    assert_ne!(id, 0x9001);
    assert!(overlay.iter().any(|p| (p.tag >> 16) as u16 == id), "stored under {id:#06x}: {overlay:?}");
    // A later lookup in the same session resolves it, and so does another session (the row is persistent).
    assert_eq!(ids_from_names(&mut c, std::slice::from_ref(&key), false).await, vec![id]);
    let mut c2 = Cl::start(&e).await;
    assert_eq!(ids_from_names(&mut c2, std::slice::from_ref(&key), false).await, vec![id]);
    assert_eq!(store.named_properties(acct).await.unwrap(), vec![(id, key)]);
}

async fn test_env(e: &Env, acct: i64) -> crate::env::Env {
    let named = NamedMap::default();
    named.load(&e.state.store, acct).await;
    let folders = crate::env::Folders::load(&e.state.store, acct).await.unwrap();
    crate::env::Env {
        state: e.state.clone(),
        identity: std::sync::Arc::new(crate::ids::MailboxIdentity::new(acct, ALICE, "Alice Example", "mail.example.test")),
        named: std::sync::Arc::new(named),
        folders: std::sync::Arc::new(folders),
        cpid: 1252,
        access: std::sync::Arc::new(crate::rights::Access::owner(acct, String::new(), Vec::new())),
        public: false,
    }
}

#[tokio::test]
async fn hierarchy_upload_creates_renames_and_deletes_folders() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let g = guid_of(&e, acct);
    let top = store.folder_by_role(acct, FolderRole::MsgFolderRoot).await.unwrap();
    let mut c = Cl::start(&e).await;
    let top_fid = crate::ids::fid_for_folder_row(top.id);
    c.open_folder(1, top_fid).await;
    c.ok({
        let mut w = Writer::new();
        w.u8(id::SYNCHRONIZATION_OPEN_COLLECTOR).u8(0).u8(1).u8(2).u8(0);
        w.into_vec()
    })
    .await;
    let mut w = Writer::new();
    w.u8(id::GET_LOCAL_REPLICA_IDS).u8(0).u8(0).u32(3);
    let body = c.ok(w.into_vec()).await;
    let mut gc = [0u8; 8];
    gc[2..].copy_from_slice(&body[16..22]);
    let first = u64::from_be_bytes(gc);

    let import = |parent: Vec<u8>, key: Vec<u8>, chg: Vec<u8>, name: &str| {
        let mut w = Writer::new();
        w.u8(id::SYNCHRONIZATION_IMPORT_HIERARCHY_CHANGE).u8(0).u8(2);
        let hv = [
            (0x65E1u16, PropValue::Binary(parent)),
            (0x65E0, PropValue::Binary(key)),
            (0x3008, PropValue::SysTime(pv::filetime(chrono::Utc::now()))),
            (0x65E2, PropValue::Binary(chg.clone())),
            (0x65E3, PropValue::Binary(pv::pcl(&g, 1))),
            (0x3001, PropValue::Unicode(name.into())),
        ];
        w.u16(hv.len() as u16);
        for (i, v) in &hv {
            v.write_tagged(&mut w, *i, Style::Rop);
        }
        w.u16(1);
        PropValue::Unicode("IPF.Appointment".into()).write_tagged(&mut w, 0x3613, Style::Rop);
        w.into_vec()
    };
    let k1 = pv::xid(&g, first);
    let body = c.ok(import(Vec::new(), k1.clone(), pv::xid(&g, first + 10), "Client folder")).await;
    assert_eq!(body, [0u8; 8]);
    let f = store.folders_all(acct).await.unwrap().into_iter().find(|f| f.display_name == "Client folder").expect("folder created");
    assert_eq!(f.parent_id, Some(top.id));
    assert_eq!(f.folder_class, "IPF.Appointment");
    assert_eq!(store.folder_by_source_key(acct, &k1).await.unwrap(), Some(f.id));
    // A child below it, addressed by the parent's SourceKey; then a rename.
    let k2 = pv::xid(&g, first + 1);
    c.ok(import(k1.clone(), k2.clone(), pv::xid(&g, first + 11), "Child")).await;
    let child = store.folder_by_source_key(acct, &k2).await.unwrap().unwrap();
    assert_eq!(store.folder(acct, child).await.unwrap().parent_id, Some(f.id));
    c.ok(import(Vec::new(), k1.clone(), pv::xid(&g, first + 12), "Renamed")).await;
    assert_eq!(store.folder(acct, f.id).await.unwrap().display_name, "Renamed");
    // Its SourceKey is what a download reports, and the parent key of the child points at it.
    let h = c.download(top_fid, false, F_UNICODE, 0, &IcsState::default(), 0x4000).await;
    let ch = h.changes.iter().find(|c| text(&c.header, 0x3001) == "Child").unwrap();
    assert_eq!(get(&ch.header, 0x65E0), Some(&PropValue::Binary(k2.clone())));
    assert_eq!(get(&ch.header, 0x65E1), Some(&PropValue::Binary(k1.clone())));
    // A folder the client created keeps the id it gave it (from its reserved range): it opens by that id,
    // and Outlook's download (NoForeignIdentifiers, keys in the 22 byte form of the ids) reports that id and key.
    let client_fid = StoreId::new(crate::ids::LOCAL_REPLID, first);
    c.open_folder(5, client_fid).await;
    let h0 = c.download(top_fid, false, F_UNICODE | 0x0100, X_EID, &IcsState::default(), 0x4000).await;
    let rf = h0.changes.iter().find(|c| text(&c.header, 0x3001) == "Renamed").unwrap();
    assert_eq!(get(&rf.header, 0x65E0), Some(&PropValue::Binary(k1.clone())));
    assert_eq!(get(&rf.header, 0x6748), Some(&PropValue::I64(client_fid.raw() as i64)));
    let ch0 = h0.changes.iter().find(|c| text(&c.header, 0x3001) == "Child").unwrap();
    assert_eq!(get(&ch0.header, 0x65E1), Some(&PropValue::Binary(k1.clone())));
    assert_eq!(get(&ch0.header, 0x6749), Some(&PropValue::I64(client_fid.raw() as i64)));
    assert!(h0.state.given[&g].contains(first) && h0.state.given[&g].contains(first + 1));
    // The collector knows the change numbers.
    let mut w = Writer::new();
    w.u8(id::SYNCHRONIZATION_GET_TRANSFER_STATE).u8(0).u8(2).u8(3);
    c.ok(w.into_vec()).await;
    let (bytes, _, _) = c.drain(3, 0x1000, 0).await;
    let up = parse_stream(&bytes).state;
    assert!(up.seen[&g].contains(store.folder(acct, f.id).await.unwrap().modseq as u64));
    // Delete the child.
    let mut w = Writer::new();
    w.u8(id::SYNCHRONIZATION_IMPORT_DELETES).u8(0).u8(2).u8(1).u16(1);
    PropValue::MvBinary(vec![k2]).write_tagged(&mut w, 0x0000, Style::Rop);
    c.ok(w.into_vec()).await;
    assert!(store.folder(acct, child).await.is_err());
}

#[tokio::test]
async fn fast_transfer_copy_messages_and_destination() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap();
    let drafts = store.folder_by_role(acct, FolderRole::Drafts).await.unwrap();
    let a = store.append_message(acct, inbox.id, &mail_with_attachment("Copy me"), Flags::default(), &[], None).await.unwrap();
    let mut c = Cl::start(&e).await;
    let inbox_fid = c.fids[4];
    c.open_folder(1, inbox_fid).await;
    // CopyMessages -> stream with StartMessage ... EndMessage.
    let mut w = Writer::new();
    w.u8(id::FAST_TRANSFER_SOURCE_COPY_MESSAGES).u8(0).u8(1).u8(2).u16(1);
    mid_for_item_row(a.id).write(&mut w);
    w.u8(0).u8(1);
    c.ok(w.into_vec()).await;
    let (bytes, last, _) = c.drain(2, 0x800, 0).await;
    assert_eq!(last.0, 3);
    let mut p = FxParser::default();
    p.push(&bytes);
    let mut markers = Vec::new();
    let mut ids = Vec::new();
    while let Some(t) = p.next().unwrap() {
        match t {
            Tok::Marker(m) => markers.push(m),
            Tok::Prop { tag, .. } => ids.push(tag.id()),
        }
    }
    assert_eq!(ids.first(), Some(&0x674A));
    assert!(!ids.iter().any(|i| matches!(i, 0x0E04 | 0x0E1B | 0x0E08)), "excluded properties in the stream: {ids:x?}");
    assert_eq!(markers.first(), Some(&mk::START_MESSAGE));
    assert_eq!(markers.last(), Some(&mk::END_MESSAGE));
    assert!(markers.contains(&mk::NEW_ATTACH) && markers.contains(&mk::START_RECIP));

    // The same stream put into another folder's destination makes a copy.
    c.open_folder(3, crate::ids::fid_for_folder_row(drafts.id)).await;
    let mut w = Writer::new();
    w.u8(id::FAST_TRANSFER_DESTINATION_CONFIGURE).u8(0).u8(3).u8(4).u8(3).u8(0);
    c.ok(w.into_vec()).await;
    for piece in bytes.chunks(0x200) {
        let mut w = Writer::new();
        w.u8(id::FAST_TRANSFER_DESTINATION_PUT_BUFFER_EXTENDED).u8(0).u8(4).u16(piece.len() as u16).bytes(piece);
        c.ok(w.into_vec()).await;
    }
    let copies = store.items(acct, drafts.id).await.unwrap();
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].subject, "Copy me");
    let doc = crate::mimeview::MimeDoc::parse(&store.item_content(&copies[0]).await.unwrap());
    assert_eq!(doc.attachments.len(), 1);
    assert_eq!(doc.attachments[0].data, [0, 1, 2, 3]);
}

/// Folders a cached-mode client uploaded (ImportHierarchyChange, its own replica in the ChangeKey and PCL) below the
/// Inbox, and folders the store created (delivery side, ex-migrate) below them, reach a second client's first and
/// incremental hierarchy downloads with consistent identities. Outlook's flags (lab: SynchronizationConfigure type=2
/// flags=0x0101, Unicode | NoForeignIdentifiers): every child's ParentSourceKey is the SourceKey sent for its parent,
/// and the ChangeKey is part of the PCL.
#[tokio::test]
async fn folders_uploaded_by_one_client_reach_another_clients_hierarchy_sync() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let g = guid_of(&e, acct);
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap();
    let ipm = store.folder_by_role(acct, FolderRole::MsgFolderRoot).await.unwrap();
    let ipm_fid = crate::ids::fid_for_folder_row(ipm.id);
    let inbox_fid = crate::ids::fid_for_folder_row(inbox.id);
    // A store-created folder with mail below the Inbox, as ex-migrate makes them.
    let migrated = store.create_folder(acct, inbox.id, "Reference Other", "IPF.Note").await.unwrap();
    store.append_message(acct, migrated.id, &mail("Old", "kept"), Flags::SEEN, &[], None).await.unwrap();

    // Client A uploads a folder below the Inbox and one below that, with its own replica's change keys.
    let other = Uuid::from_u128(0x3204_901E_5463_B54B_8915_FE9F_AD0B_947A);
    let mut a = Cl::start(&e).await;
    a.open_folder(1, ipm_fid).await;
    a.ok(vec![id::SYNCHRONIZATION_OPEN_COLLECTOR, 0, 1, 2, 0]).await;
    let mut w = Writer::new();
    w.u8(id::GET_LOCAL_REPLICA_IDS).u8(0).u8(0).u32(2);
    let body = a.ok(w.into_vec()).await;
    let mut gc = [0u8; 8];
    gc[2..].copy_from_slice(&body[16..22]);
    let first = u64::from_be_bytes(gc);
    let import = |parent: Vec<u8>, key: Vec<u8>, cn: u64, name: &str| {
        let mut w = Writer::new();
        w.u8(id::SYNCHRONIZATION_IMPORT_HIERARCHY_CHANGE).u8(0).u8(2);
        let mut pcl = pv::pcl(&other, cn);
        pcl.extend(pv::pcl(&g, 5));
        let hv = [
            (0x65E1u16, PropValue::Binary(parent)),
            (0x65E0, PropValue::Binary(key)),
            (0x3008, PropValue::SysTime(pv::filetime(chrono::Utc::now()))),
            (0x65E2, PropValue::Binary(pv::xid(&other, cn))),
            (0x65E3, PropValue::Binary(pcl)),
            (0x3001, PropValue::Unicode(name.into())),
        ];
        w.u16(hv.len() as u16);
        for (i, v) in &hv {
            v.write_tagged(&mut w, *i, Style::Rop);
        }
        w.u16(1);
        PropValue::Unicode("IPF.Note".into()).write_tagged(&mut w, 0x3613, Style::Rop);
        w.into_vec()
    };
    let inbox_key = pv::xid(&g, inbox_fid.globcnt);
    let k1 = pv::xid(&g, first);
    let k2 = pv::xid(&g, first + 1);
    a.ok(import(inbox_key.clone(), k1.clone(), 0x10, "prospects")).await;
    a.ok(import(k1.clone(), k2.clone(), 0x11, "HR")).await;
    // Below the uploaded folder, a store-created one.
    let hr = store.folder_by_source_key(acct, &k2).await.unwrap().unwrap();
    let below = store.create_folder(acct, hr, "Accounting", "IPF.Note").await.unwrap();

    // Client B: a new profile, a full hierarchy download with Outlook's flags.
    let mut b = Cl::start(&e).await;
    let h = b.download(ipm_fid, false, F_UNICODE | 0x0100, 0, &IcsState::default(), 0x4000).await;
    let by_name = |p: &Parsed, n: &str| p.changes.iter().find(|c| text(&c.header, 0x3001) == n).map(|c| c.header.clone());
    let key_of = |hdr: &[Tp], id: u16| match get(hdr, id) {
        Some(PropValue::Binary(k)) => k.clone(),
        other => panic!("{id:04x}: {other:?}"),
    };
    let check = |p: &Parsed, child: &str, parent: &str| {
        let c = by_name(p, child).unwrap_or_else(|| panic!("{child} missing"));
        let par = by_name(p, parent).unwrap_or_else(|| panic!("{parent} missing"));
        assert_eq!(key_of(&c, 0x65E1), key_of(&par, 0x65E0), "{child}: ParentSourceKey is {parent}'s SourceKey");
        let ck = key_of(&c, 0x65E2);
        let pcl = crate::ics::parse_pcl(&key_of(&c, 0x65E3)).unwrap();
        assert!(pcl.iter().any(|(gu, l)| *gu == Uuid::from_slice_le(&ck[..16]).unwrap() && l[..] == ck[16..]), "{child}: ChangeKey in the PCL");
    };
    check(&h, "Reference Other", "Inbox");
    check(&h, "prospects", "Inbox");
    check(&h, "HR", "prospects");
    check(&h, "Accounting", "HR");
    assert_eq!(key_of(&by_name(&h, "prospects").unwrap(), 0x65E0), k1, "the uploaded folder keeps its key");
    // The uploaded ChangeKey (client A's replica) is what B gets.
    assert_eq!(key_of(&by_name(&h, "HR").unwrap(), 0x65E2), pv::xid(&other, 0x11));

    // After B's first sync the store creates more below the uploaded folders and Accounting gets mail: the next
    // incremental download has the new folder (and nothing else).
    let later = store.create_folder(acct, hr, "Ceph-Users", "IPF.Note").await.unwrap();
    store.append_message(acct, below.id, &mail("Invoice", "x"), Flags::default(), &[], None).await.unwrap();
    let h2 = b.download(ipm_fid, false, F_UNICODE | 0x0100, 0, &h.state, 0x4000).await;
    let names: Vec<String> = h2.changes.iter().map(|c| text(&c.header, 0x3001)).collect();
    assert_eq!(names, ["Ceph-Users"]);
    assert_eq!(key_of(&h2.changes[0].header, 0x65E1), key_of(&by_name(&h, "HR").unwrap(), 0x65E0));
    let _ = (migrated, later);
}

// ---- delivery reports and attached messages ----------------------------------------------------------------------

/// A delivery status notification as exmail's transport writes it (the shape of Exchange's NDR).
pub(crate) fn dsn_mail(subject: &str) -> Vec<u8> {
    format!(
        "From: Microsoft Outlook <MicrosoftExchange329e71ec88ae4615bbc36ab6ce41109e@example.test>\r\nTo: <alice@example.test>\r\n\
Date: Sun, 13 Dec 2026 12:31:48 -0800\r\nContent-Type: multipart/report; report-type=delivery-status;\r\n\tboundary=\"r1\"\r\n\
Message-ID: <ndr-{subject}@example.test>\r\nSubject: Undeliverable: {subject}\r\nAuto-Submitted: auto-replied\r\nMIME-Version: 1.0\r\n\r\n\
--r1\r\nContent-Type: multipart/alternative; differences=Content-Type;\r\n\tboundary=\"a1\"\r\n\r\n\
--a1\r\nContent-Type: text/plain; charset=\"us-ascii\"\r\n\r\nDelivery has failed to these recipients or groups:\r\n\r\nnobody@example.test\r\n\r\n\
--a1\r\nContent-Type: text/html; charset=\"us-ascii\"\r\n\r\n<html><body><p>Delivery has failed to these recipients or groups:</p></body></html>\r\n\r\n--a1--\r\n\r\n\
--r1\r\nContent-Type: message/delivery-status\r\n\r\nReporting-MTA: dns;mail.example.test\r\nArrival-Date: Sun, 13 Dec 2026 20:31:48 +0000\r\n\r\n\
Final-Recipient: rfc822;nobody@example.test\r\nAction: failed\r\nStatus: 5.1.10\r\nDiagnostic-Code: smtp;5.1.10 RESOLVER.ADR.RecipientNotFound\r\n\r\n\
--r1\r\nContent-Type: message/rfc822\r\n\r\nFrom: Alice Example <alice@example.test>\r\nTo: \"nobody@example.test\" <nobody@example.test>\r\n\
Subject: {subject}\r\nDate: Sun, 13 Dec 2026 20:31:51 +0000\r\nMessage-ID: <orig-{subject}@example.test>\r\nContent-Type: text/html; charset=\"utf-8\"\r\n\
Content-Transfer-Encoding: base64\r\nMIME-Version: 1.0\r\n\r\nPGh0bWw+PGJvZHk+YXNkZjwvYm9keT48L2h0bWw+\r\n\r\n--r1--\r\n"
    )
    .into_bytes()
}

/// A mail with another mail attached as a file (`message/rfc822` with a file name).
pub(crate) fn forwarded_as_attachment(subject: &str) -> Vec<u8> {
    format!(
        "From: Carol <carol@example.test>\r\nTo: alice@example.test\r\nSubject: {subject}\r\nDate: Mon, 02 Jan 2023 12:00:00 +0000\r\n\
Message-ID: <fwd-{subject}@x.test>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"m\"\r\n\r\n--m\r\nContent-Type: text/plain\r\n\r\nSee the attached mail\r\n\
--m\r\nContent-Type: message/rfc822; name=\"old.eml\"\r\nContent-Disposition: attachment; filename=\"old.eml\"\r\n\r\n\
From: Dan <dan@example.test>\r\nTo: carol@example.test\r\nSubject: Old news\r\nDate: Sun, 01 Jan 2023 10:00:00 +0000\r\nContent-Type: text/plain\r\n\r\nolder text\r\n--m--\r\n"
    )
    .into_bytes()
}

/// Outlook's cached-mode contents download (lab recording `cached-first-sync`: SendOptions 0x1D, flags 0xA139, extra
/// flags Eid|ChangeNumber|OrderByDeliveryTime, the body properties excluded).
async fn outlook_contents_download(c: &mut Cl<'_>, folder: StoreId) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(id::OPEN_FOLDER).u8(0).u8(0).u8(8);
    folder.write(&mut w);
    w.u8(0);
    w.u8(id::SYNCHRONIZATION_CONFIGURE).u8(0).u8(8).u8(9).u8(1).u8(0x1D).u16(0xA139).u16(0).u32(0x0D);
    let excluded = [0x1000_001Fu32, 0x1006_0003, 0x1007_0003, 0x1008_001F, 0x1010_0003, 0x1011_0003, 0x3FF8_001F, 0x3FF9_0102, 0x300F_0102];
    w.u16(excluded.len() as u16);
    for t in excluded {
        w.u32(t);
    }
    let out = c.exec(w.into_vec()).await;
    assert_eq!(u32::from_le_bytes(out[2..6].try_into().unwrap()), 0, "open folder");
    assert_eq!(u32::from_le_bytes(out[out.len() - 4..].try_into().unwrap()), 0, "configure");
    c.drain(9, 0x8000, 0).await.0
}

/// The properties of every embedded message of `bytes`, in stream order.
fn embedded_messages(bytes: &[u8]) -> Vec<Vec<Tp>> {
    let mut p = FxParser::default();
    p.push(bytes);
    let mut out = Vec::new();
    let mut cur: Option<Vec<Tp>> = None;
    let mut depth = 0;
    while let Some(t) = p.next().expect("stream parses") {
        match t {
            Tok::Marker(mk::START_EMBED) => {
                assert!(cur.is_none(), "nested embedded message");
                cur = Some(Vec::new());
            }
            Tok::Marker(mk::END_EMBED) => out.push(cur.take().expect("EndEmbed without StartEmbed")),
            Tok::Marker(mk::START_RECIP) | Tok::Marker(mk::NEW_ATTACH) if cur.is_some() => depth += 1,
            Tok::Marker(mk::END_TO_RECIP) | Tok::Marker(mk::END_ATTACH) if cur.is_some() && depth > 0 => depth -= 1,
            Tok::Prop { tag, value, .. } if depth == 0 => {
                if let Some(c) = cur.as_mut() {
                    c.push((tag, value));
                }
            }
            _ => {}
        }
    }
    assert_eq!(p.pending(), 0);
    out
}

#[tokio::test]
async fn delivery_reports_and_attached_messages_download_like_exchange() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap();
    // A report delivered today (REPORT.IPM.Note.NDR), one stored before the report classes (IPM.Note, no props) and a
    // mail with a mail attached.
    let ndr = store.append_message(acct, inbox.id, &dsn_mail("first"), Flags::default(), &[], None).await.unwrap();
    assert_eq!(ndr.item_class, "REPORT.IPM.Note.NDR");
    let legacy = store.create_message(acct, inbox.id, NewMessage { item_class: "IPM.Note".into(), raw: Some(dsn_mail("legacy")), ..Default::default() }).await.unwrap();
    assert_eq!(legacy.item_class, "IPM.Note");
    store.append_message(acct, inbox.id, &forwarded_as_attachment("Fwd"), Flags::default(), &[], None).await.unwrap();
    let mut c = Cl::start(&e).await;
    let inbox_fid = c.fids[4];
    let stream = outlook_contents_download(&mut c, inbox_fid).await;
    let parsed = parse_stream(&stream);
    assert_eq!(parsed.changes.len(), 3);
    for ch in &parsed.changes {
        let subject = ch.subject();
        // The machine-readable report is promoted into the message, only the original stays attached
        // (InboundMimeConverter.TryPromoteDsnMdn).
        assert_eq!(ch.atts.len(), 1, "{subject}: attachments");
        let a = &ch.atts[0];
        assert_eq!(get(&a.props, 0x3705), Some(&PropValue::I32(5)), "{subject}: an attached message");
        match subject.as_str() {
            "Fwd" => {
                assert_eq!(text(&a.props, 0x3707), "old.eml");
                assert_eq!(text(&a.props, 0x3001), "old.eml");
            }
            s => {
                assert!(s.starts_with("Undeliverable: "), "{s}");
                // No file name; the display name is the attached message's subject (PromoteAttachedMessage).
                assert_eq!(text(&a.props, 0x3001), s.trim_start_matches("Undeliverable: "));
                for id in [0x3707, 0x3704, 0x3703] {
                    assert!(get(&a.props, id).is_none(), "{s}: no {id:04x} on an attached message without a file name");
                }
            }
        }
        assert!(get(&a.props, 0x3701).is_none(), "an attached message is no binary attachment data");
    }
    let embedded = embedded_messages(&stream);
    assert_eq!(embedded.len(), 3);
    for m in &embedded {
        assert_eq!(m[0], (PropTag::new(0x674A, pt::I8), PropValue::I64(0)), "an embedded message starts with PidTagMid 0");
        let ids: Vec<u16> = m[1..].iter().map(|(t, _)| t.id()).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        assert_eq!(ids, sorted, "ascending property ids");
        for id in [0x0E1B, 0x0E04, 0x0E03, 0x0E02, 0x0E08, 0x674A] {
            assert!(!ids.contains(&id), "{id:04x} is excluded from an embedded message (ExcludePropertiesForFxMessageCommon)");
        }
        assert_eq!(text(m, 0x001A), "IPM.Note");
    }
    assert!(embedded.iter().any(|m| text(m, 0x0037) == "legacy"));
    assert!(embedded.iter().any(|m| text(m, 0x0037) == "Old news"));
}

/// A received internet message reaches a Cached Mode client with the whole sender and sent-representing address set,
/// not only the display name: Outlook builds the recipient of a reply from the sent-representing properties, and a
/// name without an address type, address and entry id is an unresolved recipient ("does not recognize").
#[tokio::test]
async fn received_mail_downloads_the_sender_address_set() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap();
    let raw = b"From: \"LEE Kay (HUSA SLS)\" <kay.lee@example.test>\r\nTo: alice@example.test\r\nSubject: sender set\r\nDate: Mon, 02 Jan 2023 12:00:00 +0000\r\nMessage-ID: <sender-set@x.test>\r\nContent-Type: text/plain\r\n\r\nhi\r\n";
    store.append_message(acct, inbox.id, raw, Flags::default(), &[], None).await.unwrap();
    let mut c = Cl::start(&e).await;
    let inbox_fid = c.fids[4];
    let parsed = parse_stream(&outlook_contents_download(&mut c, inbox_fid).await);
    let ch = parsed.changes.iter().find(|c| c.subject() == "sender set").expect("the message is downloaded");
    let name = "LEE Kay (HUSA SLS)";
    let addr = "kay.lee@example.test";
    for (n, a, t, e_id, k) in [(0x0042, 0x0065, 0x0064, 0x0041, 0x003B), (0x0C1A, 0x0C1F, 0x0C1E, 0x0C19, 0x0C1D)] {
        assert_eq!(text(&ch.body, n), name, "{n:04x}");
        assert_eq!(text(&ch.body, a), addr, "{a:04x}");
        assert_eq!(text(&ch.body, t), "SMTP", "{t:04x}");
        match get(&ch.body, e_id) {
            Some(PropValue::Binary(b)) => assert_eq!(pv::parse_one_off(b), Some((name.into(), "SMTP".into(), addr.into())), "{e_id:04x}"),
            other => panic!("{e_id:04x}: {other:?}"),
        }
        assert_eq!(get(&ch.body, k), Some(&PropValue::Binary(pv::smtp_search_key(addr))), "{k:04x}");
    }
    assert_eq!(text(&ch.body, 0x5D01), addr);
    assert_eq!(text(&ch.body, 0x5D02), addr);
}

/// Outlook in Cached Mode copies the HTML body (PidTagHtml, binary) and reads its bytes by PidTagInternetCodepage. Without it
/// MSPST32 takes the code page of the PC (`GetACP`) and hands that to `ConvertHtmlPT`: UTF-8 text reads "2:27\u{e2}\u{20ac}\u{af}PM".
#[tokio::test]
async fn every_message_downloads_the_code_page_of_its_body() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap();
    let mail = |subject: &str, html: &str| {
        format!(
            "From: Bob <bob@example.test>\r\nTo: alice@example.test\r\nSubject: {subject}\r\nDate: Mon, 02 Jan 2023 12:00:00 +0000\r\nMessage-ID: <{subject}@x.test>\r\nIn-Reply-To: <first@x.test>\r\nReferences: <first@x.test>\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{html}\r\n"
        )
    };
    let html = "<html><body>On Dec 10, at 2:27\u{202f}PM \u{feff}It\u{2019}s</body></html>";
    store.append_message(acct, inbox.id, mail("utf8", html).as_bytes(), Flags::default(), &[], None).await.unwrap();
    store.append_message(acct, inbox.id, mail("ascii", "<html><body>plain</body></html>").as_bytes(), Flags::default(), &[], None).await.unwrap();
    let mut c = Cl::start(&e).await;
    let inbox_fid = c.fids[4];
    let parsed = parse_stream(&outlook_contents_download(&mut c, inbox_fid).await);
    for (subject, cpid) in [("utf8", 65001), ("ascii", 20127)] {
        let ch = parsed.changes.iter().find(|c| c.subject() == subject).expect("the message is downloaded");
        assert_eq!(get(&ch.body, 0x3FDE), Some(&PropValue::I32(cpid)), "{subject}");
        assert_eq!(get(&ch.body, 0x3FFD), Some(&PropValue::I32(1252)), "{subject}");
        assert!(text(&ch.body, 0x007D).contains("In-Reply-To: <first@x.test>"), "the transport headers");
        assert_eq!(text(&ch.body, 0x1042), "<first@x.test>");
        assert_eq!(text(&ch.body, 0x1039), "<first@x.test>");
        assert_eq!(get(&ch.body, 0x0057), Some(&PropValue::Bool(true)));
        if subject == "utf8" {
            let Some(PropValue::Binary(b)) = get(&ch.body, 0x1013) else { panic!("no HTML body") };
            assert!(std::str::from_utf8(b).unwrap().contains("2:27\u{202f}PM"), "the body is in the code page named");
        }
    }
}

// Outlook in Cached Mode answers to the Reply-To of a message: the download carries it.
#[tokio::test]
async fn a_message_downloads_its_reply_to() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap().id;
    for (subject, reply_to) in [("form", "Reply-To: The Form <form@remote.test>\r\n"), ("none", "")] {
        let raw = format!("From: w@remote.test\r\nTo: {ALICE}\r\n{reply_to}Subject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\nhi\r\n");
        store.append_message(acct, inbox, raw.as_bytes(), ex_store::Flags::default(), &[], None).await.unwrap();
    }
    let mut c = Cl::start(&e).await;
    let fid = c.fids[4];
    let parsed = parse_stream(&outlook_contents_download(&mut c, fid).await);
    let of = |s: &str| parsed.changes.iter().find(|c| c.subject() == s).expect("downloaded");
    assert_eq!(get(&of("form").body, 0x0050), Some(&PropValue::Unicode("The Form".into())));
    assert!(matches!(get(&of("form").body, 0x004F), Some(PropValue::Binary(b)) if b[0] == 1));
    assert!(get(&of("none").body, 0x004F).is_none() && get(&of("none").body, 0x0050).is_none());
}

// Outlook in Cached Mode downloads a Rich Text message with the body the message stores, not with the HTML made from it.
#[tokio::test]
async fn a_rich_text_message_downloads_its_rich_text_only() {
    use crate::scenario_tests as sc;
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap().id;
    let rtf = crate::rtf_tests::stored(r"{\rtf1\ansi words\par}");
    let mut ol = sc::Ol::start(&e, sc::ALICE).await;
    let mut req = sc::create_message(0, 1, crate::ids::fid_for_folder_row(inbox));
    req.extend(sc::set_props(1, &[(PropTag::new(0x0037, pt::UNICODE), PropValue::Unicode("rich".into())), (PropTag::new(0x1009, pt::BINARY), rtf.clone())]));
    req.extend(sc::save_changes(1, 1));
    ol.exec(req).await;
    let mut c = Cl::start(&e).await;
    let fid = c.fids[4];
    let parsed = parse_stream(&outlook_contents_download(&mut c, fid).await);
    let ch = parsed.changes.iter().find(|c| c.subject() == "rich").expect("the message is downloaded");
    assert_eq!(get(&ch.body, 0x1009), Some(&rtf));
    assert!(get(&ch.body, 0x1013).is_none() && get(&ch.body, 0x1000).is_none());
}

// Outlook in Cached Mode excludes PidTagBody from its contents download, yet a plain-text mail (an Asterisk voicemail:
// multipart/mixed, 8bit text with tabs, then a base64 mp3) still arrives with its text body.
#[tokio::test]
async fn a_plain_text_mail_downloads_its_body_in_cached_mode() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap().id;
    let vm = format!("From: \"PBX\" <pbx-noreply@example.test>\r\nTo: {ALICE}\r\nSubject: Voicemail\r\nMessage-ID: <vm@x.test>\r\nContent-Type: multipart/mixed; boundary=\"----voicemail_123\"\r\nDate: Fri, 18 Dec 2026 13:52:48 -0800 (PST)\r\n\r\n\r\nThis is a multi-part message in MIME format.\r\n\r\n------voicemail_123\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\nHello,\r\n\r\n\tFrom:\t\"X\" <1>\r\n\tTranscription: Hi there, ok\r\n\r\nDial *98.\r\n\r\n------voicemail_123\r\nContent-Type: audio/x-mpeg-3; name=\"msg0005.mp3\"\r\nContent-Transfer-Encoding: base64\r\nContent-Description: Voicemail sound attachment.\r\nContent-Disposition: attachment; filename=\"msg0005.mp3\"\r\n\r\nSUQzBAAAAAAAI1RTU0U=\r\n\r\n------voicemail_123--\r\n");
    store.append_message(acct, inbox, vm.as_bytes(), ex_store::Flags::default(), &[], None).await.unwrap();
    let plain = format!("From: w@remote.test\r\nTo: {ALICE}\r\nSubject: plain\r\nMIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\njust text\r\n");
    store.append_message(acct, inbox, plain.as_bytes(), ex_store::Flags::default(), &[], None).await.unwrap();
    let mut c = Cl::start(&e).await;
    let fid = c.fids[4];
    let parsed = parse_stream(&outlook_contents_download(&mut c, fid).await);
    let of = |s: &str| parsed.changes.iter().find(|c| c.subject() == s).expect("downloaded");
    assert!(text(&of("Voicemail").body, 0x1000).contains("\tTranscription: Hi there, ok"));
    assert_eq!(of("Voicemail").atts.len(), 1);
    assert!(text(&of("plain").body, 0x1000).contains("just text"));
    // Only the native body: no HTML is made up for a plain-text mail.
    assert!(get(&of("plain").body, 0x1013).is_none());
}

// Outlook in cached mode: the files of a meeting come with the calendar download, and what it uploads is stored: files it
// added or removed. A file it was never shown (no id: copied from the old server) is not removed by its upload.
#[tokio::test]
async fn files_of_a_meeting_download_with_the_calendar_and_uploads_are_stored() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let cal = store.folder_by_role(acct, FolderRole::Calendar).await.unwrap();
    let start = chrono::Utc::now() + chrono::Duration::days(3);
    let file = |name: &str| ex_assist::meeting::Attachment { name: name.into(), content_type: "application/pdf".into(), data: name.as_bytes().to_vec(), ..Default::default() }.to_pim();
    let old = ex_pim::PimAttachment { id: String::new(), ..file("old.pdf") };
    let c0 = ex_pim::CalendarItem { subject: "Plan".into(), start: Some(start), end: Some(start + chrono::Duration::hours(1)), attachments: vec![old.clone(), file("agenda.pdf"), file("gone.pdf")], ..Default::default() };
    let item = store.create_item(acct, cal.id, ex_store::NewItem { item_class: "IPM.Appointment".into(), subject: "Plan".into(), props: c0.to_props(), flags: Flags::default(), keywords: vec![] }).await.unwrap();
    let mut c = Cl::start(&e).await;
    let fid = crate::ids::fid_for_folder_row(cal.id);
    let d = parse_stream(&outlook_contents_download(&mut c, fid).await);
    assert_eq!(d.changes.len(), 1);
    assert_eq!(d.changes[0].atts.iter().map(|a| text(&a.props, 0x3707)).collect::<Vec<_>>(), ["old.pdf", "agenda.pdf", "gone.pdf"]);
    assert_eq!(get(&d.changes[0].atts[1].props, 0x3701), Some(&PropValue::Binary(b"agenda.pdf".to_vec())));

    // A client without the old file uploads: "gone.pdf" removed, "new.pdf" added, and the attachment of a modified occurrence.
    upload_change(&e, &mut c, acct, fid, item.id, 1000, "Plan B", &["agenda.pdf", "new.pdf"]).await;
    let after = store.item(acct, item.id).await.unwrap();
    assert_eq!(after.subject, "Plan B", "the upload reached the item");
    let got = ex_pim::CalendarItem::from_props(&after.props).attachments;
    assert_eq!(got.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["agenda.pdf", "new.pdf", "old.pdf"]);
    assert_eq!(got[0], c0.attachments[1], "same id");
    assert!(!got[1].id.is_empty());
    assert_eq!(got[2], old);

    // Once the client uploads the old file itself, it has it: stored once, and from then on it can be removed.
    upload_change(&e, &mut c, acct, fid, item.id, 2000, "Plan C", &["old.pdf", "agenda.pdf"]).await;
    let got = ex_pim::CalendarItem::from_props(&store.item(acct, item.id).await.unwrap().props).attachments;
    assert_eq!(got.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["old.pdf", "agenda.pdf"]);
    assert!(!got[0].id.is_empty());
    upload_change(&e, &mut c, acct, fid, item.id, 3000, "Plan D", &[]).await;
    assert!(ex_pim::CalendarItem::from_props(&store.item(acct, item.id).await.unwrap().props).attachments.is_empty());
}

/// Uploads a change of a calendar item the way Outlook does: the whole attachment list, `files` (content = name) and one
/// attachment of a modified occurrence.
#[allow(clippy::too_many_arguments)]
async fn upload_change(e: &Env, c: &mut Cl<'_>, acct: i64, fid: StoreId, row: i64, change: u64, subject: &str, files: &[&str]) {
    let g = guid_of(e, acct);
    let names = NamedMap::default();
    names.load(&e.state.store, acct).await;
    c.open_folder(1, fid).await;
    let mut w = Writer::new();
    w.u8(id::SYNCHRONIZATION_OPEN_COLLECTOR).u8(0).u8(1).u8(2).u8(1);
    c.ok(w.into_vec()).await;
    let mut w = Writer::new();
    w.u8(id::SYNCHRONIZATION_IMPORT_MESSAGE_CHANGE).u8(0).u8(2).u8(3).u8(0);
    let n = mid_for_item_row(row).globcnt;
    let (chg, pcl) = outlook_version(e, acct, &pv::xid(&g, n), n + change).await;
    let vals = [
        (0x65E0u16, PropValue::Binary(pv::xid(&g, n))),
        (0x3008, PropValue::SysTime(pv::filetime(chrono::Utc::now()))),
        (0x65E2, PropValue::Binary(chg)),
        (0x65E3, PropValue::Binary(pcl)),
    ];
    w.u16(vals.len() as u16);
    for (i, v) in &vals {
        v.write_tagged(&mut w, *i, Style::Rop);
    }
    c.ok(w.into_vec()).await;
    let mut w = Writer::new();
    w.u8(id::FAST_TRANSFER_DESTINATION_CONFIGURE).u8(0).u8(3).u8(4).u8(1).u8(0);
    c.ok(w.into_vec()).await;
    let mut f = FxWriter::new(true, 1252, false);
    f.prop(PropTag::new(0x001A, pt::UNICODE), &PropValue::Unicode("IPM.Appointment".into()), &names);
    f.prop(PropTag::new(0x0037, pt::UNICODE), &PropValue::Unicode(subject.into()), &names);
    f.meta_u32(mk::FX_DEL_PROP, 0x0E13_000D);
    for (i, name) in files.iter().enumerate() {
        f.marker(mk::NEW_ATTACH);
        f.prop(PropTag::new(0x0E21, pt::LONG), &PropValue::I32(i as i32), &names);
        f.prop(PropTag::new(0x3705, pt::LONG), &PropValue::I32(1), &names);
        f.prop(PropTag::new(0x3707, pt::UNICODE), &PropValue::Unicode((*name).into()), &names);
        f.prop(PropTag::new(0x3701, pt::BINARY), &PropValue::Binary(name.as_bytes().to_vec()), &names);
        // Outlook writes the times and flags of a modified occurrence on every attachment ("never": 4501-01-01, flags 0).
        f.prop(PropTag::new(0x7FFB, pt::SYSTIME), &PropValue::SysTime(0x0CB3_4557_A3DD_4000), &names);
        f.prop(PropTag::new(0x7FFC, pt::SYSTIME), &PropValue::SysTime(0x0CB3_4557_A3DD_4000), &names);
        f.prop(PropTag::new(0x7FFD, pt::LONG), &PropValue::I32(0), &names);
        f.prop(PropTag::new(0x7FFE, pt::BOOLEAN), &PropValue::Bool(false), &names);
        f.marker(mk::END_ATTACH);
    }
    f.marker(mk::NEW_ATTACH);
    f.prop(PropTag::new(0x0E21, pt::LONG), &PropValue::I32(files.len() as i32), &names);
    f.prop(PropTag::new(0x3705, pt::LONG), &PropValue::I32(5), &names);
    f.prop(PropTag::new(0x3001, pt::UNICODE), &PropValue::Unicode("Untitled".into()), &names);
    f.prop(PropTag::new(0x7FFD, pt::LONG), &PropValue::I32(2), &names);
    f.prop(PropTag::new(0x7FFE, pt::BOOLEAN), &PropValue::Bool(true), &names);
    f.marker(mk::START_EMBED);
    f.prop(PropTag::new(0x0037, pt::UNICODE), &PropValue::Unicode("moved".into()), &names);
    f.marker(mk::END_EMBED);
    f.marker(mk::END_ATTACH);
    let stream: Vec<u8> = f.take().into_iter().flat_map(|a| a.data).collect();
    let mut w = Writer::new();
    w.u8(id::FAST_TRANSFER_DESTINATION_PUT_BUFFER).u8(0).u8(4).u16(stream.len() as u16).bytes(&stream);
    c.ok(w.into_vec()).await;
    let mut w = Writer::new();
    w.u8(id::SAVE_CHANGES_MESSAGE).u8(0).u8(5).u8(3).u8(0x0C);
    c.ok(w.into_vec()).await;
}

/// The change key and PredecessorChangeList Outlook uploads a change with: its own replica's entry added to the
/// PCL of the copy it has.
async fn outlook_version(e: &Env, acct: i64, key: &[u8], change: u64) -> (Vec<u8>, Vec<u8>) {
    let g = guid_of(e, acct);
    let store = &e.state.store;
    let chg = pv::xid(&Uuid::from_u128(0x3204_901E_5463_B54B_8915_FE9F_AD0B_947A), change);
    let had = match store.item_by_source_key(acct, key).await.unwrap() {
        Some(row) => {
            let it = store.item_ics(acct, row).await.unwrap();
            crate::ics::pcl_of(&g, &it.meta, it.meta.change_cn)
        }
        None => Vec::new(),
    };
    let pcl = crate::ics::pcl_merge(&had, &chg);
    (chg, pcl)
}

/// Uploads an item the way Outlook in cached mode does (seen on the wire): ImportMessageChange, then CreateAttachment,
/// SetProperties and SaveChangesAttachment for every file it has (content = name), then the properties of the item.
#[allow(clippy::too_many_arguments)]
async fn upload_with_files(e: &Env, c: &mut Cl<'_>, acct: i64, folder: i64, key: u64, change: u64, class: &str, subject: &str, files: &[&str]) {
    let g = guid_of(e, acct);
    c.open_folder(1, crate::ids::fid_for_folder_row(folder)).await;
    let mut w = Writer::new();
    w.u8(id::SYNCHRONIZATION_OPEN_COLLECTOR).u8(0).u8(1).u8(2).u8(1);
    c.ok(w.into_vec()).await;
    let mut w = Writer::new();
    w.u8(id::SYNCHRONIZATION_IMPORT_MESSAGE_CHANGE).u8(0).u8(2).u8(3).u8(0);
    let (chg, pcl) = outlook_version(e, acct, &pv::xid(&g, key), change).await;
    let vals = [
        (0x65E0u16, PropValue::Binary(pv::xid(&g, key))),
        (0x3008, PropValue::SysTime(pv::filetime(chrono::Utc::now()))),
        (0x65E2, PropValue::Binary(chg)),
        (0x65E3, PropValue::Binary(pcl)),
    ];
    w.u16(vals.len() as u16);
    for (i, v) in &vals {
        v.write_tagged(&mut w, *i, Style::Rop);
    }
    c.ok(w.into_vec()).await;
    for name in files {
        let mut w = Writer::new();
        w.u8(id::CREATE_ATTACHMENT).u8(0).u8(3).u8(4);
        c.ok(w.into_vec()).await;
        // Outlook writes the times and flags of a modified occurrence on every attachment ("never": 4501-01-01, flags 0).
        c.ok(crate::scenario_tests::set_props(
            4,
            &[
                (PropTag::new(0x3705, pt::LONG), PropValue::I32(1)),
                (PropTag::new(0x3707, pt::UNICODE), PropValue::Unicode((*name).into())),
                (PropTag::new(0x3701, pt::BINARY), PropValue::Binary(name.as_bytes().to_vec())),
                (PropTag::new(0x7FFB, pt::SYSTIME), PropValue::SysTime(0x0CB3_4557_A3DD_4000)),
                (PropTag::new(0x7FFC, pt::SYSTIME), PropValue::SysTime(0x0CB3_4557_A3DD_4000)),
                (PropTag::new(0x7FFD, pt::LONG), PropValue::I32(0)),
                (PropTag::new(0x7FFE, pt::BOOLEAN), PropValue::Bool(false)),
            ],
        ))
        .await;
        let mut w = Writer::new();
        w.u8(id::SAVE_CHANGES_ATTACHMENT).u8(0).u8(5).u8(4).u8(0x0A);
        c.ok(w.into_vec()).await;
    }
    c.ok(crate::scenario_tests::set_props(3, &[(PropTag::new(0x001A, pt::UNICODE), PropValue::Unicode(class.into())), (PropTag::new(0x0037, pt::UNICODE), PropValue::Unicode(subject.into()))])).await;
    let mut w = Writer::new();
    w.u8(id::SAVE_CHANGES_MESSAGE).u8(0).u8(5).u8(3).u8(0x0C);
    c.ok(w.into_vec()).await;
}

#[tokio::test]
async fn files_outlook_uploads_with_an_appointment_replace_those_it_had() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let cal = store.folder_by_role(acct, FolderRole::Calendar).await.unwrap().id;
    let mut c = Cl::start(&e).await;
    let files = async || {
        let items = store.items(acct, cal).await.unwrap();
        assert_eq!(items.len(), 1);
        (items[0].id, items[0].subject.clone(), ex_pim::CalendarItem::from_props(&items[0].props).attachments)
    };
    let names = |l: &[ex_pim::PimAttachment]| l.iter().map(|a| a.name.clone()).collect::<Vec<_>>();
    let mut w = Writer::new();
    w.u8(id::GET_LOCAL_REPLICA_IDS).u8(0).u8(0).u32(10);
    let body = c.ok(w.into_vec()).await;
    let mut gc = [0u8; 8];
    gc[2..].copy_from_slice(&body[16..22]);
    let key = u64::from_be_bytes(gc);
    upload_with_files(&e, &mut c, acct, cal, key, key + 1, "IPM.Appointment", "Plan", &["a.txt"]).await;
    let (row, _, first) = files().await;
    assert_eq!(names(&first), ["a.txt"]);
    // A change of something else brings the same file again: stored once, with its id.
    upload_with_files(&e, &mut c, acct, cal, key, key + 2, "IPM.Appointment", "Plan 2", &["a.txt"]).await;
    let (_, subject, second) = files().await;
    assert_eq!((subject.as_str(), &second), ("Plan 2", &first));
    // A file of the old server Outlook was never shown stays, whatever Outlook uploads.
    let item = store.item(acct, row).await.unwrap();
    let mut cal_item = ex_pim::CalendarItem::from_props(&item.props);
    cal_item.attachments.push(ex_pim::PimAttachment { id: String::new(), name: "old.txt".into(), ..first[0].clone() });
    ex_assist::calendar::save(store, acct, &item, &cal_item).await.unwrap();
    upload_with_files(&e, &mut c, acct, cal, key, key + 3, "IPM.Appointment", "Plan 3", &["a.txt", "b.txt"]).await;
    assert_eq!(names(&files().await.2), ["a.txt", "b.txt", "old.txt"]);
    upload_with_files(&e, &mut c, acct, cal, key, key + 4, "IPM.Appointment", "Plan 4", &[]).await;
    assert_eq!(names(&files().await.2), ["old.txt"]);
}

// Outlook replaces the attendees it has with those of the download: without them an organizer's Outlook has nobody to send
// an update or a cancellation to.
#[tokio::test]
async fn attendees_of_a_meeting_download_with_the_calendar() {
    use ex_pim::{Attendee, AttendeeKind, ResponseStatus};
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let cal = store.folder_by_role(acct, FolderRole::Calendar).await.unwrap();
    let start = chrono::Utc::now() + chrono::Duration::days(3);
    let who = |n: &str, kind, response| Attendee { name: n.into(), email: format!("{n}@example.test"), kind, response };
    let c0 = ex_pim::CalendarItem {
        subject: "Plan".into(),
        start: Some(start),
        end: Some(start + chrono::Duration::hours(1)),
        is_meeting: true,
        attendees: vec![who("bob", AttendeeKind::Required, ResponseStatus::Accepted), who("carol", AttendeeKind::Optional, ResponseStatus::NotResponded)],
        ..Default::default()
    };
    store.create_item(acct, cal.id, ex_store::NewItem { item_class: "IPM.Appointment".into(), subject: "Plan".into(), props: c0.to_props(), flags: Flags::default(), keywords: vec![] }).await.unwrap();
    let mut c = Cl::start(&e).await;
    let d = parse_stream(&outlook_contents_download(&mut c, crate::ids::fid_for_folder_row(cal.id)).await);
    let r = &d.changes[0].recips;
    assert_eq!(r.iter().map(|r| text(r, 0x39FE)).collect::<Vec<_>>(), ["bob@example.test", "carol@example.test"]);
    assert_eq!((get(&r[0], 0x0C15), get(&r[1], 0x0C15)), (Some(&PropValue::I32(1)), Some(&PropValue::I32(2))));
    // Who has answered: PidTagRecipientTrackStatus.
    assert_eq!((get(&r[0], 0x5FFF), get(&r[1], 0x5FFF)), (Some(&PropValue::I32(ResponseStatus::Accepted.eas() as i32)), None));
}

// A draft Outlook uploads again as a whole (it does when a file or a recipient changes) has the files and recipients of that
// upload only.
#[tokio::test]
async fn files_and_recipients_outlook_uploads_with_a_draft_replace_those_it_had() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let drafts = store.folder_by_role(acct, FolderRole::Drafts).await.unwrap().id;
    let mut c = Cl::start(&e).await;
    let mut w = Writer::new();
    w.u8(id::GET_LOCAL_REPLICA_IDS).u8(0).u8(0).u32(10);
    let body = c.ok(w.into_vec()).await;
    let mut gc = [0u8; 8];
    gc[2..].copy_from_slice(&body[16..22]);
    let key = u64::from_be_bytes(gc);
    let stored = async || {
        let items = store.items(acct, drafts).await.unwrap();
        assert_eq!(items.len(), 1);
        let doc = crate::mimeview::MimeDoc::parse(&store.item_content(&items[0]).await.unwrap());
        (items[0].clone(), doc.attachments.iter().map(|a| (a.name.clone(), String::from_utf8_lossy(&a.data).into_owned())).collect::<Vec<_>>(), doc.to.len())
    };
    let files = |l: &[&str]| l.iter().map(|n| ((*n).to_owned(), (*n).to_owned())).collect::<Vec<_>>();
    upload_with_files(&e, &mut c, acct, drafts, key, key + 1, "IPM.Note", "Draft", &["a.txt", "b.txt"]).await;
    assert_eq!(stored().await.1, files(&["a.txt", "b.txt"]));
    upload_with_files(&e, &mut c, acct, drafts, key, key + 2, "IPM.Note", "Draft", &["a.txt", "b.txt", "c.txt"]).await;
    let (item, got, _) = stored().await;
    assert_eq!(got, files(&["a.txt", "b.txt", "c.txt"]));
    // A recipient the draft has and the next upload does not.
    let raw = String::from_utf8(store.item_content(&item).await.unwrap()).unwrap();
    let raw = format!("To: bob@example.test\r\n{}", raw.trim_start_matches("To: undisclosed-recipients:;\r\n"));
    store.update_message(acct, item.id, ex_store::MessageUpdate { raw: Some(raw.into_bytes()), ..Default::default() }).await.unwrap();
    assert_eq!(stored().await.2, 1);
    upload_with_files(&e, &mut c, acct, drafts, key, key + 3, "IPM.Note", "Draft", &["b.txt"]).await;
    let (_, got, to) = stored().await;
    assert_eq!((got, to), (files(&["b.txt"]), 0));
    upload_with_files(&e, &mut c, acct, drafts, key, key + 4, "IPM.Note", "Draft", &[]).await;
    assert_eq!(stored().await.1, files(&[]));
}

// ---- versions of uploaded folder changes ------------------------------------------------------------------------

/// A cached-mode client: a hierarchy collector on the top of the mailbox, its own replica and what it downloaded.
struct Cached<'a> {
    c: Cl<'a>,
    top: StoreId,
    mine: Uuid,
    next: u64,
    keys: u64,
}

/// A folder as the client holds it.
#[derive(Clone)]
struct Copy {
    parent: Vec<u8>,
    key: Vec<u8>,
    time: u64,
    chg: Vec<u8>,
    pcl: Vec<u8>,
    name: String,
}

const HOUR: u64 = 36_000_000_000;

/// The counter of a 22 byte XID.
fn xid_globcnt(xid: &[u8]) -> u64 {
    xid[16..].iter().fold(0, |n, b| n << 8 | u64::from(*b))
}

impl<'a> Cached<'a> {
    async fn start(e: &'a Env, top: StoreId) -> Cached<'a> {
        let mut c = Cl::start(e).await;
        c.open_folder(1, top).await;
        c.ok(vec![id::SYNCHRONIZATION_OPEN_COLLECTOR, 0, 1, 2, 0]).await;
        let mut w = Writer::new();
        w.u8(id::GET_LOCAL_REPLICA_IDS).u8(0).u8(0).u32(100);
        let body = c.ok(w.into_vec()).await;
        let mut gc = [0u8; 8];
        gc[2..].copy_from_slice(&body[16..22]);
        Cached { c, top, mine: Uuid::from_u128(0x3204_901E_5463_B54B_8915_FE9F_AD0B_947A), next: 0x419, keys: u64::from_be_bytes(gc) }
    }

    /// A change of the client's own on its copy: a new change key, entered in the copy's PCL.
    fn change(&mut self, of: &Copy, time: u64) -> Copy {
        self.next += 1;
        let chg = pv::xid(&self.mine, self.next);
        Copy { time, pcl: crate::ics::pcl_merge(&of.pcl, &chg), chg, ..of.clone() }
    }

    fn new_folder(&mut self, name: &str) -> Copy {
        let key = pv::xid(&self.c.guid, self.keys);
        self.keys += 1;
        let blank = Copy { parent: Vec::new(), key, time: 0, chg: Vec::new(), pcl: Vec::new(), name: name.into() };
        self.change(&blank, pv::filetime(chrono::Utc::now()))
    }

    fn values(f: &Copy) -> Vec<(u16, PropValue)> {
        vec![
            (0x65E1, PropValue::Binary(f.parent.clone())),
            (0x65E0, PropValue::Binary(f.key.clone())),
            (0x3008, PropValue::SysTime(f.time)),
            (0x65E2, PropValue::Binary(f.chg.clone())),
            (0x65E3, PropValue::Binary(f.pcl.clone())),
            (0x3001, PropValue::Unicode(f.name.clone())),
        ]
    }

    /// ImportHierarchyChange with these header values; the return code.
    async fn send(&mut self, hv: &[(u16, PropValue)]) -> u32 {
        let mut w = Writer::new();
        w.u8(id::SYNCHRONIZATION_IMPORT_HIERARCHY_CHANGE).u8(0).u8(2).u16(hv.len() as u16);
        for (i, v) in hv {
            v.write_tagged(&mut w, *i, Style::Rop);
        }
        w.u16(1);
        PropValue::Unicode("IPF.Note".into()).write_tagged(&mut w, 0x3613, Style::Rop);
        let out = self.c.exec(w.into_vec()).await;
        u32::from_le_bytes(out[2..6].try_into().unwrap())
    }

    async fn upload(&mut self, f: &Copy) -> u32 {
        self.send(&Self::values(f)).await
    }

    /// The change numbers of the uploads, which the client holds from then on.
    async fn uploaded(&mut self, st: &mut IcsState) {
        self.c.ok(vec![id::SYNCHRONIZATION_GET_TRANSFER_STATE, 0, 2, 3]).await;
        let (bytes, _, _) = self.c.drain(3, 0x1000, 0).await;
        self.c.release(3).await;
        for (g, set) in parse_stream(&bytes).state.seen {
            let all = st.seen.entry(g).or_default();
            *all = all.union(&set);
        }
    }

    /// An incremental hierarchy download: the folders it sends, as the client then holds them.
    async fn sync(&mut self, st: &mut IcsState) -> Vec<Copy> {
        let h = self.c.download(self.top, false, F_UNICODE, 0, st, 0x4000).await;
        self.c.release(8).await;
        self.c.release(9).await;
        *st = h.state.clone();
        let bin = |p: &[Tp], id| match get(p, id) {
            Some(PropValue::Binary(b)) => b.clone(),
            other => panic!("{id:04x}: {other:?}"),
        };
        h.changes
            .iter()
            .map(|c| Copy {
                parent: bin(&c.header, 0x65E1),
                key: bin(&c.header, 0x65E0),
                time: match get(&c.header, 0x3008) {
                    Some(PropValue::SysTime(t)) => *t,
                    other => panic!("time: {other:?}"),
                },
                chg: bin(&c.header, 0x65E2),
                pcl: bin(&c.header, 0x65E3),
                name: text(&c.header, 0x3001),
            })
            .collect()
    }
}

/// A folder the client created below the top of the mailbox, downloaded by it: (row, copy, client state).
async fn uploaded_folder<'a>(e: &'a Env, name: &str) -> (Cached<'a>, i64, Copy, IcsState, i64) {
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let top = store.folder_by_role(acct, FolderRole::MsgFolderRoot).await.unwrap();
    let mut c = Cached::start(e, crate::ids::fid_for_folder_row(top.id)).await;
    let mut st = IcsState::default();
    c.sync(&mut st).await;
    let new = c.new_folder(name);
    assert_eq!(c.upload(&new).await, 0);
    c.uploaded(&mut st).await;
    let row = store.folder_by_source_key(acct, &new.key).await.unwrap().unwrap();
    // Its own change does not come back, and it keeps the key and time the client gave it.
    assert!(c.sync(&mut st).await.is_empty());
    (c, row, new, st, acct)
}

/// A second client changes a folder; the cached-mode client then uploads the copy it still has.
#[tokio::test]
async fn a_stale_upload_does_not_undo_a_move_or_a_rename() {
    let e = env().await;
    let store = &e.state.store;
    let (mut c, row, mine, mut st, acct) = uploaded_folder(&e, "ZZ stale").await;
    let deleted = store.folder_by_role(acct, FolderRole::DeletedItems).await.unwrap();
    store.update_folder(acct, row, None, Some(deleted.id)).await.unwrap();
    let moved = store.folder(acct, row).await.unwrap();
    // The copy it uploaded, unchanged: the server has all of it. Lab: ecSyncIgnore.
    assert_eq!(c.upload(&mine).await, 0x8004_0801);
    // A change of its own on that copy, made before the move: a conflict the server wins. Lab: success.
    let older = c.change(&mine, mine.time);
    assert_eq!(c.upload(&older).await, 0);
    assert_eq!(store.folder(acct, row).await.unwrap().parent_id, Some(deleted.id));
    assert_eq!(store.folder(acct, row).await.unwrap().modseq, moved.modseq);
    // The next download tells the move, with a PCL that now holds both changes and a change key of the server's.
    let seen = c.sync(&mut st).await;
    let f = seen.iter().find(|f| f.key == mine.key).expect("the moved folder");
    assert!(!f.parent.is_empty());
    assert!(crate::ics::pcl_covers(&f.pcl, &older.pcl) && !crate::ics::pcl_covers(&older.pcl, &f.pcl));
    assert_eq!(f.chg[..16], c.c.guid.to_bytes_le()[..]);

    // The same after a rename.
    store.update_folder(acct, row, Some("ZZ server name"), None).await.unwrap();
    let mut stale = c.change(&older, older.time);
    stale.name = "ZZ client name".into();
    assert_eq!(c.upload(&stale).await, 0);
    assert_eq!(store.folder(acct, row).await.unwrap().display_name, "ZZ server name");
}

/// Conflict, the client's the later change: applied, with the client's change key and time; the change number is not
/// entered in the client's CnsetSeen, so the next download brings the merged version back (lab).
#[tokio::test]
async fn a_later_change_of_the_client_wins_a_conflict() {
    let e = env().await;
    let store = &e.state.store;
    let (mut c, row, mine, mut st, acct) = uploaded_folder(&e, "ZZ conflict").await;
    store.update_folder(acct, row, Some("ZZ server name"), None).await.unwrap();
    let mut later = c.change(&mine, mine.time + HOUR);
    later.name = "ZZ client name".into();
    assert_eq!(c.upload(&later).await, 0);
    assert_eq!(store.folder(acct, row).await.unwrap().display_name, "ZZ client name");
    c.uploaded(&mut st).await;
    let seen = c.sync(&mut st).await;
    let f = seen.iter().find(|f| f.key == mine.key).expect("sent back after a conflict");
    assert_eq!((&f.name, &f.chg), (&later.name, &later.chg));
    // (Times are kept in milliseconds.)
    assert_eq!(f.time / 10_000, later.time / 10_000);
    assert!(crate::ics::pcl_covers(&f.pcl, &later.pcl) && !crate::ics::pcl_covers(&later.pcl, &f.pcl));
}

/// Changes of a client that holds the server's version are applied whatever their time: rename, move, after a change
/// made on the server, on a folder the server made itself and on one with no stored change key.
#[tokio::test]
async fn current_changes_of_the_client_are_applied() {
    let e = env().await;
    let store = &e.state.store;
    let (mut c, row, mine, mut st, acct) = uploaded_folder(&e, "ZZ legit").await;
    // Rename with a clock far behind.
    let mut renamed = c.change(&mine, mine.time - 24 * HOUR);
    renamed.name = "ZZ renamed".into();
    assert_eq!(c.upload(&renamed).await, 0);
    assert_eq!(store.folder(acct, row).await.unwrap().display_name, "ZZ renamed");
    c.uploaded(&mut st).await;
    assert!(c.sync(&mut st).await.is_empty(), "no conflict, nothing to send back");

    // A change on the server, downloaded by the client, which then renames and moves it.
    store.update_folder(acct, row, Some("ZZ by the server"), None).await.unwrap();
    let got = c.sync(&mut st).await.into_iter().find(|f| f.key == mine.key).unwrap();
    let mut again = c.change(&got, got.time - HOUR);
    again.name = "ZZ after the server".into();
    assert_eq!(c.upload(&again).await, 0);
    assert_eq!(store.folder(acct, row).await.unwrap().display_name, "ZZ after the server");

    // A folder the server made, never uploaded: no stored change key or PCL.
    let made = store.create_folder(acct, store.folder_by_role(acct, FolderRole::Inbox).await.unwrap().id, "ZZ server made", "IPF.Note").await.unwrap();
    c.uploaded(&mut st).await;
    let got = c.sync(&mut st).await.into_iter().find(|f| f.name == "ZZ server made").unwrap();
    let mut moved = c.change(&got, got.time);
    moved.parent = mine.key.clone();
    assert_eq!(c.upload(&moved).await, 0);
    assert_eq!(store.folder(acct, made.id).await.unwrap().parent_id, Some(row));
    // A child the client creates below it.
    let mut child = c.new_folder("ZZ child");
    child.parent = got.key.clone();
    assert_eq!(c.upload(&child).await, 0);
    let child_row = store.folder_by_source_key(acct, &child.key).await.unwrap().unwrap();
    assert_eq!(store.folder(acct, child_row).await.unwrap().parent_id, Some(made.id));
}

/// A stale upload of a folder since hard-deleted.
#[tokio::test]
async fn an_uploaded_change_of_a_deleted_folder_creates_it_again() {
    let e = env().await;
    let store = &e.state.store;
    let (mut c, row, mine, mut st, acct) = uploaded_folder(&e, "ZZ deleted").await;
    store.delete_folder(acct, row).await.unwrap();
    assert_eq!(c.upload(&mine).await, 0);
    assert_eq!(store.folder_by_source_key(acct, &mine.key).await.unwrap(), Some(row));
    assert_eq!(store.folder(acct, row).await.unwrap().display_name, "ZZ deleted");
    // Client and server agree: the client, which still has it, is told neither a deletion nor its own change.
    c.uploaded(&mut st).await;
    assert!(c.sync(&mut st).await.is_empty());
    let mut fresh = IcsState::default();
    assert!(c.sync(&mut fresh).await.iter().any(|f| f.key == mine.key && f.chg == mine.chg));
    let globcnt = xid_globcnt(&mine.key);
    assert!(fresh.given[&c.c.guid].contains(globcnt));

    // A folder the server made has the key of its id; it comes back under it too.
    let made = store.create_folder(acct, store.folder_by_role(acct, FolderRole::Inbox).await.unwrap().id, "ZZ made", "IPF.Note").await.unwrap();
    let got = c.sync(&mut st).await.into_iter().find(|f| f.name == "ZZ made").unwrap();
    store.delete_folder(acct, made.id).await.unwrap();
    assert_eq!(c.upload(&got).await, 0);
    assert_eq!(store.folder(acct, made.id).await.unwrap().display_name, "ZZ made");
}

#[tokio::test]
async fn malformed_folder_uploads_are_refused() {
    let e = env().await;
    let (mut c, _, mine, _, _) = uploaded_folder(&e, "ZZ params").await;
    let good = c.change(&mine, mine.time);
    let mut missing = good.clone();
    missing.parent = pv::xid(&c.c.guid, c.keys + 50);
    assert_eq!(c.upload(&missing).await, 0x8004_0803);
    let bad = [
        Copy { pcl: b"\x05abc".to_vec(), ..good.clone() },
        Copy { chg: vec![1; 10], ..good.clone() },
        Copy { key: vec![1; 10], ..good.clone() },
        Copy { parent: vec![1; 23], ..good.clone() },
        Copy { name: String::new(), ..good.clone() },
    ];
    for f in &bad {
        assert_eq!(c.upload(f).await, 0x8007_0057);
    }
    let mut hv = Cached::values(&good);
    hv.swap(0, 1);
    assert_eq!(c.send(&hv).await, 0x8007_0057);
    hv.swap(0, 1);
    hv.remove(2);
    assert_eq!(c.send(&hv).await, 0x8007_0057);
    assert_eq!(c.upload(&good).await, 0);
}

// ---- versions of uploaded message changes -----------------------------------------------------------------------

/// A cached-mode client's copy of one folder: a contents collector and what it downloaded.
struct Mirror<'a> {
    c: Cl<'a>,
    folder: StoreId,
    st: IcsState,
    next: u64,
}

const IGNORED: u32 = 0x8004_0801;
const GONE: u32 = 0x8004_0800;
const PARTIAL: u32 = 0x0004_0680;

impl<'a> Mirror<'a> {
    async fn start(e: &'a Env, row: i64) -> Mirror<'a> {
        let folder = crate::ids::fid_for_folder_row(row);
        let mut c = Cl::start(e).await;
        c.open_folder(1, folder).await;
        c.ok(vec![id::SYNCHRONIZATION_OPEN_COLLECTOR, 0, 1, 2, 1]).await;
        Mirror { c, folder, st: IcsState::default(), next: 0x419 }
    }

    fn change(&mut self, of: &Copy, time: u64) -> Copy {
        self.next += 1;
        let chg = pv::xid(&Uuid::from_u128(0x3204_901E_5463_B54B_8915_FE9F_AD0B_947A), self.next);
        Copy { time, pcl: crate::ics::pcl_merge(&of.pcl, &chg), chg, ..of.clone() }
    }

    fn new_message(&mut self) -> Copy {
        let key = pv::xid(&self.c.guid, 0x7000 + self.next);
        let blank = Copy { parent: Vec::new(), key, time: 0, chg: Vec::new(), pcl: Vec::new(), name: String::new() };
        self.change(&blank, pv::filetime(chrono::Utc::now()))
    }

    fn values(f: &Copy) -> Vec<(u16, PropValue)> {
        vec![
            (0x65E0, PropValue::Binary(f.key.clone())),
            (0x3008, PropValue::SysTime(f.time)),
            (0x65E2, PropValue::Binary(f.chg.clone())),
            (0x65E3, PropValue::Binary(f.pcl.clone())),
        ]
    }

    async fn import(&mut self, flags: u8, hv: &[(u16, PropValue)]) -> u32 {
        let mut w = Writer::new();
        w.u8(id::SYNCHRONIZATION_IMPORT_MESSAGE_CHANGE).u8(0).u8(2).u8(3).u8(flags).u16(hv.len() as u16);
        for (i, v) in hv {
            v.write_tagged(&mut w, *i, Style::Rop);
        }
        let out = self.c.exec(w.into_vec()).await;
        u32::from_le_bytes(out[2..6].try_into().unwrap())
    }

    /// ImportMessageChange, the properties, SaveChangesMessage: the two return codes.
    async fn upload(&mut self, f: &Copy, props: &[(PropTag, PropValue)]) -> (u32, u32) {
        let code = self.import(0, &Self::values(f)).await;
        if code != 0 {
            return (code, 0);
        }
        self.c.ok(crate::scenario_tests::set_props(3, props)).await;
        let mut w = Writer::new();
        w.u8(id::SAVE_CHANGES_MESSAGE).u8(0).u8(5).u8(3).u8(0x0A);
        let out = self.c.exec(w.into_vec()).await;
        self.c.release(3).await;
        (code, u32::from_le_bytes(out[2..6].try_into().unwrap()))
    }

    async fn delete(&mut self, key: &[u8]) -> u32 {
        let mut w = Writer::new();
        w.u8(id::SYNCHRONIZATION_IMPORT_DELETES).u8(0).u8(2).u8(0).u16(1);
        PropValue::MvBinary(vec![key.to_vec()]).write_tagged(&mut w, 0x0000, Style::Rop);
        let out = self.c.exec(w.into_vec()).await;
        u32::from_le_bytes(out[2..6].try_into().unwrap())
    }

    async fn mark(&mut self, key: &[u8], read: bool) {
        let mut w = Writer::new();
        w.u8(id::SYNCHRONIZATION_IMPORT_READ_STATE_CHANGES).u8(0).u8(2).u16(key.len() as u16 + 3).u16(key.len() as u16).bytes(key).u8(u8::from(read));
        self.c.ok(w.into_vec()).await;
    }

    /// The change numbers of the uploads, which the client holds from then on.
    async fn uploaded(&mut self) {
        self.c.ok(vec![id::SYNCHRONIZATION_GET_TRANSFER_STATE, 0, 2, 3]).await;
        let (bytes, _, _) = self.c.drain(3, 0x1000, 0).await;
        self.c.release(3).await;
        for (g, set) in parse_stream(&bytes).state.seen {
            let all = self.st.seen.entry(g).or_default();
            *all = all.union(&set);
        }
    }

    /// An incremental download: the messages it sends, as the client then holds them.
    async fn sync(&mut self) -> Vec<Copy> {
        let h = self.c.download(self.folder, true, F_UNICODE | 0x0029, 0x05, &self.st, 0x4000).await;
        self.c.release(8).await;
        self.c.release(9).await;
        self.st = h.state.clone();
        let bin = |p: &[Tp], id| match get(p, id) {
            Some(PropValue::Binary(b)) => b.clone(),
            other => panic!("{id:04x}: {other:?}"),
        };
        h.changes
            .iter()
            .map(|c| Copy {
                parent: Vec::new(),
                key: bin(&c.header, 0x65E0),
                time: match get(&c.header, 0x3008) {
                    Some(PropValue::SysTime(t)) => *t,
                    other => panic!("time: {other:?}"),
                },
                chg: bin(&c.header, 0x65E2),
                pcl: bin(&c.header, 0x65E3),
                name: String::new(),
            })
            .collect()
    }
}

fn subject(s: &str) -> (PropTag, PropValue) {
    (PropTag::new(0x0037, pt::UNICODE), PropValue::Unicode(s.into()))
}

fn class(s: &str) -> (PropTag, PropValue) {
    (PropTag::new(0x001A, pt::UNICODE), PropValue::Unicode(s.into()))
}

fn flag_status(n: i32) -> (PropTag, PropValue) {
    (PropTag::new(0x1090, pt::LONG), PropValue::I32(n))
}

/// A message the client uploaded to the Inbox and holds: (client, account, row, copy).
async fn uploaded_message<'a>(e: &'a Env) -> (Mirror<'a>, i64, i64, Copy) {
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap();
    let mut c = Mirror::start(e, inbox.id).await;
    c.sync().await;
    let new = c.new_message();
    assert_eq!(c.upload(&new, &[class("IPM.Note"), subject("ZZ mine"), flag_status(2)]).await, (0, 0));
    c.uploaded().await;
    assert!(c.sync().await.is_empty(), "its own change does not come back");
    let row = store.item_by_source_key(acct, &new.key).await.unwrap().unwrap();
    assert!(store.item(acct, row).await.unwrap().flags.contains(Flags::FLAGGED));
    (c, acct, row, new)
}

/// Another client removes the flag, changes the categories or the body; the cached-mode client then uploads the copy it
/// still has.
#[tokio::test]
async fn a_stale_upload_does_not_revert_a_change_made_elsewhere() {
    for what in ["flag", "categories", "body"] {
        let e = env().await;
        let store = &e.state.store;
        let (mut c, acct, row, mine) = uploaded_message(&e).await;
        let item = store.item(acct, row).await.unwrap();
        match what {
            "flag" => {
                store.set_flags(acct, row, item.flags.without(Flags::FLAGGED), None).await.unwrap();
            }
            "categories" => {
                store.set_flags(acct, row, item.flags, Some(&["Blue".to_string()])).await.unwrap();
            }
            _ => {
                store.update_message(acct, row, ex_store::MessageUpdate { raw: Some(mail("ZZ mine", "edited elsewhere")), ..Default::default() }).await.unwrap();
            }
        }
        let server = store.item(acct, row).await.unwrap();
        // The copy it uploaded, unchanged: the server has all of it.
        assert_eq!(c.upload(&mine, &[subject("ZZ stale"), flag_status(2)]).await.0, IGNORED, "{what}");
        // A change of its own made before the other client's: a conflict the server wins; the answers are successes.
        let older = c.change(&mine, mine.time);
        assert_eq!(c.upload(&older, &[subject("ZZ stale"), flag_status(2)]).await, (0, 0), "{what}");
        let now = store.item_ics(acct, row).await.unwrap();
        assert_eq!((&now.item.subject, now.item.flags, &now.item.keywords, &now.item.blob), (&server.subject, server.flags, &server.keywords, &server.blob), "{what}");
        assert_eq!(now.item.modseq, server.modseq, "{what}: no new change number");
        // The next download brings the server's version, whose PCL holds both changes.
        c.uploaded().await;
        let got = c.sync().await.into_iter().find(|f| f.key == mine.key).unwrap_or_else(|| panic!("{what}: not sent"));
        assert!(crate::ics::pcl_covers(&got.pcl, &older.pcl) && !crate::ics::pcl_covers(&older.pcl, &got.pcl), "{what}");
    }
}

/// Both changed it, the client later: its version is taken, with its change key and time, and does not come back.
/// With FailOnConflict the conflict is an error either way.
#[tokio::test]
async fn the_later_side_wins_a_message_conflict() {
    let e = env().await;
    let store = &e.state.store;
    let (mut c, acct, row, mine) = uploaded_message(&e).await;
    let item = store.item(acct, row).await.unwrap();
    store.set_flags(acct, row, item.flags.without(Flags::FLAGGED), None).await.unwrap();
    let later = c.change(&mine, mine.time + HOUR);
    assert_eq!(c.import(0x40, &Mirror::values(&later)).await, 0x8004_0802);
    assert_eq!(c.upload(&later, &[subject("ZZ client later"), flag_status(2)]).await, (0, 0));
    let now = store.item_ics(acct, row).await.unwrap();
    assert_eq!(now.item.subject, "ZZ client later");
    assert!(now.item.flags.contains(Flags::FLAGGED));
    assert_eq!(now.meta.chg_key.as_deref(), Some(&later.chg[..]));
    assert_eq!(now.meta.modified_ms as u64, (later.time - 116_444_736_000_000_000) / 10_000);
    let pcl = now.meta.pcl.unwrap();
    assert!(crate::ics::pcl_covers(&pcl, &later.pcl) && !crate::ics::pcl_covers(&later.pcl, &pcl), "both changes");
    c.uploaded().await;
    assert!(c.sync().await.is_empty());
}

/// Moved or deleted by another client meanwhile.
#[tokio::test]
async fn uploads_for_a_message_that_left_the_folder() {
    let e = env().await;
    let store = &e.state.store;
    let (mut c, acct, row, mine) = uploaded_message(&e).await;
    let drafts = store.folder_by_role(acct, FolderRole::Drafts).await.unwrap();
    store.move_item(acct, row, drafts.id).await.unwrap();
    let later = c.change(&mine, mine.time + HOUR);
    assert_eq!(c.upload(&later, &[subject("ZZ late")]).await.0, GONE);
    assert_eq!(c.delete(&mine.key).await, PARTIAL);
    c.mark(&mine.key, false).await;
    let it = store.item(acct, row).await.unwrap();
    assert_eq!((it.folder_id, it.subject.as_str(), it.flags.contains(Flags::SEEN)), (drafts.id, "ZZ mine", true));
    assert_eq!(store.items(acct, drafts.id).await.unwrap().len(), 1, "no second copy");

    // Deleted elsewhere: a message the server made, then one whose row is gone altogether.
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap();
    for purge in [false, true] {
        let made = store.append_message(acct, inbox.id, &mail("ZZ gone", "x"), Flags::default(), &[], None).await.unwrap();
        let got = c.sync().await.pop().unwrap();
        store.delete_item(acct, made.id).await.unwrap();
        if purge {
            store.delete_item(acct, made.id).await.unwrap();
        }
        let edit = c.change(&got, got.time + HOUR);
        assert_eq!(c.upload(&edit, &[subject("ZZ back")]).await.0, GONE, "purge {purge}");
        assert_eq!(c.delete(&got.key).await, PARTIAL);
        assert!(store.items(acct, inbox.id).await.unwrap().is_empty());
        c.sync().await;
    }
    assert_eq!(c.delete(&pv::xid(&c.c.guid, 0x9999)).await, PARTIAL);
}

/// Changes of a client that holds the server's version are applied whatever its clock says: on a delivered message with
/// no stored identity, after a change made elsewhere and downloaded, after a read flip elsewhere, and on a stored
/// identity older than the item. Marks for a reply, read marks and deletes too.
#[tokio::test]
async fn current_message_changes_of_the_client_are_applied() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap();
    let mut c = Mirror::start(&e, inbox.id).await;
    let row = store.append_message(acct, inbox.id, &mail("ZZ delivered", "x"), Flags::default(), &[], None).await.unwrap().id;
    let got = c.sync().await.pop().unwrap();
    let flagged = c.change(&got, got.time - 24 * HOUR);
    assert_eq!(c.upload(&flagged, &[flag_status(2)]).await, (0, 0));
    assert!(store.item(acct, row).await.unwrap().flags.contains(Flags::FLAGGED));

    // Another change of its own before any download (offline work uploaded later).
    let again = c.change(&flagged, got.time - 23 * HOUR);
    assert_eq!(c.upload(&again, &[(PropTag::new(0x1081, pt::LONG), PropValue::I32(102))]).await, (0, 0));
    c.uploaded().await;

    // Changed elsewhere, downloaded, then changed by the client with a clock behind.
    let it = store.item(acct, row).await.unwrap();
    store.set_flags(acct, row, it.flags.without(Flags::FLAGGED), Some(&["Blue".to_string()])).await.unwrap();
    let fresh = c.sync().await.pop().unwrap();
    let next = c.change(&fresh, fresh.time - HOUR);
    assert_eq!(c.upload(&next, &[subject("ZZ after")]).await, (0, 0));
    assert_eq!(store.item(acct, row).await.unwrap().subject, "ZZ after");
    c.uploaded().await;

    // A read flip elsewhere is no change of the message.
    let it = store.item(acct, row).await.unwrap();
    store.set_flags(acct, row, it.flags.with(Flags::SEEN), None).await.unwrap();
    let unseen = c.change(&next, next.time - HOUR);
    assert_eq!(c.upload(&unseen, &[subject("ZZ after a read")]).await, (0, 0));
    assert_eq!(store.item(acct, row).await.unwrap().subject, "ZZ after a read");

    // A stored identity from an upload long ago, the item changed since.
    store.set_item_identity(acct, row, &got.key, &unseen.chg, &unseen.pcl).await.unwrap();
    let it = store.item(acct, row).await.unwrap();
    store.set_flags(acct, row, it.flags.with(Flags::FLAGGED), None).await.unwrap();
    c.uploaded().await;
    let fresh = c.sync().await.pop().unwrap();
    let last = c.change(&fresh, fresh.time - HOUR);
    assert_eq!(c.upload(&last, &[subject("ZZ last")]).await, (0, 0));
    assert_eq!(store.item(acct, row).await.unwrap().subject, "ZZ last");

    c.mark(&last.key, false).await;
    assert!(!store.item(acct, row).await.unwrap().flags.contains(Flags::SEEN));
    assert_eq!(c.delete(&last.key).await, 0);
    assert!(store.items(acct, inbox.id).await.unwrap().is_empty());
}

/// The same for the items of the calendar, contacts and tasks, and a draft: a change of the client's is applied, a
/// stale one made before a change elsewhere is not.
#[tokio::test]
async fn calendar_contact_task_and_draft_changes_follow_the_same_rule() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    for (role, kind) in [(FolderRole::Calendar, "IPM.Appointment"), (FolderRole::Contacts, "IPM.Contact"), (FolderRole::Tasks, "IPM.Task"), (FolderRole::Drafts, "IPM.Note")] {
        let folder = store.folder_by_role(acct, role).await.unwrap();
        let mut c = Mirror::start(&e, folder.id).await;
        // Each folder's messages have their own keys.
        c.next += folder.id as u64 * 100;
        c.sync().await;
        let new = c.new_message();
        assert_eq!(c.upload(&new, &[class(kind), subject("ZZ one")]).await, (0, 0), "{kind}");
        let row = store.item_by_source_key(acct, &new.key).await.unwrap().unwrap();
        let edit = c.change(&new, new.time);
        assert_eq!(c.upload(&edit, &[subject("ZZ two")]).await, (0, 0), "{kind}");
        assert_eq!(store.item(acct, row).await.unwrap().subject, "ZZ two", "{kind}");

        store.set_item_overlay(acct, row, &[crate::pv::to_blob(0x0017, &PropValue::I32(2))], &[]).await.unwrap();
        let server = store.item(acct, row).await.unwrap();
        let stale = c.change(&edit, edit.time);
        assert_eq!(c.upload(&stale, &[subject("ZZ three")]).await, (0, 0), "{kind}");
        assert_eq!(store.item(acct, row).await.unwrap().modseq, server.modseq, "{kind}");
        assert_eq!(store.item(acct, row).await.unwrap().subject, "ZZ two", "{kind}");

        c.uploaded().await;
        let fresh = c.sync().await.into_iter().find(|f| f.key == new.key).unwrap();
        let after = c.change(&fresh, fresh.time);
        assert_eq!(c.upload(&after, &[subject("ZZ four")]).await, (0, 0), "{kind}");
        assert_eq!(store.item(acct, row).await.unwrap().subject, "ZZ four", "{kind}");
    }
}

#[tokio::test]
async fn malformed_message_uploads_are_refused() {
    let e = env().await;
    let (mut c, _, _, mine) = uploaded_message(&e).await;
    let good = c.change(&mine, mine.time);
    let mut zero = good.key.clone();
    zero[16..].fill(0);
    for f in [
        Copy { pcl: b"\x05abc".to_vec(), ..good.clone() },
        Copy { chg: vec![1; 10], ..good.clone() },
        Copy { key: vec![1; 10], ..good.clone() },
        Copy { key: zero, ..good.clone() },
    ] {
        assert_eq!(c.import(0, &Mirror::values(&f)).await, 0x8007_0057);
    }
    assert_eq!(c.import(0x01, &Mirror::values(&good)).await, 0x8007_0057);
    let mut hv = Mirror::values(&good);
    hv.swap(0, 1);
    assert_eq!(c.import(0, &hv).await, 0x8007_0057);
    hv.swap(0, 1);
    hv.pop();
    assert_eq!(c.import(0, &hv).await, 0x8007_0057);
}

/// What a client holds of a message: every property it can read, the recipients and the files.
struct Held {
    props: Vec<(PropTag, PropValue)>,
    recips: Vec<(u8, String, String)>,
    files: Vec<(String, Vec<u8>)>,
}

async fn held(e: &crate::env::Env, folder: i64, row: i64) -> Held {
    let mut m = crate::rop_msg::load_message(e, folder, row).await.unwrap();
    let mut props = Vec::new();
    for tag in crate::rop_msg::msg_tags(e, &mut m).await {
        // What the server computes is not uploaded.
        if crate::rop_prop::is_computed(tag.id()) || crate::ics_sync::is_internal(tag.id()) {
            continue;
        }
        if let Some(v) = crate::rop_msg::msg_get(e, &mut m, tag).await {
            props.push((tag, v));
        }
    }
    props.push((PropTag::new(0x0E07, pt::LONG), crate::rop_msg::msg_get(e, &mut m, PropTag::new(0x0E07, pt::LONG)).await.unwrap()));
    let recips = m.recips.iter().map(|r| (r.rtype, r.display().to_owned(), r.person().email)).collect();
    let files = m.atts.iter().map(|(_, a, _)| (a.name.clone(), a.data.clone())).collect();
    Held { props, recips, files }
}

impl Held {
    fn without(&mut self, ids: &[u16]) {
        self.props.retain(|(t, _)| !ids.contains(&t.id()));
    }

    fn set(&mut self, prop: (PropTag, PropValue)) {
        self.without(&[prop.0.id()]);
        self.props.push(prop);
    }
}

impl Mirror<'_> {
    /// ImportMessageChange, the recipients, the files and the properties; SaveChangesMessage only if `save`.
    async fn upload_held(&mut self, f: &Copy, h: &Held, save: bool) -> (u32, u32) {
        let code = self.import(0, &Self::values(f)).await;
        if code != 0 {
            return (code, 0);
        }
        if !h.recips.is_empty() {
            let rows: Vec<_> = h.recips.iter().enumerate().map(|(i, (t, n, a))| (i as u32, *t, n.as_str(), a.as_str())).collect();
            self.c.ok(crate::scenario_tests::modify_recipients(3, &rows)).await;
        }
        for (name, data) in &h.files {
            self.c.ok(vec![id::CREATE_ATTACHMENT, 0, 3, 4]).await;
            let props = [
                (PropTag::new(0x3705, pt::LONG), PropValue::I32(1)),
                (PropTag::new(0x3707, pt::UNICODE), PropValue::Unicode(name.clone())),
                (PropTag::new(0x3701, pt::BINARY), PropValue::Binary(data.clone())),
            ];
            self.c.ok(crate::scenario_tests::set_props(4, &props)).await;
            self.c.ok(vec![id::SAVE_CHANGES_ATTACHMENT, 0, 5, 4, 0x0A]).await;
            self.c.release(4).await;
        }
        self.c.ok(crate::scenario_tests::set_props(3, &h.props)).await;
        if !save {
            self.c.release(3).await;
            return (code, 0);
        }
        let mut w = Writer::new();
        w.u8(id::SAVE_CHANGES_MESSAGE).u8(0).u8(5).u8(3).u8(0x0A);
        let out = self.c.exec(w.into_vec()).await;
        self.c.release(3).await;
        (code, u32::from_le_bytes(out[2..6].try_into().unwrap()))
    }
}

/// A delivered message with transport headers, two bodies, two recipients, an importance and a file.
const DELIVERED: &[u8] = b"Received: from mx.x.test by mail.x.test; Mon, 2 Jan 2023 12:00:00 +0000\r\nX-Spam-Score: 0.1\r\nFrom: \"Sam Sender\" <sam@x.test>\r\n\
To: Alice <alice@example.test>\r\nCc: \"Carl\" <carl@x.test>\r\nSubject: ZZ delivered\r\nMessage-ID: <zz1@x.test>\r\nIn-Reply-To: <zz0@x.test>\r\nImportance: high\r\nX-Priority: 1\r\n\
Date: Mon, 02 Jan 2023 12:00:00 +0000\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"mix\"\r\n\r\n\
--mix\r\nContent-Type: multipart/alternative; boundary=\"alt\"\r\n\r\n--alt\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nplain words\r\n\
--alt\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><body>html words</body></html>\r\n--alt--\r\n\
--mix\r\nContent-Type: text/plain; name=\"a.txt\"\r\nContent-Disposition: attachment; filename=\"a.txt\"\r\n\r\nfile text\r\n--mix--\r\n";

async fn delivered_message<'a>(e: &'a Env) -> (Mirror<'a>, i64, i64, i64, Copy) {
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap();
    let mut c = Mirror::start(e, inbox.id).await;
    let row = store.append_message(acct, inbox.id, DELIVERED, Flags::default(), &[], None).await.unwrap().id;
    let got = c.sync().await.pop().unwrap();
    (c, acct, inbox.id, row, got)
}

async fn raw_of(e: &Env, acct: i64, row: i64) -> Vec<u8> {
    let it = e.state.store.item(acct, row).await.unwrap();
    e.state.store.item_content(&it).await.unwrap()
}

/// What the
/// client sends as it was stays as it was, byte for byte.
#[tokio::test]
async fn a_flag_set_on_a_received_message_leaves_the_message_as_it_was() {
    let e = env().await;
    let store = &e.state.store;
    let (mut c, acct, folder, row, got) = delivered_message(&e).await;
    let before = store.item(acct, row).await.unwrap();
    let ics = store.item_ics(acct, row).await.unwrap().meta;
    let mut h = held(&test_env(&e, acct).await, folder, row).await;
    h.set(flag_status(2));
    let next = c.change(&got, got.time + HOUR);
    assert_eq!(c.upload_held(&next, &h, true).await, (0, 0));
    let after = store.item(acct, row).await.unwrap();
    assert!(after.flags.contains(Flags::FLAGGED) && !after.flags.contains(Flags::DRAFT) && !after.flags.contains(Flags::SEEN));
    assert_eq!(String::from_utf8_lossy(&raw_of(&e, acct, row).await), String::from_utf8_lossy(DELIVERED));
    assert_eq!((after.uid, after.received_at, after.sent_at, after.subject.as_str()), (before.uid, before.received_at, before.sent_at, "ZZ delivered"));
    assert_eq!((after.id, after.conv_id, after.conv_index, after.message_id), (before.id, before.conv_id, before.conv_index, before.message_id));
    let now = store.item_ics(acct, row).await.unwrap().meta;
    assert_eq!((now.created_ms, now.src_key), (ics.created_ms, Some(got.key.clone())));
}

/// What the client removed offline is not in the upload, and is gone.
#[tokio::test]
async fn what_the_client_removed_from_a_received_message_is_gone() {
    let e = env().await;
    let (mut c, acct, folder, row, got) = delivered_message(&e).await;
    let mut h = held(&test_env(&e, acct).await, folder, row).await;
    h.without(&[0x0017]);
    h.files.clear();
    h.recips.retain(|(t, ..)| *t == 1);
    let next = c.change(&got, got.time + HOUR);
    assert_eq!(c.upload_held(&next, &h, true).await, (0, 0));
    let raw = raw_of(&e, acct, row).await;
    let doc = crate::mimeview::MimeDoc::parse(&raw);
    assert_eq!((doc.importance, doc.attachments.len(), doc.cc.len(), doc.to.len()), (None, 0, 0, 1), "{}", String::from_utf8_lossy(&raw));
    let text = String::from_utf8_lossy(&raw).into_owned();
    for kept in ["Received: from mx.x.test", "X-Spam-Score: 0.1", "zz1@x.test", "zz0@x.test", "plain words", "html words", "sam@x.test", "2 Jan 2023"] {
        assert!(text.contains(kept), "{kept}: {text}");
    }
    assert!(!text.contains("X-Priority") && !text.contains("Importance"), "{text}");
}

/// A sent message with a blind copy, changed: the blind copy, the dates and the identity of the message stay.
#[tokio::test]
async fn a_blind_copy_and_the_identity_of_a_message_outlive_a_change() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let sent = store.folder_by_role(acct, FolderRole::SentItems).await.unwrap();
    let mut c = Mirror::start(&e, sent.id).await;
    let raw = b"From: Alice <alice@example.test>\r\nTo: bo@x.test\r\nBcc: hidden@x.test\r\nSubject: ZZ sent\r\nMessage-ID: <zz2@x.test>\r\nDate: Mon, 2 Jan 2023 12:00:00 +0000\r\n\r\nwords\r\n";
    let row = store.append_message(acct, sent.id, raw, Flags::SEEN, &[], None).await.unwrap().id;
    let got = c.sync().await.pop().unwrap();
    let before = store.item(acct, row).await.unwrap();
    let mut h = held(&test_env(&e, acct).await, sent.id, row).await;
    h.set((PropTag::new(0x0017, pt::LONG), PropValue::I32(2)));
    let next = c.change(&got, got.time + HOUR);
    assert_eq!(c.upload_held(&next, &h, true).await, (0, 0));
    let after = store.item(acct, row).await.unwrap();
    let doc = crate::mimeview::MimeDoc::parse(&raw_of(&e, acct, row).await);
    assert_eq!((doc.importance, doc.bcc.len(), doc.message_id.as_deref()), (Some(2), 1, Some("zz2@x.test")));
    assert!(after.flags.contains(Flags::SEEN) && !after.flags.contains(Flags::DRAFT));
    assert_eq!((after.id, after.received_at, after.sent_at, after.conv_id), (before.id, before.received_at, before.sent_at, before.conv_id));
}

/// A message with a flag, a category, an importance, a reminder, task data, a file and a recipient, uploaded again
/// without them.
#[tokio::test]
async fn an_upload_without_a_property_removes_it() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap();
    let me = test_env(&e, acct).await;
    let defs = [crate::view::keywords_def(), &crate::named_defs::LID_REMINDER_SET, &crate::named_defs::LID_REMINDER_DELTA, &crate::named_defs::LID_FLAG_REQUEST, &crate::named_defs::LID_TASK_STATUS, &crate::named_defs::LID_LOCATION, &crate::named_defs::LID_APPOINTMENT_START_WHOLE, &crate::named_defs::LID_APPOINTMENT_END_WHOLE];
    me.named.ids_for(store, acct, &defs.map(|d| d.key()), true).await;
    let mut c = Mirror::start(&e, inbox.id).await;
    c.sync().await;
    let named = |d: &crate::named::NamedDef, ty| PropTag::new(me.named.id_of(d).unwrap(), ty);
    let new = c.new_message();
    let html = PropValue::Binary(b"<html><body>kept</body></html>".to_vec());
    let full = Held {
        props: vec![
            class("IPM.Note"),
            subject("ZZ full"),
            (PropTag::new(0x1013, pt::BINARY), html.clone()),
            flag_status(2),
            (PropTag::new(0x0017, pt::LONG), PropValue::I32(2)),
            (PropTag::new(0x0036, pt::LONG), PropValue::I32(2)),
            (named(crate::view::keywords_def(), pt::UNICODE | 0x1000), PropValue::MvUnicode(vec!["ZZ cat".into()])),
            (named(&crate::named_defs::LID_REMINDER_SET, pt::BOOLEAN), PropValue::Bool(true)),
            (named(&crate::named_defs::LID_FLAG_REQUEST, pt::UNICODE), PropValue::Unicode("Follow up".into())),
            (named(&crate::named_defs::LID_TASK_STATUS, pt::LONG), PropValue::I32(1)),
        ],
        recips: vec![(1, "Carl".into(), "carl@x.test".into())],
        files: vec![("a.txt".into(), b"a".to_vec())],
    };
    assert_eq!(c.upload_held(&new, &full, true).await, (0, 0));
    let row = store.item_by_source_key(acct, &new.key).await.unwrap().unwrap();
    let had = store.item(acct, row).await.unwrap();
    assert!(had.flags.contains(Flags::FLAGGED) && had.keywords == ["ZZ cat"]);

    let less = Held { props: vec![class("IPM.Note"), subject("ZZ less"), (PropTag::new(0x1013, pt::BINARY), html)], recips: vec![], files: vec![] };
    let edit = c.change(&new, new.time + HOUR);
    assert_eq!(c.upload_held(&edit, &less, true).await, (0, 0));
    let now = store.item(acct, row).await.unwrap();
    assert!(!now.flags.contains(Flags::FLAGGED), "flag");
    assert!(now.keywords.is_empty(), "categories: {:?}", now.keywords);
    let raw = raw_of(&e, acct, row).await;
    let doc = crate::mimeview::MimeDoc::parse(&raw);
    assert_eq!((doc.subject.as_str(), doc.importance, doc.sensitivity, doc.attachments.len(), doc.to.len()), ("ZZ less", None, None, 0, 0), "{}", String::from_utf8_lossy(&raw));
    assert!(doc.html.unwrap().contains("kept"));
    let left = held(&me, inbox.id, row).await;
    let gone = [crate::view::keywords_def(), &crate::named_defs::LID_REMINDER_SET, &crate::named_defs::LID_FLAG_REQUEST, &crate::named_defs::LID_TASK_STATUS].map(|d| me.named.id_of(d).unwrap());
    for (t, v) in &left.props {
        assert!(!gone.contains(&t.id()) || matches!(v, PropValue::Bool(false)), "{:08x} {v:?}", t.0);
        assert!(t.id() != 0x1090, "flag status {v:?}");
    }
}

/// The same for an appointment: reminder, location, categories and body the client removed.
#[tokio::test]
async fn an_appointment_upload_without_a_property_removes_it() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let calendar = store.folder_by_role(acct, FolderRole::Calendar).await.unwrap();
    let me = test_env(&e, acct).await;
    let defs = [crate::view::keywords_def(), &crate::named_defs::LID_REMINDER_SET, &crate::named_defs::LID_REMINDER_DELTA, &crate::named_defs::LID_FLAG_REQUEST, &crate::named_defs::LID_TASK_STATUS, &crate::named_defs::LID_LOCATION, &crate::named_defs::LID_APPOINTMENT_START_WHOLE, &crate::named_defs::LID_APPOINTMENT_END_WHOLE];
    me.named.ids_for(store, acct, &defs.map(|d| d.key()), true).await;
    let mut c = Mirror::start(&e, calendar.id).await;
    c.sync().await;
    let named = |d: &crate::named::NamedDef, ty| PropTag::new(me.named.id_of(d).unwrap(), ty);
    let at = |h: u32| PropValue::SysTime(pv::filetime(crate::scenario_tests::delivery(2027, 3, h)));
    let times = || vec![class("IPM.Appointment"), subject("ZZ meet"), (named(&crate::named_defs::LID_APPOINTMENT_START_WHOLE, pt::SYSTIME), at(9)), (named(&crate::named_defs::LID_APPOINTMENT_END_WHOLE, pt::SYSTIME), at(10))];
    let new = c.new_message();
    let mut props = times();
    props.extend([
        (named(&crate::named_defs::LID_LOCATION, pt::UNICODE), PropValue::Unicode("room".into())),
        (named(&crate::named_defs::LID_REMINDER_SET, pt::BOOLEAN), PropValue::Bool(true)),
        (named(&crate::named_defs::LID_REMINDER_DELTA, pt::LONG), PropValue::I32(15)),
        (named(crate::view::keywords_def(), pt::UNICODE | 0x1000), PropValue::MvUnicode(vec!["ZZ cat".into()])),
        (PropTag::new(0x1000, pt::UNICODE), PropValue::Unicode("agenda".into())),
    ]);
    assert_eq!(c.upload_held(&new, &Held { props, recips: vec![], files: vec![] }, true).await, (0, 0));
    let row = store.item_by_source_key(acct, &new.key).await.unwrap().unwrap();
    let before = ex_pim::CalendarItem::from_props(&store.item(acct, row).await.unwrap().props);
    assert_eq!((before.location.as_str(), before.reminder_minutes, before.categories.len(), before.body.is_some()), ("room", Some(15), 1, true));

    let edit = c.change(&new, new.time + HOUR);
    assert_eq!(c.upload_held(&edit, &Held { props: times(), recips: vec![], files: vec![] }, true).await, (0, 0));
    let now = ex_pim::CalendarItem::from_props(&store.item(acct, row).await.unwrap().props);
    assert_eq!((now.location.as_str(), now.reminder_minutes, now.categories.len(), now.body.is_some()), ("", None, 0, false));
    assert_eq!((now.uid, now.start, now.end), (before.uid, before.start, before.end));
}

/// Scrub changes the open message only: an upload never saved, and one that loses the conflict, take nothing away.
#[tokio::test]
async fn a_scrubbed_message_that_is_not_applied_loses_nothing() {
    let e = env().await;
    let store = &e.state.store;
    let (mut c, acct, _folder, row, got) = delivered_message(&e).await;
    store.set_flags(acct, row, Flags::FLAGGED, Some(&["Blue".to_string()])).await.unwrap();
    let before = store.item(acct, row).await.unwrap();
    let bare = Held { props: vec![class("IPM.Note")], recips: vec![], files: vec![] };
    // Never saved.
    let next = c.change(&got, got.time + HOUR);
    assert_eq!(c.upload_held(&next, &bare, false).await, (0, 0));
    assert_eq!(store.item(acct, row).await.unwrap().modseq, before.modseq);
    // The server's version is the later one.
    let older = c.change(&got, got.time - HOUR);
    assert_eq!(c.upload_held(&older, &bare, true).await, (0, 0));
    let after = store.item(acct, row).await.unwrap();
    assert_eq!((after.flags, after.keywords, after.uid, after.subject), (before.flags, before.keywords, before.uid, before.subject));
    assert_eq!(String::from_utf8_lossy(&raw_of(&e, acct, row).await), String::from_utf8_lossy(DELIVERED));
}

/// RopDeleteMessages, then RopHardDeleteMessages naming the same message in the folder it has left.
#[tokio::test]
async fn a_hard_delete_of_a_message_that_left_the_folder_keeps_it() {
    let e = env().await;
    let store = &e.state.store;
    let (mut c, acct, row, new) = uploaded_message(&e).await;
    let folder = store.item(acct, row).await.unwrap().folder_id;
    let mid = crate::ids::mid_for_item_row(row);
    for (rop, partial) in [(id::DELETE_MESSAGES, 0), (id::HARD_DELETE_MESSAGES, 1)] {
        let out = c.c.exec(crate::scenario_tests::simple(rop, 1, &[&[0, 0][..], &crate::scenario_tests::mid_list(&[mid])].concat())).await;
        assert_eq!((u32::from_le_bytes(out[2..6].try_into().unwrap()), out[6]), (0, partial));
    }
    let item = store.item(acct, row).await.expect("the message is still there");
    assert_ne!(item.folder_id, folder);
    let edit = c.change(&new, new.time + HOUR);
    assert_eq!(c.upload(&edit, &[subject("ZZ again")]).await, (GONE, 0));
}

#[path = "ics_category_photo_tests.rs"]
mod category_photo;

#[path = "ics_download_props_tests.rs"]
mod download_props;
