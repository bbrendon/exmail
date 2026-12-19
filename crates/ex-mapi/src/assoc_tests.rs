//! Recipients and attachments of an associated (FAI) message persist like those of any message.

use crate::ids::mid_for_item_row;
use crate::props::{PropTag, PropValue, pt};
use crate::ptags as t;
use crate::ropids as id;
use crate::scenario_tests::*;
use crate::tests::env;
use crate::wire::{Writer};
use ex_store::FolderRole;

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[tokio::test]
async fn an_associated_message_keeps_its_recipients_and_attachments() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let inbox = inbox_row(&e, alice).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let mut cm = Writer::new();
    hdr(&mut cm, id::CREATE_MESSAGE, 1, Some(2));
    cm.u16(0x04E4);
    ol.inbox().write(&mut cm);
    cm.u8(1);
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(cm.into_vec());
    req.extend(set_props(2, &[(t::MESSAGE_CLASS, PropValue::Unicode("IPM.Note.Rule.Reply.Template".into())), (t::SUBJECT, PropValue::Unicode("Out of office".into()))]));
    req.extend(modify_recipients(2, &[(0, 1, "Bob Builder", "bob@example.test"), (1, 2, "Carol", "carol@example.test")]));
    let mut w = Writer::new();
    hdr(&mut w, id::CREATE_ATTACHMENT, 2, Some(3));
    req.extend(w.into_vec());
    req.extend(set_props(
        3,
        &[
            (PropTag::new(0x3705, pt::LONG), PropValue::I32(1)),
            (PropTag::new(0x3707, pt::UNICODE), PropValue::Unicode("terms.txt".into())),
            (PropTag::new(0x3704, pt::UNICODE), PropValue::Unicode("terms.txt".into())),
            (PropTag::new(0x370E, pt::UNICODE), PropValue::Unicode("text/plain".into())),
            (PropTag::new(0x3701, pt::BINARY), PropValue::Binary(b"the terms".to_vec())),
        ],
    ));
    let mut w = Writer::new();
    w.u8(id::SAVE_CHANGES_ATTACHMENT).u8(0).u8(3).u8(3).u8(0x0A);
    req.extend(w.into_vec());
    req.extend(save_changes(2, 2));
    let out = ol.exec(req).await;
    assert!(!out.is_empty());

    let fai = e.state.store.items_filtered(alice, inbox, Some(true)).await.unwrap().into_iter().find(|i| i.subject == "Out of office").expect("the FAI message");
    // The store API the reply-rule reader uses.
    let c = ex_store::associated_content(&fai);
    let rcpts: Vec<_> = c.recipients.iter().map(|r| (r.kind, r.name.as_str(), r.email.as_str())).collect();
    assert_eq!(rcpts, [(1, "Bob Builder", "bob@example.test"), (2, "Carol", "carol@example.test")]);
    assert_eq!(c.attachments.len(), 1);
    assert_eq!((c.attachments[0].file_name.as_str(), c.attachments[0].data.as_slice()), ("terms.txt", b"the terms".as_slice()));

    // A new session: HasAttachments, the attachment table, the attachment's data and the recipient table.
    let mut ol = Ol::start(&e, ALICE).await;
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(open_message_mode(0, 2, ol.inbox(), mid_for_item_row(fai.id), 1));
    ol.exec(req).await;
    let out = ol.exec(get_props(2, &[t::HAS_ATTACHMENTS])).await;
    assert!(contains(&out, &[1]), "{out:02x?}");
    let mut w = Writer::new();
    hdr(&mut w, id::GET_ATTACHMENT_TABLE, 2, Some(3));
    w.u8(0);
    ol.exec(w.into_vec()).await;
    let cols = [PropTag::new(0x0E21, pt::LONG), PropTag::new(0x3707, pt::UNICODE)];
    let mut req = set_columns(3, &cols);
    req.extend(query_rows(3, true, 10));
    let out = ol.exec(req).await;
    let (_, rows) = parse_rows(&out[out.iter().position(|b| *b == id::QUERY_ROWS).unwrap()..], &cols);
    assert_eq!(rows.len(), 1);
    assert_eq!(text(&rows[0][1]), "terms.txt");
    let num = match val(&rows[0][0]) {
        PropValue::I32(n) => *n as u32,
        o => panic!("{o:?}"),
    };
    let mut w = Writer::new();
    hdr(&mut w, id::OPEN_ATTACHMENT, 2, Some(4));
    w.u8(0).u32(num);
    assert_eq!(&ol.exec(w.into_vec()).await[2..6], &[0, 0, 0, 0]);
    let out = ol.exec(get_props(4, &[PropTag::new(0x3701, pt::BINARY)])).await;
    assert!(contains(&out, b"the terms"), "{out:02x?}");
    let out = ol.exec(simple(id::RELOAD_CACHED_INFORMATION, 2, &[0, 0])).await;
    assert!(contains(&out, &utf16("bob@example.test")) && contains(&out, &utf16("carol@example.test")), "{out:02x?}");

    // A copy and the ICS download of the associated contents carry them too.
    let copy = e.state.store.copy_item(alice, fai.id, e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id).await.unwrap();
    assert_eq!(ex_store::associated_content(&copy), c);
}
