//! Ignore (always delete), always move and pin, as Exchange stores them.

use ex_store::{Flags, FolderRole, Store};

fn mime(subject: &str, id: u32) -> Vec<u8> {
    format!("From: A <a@example.com>\r\nTo: b@example.com\r\nSubject: {subject}\r\nMessage-ID: <{id}@example.com>\r\nDate: Thu, 03 Dec 2026 10:00:00 +0000\r\n\r\nBody\r\n").into_bytes()
}

#[tokio::test]
async fn always_delete_moves_existing_and_new_messages() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s.create_account("bob@example.com", "Bob", None).await.unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let deleted = s.folder_by_role(a.id, FolderRole::DeletedItems).await.unwrap();
    let sent = s.folder_by_role(a.id, FolderRole::SentItems).await.unwrap();
    let m1 = s.append_message(a.id, inbox.id, &mime("Lunch plans", 1), Flags::default(), &[], None).await.unwrap();
    let m2 = s.append_message(a.id, inbox.id, &mime("Re: Lunch plans", 2), Flags::default(), &[], None).await.unwrap();
    let mine = s.append_message(a.id, sent.id, &mime("Re: Lunch plans", 3), Flags::SEEN, &[], None).await.unwrap();
    let other = s.append_message(a.id, inbox.id, &mime("Something else", 4), Flags::default(), &[], None).await.unwrap();
    let conv = ex_store::conversation::id(&m1.subject);
    assert_eq!(conv, ex_store::conversation::id(&m2.subject));

    assert!(s.conversation_action(a.id, &conv).await.unwrap().is_none());
    let moved = s.set_conversation_always_delete(a.id, &conv, "Lunch plans", true, true).await.unwrap();
    assert_eq!(moved, 2, "Sent Items stays");
    assert_eq!(s.item(a.id, m1.id).await.unwrap().folder_id, deleted.id);
    assert_eq!(s.item(a.id, m2.id).await.unwrap().folder_id, deleted.id);
    assert_eq!(s.item(a.id, mine.id).await.unwrap().folder_id, sent.id);
    assert_eq!(s.item(a.id, other.id).await.unwrap().folder_id, inbox.id);

    // The settings message is a folder-associated IPM.ConversationAction in Conversation Action Settings.
    let a_item = s.conversation_action(a.id, &conv).await.unwrap().unwrap();
    assert!(a_item.always_delete);
    let settings = s.special_folder(a.id, "convactionsettings").await.unwrap();
    let it = s.item(a.id, a_item.item_id).await.unwrap();
    assert_eq!((it.folder_id, it.item_class.as_str()), (settings.id, "IPM.ConversationAction"));
    assert!(it.flags.contains(Flags::ASSOCIATED));
    // It is not a member of the conversation.
    assert!(s.items_by_conversation(a.id, &conv).await.unwrap().iter().all(|i| i.id != it.id));

    // Delivery: a new message of the conversation goes to Deleted Items; one of another does not.
    let d = s.conversation_delivery_action(a.id, &conv).await.unwrap().unwrap();
    assert_eq!(d.folder, Some(deleted.id));
    assert!(s.conversation_delivery_action(a.id, &ex_store::conversation::id("Something else")).await.unwrap().is_none());

    assert_eq!(s.ignored_conversations(a.id).await.unwrap().into_iter().collect::<Vec<_>>(), vec![conv]);

    // Turning it off puts the messages back in the Inbox and delivery leaves new ones alone.
    let back = s.set_conversation_always_delete(a.id, &conv, "Lunch plans", false, true).await.unwrap();
    assert_eq!(back, 2);
    assert_eq!(s.item(a.id, m1.id).await.unwrap().folder_id, inbox.id);
    assert!(s.conversation_delivery_action(a.id, &conv).await.unwrap().is_none());
    assert!(!s.conversation_action(a.id, &conv).await.unwrap().unwrap().always_delete);
    assert!(s.ignored_conversations(a.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn always_move_and_categorize() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s.create_account("bob@example.com", "Bob", None).await.unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let archive = s.create_folder(a.id, inbox.id, "Projects", "IPF.Note").await.unwrap();
    let m = s.append_message(a.id, inbox.id, &mime("Budget", 1), Flags::default(), &[], None).await.unwrap();
    let conv = ex_store::conversation::id("Budget");
    s.set_conversation_always_move(a.id, &conv, "Budget", Some(archive.id), true).await.unwrap();
    assert_eq!(s.item(a.id, m.id).await.unwrap().folder_id, archive.id);
    s.set_conversation_always_categorize(a.id, &conv, "Budget", Some(vec!["Red category".into()]), true).await.unwrap();
    assert_eq!(s.item(a.id, m.id).await.unwrap().keywords, vec!["Red category".to_owned()]);
    let d = s.conversation_delivery_action(a.id, &conv).await.unwrap().unwrap();
    assert_eq!((d.folder, d.categories), (Some(archive.id), vec!["Red category".to_owned()]));
}

#[tokio::test]
async fn pin_sets_renew_time() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s.create_account("bob@example.com", "Bob", None).await.unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let m1 = s.append_message(a.id, inbox.id, &mime("One", 1), Flags::default(), &[], None).await.unwrap();
    let _m2 = s.append_message(a.id, inbox.id, &mime("Two", 2), Flags::default(), &[], None).await.unwrap();
    s.set_pinned(a.id, m1.id, true).await.unwrap();
    assert_eq!(s.pinned_item_ids(a.id, inbox.id).await.unwrap(), vec![m1.id]);
    assert!(ex_store::pin::is_pinned(&s.item_overlay(a.id, m1.id).await.unwrap()));
    assert!(s.item(a.id, m1.id).await.unwrap().flags.contains(Flags::PINNED));
    // An unrelated flag change keeps the pin; unpinning clears the bit.
    let it = s.set_flags(a.id, m1.id, s.item(a.id, m1.id).await.unwrap().flags.with(Flags::SEEN), None).await.unwrap();
    assert!(it.flags.contains(Flags::PINNED));
    let it = s.set_pinned(a.id, m1.id, false).await.unwrap();
    assert!(!it.flags.contains(Flags::PINNED));
    assert!(s.pinned_item_ids(a.id, inbox.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn pinned_first_paging_covers_every_message_once() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s.create_account("bob@example.com", "Bob", None).await.unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let mut ids = vec![];
    for i in 0..7u32 {
        ids.push(s.append_message(a.id, inbox.id, &mime(&format!("M{i}"), i), Flags::default(), &[], None).await.unwrap().id);
    }
    s.set_pinned(a.id, ids[1], true).await.unwrap();
    s.set_pinned(a.id, ids[4], true).await.unwrap();
    let mut seen = vec![];
    for offset in (0..8).step_by(3) {
        let page = s.items_page_pinned_first(a.id, inbox.id, offset, 3).await.unwrap();
        seen.extend(page.iter().map(|i| i.id));
    }
    assert_eq!(seen.len(), 7);
    // Pinned (newest first), then the others newest first.
    assert_eq!(seen, vec![ids[4], ids[1], ids[6], ids[5], ids[3], ids[2], ids[0]]);
}
