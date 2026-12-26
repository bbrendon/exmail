//! Scenarios for shared mailboxes, delegate rights, folder permissions and the public folder store.

use crate::gal::Gal;
use crate::ids::{StoreId, address_book_entry_id_typed, fid_for_folder_row, mid_for_item_row};
use crate::props::{Cell, PropTag, PropValue, Style, ec, pt};
use crate::pv;
use crate::ropids as id;
use crate::scenario_tests::*;
use crate::table::{MEMBER_ID, MEMBER_NAME, MEMBER_RIGHTS};
use crate::tests::{Env, env};
use crate::wire::{Reader, Writer};
use ex_core::ids::legacy_dn;
use ex_store::{AccountKind, FolderRole, NewGroup, Source, Trustee, folder_rights as fr, mailbox_rights};

const SHARED: &str = "shared@example.test";
const ACCESS_DENIED: u32 = 0x8007_0005;
const NOT_FOUND: u32 = 0x8004_010F;

/// The same request, for logon `lid` (every ROP carries its LogonId right after the RopId).
fn at(lid: u8, mut rop: Vec<u8>) -> Vec<u8> {
    rop[1] = lid;
    rop
}

fn logon(lid: u8, out_idx: u8, flags: u8, open_flags: u32, essdn: &str) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(id::LOGON).u8(lid).u8(out_idx).u8(flags).u32(open_flags).u32(0);
    if essdn.is_empty() {
        w.u16(0);
    } else {
        w.u16(essdn.len() as u16 + 1).cstr(essdn);
    }
    w.into_vec()
}

struct LogonRsp {
    code: u32,
    resp_flags: u8,
    fids: Vec<StoreId>,
}

fn parse_logon(out: &[u8]) -> LogonRsp {
    let mut r = Reader::new(out);
    let rsp = Rsp::next(&mut r, id::LOGON);
    if rsp.code != 0 {
        return LogonRsp { code: rsp.code, resp_flags: 0, fids: Vec::new() };
    }
    let mut b = rsp.r;
    let _logon_flags = b.u8().unwrap();
    let fids: Vec<StoreId> = (0..13).map(|_| StoreId::read(&mut b).unwrap()).collect();
    let resp_flags = if _logon_flags & 1 != 0 { b.u8().unwrap() } else { 0 };
    LogonRsp { code: 0, resp_flags, fids }
}

/// The result code of the (single) response ROP `rop`.
fn code_of(out: &[u8], rop: u8) -> u32 {
    Rsp::next(&mut Reader::new(out), rop).code
}

async fn shared_mailbox(e: &Env, grant_to: &[(&str, u32)]) -> i64 {
    let s = &e.state.store;
    let acct = s.create_account_kind(SHARED, "Shared Mailbox", AccountKind::Shared, None).await.unwrap();
    for (who, rights) in grant_to {
        let user = account_id(e, who).await;
        s.grant_mailbox_rights(acct.id, Trustee::Account(user), *rights, Some(true)).await.unwrap();
    }
    acct.id
}

async fn seed(e: &Env, acct: i64, subject: &str) -> i64 {
    let inbox = inbox_row(e, acct).await;
    let raw = mail("Carol <carol@example.test>", SHARED, subject, "hello");
    e.state.store.append_message(acct, inbox, &raw, ex_store::Flags::default(), &[], Some(delivery(2023, 1, 10))).await.unwrap().id
}

/// Opens `fid` (input handle index `in_idx`, output `out_idx`) on logon `lid` and returns the result code.
async fn open_on(ol: &mut Ol<'_>, lid: u8, in_idx: u8, out_idx: u8, fid: StoreId) -> u32 {
    let out = ol.exec(at(lid, open_folder(in_idx, out_idx, fid))).await;
    code_of(&out, id::OPEN_FOLDER)
}

/// Contents table of an opened folder: the subjects it lists, or the error of GetContentsTable.
async fn subjects(ol: &mut Ol<'_>, lid: u8, folder_idx: u8, table_idx: u8) -> Result<Vec<String>, u32> {
    let cols = [t_subject()];
    let out = ol.exec(at(lid, contents_table(folder_idx, table_idx, 0))).await;
    let code = code_of(&out, id::GET_CONTENTS_TABLE);
    if code != 0 {
        return Err(code);
    }
    let mut req = at(lid, set_columns(table_idx, &cols));
    req.extend(at(lid, query_rows(table_idx, true, 100)));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::SET_COLUMNS);
    r.skip(1).unwrap();
    let (_, rows) = parse_rows(r.rest(), &cols);
    Ok(rows.iter().map(|r| text(&r[0])).collect())
}

fn t_subject() -> PropTag {
    crate::ptags::SUBJECT
}

#[tokio::test]
async fn full_access_user_logs_on_to_a_shared_mailbox_like_its_owner() {
    let e = env().await;
    let shared = shared_mailbox(&e, &[(ALICE, mailbox_rights::FULL_ACCESS)]).await;
    seed(&e, shared, "Quarterly numbers").await;
    let mut ol = Ol::start(&e, ALICE).await;

    // A second logon (LogonId 1, handle slot 5) names the shared mailbox by its legacyExchangeDN.
    let out = ol.exec(logon(1, 5, 1, 0x0100_0000, &legacy_dn(SHARED))).await;
    let l = parse_logon(&out);
    assert_eq!(l.code, 0, "RopLogon");
    assert_eq!(l.resp_flags & 0x02, 0x02, "FullAccess gives an owner logon");
    assert_eq!(l.resp_flags & 0x04, 0, "FullAccess is not SendAs");
    let shared_inbox = fid_for_folder_row(inbox_row(&e, shared).await);
    assert_eq!(l.fids[4], shared_inbox, "the Inbox of the shared mailbox, not Alice's");
    assert_ne!(l.fids[4], ol.inbox());

    // Its folders are reachable on that logon only; the first logon still serves Alice's own mailbox.
    assert_eq!(open_on(&mut ol, 1, 5, 6, shared_inbox).await, 0);
    assert_eq!(subjects(&mut ol, 1, 6, 7).await.unwrap(), vec!["Quarterly numbers"]);
    assert_ne!(open_on(&mut ol, 0, 0, 8, shared_inbox).await, 0, "the shared Inbox is not a folder of logon 0");
    let own = ol.inbox();
    assert_eq!(open_on(&mut ol, 0, 0, 8, own).await, 0);
    assert!(subjects(&mut ol, 0, 8, 9).await.unwrap().is_empty());

    // SendAs is a separate grant, and shows in the response flags of the next logon.
    let user = account_id(&e, ALICE).await;
    e.state.store.grant_mailbox_rights(shared, Trustee::Account(user), mailbox_rights::SEND_AS, None).await.unwrap();
    let l = parse_logon(&ol.exec(logon(2, 10, 1, 0x0100_0000, &legacy_dn(SHARED))).await);
    assert_eq!(l.resp_flags & 0x06, 0x06, "owner and HasSendAsRights");

    // The owner-like logon may change things: delete the message.
    let mid = mid_for_item_row(e.state.store.items(shared, inbox_row(&e, shared).await).await.unwrap()[0].id);
    let mut dm = Writer::new();
    dm.u8(id::DELETE_MESSAGES).u8(1).u8(6).u8(0).u8(0);
    dm.bytes(&mid_list(&[mid]));
    let out = ol.exec(dm.into_vec()).await;
    assert_eq!(code_of(&out, id::DELETE_MESSAGES), 0);
    assert!(e.state.store.items(shared, inbox_row(&e, shared).await).await.unwrap().is_empty());
}

#[tokio::test]
async fn logon_errors_follow_exchange() {
    let e = env().await;
    shared_mailbox(&e, &[(ALICE, mailbox_rights::FULL_ACCESS)]).await;
    let mut bob = Ol::start(&e, BOB).await;
    // Bob has no right at all in the shared mailbox. Exchange admits the delegate and refuses per folder
    // (`MapiLogon`, no admission check): the logon succeeds, opening a folder is ecAccessDenied.
    let out = bob.exec(logon(1, 5, 1, 0x0100_0000, &legacy_dn(SHARED))).await;
    let l = parse_logon(&out);
    assert_eq!(l.code, 0);
    assert_eq!(l.resp_flags & 0x02, 0, "not an owner logon");
    assert_eq!(open_on(&mut bob, 1, 5, 6, l.fids[4]).await, ACCESS_DENIED);
    // PrivateLogon.ValidatePrivateLogonSettings: CliWithPerMdbFix is required, the Public flag is refused,
    // lookups by GUID are not implemented, a DN has to be a legacyExchangeDN.
    let out = bob.exec(logon(2, 7, 1, 0, &legacy_dn(SHARED))).await;
    assert_eq!(parse_logon(&out).code, ec::INVALID_PARAMETER);
    let out = bob.exec(logon(2, 7, 1, 0x0100_0002, &legacy_dn(SHARED))).await;
    assert_eq!(parse_logon(&out).code, ec::INVALID_PARAMETER);
    let out = bob.exec(logon(2, 7, 1, 0x0140_0000, &legacy_dn(SHARED))).await;
    assert_eq!(parse_logon(&out).code, ec::NOT_IMPLEMENTED);
    let out = bob.exec(logon(2, 7, 1, 0x0100_0000, "not a dn")).await;
    assert_eq!(parse_logon(&out).code, ec::INVALID_PARAMETER);
    // A DN nobody owns: ecUnknownUser.
    let out = bob.exec(logon(1, 5, 1, 0x0100_0000, "/o=First Organization/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=nobody")).await;
    assert_eq!(parse_logon(&out).code, ec::UNKNOWN_USER);
    // A public logon needs OpenFlags.Public.
    let out = bob.exec(logon(2, 5, 0, 0, "")).await;
    assert_eq!(parse_logon(&out).code, ec::INVALID_PARAMETER);
    // Bob's own mailbox is still there after the failures.
    let inbox = bob.inbox();
    assert_eq!(open_on(&mut bob, 0, 0, 1, inbox).await, 0);
}

#[tokio::test]
async fn folder_rights_come_from_the_acl_through_a_group() {
    let e = env().await;
    let s = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    let ids = seed_inbox(&e, alice).await;
    let staff = s.create_group(NewGroup { name: "staff".into(), address: Some("staff@example.test".into()), display_name: "Staff".into(), source: Source::default(), ..Default::default() }).await.unwrap();
    s.add_group_member(staff.id, ex_store::Member::Account(bob), Source::default()).await.unwrap();
    let inbox = inbox_row(&e, alice).await;
    s.set_folder_ace(inbox, Trustee::Group(staff.id), fr::ROLE_REVIEWER).await.unwrap();

    let mut ol = Ol::start(&e, BOB).await;
    let out = ol.exec(logon(1, 5, 1, 0x0100_0000, &legacy_dn(ALICE))).await;
    let l = parse_logon(&out);
    assert_eq!(l.code, 0, "folder rights alone allow a delegate logon");
    assert_eq!(l.resp_flags & 0x02, 0, "not an owner logon");
    let alice_inbox = l.fids[4];

    // Reviewer: sees the folder and reads messages...
    assert_eq!(open_on(&mut ol, 1, 5, 6, alice_inbox).await, 0);
    assert_eq!(subjects(&mut ol, 1, 6, 7).await.unwrap().len(), 5);
    let out = ol.exec(at(1, open_message(6, 8, alice_inbox, mid_for_item_row(ids[0])))).await;
    assert_eq!(code_of(&out, id::OPEN_MESSAGE), 0);
    // ...but cannot delete, create, or look into folders without an entry.
    let mut dm = Writer::new();
    dm.u8(id::DELETE_MESSAGES).u8(1).u8(6).u8(0).u8(0);
    dm.bytes(&mid_list(&[mid_for_item_row(ids[1])]));
    let out = ol.exec(dm.clone().into_vec()).await;
    assert_eq!(code_of(&out, id::DELETE_MESSAGES), ACCESS_DENIED);
    let out = ol.exec(at(1, create_message(6, 9, alice_inbox))).await;
    assert_eq!(code_of(&out, id::CREATE_MESSAGE), ACCESS_DENIED);
    let drafts = fid_for_folder_row(s.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id);
    assert_eq!(open_on(&mut ol, 1, 5, 9, drafts).await, ACCESS_DENIED);
    assert_eq!(s.items(alice, inbox).await.unwrap().len(), 5);

    // Editor rights (read, create, edit and delete any) lift those limits.
    s.set_folder_ace(inbox, Trustee::Group(staff.id), fr::ROLE_EDITOR).await.unwrap();
    let out = ol.exec(dm.into_vec()).await;
    assert_eq!(code_of(&out, id::DELETE_MESSAGES), 0);
    assert_eq!(s.items(alice, inbox).await.unwrap().len(), 4);
    let out = ol.exec(at(1, create_message(6, 9, alice_inbox))).await;
    assert_eq!(code_of(&out, id::CREATE_MESSAGE), 0);
}

#[tokio::test]
async fn owned_rights_apply_to_the_messages_a_delegate_created() {
    let e = env().await;
    let s = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    seed_inbox(&e, alice).await;
    let inbox = inbox_row(&e, alice).await;
    // Author: Create, EditOwned, DeleteOwned, ReadAny, Visible.
    s.set_folder_ace(inbox, Trustee::Account(bob), fr::ROLE_AUTHOR).await.unwrap();
    let mut ol = Ol::start(&e, BOB).await;
    let l = parse_logon(&ol.exec(logon(1, 5, 1, 0x0100_0000, &legacy_dn(ALICE))).await);
    let fid = l.fids[4];
    assert_eq!(open_on(&mut ol, 1, 5, 6, fid).await, 0);

    // Bob creates and saves a message in Alice's Inbox.
    let mut req = at(1, create_message(6, 7, fid));
    req.extend(at(1, set_props(7, &[(t_subject(), PropValue::Unicode("From Bob".into()))])));
    req.extend(at(1, save_changes(7, 7)));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::CREATE_MESSAGE);
    r.skip(1).unwrap();
    Rsp::next(&mut r, id::SET_PROPERTIES);
    r.skip(2).unwrap();
    let saved = Rsp::next(&mut r, id::SAVE_CHANGES_MESSAGE);
    assert_eq!(saved.code, 0, "SaveChangesMessage");
    let items = s.items(alice, inbox).await.unwrap();
    let mine = items.iter().find(|i| i.subject == "From Bob").expect("saved");
    let mine_mid = mid_for_item_row(mine.id);

    // He may delete his own message but not the others' (Author has DeleteOwned only).
    let delete = |mid: StoreId| {
        let mut dm = Writer::new();
        dm.u8(id::DELETE_MESSAGES).u8(1).u8(6).u8(0).u8(0);
        dm.bytes(&mid_list(&[mid]));
        dm.into_vec()
    };
    let other = items.iter().find(|i| i.subject != "From Bob").unwrap();
    let out = ol.exec(delete(mid_for_item_row(other.id))).await;
    assert_eq!(code_of(&out, id::DELETE_MESSAGES), ACCESS_DENIED);
    let out = ol.exec(delete(mine_mid)).await;
    assert_eq!(code_of(&out, id::DELETE_MESSAGES), 0);
    assert!(s.items(alice, inbox).await.unwrap().iter().all(|i| i.subject != "From Bob"));
}

/// Reads the permissions table of the folder opened at `folder_idx`: `(member id, name, rights, entry id)`.
async fn permissions(ol: &mut Ol<'_>, lid: u8, folder_idx: u8, table_idx: u8, flags: u8) -> Result<Vec<(i64, String, u32, Vec<u8>)>, u32> {
    let mut w = Writer::new();
    hdr(&mut w, id::GET_PERMISSIONS_TABLE, folder_idx, Some(table_idx));
    w.u8(flags);
    let out = ol.exec(at(lid, w.into_vec())).await;
    let code = code_of(&out, id::GET_PERMISSIONS_TABLE);
    if code != 0 {
        return Err(code);
    }
    let cols = [PropTag::new(MEMBER_ID, pt::I8), PropTag::new(MEMBER_NAME, pt::UNICODE), PropTag::new(MEMBER_RIGHTS, pt::LONG), PropTag::new(0x0FFF, pt::BINARY)];
    let mut req = at(lid, set_columns(table_idx, &cols));
    req.extend(at(lid, query_rows(table_idx, true, 100)));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::SET_COLUMNS);
    r.skip(1).unwrap();
    let (_, rows) = parse_rows(r.rest(), &cols);
    Ok(rows
        .iter()
        .map(|r| {
            let rights = match val(&r[2]) {
                PropValue::I32(n) => *n as u32,
                other => panic!("rights {other:?}"),
            };
            let member = match val(&r[0]) {
                PropValue::I64(n) => *n,
                other => panic!("member id {other:?}"),
            };
            let entry = match val(&r[3]) {
                PropValue::Binary(b) => b.clone(),
                other => panic!("entry id {other:?}"),
            };
            (member, text(&r[1]), rights, entry)
        })
        .collect())
}

fn row_values(op: u8, vals: &[(PropTag, PropValue)]) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(op).u16(vals.len() as u16);
    for (tag, v) in vals {
        v.write_tagged(&mut w, tag.id(), Style::Rop);
    }
    w.into_vec()
}

fn modify_permissions(lid: u8, idx: u8, flags: u8, rows: &[Vec<u8>]) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(id::MODIFY_PERMISSIONS).u8(lid).u8(idx).u8(flags).u16(rows.len() as u16);
    for r in rows {
        w.bytes(r);
    }
    w.into_vec()
}

#[tokio::test]
async fn permissions_table_reads_and_modifies_the_folder_acl() {
    let e = env().await;
    let s = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    let inbox = inbox_row(&e, alice).await;
    let staff = s.create_group(NewGroup { name: "staff".into(), address: Some("staff@example.test".into()), display_name: "Staff".into(), ..Default::default() }).await.unwrap();
    s.set_folder_ace(inbox, Trustee::Default, fr::ROLE_NONE).await.unwrap();
    s.set_folder_ace(inbox, Trustee::Group(staff.id), fr::ROLE_REVIEWER).await.unwrap();
    let mut ol = Ol::start(&e, ALICE).await;
    let fid = ol.inbox();
    assert_eq!(open_on(&mut ol, 0, 0, 1, fid).await, 0);

    // Read: the Default row first, then the group.
    let rows = permissions(&mut ol, 0, 1, 2, 0).await.unwrap();
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!((rows[2].0, rows[2].1.as_str(), rows[2].2), (-1, "Anonymous", 0), "the Anonymous row is always listed");
    assert_eq!((rows[0].0, rows[0].2), (0, fr::ROLE_NONE));
    assert!(rows[0].3.is_empty());
    assert_eq!(rows[1].1, "Staff");
    assert_eq!(rows[1].2, fr::ROLE_REVIEWER);
    // The EntryID is the one the address book serves for the group.
    let gal = Gal::load(&e.state, 1252).await;
    let staff_entry = gal.find("staff@example.test").expect("group in the address list");
    match crate::gal::entry_cell(staff_entry, 1252, PropTag::new(0x0FFF, pt::BINARY)) {
        Cell::Value(PropValue::Binary(b)) => assert_eq!(b, rows[1].3, "trustee EntryID equals the NSPI one"),
        other => panic!("{other:?}"),
    }
    assert_eq!(rows[1].3, address_book_entry_id_typed(&legacy_dn("staff@example.test"), 1));

    // Add Bob as an Author by his address book EntryID, modify the group, remove nobody.
    let bob_entry = address_book_entry_id_typed(&legacy_dn(BOB), 0);
    let add = row_values(1, &[(PropTag::new(0x0FFF, pt::BINARY), PropValue::Binary(bob_entry.clone())), (PropTag::new(MEMBER_RIGHTS, pt::LONG), PropValue::I32(fr::ROLE_AUTHOR as i32))]);
    let modify = row_values(2, &[(PropTag::new(MEMBER_ID, pt::I8), PropValue::I64(rows[1].0)), (PropTag::new(MEMBER_RIGHTS, pt::LONG), PropValue::I32(fr::ROLE_EDITOR as i32))]);
    let out = ol.exec(modify_permissions(0, 1, 0, &[add, modify])).await;
    assert_eq!(code_of(&out, id::MODIFY_PERMISSIONS), 0);
    let acl: Vec<(Trustee, u32)> = s.folder_acl(inbox).await.unwrap().into_iter().map(|a| (a.trustee, a.rights & !(fr::FREE_BUSY_SIMPLE | fr::FREE_BUSY_DETAILED))).collect();
    assert!(acl.contains(&(Trustee::Account(bob), fr::ROLE_AUTHOR)), "{acl:?}");
    assert!(acl.contains(&(Trustee::Group(staff.id), fr::ROLE_EDITOR)), "{acl:?}");
    let rows = permissions(&mut ol, 0, 1, 3, 0).await.unwrap();
    let bob_row = rows.iter().find(|r| r.1 == "Bob").expect("Bob listed");
    assert_eq!(bob_row.2, fr::ROLE_AUTHOR, "a client that does not know free/busy sees none");
    assert_eq!(bob_row.3, bob_entry);
    // A free/busy aware client sees the free/busy bits the server added.
    let aware = permissions(&mut ol, 0, 1, 4, 0x02).await.unwrap();
    assert!(aware.iter().find(|r| r.1 == "Bob").unwrap().2 & fr::FREE_BUSY_SIMPLE != 0);

    // Outlook saving an appointment adds two rows with an empty EntryID (IncludeFreeBusy): Exchange skips them (lab: success).
    let acl_before = s.folder_acl(inbox).await.unwrap().len();
    let empty = row_values(1, &[(PropTag::new(0x0FFF, pt::BINARY), PropValue::Binary(Vec::new())), (PropTag::new(MEMBER_RIGHTS, pt::LONG), PropValue::I32(0))]);
    let out = ol.exec(modify_permissions(0, 1, 0x02, &[empty.clone(), empty])).await;
    assert_eq!(code_of(&out, id::MODIFY_PERMISSIONS), 0);
    assert_eq!(s.folder_acl(inbox).await.unwrap().len(), acl_before);

    // Remove Bob by member id; removing him again is ecNotFound.
    let remove = row_values(4, &[(PropTag::new(MEMBER_ID, pt::I8), PropValue::I64(bob_row.0))]);
    let out = ol.exec(modify_permissions(0, 1, 0, std::slice::from_ref(&remove))).await;
    assert_eq!(code_of(&out, id::MODIFY_PERMISSIONS), 0);
    let out = ol.exec(modify_permissions(0, 1, 0, &[remove])).await;
    assert_eq!(code_of(&out, id::MODIFY_PERMISSIONS), NOT_FOUND);
    assert!(!s.folder_acl(inbox).await.unwrap().iter().any(|a| a.trustee == Trustee::Account(bob)));
    // An empty row is invalid; ReplaceRows drops everything not named.
    let out = ol.exec(modify_permissions(0, 1, 0, &[row_values(1, &[])])).await;
    assert_eq!(code_of(&out, id::MODIFY_PERMISSIONS), ec::INVALID_PARAMETER);
    let default_row = row_values(2, &[(PropTag::new(MEMBER_ID, pt::I8), PropValue::I64(0)), (PropTag::new(MEMBER_RIGHTS, pt::LONG), PropValue::I32(fr::ROLE_REVIEWER as i32))]);
    let out = ol.exec(modify_permissions(0, 1, 1, &[default_row])).await;
    assert_eq!(code_of(&out, id::MODIFY_PERMISSIONS), 0);
    let acl = s.folder_acl(inbox).await.unwrap();
    assert_eq!(acl.len(), 1, "{acl:?}");
    assert_eq!(acl[0].trustee, Trustee::Default);

    // Bob, a mere Reviewer through Default, may read the table but not change it.
    let mut bob_ol = Ol::start(&e, BOB).await;
    let l = parse_logon(&bob_ol.exec(logon(1, 5, 1, 0x0100_0000, &legacy_dn(ALICE))).await);
    assert_eq!(open_on(&mut bob_ol, 1, 5, 6, l.fids[4]).await, 0);
    assert!(permissions(&mut bob_ol, 1, 6, 7, 0).await.is_ok());
    let out = bob_ol.exec(modify_permissions(1, 6, 1, &[])).await;
    assert_eq!(code_of(&out, id::MODIFY_PERMISSIONS), ACCESS_DENIED);
}

#[tokio::test]
async fn public_folder_logon_browses_the_tree_and_enforces_folder_acls() {
    let e = env().await;
    let s = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let root = s.public_root().await.unwrap();
    s.set_folder_ace(root.id, Trustee::Default, fr::ROLE_REVIEWER).await.unwrap();
    let news = s.create_public_folder(root.id, "Announcements", "IPF.Note").await.unwrap();
    let secret = s.create_public_folder(root.id, "Board", "IPF.Note").await.unwrap();
    s.remove_folder_ace(secret.id, Trustee::Default).await.unwrap();
    s.set_folder_ace(secret.id, Trustee::Account(alice), fr::ROLE_OWNER).await.unwrap();
    let public = s.public_account().await.unwrap();
    s.append_message(public.id, news.id, &mail("Carol <carol@example.test>", "all@example.test", "Holiday", "closed"), ex_store::Flags::default(), &[], Some(delivery(2023, 1, 10))).await.unwrap();

    for (user, may_see_board) in [(BOB, false), (ALICE, true)] {
        let mut ol = Ol::start(&e, user).await;
        // A public logon (no Private flag, OpenFlags.Public).
        let out = ol.exec(logon(1, 5, 0, 0x02, "")).await;
        let mut r = Reader::new(&out);
        let rsp = Rsp::next(&mut r, id::LOGON);
        assert_eq!(rsp.code, 0, "public logon for {user}");
        let mut b = rsp.r;
        assert_eq!(b.u8().unwrap() & 1, 0, "LogonFlags: not private");
        let fids: Vec<StoreId> = (0..13).map(|_| StoreId::read(&mut b).unwrap()).collect();
        assert_eq!(fids[1], fid_for_folder_row(root.id), "IPM subtree");
        assert!(fids[2].globcnt != 0 && fids[3].globcnt != 0, "NON_IPM_SUBTREE and EFORMS REGISTRY exist");
        assert_eq!(fids[4].globcnt, 0, "unused slots are empty");
        b.u16().unwrap();
        b.guid().unwrap();
        b.guid().unwrap();
        assert!(b.is_empty(), "nothing after the PerUserReadGuid");

        // Hierarchy of the IPM subtree: only the folders the user may see.
        assert_eq!(open_on(&mut ol, 1, 5, 6, fids[1]).await, 0);
        let cols = [crate::ptags::DISPLAY_NAME];
        let mut req = at(1, hierarchy_table(6, 7, 0));
        req.extend(at(1, set_columns(7, &cols)));
        req.extend(at(1, query_rows(7, true, 100)));
        let out = ol.exec(req).await;
        let mut r = Reader::new(&out);
        Rsp::next(&mut r, id::GET_HIERARCHY_TABLE);
        r.skip(4).unwrap();
        Rsp::next(&mut r, id::SET_COLUMNS);
        r.skip(1).unwrap();
        let (_, rows) = parse_rows(r.rest(), &cols);
        let names: Vec<String> = rows.iter().map(|r| text(&r[0])).collect();
        assert!(names.contains(&"Announcements".to_string()), "{names:?}");
        assert_eq!(names.contains(&"Board".to_string()), may_see_board, "{names:?}");

        // Reading a public folder, and the one the user has no entry for.
        assert_eq!(open_on(&mut ol, 1, 5, 8, fid_for_folder_row(news.id)).await, 0);
        assert_eq!(subjects(&mut ol, 1, 8, 9).await.unwrap(), vec!["Holiday"]);
        let board = open_on(&mut ol, 1, 5, 10, fid_for_folder_row(secret.id)).await;
        assert_eq!(board == 0, may_see_board, "Board for {user}");
        if !may_see_board {
            assert_eq!(board, ACCESS_DENIED);
        }
        // Create a message where only Create would allow it: Reviewers cannot.
        let out = ol.exec(at(1, create_message(8, 11, fid_for_folder_row(news.id)))).await;
        assert_eq!(code_of(&out, id::CREATE_MESSAGE), ACCESS_DENIED);
    }
}

#[tokio::test]
async fn address_list_has_shared_mailboxes_rooms_groups_and_contacts_with_their_display_types() {
    let e = env().await;
    let s = &e.state.store;
    let shared = shared_mailbox(&e, &[]).await;
    let room = s.create_account_kind("boardroom@example.test", "Board Room", AccountKind::Room, None).await.unwrap();
    s.set_attr(room.id, "capacity", "12", Source::default()).await.unwrap();
    s.create_account_kind("projector@example.test", "Projector", AccountKind::Equipment, None).await.unwrap();
    s.create_group(NewGroup { name: "staff".into(), address: Some("staff@example.test".into()), display_name: "Staff".into(), ..Default::default() }).await.unwrap();
    s.create_group(NewGroup { name: "rooms".into(), address: Some("rooms@example.test".into()), display_name: "All Rooms".into(), room_list: true, ..Default::default() }).await.unwrap();
    s.create_contact("dave@partner.test", "Dave Partner").await.unwrap();
    let _ = shared;

    let gal = Gal::load(&e.state, 1252).await;
    let int = |addr: &str, id: u16| match crate::gal::entry_cell(gal.find(addr).unwrap_or_else(|| panic!("{addr} missing")), 1252, PropTag::new(id, pt::LONG)) {
        Cell::Value(PropValue::I32(n)) => n,
        other => panic!("{addr} {id:#x}: {other:?}"),
    };
    // PidTagDisplayType (0x3900), PidTagDisplayTypeEx (0x3905), PidTagObjectType (0x0FFE).
    assert_eq!((int(ALICE, 0x3900), int(ALICE, 0x3905), int(ALICE, 0x0FFE)), (0, 0x4000_0000, 6));
    assert_eq!((int(SHARED, 0x3900), int(SHARED, 0x3905)), (0, 0x4000_0000), "a shared mailbox is a mailbox user");
    assert_eq!((int("boardroom@example.test", 0x3900), int("boardroom@example.test", 0x3905)), (0, 0x4000_0007));
    assert_eq!(int("boardroom@example.test", 0x0807), 12, "room capacity");
    assert_eq!((int("projector@example.test", 0x3900), int("projector@example.test", 0x3905)), (0, 8));
    assert_eq!((int("staff@example.test", 0x3900), int("staff@example.test", 0x3905), int("staff@example.test", 0x0FFE)), (1, 0x4000_0009, 8));
    assert_eq!((int("rooms@example.test", 0x3900), int("rooms@example.test", 0x3905)), (1, 15), "room list");
    assert_eq!((int("dave@partner.test", 0x3900), int("dave@partner.test", 0x3905)), (6, 6));
    // Hidden entries stay out of the list.
    s.set_account_hidden(room.id, true).await.unwrap();
    assert!(Gal::load(&e.state, 1252).await.find("boardroom@example.test").is_none());
}

/// GetPropertiesSpecific on the object at handle index `idx` of logon `lid`.
async fn props_of(ol: &mut Ol<'_>, lid: u8, idx: u8, tags: &[PropTag]) -> Vec<Cell> {
    let out = ol.exec(at(lid, get_props(idx, tags))).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC);
    assert_eq!(rsp.code, 0, "GetPropertiesSpecific");
    let mut b = rsp.r;
    crate::props::read_row(&mut b, tags, Style::Rop).unwrap()
}

fn int(c: &Cell) -> Option<i64> {
    match c {
        Cell::Value(PropValue::I32(v)) => Some(i64::from(*v)),
        _ => None,
    }
}

fn not_found(c: &Cell) -> bool {
    matches!(c, Cell::Error(e) if *e == NOT_FOUND)
}

#[tokio::test]
async fn folder_properties_follow_exchange() {
    use crate::ptags as t;
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let tags = [t::FOLDER_TYPE, t::FOLDER_FLAGS, t::DISPLAY_NAME, t::ACCESS, t::RIGHTS, t::ENTRY_ID, t::OBJECT_TYPE, t::ACCESS_LEVEL, t::RECORD_KEY, t::INSTANCE_KEY, t::CONTAINER_CLASS];
    // Logon FIDs: Root, Deferred Action, Spooler Queue, IPM subtree, Inbox, ..., Common Views (8).
    let want: [(usize, i64, i64); 5] = [(0, 0, 0), (3, 1, 5), (4, 1, 5), (2, 2, 2), (8, 1, 4)];
    for (n, (fid_idx, ftype, flags)) in want.into_iter().enumerate() {
        let fid = ol.fids[fid_idx];
        assert_eq!(open_on(&mut ol, 0, 0, 1 + n as u8, fid).await, 0);
        let row = props_of(&mut ol, 0, 1 + n as u8, &tags).await;
        assert_eq!(int(&row[0]), Some(ftype), "PidTagFolderType of folder {fid_idx}");
        assert_eq!(int(&row[1]), Some(flags), "PidTagFolderFlags of folder {fid_idx}");
        // The owner: every right, so every access flag.
        assert_eq!(int(&row[3]), Some(0x3F), "PidTagAccess");
        assert_eq!(int(&row[4]), Some(0x7FB), "PidTagRights");
        // Client-side properties are "not found" from GetProps (ClientSideProperties.FolderInstance).
        for c in &row[5..10] {
            assert!(not_found(c), "client side property returned: {c:?}");
        }
    }
    // The root has an empty name and no container class.
    let row = props_of(&mut ol, 0, 1, &tags).await;
    assert!(matches!(&row[2], Cell::Value(PropValue::Unicode(s)) if s.is_empty()), "{:?}", row[2]);
    assert!(not_found(&row[10]));
}

#[tokio::test]
async fn a_delegates_access_and_rights_properties_are_computed_from_the_acl() {
    use crate::ptags as t;
    let e = env().await;
    let s = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    seed_inbox(&e, alice).await;
    let inbox = inbox_row(&e, alice).await;
    s.set_folder_ace(inbox, Trustee::Account(bob), fr::ROLE_REVIEWER).await.unwrap();
    let mut ol = Ol::start(&e, BOB).await;
    let l = parse_logon(&ol.exec(logon(1, 5, 1, 0x0100_0000, &legacy_dn(ALICE))).await);
    assert_eq!(open_on(&mut ol, 1, 5, 6, l.fids[4]).await, 0);
    let row = props_of(&mut ol, 1, 6, &[t::ACCESS, t::RIGHTS]).await;
    assert_eq!(int(&row[0]), Some(0x02));
    assert_eq!(int(&row[1]), Some(i64::from((fr::ROLE_REVIEWER | fr::VISIBLE) & 0x7FB)));
}

#[tokio::test]
async fn new_messages_start_read_and_unsent_like_exchange() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let inbox = ol.inbox();
    let mut req = open_folder(0, 1, inbox);
    req.extend(create_message(1, 2, inbox));
    req.extend(set_props(2, &[(t_subject(), PropValue::Unicode("made by a client".into()))]));
    req.extend(save_changes(2, 2));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    Rsp::next(&mut r, id::CREATE_MESSAGE);
    r.skip(1).unwrap();
    Rsp::next(&mut r, id::SET_PROPERTIES);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::SAVE_CHANGES_MESSAGE).code, 0);
    let items = e.state.store.items(alice, inbox_row(&e, alice).await).await.unwrap();
    let it = items.iter().find(|i| i.subject == "made by a client").expect("saved");
    assert!(it.flags.contains(ex_store::Flags::SEEN), "Read is set on a new message");
    assert!(it.flags.contains(ex_store::Flags::DRAFT), "and so is Unsent");
}

#[tokio::test]
async fn message_access_properties_are_computed_from_the_rights_on_the_message() {
    use crate::ptags as t;
    let e = env().await;
    let s = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    let ids = seed_inbox(&e, alice).await;
    let inbox = inbox_row(&e, alice).await;
    let mut owner = Ol::start(&e, ALICE).await;
    let mut req = open_folder(0, 1, owner.inbox());
    req.extend(open_message(0, 2, owner.inbox(), mid_for_item_row(ids[0])));
    owner.exec(req).await;
    // Owner: Read | Modify | Delete, and write access.
    let row = props_of(&mut owner, 0, 2, &[t::ACCESS, t::ACCESS_LEVEL, t::OBJECT_TYPE, t::INSTANCE_KEY, t::RECORD_KEY]).await;
    assert_eq!(int(&row[0]), Some(7));
    assert_eq!(int(&row[1]), Some(1));
    assert!(not_found(&row[2]) && not_found(&row[3]) && not_found(&row[4]), "client side properties");
    // A reviewer reads only.
    s.set_folder_ace(inbox, Trustee::Account(bob), fr::ROLE_REVIEWER).await.unwrap();
    let mut ol = Ol::start(&e, BOB).await;
    let l = parse_logon(&ol.exec(logon(1, 5, 1, 0x0100_0000, &legacy_dn(ALICE))).await);
    let mut req = at(1, open_folder(0, 6, l.fids[4]));
    req.extend(at(1, open_message(6, 7, l.fids[4], mid_for_item_row(ids[0]))));
    ol.exec(req).await;
    let row = props_of(&mut ol, 1, 7, &[t::ACCESS, t::ACCESS_LEVEL]).await;
    assert_eq!(int(&row[0]), Some(2));
    assert_eq!(int(&row[1]), Some(0));
}

#[tokio::test]
async fn creator_and_times_are_stored_with_the_message() {
    use crate::ptags as t;
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, alice).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let inbox = ol.inbox();
    // A message that arrived long ago was created when it was stored, not when it was sent or received;
    // Exchange keeps both times per message (`TopMessage`).
    let mut req = open_folder(0, 1, inbox);
    req.extend(open_message(0, 2, inbox, mid_for_item_row(ids[0])));
    ol.exec(req).await;
    let row = props_of(&mut ol, 0, 2, &[t::CREATION_TIME, t::LAST_MODIFICATION_TIME, t::CREATOR_NAME]).await;
    let since_2024 = pv::filetime(chrono::DateTime::parse_from_rfc3339("2024-01-01T00:00:00Z").unwrap().with_timezone(&chrono::Utc));
    for c in &row[..2] {
        assert!(matches!(c, Cell::Value(PropValue::SysTime(ft)) if *ft > since_2024), "{c:?}");
    }
    assert!(not_found(&row[2]), "delivered mail has no recorded creator");

    // A client-created message records its creator, and the times the client set are kept.
    let created = pv::filetime(chrono::DateTime::parse_from_rfc3339("2001-02-03T04:05:06Z").unwrap().with_timezone(&chrono::Utc));
    let mut req = create_message(1, 3, inbox);
    req.extend(set_props(3, &[(t_subject(), PropValue::Unicode("times".into())), (t::CREATION_TIME, PropValue::SysTime(created))]));
    req.extend(save_changes(3, 3));
    let mut all = open_folder(0, 1, inbox);
    all.extend(req);
    ol.exec(all).await;
    let items = e.state.store.items(alice, inbox_row(&e, alice).await).await.unwrap();
    let it = items.iter().find(|i| i.subject == "times").expect("saved");
    let meta = e.state.store.item_ics(alice, it.id).await.unwrap().meta;
    assert_eq!(meta.creator, Some(alice));
    assert_eq!(meta.created_ms, pv::from_filetime(created).unwrap().timestamp_millis());
    assert!(meta.modified_ms > meta.created_ms, "the modification time is the save");
    let mut req = open_folder(0, 1, inbox);
    req.extend(open_message(0, 2, inbox, mid_for_item_row(it.id)));
    ol.exec(req).await;
    let row = props_of(&mut ol, 0, 2, &[t::CREATION_TIME, t::CREATOR_NAME]).await;
    assert!(matches!(&row[0], Cell::Value(PropValue::SysTime(ft)) if *ft == created));
    assert!(matches!(&row[1], Cell::Value(PropValue::Unicode(n)) if !n.is_empty()));
}

#[tokio::test]
async fn releasing_the_logon_frees_its_spooler_locks() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, alice).await;
    let mid = mid_for_item_row(ids[0]);
    let lock = || {
        let mut w = Writer::new();
        hdr(&mut w, id::SPOOLER_LOCK_MESSAGE, 0, None);
        mid.write(&mut w);
        w.u8(0);
        w.into_vec()
    };
    let mut a = Ol::start(&e, ALICE).await;
    let mut b = Ol::start(&e, ALICE).await;
    a.exec(simple(id::SET_SPOOLER, 0, &[])).await;
    b.exec(simple(id::SET_SPOOLER, 0, &[])).await;
    assert_eq!(code_of(&a.exec(lock()).await, id::SPOOLER_LOCK_MESSAGE), 0);
    assert_eq!(code_of(&b.exec(lock()).await, id::SPOOLER_LOCK_MESSAGE), 0x8004_0601);
    // RopRelease of the logon object: the lock goes with the logon (an abandoned MapiLogon), and so do the rights.
    let mut rel = Writer::new();
    rel.u8(id::RELEASE).u8(0).u8(0);
    a.exec(rel.into_vec()).await;
    assert_eq!(code_of(&b.exec(lock()).await, id::SPOOLER_LOCK_MESSAGE), 0);
}

#[tokio::test]
async fn deferred_action_updates_need_the_right_to_change_the_dams_and_delete_the_message() {
    let e = env().await;
    let s = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    let ids = seed_inbox(&e, alice).await;
    let inbox = inbox_row(&e, alice).await;
    s.set_folder_ace(inbox, Trustee::Account(bob), fr::ROLE_REVIEWER).await.unwrap();
    let original = mid_for_item_row(ids[0]);
    let server_id = ex_rules::props::ServerId { fid: fid_for_folder_row(inbox), mid: original, instance: 0 }.encode();
    // A DAM of Alice's naming the message.
    let dam_folder = s.special_folder(alice, "deferredaction").await.unwrap().id;
    let mut owner = Ol::start(&e, ALICE).await;
    let dam = fid_for_folder_row(dam_folder);
    let mut req = open_folder(0, 1, dam);
    req.extend(create_message(1, 2, dam));
    req.extend(set_props(2, &[(PropTag::new(0x001A, pt::UNICODE), PropValue::Unicode("IPM.Rule.Message".into())), (PropTag::new(0x6741, pt::SVREID), PropValue::ServerId(server_id.clone()))]));
    req.extend(save_changes(3, 2));
    owner.exec(req).await;
    let dam_item = s.items(alice, dam_folder).await.unwrap().remove(0);
    // Bob, a Reviewer of the Inbox, may neither change the DAM nor delete the message.
    let mut ol = Ol::start(&e, BOB).await;
    let l = parse_logon(&ol.exec(logon(1, 5, 1, 0x0100_0000, &legacy_dn(ALICE))).await);
    assert_eq!(l.code, 0);
    let mut w = Writer::new();
    w.u8(id::UPDATE_DEFERRED_ACTION_MESSAGES).u8(1).u8(5);
    w.u16(server_id.len() as u16).bytes(&server_id).u16(5).bytes(&[0, 1, 2, 3, 4]);
    assert_eq!(code_of(&ol.exec(w.into_vec()).await, id::UPDATE_DEFERRED_ACTION_MESSAGES), ACCESS_DENIED);
    assert!(s.items(alice, inbox).await.unwrap().iter().any(|i| i.id == ids[0]), "the message is still there");
    assert!(!pv::from_blobs(&s.item_overlay(alice, dam_item.id).await.unwrap()).contains_key(&0x6646), "the DAM is not patched");
}

#[tokio::test]
async fn public_logon_answers_owning_servers_and_ghosting_for_its_folders() {
    let e = env().await;
    let s = &e.state.store;
    let root = s.public_root().await.unwrap();
    s.set_folder_ace(root.id, Trustee::Default, fr::ROLE_REVIEWER).await.unwrap();
    let news = s.create_public_folder(root.id, "Announcements", "IPF.Note").await.unwrap();
    let mut ol = Ol::start(&e, BOB).await;
    assert_eq!(parse_logon(&ol.exec(logon(1, 5, 0, 0x02, "")).await).code, 0);
    let owning = |fid: StoreId| {
        let mut w = Writer::new();
        w.u8(id::GET_OWNING_SERVERS).u8(1).u8(5);
        fid.write(&mut w);
        w.into_vec()
    };
    let ghosted = |fid: StoreId| {
        let mut w = Writer::new();
        w.u8(id::PUBLIC_FOLDER_IS_GHOSTED).u8(1).u8(5);
        fid.write(&mut w);
        w.into_vec()
    };
    // A zero folder id is ecInvalidParam, an unknown folder ecNotFound.
    assert_eq!(code_of(&ol.exec(owning(StoreId::new(1, 0))).await, id::GET_OWNING_SERVERS), ec::INVALID_PARAMETER);
    assert_eq!(code_of(&ol.exec(owning(fid_for_folder_row(999_999))).await, id::GET_OWNING_SERVERS), NOT_FOUND);
    assert_eq!(code_of(&ol.exec(ghosted(fid_for_folder_row(999_999))).await, id::PUBLIC_FOLDER_IS_GHOSTED), NOT_FOUND);
    // One replica, one cheap replica: the personalized server `<guid>@<domain>` with the public database below it.
    let out = ol.exec(owning(fid_for_folder_row(news.id))).await;
    let mut rsp = Rsp::next(&mut Reader::new(&out), id::GET_OWNING_SERVERS);
    assert_eq!(rsp.code, 0);
    assert_eq!((rsp.r.u16().unwrap(), rsp.r.u16().unwrap()), (1, 1));
    let dn = String::from_utf8(rsp.r.cstr().unwrap().to_vec()).unwrap();
    assert!(dn.contains("/cn=Configuration/cn=Servers/cn=") && dn.ends_with("/cn=Microsoft Public MDB"), "{dn}");
    assert!(dn.rsplit('/').nth(1).unwrap().contains('@'), "{dn}");
    assert_eq!(rsp.r.remaining(), 0);
    // The content is here: not ghosted.
    let out = ol.exec(ghosted(fid_for_folder_row(news.id))).await;
    let mut rsp = Rsp::next(&mut Reader::new(&out), id::PUBLIC_FOLDER_IS_GHOSTED);
    assert_eq!((rsp.code, rsp.r.u8().unwrap(), rsp.r.remaining()), (0, 0, 0));
}

#[tokio::test]
async fn logon_finds_a_mailbox_by_the_x500_address_holding_its_old_legacy_dn() {
    let e = env().await;
    let shared = shared_mailbox(&e, &[(ALICE, mailbox_rights::FULL_ACCESS)]).await;
    let old = "/o=Old/ou=First Administrative Group/cn=Recipients/cn=shared";
    e.state.store.set_attr(shared, "x500_addresses", old, Source::Local).await.unwrap();
    let mut ol = Ol::start(&e, ALICE).await;
    for essdn in [old.to_owned(), old.to_ascii_uppercase()] {
        let l = parse_logon(&ol.exec(logon(1, 5, 1, 0x0100_0000, &essdn)).await);
        assert_eq!(l.code, 0, "{essdn}");
        assert_eq!(l.fids[4], fid_for_folder_row(inbox_row(&e, shared).await), "the shared Inbox");
    }
    let l = parse_logon(&ol.exec(logon(2, 6, 1, 0x0100_0000, "/o=Old/cn=Recipients/cn=nobody")).await);
    assert_ne!(l.code, 0, "an unknown DN is no mailbox");
}

#[tokio::test]
async fn public_logon_reads_and_writes_the_per_user_read_state_of_a_folder() {
    use crate::ics::{Idset, ReplGuidSets, parse_replguid, write_replguid};
    let e = env().await;
    let s = &e.state.store;
    let root = s.public_root().await.unwrap();
    s.set_folder_ace(root.id, Trustee::Default, fr::ROLE_REVIEWER).await.unwrap();
    let news = s.create_public_folder(root.id, "Announcements", "IPF.Note").await.unwrap();
    let public = s.public_account().await.unwrap();
    s.append_message(public.id, news.id, &mail("Carol <carol@example.test>", "all@example.test", "One", "x"), ex_store::Flags::default(), &[], Some(delivery(2023, 1, 10))).await.unwrap();
    s.append_message(public.id, news.id, &mail("Carol <carol@example.test>", "all@example.test", "Two", "y"), ex_store::Flags::default(), &[], Some(delivery(2023, 1, 11))).await.unwrap();
    let bob = account_id(&e, BOB).await;
    let items = s.ics_items(public.id, news.id, None).await.unwrap().1;
    assert_eq!(items.len(), 2);
    let mut ol = Ol::start(&e, BOB).await;
    assert_eq!(parse_logon(&ol.exec(logon(1, 5, 0, 0x02, "")).await).code, 0);
    let l = public_ltid(&e, public.id, news.id).await;
    let read = |l: &crate::ids::LongTermId| {
        let mut w = Writer::new();
        w.u8(id::READ_PER_USER_INFORMATION).u8(1).u8(5);
        l.write(&mut w);
        w.u8(0).u32(0).u16(0);
        w.into_vec()
    };
    let write = |l: &crate::ids::LongTermId, data: &[u8]| {
        let mut w = Writer::new();
        w.u8(id::WRITE_PER_USER_INFORMATION).u8(1).u8(5);
        l.write(&mut w);
        w.u8(1).u32(0).u16(data.len() as u16).bytes(data);
        w.into_vec()
    };
    let fetch = async |ol: &mut Ol<'_>| {
        let out = ol.exec(read(&l)).await;
        let mut rsp = Rsp::next(&mut Reader::new(&out), id::READ_PER_USER_INFORMATION);
        assert_eq!(rsp.code, 0);
        assert_eq!(rsp.r.u8().unwrap(), 1);
        let n = usize::from(rsp.r.u16().unwrap());
        rsp.r.bytes(n).unwrap().to_vec()
    };
    // Nothing read yet: the empty set.
    assert!(fetch(&mut ol).await.is_empty());
    // One message read by Bob: its change number is in the resident set (the replica GUID is the logon's).
    s.set_public_read(bob, items[0].item.id, true).await.unwrap();
    let sets = parse_replguid(&fetch(&mut ol).await).unwrap();
    assert_eq!(sets.len(), 1);
    assert_eq!(sets.values().next().unwrap().values().collect::<Vec<_>>(), vec![items[0].meta.change_cn as u64]);
    let guid = *sets.keys().next().unwrap();
    // Writing a set replaces the read state: the second message read, the first unread.
    let mut up = ReplGuidSets::new();
    up.insert(guid, Idset::from_values([items[1].meta.change_cn as u64]));
    assert_eq!(code_of(&ol.exec(write(&l, &write_replguid(&up))).await, id::WRITE_PER_USER_INFORMATION), 0);
    assert!(!s.public_item_read(bob, items[0].item.id).await.unwrap());
    assert!(s.public_item_read(bob, items[1].item.id).await.unwrap());
    // A folder that does not exist is ecObjectDeleted.
    let gone = public_ltid(&e, public.id, 999_999).await;
    assert_eq!(code_of(&ol.exec(write(&gone, &write_replguid(&up))).await, id::WRITE_PER_USER_INFORMATION), 0x8004_010A);
}

/// The long term id of a public folder: the replica GUID is the public mailbox's.
async fn public_ltid(e: &Env, public: i64, folder_row: i64) -> crate::ids::LongTermId {
    let acct = e.state.store.account(public).await.unwrap();
    let identity = crate::ids::MailboxIdentity::new(acct.id, &acct.primary_address, &acct.display_name, &e.state.config.hostname);
    identity.long_term_id(fid_for_folder_row(folder_row)).unwrap()
}

/// The store's error codes for a public folder's limits (MapiMailboxShape.PerformMailboxShapeQuotaCheck,
/// MapiMessage.EnforceMaxSaveSize on every save), and PublicFolderSession.IsValidOperation: a client cannot set them.
#[tokio::test]
async fn public_folder_limits_give_exchange_errors_and_a_client_cannot_set_them() {
    use ex_store::pflimits::{MAX_ITEM, PROHIBIT_POST};
    let e = env().await;
    let s = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let root = s.public_root().await.unwrap();
    let f = s.create_public_folder(root.id, "Posts", "IPF.Note").await.unwrap();
    s.set_folder_ace(f.id, Trustee::Account(alice), fr::ROLE_OWNER).await.unwrap();
    let public = s.public_account().await.unwrap().id;
    let big = mail("Carol <carol@example.test>", "all@example.test", "Big", &"x".repeat(2 << 20));
    let item = s.append_message(public, f.id, &big, ex_store::Flags::default(), &[], Some(delivery(2023, 1, 10))).await.unwrap();

    let mut ol = Ol::start(&e, ALICE).await;
    ol.exec(logon(1, 5, 0, 0x02, "")).await;
    let fid = fid_for_folder_row(f.id);
    assert_eq!(open_on(&mut ol, 1, 5, 6, fid).await, 0);

    // The folder's limit properties are refused; nothing is stored.
    let out = ol.exec(at(1, set_props(6, &[(PropTag::new(0x6699, pt::LONG), PropValue::I32(1))]))).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::SET_PROPERTIES);
    let mut b = rsp.r;
    assert_eq!((b.u16().unwrap(), b.u16().unwrap()), (1, 0), "one problem, at index 0");
    assert_eq!((b.u32().unwrap(), b.u32().unwrap()), (0x6699_0003, ACCESS_DENIED));
    assert!(s.folder_overlay(public, f.id).await.unwrap().iter().all(|p| p.tag != 0x6699_0003));

    // A later save of a message over MaxItemSize: ecMaxSubmissionExceeded.
    s.set_pf_limits(f.id, &[(MAX_ITEM, 0)], &[]).await.unwrap();
    let out = ol.exec(at(1, open_message_mode(5, 7, fid, mid_for_item_row(item.id), 1))).await;
    assert_eq!(code_of(&out, id::OPEN_MESSAGE), 0);
    ol.exec(at(1, set_props(7, &[(crate::ptags::SUBJECT, PropValue::Unicode("changed".into()))]))).await;
    let out = ol.exec(at(1, save_changes(6, 7))).await;
    assert_eq!(code_of(&out, id::SAVE_CHANGES_MESSAGE), 0x04DA);

    // A new message in a folder over ProhibitPostQuota: ecQuotaExceeded.
    s.set_pf_limits(f.id, &[(PROHIBIT_POST, 0)], &[MAX_ITEM]).await.unwrap();
    let out = ol.exec(at(1, create_message(5, 8, fid))).await;
    assert_eq!(code_of(&out, id::CREATE_MESSAGE), 0);
    let out = ol.exec(at(1, save_changes(6, 8))).await;
    assert_eq!(code_of(&out, id::SAVE_CHANGES_MESSAGE), 0x04D9);
}
