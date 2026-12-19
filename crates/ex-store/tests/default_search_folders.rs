//! Default search folders made on request, the Calendar Logging folder, and the single instance FAI messages.

use ex_rules::{restrict::Restriction, wire::Reader};
use ex_store::{FolderRole, Store};

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    (dir, s)
}

#[tokio::test]
async fn calendar_logging_is_in_the_recoverable_items_tree_and_outside_the_usage() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let root = s.special_folder(a.id, "recoverableitems").await.unwrap();
    let log = s.special_folder(a.id, "rcalendarlogging").await.unwrap();
    assert_eq!(
        (
            log.parent_id,
            log.display_name.as_str(),
            log.folder_class.as_str()
        ),
        (Some(root.id), "Calendar Logging", "")
    );
    // Its messages are dumpster contents: they do not count against the mailbox.
    let before = s.usage(a.id).await.unwrap();
    s.append_message(
        a.id,
        log.id,
        b"From: a@example.com\r\nSubject: v1\r\n\r\nx\r\n",
        ex_store::Flags::default(),
        &[],
        None,
    )
    .await
    .unwrap();
    let after = s.usage(a.id).await.unwrap();
    assert_eq!((before.items, before.size), (after.items, after.size));
    assert_eq!(after.deleted_items, before.deleted_items + 1);
}

#[tokio::test]
async fn default_search_folders_are_made_on_request_with_their_criteria() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let exchange_root = s.folder_by_role(a.id, FolderRole::Root).await.unwrap();
    let ipm = s
        .folder_by_role(a.id, FolderRole::MsgFolderRoot)
        .await
        .unwrap();
    // A fresh mailbox has none of them (`AlwaysDeferInitialization`).
    assert!(
        s.folders_all(a.id)
            .await
            .unwrap()
            .iter()
            .all(|f| !f.is_search())
    );

    let all = s
        .default_folder_on_demand(a.id, "allitems")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            all.parent_id,
            all.display_name.as_str(),
            all.folder_class.as_str()
        ),
        (Some(exchange_root.id), "AllItems", "IPF")
    );
    assert!(all.is_search());
    let crit = s.search_criteria(a.id, all.id).await.unwrap().unwrap();
    // Exists(PidTagMessageClass), deep, over the IPM subtree.
    assert_eq!(
        crit.restriction.as_deref(),
        Some(&[0x08, 0x1F, 0x00, 0x1A, 0x00][..])
    );
    assert_eq!(crit.scope, vec![ipm.id]);
    assert!(crit.recursive() && !crit.is_static());
    assert_eq!(
        s.default_folder_on_demand(a.id, "allitems")
            .await
            .unwrap()
            .unwrap()
            .id,
        all.id
    );

    let unified = s
        .default_folder_on_demand(a.id, "unifiedinbox")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (unified.parent_id, unified.display_name.as_str()),
        (Some(exchange_root.id), "Unified Inbox")
    );
    let crit = s.search_criteria(a.id, unified.id).await.unwrap().unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap().id;
    let drafts = s.folder_by_role(a.id, FolderRole::Drafts).await.unwrap().id;
    let mut want = vec![inbox, drafts];
    want.sort_unstable();
    assert_eq!(crit.scope, want);
    assert!(!crit.recursive());
    let parsed = Restriction::read(&mut Reader::new(crit.restriction.as_deref().unwrap())).unwrap();
    assert!(matches!(parsed, Restriction::Or(v) if v.len() == 2));

    let fax = s
        .default_folder_on_demand(a.id, "umfax")
        .await
        .unwrap()
        .unwrap();
    let finder = s.special_folder(a.id, "finder").await.unwrap();
    assert_eq!(
        (
            fax.parent_id,
            fax.display_name.as_str(),
            fax.folder_class.as_str()
        ),
        (Some(finder.id), "Fax", "IPF.Note.Microsoft.Fax")
    );
    assert_eq!(
        s.search_criteria(a.id, fax.id)
            .await
            .unwrap()
            .unwrap()
            .scope,
        vec![inbox]
    );
}

#[tokio::test]
async fn all_tagged_items_excludes_the_default_folders_of_the_catalog_and_needs_hashtags() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let ipm = s
        .folder_by_role(a.id, FolderRole::MsgFolderRoot)
        .await
        .unwrap();
    let f = s
        .default_folder_on_demand(a.id, "alltaggeditems")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (f.display_name.as_str(), f.folder_class.as_str()),
        ("AllTaggedItems", "IPF.Note")
    );
    let crit = s.search_criteria(a.id, f.id).await.unwrap().unwrap();
    assert_eq!(crit.scope, vec![ipm.id]);
    assert!(crit.recursive());
    let parsed = Restriction::read(&mut Reader::new(crit.restriction.as_deref().unwrap())).unwrap();
    let Restriction::And(parts) = parsed else {
        panic!("not an And")
    };
    // Deleted Items, Drafts, Junk, Outbox, Sync Issues, Conflicts, Local and Server Failures + Exists(Hashtags).
    assert!(matches!(parts.last(), Some(Restriction::Exist(t)) if t.0 & 0xFFFF == 0x101F));
    assert!(
        parts[..parts.len() - 1]
            .iter()
            .all(|p| matches!(p, Restriction::Property { .. }))
    );
    assert_eq!(
        s.default_folder_on_demand(a.id, "alltaggeditems")
            .await
            .unwrap()
            .unwrap()
            .id,
        f.id
    );
}

/// In the mailbox root, And(Exists(ExchangeApplicationFlags),
/// Or(bit 0x400000, bit 0x800000)), deep over the Inbox, made on demand (`AlwaysDeferInitialization`).
#[tokio::test]
async fn document_centric_conversations_is_made_on_request_with_its_criteria() {
    let (_d, s) = store().await;
    let a = s.create_account("bob@example.com", "Bob", None).await.unwrap();
    let root = s.folder_by_role(a.id, FolderRole::Root).await.unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    assert!(!s.folders_all(a.id).await.unwrap().iter().any(|f| f.display_name == "Document Centric Conversations"));
    let f = s.default_folder_on_demand(a.id, "documentcentricconversations").await.unwrap().unwrap();
    assert_eq!((f.parent_id, f.display_name.as_str()), (Some(root.id), "Document Centric Conversations"));
    assert!(f.is_search());
    let crit = s.search_criteria(a.id, f.id).await.unwrap().unwrap();
    assert_eq!(crit.scope, vec![inbox.id]);
    assert!(crit.recursive());
    let parsed = Restriction::read(&mut Reader::new(crit.restriction.as_deref().unwrap())).unwrap();
    let Restriction::And(parts) = parsed else { panic!("not an And") };
    let [Restriction::Exist(flags), Restriction::Or(bits)] = parts.as_slice() else { panic!("{parts:?}") };
    assert_eq!(flags.0 & 0xFFFF, 0x0003);
    assert!(flags.0 >> 16 >= 0x8000, "a named property");
    let masks: Vec<u32> = bits
        .iter()
        .map(|b| match b {
            Restriction::Bitmask { nez: true, tag, mask } if tag == flags => *mask,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(masks, [0x0040_0000, 0x0080_0000]);
    assert_eq!(s.default_folder_on_demand(a.id, "documentcentricconversations").await.unwrap().unwrap().id, f.id);
}

#[tokio::test]
async fn single_instance_message_is_created_updated_and_deduplicated() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let root = s.folder_by_role(a.id, FolderRole::Root).await.unwrap();
    let class = "IPM.Microsoft.OOF.UserOofSettings";
    let first = s
        .set_single_instance_message(a.id, root.id, class, "one")
        .await
        .unwrap();
    let second = s
        .set_single_instance_message(a.id, root.id, class, "two")
        .await
        .unwrap();
    assert_eq!(first.id, second.id);
    let fai: Vec<_> = s
        .items_filtered(a.id, root.id, Some(true))
        .await
        .unwrap()
        .into_iter()
        .filter(|i| i.item_class == class)
        .collect();
    assert_eq!(fai.len(), 1);
    let body = s
        .item_overlay(a.id, first.id)
        .await
        .unwrap()
        .into_iter()
        .find(|b| b.tag == 0x1000_001F)
        .unwrap();
    let units: Vec<u16> = body
        .value
        .chunks(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    assert_eq!(
        String::from_utf16(&units[..units.len() - 1]).unwrap(),
        "two"
    );
}
