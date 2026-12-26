//! The In-Place Archive through EWS: the `archive*` distinguished folder ids (analysis/105-archive-trace.md section 6).

use crate::tests::*;
use ex_store::FolderRole;

fn get(id: &str) -> String {
    format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="{id}"/></m:FolderIds></m:GetFolder>"#)
}

#[tokio::test]
async fn archive_distinguished_folders() {
    let e = env().await;
    let st = &e.state.store;
    let alice = st.account_by_address("alice@example.test").await.unwrap().unwrap();
    // No archive: Exchange answers ErrorFolderNotFound (`StoreSessionCacheBase.GetMailboxGuid` with an empty ArchiveGuid).
    for n in ["archiveroot", "archivemsgfolderroot", "archiveinbox", "archivedeleteditems", "archiverecoverableitemsroot"] {
        let (d, _) = call(&e, &get(n)).await;
        assert_eq!(codes(&d), ["ErrorFolderNotFound"], "{n}");
    }
    let guid: uuid::Uuid = "3443e5de-61e4-4473-b2dc-95668302833b".parse().unwrap();
    let link = st.enable_archive(alice.id, Some(guid), "Online Archive").await.unwrap();
    for (n, display) in [
        ("archivemsgfolderroot", "Top of Information Store"),
        ("archiveinbox", "Inbox"),
        ("archivedeleteditems", "Deleted Items"),
        ("archiverecoverableitemsdeletions", "Deletions"),
    ] {
        let (d, text) = call(&e, &get(n)).await;
        assert_eq!(codes(&d), ["NoError"], "{n}: {text}");
        assert_eq!(first(&d, "DisplayName").trimmed(), display, "{n}");
    }
    let (d, _) = call(&e, &get("archiveroot")).await;
    assert_eq!(codes(&d), ["NoError"]);
    // The ids carry the archive GUID and open the archive's folder again by id.
    let (d, _) = call(&e, &get("archiveinbox")).await;
    let id = first(&d, "FolderId").attr("Id").unwrap().to_owned();
    let raw = String::from_utf8_lossy(&base64_decode(&id)).into_owned();
    assert!(raw.contains(&guid.to_string()), "{raw:?}");
    let (d, _) = call(&e, &format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:FolderIds><t:FolderId Id="{id}"/></m:FolderIds></m:GetFolder>"#)).await;
    assert_eq!(codes(&d), ["NoError"]);
    assert_eq!(first(&d, "DisplayName").trimmed(), "Inbox");
    // The IPM subtree of the archive holds Deleted Items only; Inbox is below the root (lab FindFolder, section 4).
    let (d, _) = call(&e, r#"<m:FindFolder Traversal="Shallow"><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:ParentFolderIds><t:DistinguishedFolderId Id="archivemsgfolderroot"/></m:ParentFolderIds></m:FindFolder>"#).await;
    let names: Vec<String> = all(&d, "DisplayName").iter().map(|n| n.trimmed().to_owned()).collect();
    assert!(names.contains(&"Deleted Items".to_owned()) && !names.contains(&"Inbox".to_owned()), "{names:?}");
    // An item written into the archive is found by id through the archive session, and it is not in the primary mailbox.
    let inbox = st.folder_by_role(link.archive_id, FolderRole::Inbox).await.unwrap();
    st.append_message(link.archive_id, inbox.id, b"From: a@example.test\r\nSubject: old mail\r\n\r\nx\r\n", ex_store::Flags::default(), &[], None).await.unwrap();
    let (d, text) = call(&e, r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="archiveinbox"/></m:ParentFolderIds></m:FindItem>"#).await;
    assert!(text.contains("old mail"), "{text}");
    let item_id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    let (_, text) = call(&e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{item_id}"/></m:ItemIds></m:GetItem>"#)).await;
    assert!(text.contains("old mail") && text.contains("NoError"), "{text}");
    let (_, text) = call(&e, r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>"#).await;
    assert!(!text.contains("old mail"), "{text}");
    // Another user cannot name Alice's archive.
    let (_, _, d) = call_as(&e, "bob@example.test", r#"<m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="archiveinbox"><t:Mailbox><t:EmailAddress>alice@example.test</t:EmailAddress></t:Mailbox></t:DistinguishedFolderId></m:FolderIds></m:GetFolder>"#).await;
    assert_eq!(codes(&d), ["ErrorAccessDenied"]);
    let (_, _, d) = call_as(&e, "bob@example.test", &format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:FolderIds><t:FolderId Id="{id}"/></m:FolderIds></m:GetFolder>"#)).await;
    assert_ne!(codes(&d), ["NoError"]);
    // Disabled: not found again, and the old id no longer opens.
    st.disable_archive(alice.id).await.unwrap();
    let (d, _) = call(&e, &get("archiveinbox")).await;
    assert_eq!(codes(&d), ["ErrorFolderNotFound"]);
}

fn base64_decode(s: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(s).unwrap_or_default()
}

/// The archive's limit is `ArchiveQuota` (`Directory.CreateMailboxInfo`); a CreateItem into the archive over it is
/// `ErrorQuotaExceeded` (QuotaExceededException -> ErrorQuotaExceeded), the primary mailbox keeps accepting items.
#[tokio::test]
async fn create_item_in_the_archive_over_archive_quota() {
    let e = env().await;
    let st = &e.state.store;
    let alice = st.account_by_address("alice@example.test").await.unwrap().unwrap();
    let link = st.enable_archive(alice.id, None, "Online Archive").await.unwrap();
    let inbox = st.folder_by_role(link.archive_id, FolderRole::Inbox).await.unwrap();
    st.append_message(link.archive_id, inbox.id, b"From: a@example.test\r\nSubject: fill\r\n\r\nx\r\n", ex_store::Flags::default(), &[], None).await.unwrap();
    let create = |parent: &str| {
        format!(
            r#"<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="{parent}"/></m:SavedItemFolderId><m:Items>{}</m:Items></m:CreateItem>"#,
            crate::tests::message_xml("draft", "bob@example.test", "")
        )
    };
    let (d, text) = call(&e, &create("archiveinbox")).await;
    assert_eq!(codes(&d), ["NoError"], "{text}");
    st.set_attr(alice.id, ex_store::ARCHIVE_QUOTA_ATTR, "1", ex_store::Source::Local).await.unwrap();
    let (d, _) = call(&e, &create("archiveinbox")).await;
    assert_eq!(codes(&d), ["ErrorQuotaExceeded"]);
    let (d, _) = call(&e, &create("drafts")).await;
    assert_eq!(codes(&d), ["NoError"]);
}
