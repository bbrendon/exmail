//! In-Place Archive storage (analysis/105-archive-trace.md sections 1 and 4).

use ex_store::{AccountKind, FolderRole, Store};
use uuid::Uuid;

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    (dir, s)
}

#[tokio::test]
async fn archive_is_a_hidden_second_mailbox_with_its_own_tree() {
    let (_d, s) = store().await;
    let ann = s.create_account("ann@example.com", "Ann", None).await.unwrap();
    assert!(s.archive_of(ann.id).await.unwrap().is_none());
    let link = s.enable_archive(ann.id, None, "In-Place Archive -Ann").await.unwrap();
    assert!(link.active);
    // Never listed, never routable.
    assert_eq!(s.accounts().await.unwrap().len(), 1);
    assert_eq!(s.account_profiles().await.unwrap().len(), 1);
    assert_eq!(s.account_by_address(&ex_core::ids::archive_address(link.guid)).await.unwrap().map(|a| a.id), Some(link.archive_id));
    assert_eq!(ex_core::ids::mailbox_guid(&ex_core::ids::archive_address(link.guid)), link.guid);
    assert_eq!(s.archive_by_guid(link.guid).await.unwrap().unwrap().primary_id, ann.id);
    assert_eq!(s.archive_owner(link.archive_id).await.unwrap().unwrap().primary_id, ann.id);
    // A second archive is a conflict (ErrorArchiveAlreadyPresent).
    assert!(matches!(s.enable_archive(ann.id, None, "x").await, Err(ex_store::Error::Conflict(_))));
    // Tree: only Deleted Items is below the IPM root; the other default folders hang off the root.
    let root = s.folder_by_role(link.archive_id, FolderRole::Root).await.unwrap();
    let ipm = s.folder_by_role(link.archive_id, FolderRole::MsgFolderRoot).await.unwrap();
    let inbox = s.folder_by_role(link.archive_id, FolderRole::Inbox).await.unwrap();
    let deleted = s.folder_by_role(link.archive_id, FolderRole::DeletedItems).await.unwrap();
    assert_eq!(inbox.parent_id, Some(root.id));
    assert_eq!(deleted.parent_id, Some(ipm.id));
    // The primary's tree is the ordinary one.
    let p_inbox = s.folder_by_role(ann.id, FolderRole::Inbox).await.unwrap();
    assert_eq!(p_inbox.parent_id, Some(s.folder_by_role(ann.id, FolderRole::MsgFolderRoot).await.unwrap().id));
    // Disable disconnects the archive; it is kept under its GUID, and enable connects it again.
    let m = s.append_message(link.archive_id, inbox.id, b"Subject: kept\r\n\r\nx\r\n", Default::default(), &[], None).await.unwrap();
    assert!(s.disable_archive(ann.id).await.unwrap());
    assert!(s.archive_of(ann.id).await.unwrap().is_none());
    assert!(s.archive_by_guid(link.guid).await.unwrap().is_none());
    let again = s.enable_archive(ann.id, None, "back").await.unwrap();
    assert_eq!(again.guid, link.guid);
    assert!(s.item(again.archive_id, m.id).await.is_ok());
    // Another GUID asked for: a new archive; the disabled one stays disconnected.
    s.disable_archive(ann.id).await.unwrap();
    let g: Uuid = "11111111-2222-3333-4444-555555555555".parse().unwrap();
    let fresh = s.enable_archive(ann.id, Some(g), "new").await.unwrap();
    assert_eq!(fresh.guid, g);
    assert!(s.item(fresh.archive_id, m.id).await.is_err());
    assert!(s.disconnected_mailboxes().await.unwrap().iter().any(|d| d.guid == link.guid));
    // The GUID of a mailbox or another archive cannot be reused.
    let bob = s.create_account("bob@example.com", "Bob", None).await.unwrap();
    assert!(matches!(s.enable_archive(bob.id, Some(g), "x").await, Err(ex_store::Error::Conflict(_))));
    // Removing the mailbox removes its archive.
    s.delete_account(ann.id).await.unwrap();
    assert!(s.archive_by_guid(g).await.unwrap().is_none());
    assert!(s.account_by_address(&ex_core::ids::archive_address(g)).await.unwrap().is_none());
    let _ = AccountKind::User;
}

#[tokio::test]
async fn copy_across_keeps_content_and_properties() {
    let (_d, s) = store().await;
    let ann = s.create_account("ann@example.com", "Ann", None).await.unwrap();
    let link = s.enable_archive(ann.id, None, "A").await.unwrap();
    let inbox = s.folder_by_role(ann.id, FolderRole::Inbox).await.unwrap();
    let dest = s.folder_by_role(link.archive_id, FolderRole::Inbox).await.unwrap();
    let it = s.append_message(ann.id, inbox.id, b"Subject: hello\r\n\r\nbody\r\n", Default::default(), &[], None).await.unwrap();
    let id = s.copy_item_across(ann.id, it.id, link.archive_id, dest.id).await.unwrap();
    let copy = s.item(link.archive_id, id).await.unwrap();
    assert_eq!((copy.subject.as_str(), copy.folder_id), ("hello", dest.id));
    assert_eq!(s.item_content(&copy).await.unwrap(), s.item_content(&it).await.unwrap());
    // Items of another mailbox are not reachable through the wrong source account.
    assert!(s.copy_item_across(link.archive_id, it.id, ann.id, inbox.id).await.is_err());
}

#[tokio::test]
async fn an_archive_is_under_the_holds_of_its_mailbox() {
    let (_d, s) = store().await;
    let ann = s.create_account("ann@example.com", "Ann", None).await.unwrap();
    let link = s.enable_archive(ann.id, None, "A").await.unwrap();
    s.set_attr(ann.id, ex_store::quota::attrs::LITIGATION_HOLD, "true", ex_store::Source::Local).await.unwrap();
    let inbox = s.folder_by_role(link.archive_id, ex_store::FolderRole::Inbox).await.unwrap();
    let raw = b"Subject: x\r\n\r\nbody\r\n";
    let a = s.append_message(link.archive_id, inbox.id, raw, ex_store::Flags::default(), &[], None).await.unwrap();
    s.purge_item(link.archive_id, a.id).await.unwrap();
    let purges = s.dumpster_folder(link.archive_id, ex_store::DumpsterFolder::Purges).await.unwrap();
    assert_eq!(s.item(link.archive_id, a.id).await.unwrap().folder_id, purges.id);
    assert!(matches!(s.delete_item(link.archive_id, a.id).await, Err(ex_store::Error::Held)));
    // A held folder delete keeps the messages; the move to the archive leaves no second copy behind.
    let folder = s.create_folder(ann.id, s.folder_by_role(ann.id, ex_store::FolderRole::Inbox).await.unwrap().id, "f", "IPF.Note").await.unwrap();
    let b = s.append_message(ann.id, folder.id, raw, ex_store::Flags::default(), &[], None).await.unwrap();
    s.delete_folder(ann.id, folder.id).await.unwrap();
    assert!(s.item(ann.id, b.id).await.is_ok(), "kept in Recoverable Items");
    let home = s.folder_by_role(ann.id, ex_store::FolderRole::Inbox).await.unwrap();
    let c = s.append_message(ann.id, home.id, raw, ex_store::Flags::default(), &[], None).await.unwrap();
    s.copy_item_across(ann.id, c.id, link.archive_id, inbox.id).await.unwrap();
    s.destroy_item(ann.id, c.id).await.unwrap();
    assert!(s.item(ann.id, c.id).await.is_err());
}
