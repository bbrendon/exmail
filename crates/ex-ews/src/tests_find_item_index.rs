//! FindItem's page reading (newest first, no restriction) answers exactly what the generic path (which loads and sorts the
//! whole folder) answers: every request is also sent with an always-true restriction, which keeps it off the fast path.

use crate::tests::{call, env};
use ex_store::fixture::{self, FixtureSpec};
use ex_store::{Flags, FolderRole};

fn find(folder: &str, sort: &str, paging: &str, restriction: bool) -> String {
    let r = if restriction {
        r#"<m:Restriction><t:Not><t:IsEqualTo><t:FieldURI FieldURI="item:Subject"/><t:FieldURIOrConstant><t:Constant Value="no such subject"/></t:FieldURIOrConstant></t:IsEqualTo></t:Not></m:Restriction>"#
    } else {
        ""
    };
    format!(
        r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape>{paging}{r}{sort}<m:ParentFolderIds><t:DistinguishedFolderId Id="{folder}"/></m:ParentFolderIds></m:FindItem>"#
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn find_item_pages_equal_the_full_listing() {
    let e = env().await;
    let store = e.state.store.clone();
    let a = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let f = fixture::populate(&store, a.id, "alice@example.test", &FixtureSpec::small()).await.unwrap();
    let same = chrono::Utc::now();
    let raw = b"From: x@example.test\r\nSubject: tie\r\nMessage-ID: <t@t>\r\n\r\nb\r\n";
    for _ in 0..4 {
        store.append_message(a.id, f.inbox, raw, Flags(0), &[], Some(same)).await.unwrap();
    }
    store.append_message(a.id, f.inbox, raw, Flags(Flags::ASSOCIATED.0), &[], Some(same)).await.unwrap();
    let inbox = store.items(a.id, f.inbox).await.unwrap();
    store.delete_item(a.id, inbox[0].id).await.unwrap();
    store.move_item(a.id, inbox[1].id, store.folder_by_role(a.id, FolderRole::JunkEmail).await.unwrap().id).await.unwrap();
    let sorts = [
        String::new(),
        r#"<m:SortOrder><t:FieldOrder Order="Descending"><t:FieldURI FieldURI="item:DateTimeReceived"/></t:FieldOrder></m:SortOrder>"#.to_owned(),
        r#"<m:SortOrder><t:FieldOrder Order="Ascending"><t:FieldURI FieldURI="item:DateTimeReceived"/></t:FieldOrder></m:SortOrder>"#.to_owned(),
    ];
    let pagings = [
        String::new(),
        r#"<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>"#.to_owned(),
        r#"<m:IndexedPageItemView MaxEntriesReturned="25" Offset="7" BasePoint="Beginning"/>"#.to_owned(),
        r#"<m:IndexedPageItemView MaxEntriesReturned="25" Offset="390" BasePoint="Beginning"/>"#.to_owned(),
        r#"<m:IndexedPageItemView MaxEntriesReturned="5" Offset="100000" BasePoint="Beginning"/>"#.to_owned(),
        r#"<m:IndexedPageItemView MaxEntriesReturned="1" Offset="0"/>"#.to_owned(),
    ];
    let mut compared = 0;
    for folder in ["inbox", "sentitems", "calendar", "deleteditems", "junkemail", "drafts"] {
        for sort in &sorts {
            for paging in &pagings {
                let (_, fast) = call(&e, &find(folder, sort, paging, false)).await;
                let (_, slow) = call(&e, &find(folder, sort, paging, true)).await;
                assert_eq!(fast, slow, "{folder} sort={sort} paging={paging}");
                compared += 1;
            }
        }
    }
    assert!(compared > 50);
}
