//! SyncFolderItems order within a page.

use crate::tests::{call, env};
use ex_store::{Flags, FolderRole};

#[tokio::test]
async fn sync_folder_items_newest_delivery_first() {
    let e = env().await;
    let st = e.state.store.clone();
    let a = st.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = st.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    for s in ["old1", "old2", "old3"] {
        let raw = format!("From: carol@remote.test\r\nTo: alice@example.test\r\nSubject: {s}\r\nMessage-ID: <{s}@remote.test>\r\n\r\nb\r\n");
        st.append_message(a.id, inbox.id, raw.as_bytes(), Flags(0), &[], None).await.unwrap();
    }
    let body = r#"<m:SyncFolderItems><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:SyncFolderId><t:DistinguishedFolderId Id="inbox"/></m:SyncFolderId><m:MaxChangesReturned>10</m:MaxChangesReturned></m:SyncFolderItems>"#;
    let (_, d) = call(&e, body).await;
    let subjects: Vec<&str> = d.split("<t:Subject>").skip(1).map(|r| r.split('<').next().unwrap()).collect();
    assert_eq!(subjects, vec!["old3", "old2", "old1"]);
}
