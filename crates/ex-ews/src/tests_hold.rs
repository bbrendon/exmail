//! What a permanent delete does in a mailbox on hold (litigation hold or Single Item Recovery): the item is kept in
//! Recoverable Items\Purges and can't be destroyed from there.

use crate::tests::{Env, all, call, codes, env, first};
use ex_store::{Source, quota::attrs};

const INBOX: &str = r#"<t:DistinguishedFolderId Id="inbox"/>"#;

fn d(name: &str) -> String {
    format!(r#"<t:DistinguishedFolderId Id="recoverableitems{name}"/>"#)
}

async fn held(attr: &str) -> Env {
    let e = env().await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    e.state.store.set_attr(alice, attr, "true", Source::Local).await.unwrap();
    e
}

async fn find(e: &Env, folder: &str) -> Vec<(String, String)> {
    let (doc, _) = call(e, &format!(r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ParentFolderIds>{folder}</m:ParentFolderIds></m:FindItem>"#)).await;
    let mut found: Vec<(String, String)> =
        all(&doc, "Message").into_iter().map(|m| (first(m, "Subject").trimmed().to_owned(), first(m, "ItemId").attr("Id").unwrap().to_owned())).collect();
    found.sort();
    found
}

async fn subjects(e: &Env, folder: &str) -> Vec<String> {
    find(e, folder).await.into_iter().map(|(s, _)| s).collect()
}

async fn create(e: &Env, subject: &str, folder: &str) -> String {
    let (doc, text) = call(e, &format!(r#"<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId>{folder}</m:SavedItemFolderId><m:Items><t:Message><t:Subject>{subject}</t:Subject></t:Message></m:Items></m:CreateItem>"#)).await;
    all(&doc, "ItemId").first().unwrap_or_else(|| panic!("{text}")).attr("Id").unwrap().to_owned()
}

async fn folder(e: &Env, name: &str) -> String {
    let (doc, text) = call(e, &format!(r#"<m:CreateFolder><m:ParentFolderId>{INBOX}</m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>{name}</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>"#)).await;
    let id = all(&doc, "FolderId").first().unwrap_or_else(|| panic!("{text}")).attr("Id").unwrap().to_owned();
    format!(r#"<t:FolderId Id="{id}"/>"#)
}

async fn delete(e: &Env, id: &str, kind: &str) -> Vec<String> {
    codes(&call(e, &format!(r#"<m:DeleteItem DeleteType="{kind}"><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:DeleteItem>"#)).await.0)
}

async fn empty(e: &Env, folder: &str) -> Vec<String> {
    codes(&call(e, &format!(r#"<m:EmptyFolder DeleteType="HardDelete" DeleteSubFolders="true"><m:FolderIds>{folder}</m:FolderIds></m:EmptyFolder>"#)).await.0)
}

/// Every way to destroy an item through EWS, then the attempts on what is in Purges.
async fn matrix(e: &Env) {
    let a = create(e, "a-hard", INBOX).await;
    assert_eq!(delete(e, &a, "HardDelete").await, ["NoError"]);
    let b = create(e, "b-soft", INBOX).await;
    assert_eq!(delete(e, &b, "SoftDelete").await, ["NoError"]);
    assert_eq!(subjects(e, &d("deletions")).await, ["b-soft"]);
    let b = find(e, &d("deletions")).await[0].1.clone();
    assert_eq!(delete(e, &b, "HardDelete").await, ["NoError"]);

    let f = folder(e, "emptied").await;
    create(e, "c-empty", &f).await;
    assert_eq!(empty(e, &f).await, ["NoError"]);
    let f = folder(e, "removed").await;
    create(e, "d-folder", &f).await;
    assert_eq!(codes(&call(e, &format!(r#"<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds>{f}</m:FolderIds></m:DeleteFolder>"#)).await.0), ["NoError"]);
    let s = create(e, "s-deletions", INBOX).await;
    assert_eq!(delete(e, &s, "SoftDelete").await, ["NoError"]);
    assert_eq!(empty(e, &d("deletions")).await, ["NoError"]);
    call(e, r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:Message><t:Subject>e-sendonly</t:Subject><t:ToRecipients><t:Mailbox><t:EmailAddress>bob@example.test</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>"#).await;

    let kept = ["a-hard", "b-soft", "c-empty", "d-folder", "e-sendonly", "s-deletions"];
    assert_eq!(subjects(e, &d("purges")).await, kept);
    assert!(subjects(e, &d("deletions")).await.is_empty());

    let a = find(e, &d("purges")).await[0].1.clone();
    for kind in ["HardDelete", "SoftDelete"] {
        assert_eq!(delete(e, &a, kind).await, ["ErrorCannotDeleteObject"], "{kind}");
    }
    assert_eq!(empty(e, &d("purges")).await, ["ErrorItemSave"]);
    assert_eq!(subjects(e, &d("purges")).await, kept);
    // Taking it out again is allowed.
    let (doc, text) = call(e, &format!(r#"<m:MoveItem><m:ToFolderId>{INBOX}</m:ToFolderId><m:ItemIds><t:ItemId Id="{a}"/></m:ItemIds></m:MoveItem>"#)).await;
    assert_eq!(codes(&doc), ["NoError"], "{text}");
    assert!(subjects(e, INBOX).await.contains(&"a-hard".to_owned()));
}

#[tokio::test]
async fn a_litigation_hold_keeps_everything_a_delete_would_destroy() {
    matrix(&held(attrs::LITIGATION_HOLD).await).await;
}

#[tokio::test]
async fn single_item_recovery_keeps_everything_a_delete_would_destroy() {
    matrix(&held(attrs::SINGLE_ITEM_RECOVERY).await).await;
}

#[tokio::test]
async fn without_a_hold_a_permanent_delete_destroys() {
    let e = env().await;
    let a = create(&e, "a-hard", INBOX).await;
    assert_eq!(delete(&e, &a, "HardDelete").await, ["NoError"]);
    let b = create(&e, "b-soft", INBOX).await;
    assert_eq!(delete(&e, &b, "SoftDelete").await, ["NoError"]);
    assert_eq!(empty(&e, &d("deletions")).await, ["NoError"]);
    assert!(subjects(&e, &d("deletions")).await.is_empty() && subjects(&e, &d("purges")).await.is_empty());
}

/// Folder-associated items are held like messages, and a user configuration delete is a soft delete (the lab's answers).
#[tokio::test]
async fn a_hold_keeps_folder_associated_items() {
    use ex_store::DumpsterFolder::{Deletions, Purges};
    let e = held(ex_store::quota::attrs::LITIGATION_HOLD).await;
    let store = &e.state.store;
    let alice = store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let config = |f: &str| format!(r#"<m:CreateUserConfiguration><m:UserConfiguration><t:UserConfigurationName Name="Held.Config">{f}</t:UserConfigurationName><t:Dictionary><t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>k</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>String</t:Type><t:Value>v</t:Value></t:DictionaryValue></t:DictionaryEntry></t:Dictionary></m:UserConfiguration></m:CreateUserConfiguration>"#);
    let count = async |which| {
        let folder = store.dumpster_folder(alice, which).await.unwrap().id;
        store.items_filtered(alice, folder, Some(true)).await.unwrap().iter().filter(|i| i.item_class == "IPM.Configuration.Held.Config").count()
    };

    let f = folder(&e, "configured").await;
    assert_eq!(codes(&call(&e, &config(&f)).await.0), ["NoError"]);
    let delete = format!(r#"<m:DeleteUserConfiguration><m:UserConfigurationName Name="Held.Config">{f}</m:UserConfigurationName></m:DeleteUserConfiguration>"#);
    assert_eq!(codes(&call(&e, &delete).await.0), ["NoError"]);
    assert_eq!((count(Deletions).await, count(Purges).await), (1, 0));

    assert_eq!(codes(&call(&e, &config(&f)).await.0), ["NoError"]);
    assert_eq!(codes(&call(&e, &format!(r#"<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds>{f}</m:FolderIds></m:DeleteFolder>"#)).await.0), ["NoError"]);
    assert_eq!((count(Deletions).await, count(Purges).await), (1, 1));
}

/// A held mailbox whose Recoverable Items are full can't delete for good: nothing is destroyed (the lab's answers).
#[tokio::test]
async fn a_full_recoverable_items_quota_stops_deletes_under_hold() {
    let e = held(ex_store::quota::attrs::LITIGATION_HOLD).await;
    let store = &e.state.store;
    let alice = store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    store.set_attr(alice, "quota.recoverable_items", "1", Source::Local).await.unwrap();
    store.set_attr(alice, "quota.use_database_defaults", "false", Source::Local).await.unwrap();
    let id = create(&e, "kept", INBOX).await;
    assert_eq!(delete(&e, &id, "SoftDelete").await, ["ErrorCannotDeleteObject"]);
    assert_eq!(delete(&e, &id, "HardDelete").await, ["ErrorCannotDeleteObject"]);
    let f = folder(&e, "full").await;
    create(&e, "also kept", &f).await;
    assert_eq!(empty(&e, &f).await, ["ErrorQuotaExceeded"]);
    assert_eq!(codes(&call(&e, &format!(r#"<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds>{f}</m:FolderIds></m:DeleteFolder>"#)).await.0), ["ErrorCannotDeleteObject"]);
    assert_eq!(subjects(&e, INBOX).await, ["kept"]);
    assert_eq!(subjects(&e, &f).await, ["also kept"]);
}

async fn update(e: &Env, id: &str, uri: &str, xml: &str, element: &str) -> (Vec<String>, String) {
    let body = format!(r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly" SendMeetingInvitationsOrCancellations="SendToNone"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="{uri}"/><t:{element}>{xml}</t:{element}></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#);
    let (doc, text) = call(e, &body).await;
    (codes(&doc), text)
}

/// A delivered message in the Inbox of alice and its EWS id.
async fn delivered(e: &Env, subject: &str) -> String {
    let store = &e.state.store;
    let alice = store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(alice, ex_store::FolderRole::Inbox).await.unwrap();
    let raw = format!("From: bob@example.test\r\nTo: alice@example.test\r\nDate: Mon, 15 Jan 2029 08:00:00 +0000\r\nMessage-ID: <{subject}@x>\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\nbody\r\n");
    store.append_message(alice, inbox.id, raw.as_bytes(), ex_store::Flags::default(), &[], None).await.unwrap();
    find(e, INBOX).await.into_iter().find(|(s, _)| s == subject).unwrap().1
}

async fn versions(e: &Env) -> Vec<String> {
    subjects(e, &d("versions")).await
}

const CHANGES: [(&str, &str); 4] = [
    ("message:IsRead", "<t:IsRead>true</t:IsRead>"),
    ("item:Categories", "<t:Categories><t:String>Red</t:String></t:Categories>"),
    ("item:Importance", "<t:Importance>High</t:Importance>"),
    ("item:Subject", "<t:Subject>v</t:Subject>"),
];

/// Under a litigation hold a change of a tracked property keeps the item as it was in Versions; read state, categories,
/// importance, a draft and a subject written unchanged do not (the lab's matrix).
#[tokio::test]
async fn a_litigation_hold_versions_tracked_changes() {
    let e = held(ex_store::quota::attrs::LITIGATION_HOLD).await;
    let id = delivered(&e, "v").await;
    for (uri, xml) in CHANGES {
        assert_eq!(update(&e, &id, uri, xml, "Message").await.0, ["NoError"], "{uri}");
        assert!(versions(&e).await.is_empty(), "{uri} {:?}", versions(&e).await);
    }
    assert!(versions(&e).await.is_empty());
    assert_eq!(update(&e, &id, "item:Subject", "<t:Subject>v2</t:Subject>", "Message").await.0, ["NoError"]);
    assert_eq!(versions(&e).await, ["v"]);
    assert_eq!(update(&e, &id, "item:Body", r#"<t:Body BodyType="Text">changed</t:Body>"#, "Message").await.0, ["NoError"]);
    assert_eq!(update(&e, &id, "message:ToRecipients", "<t:ToRecipients><t:Mailbox><t:EmailAddress>x@example.test</t:EmailAddress></t:Mailbox></t:ToRecipients>", "Message").await.0, ["NoError"]);
    let (doc, text) = call(&e, &format!(r#"<m:CreateAttachment><m:ParentItemId Id="{id}"/><m:Attachments><t:FileAttachment><t:Name>b.txt</t:Name><t:Content>aGVsbG8=</t:Content></t:FileAttachment></m:Attachments></m:CreateAttachment>"#)).await;
    assert_eq!(codes(&doc), ["NoError"], "{text}");
    assert_eq!(versions(&e).await, ["v", "v2", "v2", "v2"]);

    let draft = create(&e, "draft", INBOX).await;
    assert_eq!(update(&e, &draft, "item:Subject", "<t:Subject>draft2</t:Subject>", "Message").await.0, ["NoError"]);
    assert_eq!(versions(&e).await.len(), 4);
}

/// Items in Recoverable Items of a held mailbox cannot be edited, only marked read, moved or deleted; Single Item
/// Recovery alone keeps no versions.
#[tokio::test]
async fn a_hold_refuses_edits_in_recoverable_items() {
    for hold in [ex_store::quota::attrs::LITIGATION_HOLD, ex_store::quota::attrs::SINGLE_ITEM_RECOVERY] {
        let e = held(hold).await;
        let id = delivered(&e, "v").await;
        assert_eq!(delete(&e, &id, "SoftDelete").await, ["NoError"]);
        let id = find(&e, &d("deletions")).await[0].1.clone();
        assert_eq!(update(&e, &id, "message:IsRead", "<t:IsRead>true</t:IsRead>", "Message").await.0, ["NoError"]);
        for (uri, xml) in &CHANGES[1..3] {
            let (codes, text) = update(&e, &id, uri, xml, "Message").await;
            assert_eq!(codes, ["ErrorItemSave"], "{uri} {text}");
            assert!(text.contains("Operation can not access the Recoverable Items folder Recoverable Items; reason: ."), "{text}");
        }
        let (codes, text) = update(&e, &id, "item:Subject", "<t:Subject>no</t:Subject>", "Message").await;
        assert_eq!(codes, ["ErrorItemSave"], "{text}");
        assert!(text.contains("reason: MapiSubject|NormalizedSubjectInternal|ReplyForwardStatus."), "{text}");
        assert_eq!(subjects(&e, &d("deletions")).await, ["v"]);
        if hold == ex_store::quota::attrs::SINGLE_ITEM_RECOVERY {
            let other = delivered(&e, "w").await;
            assert_eq!(update(&e, &other, "item:Subject", "<t:Subject>w2</t:Subject>", "Message").await.0, ["NoError"]);
            assert!(versions(&e).await.is_empty());
        }
    }
}

/// A purge that cannot be kept leaves every folder of the tree in place; so does an item of the emptied folder that a
/// soft delete cannot keep.
#[tokio::test]
async fn a_failed_empty_folder_removes_no_subfolder() {
    let e = held(ex_store::quota::attrs::LITIGATION_HOLD).await;
    let store = &e.state.store;
    let alice = store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let f = folder(&e, "top").await;
    create(&e, "own", &f).await;
    let (doc, _) = call(&e, &format!(r#"<m:CreateFolder><m:ParentFolderId>{f}</m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>sub</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>"#)).await;
    let sub = format!(r#"<t:FolderId Id="{}"/>"#, first(&doc, "FolderId").attr("Id").unwrap());
    create(&e, "below", &sub).await;
    store.set_attr(alice, "quota.recoverable_items", "1", Source::Local).await.unwrap();
    store.set_attr(alice, "quota.use_database_defaults", "false", Source::Local).await.unwrap();
    assert_eq!(empty(&e, &f).await, ["ErrorQuotaExceeded"]);
    let soft = format!(r#"<m:EmptyFolder DeleteType="SoftDelete" DeleteSubFolders="true"><m:FolderIds>{f}</m:FolderIds></m:EmptyFolder>"#);
    assert_eq!(codes(&call(&e, &soft).await.0), ["ErrorQuotaExceeded"]);
    assert_eq!(codes(&call(&e, &format!(r#"<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds>{f}</m:FolderIds></m:DeleteFolder>"#)).await.0), ["ErrorCannotDeleteObject"]);
    assert_eq!(subjects(&e, &f).await, ["own"]);
    assert_eq!(subjects(&e, &sub).await, ["below"]);
}
