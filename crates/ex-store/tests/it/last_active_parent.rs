//! `PidTagLastActiveParentEntryId` (0x348A0102), set by the store's move logic.

use ex_rules::ids::{MailboxIdentity, fid_for_folder_row};
use ex_store::{Flags, FolderRole, Store};

const MAIL: &[u8] = b"From: a@example.com\r\nTo: bob@example.com\r\nSubject: hi\r\nMessage-ID: <1@x>\r\n\r\nhello\r\n";

/// The recorded folder id: Nspi binary (present byte, u32 length, 22 bytes of replica GUID and 6-byte GLOBCNT).
async fn last_active(s: &Store, aid: i64, item: i64) -> Option<Vec<u8>> {
    let b = s
        .item_overlay(aid, item)
        .await
        .unwrap()
        .into_iter()
        .find(|b| b.tag == 0x348A_0102)?;
    assert_eq!(b.value.len(), 1 + 4 + 22);
    Some(b.value[5..].to_vec())
}

#[tokio::test]
async fn moves_record_and_clear_the_last_active_parent() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let aid = a.id;
    let inbox = s.folder_by_role(aid, FolderRole::Inbox).await.unwrap().id;
    let deleted = s
        .folder_by_role(aid, FolderRole::DeletedItems)
        .await
        .unwrap()
        .id;
    let drafts = s.folder_by_role(aid, FolderRole::Drafts).await.unwrap().id;
    let expect = |folder: i64| {
        let lt = MailboxIdentity::new(aid, &a.primary_address, &a.display_name, "h")
            .long_term_id(fid_for_folder_row(folder))
            .unwrap();
        let mut v = lt.guid.to_bytes_le().to_vec();
        v.extend_from_slice(&lt.globcnt.to_be_bytes()[2..]);
        v
    };

    // Into Deleted Items from a normal folder: recorded. Out to another folder: cleared.
    let it = s
        .append_message(aid, inbox, MAIL, Flags::default(), &[], None)
        .await
        .unwrap();
    assert_eq!(last_active(&s, aid, it.id).await, None);
    s.move_item(aid, it.id, deleted).await.unwrap();
    assert_eq!(last_active(&s, aid, it.id).await, Some(expect(inbox)));
    s.move_item(aid, it.id, drafts).await.unwrap();
    assert_eq!(last_active(&s, aid, it.id).await, None);

    // A soft delete (into Recoverable Items) from a normal folder records it too; from Deleted Items it keeps the value.
    let it = s
        .append_message(aid, inbox, MAIL, Flags::default(), &[], None)
        .await
        .unwrap();
    s.delete_item(aid, it.id).await.unwrap();
    assert_eq!(last_active(&s, aid, it.id).await, Some(expect(inbox)));
    let it2 = s
        .append_message(aid, inbox, MAIL, Flags::default(), &[], None)
        .await
        .unwrap();
    s.move_item(aid, it2.id, deleted).await.unwrap();
    s.delete_item(aid, it2.id).await.unwrap();
    assert_eq!(last_active(&s, aid, it2.id).await, Some(expect(inbox)));

    // A copy keeps the source's property (no `Move`).
    let it3 = s
        .append_message(aid, inbox, MAIL, Flags::default(), &[], None)
        .await
        .unwrap();
    s.move_item(aid, it3.id, deleted).await.unwrap();
    let copy = s.copy_item(aid, it3.id, drafts).await.unwrap();
    assert_eq!(last_active(&s, aid, copy.id).await, Some(expect(inbox)));
}
