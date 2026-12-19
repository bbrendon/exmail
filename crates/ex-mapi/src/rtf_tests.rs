//! Messages whose body Outlook writes in Rich Text (PidTagRtfCompressed only).

use crate::ids::{fid_for_folder_row, mid_for_item_row};
use crate::mimeview::MimeDoc;
use crate::props::{Cell, PropTag, PropValue, Style, pt, read_row};
use crate::ptags as t;
use crate::ropids as id;
use crate::scenario_tests::*;
use crate::tests::env;
use crate::wire::{Reader, Writer};
use ex_store::FolderRole;

pub(crate) const HTML: PropTag = PropTag::new(0x1013, pt::BINARY);
pub(crate) const NATIVE: PropTag = PropTag::new(0x1016, pt::LONG);
const POSITION: PropTag = PropTag::new(0x370B, pt::LONG);

/// An uncompressed PidTagRtfCompressed (MS-OXRTFCP, "MELA").
pub(crate) fn stored(rtf: &str) -> PropValue {
    let mut b = Vec::new();
    for n in [rtf.len() as u32 + 12, rtf.len() as u32, 0x414C_454D, 0] {
        b.extend(n.to_le_bytes());
    }
    b.extend(rtf.as_bytes());
    PropValue::Binary(b)
}

fn attachment(slot: u8, name: &str, data: &[u8], position: i32) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::CREATE_ATTACHMENT, 1, Some(slot));
    let mut req = w.into_vec();
    req.extend(set_props(
        slot,
        &[
            (PropTag::new(0x3705, pt::LONG), PropValue::I32(1)),
            (PropTag::new(0x3707, pt::UNICODE), PropValue::Unicode(name.into())),
            (POSITION, PropValue::I32(position)),
            (PropTag::new(0x3701, pt::BINARY), PropValue::Binary(data.to_vec())),
        ],
    ));
    let mut w = Writer::new();
    w.u8(id::SAVE_CHANGES_ATTACHMENT).u8(0).u8(slot).u8(slot).u8(0x0A);
    req.extend(w.into_vec());
    req
}

fn cells(out: &[u8], tags: &[PropTag]) -> Vec<Cell> {
    let mut r = Reader::new(out);
    let opened = Rsp::next(&mut r, id::OPEN_MESSAGE);
    assert_eq!(opened.code, 0);
    let at = out.windows(2).rposition(|w| w == [id::GET_PROPERTIES_SPECIFIC, 1]).expect("the properties answer");
    let mut r = Reader::new(&out[at..]);
    let rsp = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC);
    assert_eq!(rsp.code, 0);
    let mut r = rsp.r;
    read_row(&mut r, tags, Style::Rop).unwrap()
}

#[tokio::test]
async fn a_rich_text_message_goes_out_as_html_and_stays_rich_text_for_outlook() {
    let e = env().await;
    let store = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let drafts = store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let mut ol = Ol::start(&e, ALICE).await;
    let rtf = stored(r"{\rtf1\ansi\deff0{\fonttbl{\f0 Arial;}}\f0\fs20 Hello \b bold\b0  \objattph\'20 then \objattph\'20 end\par}");
    let mut req = create_message(0, 1, fid_for_folder_row(drafts));
    req.extend(set_props(1, &[(t::MESSAGE_CLASS, PropValue::Unicode("IPM.Note".into())), (t::SUBJECT, PropValue::Unicode("rich".into())), (t::RTF_COMPRESSED, rtf.clone())]));
    // The file stands first in the text, though it was attached last; the third is not in the text.
    req.extend(attachment(2, "pic.png", b"png", 40));
    req.extend(attachment(3, "plan.txt", b"plan", 20));
    req.extend(attachment(4, "loose.txt", b"loose", -1));
    req.extend(save_changes(1, 1));
    ol.exec(req).await;
    let items = store.items(alice, drafts).await.unwrap();
    assert_eq!(items.len(), 1);
    let doc = MimeDoc::parse(&store.item_content(&items[0]).await.unwrap());
    let html = doc.html.clone().expect("an HTML body");
    assert!(html.contains("Hello <b>bold</b> <a href=\"cid:") && html.contains(">plan.txt</a>") && !html.contains("objattph"), "{html}");
    assert!(html.find("plan.txt") < html.find("<img src=\"cid:"), "{html}");
    assert!(doc.text.as_deref().is_some_and(|t| t.starts_with("Hello bold")), "{:?}", doc.text);
    let by_name = |n: &str| doc.attachments.iter().find(|a| a.name == n).unwrap();
    assert!(by_name("pic.png").inline && !by_name("plan.txt").inline && by_name("loose.txt").content_id.is_none());
    assert_eq!((by_name("pic.png").content_type.as_str(), by_name("plan.txt").content_type.as_str()), ("image/png", "text/plain"));
    assert!(html.contains(&format!("cid:{}", by_name("plan.txt").content_id.as_deref().unwrap())));
    assert_eq!(by_name("pic.png").data, b"png");

    // Opened again, Outlook gets its own Rich Text, and the attachments in their places.
    let (fid, mid) = (fid_for_folder_row(drafts), mid_for_item_row(items[0].id));
    let read = async |tags: &[PropTag]| {
        let mut ol = Ol::start(&e, ALICE).await;
        let mut req = open_message(0, 1, fid, mid);
        req.extend(get_props(1, tags));
        cells(&ol.exec(req).await, tags)
    };
    let tags = [t::RTF_COMPRESSED, HTML, NATIVE];
    let got = read(&tags).await;
    assert_eq!((val(&got[0]), val(&got[2])), (&rtf, &PropValue::I32(2)));
    assert!(matches!(got[1], Cell::Error(_)), "only the stored body is shown");

    // A change of another property keeps the body; an attachment taken away leaves the rest in order.
    let mut ol = Ol::start(&e, ALICE).await;
    let mut req = open_message_mode(0, 1, fid, mid, 1);
    req.extend(set_props(1, &[(t::SUBJECT, PropValue::Unicode("renamed".into()))]));
    let gone = doc.attachments.iter().position(|a| a.name == "plan.txt").unwrap() as u32;
    let mut w = Writer::new();
    w.u8(id::DELETE_ATTACHMENT).u8(0).u8(1).u32(gone);
    req.extend(w.into_vec());
    req.extend(save_changes(1, 1));
    ol.exec(req).await;
    let item = store.item(alice, items[0].id).await.unwrap();
    let doc = MimeDoc::parse(&store.item_content(&item).await.unwrap());
    let html = doc.html.unwrap();
    assert!(doc.subject == "renamed" && html.contains("<b>bold</b> <img src=\"cid:") && !html.contains("plan.txt"), "{html}");
    assert_eq!(val(&read(&tags).await[0]), &rtf);

    // Another body replaces it.
    let mut ol = Ol::start(&e, ALICE).await;
    let mut req = open_message_mode(0, 1, fid, mid, 1);
    req.extend(set_props(1, &[(HTML, PropValue::Binary(b"<html><body>now HTML</body></html>".to_vec()))]));
    req.extend(save_changes(1, 1));
    ol.exec(req).await;
    let item = store.item(alice, items[0].id).await.unwrap();
    let doc = MimeDoc::parse(&store.item_content(&item).await.unwrap());
    assert!(doc.html.unwrap().contains("now HTML") && !doc.text.unwrap_or_default().contains("Hello"));
    let got = read(&tags).await;
    assert!(matches!(got[0], Cell::Error(_)) && matches!(got[1], Cell::Value(_)), "{got:?}");
}

/// The body changed by another client (a draft edited in Outlook on the web): the old Rich Text is not shown any more.
#[tokio::test]
async fn rich_text_is_not_shown_after_another_client_changed_the_body() {
    let e = env().await;
    let store = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let drafts = store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let mut ol = Ol::start(&e, ALICE).await;
    let mut req = create_message(0, 1, fid_for_folder_row(drafts));
    req.extend(set_props(1, &[(t::SUBJECT, PropValue::Unicode("rich".into())), (t::RTF_COMPRESSED, stored(r"{\rtf1\ansi old words\par}"))]));
    req.extend(save_changes(1, 1));
    ol.exec(req).await;
    let item = store.items(alice, drafts).await.unwrap().remove(0);
    let raw = String::from_utf8(store.item_content(&item).await.unwrap()).unwrap();
    assert!(raw.contains("old words"));
    store.update_message(alice, item.id, ex_store::MessageUpdate { raw: Some(raw.replace("old words", "new words").into_bytes()), ..Default::default() }).await.unwrap();
    let tags = [t::RTF_COMPRESSED, HTML, NATIVE];
    let mut ol = Ol::start(&e, ALICE).await;
    let mut req = open_message(0, 1, fid_for_folder_row(drafts), mid_for_item_row(item.id));
    req.extend(get_props(1, &tags));
    let got = cells(&ol.exec(req).await, &tags);
    assert!(matches!(got[0], Cell::Error(_)), "{got:?}");
    assert_eq!(val(&got[2]), &PropValue::I32(3));
}

/// Outlook did
/// not see the Reply-To of a received message, and "Have replies sent to" was not sent.
#[tokio::test]
async fn reply_to_reaches_outlook_and_what_outlook_sets_goes_out() {
    let e = env().await;
    let store = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let inbox = inbox_row(&e, alice).await;
    let raw = "From: Web <web@remote.test>\r\nTo: alice@example.test\r\nReply-To: \"The Form\" <form@remote.test>, x@remote.test\r\nSubject: form\r\nMIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\nhi\r\n";
    let item = store.append_message(alice, inbox, raw.as_bytes(), ex_store::Flags::default(), &[], None).await.unwrap();
    let tags = [t::REPLY_RECIPIENT_ENTRIES, t::REPLY_RECIPIENT_NAMES];
    let mut ol = Ol::start(&e, ALICE).await;
    let mut req = open_message(0, 1, fid_for_folder_row(inbox), mid_for_item_row(item.id));
    req.extend(get_props(1, &tags));
    let got = cells(&ol.exec(req).await, &tags);
    assert_eq!(text(&got[1]), "The Form;x@remote.test");
    let PropValue::Binary(entries) = val(&got[0]).clone() else { panic!("{got:?}") };
    assert_eq!((entries[0], entries.len() % 4), (2, 0));

    let mut ol = Ol::start(&e, ALICE).await;
    let drafts = store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let mut req = create_message(0, 1, fid_for_folder_row(drafts));
    req.extend(set_props(1, &[(t::SUBJECT, PropValue::Unicode("mine".into())), (t::REPLY_RECIPIENT_ENTRIES, PropValue::Binary(entries)), (t::REPLY_RECIPIENT_NAMES, PropValue::Unicode("The Form;x".into()))]));
    req.extend(save_changes(1, 1));
    ol.exec(req).await;
    let item = store.items(alice, drafts).await.unwrap().remove(0);
    let doc = MimeDoc::parse(&store.item_content(&item).await.unwrap());
    assert_eq!(doc.reply_to.iter().map(|p| (p.name.as_str(), p.email.as_str())).collect::<Vec<_>>(), [("The Form", "form@remote.test"), ("x@remote.test", "x@remote.test")]);
    for bad in [&b""[..], b"\x01", &[1, 0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255, 1], &[0xFF; 40]] {
        let _ = crate::pv::parse_flat_entry_list(bad);
    }
}

const SIGNED: &str = "Content-Type: multipart/signed; protocol=\"application/x-pkcs7-signature\"; micalg=SHA1; boundary=\"sig1\"\r\n\r\nThis is a multi-part message.\r\n\r\n--sig1\r\nContent-Type: text/plain; charset=us-ascii\r\nX-Odd:   kept\r\n\r\nsigned  words \r\nline two\r\n--sig1\r\nContent-Type: application/x-pkcs7-signature; name=\"smime.p7s\"\r\nContent-Transfer-Encoding: base64\r\n\r\nAAEC\r\n--sig1--\r\n";

/// Outlook writes one attachment
/// smime.p7m; the message went out as an ordinary one with that file, which no client can verify or decrypt.
#[tokio::test]
async fn signed_and_encrypted_messages_go_out_as_their_content() {
    let e = env().await;
    let store = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let drafts = store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let blob: Vec<u8> = (0..=255).collect();
    let cases = [("IPM.Note.SMIME.MultipartSigned", "multipart/signed", SIGNED.as_bytes().to_vec()), ("IPM.Note.SMIME", "application/pkcs7-mime", blob.clone())];
    for (class, kind, data) in cases {
        let mut ol = Ol::start(&e, ALICE).await;
        let mut req = create_message(0, 1, fid_for_folder_row(drafts));
        req.extend(set_props(1, &[(t::MESSAGE_CLASS, PropValue::Unicode(class.into())), (t::SUBJECT, PropValue::Unicode(class.into()))]));
        let mut w = Writer::new();
        hdr(&mut w, id::CREATE_ATTACHMENT, 1, Some(2));
        req.extend(w.into_vec());
        req.extend(set_props(2, &[
            (PropTag::new(0x3705, pt::LONG), PropValue::I32(1)),
            (PropTag::new(0x3707, pt::UNICODE), PropValue::Unicode("smime.p7m".into())),
            (PropTag::new(0x370E, pt::UNICODE), PropValue::Unicode(kind.into())),
            (PropTag::new(0x3701, pt::BINARY), PropValue::Binary(data.clone())),
        ]));
        let mut w = Writer::new();
        w.u8(id::SAVE_CHANGES_ATTACHMENT).u8(0).u8(2).u8(2).u8(0x0A);
        req.extend(w.into_vec());
        req.extend(save_changes(1, 1));
        ol.exec(req).await;
        let item = store.items(alice, drafts).await.unwrap().into_iter().find(|i| i.item_class == class).expect("saved");
        let raw = store.item_content(&item).await.unwrap();
        let s = String::from_utf8_lossy(&raw).into_owned();
        assert_eq!(s.matches("MIME-Version").count(), 1, "{s}");
        assert!(s.contains(&format!("Subject: {class}\r\n")), "{s}");
        let back = MimeDoc::parse_as(&raw, class);
        let [a] = &back.attachments[..] else { panic!("{:?}", back.attachments) };
        assert_eq!((a.name.as_str(), a.content_type.as_str()), ("smime.p7m", kind));
        if kind == "multipart/signed" {
            let part = &SIGNED[SIGNED.find("--sig1").unwrap()..];
            assert!(s.ends_with(part) && !s.contains("multi-part message"), "{s}");
            assert!(a.data.ends_with(part.as_bytes()) && a.data.starts_with(b"Content-Type: multipart/signed;"));
            assert!(back.text.as_deref().unwrap_or_default().contains("signed  words"));
        } else {
            assert!(s.contains("Content-Type: application/pkcs7-mime; name=\"smime.p7m\"\r\n"), "{s}");
            assert_eq!((&a.data, back.text.as_deref().unwrap_or_default()), (&blob, ""));
        }
        // Another change keeps the content byte for byte.
        let mut ol = Ol::start(&e, ALICE).await;
        let mut req = open_message_mode(0, 1, fid_for_folder_row(drafts), mid_for_item_row(item.id), 1);
        req.extend(set_props(1, &[(t::SUBJECT, PropValue::Unicode("changed".into()))]));
        req.extend(save_changes(1, 1));
        ol.exec(req).await;
        let item = store.items(alice, drafts).await.unwrap().into_iter().find(|i| i.id == item.id).unwrap();
        let again = String::from_utf8_lossy(&store.item_content(&item).await.unwrap()).into_owned();
        let from_type = |s: &str| s[s.find("Content-Type:").unwrap()..].to_owned();
        assert!(again.contains("Subject: changed\r\n"), "{again}");
        assert_eq!(from_type(&again), from_type(&s));
    }
}

fn smime_file(data: &[u8], kind: &str) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::CREATE_ATTACHMENT, 1, Some(2));
    let mut req = w.into_vec();
    req.extend(set_props(2, &[
        (PropTag::new(0x3705, pt::LONG), PropValue::I32(1)),
        (PropTag::new(0x3707, pt::UNICODE), PropValue::Unicode("smime.p7m".into())),
        (PropTag::new(0x370E, pt::UNICODE), PropValue::Unicode(kind.into())),
        (PropTag::new(0x3701, pt::BINARY), PropValue::Binary(data.to_vec())),
    ]));
    let mut w = Writer::new();
    w.u8(id::SAVE_CHANGES_ATTACHMENT).u8(0).u8(2).u8(2).u8(0x0A);
    req.extend(w.into_vec());
    req
}

/// The class and the attachment may be saved in any order, and the signed bytes reach the recipient and Sent Items unchanged.
#[tokio::test]
async fn a_signed_message_saved_in_steps_is_sent_with_its_bytes_unchanged() {
    let class = || set_props(1, &[(t::MESSAGE_CLASS, PropValue::Unicode("IPM.Note.SMIME.MultipartSigned".into()))]);
    let file = || smime_file(SIGNED.as_bytes(), "multipart/signed");
    let part = &SIGNED[SIGNED.find("--sig1").unwrap()..];
    for steps in [vec![[class(), file()].concat()], vec![class(), file()], vec![file(), class()], vec![vec![], [class(), file()].concat()]] {
        let e = env().await;
        let store = &e.state.store;
        let (alice, bob) = (account_id(&e, ALICE).await, account_id(&e, BOB).await);
        let drafts = store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
        let mut ol = Ol::start(&e, ALICE).await;
        let mut req = create_message(0, 1, fid_for_folder_row(drafts));
        req.extend(set_props(1, &[(t::SUBJECT, PropValue::Unicode("signed".into())), (t::BODY, PropValue::Unicode("typed first".into()))]));
        req.extend(modify_recipients(1, &[(0, 1, "Bob", BOB)]));
        ol.exec(req).await;
        for step in steps {
            let mut req = step;
            req.extend(save_changes(1, 1));
            ol.exec(req).await;
        }
        let out = ol.exec(simple(id::SUBMIT_MESSAGE, 1, &[0])).await;
        assert_eq!(Rsp::next(&mut Reader::new(&out), id::SUBMIT_MESSAGE).code, 0);
        let inbox = inbox_row(&e, bob).await;
        for _ in 0..50 {
            if !store.items(bob, inbox).await.unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let sent = store.folder_by_role(alice, FolderRole::SentItems).await.unwrap().id;
        for (who, folder) in [(bob, inbox), (alice, sent)] {
            let item = store.items(who, folder).await.unwrap().remove(0);
            let s = String::from_utf8(store.item_content(&item).await.unwrap()).unwrap();
            assert!(s.ends_with(part) && s.contains("Content-Type: multipart/signed;") && !s.contains("typed first"), "{s}");
            // Outlook shows it as signed: the class, and the whole signed part as the one attachment.
            assert_eq!(item.item_class, "IPM.Note.SMIME.MultipartSigned");
            let doc = MimeDoc::parse_as(s.as_bytes(), &item.item_class);
            assert_eq!((doc.attachments.len(), doc.attachments[0].name.as_str()), (1, "smime.p7m"));
        }
    }
}

/// The same from Outlook in Cached Mode, which uploads the message as one stream.
#[tokio::test]
async fn an_uploaded_signed_message_is_its_smime_content() {
    use crate::fx::{FxWriter, mk};
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let drafts = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let names = crate::named::NamedMap::default();
    let uni = |id: u16, v: &str| (PropTag::new(id, pt::UNICODE), PropValue::Unicode(v.into()));
    let mut w = FxWriter::new(true, 1252, false);
    let put = |w: &mut FxWriter, props: &[(PropTag, PropValue)]| props.iter().for_each(|(t, v)| w.prop(*t, v, &names));
    put(&mut w, &[uni(0x001A, "IPM.Note.SMIME.MultipartSigned"), uni(0x0037, "up")]);
    w.marker(mk::NEW_ATTACH);
    put(&mut w, &[
        (PropTag::new(0x0E21, pt::LONG), PropValue::I32(0)),
        (PropTag::new(0x3705, pt::LONG), PropValue::I32(1)),
        uni(0x3707, "smime.p7m"),
        uni(0x370E, "multipart/signed"),
        (PropTag::new(0x3701, pt::BINARY), PropValue::Binary(SIGNED.as_bytes().to_vec())),
    ]);
    w.marker(mk::END_ATTACH);
    let stream: Vec<u8> = w.take().into_iter().flat_map(|a| a.data).collect();
    let mut ol = Ol::start(&e, ALICE).await;
    let mut req = create_message(0, 1, fid_for_folder_row(drafts));
    let mut c = Writer::new();
    hdr(&mut c, id::FAST_TRANSFER_DESTINATION_CONFIGURE, 1, Some(2));
    c.u8(1).u8(0);
    hdr(&mut c, id::FAST_TRANSFER_DESTINATION_PUT_BUFFER, 2, None);
    c.u16(stream.len() as u16).bytes(&stream);
    req.extend(c.into_vec());
    req.extend(save_changes(1, 1));
    ol.exec(req).await;
    let item = e.state.store.items(alice, drafts).await.unwrap().remove(0);
    let s = String::from_utf8(e.state.store.item_content(&item).await.unwrap()).unwrap();
    assert!(s.ends_with(&SIGNED[SIGNED.find("--sig1").unwrap()..]) && s.contains("Subject: up\r\n"), "{s}");
}
