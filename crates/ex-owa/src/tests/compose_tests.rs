//! Signature, S/MIME, attachment preview and calendar sharing actions (`signature.rs`, `smime.rs`, `attachpreview.rs`,
//! `calsharing.rs`) through real `service.svc` requests.

use super::*;
use base64::Engine;

const HDR: &str = r#"{"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013"}"#;

fn hdr() -> Value {
    serde_json::from_str(HDR).unwrap()
}

/// `SetOwaUserEmailSignature` writes the mobile members; the three readers (`GetOwaUserEmailSignature`,
/// `GetMailboxMessageConfiguration`, `GetOwaUserConfiguration`) and `GetOptionSummary` show them.
#[tokio::test]
async fn email_signature_round_trips_through_every_reader() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    // The defaults (`DefaultAutoAddSignatureOnMobile`, `DefaultUseDesktopSignature`: true).
    let r = service(&e, &cookies, &canary, "GetOwaUserEmailSignature", &json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!((r.json()["AutoAddSignature"].clone(), r.json()["UseDesktopSignature"].clone()), (json!(true), json!(true)), "{}", r.body);
    let long = "x".repeat(600);
    let r = service(&e, &cookies, &canary, "SetOwaUserEmailSignature", &json!({"userEmailSignature": {"AutoAddSignature": false, "SignatureText": long, "UseDesktopSignature": false, "DesktopSignatureText": "ignored"}})).await;
    assert_eq!((r.status, r.json()), (StatusCode::OK, json!(true)), "{}", r.body);
    let sig = service(&e, &cookies, &canary, "GetOwaUserEmailSignature", &json!({})).await.json();
    assert_eq!((sig["AutoAddSignature"].clone(), sig["UseDesktopSignature"].clone()), (json!(false), json!(false)), "{sig}");
    // Cut to 512 characters; the desktop text is not what the request said.
    assert_eq!(sig["SignatureText"].as_str().map(str::len), Some(512), "{sig}");
    assert!(sig["DesktopSignatureText"].as_str() != Some("ignored"), "{sig}");
    let cfg = service(&e, &cookies, &canary, "GetMailboxMessageConfiguration", &json!({})).await.json();
    assert_eq!((cfg["Options"]["AutoAddSignatureOnMobile"].clone(), cfg["Options"]["UseDefaultSignatureOnMobile"].clone()), (json!(false), json!(false)), "{cfg}");
    let user = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json();
    let opts = &user["UserOptions"];
    assert_eq!((opts["AutoAddSignatureOnMobile"].clone(), opts["UseDesktopSignature"].clone()), (json!(false), json!(false)), "{opts}");
    assert_eq!(opts["SignatureTextOnMobile"].as_str().map(str::len), Some(512));
    let summary = service(&e, &cookies, &canary, "GetOptionSummary", &json!({})).await.json();
    assert_eq!(summary["Signature"]["AutoAddSignature"], false, "{summary}");
    assert_eq!(summary["Signature"]["SignatureText"].as_str().map(str::len), Some(512), "{summary}");
    // No request object: a serialization fault.
    let r = service(&e, &cookies, &canary, "SetOwaUserEmailSignature", &json!({})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
}

/// `GetEncryptionCerts` / `GetCerts`: nobody has a certificate here; a directory user is named from the directory, an
/// outside address as the request has it. No recipients: `ErrorStatus` -1, and `GetCerts` then faults.
#[tokio::test]
async fn certs_of_recipients_are_not_found() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let rcpt = |name: &str, mail: &str| json!({"__type": "EmailAddressWrapper:#Exchange", "Name": name, "EmailAddress": mail, "RoutingType": "SMTP", "MailboxType": "Mailbox"});
    let req = json!({"request": {"Recipients": [rcpt("bobby", "Bob@example.test"), rcpt("Out", "out@other.test")]}});
    let v = service(&e, &cookies, &canary, "GetEncryptionCerts", &req).await.json();
    assert_eq!(v["ErrorStatus"], 0, "{v}");
    assert_eq!(v["InvalidRecipients"][0][0]["Name"], "Bob", "{v}");
    assert_eq!(v["InvalidRecipients"][0][0]["EmailAddress"], "bob@example.test", "{v}");
    assert_eq!(v["InvalidRecipients"][1][0]["EmailAddress"], "out@other.test", "{v}");
    assert_eq!(v["ValidRecipients"], json!([null, null]), "{v}");
    let v = service(&e, &cookies, &canary, "GetCerts", &req).await.json();
    assert_eq!((v["CertsRawData"].clone(), v["ValidRecipients"].clone()), (json!([]), Value::Null), "{v}");
    let empty = json!({"request": {"Recipients": []}});
    let v = service(&e, &cookies, &canary, "GetEncryptionCerts", &empty).await.json();
    assert_eq!((v["ErrorStatus"].clone(), v["ErrorDetails"].clone()), (json!(-1), Value::Null), "{v}");
    let r = service(&e, &cookies, &canary, "GetCerts", &empty).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
}

async fn attachment_ids(e: &Env, cookies: &str, canary: &str, files: &[(&str, &str, &[u8])]) -> Vec<String> {
    let b64 = |d: &[u8]| base64::engine::general_purpose::STANDARD.encode(d);
    let atts: Vec<Value> = files.iter().map(|(n, c, d)| json!({"__type": "FileAttachment:#Exchange", "Name": n, "ContentType": c, "Content": b64(d)})).collect();
    let r = service(e, cookies, canary, "CreateItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "MessageDisposition": "SaveOnly",
        "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "drafts"}},
        "Items": [{"__type": "Message:#Exchange", "Subject": "files", "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": "x"}, "Attachments": atts}]}})).await;
    let item = r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["ItemId"].clone();
    let r = service(e, cookies, canary, "GetItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "ItemShape": {"BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "Attachments"}]},
        "ItemIds": [{"__type": "ItemId:#Exchange", "Id": item["Id"]}]}})).await;
    let listed = r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["Attachments"].clone();
    listed.as_array().unwrap().iter().map(|a| a["AttachmentId"]["Id"].as_str().unwrap().to_owned()).collect()
}

/// `GetAttachmentTextPreview`: the text, the cut of a long file, and the statuses for an unknown or malformed id.
#[tokio::test]
async fn attachment_text_preview_reads_text() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let big = "a".repeat(1_048_576 + 10);
    let ids = attachment_ids(&e, &cookies, &canary, &[("note.txt", "text/plain", "h\u{e9}llo".as_bytes()), ("big.txt", "text/plain", big.as_bytes()), ("tool.exe", "application/octet-stream", b"MZ")]).await;
    let preview = |id: &str, full: bool| {
        let (e, cookies, canary) = (&e, cookies.clone(), canary.clone());
        let body = json!({"textPreviewRequest": {"AttachmentId": id, "ShowFullFile": full}});
        async move { service(e, &cookies, &canary, "GetAttachmentTextPreview", &body).await }
    };
    let v = preview(&ids[0], false).await.json();
    assert_eq!((v["Content"].clone(), v["Truncated"].clone(), v["Status"].clone()), (json!("h\u{e9}llo"), json!(false), json!(0)), "{v}");
    let v = preview(&ids[1], false).await.json();
    assert_eq!((v["Content"].as_str().map(str::len), v["Truncated"].clone()), (Some(1_048_576), json!(true)));
    let v = preview(&ids[1], true).await.json();
    assert_eq!((v["Content"].as_str().map(str::len), v["Truncated"].clone()), (Some(1_048_586), json!(false)));
    // Blocked by the attachment policy: no stream, the command does not handle it.
    let r = preview(&ids[2], false).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
    let v = preview("AAAA", false).await.json();
    assert_eq!(v["Status"], 3, "{v}");
    let r = service(&e, &cookies, &canary, "GetAttachmentTextPreview", &json!({"textPreviewRequest": {}})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
}

/// `GetAttachmentPreviews`: conversations without file items have no previews; the ranges are checked.
#[tokio::test]
async fn attachment_previews_have_no_files() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let id = base64::engine::general_purpose::STANDARD.encode([7u8; 24]);
    let v = service(&e, &cookies, &canary, "GetAttachmentPreviews", &json!({"request": {"ConversationIds": [{"Id": id}], "FullPreviewsPerConversation": 5, "PreviewsPerConversation": 10}})).await.json();
    assert_eq!(v["Conversations"][0]["HasAttachmentPreviews"], false, "{v}");
    assert_eq!(v["Conversations"][0]["ConversationId"]["Id"], id.as_str(), "{v}");
    let bad = |extra: Value| {
        let mut q = json!({"ConversationIds": [{"Id": id}]});
        for (k, x) in extra.as_object().unwrap() {
            q[k] = x.clone();
        }
        json!({"request": q})
    };
    for extra in [json!({"FullPreviewsPerConversation": 0}), json!({"PreviewsPerConversation": 101}), json!({"MinimumAttachmentSize": -1}), json!({"FullPreviewsPerConversation": 20, "PreviewsPerConversation": 10})] {
        let r = service(&e, &cookies, &canary, "GetAttachmentPreviews", &bad(extra.clone())).await;
        assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{extra}: {}", r.body);
    }
    let r = service(&e, &cookies, &canary, "GetAttachmentPreviews", &json!({"request": {"ConversationIds": []}})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
    let v = service(&e, &cookies, &canary, "GetAttachmentPreviews", &json!({"request": {"ConversationIds": [{"Id": "!!"}]}})).await.json();
    assert!(v["ErrorResults"].as_str().is_some_and(|s| s.contains("InvalidIdMalformed")), "{v}");
}

/// `GetCalendarSharingPermissions` lists the internal users of the folder's permission table with their detail level.
#[tokio::test]
async fn calendar_sharing_permissions_read_the_permission_table() {
    use ex_store::{FolderRole, Trustee, folder_rights as fr};
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let cal = e.state.store.folder_by_role(alice.id, FolderRole::Calendar).await.unwrap();
    let id = ex_ews::EwsIds::new(&alice).folder(cal.id);
    let list = || {
        let (e, cookies, canary, id) = (&e, cookies.clone(), canary.clone(), id.clone());
        async move { service(e, &cookies, &canary, "GetCalendarSharingPermissions", &json!({"request": {"CalendarId": {"__type": "ItemId:#Exchange", "Id": id}}})).await }
    };
    let v = list().await.json();
    assert_eq!(v["Recipients"], json!([]), "{v}");
    e.state.store.set_folder_ace(cal.id, Trustee::Account(bob.id), fr::ROLE_AVAILABILITY_ONLY).await.unwrap();
    e.state.store.set_folder_ace(cal.id, Trustee::Default, fr::ROLE_REVIEWER).await.unwrap();
    let v = list().await.json();
    let r = &v["Recipients"];
    assert_eq!(r.as_array().map(Vec::len), Some(1), "{v}");
    assert_eq!(r[0]["CurrentDetailLevel"], "AvailabilityOnly", "{v}");
    assert_eq!(r[0]["EmailAddress"]["EmailAddress"], "bob@example.test", "{v}");
    assert_eq!(r[0]["ID"], ex_core::ids::legacy_dn("bob@example.test").as_str(), "{v}");
    assert_eq!(r[0]["AllowedDetailLevels"], json!(["AvailabilityOnly", "LimitedDetails", "FullDetails", "Editor", "Delegate"]), "{v}");
    assert_eq!((r[0]["FromPermissionsTable"].clone(), r[0]["HandlerType"].clone(), r[0]["IsInsideOrganization"].clone()), (json!(true), json!("Internal"), json!(true)));
    e.state.store.set_folder_ace(cal.id, Trustee::Account(bob.id), fr::ROLE_EDITOR).await.unwrap();
    assert_eq!(list().await.json()["Recipients"][0]["CurrentDetailLevel"], "Editor");
    e.state.store.set_folder_ace(cal.id, Trustee::Account(bob.id), fr::ROLE_REVIEWER).await.unwrap();
    assert_eq!(list().await.json()["Recipients"][0]["CurrentDetailLevel"], "FullDetails");
    // A folder that is not a calendar, and no id.
    let inbox = e.state.store.folder_by_role(alice.id, FolderRole::Inbox).await.unwrap();
    let r = service(&e, &cookies, &canary, "GetCalendarSharingPermissions", &json!({"request": {"CalendarId": {"Id": ex_ews::EwsIds::new(&alice).folder(inbox.id)}}})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
    let _ = hdr();
}
