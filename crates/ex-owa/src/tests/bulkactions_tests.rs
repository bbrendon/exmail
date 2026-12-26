//! `ApplyBulkItemAction` and `ApplyGroupedItemAction` (`bulkactions.rs`) through `service.svc`.

use super::mailactions_tests::account;
use super::*;
use chrono::{Duration, Utc};
use ex_store::{Flags, FolderRole};

fn mime(from: &str, subject: &str) -> Vec<u8> {
    format!("From: {from}\r\nTo: alice@example.test\r\nSubject: {subject}\r\nMessage-ID: <{subject}.{from}@x>\r\nMIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\nbody\r\n").into_bytes()
}

fn fid(id: &str) -> Value {
    json!({"__type": "FolderId:#Exchange", "Id": id})
}

#[tokio::test]
async fn bulk_item_action_moves_categorizes_and_validates() {
    let e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    let acct = account(&e, "alice@example.test").await;
    let st = &e.state.store;
    let inbox = st.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap();
    let drafts = st.folder_by_role(acct.id, FolderRole::Drafts).await.unwrap();
    let ids = ex_ews::EwsIds::new(&acct);
    let now = Utc::now();
    // bob: three messages, 10, 5 and 1 days old; carol: one.
    let mut bob = Vec::new();
    for (n, days) in [(1, 10), (2, 5), (3, 1)] {
        bob.push(st.append_message(acct.id, inbox.id, &mime("bob@example.test", &format!("b{n}")), Flags::SEEN, &[], Some(now - Duration::days(days))).await.unwrap());
    }
    let carol = st.append_message(acct.id, inbox.id, &mime("carol@example.test", "c1"), Flags::SEEN, &[], Some(now)).await.unwrap();
    let addr = |s: &str| json!([{"__type": "EmailAddress:#Exchange", "EmailAddress": s}]);
    let call = |body: Value| {
        let (e, a, ac) = (&e, a.clone(), ac.clone());
        async move { service(e, &a, &ac, "ApplyBulkItemAction", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": body})).await }
    };
    let src = fid(&ids.folder(inbox.id));
    let dst = fid(&ids.folder(drafts.id));

    // Validation: whole-call faults.
    let bad = call(json!({"SourceFolderId": src, "EmailAddresses": [{"EmailAddress": "nope"}], "ActionType": 0, "DestinationFolderId": dst, "CountType": 1})).await;
    assert_eq!(bad.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(bad.body.contains("ErrorInvalidSmtpAddressException"), "{}", bad.body);
    let bad = call(json!({"SourceFolderId": src, "EmailAddresses": addr("bob@example.test"), "ActionType": 0, "DestinationFolderId": dst, "CountType": 1, "KeepNCount": 21})).await;
    assert!(bad.body.contains("The keepN value for sweep action is not valid."), "{}", bad.body);
    let bad = call(json!({"SourceFolderId": src, "EmailAddresses": addr("bob@example.test"), "ActionType": 2})).await;
    assert!(bad.body.contains("The bulk action type is not valid."), "{}", bad.body);
    let bad = call(json!({"SourceFolderId": src, "EmailAddresses": addr("bob@example.test"), "ActionType": 1, "ItemPropertyToUpdate": {"Item": {"Categories": []}}})).await;
    assert_eq!(bad.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", bad.body);

    // Keep the newest one (Items, 1): the two older messages move.
    let r = call(json!({"SourceFolderId": src, "EmailAddresses": addr("bob@example.test"), "ActionType": 0, "DestinationFolderId": dst, "CountType": 1, "KeepNCount": 1})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let m = &r.json()["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!((m["ResponseClass"].clone(), m["NumberOfItemsProcessed"].clone()), (json!("Success"), json!(2)), "{m}");
    assert_eq!(st.items(acct.id, drafts.id).await.unwrap().len(), 2);
    assert_eq!(st.item(acct.id, bob[2].id).await.unwrap().folder_id, inbox.id);

    // A sender without mail in the folder is success with nothing processed (`NumberOfItemsProcessed` is omitted).
    let r = call(json!({"SourceFolderId": src, "EmailAddresses": addr("nobody@example.test"), "ActionType": 0, "DestinationFolderId": dst, "CountType": 1, "KeepNCount": 0})).await;
    let m = &r.json()["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!(m["ResponseClass"], "Success", "{m}");
    assert!(m.get("NumberOfItemsProcessed").is_none(), "{m}");

    // Days: bob's remaining message is one day old, so keeping 2 days moves nothing, keeping 0 moves it.
    let r = call(json!({"SourceFolderId": src, "EmailAddresses": addr("bob@example.test"), "ActionType": 0, "DestinationFolderId": dst, "CountType": 0, "KeepNCount": 2})).await;
    assert!(r.json()["Body"]["ResponseMessages"]["Items"][0].get("NumberOfItemsProcessed").is_none(), "{}", r.body);
    let r = call(json!({"SourceFolderId": src, "EmailAddresses": addr("bob@example.test"), "ActionType": 0, "DestinationFolderId": dst, "CountType": 0, "KeepNCount": 0})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["NumberOfItemsProcessed"], 1, "{}", r.body);

    // Categorize carol's mail.
    let r = call(json!({"SourceFolderId": src, "EmailAddresses": addr("carol@example.test"), "ActionType": 1, "ItemPropertyToUpdate": {"__type": "SetItemField:#Exchange", "Item": {"__type": "Message:#Exchange", "Categories": ["Red category"]}}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["NumberOfItemsProcessed"], 1, "{}", r.body);
    assert_eq!(st.item(acct.id, carol.id).await.unwrap().keywords, vec!["Red category".to_owned()]);

    // A destination that does not exist is one error message.
    let r = call(json!({"SourceFolderId": src, "EmailAddresses": addr("bob@example.test"), "ActionType": 0, "DestinationFolderId": fid(&ids.folder(999_999)), "CountType": 1})).await;
    let m = &r.json()["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!(m["ResponseCode"], "ErrorToFolderNotFound", "{m}");
}

#[tokio::test]
async fn grouped_item_action_deletes_and_sets_read_state() {
    let e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    let acct = account(&e, "alice@example.test").await;
    let st = &e.state.store;
    let inbox = st.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap();
    let deleted = st.folder_by_role(acct.id, FolderRole::DeletedItems).await.unwrap();
    let ids = ex_ews::EwsIds::new(&acct);
    let mut items = Vec::new();
    for (from, subject) in [("bob@example.test", "alpha"), ("bob@example.test", "alpha"), ("carol@example.test", "beta")] {
        items.push(st.append_message(acct.id, inbox.id, &mime(from, subject), Flags::default(), &[], None).await.unwrap());
    }
    let call = |body: Value| {
        let (e, a, ac) = (&e, a.clone(), ac.clone());
        async move { service(e, &a, &ac, "ApplyGroupedItemAction", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": body})).await }
    };
    let parent = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": fid(&ids.folder(inbox.id))});
    let prop = |u: &str| json!({"__type": "PropertyUri:#Exchange", "FieldURI": u});

    // Constructor checks are faults.
    let r = call(json!({"GroupValues": [], "ParentFolderId": parent, "GroupByProperty": prop("Subject"), "GroupAction": {"Action": "Delete"}})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(r.body.contains("[ApplyGroupedItemAction::Constructor] request.GroupValues is empty."), "{}", r.body);
    let r = call(json!({"GroupValues": ["x"], "ParentFolderId": parent, "GroupByProperty": prop("Size"), "GroupAction": {"Action": "Delete"}})).await;
    assert!(r.body.contains("ErrorUnsupportedPathForSortGroupException"), "{}", r.body);

    // Mark the group "alpha" as read; beta stays unread.
    let r = call(json!({"GroupValues": ["alpha"], "ParentFolderId": parent, "GroupByProperty": prop("Subject"), "GroupAction": {"Action": "SetReadState", "IsRead": true}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseClass"], "Success", "{}", r.body);
    let seen = |id: i64| {
        let st = st.clone();
        let aid = acct.id;
        async move { st.item(aid, id).await.unwrap().flags.contains(Flags::SEEN) }
    };
    assert!(seen(items[0].id).await && seen(items[1].id).await);
    assert!(!seen(items[2].id).await);

    // Delete the group "bob@example.test" by sender and "gamma" (no such group): the first moves to Deleted Items
    // and answers the new ids, the second succeeds with nothing.
    let r = call(json!({"GroupValues": ["bob@example.test", "gamma"], "ParentFolderId": parent, "GroupByProperty": prop("From"), "GroupAction": {"Action": "Delete"}})).await;
    let v = r.json();
    let msgs = v["Body"]["ResponseMessages"]["Items"].as_array().unwrap();
    assert_eq!(msgs.len(), 2, "{}", r.body);
    assert_eq!(msgs[0]["MovedItemIds"].as_array().map(Vec::len), Some(2), "{}", r.body);
    assert!(msgs[1].get("MovedItemIds").is_none() && msgs[1]["ResponseClass"] == "Success", "{}", r.body);
    assert_eq!(st.item(acct.id, items[0].id).await.unwrap().folder_id, deleted.id);
    assert_eq!(st.item(acct.id, items[2].id).await.unwrap().folder_id, inbox.id);

    // HardDelete destroys the item.
    let r = call(json!({"GroupValues": ["beta"], "ParentFolderId": parent, "GroupByProperty": prop("Subject"), "GroupAction": {"Action": "Delete", "DeleteType": "HardDelete"}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseClass"], "Success", "{}", r.body);
    assert!(st.item(acct.id, items[2].id).await.is_err());
}

/// A permanent delete from a view of a held mailbox keeps the message in Recoverable Items\Purges.
#[tokio::test]
async fn a_hold_keeps_a_hard_delete() {
    let e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    let acct = account(&e, "alice@example.test").await;
    let st = &e.state.store;
    st.set_attr(acct.id, ex_store::quota::attrs::LITIGATION_HOLD, "true", ex_store::Source::Local).await.unwrap();
    let inbox = st.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap();
    let item = st.append_message(acct.id, inbox.id, &mime("bob@example.test", "beta"), Flags::default(), &[], None).await.unwrap();
    let parent = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": fid(&ex_ews::EwsIds::new(&acct).folder(inbox.id))});
    let body = json!({"GroupValues": ["beta"], "ParentFolderId": parent, "GroupByProperty": {"__type": "PropertyUri:#Exchange", "FieldURI": "Subject"}, "GroupAction": {"Action": "Delete", "DeleteType": "HardDelete"}});
    let r = service(&e, &a, &ac, "ApplyGroupedItemAction", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": body})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let purges = st.dumpster_folder(acct.id, ex_store::DumpsterFolder::Purges).await.unwrap();
    assert_eq!(st.item(acct.id, item.id).await.unwrap().folder_id, purges.id);
}
