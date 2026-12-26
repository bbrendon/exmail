//! Behaviours matched against the lab Exchange by `tests/live/ews_compare.py`.

use crate::tests::{call, call_as, env};

const MSG: &[u8] = b"From: carol@remote.test\r\nTo: alice@example.test\r\nSubject: labshape\r\nMessage-ID: <ls1@remote.test>\r\n\r\nbody\r\n";

#[tokio::test]
async fn invalid_body_type_is_a_fault() {
    let e = env().await;
    let store = e.state.store.clone();
    let a = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = store.folder_by_role(a.id, ex_store::FolderRole::Inbox).await.unwrap();
    let item = store.append_message(a.id, inbox.id, MSG, ex_store::Flags(0), &[], None).await.unwrap();
    let id = crate::ids::encode_item(&crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid("alice@example.test"), address: "alice@example.test".into(), smtp_based: false }, item.id);
    let req = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape><t:BodyType>Bogus</t:BodyType></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    let text = call_as(&e, "alice@example.test", &req).await.1;
    assert!(text.contains("ErrorInvalidRequest"), "{text}");
}

/// A folder id where an item id is expected is ErrorCannotUseFolderIdForItemId.
#[tokio::test]
async fn folder_id_as_item_id() {
    let e = env().await;
    let f = call(&e, r#"<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="inbox"/></m:FolderIds></m:GetFolder>"#).await.1;
    let id = f.split("<t:FolderId Id=\"").nth(1).unwrap().split('"').next().unwrap().to_owned();
    let req = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    let text = call(&e, &req).await.1;
    assert!(text.contains("ErrorCannotUseFolderIdForItemId"), "{text}");
}

#[tokio::test]
async fn expand_dl_without_mailbox() {
    let e = env().await;
    let text = call_as(&e, "alice@example.test", "<m:ExpandDL/>").await.1;
    assert!(text.contains("ErrorInternalServerError"), "{text}");
}

#[tokio::test]
async fn user_configuration_not_found_names_the_object() {
    let e = env().await;
    let req = r#"<m:GetUserConfiguration><m:UserConfigurationName Name="ZZNope"><t:DistinguishedFolderId Id="inbox"/></m:UserConfigurationName><m:UserConfigurationProperties>All</m:UserConfigurationProperties></m:GetUserConfiguration>"#;
    let text = call(&e, req).await.1;
    assert!(text.contains("The configuration object was not found. Name = ZZNope."), "{text}");
}

/// The client updates a configuration it has not made yet at every start; the answer is the lab's.
#[tokio::test]
async fn updating_a_missing_user_configuration_names_the_object() {
    let e = env().await;
    let req = r#"<m:UpdateUserConfiguration><m:UserConfiguration><t:UserConfigurationName Name="ZZNope"><t:DistinguishedFolderId Id="inbox"/></t:UserConfigurationName><t:XmlData>PHg+PC94Pg==</t:XmlData></m:UserConfiguration></m:UpdateUserConfiguration>"#;
    let text = call(&e, req).await.1;
    assert!(text.contains("<m:ResponseCode>ErrorItemNotFound</m:ResponseCode>"), "{text}");
    assert!(text.contains("The specified object was not found in the store., The configuration object was not found. Name = ZZNope."), "{text}");
}

fn get_folder(folder: &str, all: bool) -> String {
    let (shape, extra) = if all { ("AllProperties", "") } else { ("IdOnly", r#"<t:AdditionalProperties><t:FieldURI FieldURI="folder:PermissionSet"/></t:AdditionalProperties>"#) };
    format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>{shape}</t:BaseShape>{extra}</m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="{folder}"/></m:FolderIds></m:GetFolder>"#)
}

/// The PermissionSet of a folder lists Default and Anonymous first; AllProperties has it for calendars only.
#[tokio::test]
async fn permission_set_of_folders() {
    let e = env().await;
    let cal = call(&e, &get_folder("calendar", true)).await.1;
    assert!(cal.contains("<t:CalendarPermissions>") && cal.contains("<t:DistinguishedUser>Default</t:DistinguishedUser>"), "{cal}");
    assert!(cal.contains("<t:CalendarPermissionLevel>FreeBusyTimeOnly</t:CalendarPermissionLevel>"), "{cal}");
    let inbox_all = call(&e, &get_folder("inbox", true)).await.1;
    assert!(!inbox_all.contains("PermissionSet"), "{inbox_all}");
    let inbox = call(&e, &get_folder("inbox", false)).await.1;
    assert!(inbox.contains("<t:Permissions>") && inbox.contains("<t:PermissionLevel>None</t:PermissionLevel>"), "{inbox}");
}

#[tokio::test]
async fn update_folder_permission_set() {
    let e = env().await;
    let upd = r#"<m:UpdateFolder><m:FolderChanges><t:FolderChange><t:DistinguishedFolderId Id="inbox"/><t:Updates><t:SetFolderField><t:FieldURI FieldURI="folder:PermissionSet"/><t:Folder><t:PermissionSet><t:Permissions><t:Permission><t:UserId><t:DistinguishedUser>Default</t:DistinguishedUser></t:UserId><t:PermissionLevel>Reviewer</t:PermissionLevel></t:Permission></t:Permissions></t:PermissionSet></t:Folder></t:SetFolderField></t:Updates></t:FolderChange></m:FolderChanges></m:UpdateFolder>"#;
    let r = call(&e, upd).await.1;
    assert!(r.contains("NoError"), "{r}");
    let text = call(&e, &get_folder("inbox", false)).await.1;
    assert!(text.contains("<t:PermissionLevel>Reviewer</t:PermissionLevel>"), "{text}");
}
