//! `SubscribeInternalCalendar`, `AcceptSharedCalendarInvite`, `UpdateSharingPermissions`, `DeleteSharingPermission`, the sharing
//! invitation commands and `GetSharingInformation` (`calsharing_ops.rs`) through real `service.svc` requests.

use super::*;
use base64::Engine as _;
use ex_store::{FolderRole, Trustee, folder_rights as fr};

fn calendar_id(id: &str) -> Value {
    json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "FolderId:#Exchange", "Id": id}})
}

#[tokio::test]
async fn permissions_update_delete_and_accept() {
    let e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    let b = logon(&e, "bob@example.test", "secret", "4").await;
    let (b, bc) = get_canary(&e, &b).await;
    let store = &e.state.store;
    let alice = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let bob = store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let cal = store.folder_by_role(alice.id, FolderRole::Calendar).await.unwrap();
    let cid = calendar_id(&ex_ews::EwsIds::new(&alice).folder(cal.id));
    let hdr = json!({"RequestServerVersion": "Exchange2013"});
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    let bob_id = b64(&ex_core::ids::legacy_dn("bob@example.test"));
    let call = |who: (&str, &str), action: &'static str, body: Value| {
        let (e, c, k, hdr) = (&e, who.0.to_owned(), who.1.to_owned(), hdr.clone());
        async move { service(e, &c, &k, action, &json!({"Header": hdr, "Body": body})).await }
    };

    // Alice shares with Bob (FullDetails); Bob gets the sharing message.
    let r = call((&a, &ac), "CreateSharingPermission", json!({"CalendarId": cid, "SharingRecipient": {"EmailAddress": "bob@example.test", "DetailLevel": "FullDetails", "ViewPrivateAppointments": false}})).await;
    assert_eq!(r.json()["Body"]["SharingPermissionId"], json!(bob_id), "{}", r.body);
    let inbox = store.folder_by_role(bob.id, FolderRole::Inbox).await.unwrap();
    let mut msg = None;
    for _ in 0..50 {
        msg = store.items(bob.id, inbox.id).await.unwrap().into_iter().find(|i| i.subject == "You're invited to share this calendar");
        if msg.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let mid = ex_ews::EwsIds::new(&bob).item_of(&msg.expect("the sharing message was delivered"));

    // UpdateSharingPermissions: Bob to Editor (rights change, the update message is sent); the same level again changes nothing.
    let upd = |level: &'static str, id: String| json!({"CalendarId": cid, "SharingRecipient": {"EmailAddress": "bob@example.test", "DetailLevel": level, "ViewPrivateAppointments": false, "Id": id}});
    let r = call((&a, &ac), "UpdateSharingPermissions", upd("Editor", bob_id.clone())).await;
    let m = r.json()["Body"].clone();
    assert_eq!((m["ResponseClass"].clone(), m["ResponseCode"].clone()), (json!("Success"), json!("NoError")), "{}", r.body);
    let ace = store.folder_acl(cal.id).await.unwrap().into_iter().find(|x| x.trustee == Trustee::Account(bob.id)).unwrap();
    assert!(ace.rights & fr::EDIT_ANY != 0, "{:x}", ace.rights);
    let r = call((&a, &ac), "UpdateSharingPermissions", upd("Editor", bob_id.clone())).await;
    assert_eq!(r.json()["Body"]["ResponseClass"], "Success", "{}", r.body);
    // Custom and an unknown permission are refused; a missing member is an invalid request.
    let r = call((&a, &ac), "UpdateSharingPermissions", upd("Custom", bob_id.clone())).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInternalServerError", "{}", r.body);
    let r = call((&a, &ac), "UpdateSharingPermissions", upd("Editor", b64("/o=x/cn=nobody"))).await;
    let m = r.json()["Body"].clone();
    assert_eq!((m["ResponseCode"].clone(), m["MessageText"].clone()), (json!("ErrorItemNotFound"), json!("Requested permission '/o=x/cn=nobody' cannot be found.")), "{}", r.body);
    let r = call((&a, &ac), "UpdateSharingPermissions", json!({"CalendarId": cid})).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInvalidRequest", "{}", r.body);
    // The Default entry is changed in place.
    let r = call((&a, &ac), "UpdateSharingPermissions", upd("LimitedDetails", b64("Default"))).await;
    assert_eq!(r.json()["Body"]["ResponseClass"], "Success", "{}", r.body);
    let acl = store.folder_acl(cal.id).await.unwrap();
    assert_eq!(acl.iter().find(|x| x.trustee == Trustee::Default).unwrap().rights, fr::VISIBLE | fr::FREE_BUSY_DETAILED);
    let r = call((&a, &ac), "UpdateSharingPermissions", upd("Delegate", b64("Default"))).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInternalServerError", "{}", r.body);

    // AcceptSharedCalendarInvite by Bob: an entry; again the same one; bad ids are errors.
    let acc = |id: Value| json!({"MessageId": id});
    let r = call((&b, &bc), "AcceptSharedCalendarInvite", acc(json!({"__type": "ItemId:#Exchange", "Id": mid}))).await;
    let m = r.json()["Body"].clone();
    assert_eq!((m["ResponseClass"].clone(), m["ResponseCode"].clone()), (json!("Success"), json!("NoError")), "{}", r.body);
    let entry = m["NewCalendarEntryId"]["Id"].clone();
    assert!(entry.is_string(), "{m}");
    let r = call((&b, &bc), "AcceptSharedCalendarInvite", acc(json!({"Id": mid}))).await;
    assert_eq!(r.json()["Body"]["NewCalendarEntryId"]["Id"], entry, "{}", r.body);
    let r = call((&b, &bc), "AcceptSharedCalendarInvite", acc(json!({"Id": ""}))).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInvalidRequest", "{}", r.body);
    let r = call((&b, &bc), "AcceptSharedCalendarInvite", acc(json!({"Id": "AAAA"}))).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInvalidOperation", "{}", r.body);

    // DeleteSharingPermission: Default cannot be removed, Bob's entry goes and he is told, an unknown id is a no-op.
    let del = |id: String| json!({"CalendarId": cid, "SharingPermissionId": id});
    let r = call((&a, &ac), "DeleteSharingPermission", del(b64("Default"))).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInternalServerError", "{}", r.body);
    let r = call((&a, &ac), "DeleteSharingPermission", del(b64("/o=x/cn=nobody"))).await;
    assert_eq!(r.json()["Body"]["ResponseClass"], "Success", "{}", r.body);
    let r = call((&a, &ac), "DeleteSharingPermission", del(bob_id.clone())).await;
    let m = r.json()["Body"].clone();
    assert_eq!((m["ResponseClass"].clone(), m["SharingPermissionId"].clone()), (json!("Success"), json!(bob_id)), "{}", r.body);
    assert!(!store.folder_acl(cal.id).await.unwrap().iter().any(|x| x.trustee == Trustee::Account(bob.id)));
    let mut told = false;
    for _ in 0..50 {
        told = store.items(bob.id, inbox.id).await.unwrap().iter().any(|i| i.subject == "I've removed permissions on your shared calendar");
        if told {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(told, "the removal notification was delivered");
    let r = call((&a, &ac), "DeleteSharingPermission", json!({"CalendarId": cid})).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInvalidRequest", "{}", r.body);
}

#[tokio::test]
async fn subscribe_internal_calendar_and_invitation_commands() {
    let e = env().await;
    let b = logon(&e, "bob@example.test", "secret", "4").await;
    let (b, bc) = get_canary(&e, &b).await;
    let store = &e.state.store;
    let bob = store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let other = crate::navnodes::OTHER_CALENDARS.to_string();
    let sub = |addr: &str, group: &str| json!({"request": {"EmailAddress": addr, "ParentGroupGuid": group}});

    let r = service(&e, &b, &bc, "SubscribeInternalCalendar", &sub("alice@example.test", &other)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v = r.json();
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone()), (json!(true), json!(0)), "{v}");
    let entry = v["NewCalendarEntryId"]["Id"].clone();
    assert!(entry.is_string(), "{v}");
    // The entry is named after the publisher and found again.
    let nodes = crate::navnodes::Nodes::open(&e.state, &bob).await.unwrap();
    assert!(nodes.calendar_nodes().await.iter().any(|n| n.is_entry() && n.subject == "Alice" && n.parent_group() == Some(crate::navnodes::OTHER_CALENDARS)));
    let v = service(&e, &b, &bc, "SubscribeInternalCalendar", &sub("ALICE@example.test", &other)).await.json();
    assert_eq!(v["NewCalendarEntryId"]["Id"], entry, "{v}");

    // CalendarActionError: own calendar 26, an address that is no mailbox 25, an unknown group 3.
    for (addr, group, code) in [("bob@example.test", other.as_str(), 26), ("nobody@example.test", other.as_str(), 25), ("alice@example.test", "6f1f1f1f-0000-4000-8000-000000000001", 3)] {
        let v = service(&e, &b, &bc, "SubscribeInternalCalendar", &sub(addr, group)).await.json();
        assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone()), (json!(false), json!(code)), "{addr}: {v}");
    }
    // `ValidateRequest`: a bad group guid or address is a fault.
    for body in [sub("alice@example.test", "nope"), sub("not an address", &other), json!({"request": {"ParentGroupGuid": other}})] {
        let r = service(&e, &b, &bc, "SubscribeInternalCalendar", &body).await;
        assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
        assert_eq!(r.json()["Body"]["ExceptionName"], "ErrorInvalidRequestException", "{}", r.body);
    }

    // The invitation commands of the consumer sharing need a NetId (`CalendarReference.RequireNetId`).
    let cal = store.folder_by_role(bob.id, FolderRole::Calendar).await.unwrap();
    let cid = calendar_id(&ex_ews::EwsIds::new(&bob).folder(cal.id));
    for action in ["UpdateSharingInvitation", "DeleteSharingInvitation"] {
        let r = service(&e, &b, &bc, action, &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"CalendarId": cid, "SharingInvitationId": "6f1f1f1f-0000-4000-8000-000000000001"}})).await;
        assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorAccessDenied", "{action}: {}", r.body);
        let r = service(&e, &b, &bc, action, &json!({"Body": {}})).await;
        assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInvalidRequest", "{action}: {}", r.body);
    }

    // GetSharingInfo is `return null`; GetSharingInformation validates the URL, then has no attachment data provider.
    let r = service(&e, &b, &bc, "GetSharingInfo", &json!({"attachmentUrl": "https://x.test/f"})).await;
    assert_eq!((r.status, r.body.trim()), (StatusCode::OK, "null"));
    let r = service(&e, &b, &bc, "GetSharingInformation", &json!({"attachmentUrl": ""})).await;
    assert_eq!((r.status, r.json()["Body"]["ExceptionName"].clone()), (StatusCode::INTERNAL_SERVER_ERROR, json!("ArgumentException")), "{}", r.body);
    let r = service(&e, &b, &bc, "GetSharingInformation", &json!({"attachmentUrl": "https://x.test/f"})).await;
    assert_eq!(r.json()["Body"]["ExceptionName"], "InvalidOperationException", "{}", r.body);
}
