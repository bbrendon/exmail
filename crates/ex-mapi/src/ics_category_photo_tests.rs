//! What cached-mode Outlook is sent and sends for categories set by another client, contact photos and the files of
//! contacts and tasks. The uploads are in the order Outlook sends them: ImportMessageChange, CreateAttachment,
//! SetProperties and SaveChangesAttachment for each attachment, SetProperties and SaveChangesMessage.

use super::*;

/// The message changes of a complete download of `folder`.
async fn changes(c: &mut Cl<'_>, folder: StoreId) -> Vec<Chg> {
    let s = outlook_contents_download(c, folder).await;
    c.release(9).await;
    parse_stream(&s).changes
}

/// The value the download names `PS_PUBLIC_STRINGS "Keywords"`.
async fn keywords_downloaded(c: &mut Cl<'_>, folder: StoreId) -> Option<(u16, PropValue)> {
    let s = outlook_contents_download(c, folder).await;
    c.release(9).await;
    let mut p = FxParser::default();
    p.push(&s);
    let key = crate::view::keywords_def().key();
    let mut found = None;
    while let Some(t) = p.next().expect("stream parses") {
        if let Tok::Prop { tag, name: Some(n), value } = t
            && n == key
        {
            found = Some((tag.ptype(), value));
        }
    }
    found
}

#[tokio::test]
async fn categories_set_by_another_client_are_downloaded() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap().id;
    let fid = crate::ids::fid_for_folder_row(inbox);
    let row = store.append_message(acct, inbox, &mail("ZZ cat", "words"), Flags::SEEN, &[], None).await.unwrap().id;
    let mut c = Cl::start(&e).await;
    assert_eq!(keywords_downloaded(&mut c, fid).await, None);
    // What EWS UpdateItem of item:Categories stores.
    store.set_flags(acct, row, Flags::SEEN, Some(&["Blue Category".to_string(), "$Forwarded".to_string()])).await.unwrap();
    assert_eq!(keywords_downloaded(&mut c, fid).await, Some((pt::UNICODE | 0x1000, PropValue::MvUnicode(vec!["Blue Category".into()]))));
    store.set_flags(acct, row, Flags::SEEN, Some(&[])).await.unwrap();
    assert_eq!(keywords_downloaded(&mut c, fid).await, None);
    // A contact whose categories are in its model only.
    let contacts = store.folder_by_role(acct, FolderRole::Contacts).await.unwrap().id;
    let card = ex_pim::Contact { display_name: "ZZ card".into(), categories: vec!["Red Category".into()], ..Default::default() };
    store.create_item(acct, contacts, ex_store::NewItem { item_class: "IPM.Contact".into(), subject: "ZZ card".into(), props: card.to_props(), flags: Flags::SEEN, keywords: vec![] }).await.unwrap();
    let got = keywords_downloaded(&mut c, crate::ids::fid_for_folder_row(contacts)).await;
    assert_eq!(got, Some((pt::UNICODE | 0x1000, PropValue::MvUnicode(vec!["Red Category".into()]))));
}

struct File<'a> {
    name: &'a str,
    data: &'a [u8],
    photo: bool,
}

fn photo(data: &[u8]) -> File<'_> {
    File { name: "ContactPicture.jpg", data, photo: true }
}

fn file(name: &str) -> File<'_> {
    File { name, data: name.as_bytes(), photo: false }
}

async fn upload(c: &mut Mirror<'_>, copy: &Copy, props: &[(PropTag, PropValue)], files: &[File<'_>]) {
    assert_eq!(c.import(0, &Mirror::values(copy)).await, 0);
    for f in files {
        c.c.ok(vec![id::CREATE_ATTACHMENT, 0, 3, 4]).await;
        let mut set = vec![
            (PropTag::new(0x3705, pt::LONG), PropValue::I32(1)),
            (PropTag::new(0x3707, pt::UNICODE), PropValue::Unicode(f.name.into())),
            (PropTag::new(0x3701, pt::BINARY), PropValue::Binary(f.data.to_vec())),
        ];
        if f.photo {
            set.push((PropTag::new(0x7FFE, pt::BOOLEAN), PropValue::Bool(true)));
            set.push((PropTag::new(0x7FFF, pt::BOOLEAN), PropValue::Bool(true)));
        }
        c.c.ok(crate::scenario_tests::set_props(4, &set)).await;
        c.c.ok(vec![id::SAVE_CHANGES_ATTACHMENT, 0, 5, 4, 0x0A]).await;
        c.c.release(4).await;
    }
    c.c.ok(crate::scenario_tests::set_props(3, props)).await;
    let mut w = Writer::new();
    w.u8(id::SAVE_CHANGES_MESSAGE).u8(0).u8(5).u8(3).u8(0x0C);
    c.c.ok(w.into_vec()).await;
    c.c.release(3).await;
}

/// Name, data and `PidTagAttachmentContactPhoto` of the attachments of a downloaded change.
fn attached(c: &Chg) -> Vec<(String, Vec<u8>, bool)> {
    let mut v: Vec<_> = c
        .atts
        .iter()
        .map(|a| {
            let Some(PropValue::Binary(data)) = get(&a.props, 0x3701) else { panic!("no data: {:?}", a.props) };
            (text(&a.props, 0x3707), data.clone(), matches!(get(&a.props, 0x7FFF), Some(PropValue::Bool(true))))
        })
        .collect();
    v.sort();
    v
}

/// Outlook adds a photo to a contact, changes it, removes it; a file beside it stays.
#[tokio::test]
async fn a_contact_photo_added_in_outlook_is_stored_and_removed_again() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let folder = store.folder_by_role(acct, FolderRole::Contacts).await.unwrap().id;
    let fid = crate::ids::fid_for_folder_row(folder);
    let me = test_env(&e, acct).await;
    let has_def = crate::named_defs::LID_HAS_PICTURE;
    me.named.ids_for(store, acct, &[has_def.key()], true).await;
    let has = PropTag::new(me.named.id_of(&has_def).unwrap(), pt::BOOLEAN);
    let mut c = Mirror::start(&e, folder).await;
    let new = c.new_message();
    let base = [class("IPM.Contact"), subject("ZZ Contact")];
    upload(&mut c, &new, &base, &[]).await;
    let row = store.item_by_source_key(acct, &new.key).await.unwrap().unwrap();
    let contact = async || ex_pim::Contact::from_props(&store.item(acct, row).await.unwrap().props);
    let jpeg: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3];
    let with = [base[0].clone(), base[1].clone(), (has, PropValue::Bool(true))];

    let edit = c.change(&new, new.time + HOUR);
    upload(&mut c, &edit, &with, &[photo(jpeg), file("cv.txt")]).await;
    let now = contact().await;
    assert_eq!(now.picture.as_deref(), Some("/9j/4AECAw=="));
    assert_eq!(now.attachments.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["cv.txt"]);
    let mut other = Cl::start(&e).await;
    let got = changes(&mut other, fid).await.pop().unwrap();
    assert_eq!(attached(&got), [("ContactPicture.jpg".to_string(), jpeg.to_vec(), true), ("cv.txt".to_string(), b"cv.txt".to_vec(), false)]);
    assert_eq!(get(&got.body, has.id()), Some(&PropValue::Bool(true)));
    assert!(got.atts.iter().any(|a| get(&a.props, 0x7FFE) == Some(&PropValue::Bool(true))), "the photo is hidden");
    // Opened again: the two attachments have numbers of their own.
    let m = crate::rop_msg::load_message(&me, folder, row).await.unwrap();
    let mut numbers: Vec<u32> = m.atts.iter().map(|(n, _, _)| *n).collect();
    numbers.dedup();
    assert_eq!(numbers.len(), 2);

    // The photo removed.
    let edit = c.change(&edit, edit.time + HOUR);
    let without = [base[0].clone(), base[1].clone(), (has, PropValue::Bool(false))];
    upload(&mut c, &edit, &without, &[file("cv.txt")]).await;
    let now = contact().await;
    assert_eq!((now.picture, now.attachments.len()), (None, 1));
    let got = changes(&mut other, fid).await.pop().unwrap();
    assert_eq!(attached(&got), [("cv.txt".to_string(), b"cv.txt".to_vec(), false)]);
    assert_eq!(get(&got.body, has.id()), Some(&PropValue::Bool(false)));
}

#[tokio::test]
async fn files_outlook_attaches_to_a_task_are_stored_and_downloaded() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let folder = store.folder_by_role(acct, FolderRole::Tasks).await.unwrap().id;
    let fid = crate::ids::fid_for_folder_row(folder);
    let mut c = Mirror::start(&e, folder).await;
    let new = c.new_message();
    let base = [class("IPM.Task"), subject("ZZ task")];
    upload(&mut c, &new, &base, &[file("a.txt"), file("b.txt")]).await;
    let row = store.item_by_source_key(acct, &new.key).await.unwrap().unwrap();
    let names = async || ex_pim::Task::from_props(&store.item(acct, row).await.unwrap().props).attachments.into_iter().map(|a| a.name).collect::<Vec<_>>();
    assert_eq!(names().await, ["a.txt", "b.txt"]);
    let mut other = Cl::start(&e).await;
    let got = changes(&mut other, fid).await.pop().unwrap();
    assert_eq!(attached(&got).len(), 2);
    assert_eq!(get(&got.body, 0x0E1B), None);
    let edit = c.change(&new, new.time + HOUR);
    upload(&mut c, &edit, &base, &[file("b.txt")]).await;
    assert_eq!(names().await, ["b.txt"]);
    let edit = c.change(&edit, edit.time + HOUR);
    upload(&mut c, &edit, &base, &[]).await;
    assert!(names().await.is_empty());
}

/// A change from Outlook replaces the categories, not the flags another protocol keeps among the keywords: an IMAP
/// client that finds `$MDNSent` gone asks for the read receipt again.
#[tokio::test]
async fn an_upload_keeps_the_protocol_keywords() {
    let e = env().await;
    let (mut c, acct, _, row, copy) = delivered_message(&e).await;
    let store = &e.state.store;
    let flags = store.item(acct, row).await.unwrap().flags;
    let me = test_env(&e, acct).await;
    let def = crate::view::keywords_def();
    me.named.ids_for(store, acct, &[def.key()], true).await;
    let red = (PropTag::new(me.named.id_of(def).unwrap(), pt::UNICODE | 0x1000), PropValue::MvUnicode(vec!["Red Category".into()]));
    store.set_flags(acct, row, flags, Some(&["$MDNSent".to_string(), "Blue Category".to_string()])).await.unwrap();
    let edit = c.change(&copy, copy.time + HOUR);
    upload(&mut c, &edit, &[class("IPM.Note"), subject("ZZ mdn"), red], &[]).await;
    assert_eq!(store.item(acct, row).await.unwrap().keywords, ["$MDNSent", "Red Category"]);
    // An upload without categories removes the category only.
    let edit = c.change(&edit, edit.time + HOUR);
    upload(&mut c, &edit, &[class("IPM.Note"), subject("ZZ mdn")], &[]).await;
    assert_eq!(store.item(acct, row).await.unwrap().keywords, ["$MDNSent"]);
}
