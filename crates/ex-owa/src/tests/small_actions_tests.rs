//! `GetUserOofSettings`, `GetUserRetentionPolicyTags`, `RemoveMobileDevice` / `ClearMobileDevice`, `GetExtensibilityContext`
//! and `InferenceClassification` through `service.svc`.

use super::mailactions_tests::account;
use super::*;
use ex_directory::shell::MobileDevices;

fn hdr() -> Value {
    json!({"RequestServerVersion": "Exchange2013"})
}

#[tokio::test]
async fn oof_settings_is_a_fault_and_retention_tags_are_listed() {
    let e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    let r = service(&e, &a, &ac, "GetUserOofSettings", &json!({"Header": hdr(), "Body": {"__type": "GetUserOofSettingsRequest:#Exchange", "Mailbox": {"__type": "EmailAddress:#Exchange", "Address": "alice@example.test"}}})).await;
    assert_eq!(r.status.as_u16(), 500, "{}", r.body);
    let v = r.json();
    assert_eq!((v["Body"]["ExceptionName"].clone(), v["Body"]["FaultMessage"].clone()), (json!("NotImplementedException"), json!("The method or operation is not implemented.")));
    // The tag list is empty while the mailbox has no retention policy (no `IPM.Configuration.MRM` configuration).
    let r = service(&e, &a, &ac, "GetUserRetentionPolicyTags", &json!({"Header": hdr(), "Body": {"__type": "GetUserRetentionPolicyTagsRequest:#Exchange"}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let m = &r.json()["Body"];
    assert_eq!((m["ResponseClass"].clone(), m["ResponseCode"].clone()), (json!("Success"), json!("NoError")), "{}", r.body);
    assert!(m["RetentionPolicyTags"].as_array().is_none_or(Vec::is_empty), "{}", r.body);
    // With a policy and the Managed Folder Assistant's pass, the policy's tags are listed (the EWS operation's answer).
    let store = &e.state.store;
    let alice = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let pols = ex_directory::retention::load_policies(store).await.unwrap();
    store.set_attr(alice.id, ex_directory::retention::POLICY_ATTR, &pols[0].guid, ex_store::Source::Local).await.unwrap();
    ex_directory::mrm::run_mailbox(store, alice.id, chrono::Utc::now()).await.unwrap();
    let r = service(&e, &a, &ac, "GetUserRetentionPolicyTags", &json!({"Header": hdr(), "Body": {"__type": "GetUserRetentionPolicyTagsRequest:#Exchange"}})).await;
    let tags = r.json()["Body"]["RetentionPolicyTags"].clone();
    let names: Vec<String> = tags.as_array().unwrap_or(&vec![]).iter().filter_map(|t| t["DisplayName"].as_str().map(str::to_owned)).collect();
    assert!(names.contains(&"1 Week Delete".to_owned()) && names.len() == 11, "{}", r.body);
}

#[tokio::test]
async fn meeting_time_candidates_are_off_and_schedules_view_is_empty() {
    let e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    let r = service(&e, &a, &ac, "FindMeetingTimeCandidates", &json!({"Header": hdr(), "Body": {"__type": "FindMeetingTimeCandidatesRequest:#Exchange"}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let m = &r.json()["Body"];
    assert_eq!((m["ResponseClass"].clone(), m["ResponseCode"].clone()), (json!("Error"), json!("ErrorExchangeApplicationNotEnabled")), "{}", r.body);
    // No Schedules default folder, no schedules.
    let r = service(&e, &a, &ac, "GetSchedulesView", &json!({"Header": hdr(), "Body": {"__type": "GetSchedulesViewRequest:#Exchange"}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let m = &r.json()["Body"];
    assert_eq!((m["ResponseCode"].clone(), m["Schedules"].clone()), (json!("NoError"), json!([])), "{}", r.body);
}

/// A device syncs once (FolderSync) so the partnership exists.
async fn device_syncs(e: &Env, user: &str, device: &str) {
    use ex_wbxml::{Element, encode, tags::folderhierarchy as fh};
    use base64::Engine;
    let body = encode(&Element::new(fh::FOLDER_SYNC).with(Element::text(fh::SYNC_KEY, "0")));
    let req = Request::builder()
        .method("POST")
        .uri(format!("/Microsoft-Server-ActiveSync?Cmd=FolderSync&User={user}&DeviceId={device}&DeviceType=iPhone"))
        .header("host", "mail.example.test")
        .header(header::AUTHORIZATION, format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{PW}"))))
        .header("MS-ASProtocolVersion", "14.1")
        .header(header::CONTENT_TYPE, "application/vnd.ms-sync.wbxml")
        .body(Body::from(body))
        .unwrap();
    let r = ex_eas::handle(e.state.clone(), req).await;
    assert_eq!(r.status(), StatusCode::OK);
}

#[tokio::test]
async fn mobile_devices_are_cleared_and_removed_like_the_cmdlets() {
    let e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    let alice = account(&e, "alice@example.test").await;
    let bob = account(&e, "bob@example.test").await;
    device_syncs(&e, "alice@example.test", "DEV1").await;
    device_syncs(&e, "bob@example.test", "DEV2").await;
    let devices = ex_eas::EasDevices::new(e.state.config.data_dir.clone());
    let mine = |d: Vec<(i64, ex_directory::shell::MobileDeviceInfo)>| d.into_iter().filter(|(id, _)| *id == alice.id).collect::<Vec<_>>();

    let remove = |ident: &str| json!({"__type": "RemoveMobileDeviceRequest:#Exchange", "Header": hdr(), "Identity": {"__type": "Identity:#Exchange", "DisplayName": ident, "RawIdentity": ident}});
    let clear = |ident: &str, cancel: bool, account_only: bool| {
        json!({"__type": "ClearMobileDeviceRequest:#Exchange", "Header": hdr(), "Options": {"__type": "ClearMobileDeviceOptions:#Exchange", "Identity": {"__type": "Identity:#Exchange", "RawIdentity": ident}, "Cancel": cancel, "AccountOnly": account_only}})
    };

    // A wipe is ordered; the requestor is the logged-on user (`ClearMobileDevice.wipeRequestorSMTP`).
    let v = service(&e, &a, &ac, "ClearMobileDevice", &clear("iPhone\u{a7}DEV1", false, false)).await.json();
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone(), v["ErrorMessage"].clone()), (json!(true), json!(0), Value::Null), "{v}");
    let d = mine(devices.list(None).await.unwrap());
    assert!(d[0].1.wipe_request.is_some() && d[0].1.wipe_requestor.as_deref() == Some("alice@example.test"), "{:?}", d[0].1);
    // The other kind of wipe conflicts; AccountOnly needs EAS 16.1.
    let v = service(&e, &a, &ac, "ClearMobileDevice", &clear("iPhone\u{a7}DEV1", false, true)).await.json();
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone(), v["IsUserError"].clone()), (json!(false), json!(2), json!(false)), "{v}");
    assert!(v["ErrorMessage"].as_str().unwrap().starts_with("EAS Version 16.1 or greator is required"), "{v}");
    // The wipe is canceled.
    let v = service(&e, &a, &ac, "ClearMobileDevice", &clear("iPhone\u{a7}DEV1", true, false)).await.json();
    assert_eq!(v["WasSuccessful"], true, "{v}");
    assert!(mine(devices.list(None).await.unwrap())[0].1.wipe_request.is_none());

    // A device of another mailbox is not found, by name, by canonical name or by GUID.
    let bobs = devices.list(Some(bob.id)).await.unwrap();
    for ident in ["iPhone\u{a7}DEV2".to_owned(), "bob@example.test\\ExchangeActiveSyncDevices\\iPhone\u{a7}DEV2".to_owned(), bobs[0].1.guid.clone()] {
        let v = service(&e, &a, &ac, "RemoveMobileDevice", &remove(&ident)).await.json();
        assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone()), (json!(false), json!(2)), "{ident}: {v}");
        assert!(v["ErrorMessage"].as_str().unwrap().contains("cannot be found"), "{v}");
    }
    assert_eq!(devices.list(Some(bob.id)).await.unwrap().len(), 1);

    // Removal.
    let v = service(&e, &a, &ac, "RemoveMobileDevice", &remove("iPhone\u{a7}DEV1")).await.json();
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone()), (json!(true), json!(0)), "{v}");
    assert!(mine(devices.list(None).await.unwrap()).is_empty());
    let v = service(&e, &a, &ac, "RemoveMobileDevice", &remove("iPhone\u{a7}DEV1")).await.json();
    assert_eq!(v["WasSuccessful"], false, "{v}");

    // `Identity` is required.
    let r = service(&e, &a, &ac, "RemoveMobileDevice", &json!({"Header": hdr()})).await;
    assert_eq!(r.status.as_u16(), 500, "{}", r.body);
    assert_eq!(r.json()["Body"]["ExceptionName"], "OwaSerializationException");
}

const USER_APP: &str = "cccccccc-0000-4000-8000-000000000003";
const DEFAULT_APP: &str = "bbbbbbbb-0000-4000-8000-000000000002";

fn manifest_1_0() -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<OfficeApp xmlns="http://schemas.microsoft.com/office/appforoffice/1.0" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:type="MailApp"><Id>{USER_APP}</Id><Version>1.0</Version><ProviderName>Test</ProviderName><DefaultLocale>en-US</DefaultLocale><DisplayName DefaultValue="User app"><Override Locale="de" Value="Benutzer-App" /></DisplayName><Description DefaultValue="d" /><IconUrl DefaultValue="https://apps.example.test/icon.png" /><SourceLocation DefaultValue="https://apps.example.test/page.html" /><AppDomains><AppDomain>https://other.example.test</AppDomain></AppDomains><DesktopSettings><SourceLocation DefaultValue="https://apps.example.test/page.html" /><RequestedHeight>250</RequestedHeight></DesktopSettings><Permissions>ReadItem</Permissions><Rule xsi:type="RuleCollection" Mode="And"><Rule xsi:type="ItemIs" ItemType="Message" FormType="Read" /><Rule xsi:type="ItemHasKnownEntity" EntityType="Url" /><Rule xsi:type="ItemHasRegularExpressionMatch" RegExName="r" RegExValue="x+" PropertyName="Subject" IgnoreCase="true" Highlight="all" /></Rule></OfficeApp>"#
    )
}

fn manifest_1_1() -> String {
    format!(
        r#"<OfficeApp xmlns="http://schemas.microsoft.com/office/appforoffice/1.1" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:type="MailApp"><Id>{DEFAULT_APP}</Id><Version>2.0</Version><ProviderName>Test</ProviderName><DefaultLocale>en-US</DefaultLocale><DisplayName DefaultValue="Eleven" /><Description DefaultValue="d" /><Hosts><Host Name="Mailbox" /></Hosts><Requirements><Sets DefaultMinVersion="1.1"><Set Name="Mailbox" /></Sets></Requirements><FormSettings><Form xsi:type="ItemRead"><DesktopSettings><SourceLocation DefaultValue="page.html" /><RequestedHeight>200</RequestedHeight></DesktopSettings></Form></FormSettings><Permissions>ReadItem</Permissions><Rule xsi:type="ItemIs" ItemType="Message" /></OfficeApp>"#
    )
}

#[tokio::test]
async fn extensibility_context_lists_the_installed_and_default_add_ins() {
    use base64::Engine;
    let dir = tempfile::tempdir().unwrap();
    let def = dir.path().join(format!("prem/{}/ext/def/{DEFAULT_APP}", "15.2.2562.57"));
    std::fs::create_dir_all(&def).unwrap();
    std::fs::write(def.join("manifest.xml"), manifest_1_1()).unwrap();
    let mut e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    // The client directory is set after the logon: the page templates are not needed here.
    e.state.config = Arc::new(Config::from_toml(&format!("hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n[owa]\nclient_dir = {:?}\n", e.dir.path(), dir.path())).unwrap());
    let ctx = |ff: i64, disabled: bool| {
        let (e, a, ac) = (&e, a.clone(), ac.clone());
        async move {
            service(e, &a, &ac, "GetExtensibilityContext", &json!({"request": {"__type": "GetExtensibilityContextParameters:#Exchange", "FormFactor": ff, "ClientLanguage": "en-US", "IncludeDisabledExtensions": disabled}})).await.json()
        }
    };
    // Nothing installed by the user: the default extension of the client folder (the manifest 1.1 `ItemRead` form).
    let v = ctx(3, false).await;
    let x = v["Extensions"].as_array().unwrap();
    assert_eq!(x.len(), 1, "{v}");
    assert_eq!((x[0]["Id"].clone(), x[0]["DisplayName"].clone(), x[0]["Version"].clone(), x[0]["Type"].clone(), x[0]["Origin"].clone(), x[0]["OriginString"].clone()), (json!(DEFAULT_APP), json!("Eleven"), json!("2.0"), json!(0), json!(3), json!("Default")));
    assert_eq!(x[0]["Enabled"], true);
    assert_eq!(x[0]["RequestedCapabilities"], 1);
    assert_eq!(x[0]["Rule"], json!({"__type": "ItemIsRule:#Exchange", "Type": "ItemIs", "ItemType": 1, "FormType": 2, "ItemClass": null}));
    let owa = format!("https://mail.example.test/owa/{}%40example.test/prem/15.2.2562.57/ext/def/{DEFAULT_APP}/page.html", ex_core::ids::mailbox_guid("alice@example.test"));
    assert_eq!(x[0]["FormSettingsList"], json!([{"SettingsType": 0, "SourceLocation": owa, "RequestedHeight": 200}]), "{v}");
    assert_eq!(x[0]["AppDomains"], json!(["https://mail.example.test"]));
    // The form factor with no settings in the manifest skips the extension.
    assert_eq!(ctx(1, false).await["Extensions"], json!([]));
    assert_eq!(ctx(0, false).await["Extensions"], json!([]));

    // The user installs a schema 1.0 add-in.
    let alice = account(&e, "alice@example.test").await;
    let xml = format!("<m:InstallApp xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\"><m:Manifest>{}</m:Manifest></m:InstallApp>", base64::engine::general_purpose::STANDARD.encode(manifest_1_0()));
    ex_ews::run_operation(e.state.clone(), alice.clone(), "V2016_07_13", xml.as_bytes()).await.unwrap();
    let v = ctx(3, false).await;
    let x = v["Extensions"].as_array().unwrap();
    assert_eq!(x.len(), 2, "{v}");
    // The user's extension comes first.
    assert_eq!((x[0]["Id"].clone(), x[0]["DisplayName"].clone(), x[0]["Type"].clone(), x[0]["TypeString"].clone(), x[0]["Origin"].clone()), (json!(USER_APP), json!("User app"), json!(1), json!("Private"), json!(1)), "{v}");
    assert_eq!(x[0]["FormSettingsList"], json!([{"SettingsType": 0, "SourceLocation": "https://apps.example.test/page.html", "RequestedHeight": 250}]));
    assert_eq!(x[0]["AppDomains"], json!(["https://other.example.test", "https://apps.example.test"]));
    assert_eq!(x[0]["AuthTokenId"], "https://apps.example.test/page.html");
    assert_eq!(x[0]["IconUrl"], "https://apps.example.test/icon.png");
    assert_eq!(x[0]["HighResolutionIconUrl"], "");
    assert_eq!(x[0]["Rule"]["Type"], "Collection");
    assert_eq!(x[0]["Rule"]["Mode"], "And");
    assert_eq!(x[0]["Rule"]["Rules"][1], json!({"__type": "ItemHasKnownEntityRule:#Exchange", "Type": "ItemHasKnownEntity", "EntityType": 4, "FilterName": null, "RegExFilter": null, "IgnoreCase": false, "Highlight": 3}));
    assert_eq!(x[0]["Rule"]["Rules"][2]["Highlight"], 0);
    assert_eq!(x[0]["Rule"]["Rules"][2]["PropertyName"], 1);
    // A disabled add-in is listed only when asked for.
    let xml = format!("<m:DisableApp xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\"><m:ID>{USER_APP}</m:ID><m:DisableReason>NoReason</m:DisableReason></m:DisableApp>");
    ex_ews::run_operation(e.state.clone(), alice, "V2016_07_13", xml.as_bytes()).await.unwrap();
    assert_eq!(ctx(3, false).await["Extensions"].as_array().unwrap().len(), 1);
    let v = ctx(3, true).await;
    assert_eq!(v["Extensions"].as_array().unwrap().len(), 2);
    assert_eq!(v["Extensions"][0]["Enabled"], false);
}

fn mime(from: &str, subject: &str) -> Vec<u8> {
    format!("From: {from}\r\nTo: alice@example.test\r\nSubject: {subject}\r\nMessage-ID: <{subject}.{from}@x>\r\nMIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\nbody\r\n").into_bytes()
}

#[tokio::test]
async fn inference_classification_is_rendered_when_asked_for_and_set() {
    use ex_store::{Flags, FolderRole};
    let e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    let acct = account(&e, "alice@example.test").await;
    let st = &e.state.store;
    let inbox = st.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap();
    let ids = ex_ews::EwsIds::new(&acct);
    let from_bob = st.append_message(acct.id, inbox.id, &mime("bob@example.test", "b1"), Flags::SEEN, &[], None).await.unwrap();
    let from_carol = st.append_message(acct.id, inbox.id, &mime("carol@example.test", "c1"), Flags::SEEN, &[], None).await.unwrap();
    let get = |item: i64, asked: bool| {
        let (e, a, ac, id) = (&e, a.clone(), ac.clone(), ids.item(item));
        async move {
            let extra = if asked { json!([{"__type": "PropertyUri:#Exchange", "FieldURI": "InferenceClassification"}]) } else { json!([]) };
            service(e, &a, &ac, "GetItem", &json!({"Header": hdr(), "Body": {"__type": "GetItemRequest:#Exchange", "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly", "AdditionalProperties": extra},
                "ItemIds": [{"__type": "ItemId:#Exchange", "Id": id}]}})).await.json()
        }
    };
    let item = |v: &Value| v["Body"]["ResponseMessages"]["Items"][0]["Items"][0].clone();
    // Not set: no member.
    let v = get(from_bob.id, true).await;
    assert!(item(&v).get("InferenceClassification").is_none(), "{v}");
    // The sender's mail goes to Other (`MoveAllItemsFromSenderToFocusedOther`).
    let src = json!({"__type": "FolderId:#Exchange", "Id": ids.folder(inbox.id)});
    let r = service(&e, &a, &ac, "ApplyBulkItemAction", &json!({"Header": hdr(), "Body": {"SourceFolderId": src, "EmailAddresses": [{"__type": "EmailAddress:#Exchange", "EmailAddress": "bob@example.test"}], "ActionType": 3,
        "ItemPropertyToUpdate": {"__type": "SetItemField:#Exchange", "Item": {"__type": "Message:#Exchange", "InferenceClassification": "Other"}}}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(item(&get(from_bob.id, true).await)["InferenceClassification"], "Other");
    // Only when the shape asks for it, and only for the sender's mail.
    assert!(item(&get(from_bob.id, false).await).get("InferenceClassification").is_none());
    assert!(item(&get(from_carol.id, true).await).get("InferenceClassification").is_none());
}

/// `GetMobileDeviceStatistics` lists the caller's own devices; the `Identity` of an entry is the one `ClearMobileDevice` takes back.
#[tokio::test]
async fn mobile_device_statistics_lists_own_devices_and_pairs_with_clear() {
    let e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    let stats = || {
        let (e, a, ac) = (&e, a.clone(), ac.clone());
        async move {
            service(e, &a, &ac, "GetMobileDeviceStatistics", &json!({"__type": "GetMobileDeviceStatisticsRequest:#Exchange", "Header": hdr(), "Options": {"__type": "MobileDeviceStatisticsOptions:#Exchange", "ActiveSync": true}})).await.json()
        }
    };
    let v = stats().await;
    assert_eq!(v["MobileDeviceStatisticsCollection"]["MobileDevices"], json!([]), "{v}");
    device_syncs(&e, "alice@example.test", "DEV1").await;
    device_syncs(&e, "bob@example.test", "DEV2").await;
    let v = stats().await;
    assert_eq!(v["WasSuccessful"], true, "{v}");
    let list = v["MobileDeviceStatisticsCollection"]["MobileDevices"].as_array().unwrap();
    assert_eq!(list.len(), 1, "{v}");
    let d = &list[0];
    assert_eq!((d["DeviceId"].clone(), d["DeviceType"].clone(), d["ClientType"].clone(), d["Status"].clone()), (json!("DEV1"), json!("iPhone"), json!("EAS"), json!("DeviceOk")), "{d}");
    assert!(d["FirstSyncTime"].as_str().is_some_and(|t| t.ends_with('Z')), "{d}");
    assert!(d.get("DeviceWipeRequestTime").is_none(), "{d}");
    let ident = d["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    assert!(ident.ends_with("/ExchangeActiveSyncDevices/iPhone\u{a7}DEV1"), "{ident}");
    // The identity of the entry orders a wipe, which then shows in the statistics.
    let clear = json!({"__type": "ClearMobileDeviceRequest:#Exchange", "Header": hdr(), "Options": {"__type": "ClearMobileDeviceOptions:#Exchange", "Identity": {"__type": "Identity:#Exchange", "RawIdentity": ident}}});
    assert_eq!(service(&e, &a, &ac, "ClearMobileDevice", &clear).await.json()["WasSuccessful"], true);
    let v = stats().await;
    let d = &v["MobileDeviceStatisticsCollection"]["MobileDevices"][0];
    assert_eq!(d["Status"], "DeviceWipePending", "{d}");
    assert!(d["DeviceWipeRequestTime"].is_string(), "{d}");
    // ActiveSync switched off: no device.
    let off = json!({"__type": "GetMobileDeviceStatisticsRequest:#Exchange", "Header": hdr(), "Options": {"ActiveSync": false, "OWAforDevices": true}});
    let v = service(&e, &a, &ac, "GetMobileDeviceStatistics", &off).await.json();
    assert_eq!(v["MobileDeviceStatisticsCollection"]["MobileDevices"], json!([]), "{v}");
    // Removal by the same identity empties the list.
    let rm = json!({"__type": "RemoveMobileDeviceRequest:#Exchange", "Header": hdr(), "Identity": {"__type": "Identity:#Exchange", "RawIdentity": ident}});
    assert_eq!(service(&e, &a, &ac, "RemoveMobileDevice", &rm).await.json()["WasSuccessful"], true);
    assert_eq!(stats().await["MobileDeviceStatisticsCollection"]["MobileDevices"], json!([]));
}

/// "Assign policy" as the client sends it: the message (`UpdateItem`), the folder (`UpdateFolder`) and the conversation
/// (`ApplyConversationAction`).
#[tokio::test]
async fn assign_policy_reaches_the_item_the_folder_and_the_conversation() {
    let e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    let store = &e.state.store;
    let alice = store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let pols = ex_directory::retention::load_policies(store).await.unwrap();
    let policy = pols.iter().find(|p| p.name == "Default MRM Policy").unwrap();
    store.set_attr(alice, ex_directory::retention::POLICY_ATTR, &policy.guid, ex_store::Source::Local).await.unwrap();
    ex_directory::mrm::run_mailbox(store, alice, chrono::Utc::now()).await.unwrap();
    let week = "2d26745c-8566-4dc3-85b7-a88f56443b7b";
    let inbox = store.folder_by_role(alice, ex_store::FolderRole::Inbox).await.unwrap().id;
    let item = store.append_message(alice, inbox, b"Subject: tag me\r\n\r\nx\r\n", ex_store::Flags::default(), &[], None).await.unwrap().id;
    let r = service(&e, &a, &ac, "FindItem", &json!({"Header": hdr(), "Body": {"ItemShape": {"BaseShape": "AllProperties"}, "Traversal": "Shallow",
        "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}]}})).await.json();
    let found = r["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]["Items"][0].clone();
    let tag = json!({"__type": "RetentionTagType:#Exchange", "IsExplicit": true, "Value": week});
    let ok = |r: Resp| {
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    };

    ok(service(&e, &a, &ac, "UpdateItem", &json!({"Header": hdr(), "Body": {"ConflictResolution": "AlwaysOverwrite", "MessageDisposition": "SaveOnly",
        "ItemChanges": [{"__type": "ItemChange:#Exchange", "ItemId": found["ItemId"], "Updates": [{"__type": "SetItemField:#Exchange",
            "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "PolicyTag"}, "Item": {"__type": "Message:#Exchange", "PolicyTag": tag}}]}]}})).await);
    assert_eq!(store.item_retention(alice, item).await.unwrap().policy_tag.map(|g| g.to_string()).as_deref(), Some(week));

    let folder = service(&e, &a, &ac, "GetFolder", &json!({"Header": hdr(), "Body": {"FolderShape": {"BaseShape": "IdOnly"},
        "FolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "drafts"}]}})).await.json()["Body"]["ResponseMessages"]["Items"][0]["Folders"][0]["FolderId"].clone();
    let r = service(&e, &a, &ac, "UpdateFolder", &json!({"Header": hdr(), "Body": {"FolderChanges": [{"__type": "FolderChange:#Exchange",
        "FolderId": folder, "Updates": [{"__type": "SetFolderField:#Exchange",
            "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "FolderPolicyTag"}, "Folder": {"__type": "Folder:#Exchange", "PolicyTag": tag}}]}]}})).await;
    ok(r);
    let drafts = store.folder_by_role(alice, ex_store::FolderRole::Drafts).await.unwrap().id;
    assert_eq!(store.folder_retention(alice, drafts).await.unwrap().policy_tag.map(|g| g.to_string()).as_deref(), Some(week));

    let other = store.append_message(alice, inbox, b"Subject: a talk\r\n\r\nx\r\n", ex_store::Flags::default(), &[], None).await.unwrap().id;
    let conv = service(&e, &a, &ac, "FindConversation", &json!({"Header": hdr(), "Body": {"ConversationShape": {"BaseShape": "Default"},
        "ParentFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}}}})).await.json();
    let conv = conv["Body"]["Conversations"].as_array().unwrap().iter().find(|c| c["ConversationTopic"] == "a talk").cloned().unwrap();
    let r = service(&e, &a, &ac, "ApplyConversationAction", &json!({"__type": "ApplyConversationActionJsonRequest:#Exchange", "Header": hdr(),
        "Body": {"__type": "ApplyConversationActionRequest:#Exchange", "ConversationActions": [{"__type": "ConversationAction:#Exchange", "Action": "SetRetentionPolicy",
            "ConversationId": conv["ConversationId"], "RetentionPolicyType": "Delete", "RetentionPolicyTagId": week}]}})).await;
    ok(r);
    assert_eq!(store.item_retention(alice, other).await.unwrap().policy_tag.map(|g| g.to_string()).as_deref(), Some(week));
}
