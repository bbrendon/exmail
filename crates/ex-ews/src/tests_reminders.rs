//! `GetUserRetentionPolicyTags`, `CreateFolderPath`, `GetReminders` and `PerformReminderAction` through real SOAP requests
//! (`Services.Core.GetUserRetentionPolicyTags`, `CreateFolderPath`, `GetReminders`, `PerformReminderAction`).

use crate::tests::{all, call, call_as, env, first};
use chrono::{Duration, Utc};

fn iso(t: chrono::DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[tokio::test]
async fn retention_policy_tags_are_an_empty_list_without_a_policy() {
    let e = env().await;
    let (doc, text) = call(&e, "<m:GetUserRetentionPolicyTags/>").await;
    let r = first(&doc, "GetUserRetentionPolicyTagsResponse");
    assert_eq!(r.attr("ResponseClass"), Some("Success"), "{text}");
    assert_eq!(first(&doc, "ResponseCode").trimmed(), "NoError");
    assert!(first(&doc, "RetentionPolicyTags").children.is_empty(), "{text}");
}

/// With a retention policy the Managed Folder Assistant provisions the `MRM` configuration, and the operation lists its tags
/// (`GetUserRetentionPolicyTags.FetchRetentionPolicyTags`).
#[tokio::test]
async fn retention_policy_tags_list_the_policys_tags_after_the_assistant_ran() {
    let e = env().await;
    let store = &e.state.store;
    let alice = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let pols = ex_directory::retention::load_policies(store).await.unwrap();
    let mrm = pols.iter().find(|p| p.name == "Default MRM Policy").unwrap();
    store.set_attr(alice.id, ex_directory::retention::POLICY_ATTR, &mrm.guid, ex_store::Source::Local).await.unwrap();
    // The policy alone changes nothing until the assistant provisions the configuration.
    let (doc, _) = call(&e, "<m:GetUserRetentionPolicyTags/>").await;
    assert!(first(&doc, "RetentionPolicyTags").children.is_empty());
    ex_directory::mrm::run_mailbox(store, alice.id, Utc::now()).await.unwrap();
    let (doc, text) = call(&e, "<m:GetUserRetentionPolicyTags/>").await;
    assert_eq!(first(&doc, "ResponseCode").trimmed(), "NoError", "{text}");
    let tags = all(&doc, "RetentionPolicyTag");
    assert_eq!(tags.len(), 11, "{text}");
    let week = tags.iter().find(|t| first(t, "DisplayName").trimmed() == "1 Week Delete").expect("1 Week Delete");
    assert_eq!(first(week, "RetentionId").trimmed(), "2d26745c-8566-4dc3-85b7-a88f56443b7b");
    assert_eq!(first(week, "RetentionPeriod").trimmed(), "7");
    assert_eq!(first(week, "Type").trimmed(), "Personal");
    assert_eq!(first(week, "RetentionAction").trimmed(), "DeleteAndAllowRecovery");
    assert_eq!(first(week, "IsVisible").trimmed(), "true");
    assert_eq!(first(week, "IsArchive").trimmed(), "false");
    let archive = tags.iter().find(|t| first(t, "DisplayName").trimmed() == "Personal 1 year move to archive").unwrap();
    assert_eq!(first(archive, "RetentionAction").trimmed(), "MoveToArchive");
    assert_eq!(first(archive, "IsArchive").trimmed(), "true");
    // Another mailbox without a policy still sees none.
    let (doc, _, _) = {
        let (st, text, doc) = call_as(&e, "bob@example.test", "<m:GetUserRetentionPolicyTags/>").await;
        (doc, text, st)
    };
    assert!(first(&doc, "RetentionPolicyTags").children.is_empty());
}

fn path_request(parent: &str, folders: &str) -> String {
    format!(r#"<m:CreateFolderPath><m:ParentFolderId>{parent}</m:ParentFolderId><m:RelativeFolderPath>{folders}</m:RelativeFolderPath></m:CreateFolderPath>"#)
}

#[tokio::test]
async fn create_folder_path_creates_each_step_and_reuses_existing_folders() {
    let e = env().await;
    let parent = r#"<t:DistinguishedFolderId Id="inbox"/>"#;
    let two = "<t:Folder><t:DisplayName>Projects</t:DisplayName></t:Folder><t:Folder><t:DisplayName>2026</t:DisplayName></t:Folder>";
    let (doc, text) = call(&e, &path_request(parent, two)).await;
    let msgs = all(&doc, "CreateFolderPathResponseMessage");
    assert_eq!(msgs.len(), 2, "{text}");
    assert!(msgs.iter().all(|m| m.attr("ResponseClass") == Some("Success")), "{text}");
    let ids: Vec<String> = all(&doc, "FolderId").iter().map(|f| f.attr("Id").unwrap().to_owned()).collect();
    // The path exists below the Inbox.
    let (d, _) = call(&e, r#"<m:FindFolder Traversal="Deep"><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindFolder>"#).await;
    let names: Vec<String> = all(&d, "DisplayName").iter().map(|n| n.trimmed().to_owned()).collect();
    assert!(names.contains(&"Projects".to_owned()) && names.contains(&"2026".to_owned()), "{names:?}");
    // Again: the existing folders are bound, not a conflict, and a longer path extends them.
    let three = format!("{two}<t:CalendarFolder><t:DisplayName>Plan</t:DisplayName></t:CalendarFolder>");
    let (doc, text) = call(&e, &path_request(parent, &three)).await;
    let again: Vec<String> = all(&doc, "FolderId").iter().map(|f| f.attr("Id").unwrap().to_owned()).collect();
    assert_eq!(&again[..2], &ids[..], "{text}");
    assert_eq!(all(&doc, "CalendarFolder").len(), 1, "{text}");
}

#[tokio::test]
async fn create_folder_path_failures_follow_the_service() {
    let e = env().await;
    // A typed folder may not name a FolderClass (`ValidateCreate`); the later steps then have no parent.
    let bad = "<t:Folder><t:DisplayName>A</t:DisplayName></t:Folder><t:CalendarFolder><t:DisplayName>B</t:DisplayName><t:FolderClass>IPF.Note</t:FolderClass></t:CalendarFolder><t:Folder><t:DisplayName>C</t:DisplayName></t:Folder>";
    let (doc, text) = call(&e, &path_request(r#"<t:DistinguishedFolderId Id="inbox"/>"#, bad)).await;
    let codes: Vec<String> = all(&doc, "ResponseCode").iter().map(|c| c.trimmed().to_owned()).collect();
    assert_eq!(codes, ["NoError", "ErrorNoFolderClassOverride", "ErrorParentFolderNotFound"], "{text}");
    // A parent that does not exist: every step is ErrorParentFolderNotFound.
    let missing = format!(r#"<t:FolderId Id="{}"/>"#, crate::EwsIds::new(&e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap()).folder(999_999));
    let (doc, text) = call(&e, &path_request(&missing, "<t:Folder><t:DisplayName>X</t:DisplayName></t:Folder>")).await;
    assert_eq!(first(&doc, "ResponseCode").trimmed(), "ErrorParentFolderNotFound", "{text}");
}

fn appointment(subject: &str, start: chrono::DateTime<Utc>) -> String {
    format!(
        r#"<m:CreateItem SendMeetingInvitations="SendToNone"><m:SavedItemFolderId><t:DistinguishedFolderId Id="calendar"/></m:SavedItemFolderId><m:Items><t:CalendarItem><t:Subject>{subject}</t:Subject><t:Start>{}</t:Start><t:End>{}</t:End></t:CalendarItem></m:Items></m:CreateItem>"#,
        iso(start),
        iso(start + Duration::hours(1))
    )
}

#[tokio::test]
async fn reminders_list_dismiss_and_snooze_an_appointment() {
    let e = env().await;
    let start = Utc::now() + Duration::minutes(10);
    // A reminder 15 minutes before the start is already due; one a day away is upcoming; one past its end is not listed.
    call(&e, &appointment("Due now", start)).await;
    call(&e, &appointment("Tomorrow", Utc::now() + Duration::days(1))).await;
    call(&e, &appointment("Over", Utc::now() - Duration::days(2))).await;
    let (doc, text) = call(&e, "<m:GetReminders><m:ReminderType>All</m:ReminderType></m:GetReminders>").await;
    assert_eq!(first(&doc, "GetRemindersResponse").attr("ResponseClass"), Some("Success"), "{text}");
    let subjects: Vec<String> = all(&doc, "Reminder").iter().map(|r| first(r, "Subject").trimmed().to_owned()).collect();
    assert_eq!(subjects, ["Due now", "Tomorrow"], "{text}");
    let r = all(&doc, "Reminder")[0];
    assert_eq!(first(r, "ReminderGroup").trimmed(), "Calendar");
    assert!(first(r, "ItemId").attr("ChangeKey").is_some_and(|k| !k.is_empty()));
    let (id, key) = (first(r, "ItemId").attr("Id").unwrap().to_owned(), first(r, "ItemId").attr("ChangeKey").unwrap().to_owned());

    // MaxItems limits the answer.
    let (doc, _) = call(&e, "<m:GetReminders><m:MaxItems>1</m:MaxItems></m:GetReminders>").await;
    assert_eq!(all(&doc, "Reminder").len(), 1);

    // Snooze to a time in an hour: the reminder is due then.
    let to = iso(Utc::now() + Duration::hours(1));
    let snooze = format!(r#"<m:PerformReminderAction><m:ReminderItemActions><t:ReminderItemAction><t:ActionType>Snooze</t:ActionType><t:ItemId Id="{id}" ChangeKey="{key}"/><t:NewReminderTime>{to}</t:NewReminderTime></t:ReminderItemAction></m:ReminderItemActions></m:PerformReminderAction>"#);
    let (doc, text) = call(&e, &snooze).await;
    assert_eq!(first(&doc, "PerformReminderActionResponse").attr("ResponseClass"), Some("Success"), "{text}");
    let updated = all(&doc, "ItemId");
    assert_eq!(updated.len(), 1, "{text}");
    let (id, key) = (updated[0].attr("Id").unwrap().to_owned(), updated[0].attr("ChangeKey").unwrap().to_owned());
    let (doc, text) = call(&e, "<m:GetReminders/>").await;
    let due: Vec<String> = all(&doc, "Reminder").iter().filter(|r| first(r, "Subject").trimmed() == "Due now").map(|r| first(r, "ReminderTime").trimmed().to_owned()).collect();
    assert_eq!(due, [to], "{text}");

    // Dismiss: gone from the list.
    let dismiss = format!(r#"<m:PerformReminderAction><m:ReminderItemActions><t:ReminderItemAction><t:ActionType>Dismiss</t:ActionType><t:ItemId Id="{id}" ChangeKey="{key}"/></t:ReminderItemAction></m:ReminderItemActions></m:PerformReminderAction>"#);
    let (doc, text) = call(&e, &dismiss).await;
    assert_eq!(first(&doc, "PerformReminderActionResponse").attr("ResponseClass"), Some("Success"), "{text}");
    let (doc, text) = call(&e, "<m:GetReminders/>").await;
    let subjects: Vec<String> = all(&doc, "Reminder").iter().map(|r| first(r, "Subject").trimmed().to_owned()).collect();
    assert_eq!(subjects, ["Tomorrow"], "{text}");

    // An item without a change key is skipped; no action at all is an internal error.
    let skipped = format!(r#"<m:PerformReminderAction><m:ReminderItemActions><t:ReminderItemAction><t:ActionType>Dismiss</t:ActionType><t:ItemId Id="{id}"/></t:ReminderItemAction></m:ReminderItemActions></m:PerformReminderAction>"#);
    let (doc, text) = call(&e, &skipped).await;
    assert!(all(&doc, "ItemId").is_empty(), "{text}");
    let (st, _, _) = call_as(&e, "alice@example.test", "<m:PerformReminderAction><m:ReminderItemActions/></m:PerformReminderAction>").await;
    assert_ne!(st, axum::http::StatusCode::OK);
}
