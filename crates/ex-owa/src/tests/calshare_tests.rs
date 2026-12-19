//! Calendar sharing writers (`calshare_write.rs`) through real `service.svc` requests: Alice shares her calendar with Bob,
//! Bob accepts the sharing message.

use super::*;
use ex_store::{FolderRole, Trustee, folder_rights as fr};

#[tokio::test]
async fn invite_accept_update_and_delete() {
    let e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    let b = logon(&e, "bob@example.test", "secret", "4").await;
    let (b, bc) = get_canary(&e, &b).await;
    let store = &e.state.store;
    let alice = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let bob = store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let cal = store.folder_by_role(alice.id, FolderRole::Calendar).await.unwrap();
    let cid = json!({"__type": "ItemId:#Exchange", "Id": ex_ews::EwsIds::new(&alice).folder(cal.id)});
    let bob_dn = ex_core::ids::legacy_dn("bob@example.test");

    // SendCalendarSharingInvite: Bob gets FullDetails (Reviewer + free/busy details), an IPM.Sharing message arrives.
    let req = json!({"request": {"CalendarId": cid, "Subject": "Sharing", "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "HTML", "Value": "<p>hi</p>"},
        "SharingRecipients": [{"EmailAddress": {"Name": "Bob", "EmailAddress": "bob@example.test", "RoutingType": "SMTP"}, "DetailLevel": "FullDetails", "ViewPrivateAppointments": false},
                              {"EmailAddress": {"Name": "Out", "EmailAddress": "out@other.test", "RoutingType": "SMTP"}, "DetailLevel": "FullDetails"}]}});
    let v = service(&e, &a, &ac, "SendCalendarSharingInvite", &req).await;
    assert_eq!(v.status, StatusCode::OK, "{}", v.body);
    let v = v.json();
    assert_eq!(v["SuccessResponses"], json!(["bob@example.test"]), "{v}");
    assert_eq!(v["InvitationIds"], json!([bob_dn]), "{v}");
    assert_eq!(v["FailureResponses"][0]["Recipient"], "out@other.test", "{v}");
    let ace = store.folder_acl(cal.id).await.unwrap().into_iter().find(|x| x.trustee == Trustee::Account(bob.id)).unwrap();
    assert_eq!(ace.rights, fr::ROLE_REVIEWER | fr::VISIBLE | fr::FREE_BUSY_SIMPLE | fr::FREE_BUSY_DETAILED);
    let inbox = store.folder_by_role(bob.id, FolderRole::Inbox).await.unwrap();
    let mut msg = None;
    for _ in 0..50 {
        msg = store.items(bob.id, inbox.id).await.unwrap().into_iter().find(|i| i.subject == "Sharing");
        if msg.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let all: Vec<_> = store.items(bob.id, inbox.id).await.unwrap().into_iter().map(|i| (i.item_class.clone(), i.subject.clone())).collect();
    let msg = msg.unwrap_or_else(|| panic!("the IPM.Sharing message was delivered: {all:?}"));
    let mid = ex_ews::EwsIds::new(&bob).item_of(&msg);

    // The reader shows it, with the id the writers take.
    let list = service(&e, &a, &ac, "GetCalendarSharingPermissions", &json!({"request": {"CalendarId": cid}})).await.json();
    assert_eq!((list["Recipients"][0]["CurrentDetailLevel"].clone(), list["Recipients"][0]["ID"].clone()), (json!("FullDetails"), json!(bob_dn)), "{list}");

    // AddSharedCalendar by Bob: a node; the second call answers the same node.
    let add = |mid: String| {
        let (e, b, bc) = (&e, b.clone(), bc.clone());
        async move { service(e, &b, &bc, "AddSharedCalendar", &json!({"request": {"MessageId": {"__type": "ItemId:#Exchange", "Id": mid}}})).await }
    };
    let n1 = add(mid.clone()).await.json();
    assert_eq!((n1["WasSuccessful"].clone(), n1["ErrorCode"].clone()), (json!(true), json!(0)), "{n1}");
    let n2 = add(mid.clone()).await.json();
    assert_eq!(n1["NewCalendarEntryId"]["Id"], n2["NewCalendarEntryId"]["Id"], "{n2}");
    let folders = service(&e, &b, &bc, "GetCalendarFolders", &json!({})).await;
    assert_eq!(folders.status, StatusCode::OK, "{}", folders.body);

    // UpdateCalendarSharingPermissions: Bob to Editor; an unknown id is an error response.
    let upd = service(&e, &a, &ac, "UpdateCalendarSharingPermissions", &json!({"Body": {"CalendarId": cid, "ID": bob_dn, "detailLevel": "Editor", "privateAppointments": false}})).await.json();
    assert_eq!(upd["Body"]["ResponseClass"], "Success", "{upd}");
    let ace = store.folder_acl(cal.id).await.unwrap().into_iter().find(|x| x.trustee == Trustee::Account(bob.id)).unwrap();
    assert!(ace.rights & fr::EDIT_ANY != 0);
    let missing = service(&e, &a, &ac, "UpdateCalendarSharingPermissions", &json!({"Body": {"CalendarId": cid, "ID": "nobody", "detailLevel": "Editor"}})).await.json();
    assert_eq!(missing["Body"]["ResponseClass"], "Error", "{missing}");

    // SetCalendarSharingPermissions: a list without Bob removes him; Default is untouched.
    store.set_folder_ace(cal.id, Trustee::Default, fr::ROLE_REVIEWER).await.unwrap();
    let set = service(&e, &a, &ac, "SetCalendarSharingPermissions", &json!({"request": {"CalendarId": cid, "Recipients": [], "SelectedDeliveryOption": 1}})).await.json();
    assert_eq!((set["WasSuccessful"].clone(), set["ErrorCode"].clone()), (json!(true), json!(0)), "{set}");
    let acl = store.folder_acl(cal.id).await.unwrap();
    assert!(!acl.iter().any(|x| x.trustee == Trustee::Account(bob.id)) && acl.iter().any(|x| x.trustee == Trustee::Default), "{acl:?}");

    // Delegate: invited as Delegate, listed as Delegate, deleted as a delegate.
    let req = json!({"request": {"CalendarId": cid, "Subject": "Sharing", "Body": {"BodyType": "Text", "Value": "x"},
        "SharingRecipients": [{"EmailAddress": {"Name": "Bob", "EmailAddress": "bob@example.test", "RoutingType": "SMTP"}, "DetailLevel": "Delegate", "ViewPrivateAppointments": true}]}});
    assert_eq!(service(&e, &a, &ac, "SendCalendarSharingInvite", &req).await.json()["SuccessResponses"], json!(["bob@example.test"]));
    let list = service(&e, &a, &ac, "GetCalendarSharingPermissions", &json!({"request": {"CalendarId": cid}})).await.json();
    assert_eq!((list["Recipients"][0]["CurrentDetailLevel"].clone(), list["Recipients"][0]["ViewPrivateAppointments"].clone(), list["CurrentDeliveryOption"].clone()), (json!("Delegate"), json!(true), json!(3)), "{list}");
    let del = service(&e, &a, &ac, "DeleteCalendarSharingPermissions", &json!({"Body": {"CalendarId": cid, "ID": bob_dn}})).await.json();
    assert_eq!(del["Body"]["ResponseClass"], "Success", "{del}");
    let list = service(&e, &a, &ac, "GetCalendarSharingPermissions", &json!({"request": {"CalendarId": cid}})).await.json();
    assert_eq!(list["Recipients"], json!([]), "{list}");
}

#[tokio::test]
async fn publishing_and_internet_calendars() {
    let e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let cal = e.state.store.folder_by_role(alice.id, FolderRole::Calendar).await.unwrap();
    let cid = json!({"Id": ex_ews::EwsIds::new(&alice).folder(cal.id)});
    let stop = service(&e, &a, &ac, "SetCalendarPublishing", &json!({"request": {"CalendarId": cid, "Publish": false}})).await.json();
    assert_eq!((stop["WasSuccessful"].clone(), stop["ErrorCode"].clone()), (json!(true), json!(0)), "{stop}");
    let publish = service(&e, &a, &ac, "SetCalendarPublishing", &json!({"request": {"CalendarId": cid, "Publish": true, "DetailLevel": "FullDetails"}})).await;
    assert_eq!(publish.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", publish.body);
    let g = "6c6c0a4e-7b0a-4a39-8f0e-4c8f1a1f3d11";
    let bad = service(&e, &a, &ac, "SubscribeInternetCalendar", &json!({"request": {"ICalUrl": "not a url", "ParentGroupGuid": g}})).await.json();
    assert_eq!(bad["ErrorCode"], 28, "{bad}");
    let none = service(&e, &a, &ac, "SubscribeInternetCalendar", &json!({"request": {"ICalUrl": "https://example.test/c.ics", "ParentGroupGuid": g}})).await.json();
    assert_eq!((none["WasSuccessful"].clone(), none["ErrorCode"].clone()), (json!(false), json!(25)), "{none}");
    assert_eq!(service(&e, &a, &ac, "SubscribeInternetCalendar", &json!({"request": {"ICalUrl": "https://x.test/", "ParentGroupGuid": "x"}})).await.status, StatusCode::INTERNAL_SERVER_ERROR);
}
