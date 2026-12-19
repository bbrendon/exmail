//! Messages attached to a message by Outlook (attach method 5), over the open-message ROPs and a FastTransfer upload.

use crate::fx::{FxWriter, mk};
use crate::ids::fid_for_folder_row;
use crate::mimeview::MimeDoc;
use crate::named::NamedMap;
use crate::props::{PropTag, PropValue, pt};
use crate::ptags as t;
use crate::pv::filetime;
use crate::ropids as id;
use crate::scenario_tests::*;
use crate::tests::env;
use crate::wire::{Reader, Writer};
use chrono::{TimeZone, Utc};
use ex_store::FolderRole;

fn uni(id: u16, s: &str) -> (PropTag, PropValue) {
    (PropTag::new(id, pt::UNICODE), PropValue::Unicode(s.into()))
}

fn inner_props(subject: &str, html: &str) -> Vec<(PropTag, PropValue)> {
    vec![
        uni(0x001A, "IPM.Note"),
        uni(0x0037, subject),
        (PropTag::new(0x1013, pt::BINARY), PropValue::Binary(html.as_bytes().to_vec())),
        uni(0x0042, "Rene"),
        uni(0x0064, "SMTP"),
        uni(0x0065, "rene@remote.test"),
        uni(0x1035, "<inner@remote.test>"),
        (PropTag::new(0x0017, pt::LONG), PropValue::I32(2)),
        (PropTag::new(0x0039, pt::SYSTIME), PropValue::SysTime(filetime(Utc.with_ymd_and_hms(2026, 12, 1, 9, 30, 0).unwrap()))),
    ]
}

/// The attached message of `raw`: exactly one, not encoded.
fn attached(raw: &[u8]) -> Vec<u8> {
    let m = mail_parser::MessageParser::default().parse(raw).unwrap();
    let parts: Vec<_> = m.root().parts().filter(|p| p.is_message()).collect();
    assert_eq!(parts.len(), 1, "{}", String::from_utf8_lossy(raw));
    assert!(!String::from_utf8_lossy(parts[0].raw_headers()).to_ascii_lowercase().contains("base64"));
    parts[0].raw_body().to_vec()
}

fn check_inner(raw: &[u8], subject: &str, body: &str) -> MimeDoc {
    let d = MimeDoc::parse(raw);
    assert_eq!(d.subject, subject);
    assert!(d.html.as_deref().is_some_and(|h| h.contains(body)), "{:?}", d.html);
    assert_eq!(d.from.as_ref().map(|p| (p.name.as_str(), p.email.as_str())), Some(("Rene", "rene@remote.test")));
    assert_eq!(d.date, Some(Utc.with_ymd_and_hms(2026, 12, 1, 9, 30, 0).unwrap().timestamp()));
    assert_eq!((d.importance, d.message_id.as_deref()), (Some(2), Some("inner@remote.test")));
    d
}

/// The attachment went out without content.
#[tokio::test]
async fn a_message_attached_with_open_embedded_message_is_sent_with_its_content() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let drafts = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let mut ol = Ol::start(&e, ALICE).await;
    let attach = |msg: u8, att: u8, inner: u8| {
        let mut w = Writer::new();
        hdr(&mut w, id::CREATE_ATTACHMENT, msg, Some(att));
        let mut req = w.into_vec();
        req.extend(set_props(att, &[(PropTag::new(0x3705, pt::LONG), PropValue::I32(5)), uni(0x3001, "attached")]));
        let mut w = Writer::new();
        hdr(&mut w, id::OPEN_EMBEDDED_MESSAGE, att, Some(inner));
        w.u16(0x04E4).u8(2);
        req.extend(w.into_vec());
        req
    };
    let close = |msg: u8, att: u8, inner: u8| {
        let mut req = save_changes(inner, inner);
        let mut w = Writer::new();
        w.u8(id::SAVE_CHANGES_ATTACHMENT).u8(0).u8(att).u8(att).u8(0x0A);
        req.extend(w.into_vec());
        let _ = msg;
        req
    };
    let mut req = create_message(0, 1, fid_for_folder_row(drafts));
    req.extend(set_props(1, &[(t::MESSAGE_CLASS, PropValue::Unicode("IPM.Note".into())), (t::SUBJECT, PropValue::Unicode("outer".into())), (t::BODY, PropValue::Unicode("see attached".into()))]));
    req.extend(attach(1, 2, 3));
    req.extend(set_props(3, &inner_props("inner \u{e9}", "<html><body><b>first</b></body></html>")));
    req.extend(modify_recipients(3, &[(0, 1, "Bo", "bo@remote.test"), (1, 2, "Carol", "carol@remote.test")]));
    // A message attached to the attached message.
    req.extend(attach(3, 4, 5));
    req.extend(set_props(5, &inner_props("deepest", "<html><body><i>second</i></body></html>")));
    req.extend(close(3, 4, 5));
    req.extend(close(1, 2, 3));
    req.extend(save_changes(1, 1));
    ol.exec(req).await;
    let items = e.state.store.items(alice, drafts).await.unwrap();
    assert_eq!(items.len(), 1);
    let raw = e.state.store.item_content(&items[0]).await.unwrap();
    let inner = attached(&raw);
    let d = check_inner(&inner, "inner \u{e9}", "<b>first</b>");
    assert_eq!((d.to[0].email.as_str(), d.cc[0].email.as_str()), ("bo@remote.test", "carol@remote.test"));
    check_inner(&attached(&inner), "deepest", "<i>second</i>");

    // Opened again in the saved message and changed: what the client does not write stays.
    let mid = crate::ids::mid_for_item_row(items[0].id);
    let reopen = || {
        let mut req = open_message_mode(0, 1, fid_for_folder_row(drafts), mid, 1);
        let mut w = Writer::new();
        w.u8(id::OPEN_ATTACHMENT).u8(0).u8(1).u8(2).u8(1).u32(0);
        hdr(&mut w, id::OPEN_EMBEDDED_MESSAGE, 2, Some(3));
        w.u16(0x04E4).u8(1);
        req.extend(w.into_vec());
        req
    };
    let mut ol = Ol::start(&e, ALICE).await;
    let mut req = reopen();
    req.extend(set_props(3, &[uni(0x0037, "renamed")]));
    req.extend(close(1, 2, 3));
    // And once more before the message itself is saved.
    let mut w = Writer::new();
    hdr(&mut w, id::OPEN_EMBEDDED_MESSAGE, 2, Some(3));
    w.u16(0x04E4).u8(1);
    req.extend(w.into_vec());
    req.extend(set_props(3, &[(PropTag::new(0x0017, pt::LONG), PropValue::I32(2))]));
    req.extend(close(1, 2, 3));
    req.extend(save_changes(1, 1));
    ol.exec(req).await;
    let item = e.state.store.item(alice, items[0].id).await.unwrap();
    let raw = e.state.store.item_content(&item).await.unwrap();
    let inner = attached(&raw);
    let d = check_inner(&inner, "renamed", "<b>first</b>");
    assert_eq!((d.to[0].email.as_str(), d.cc[0].email.as_str()), ("bo@remote.test", "carol@remote.test"));
    check_inner(&attached(&inner), "deepest", "<i>second</i>");
}

#[tokio::test]
async fn an_uploaded_message_keeps_its_attached_messages_at_every_level() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let drafts = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let names = NamedMap::default();
    let mut w = FxWriter::new(true, 1252, false);
    let put = |w: &mut FxWriter, props: &[(PropTag, PropValue)]| props.iter().for_each(|(t, v)| w.prop(*t, v, &names));
    put(&mut w, &[uni(0x001A, "IPM.Note"), uni(0x0037, "outer"), uni(0x1000, "see attached")]);
    let open = |w: &mut FxWriter| {
        w.marker(mk::NEW_ATTACH);
        put(w, &[(PropTag::new(0x0E21, pt::LONG), PropValue::I32(0)), (PropTag::new(0x3705, pt::LONG), PropValue::I32(5))]);
        w.marker(mk::START_EMBED);
    };
    open(&mut w);
    put(&mut w, &inner_props("inner", "<html><body><b>first</b></body></html>"));
    open(&mut w);
    put(&mut w, &inner_props("deepest", "<html><body><i>second</i></body></html>"));
    // Far deeper than anything real: it must not harm the rest.
    for _ in 0..2000 {
        open(&mut w);
    }
    for _ in 0..2002 {
        w.marker(mk::END_EMBED);
        w.marker(mk::END_ATTACH);
    }
    w.marker(mk::NEW_ATTACH);
    put(&mut w, &[(PropTag::new(0x0E21, pt::LONG), PropValue::I32(1)), (PropTag::new(0x3705, pt::LONG), PropValue::I32(1)), uni(0x3707, "c.txt"), (PropTag::new(0x3701, pt::BINARY), PropValue::Binary(b"bytes".to_vec()))]);
    w.marker(mk::END_ATTACH);
    let stream: Vec<u8> = w.take().into_iter().flat_map(|a| a.data).collect();

    let mut ol = Ol::start(&e, ALICE).await;
    let mut req = create_message(0, 1, fid_for_folder_row(drafts));
    let mut c = Writer::new();
    hdr(&mut c, id::FAST_TRANSFER_DESTINATION_CONFIGURE, 1, Some(2));
    c.u8(1).u8(0);
    req.extend(c.into_vec());
    ol.exec(req).await;
    for piece in stream.chunks(16000) {
        let mut p = Writer::new();
        hdr(&mut p, id::FAST_TRANSFER_DESTINATION_PUT_BUFFER, 2, None);
        p.u16(piece.len() as u16).bytes(piece);
        let out = ol.exec(p.into_vec()).await;
        assert_eq!(Rsp::next(&mut Reader::new(&out), id::FAST_TRANSFER_DESTINATION_PUT_BUFFER).code, 0);
    }
    ol.exec(save_changes(1, 1)).await;
    let items = e.state.store.items(alice, drafts).await.unwrap();
    assert_eq!(items.len(), 1);
    let raw = e.state.store.item_content(&items[0]).await.unwrap();
    assert_eq!(MimeDoc::parse(&raw).attachments.len(), 2);
    let inner = attached(&raw);
    check_inner(&inner, "inner", "<b>first</b>");
    check_inner(&attached(&inner), "deepest", "<i>second</i>");
}
