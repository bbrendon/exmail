//! The delete tag a client assigns through EWS (the way Outlook on the web does): `item:PolicyTag`, `folder:PolicyTag`,
//! the conversation action `SetRetentionPolicy`; and that "Never Delete" holds against the default tag.

use crate::tests::{Env, all, call, codes, env, first};
use chrono::{Duration, Utc};
use ex_store::FolderRole;

/// The default tag deletes after 30 days; `keep` deletes nothing; `week` after 7.
async fn lab() -> (Env, i64, [String; 2]) {
    let e = env().await;
    let store = &e.state.store;
    let shell = ex_directory::shell::Env {
        hostname: "mail.example.test".into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
    };
    for line in [
        &["New-RetentionPolicyTag", "all30", "-Type", "All", "-RetentionEnabled", "$true", "-AgeLimitForRetention", "30", "-RetentionAction", "DeleteAndAllowRecovery"][..],
        &["New-RetentionPolicyTag", "keep", "-Type", "Personal", "-RetentionEnabled", "$false", "-RetentionAction", "DeleteAndAllowRecovery"],
        &["New-RetentionPolicyTag", "week", "-Type", "Personal", "-RetentionEnabled", "$true", "-AgeLimitForRetention", "7", "-RetentionAction", "DeleteAndAllowRecovery"],
        &["New-RetentionPolicy", "p", "-RetentionPolicyTagLinks", "all30,keep,week"],
        &["Set-Mailbox", "alice", "-RetentionPolicy", "p"],
    ] {
        let line: Vec<String> = line.iter().map(|s| (*s).to_owned()).collect();
        ex_directory::shell::run(store, &shell, &line, &mut Vec::new(), &mut Vec::new()).await.unwrap_or_else(|x| panic!("{}", x.0));
    }
    let alice = store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    ex_directory::mrm::run_mailbox(store, alice, Utc::now()).await.unwrap();
    let tags = ex_directory::retention::load_tags(store).await.unwrap();
    let id = |n: &str| tags.iter().find(|t| t.name == n).unwrap().retention_id.clone();
    let ids = [id("keep"), id("week")];
    (e, alice, ids)
}

/// A message of `days` days in a folder, and its EWS id and conversation id.
async fn message(e: &Env, alice: i64, folder: i64, subject: &str, days: i64) -> (i64, String, String) {
    let when = Utc::now() - Duration::days(days);
    let raw = format!("Subject: {subject}\r\n\r\nbody\r\n");
    let id = e.state.store.append_message(alice, folder, raw.as_bytes(), ex_store::Flags::default(), &[], Some(when)).await.unwrap().id;
    let distinguished = e.state.store.folder(alice, folder).await.unwrap();
    let parent = if distinguished.role.0 == Some(FolderRole::Inbox) { r#"<t:DistinguishedFolderId Id="inbox"/>"#.to_owned() } else { custom(e, &distinguished.display_name).await };
    let (doc, text) = call(e, &format!(r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ParentFolderIds>{parent}</m:ParentFolderIds></m:FindItem>"#)).await;
    let found = all(&doc, "Message").into_iter().find(|m| first(m, "Subject").trimmed() == subject).unwrap_or_else(|| panic!("{text}"));
    (id, first(found, "ItemId").attr("Id").unwrap().to_owned(), first(found, "ConversationId").attr("Id").unwrap().to_owned())
}

/// The `FolderId` element of a folder below the inbox.
async fn custom(e: &Env, name: &str) -> String {
    let (doc, text) = call(e, r#"<m:FindFolder Traversal="Deep"><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:ParentFolderIds><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderIds></m:FindFolder>"#).await;
    let f = all(&doc, "Folder").into_iter().find(|f| first(f, "DisplayName").trimmed() == name).unwrap_or_else(|| panic!("{text}"));
    format!(r#"<t:FolderId Id="{}"/>"#, first(f, "FolderId").attr("Id").unwrap())
}

fn set_tag(item: &str, tag: &str) -> String {
    update(item, &format!(r#"<t:SetItemField><t:FieldURI FieldURI="item:PolicyTag"/><t:Message><t:PolicyTag IsExplicit="true">{tag}</t:PolicyTag></t:Message></t:SetItemField>"#))
}

fn update(item: &str, updates: &str) -> String {
    format!(r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{item}"/><t:Updates>{updates}</t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#)
}

async fn pass(e: &Env, alice: i64) {
    ex_directory::mrm::run_mailbox(&e.state.store, alice, Utc::now()).await.unwrap();
}

async fn exists(e: &Env, alice: i64, item: i64) -> bool {
    for f in e.state.store.folders(alice).await.unwrap().iter().filter(|f| !f.hidden) {
        if e.state.store.items(alice, f.id).await.unwrap().iter().any(|x| x.id == item) {
            return true;
        }
    }
    false
}

async fn tag_of(e: &Env, alice: i64, item: i64) -> (Option<String>, Option<i32>) {
    let p = e.state.store.item_retention(alice, item).await.unwrap();
    (p.policy_tag.map(|g| g.to_string()), p.period)
}

#[tokio::test]
async fn an_item_tag_is_set_and_cleared_and_never_delete_keeps_the_item() {
    let (e, alice, [keep, week]) = lab().await;
    let inbox = e.state.store.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let (kept, kept_id, _) = message(&e, alice, inbox, "kept", 100).await;
    let (other, ..) = message(&e, alice, inbox, "other", 100).await;
    let (doc, text) = call(&e, &set_tag(&kept_id, &keep)).await;
    assert_eq!(codes(&doc), ["NoError"], "{text}");
    pass(&e, alice).await;
    assert!(exists(&e, alice, kept).await && !exists(&e, alice, other).await);
    assert_eq!(tag_of(&e, alice, kept).await, (Some(keep.clone()), Some(0)));

    // A delete tag counts from the received time; "use folder policy" takes the tag away again.
    let (young, young_id, _) = message(&e, alice, inbox, "young", 1).await;
    call(&e, &set_tag(&young_id, &week)).await;
    assert_eq!(tag_of(&e, alice, young).await, (Some(week.clone()), Some(7)));
    let clear = update(&young_id, r#"<t:DeleteItemField><t:FieldURI FieldURI="item:PolicyTag"/></t:DeleteItemField>"#);
    let (doc, text) = call(&e, &clear).await;
    assert_eq!(codes(&doc), ["NoError"], "{text}");
    assert_eq!(tag_of(&e, alice, young).await, (None, None));
}

#[tokio::test]
async fn a_tag_the_mailbox_does_not_offer_changes_nothing() {
    let (e, alice, [keep, _]) = lab().await;
    let inbox = e.state.store.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let (item, id, _) = message(&e, alice, inbox, "x", 1).await;
    pass(&e, alice).await;
    let before = e.state.store.item_retention(alice, item).await.unwrap();
    let subject = r#"<t:SetItemField><t:FieldURI FieldURI="item:Subject"/><t:Message><t:Subject>new</t:Subject></t:Message></t:SetItemField>"#;
    for (value, explicit, code) in [
        ("11111111-2222-3333-4444-555555555555".to_owned(), "true", "ErrorInvalidRetentionTagTypeMismatch"),
        (keep, "false", "ErrorInvalidRetentionTagInheritance"),
    ] {
        let tag = format!(r#"<t:SetItemField><t:FieldURI FieldURI="item:PolicyTag"/><t:Message><t:PolicyTag IsExplicit="{explicit}">{value}</t:PolicyTag></t:Message></t:SetItemField>"#);
        let (doc, text) = call(&e, &update(&id, &format!("{subject}{tag}"))).await;
        assert_eq!(codes(&doc), [code], "{text}");
    }
    assert_eq!(e.state.store.item_retention(alice, item).await.unwrap(), before);
    assert_eq!(e.state.store.item(alice, item).await.unwrap().subject, "x");
}

#[tokio::test]
async fn a_folder_tag_and_a_conversation_tag_keep_their_items() {
    let (e, alice, [keep, _]) = lab().await;
    let store = &e.state.store;
    let inbox = store.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let folder = store.create_folder(alice, inbox, "Kept", "IPF.Note").await.unwrap().id;
    let fid = custom(&e, "Kept").await;
    let change = format!(
        r#"<m:UpdateFolder><m:FolderChanges><t:FolderChange>{fid}<t:Updates><t:SetFolderField><t:FieldURI FieldURI="folder:PolicyTag"/><t:Folder><t:PolicyTag IsExplicit="true">{keep}</t:PolicyTag></t:Folder></t:SetFolderField></t:Updates></t:FolderChange></m:FolderChanges></m:UpdateFolder>"#
    );
    let (doc, text) = call(&e, &change).await;
    assert_eq!(codes(&doc), ["NoError"], "{text}");
    assert_eq!(store.folder_retention(alice, folder).await.unwrap().policy_tag.map(|g| g.to_string()), Some(keep.clone()));
    let (in_folder, ..) = message(&e, alice, folder, "in folder", 100).await;
    let (talk, _, conversation) = message(&e, alice, inbox, "talk", 100).await;
    let action = format!(
        r#"<m:ApplyConversationAction><m:ConversationActions><t:ConversationAction><t:Action>SetRetentionPolicy</t:Action><t:ConversationId Id="{conversation}"/><t:RetentionPolicyType>Delete</t:RetentionPolicyType><t:RetentionPolicyTagId>{keep}</t:RetentionPolicyTagId></t:ConversationAction></m:ConversationActions></m:ApplyConversationAction>"#
    );
    let (doc, text) = call(&e, &action).await;
    assert_eq!(codes(&doc), ["NoError"], "{text}");
    pass(&e, alice).await;
    assert!(exists(&e, alice, in_folder).await && exists(&e, alice, talk).await);

    let clear = format!(
        r#"<m:UpdateFolder><m:FolderChanges><t:FolderChange>{fid}<t:Updates><t:DeleteFolderField><t:FieldURI FieldURI="folder:PolicyTag"/></t:DeleteFolderField></t:Updates></t:FolderChange></m:FolderChanges></m:UpdateFolder>"#
    );
    let (doc, text) = call(&e, &clear).await;
    assert_eq!(codes(&doc), ["NoError"], "{text}");
    assert_eq!(store.folder_retention(alice, folder).await.unwrap().policy_tag, None);
}

/// A new item saved with the tag.
#[tokio::test]
async fn a_new_item_can_carry_the_tag() {
    let (e, alice, [keep, _]) = lab().await;
    let body = format!(
        r#"<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:Message><t:Subject>draft</t:Subject><t:PolicyTag IsExplicit="true">{keep}</t:PolicyTag></t:Message></m:Items></m:CreateItem>"#
    );
    let (doc, text) = call(&e, &body).await;
    assert_eq!(codes(&doc), ["NoError"], "{text}");
    let drafts = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let item = e.state.store.items(alice, drafts).await.unwrap()[0].id;
    assert_eq!(tag_of(&e, alice, item).await, (Some(keep), Some(0)));
}

/// GetItem, FindItem, GetFolder and FindFolder name the tag of what carries one, explicit or inherited; CreateFolder takes
/// one.
#[tokio::test]
async fn answers_name_the_tag() {
    let (e, alice, [keep, week]) = lab().await;
    let inbox = e.state.store.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let create = format!(
        r#"<m:CreateFolder><m:ParentFolderId><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>Kept</t:DisplayName><t:PolicyTag IsExplicit="true">{keep}</t:PolicyTag></t:Folder></m:Folders></m:CreateFolder>"#
    );
    let (doc, text) = call(&e, &create).await;
    assert_eq!(codes(&doc), ["NoError"], "{text}");
    let folder = e.state.store.folders(alice).await.unwrap().into_iter().find(|f| f.display_name == "Kept").unwrap().id;
    let fid = custom(&e, "Kept").await;
    let shape = |base: &str, more: &str| format!("<t:BaseShape>{base}</t:BaseShape>{more}");
    let by_name = |uri: &str| format!(r#"<t:AdditionalProperties><t:FieldURI FieldURI="{uri}"/></t:AdditionalProperties>"#);
    let tags = |doc: &_| all(doc, "PolicyTag").into_iter().map(|t| (t.trimmed().to_owned(), t.attr("IsExplicit").unwrap().to_owned())).collect::<Vec<_>>();
    for (s, want) in [(shape("AllProperties", ""), 1), (shape("IdOnly", &by_name("folder:PolicyTag")), 1), (shape("Default", ""), 0)] {
        let (doc, text) = call(&e, &format!("<m:GetFolder><m:FolderShape>{s}</m:FolderShape><m:FolderIds>{fid}</m:FolderIds></m:GetFolder>")).await;
        assert_eq!(tags(&doc), vec![(keep.clone(), "true".to_owned()); want], "{text}");
    }
    // A tag that is not the mailbox's stops the folder.
    let (doc, text) = call(&e, &create.replace("Kept", "Other").replace(&keep, "7f3c9a52-1b0d-4c6e-9a41-2d8e5b6f0c11")).await;
    assert_eq!(codes(&doc), ["ErrorInvalidRetentionTagTypeMismatch"], "{text}");
    assert!(!e.state.store.folders(alice).await.unwrap().iter().any(|f| f.display_name == "Other"));

    // One item inherits the folder's tag, one in the Inbox has its own, one has none.
    let (inherited, ..) = message(&e, alice, folder, "inherited", 1).await;
    let (_, own, _) = message(&e, alice, inbox, "own", 1).await;
    let (doc, text) = call(&e, &set_tag(&own, &week)).await;
    assert_eq!(codes(&doc), ["NoError"], "{text}");
    pass(&e, alice).await;
    assert_eq!(tag_of(&e, alice, inherited).await.0, Some(keep.clone()));
    for (parent, want) in [(fid.clone(), (keep.clone(), "false")), (r#"<t:DistinguishedFolderId Id="inbox"/>"#.to_owned(), (week.clone(), "true"))] {
        let s = shape("IdOnly", &by_name("item:PolicyTag"));
        let (doc, text) = call(&e, &format!(r#"<m:FindItem Traversal="Shallow"><m:ItemShape>{s}</m:ItemShape><m:ParentFolderIds>{parent}</m:ParentFolderIds></m:FindItem>"#)).await;
        assert_eq!(tags(&doc), [(want.0.clone(), want.1.to_owned())], "{text}");
        let id = first(all(&doc, "Message")[0], "ItemId").attr("Id").unwrap().to_owned();
        for base in ["AllProperties", "IdOnly"] {
            let s = shape(base, &by_name("item:PolicyTag"));
            let (doc, text) = call(&e, &format!(r#"<m:GetItem><m:ItemShape>{s}</m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)).await;
            assert_eq!(tags(&doc), [(want.0.clone(), want.1.to_owned())], "{text}");
        }
    }
}
