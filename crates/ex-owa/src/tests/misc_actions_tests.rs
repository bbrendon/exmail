//! `UpdateGlobalDelegateOptions`, `GetMessageCategory`, `ReportMessageToSafetyLibrary`, `GetSupportOfficeFaqs`,
//! `GetAttachmentDownloadToken` (`misc_actions.rs`) and `UpdateLightning` / `GetUnseenLightningIds` (`lightning.rs`) through
//! real `service.svc` requests.

use super::mailactions_tests::{account, deliver, fault_pair, hdr, item_id};
use super::*;
use ex_store::FolderRole;

struct Alice {
    e: Env,
    cookies: String,
    canary: String,
}

async fn alice() -> Alice {
    let e = env().await;
    let c = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &c).await;
    Alice { e, cookies, canary }
}

impl Alice {
    async fn call(&self, action: &str, body: Value) -> Resp {
        service(&self.e, &self.cookies, &self.canary, action, &body).await
    }
}

#[tokio::test]
async fn global_delegate_options_change_the_meeting_message_delivery() {
    let a = alice().await;
    let acct = account(&a.e, "alice@example.test").await;
    let cal = a.e.state.store.folder_by_role(acct.id, FolderRole::Calendar).await.unwrap();
    let inbox = a.e.state.store.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap();
    let ids = ex_ews::EwsIds::new(&acct);
    let req = |state: &Env| crate::Req { state: state.state.clone(), method: axum::http::Method::GET, path: "/".into(), lpath: "/".into(), query: String::new(), headers: axum::http::HeaderMap::new(), host: "x".into(), scheme: "https" };
    let delivery = || async { crate::calshare_write::delegates(&req(&a.e), &acct).await.delivery };
    let call = |cid: Value, opt: Value| {
        let mut b = json!({"__type": "UpdateGlobalDelegateOptionsRequest:#Exchange"});
        if !cid.is_null() {
            b["CalendarId"] = cid;
        }
        if !opt.is_null() {
            b["SelectedDeliveryOption"] = opt;
        }
        a.call("UpdateGlobalDelegateOptions", json!({"Header": hdr(), "Body": b}))
    };
    let fid = |id: i64| json!({"__type": "FolderId:#Exchange", "Id": ids.folder(id)});
    let code = |r: &Resp| r.json()["Body"]["ResponseCode"].clone();
    let r = call(fid(cal.id), json!("DelegatesOnly")).await;
    assert_eq!((r.status, code(&r)), (StatusCode::OK, json!("NoError")), "{}", r.body);
    assert_eq!(delivery().await, 1);
    let r = call(fid(cal.id), json!("NoForward")).await;
    assert_eq!(code(&r), "NoError", "{}", r.body);
    assert_eq!(delivery().await, 4);
    // `None` (a missing member) converts as DelegatesAndMe.
    let r = call(fid(cal.id), Value::Null).await;
    assert_eq!(code(&r), "NoError", "{}", r.body);
    assert_eq!(delivery().await, 2);
    // Another folder changes nothing; no calendar id is `ErrorInvalidRequest`; a malformed id is an id error.
    let r = call(fid(inbox.id), json!("DelegatesOnly")).await;
    assert_eq!(code(&r), "NoError", "{}", r.body);
    assert_eq!(delivery().await, 2);
    let r = call(Value::Null, json!("DelegatesOnly")).await;
    assert_eq!(code(&r), "ErrorInvalidRequest", "{}", r.body);
    let r = call(json!({"__type": "FolderId:#Exchange", "Id": "AAAA"}), json!("DelegatesOnly")).await;
    assert_eq!(code(&r), "ErrorInvalidIdMalformed", "{}", r.body);
    assert_eq!(delivery().await, 2);
}

#[tokio::test]
async fn message_categories_are_the_master_list() {
    let a = alice().await;
    let r = a.call("GetMessageCategory", json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v = r.json();
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone()), (json!(true), json!(0)), "{}", r.body);
    let list = v["MessageCategoryCollection"]["MessageCategories"].as_array().expect("categories");
    let boot = a.call("GetOwaUserConfiguration", json!({})).await.json();
    let master = boot["MasterCategoryList"]["MasterList"].as_array().unwrap();
    assert_eq!(list.len(), master.len(), "{}", r.body);
    assert!(!list.is_empty());
    for (c, m) in list.iter().zip(master) {
        assert_eq!((c["Name"].clone(), c["Color"].clone()), (m["Name"].clone(), m["Color"].clone()));
    }
}

#[tokio::test]
async fn safety_reports_move_the_message_and_list_the_sender() {
    let a = alice().await;
    let acct = account(&a.e, "alice@example.test").await;
    let raw = b"From: spammer@elsewhere.test\r\nTo: alice@example.test\r\nSubject: win\r\nMessage-ID: <s1@x.test>\r\n\r\nbuy\r\n";
    let (item, id) = deliver(&a.e, "alice@example.test", raw).await;
    let report = |action: Value, ids: Vec<Value>| a.call("ReportMessageToSafetyLibrary", json!({"Header": hdr(), "ItemIds": ids, "ReportAction": action}));
    let r = report(json!(1), vec![item_id(&id)]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["ReportSucccess"], json!([true]), "{}", r.body);
    let junk = a.e.state.store.folder_by_role(acct.id, FolderRole::JunkEmail).await.unwrap();
    assert_eq!(a.e.state.store.item(acct.id, item.id).await.unwrap().folder_id, junk.id);
    let cfg = a.e.state.store.get_config(acct.id, "junk_email").await.unwrap().unwrap();
    assert!(cfg["BlockedSendersAndDomains"].as_array().unwrap().iter().any(|s| s == "spammer@elsewhere.test"), "{cfg}");
    // Not junk (by name) brings it back to the Inbox and trusts the sender.
    let new_id = ex_ews::EwsIds::new(&acct).item(item.id);
    let r = report(json!("NotJunk"), vec![item_id(&new_id)]).await;
    assert_eq!(r.json()["ReportSucccess"], json!([true]), "{}", r.body);
    let inbox = a.e.state.store.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap();
    assert_eq!(a.e.state.store.item(acct.id, item.id).await.unwrap().folder_id, inbox.id);
    // A message that is not there: false, not a fault.
    let r = report(json!(1), vec![item_id("AAAA")]).await;
    assert_eq!(r.json()["ReportSucccess"], json!([false]), "{}", r.body);
    // Validate: no items, no action; the loader supports Junk, NotJunk and Phish only.
    assert_eq!(report(json!(1), vec![]).await.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(report(json!(0), vec![item_id(&id)]).await.status, StatusCode::INTERNAL_SERVER_ERROR);
    let r = report(json!(4), vec![item_id(&id)]).await;
    assert_eq!(fault_pair(&r).0, "ArgumentNotSupportedException");
}

#[tokio::test]
async fn faqs_and_download_token() {
    let a = alice().await;
    let r = a.call("GetSupportOfficeFaqs", json!({"faqRequest": {"SearchQuery": "mail"}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.json()["webPages"].is_null());
    let r = a.call("GetAttachmentDownloadToken", json!({})).await;
    assert_eq!((r.status, r.json()), (StatusCode::OK, json!("NoDownloadDomainConfigured")));
    // With a `redirect` the command ends the request with 400.
    let path = "/owa/service.svc?action=GetAttachmentDownloadToken&EP=1&redirect=%2Fowa%2Fattachment.ashx%3Fid%3D1";
    let r = send(&a.e, "POST", path, &[("cookie", &a.cookies), ("x-owa-canary", &a.canary), ("action", "GetAttachmentDownloadToken"), ("content-type", "application/json; charset=utf-8")], "{}").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn lightning_updates_remove_and_throttle_tips() {
    let a = alice().await;
    let ids = |r: &Resp| r.json()["Identities"].clone();
    // An update before the first read is ignored (no `OWA.Lightning` configuration yet).
    let r = a.call("UpdateLightning", json!({"Header": hdr(), "Identities": [17]})).await;
    assert_eq!((r.status, r.json()), (StatusCode::OK, json!(true)), "{}", r.body);
    let r = a.call("GetUnseenLightningIds", json!({})).await;
    assert_eq!(ids(&r), json!([56, 42, 55, 17, 35, 47, 48, 57, 60]), "{}", r.body);
    // 17 and 55 are removed (their `OnUpdate` is true); 17 is a rolling FeatureDiscovery tip, so 56 (same category) is quiet
    // for 30 days; 42 is a rolling UpSell tip that stays, but the whole UpSell category (35, 42, 47) is quiet for 30 days.
    let r = a.call("UpdateLightning", json!({"Header": hdr(), "Identities": [17, 55, 42]})).await;
    assert_eq!(r.json(), json!(true), "{}", r.body);
    let r = a.call("GetUnseenLightningIds", json!({})).await;
    assert_eq!(ids(&r), json!([48, 57, 60]), "{}", r.body);
    assert_eq!(r.json()["UnseenItems"][0], json!({"Category": 9, "Id": 48}));
    // The first-run tip comes back after its interval (0 days for the first showing); showing it counts.
    let r = a.call("UpdateLightning", json!({"Header": hdr(), "Identities": [57, 60, 56, 48]})).await;
    assert_eq!(r.json(), json!(true));
    let r = a.call("GetUnseenLightningIds", json!({})).await;
    // 48 (UpSellExperiment) is throttled; 57 waits 7 days for its second showing; 60 waits 8 days.
    assert_eq!((ids(&r), r.json()["UnseenItems"].clone()), (Value::Null, Value::Null), "{}", r.body);
    // No identities member: `ArgumentNullException`.
    let r = a.call("UpdateLightning", json!({"Header": hdr()})).await;
    assert_eq!(fault_pair(&r).0, "ArgumentNullException");
}
