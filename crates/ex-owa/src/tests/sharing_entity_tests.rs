//! `GetSharingPermissions`, `GetSharingPermissionInfo`, `CreateSharingPermission` and `GetSharingInvitations`
//! (`sharing_entity.rs`) through real `service.svc` requests.

use super::*;
use base64::Engine as _;
use ex_store::{FolderRole, Trustee, folder_rights as fr};

fn calendar_id(id: &str) -> Value {
    json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "FolderId:#Exchange", "Id": id}})
}

#[tokio::test]
async fn permissions_info_create_and_invitations() {
    let e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    let store = &e.state.store;
    let alice = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let bob = store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let cal = store.folder_by_role(alice.id, FolderRole::Calendar).await.unwrap();
    let cid = calendar_id(&ex_ews::EwsIds::new(&alice).folder(cal.id));
    let hdr = json!({"RequestServerVersion": "Exchange2013"});
    let call = |action: &'static str, body: Value| {
        let (e, a, ac, hdr) = (&e, a.clone(), ac.clone(), hdr.clone());
        async move { service(e, &a, &ac, action, &json!({"Header": hdr, "Body": body})).await }
    };
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);

    // The default calendar lists the Default entry, "My Organization", which can be neither removed nor given a delegate level.
    let r = call("GetSharingPermissions", json!({"CalendarId": cid})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let m = r.json()["Body"].clone();
    assert_eq!((m["ResponseClass"].clone(), m["ResponseCode"].clone()), (json!("Success"), json!("NoError")), "{m}");
    let all = m["Recipients"].as_array().unwrap();
    let default = all.last().unwrap();
    assert_eq!(default["Id"], json!(b64("Default")), "{m}");
    assert_eq!(default["EmailAddress"]["Name"], "My Organization", "{m}");
    assert_eq!(default["IsRemovable"], false, "{m}");
    assert_eq!(default["AllowedDetailLevels"], json!(["Disabled", "AvailabilityOnly", "LimitedDetails", "FullDetails", "Editor"]), "{m}");
    assert_eq!(m["CurrentDeliveryOption"], 1, "{m}");

    // No calendar id: the request is invalid (a message error, `ValidateRequest` runs in `Execute`).
    let r = call("GetSharingPermissions", json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInvalidRequest", "{}", r.body);

    // Info: a mailbox of the organization gets every level of a default calendar; an unknown address has no sharing handler.
    let r = call("GetSharingPermissionInfo", json!({"EmailAddress": "bob@example.test", "CalendarId": cid})).await;
    let m = r.json()["Body"].clone();
    assert_eq!(m["IsSharingAllowed"], true, "{m}");
    assert_eq!(m["Recipient"]["AllowedDetailLevels"], json!(["AvailabilityOnly", "LimitedDetails", "FullDetails", "Editor", "Delegate"]), "{m}");
    assert_eq!((m["Recipient"]["CurrentDetailLevel"].clone(), m["Recipient"]["IsInsideOrganization"].clone()), (json!("FullDetails"), json!(true)), "{m}");
    assert_eq!(m["Recipient"]["EmailAddress"]["EmailAddress"], "bob@example.test", "{m}");
    let r = call("GetSharingPermissionInfo", json!({"EmailAddress": "out@other.test", "CalendarId": cid})).await;
    let m = r.json()["Body"].clone();
    assert_eq!(m["IsSharingAllowed"], false, "{m}");
    assert!(m["Recipient"]["EmailAddress"].is_null() && m["Recipient"]["AllowedDetailLevels"].is_null(), "{m}");
    let r = call("GetSharingPermissionInfo", json!({"EmailAddress": "not an address", "CalendarId": cid})).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInvalidRequest", "{}", r.body);

    // Create: Bob gets FullDetails and the id of the new permission is the encoded index string of his principal.
    let r = call("CreateSharingPermission", json!({"CalendarId": cid, "SharingRecipient": {"EmailAddress": "bob@example.test", "DetailLevel": "FullDetails", "ViewPrivateAppointments": false}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let m = r.json()["Body"].clone();
    assert_eq!((m["ResponseClass"].clone(), m["SharingPermissionId"].clone()), (json!("Success"), json!(b64(&ex_core::ids::legacy_dn("bob@example.test")))), "{m}");
    let ace = store.folder_acl(cal.id).await.unwrap().into_iter().find(|x| x.trustee == Trustee::Account(bob.id)).unwrap();
    assert_eq!(ace.rights, fr::ROLE_REVIEWER | fr::VISIBLE | fr::FREE_BUSY_SIMPLE | fr::FREE_BUSY_DETAILED);
    let r = call("GetSharingPermissions", json!({"CalendarId": cid})).await;
    let m = r.json()["Body"].clone();
    let entry = m["Recipients"].as_array().unwrap().iter().find(|x| x["EmailAddress"]["EmailAddress"] == "bob@example.test").unwrap_or_else(|| panic!("{m}"));
    assert_eq!((entry["CurrentDetailLevel"].clone(), entry["IsRemovable"].clone()), (json!("FullDetails"), json!(true)), "{m}");

    // Create refusals: a recipient without a sharing handler, Custom, a bad address, a missing member.
    for (rec, why) in [
        (json!({"EmailAddress": "out@other.test", "DetailLevel": "FullDetails"}), "no sharing handler"),
        (json!({"EmailAddress": "bob@example.test", "DetailLevel": "Custom"}), "custom level"),
        (json!({"EmailAddress": "bob", "DetailLevel": "FullDetails"}), "bad address"),
        (json!({"EmailAddress": "out@other.test", "DetailLevel": "Editor"}), "editor for an unknown recipient"),
    ] {
        let r = call("CreateSharingPermission", json!({"CalendarId": cid, "SharingRecipient": rec})).await;
        assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInternalServerError", "{why}: {}", r.body);
    }
    let r = call("CreateSharingPermission", json!({"CalendarId": cid, "SharingRecipient": {"EmailAddress": "bob@example.test"}})).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInvalidRequest", "{}", r.body);

    // Invitations need a consumer mailbox (NetId): an on-premises mailbox is refused.
    let r = call("GetSharingInvitations", json!({"CalendarId": cid})).await;
    let m = r.json()["Body"].clone();
    assert_eq!((m["ResponseClass"].clone(), m["ResponseCode"].clone()), (json!("Error"), json!("ErrorAccessDenied")), "{m}");
    let r = call("GetSharingInvitations", json!({})).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInvalidRequest", "{}", r.body);
}
