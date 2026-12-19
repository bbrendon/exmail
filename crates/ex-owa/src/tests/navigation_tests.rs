//! Task groups, favorites, calendar group order and the small settings actions, with requests as the OWA client sends them.

use super::*;

async fn session(e: &Env) -> (String, String) {
    let cookies = logon(e, "alice@example.test", "secret", "4").await;
    get_canary(e, &cookies).await
}

async fn nodes_of(e: &Env, section: i64) -> Vec<ex_store::Item> {
    {
        let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
        let cv = e.state.store.special_folder(alice.id, "commonviews").await.unwrap();
        let mut out = Vec::new();
        for i in e.state.store.items_filtered(alice.id, cv.id, Some(true)).await.unwrap() {
            let ov = e.state.store.item_overlay(alice.id, i.id).await.unwrap_or_default();
            if i.item_class == "IPM.Microsoft.WunderBar.Link" && ov.iter().any(|b| b.tag >> 16 == 0x6852 && b.value.get(..4) == Some(&(section as i32).to_le_bytes()[..])) {
                out.push(i);
            }
        }
        out
    }
}

/// The task groups are stored as WunderBar link messages of Common Views (section Tasks), read back by `GetTaskFolders`.
#[tokio::test]
async fn task_groups_are_stored_as_navigation_nodes() {
    let e = env().await;
    let (cookies, canary) = session(&e).await;
    let g = service(&e, &cookies, &canary, "GetTaskFolders", &json!({})).await.json();
    let group = &g["TaskGroups"][0];
    assert_eq!((group["GroupName"].clone(), group["GroupType"].clone()), (json!("My Tasks"), json!(0)), "{g}");
    let kinds: Vec<_> = group["TaskFolders"].as_array().unwrap().iter().map(|f| f["TaskFolderEntryType"].as_i64().unwrap()).collect();
    assert_eq!(kinds, [1, 2]);
    // One header and two entries are stored, and reading again adds none.
    assert_eq!(nodes_of(&e, 5).await.len(), 3);
    service(&e, &cookies, &canary, "GetTaskFolders", &json!({})).await;
    assert_eq!(nodes_of(&e, 5).await.len(), 3);
    let r = service(&e, &cookies, &canary, "CreateTaskFolder", &json!({"newTaskFolderName": " Errands ", "parentGroupGuid": group["GroupId"]})).await.json();
    assert_eq!(r["WasSuccessful"], true, "{r}");
    assert_eq!(nodes_of(&e, 5).await.len(), 4);
    assert_eq!(service(&e, &cookies, &canary, "CreateTaskFolder", &json!({"newTaskFolderName": "  ", "parentGroupGuid": group["GroupId"]})).await.json()["ErrorCode"], 4);
    assert_eq!(service(&e, &cookies, &canary, "CreateTaskFolder", &json!({"newTaskFolderName": "X", "parentGroupGuid": "nope"})).await.json()["ErrorCode"], 1);
    let renamed = service(&e, &cookies, &canary, "RenameTaskFolder", &json!({"itemId": r["NewTaskFolderEntryId"], "newTaskFolderName": "Chores"})).await.json();
    assert_eq!(renamed["WasSuccessful"], true, "{renamed}");
    let list = service(&e, &cookies, &canary, "GetTaskFolders", &json!({})).await.json();
    let names: Vec<_> = list["TaskGroups"][0]["TaskFolders"].as_array().unwrap().iter().map(|f| f["FolderName"].as_str().unwrap().to_owned()).collect();
    assert_eq!(names, ["To-Do Search", "Tasks", "Chores"]);
    assert_eq!(service(&e, &cookies, &canary, "RenameTaskFolder", &json!({"itemId": {"Id": "x"}, "newTaskFolderName": "Y"})).await.json()["ErrorCode"], 9);
    let del = service(&e, &cookies, &canary, "DeleteTaskFolder", &json!({"itemId": renamed["NewTaskFolderEntryId"]})).await.json();
    assert_eq!(del["WasSuccessful"], true, "{del}");
    assert_eq!(nodes_of(&e, 5).await.len(), 3);
}

/// `CreateTaskFolder` with a group id that no group has: `TaskGroup.Bind` creates another "My Tasks" group and the folder goes into it.
#[tokio::test]
async fn create_task_folder_in_an_unknown_group_makes_another_my_tasks_group() {
    let e = env().await;
    let (cookies, canary) = session(&e).await;
    service(&e, &cookies, &canary, "GetTaskFolders", &json!({})).await;
    assert_eq!(nodes_of(&e, 5).await.len(), 3);
    let r = service(&e, &cookies, &canary, "CreateTaskFolder", &json!({"newTaskFolderName": "Errands", "parentGroupGuid": "6c0f3f0e-9a52-4c5b-9a6e-0d1b2a3c4d5e"})).await.json();
    assert_eq!(r["WasSuccessful"], true, "{r}");
    // A second header, its two default entries and the new entry.
    assert_eq!(nodes_of(&e, 5).await.len(), 7);
    let list = service(&e, &cookies, &canary, "GetTaskFolders", &json!({})).await.json();
    assert!(list["TaskGroups"][0]["TaskFolders"].as_array().unwrap().iter().any(|f| f["FolderName"] == "Errands"), "{list}");
}

/// Favorites: Inbox, Sent Items and Drafts at the first page load; `UpdateFavoriteFolder` adds, moves, renames and removes.
#[tokio::test]
async fn favorites_are_stored_and_updated() {
    let e = env().await;
    let (cookies, canary) = session(&e).await;
    service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await;
    service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await;
    let names = |v: &Value| v["Favorites"].as_array().unwrap().iter().map(|f| f["DisplayName"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    let fav = service(&e, &cookies, &canary, "GetFavorites", &Value::Null).await.json();
    assert_eq!(names(&fav), ["Inbox", "Sent Items", "Drafts"]);
    assert_eq!(nodes_of(&e, 1).await.len(), 3);
    let inbox = fav["Favorites"][0]["FolderId"].clone();
    let sent = fav["Favorites"][1]["FolderId"].clone();
    let update = |op: &str, folder: Value, name: &str, target: Value, mt: Value| {
        let (cookies, canary) = (cookies.clone(), canary.clone());
        let body = json!({"request": {"Operation": op, "Folder": {"FolderId": folder, "DisplayName": name}, "TargetFolderId": target, "MoveType": mt}});
        let e = &e;
        async move { service(e, &cookies, &canary, "UpdateFavoriteFolder", &body).await.json() }
    };
    let r = update("Add", inbox.clone(), "Inbox", Value::Null, Value::Null).await;
    assert_eq!((r["WasSuccessful"].clone(), r["IsAlreadyPresentBeforeAdd"].clone()), (json!(false), json!(true)), "{r}");
    assert!(r["ErrorMessage"].as_str().unwrap().ends_with("is already in the favorites folder list."));
    let r = update("Move", inbox.clone(), "Inbox", sent.clone(), json!("AfterTarget")).await;
    assert_eq!(r["WasSuccessful"], true, "{r}");
    assert_eq!(names(&service(&e, &cookies, &canary, "GetFavorites", &Value::Null).await.json()), ["Sent Items", "Inbox", "Drafts"]);
    let r = update("Rename", inbox.clone(), "Mine", Value::Null, Value::Null).await;
    assert_eq!(r["WasSuccessful"], true, "{r}");
    let r = update("Remove", sent.clone(), "Sent Items", Value::Null, Value::Null).await;
    assert_eq!(r["WasSuccessful"], true, "{r}");
    assert_eq!(names(&service(&e, &cookies, &canary, "GetFavorites", &Value::Null).await.json()), ["Mine", "Drafts"]);
    let r = update("Remove", sent, "Sent Items", Value::Null, Value::Null).await;
    assert_eq!(r["WasSuccessful"], false);
    assert!(r["ErrorMessage"].as_str().unwrap().contains("was not found in the favorites folder list"));
    let r = update("Move", inbox, "Mine", Value::Null, Value::Null).await;
    assert_eq!(r["ErrorMessage"], "TargetFolderId and MoveType must be set for Move operation.");
}

/// `SetCalendarGroupOrder` gives the group an ordinal between the group it follows and the next one.
#[tokio::test]
async fn calendar_groups_can_be_reordered() {
    let e = env().await;
    let (cookies, canary) = session(&e).await;
    let mut ids = Vec::new();
    for n in ["One", "Two"] {
        let r = service(&e, &cookies, &canary, "CreateCalendarGroup", &json!({"newGroupName": n})).await.json();
        assert_eq!(r["WasSuccessful"], true, "{r}");
        ids.push(r["NewGroupClassId"].as_str().unwrap().to_owned());
    }
    let order = || async {
        let g = service(&e, &cookies, &canary, "GetCalendarFolders", &json!({})).await.json();
        g["CalendarGroups"].as_array().unwrap().iter().map(|g| g["GroupName"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
    };
    let before = order().await;
    let r = service(&e, &cookies, &canary, "SetCalendarGroupOrder", &json!({"groupToPosition": ids[1], "beforeGroup": null})).await.json();
    assert_eq!(r["WasSuccessful"], true, "{r}");
    let after = order().await;
    assert_eq!(after.iter().position(|n| n == "Two"), Some(0), "{before:?} -> {after:?}");
    assert_eq!(service(&e, &cookies, &canary, "SetCalendarGroupOrder", &json!({"groupToPosition": "bad", "beforeGroup": null})).await.json()["ErrorCode"], 3);
    let missing = uuid::Uuid::new_v4().to_string();
    assert_eq!(service(&e, &cookies, &canary, "SetCalendarGroupOrder", &json!({"groupToPosition": missing, "beforeGroup": null})).await.json()["ErrorCode"], 23);
}

#[tokio::test]
async fn notification_settings_are_stored_in_the_user_options() {
    let e = env().await;
    let (cookies, canary) = session(&e).await;
    let r = service(&e, &cookies, &canary, "SetNotificationSettings", &json!({"settings": {"Body": {"EnableReminders": false, "EnableReminderSound": true, "NewItemNotify": 6}}})).await;
    assert_eq!(r.json(), json!(true), "{}", r.body);
    let cfg = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json();
    let o = &cfg["UserOptions"];
    assert_eq!((o["EnableReminders"].clone(), o["EnableReminderSound"].clone(), o["NewItemNotify"].clone()), (json!(false), json!(true), json!(6)), "{o}");
    assert_eq!(service(&e, &cookies, &canary, "SetNotificationSettings", &json!({})).await.status, StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn send_address_lists_automatic_first() {
    let e = env().await;
    let (cookies, canary) = session(&e).await;
    let r = service(&e, &cookies, &canary, "GetSendAddress", &json!({})).await.json();
    assert_eq!(r["WasSuccessful"], true, "{r}");
    let a = r["SendAddressCollection"]["SendAddresses"].as_array().unwrap();
    assert_eq!((a[0]["DisplayName"].clone(), a[1]["AddressId"].clone()), (json!("Automatic"), json!("alice@example.test")));
}

#[tokio::test]
async fn add_trusted_sender_extends_the_safe_senders() {
    let e = env().await;
    let (cookies, canary) = session(&e).await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = e.state.store.folder_by_role(alice.id, ex_store::FolderRole::Inbox).await.unwrap();
    let raw = b"From: Carol <carol@example.net>\r\nTo: alice@example.test\r\nSubject: hi\r\nMessage-ID: <1@x>\r\nDate: Mon, 1 Jan 2024 10:00:00 +0000\r\n\r\nhello\r\n";
    let item = e.state.store.append_message(alice.id, inbox.id, raw, ex_store::Flags::default(), &[], None).await.unwrap();
    let ids = ex_ews::EwsIds::new(&alice);
    let id = json!({"Id": ids.item_of(&item), "ChangeKey": ids.item_change_key(item.modseq)});
    for _ in 0..2 {
        assert_eq!(service(&e, &cookies, &canary, "AddTrustedSender", &json!({"itemId": id})).await.json(), json!(true));
    }
    let junk = service(&e, &cookies, &canary, "GetMailboxJunkEmailConfiguration", &json!({})).await.json();
    assert_eq!(junk["Options"]["TrustedSendersAndDomains"], json!(["carol@example.net"]), "{junk}");
}

/// `RefreshCalendarEvent` is a validated no-op on-premises; `ForwardCalendarEvent` needs forwardees.
#[tokio::test]
async fn refresh_and_forward_calendar_event_validate_the_request() {
    let e = env().await;
    let (cookies, canary) = session(&e).await;
    let hdr = json!({"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013"});
    let r = service(&e, &cookies, &canary, "RefreshCalendarEvent", &json!({"Header": hdr, "Body": {}})).await.json();
    assert_eq!(r["Body"]["ResponseCode"], "ErrorInvalidIdMalformed", "{r}");
    let r = service(&e, &cookies, &canary, "ForwardCalendarEvent", &json!({"Header": hdr, "Body": {"EventId": {"Id": "AAAA"}, "Forwardees": []}})).await.json();
    assert_eq!(r["Body"]["ResponseCode"], "ErrorInvalidArgument", "{r}");
    assert_eq!(r["Body"]["MessageText"], "A message needs to have at least one recipient.");
}

/// Another section's nodes do not decide where a favorite goes, and `AddTrustedSender` leaves the recipients list alone.
#[tokio::test]
async fn favorites_order_within_their_section_and_trusted_sender_keeps_recipients() {
    let e = env().await;
    let (cookies, canary) = session(&e).await;
    service(&e, &cookies, &canary, "GetCalendarFolders", &json!({})).await;
    service(&e, &cookies, &canary, "GetTaskFolders", &json!({})).await;
    service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await;
    let names = |v: &Value| v["Favorites"].as_array().unwrap().iter().map(|f| f["DisplayName"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    let fav = service(&e, &cookies, &canary, "GetFavorites", &Value::Null).await.json();
    let (inbox, drafts) = (fav["Favorites"][0]["FolderId"].clone(), fav["Favorites"][2]["FolderId"].clone());
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let ids = ex_ews::EwsIds::new(&alice);
    let junk = e.state.store.folder_by_role(alice.id, ex_store::FolderRole::JunkEmail).await.unwrap();
    let folder = json!({"Id": ids.folder(junk.id), "ChangeKey": ids.folder_change_key(junk.modseq)});
    let up = |op: &str, f: &Value, target: Value, mt: Value| {
        let body = json!({"request": {"Operation": op, "Folder": {"FolderId": f, "DisplayName": "Junk Email"}, "TargetFolderId": target, "MoveType": mt}});
        let (e, cookies, canary) = (&e, cookies.clone(), canary.clone());
        async move { service(e, &cookies, &canary, "UpdateFavoriteFolder", &body).await.json() }
    };
    assert_eq!(up("Add", &folder, drafts.clone(), json!("AfterTarget")).await["WasSuccessful"], true);
    assert_eq!(names(&service(&e, &cookies, &canary, "GetFavorites", &Value::Null).await.json()), ["Inbox", "Sent Items", "Drafts", "Junk Email"]);
    assert_eq!(up("Move", &folder, inbox, json!("BeforeTarget")).await["WasSuccessful"], true);
    assert_eq!(names(&service(&e, &cookies, &canary, "GetFavorites", &Value::Null).await.json())[0], "Junk Email");
    assert_eq!(up("Move", &folder, drafts, json!("AfterTarget")).await["WasSuccessful"], true);

    e.state.store.set_config(alice.id, "junk_email", Some(&json!({"TrustedRecipientsAndDomains": ["list@example.org"]}))).await.unwrap();
    let inbox_f = e.state.store.folder_by_role(alice.id, ex_store::FolderRole::Inbox).await.unwrap();
    let raw = b"From: carol@example.net\r\nTo: alice@example.test\r\nSubject: hi\r\nMessage-ID: <2@x>\r\nDate: Mon, 1 Jan 2024 10:00:00 +0000\r\n\r\nhello\r\n";
    let item = e.state.store.append_message(alice.id, inbox_f.id, raw, ex_store::Flags::default(), &[], None).await.unwrap();
    let id = json!({"Id": ids.item_of(&item), "ChangeKey": ids.item_change_key(item.modseq)});
    assert_eq!(service(&e, &cookies, &canary, "AddTrustedSender", &json!({"itemId": id})).await.json(), json!(true));
    let cfg = e.state.store.get_config(alice.id, "junk_email").await.unwrap().unwrap();
    assert_eq!((cfg["TrustedSendersAndDomains"].clone(), cfg["TrustedRecipientsAndDomains"].clone()), (json!(["carol@example.net"]), json!(["list@example.org"])));
}
