//! `SetTimeZone`, `SetUserLocale`, `SetTheme`, `SetLayoutSettings` and the folder MRU actions (`userprefs.rs`), with the
//! parameter objects the OWA client posts (`invoke(Boolean, 'SetTimeZone', { 'timezone': ... })`).

use super::*;

async fn user_options(e: &Env, cookies: &str, canary: &str) -> Value {
    let r = service(e, cookies, canary, "GetOwaUserConfiguration", &json!({})).await;
    r.json()["UserOptions"].clone()
}

#[tokio::test]
async fn set_time_zone_and_locale_change_the_user_options() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let r = service(&e, &alice, &canary, "SetTimeZone", &json!({"timezone": "W. Europe Standard Time"})).await;
    assert_eq!((r.status, r.json()), (StatusCode::OK, json!(true)), "{}", r.body);
    assert_eq!(user_options(&e, &alice, &canary).await["TimeZone"], "W. Europe Standard Time");
    // A name that is no time zone is stored as the default (`ValidateTimeZoneCallback`); the answer stays `true`.
    let r = service(&e, &alice, &canary, "SetTimeZone", &json!({"timezone": "Nowhere Standard Time"})).await;
    assert_eq!(r.json(), json!(true), "{}", r.body);
    assert_eq!(user_options(&e, &alice, &canary).await["TimeZone"], "UTC");
    // A culture: its cookies and `true`; one that does not exist is `false` and changes nothing.
    let r = service(&e, &alice, &canary, "SetUserLocale", &json!({"userLocale": "de-DE", "localizeFolders": false})).await;
    assert_eq!(r.json(), json!(true), "{}", r.body);
    let cookies = r.cookies();
    assert!(cookies.contains(&("mkt".to_owned(), "de-DE".to_owned())) && cookies.contains(&("UpdatedUserSettings".to_owned(), "32".to_owned())), "{cookies:?}");
    let r = service(&e, &alice, &canary, "SetUserLocale", &json!({"userLocale": "not a culture!", "localizeFolders": false})).await;
    assert_eq!((r.json(), r.cookies().len()), (json!(false), 0), "{}", r.body);
    let cfg = service(&e, &alice, &canary, "GetOwaUserConfiguration", &json!({})).await;
    assert_eq!(cfg.json()["SessionSettings"]["UserCulture"], "de-DE");
}

#[tokio::test]
async fn set_layout_settings_reach_the_user_options() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let layout = json!({"__type": "LayoutSettingsType:#Exchange", "ShowInferenceUiElements": false, "ShowSenderOnTopInListView": false, "ShowPreviewTextInListView": false,
        "ShowUpNext": false, "ConversationSortOrder": "TreeNewestOnBottom", "HideDeletedItems": true, "GlobalReadingPanePosition": 2, "ShowFirstMessageOnSignIn": true});
    let r = service(&e, &alice, &canary, "SetLayoutSettings", &json!({"layoutSettings": layout})).await;
    assert_eq!(r.json(), json!(true), "{}", r.body);
    let o = user_options(&e, &alice, &canary).await;
    assert_eq!(
        (&o["ShowSenderOnTopInListView"], &o["ShowPreviewTextInListView"], &o["ConversationSortOrder"], &o["HideDeletedItems"], &o["GlobalReadingPanePosition"], &o["ShowReadingPaneOnFirstLoad"]),
        (&json!(false), &json!(false), &json!("TreeNewestOnBottom"), &json!(true), &json!(2), &json!(true)),
        "{o}"
    );
    // An order `Enum.Parse` cannot read fails the deserialisation; no settings at all is a null reference.
    let bad = json!({"layoutSettings": {"ConversationSortOrder": "Sideways"}});
    assert_eq!(service(&e, &alice, &canary, "SetLayoutSettings", &bad).await.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(service(&e, &alice, &canary, "SetLayoutSettings", &json!({})).await.status, StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn folder_mru_is_saved_and_read_back() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let r = service(&e, &alice, &canary, "SetFolderMruConfiguration", &json!({"folderMruConfiguration": {"FolderMruEntries": [
        {"__type": "TargetFolderMRUEntry:#Exchange", "EwsFolderIdEntry": "AAMkAA"}, {"__type": "TargetFolderMRUEntry:#Exchange", "EwsFolderIdEntry": "AAMkBB"}]}})).await;
    assert_eq!(r.json(), json!(true), "{}", r.body);
    let r = service(&e, &alice, &canary, "GetFolderMruConfiguration", &Value::Null).await;
    assert_eq!(r.json()["FolderMruEntries"], json!([{"EwsFolderIdEntry": "AAMkAA"}, {"EwsFolderIdEntry": "AAMkBB"}]), "{}", r.body);
    // No entries: `false`, and the saved ones stay.
    let r = service(&e, &alice, &canary, "SetFolderMruConfiguration", &json!({"folderMruConfiguration": {"FolderMruEntries": []}})).await;
    assert_eq!(r.json(), json!(false), "{}", r.body);
    let r = service(&e, &alice, &canary, "GetFolderMruConfiguration", &Value::Null).await;
    assert_eq!(r.json()["FolderMruEntries"].as_array().map(Vec::len), Some(2));
}

#[tokio::test]
async fn set_theme_answers_the_owa_success_of_set_user_theme() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    assert_eq!(service(&e, &alice, &canary, "SetTheme", &json!({"theme": "no-such-theme"})).await.json(), json!(false));
    assert_eq!(service(&e, &alice, &canary, "SetTheme", &json!({"theme": "base"})).await.json(), json!(true));
}

#[tokio::test]
async fn copy_folder_and_mark_as_junk_reach_ews() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let hdr = json!({"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013"});
    let dist = |n: &str| json!({"__type": "DistinguishedFolderId:#Exchange", "Id": n});
    let r = service(&e, &alice, &canary, "CreateFolder", &json!({"Header": hdr, "Body": {"ParentFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": dist("inbox")},
        "Folders": [{"__type": "Folder:#Exchange", "DisplayName": "Projects"}]}})).await;
    let fid = r.json()["Body"]["ResponseMessages"]["Items"][0]["Folders"][0]["FolderId"]["Id"].as_str().expect(&r.body).to_owned();
    // `CopyFolder` answers its EWS response (the copy), not 404.
    let r = service(&e, &alice, &canary, "CopyFolder", &json!({"Header": hdr, "Body": {"ToFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": dist("drafts")},
        "FolderIds": [{"__type": "FolderId:#Exchange", "Id": fid}]}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    // `MarkAsJunk` too: its answer is an EWS response message (an error for an id that is no item), never 404.
    let r = service(&e, &alice, &canary, "MarkAsJunk", &json!({"Header": hdr, "Body": {"IsJunk": true, "MoveItem": false, "ItemIds": [{"__type": "ItemId:#Exchange", "Id": "AAAA"}]}})).await;
    assert_ne!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
}

/// The sort group priority a contact folder is created or moved with is kept (`PeopleHubSortGroupPriority`, version 2); a folder
/// without one gets 2 (Contacts) or 10 and keeps that.
#[tokio::test]
async fn contact_folder_priority_is_stored() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let parent = contacts_target(&e, &alice, &canary).await["BaseFolderId"].clone();
    let r = service(&e, &alice, &canary, "CreateContactFolder", &json!({"parentFolderId": parent, "displayName": "Team", "priority": 7})).await;
    let fid = r.json()["FolderId"].clone();
    let priority_of = |filters: Value, name: &str| filters.as_array().unwrap().iter().find(|f| f["DisplayName"] == name).map(|f| f["SortGroupPriority"].clone());
    let filters = service(&e, &alice, &canary, "GetPeopleFilters", &json!({})).await.json();
    assert_eq!(priority_of(filters.clone(), "Team"), Some(json!(7)), "{filters}");
    assert_eq!(priority_of(filters, "Contacts"), Some(json!(2)));
    let moved = service(&e, &alice, &canary, "MoveContactFolder", &json!({"folderId": fid, "priority": 3})).await.json();
    assert_eq!(moved["ResponseCode"], "NoError");
    let filters = service(&e, &alice, &canary, "GetPeopleFilters", &json!({})).await.json();
    assert_eq!(priority_of(filters, "Team"), Some(json!(3)));
}
