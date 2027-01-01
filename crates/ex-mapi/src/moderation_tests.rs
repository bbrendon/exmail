//! A moderator votes in Outlook's way over MAPI: the approval request carries the voting properties, and the reply
//! Outlook submits (`PidLidVerbResponse`, `PidTagReportTag`) reaches the arbitration mailbox's decision code.

use crate::ids::mid_for_item_row;
use crate::named_defs as nd;
use crate::props::{PropTag, PropValue};
use crate::ptags as t;
use crate::ropids as id;
use crate::scenario_tests::*;
use crate::tests::env;
use crate::wire::Reader;
use ex_store::FolderRole;

const CAROL: &str = "carol@example.test";

async fn named(ol: &mut Ol<'_>, defs: &[&crate::named::NamedDef]) -> Vec<PropTag> {
    let mut w = crate::wire::Writer::new();
    hdr(&mut w, id::GET_PROPERTY_IDS_FROM_NAMES, 0, None);
    w.u8(0x02).u16(defs.len() as u16);
    for d in defs {
        w.u8(0).guid(&d.set).u32(lid_of(d));
    }
    let out = ol.exec(w.into_vec()).await;
    let rsp = Rsp::next(&mut Reader::new(&out), id::GET_PROPERTY_IDS_FROM_NAMES);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    assert_eq!(b.u16().unwrap() as usize, defs.len());
    defs.iter().map(|d| PropTag::new(b.u16().unwrap(), d.ptype)).collect()
}

async fn submit(ol: &mut Ol<'_>, folder: i64, props: Vec<(PropTag, PropValue)>, to: &str) -> u32 {
    let mut req = create_message(0, 1, crate::ids::fid_for_folder_row(folder));
    req.extend(set_props(1, &props));
    req.extend(modify_recipients(1, &[(0, 1, to, to)]));
    req.extend(save_changes(1, 1));
    req.extend(simple(id::SUBMIT_MESSAGE, 1, &[0]));
    let out = ol.exec(req).await;
    let pos = out.windows(2).position(|w| w[0] == id::SUBMIT_MESSAGE).expect("SubmitMessage response");
    u32::from_le_bytes(out[pos + 2..pos + 6].try_into().unwrap())
}

#[tokio::test]
async fn a_vote_in_outlooks_way_approves_the_message() {
    let e = env().await;
    let hash = ex_auth::hash_password(crate::tests::PW);
    e.state.store.create_account(CAROL, "Carol", Some(&hash)).await.unwrap();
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
    let args: Vec<String> = ["Set-Mailbox", "bob", "-ModerationEnabled", "$true", "-ModeratedBy", CAROL].iter().map(|s| s.to_string()).collect();
    ex_directory::shell::run(&e.state.store, &shell, &args, &mut Vec::new(), &mut Vec::new()).await.unwrap();
    let (alice, bob, carol) = (account_id(&e, ALICE).await, account_id(&e, BOB).await, account_id(&e, CAROL).await);

    // Alice writes to the moderated Bob in held, the moderator gets the request.
    let mut ol = Ol::start(&e, ALICE).await;
    let drafts = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let rc = submit(&mut ol, drafts, vec![(t::MESSAGE_CLASS, PropValue::Unicode("IPM.Note".into())), (t::SUBJECT, PropValue::Unicode("Budget".into()))], BOB).await;
    assert_eq!(rc, 0);
    let inbox = e.state.store.folder_by_role(carol, FolderRole::Inbox).await.unwrap().id;
    let req = e.state.store.items(carol, inbox).await.unwrap().remove(0);
    assert_eq!(req.item_class, "IPM.Note.Microsoft.Approval.Request");
    assert!(e.state.store.items(bob, e.state.store.folder_by_role(bob, FolderRole::Inbox).await.unwrap().id).await.unwrap().is_empty());

    // Carol's Outlook reads the request: the verb stream and the correlation blob come down with it.
    let mut ol = Ol::start(&e, CAROL).await;
    let tags = named(&mut ol, &[&nd::LID_VERB_STREAM, &nd::LID_VERB_RESPONSE]).await;
    let mid = mid_for_item_row(req.id);
    let report_tag = PropTag::new(0x0031, crate::props::pt::BINARY);
    let want = [tags[0], report_tag, PropTag::new(0x0C17, crate::props::pt::BOOLEAN)];
    let mut r = open_folder(0, 1, ol.inbox());
    r.extend(open_message(0, 2, ol.inbox(), mid));
    let out = ol.exec(r).await;
    let mut rd = Reader::new(&out);
    Rsp::next(&mut rd, id::OPEN_FOLDER);
    rd.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut rd, id::OPEN_MESSAGE).code, 0);
    let out = ol.exec(get_props(2, &want)).await;
    let rsp = Rsp::next(&mut Reader::new(&out), id::GET_PROPERTIES_SPECIFIC);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    let row = crate::props::read_row(&mut b, &want, crate::props::Style::Rop).unwrap();
    let stream = match val(&row[0]) {
        PropValue::Binary(b) => b.clone(),
        o => panic!("verb stream: {o:?}"),
    };
    assert!(stream.starts_with(&[0x02, 0x01]) && stream.windows(6).any(|w| w == b"Reject"), "{stream:?}");
    let tag = match val(&row[1]) {
        PropValue::Binary(b) => b.clone(),
        o => panic!("report tag: {o:?}"),
    };
    assert_eq!(tag.len(), 16);
    assert_eq!(val(&row[2]), &PropValue::Bool(true));

    // The Approve button: a reply with the tag and the response, to the arbitration mailbox.
    let arb = ex_smtp::moderation::arbitration_address(&e.state);
    let drafts = e.state.store.folder_by_role(carol, FolderRole::Drafts).await.unwrap().id;
    let rc = submit(
        &mut ol,
        drafts,
        vec![
            (t::MESSAGE_CLASS, PropValue::Unicode("IPM.Note".into())),
            (t::SUBJECT, PropValue::Unicode("Approve: Approval requested: Budget".into())),
            (report_tag, PropValue::Binary(tag)),
            (tags[1], PropValue::Unicode("Approve".into())),
        ],
        &arb,
    )
    .await;
    assert_eq!(rc, 0);
    let got = e.state.store.items(bob, e.state.store.folder_by_role(bob, FolderRole::Inbox).await.unwrap().id).await.unwrap();
    assert_eq!(got.len(), 1, "the approved message was released to Bob");
    assert_eq!(got[0].subject, "Budget");
}
