//! Sliced attachment uploads, the masked recipient list, `ConvertIcsToCalendarItem`, `ApplyMessageAction` and
//! `GetAvailableCultures` (`mailactions.rs`, `icsmsg.rs`, `options_regional.rs`).

use super::mailactions_tests::{account, attachments_of, deliver, draft, fault_pair, hdr, urlencode};
use super::*;
use ex_store::FolderRole;

#[allow(clippy::too_many_arguments)]
async fn upload_slice(e: &Env, cookies: &str, canary: &str, draft_id: &str, cancellation: &str, number: i64, total: i64, token: Option<&str>, file: &str) -> Resp {
    let mut att = json!({"__type": "FileAttachment:#Exchange", "Name": "big.bin", "ContentType": "application/octet-stream", "IsInline": false});
    if let Some(t) = token {
        att["AttachmentId"] = json!({"__type": "AttachmentIdType:#Exchange", "Id": t});
    }
    let body = json!({"__type": "CreateAttachmentRequest:#Exchange", "ParentItemId": {"__type": "ItemId:#Exchange", "Id": draft_id}, "Attachments": [att],
        "CancellationId": cancellation, "SliceNumber": number, "TotalSlices": total});
    let post = json!({"__type": "CreateAttachmentJsonRequest:#Exchange", "Header": hdr(), "Body": body}).to_string();
    send(
        e,
        "POST",
        "/owa/service.svc?action=CreateAttachmentFromLocalFile&EP=1",
        &[("cookie", cookies), ("x-owa-canary", canary), ("action", "CreateAttachmentFromLocalFile"), ("x-owa-urlpostdata", &urlencode(&post)), ("content-type", "application/octet-stream")],
        file,
    )
    .await
}

fn slice_token(r: &Resp) -> String {
    r.json()["Body"]["ResponseMessages"]["Items"][0]["Attachments"][0]["AttachmentId"]["Id"].as_str().expect("slice id").to_owned()
}

/// A file sent in slices becomes one attachment when the last slice arrives (`CreateAttachmentFromLocalFileBySlice`).
#[tokio::test]
async fn sliced_upload_is_assembled_into_one_attachment() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let id = draft(&e, &alice, &canary).await;
    let r = upload_slice(&e, &alice, &canary, &id, "s-1", 0, 3, None, "aaa").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let token = slice_token(&r);
    assert!(attachments_of(&e, &alice, &canary, &id).await.is_empty());
    // A slice out of order ends the upload.
    let r = upload_slice(&e, &alice, &canary, &id, "s-1", 2, 3, Some(&token), "ccc").await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
    let r = upload_slice(&e, &alice, &canary, &id, "s-2", 0, 3, None, "aaa").await;
    let token = slice_token(&r);
    let r = upload_slice(&e, &alice, &canary, &id, "s-2", 1, 3, Some(&token), "bbb").await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    assert!(attachments_of(&e, &alice, &canary, &id).await.is_empty());
    let r = upload_slice(&e, &alice, &canary, &id, "s-2", 2, 3, Some(&token), "ccc").await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    let list = attachments_of(&e, &alice, &canary, &id).await;
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0]["Size"], 9, "{list:?}");
    // The slices are gone: the same token no longer continues anything.
    let r = upload_slice(&e, &alice, &canary, &id, "s-2", 1, 3, Some(&token), "bbb").await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
}

/// `PerformUnmaskingInFai`: the masked address is kept (once, whatever its case) in the mailbox's `Inference.MaskedPeopleModel`.
#[tokio::test]
async fn masked_recipients_are_kept_without_duplicates() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let acct = account(&e, "alice@example.test").await;
    for a in ["Dave@Example.test", "dave@example.test", "erin@example.test"] {
        let r = service(&e, &alice, &canary, "MaskAutoCompleteRecipient", &json!({"EmailAddress": a})).await;
        assert_eq!(r.json(), json!({"WasSuccessful": true}), "{}", r.body);
    }
    let kept = e.state.store.get_config(acct.id, "Inference.MaskedPeopleModel").await.unwrap().unwrap();
    assert_eq!(kept, json!(["dave@example.test", "erin@example.test"]));
}

fn ics_message(ics: &str) -> String {
    use base64::Engine as _;
    let enc = base64::engine::general_purpose::STANDARD.encode(ics);
    format!(
        "From: bob@example.test\r\nTo: alice@example.test\r\nSubject: invite\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"bb\"\r\n\r\n--bb\r\nContent-Type: text/plain\r\n\r\nsee file\r\n--bb\r\nContent-Type: application/ics; name=\"i.ics\"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"i.ics\"\r\n\r\n{enc}\r\n--bb--\r\n"
    )
}

#[tokio::test]
async fn convert_ics_to_calendar_item_previews_the_events_of_an_attachment() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//\r\nMETHOD:PUBLISH\r\nBEGIN:VEVENT\r\nUID:u1@t\r\nDTSTAMP:20261201T000000Z\r\nDTSTART:20270105T090000Z\r\nDTEND:20270105T100000Z\r\nSUMMARY:Planning\r\nLOCATION:Room 7\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let (_, id) = deliver(&e, "alice@example.test", ics_message(ics).as_bytes()).await;
    let list = attachments_of(&e, &alice, &canary, &id).await;
    let att = list.iter().find(|a| a["Name"] == "i.ics").unwrap_or_else(|| panic!("the ics attachment: {list:?}"));
    let att_id = att["AttachmentId"]["Id"].as_str().unwrap().to_owned();
    let r = service(&e, &alice, &canary, "ConvertIcsToCalendarItem", &json!({"Header": hdr(), "Body": {"__type": "ConvertIcsToCalendarItemRequest:#Exchange", "AttachmentId": att_id}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let m = &r.json()["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!(m["ResponseCode"], "NoError", "{}", r.body);
    assert_eq!(m["Items"][0]["Subject"], "Planning", "{}", r.body);
    assert_eq!(m["Items"][0]["Location"], "Room 7", "{}", r.body);
    assert_eq!(m["Items"][0]["EnhancedLocation"]["DisplayName"], "Room 7", "{}", r.body);
    // Nothing was saved to the calendar.
    let acct = account(&e, "alice@example.test").await;
    let cal = e.state.store.folder_by_role(acct.id, FolderRole::Calendar).await.unwrap();
    assert!(e.state.store.items(acct.id, cal.id).await.unwrap().is_empty());
    // No attachment id is `ErrorInvalidRequest`.
    let r = service(&e, &alice, &canary, "ConvertIcsToCalendarItem", &json!({"Header": hdr(), "Body": {"AttachmentId": ""}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "ErrorInvalidRequest", "{}", r.body);
}

#[tokio::test]
async fn apply_message_action_schedules_unschedules_and_restores() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let acct = account(&e, "alice@example.test").await;
    let (item, id) = deliver(&e, "alice@example.test", b"From: bob@example.test\r\nTo: alice@example.test\r\nSubject: later\r\n\r\nhi\r\n").await;
    let act = |action: Value| json!({"Header": hdr(), "Body": {"__type": "ApplyMessageActionRequest:#Exchange", "Ids": [{"__type": "ItemId:#Exchange", "Id": id}], "MessageAction": action}});
    // A return time in the past is refused.
    let r = service(&e, &alice, &canary, "ApplyMessageAction", &act(json!({"Action": "Schedule", "ScheduleReturnTime": "2001-01-01T00:00:00Z"}))).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseClass"], "Error", "{}", r.body);
    let when = (chrono::Utc::now() + chrono::Duration::hours(2)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let r = service(&e, &alice, &canary, "ApplyMessageAction", &act(json!({"Action": "Schedule", "ScheduleReturnTime": when}))).await;
    let m = &r.json()["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!(m["ResponseCode"], "NoError", "{}", r.body);
    assert_eq!(m["Item"]["ItemId"]["Id"], json!(id), "{}", r.body);
    let scheduled = e.state.store.default_folder_on_demand(acct.id, "scheduled").await.unwrap().unwrap();
    let now = e.state.store.item(acct.id, item.id).await.unwrap();
    assert_eq!(now.folder_id, scheduled.id);
    assert!(now.props.get("ReturnTime").is_some(), "{}", now.props);
    let r = service(&e, &alice, &canary, "ApplyMessageAction", &act(json!({"Action": "Unschedule"}))).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    let inbox = e.state.store.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap();
    let now = e.state.store.item(acct.id, item.id).await.unwrap();
    assert_eq!(now.folder_id, inbox.id);
    assert!(now.props.get("ReturnTime").is_none());
    // Only a message in Deleted Items can be restored.
    let r = service(&e, &alice, &canary, "ApplyMessageAction", &act(json!({"Action": "Restore"}))).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseClass"], "Error", "{}", r.body);
    let deleted = e.state.store.folder_by_role(acct.id, FolderRole::DeletedItems).await.unwrap();
    e.state.store.move_item(acct.id, item.id, deleted.id).await.unwrap();
    let r = service(&e, &alice, &canary, "ApplyMessageAction", &act(json!({"Action": "Restore"}))).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    assert_eq!(e.state.store.item(acct.id, item.id).await.unwrap().folder_id, inbox.id);
    // No ids is the argument fault.
    let r = service(&e, &alice, &canary, "ApplyMessageAction", &json!({"Header": hdr(), "Body": {"Ids": [], "MessageAction": {"Action": "Restore"}}})).await;
    assert_eq!(fault_pair(&r).0, "ArgumentException");
}

#[tokio::test]
async fn get_available_cultures_needs_the_language_packs_of_the_client() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let r = service(&e, &alice, &canary, "GetAvailableCultures", &json!({"Header": hdr(), "Body": {"__type": "GetAvailableCulturesRequest:#Exchange"}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // The test environment has no client directory: `ErrorCouldNotRetrieveCultureInfo`.
    assert_eq!(r.json()["Body"]["ResponseClass"], "Error", "{}", r.body);
}

#[tokio::test]
async fn restore_returns_to_the_last_active_folder_and_scheduled_messages_return_at_their_time() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let acct = account(&e, "alice@example.test").await;
    let st = &e.state.store;
    let (item, id) = deliver(&e, "alice@example.test", b"From: bob@example.test\r\nTo: alice@example.test\r\nSubject: kept\r\n\r\nhi\r\n").await;
    let act = |action: Value| json!({"Header": hdr(), "Body": {"__type": "ApplyMessageActionRequest:#Exchange", "Ids": [{"__type": "ItemId:#Exchange", "Id": id}], "MessageAction": action}});
    // The message was in a folder of its own before it went to Deleted Items (`PidTagLastActiveParentEntryId`).
    let inbox = st.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap();
    let mine = st.create_folder(acct.id, inbox.id, "Projects", "IPF.Note").await.unwrap();
    let deleted = st.folder_by_role(acct.id, FolderRole::DeletedItems).await.unwrap();
    // The store's move sets `PidTagLastActiveParentEntryId` (`TopMessage.Move`): a real move, no hand-written property.
    st.move_item(acct.id, item.id, mine.id).await.unwrap();
    st.move_item(acct.id, item.id, deleted.id).await.unwrap();
    let r = service(&e, &alice, &canary, "ApplyMessageAction", &act(json!({"Action": "Restore"}))).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    assert_eq!(st.item(acct.id, item.id).await.unwrap().folder_id, mine.id);

    // Scheduled: the message stays in the Scheduled folder until its time, then returns unread with `RenewTime`.
    st.move_item(acct.id, item.id, inbox.id).await.unwrap();
    let mut seen = st.item(acct.id, item.id).await.unwrap().flags;
    seen.0 |= ex_store::Flags::SEEN.0;
    st.set_flags(acct.id, item.id, seen, None).await.unwrap();
    let when = chrono::Utc::now() + chrono::Duration::hours(2);
    let r = service(&e, &alice, &canary, "ApplyMessageAction", &act(json!({"Action": "Schedule", "ScheduleReturnTime": when.format("%Y-%m-%dT%H:%M:%SZ").to_string()}))).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    let scheduled = st.default_folder_on_demand(acct.id, "scheduled").await.unwrap().unwrap();
    assert_eq!(crate::return_due_scheduled_messages(st, chrono::Utc::now()).await, 0);
    assert_eq!(st.item(acct.id, item.id).await.unwrap().folder_id, scheduled.id);
    assert_eq!(crate::return_due_scheduled_messages(st, when + chrono::Duration::seconds(5)).await, 1);
    let back = st.item(acct.id, item.id).await.unwrap();
    assert_eq!(back.folder_id, inbox.id);
    assert!(back.props.get("ReturnTime").is_none() && back.props.get("RenewTime").is_some(), "{}", back.props);
    assert_eq!(back.flags.0 & ex_store::Flags::SEEN.0, 0);
}

#[tokio::test]
async fn shared_folders_are_added_listed_and_removed() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let call = |action: &'static str, body: Value| {
        let (e, alice, canary) = (&e, alice.clone(), canary.clone());
        async move { service(e, &alice, &canary, action, &body).await }
    };
    let r = call("GetOtherMailboxConfiguration", json!({})).await;
    assert_eq!(r.json()["OtherMailboxEntries"], json!([]), "{}", r.body);
    // A blank address is false; an own address, a malformed one and an unknown recipient are exceptions.
    assert_eq!(call("AddSharedFolders", json!({"displayName": "x", "primarySMTPAddress": " "})).await.json(), json!(false));
    assert_eq!(fault_pair(&call("AddSharedFolders", json!({"displayName": "me", "primarySMTPAddress": "alice@example.test"})).await).0, "OwaInvalidOperationException");
    assert_eq!(fault_pair(&call("AddSharedFolders", json!({"displayName": "x", "primarySMTPAddress": "nobody"})).await).0, "FormatException");
    assert_eq!(fault_pair(&call("AddSharedFolders", json!({"displayName": "x", "primarySMTPAddress": "ghost@example.test"})).await).0, "NullReferenceException");
    // A known mailbox is added once.
    for _ in 0..2 {
        assert_eq!(call("AddSharedFolders", json!({"displayName": "Bob", "primarySMTPAddress": "bob@example.test"})).await.json(), json!(true));
    }
    let r = call("GetOtherMailboxConfiguration", json!({})).await;
    assert_eq!(r.json()["OtherMailboxEntries"], json!([{"DisplayName": "Bob", "PrincipalSMTPAddress": "bob@example.test"}]), "{}", r.body);
    assert_eq!(call("RemoveSharedFolders", json!({"primarySMTPAddress": "BOB@example.test"})).await.json(), json!(true));
    let r = call("GetOtherMailboxConfiguration", json!({})).await;
    assert_eq!(r.json()["OtherMailboxEntries"], json!([]), "{}", r.body);
    // Not a BPOS user: null.
    assert_eq!(call("GetBposShellInfoNavBarData", json!({})).await.json(), Value::Null);
}

#[tokio::test]
async fn regional_configuration_lists_the_cultures_with_shared_format_lists() {
    let client = tempfile::tempdir().unwrap();
    let g = client.path().join("prem/15.2.2562.57/scripts/globalize");
    std::fs::create_dir_all(&g).unwrap();
    std::fs::write(g.join("globalize.culture.en-us.js"), "x{englishName:\"English (United States)\",nativeName:\"English (United States)\",isRTL:!1}").unwrap();
    std::fs::write(g.join("globalize.culture.de-de.js"), "x{englishName:\"German (Germany)\",nativeName:\"Deutsch (Deutschland)\",isRTL:!1}").unwrap();
    let e = env_with(&format!("[owa]\nclient_dir = {:?}\n", client.path())).await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    // The page itself needs the client files; the language page sets the canary too.
    let r = send(&e, "GET", "/owa/languageselection.aspx", &[("cookie", &alice)], "").await;
    let canary = r.cookies().into_iter().find(|(k, _)| k == "X-OWA-CANARY").expect("canary cookie").1;
    let alice = format!("{alice}; X-OWA-CANARY={canary}");
    let r = service(&e, &alice, &canary, "GetRegionalConfiguration", &json!({"request": {}})).await;
    let v = r.json();
    // Ordered by native name: Deutsch before English; the lab's patterns of the two cultures.
    let names: Vec<&str> = v["SupportedCultures"].as_array().unwrap().iter().map(|c| c["Name"].as_str().unwrap()).collect();
    assert_eq!(names, ["de-DE", "en-US"], "{}", r.body);
    assert_eq!(v["SupportedCultures"][0]["LCID"], 1031);
    assert_eq!(v["SupportedCultures"][1]["LCID"], 1033);
    let dates = v["SupportedShortDateFormats"].as_array().unwrap();
    let pick = |c: usize, key: &str, all: &str| -> Vec<String> {
        v["SupportedCultures"][c][key].as_array().unwrap().iter().map(|i| v[all][i.as_u64().unwrap() as usize].as_str().unwrap().to_owned()).collect()
    };
    assert_eq!(pick(0, "ShortDateFormatsIndexes", "SupportedShortDateFormats")[0], "dd.MM.yyyy");
    assert_eq!(pick(1, "ShortTimeFormatsIndexes", "SupportedShortTimeFormats")[0], "h:mm tt");
    // The shared list has no duplicates (HH:mm is in both cultures' time lists).
    let times: Vec<&str> = v["SupportedShortTimeFormats"].as_array().unwrap().iter().map(|t| t.as_str().unwrap()).collect();
    assert_eq!(times.iter().filter(|t| **t == "HH:mm").count(), 1);
    assert!(dates.len() > 5);
}

#[tokio::test]
async fn get_message_classification_answers_an_empty_options_collection() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let r = service(&e, &alice, &canary, "GetMessageClassification", &json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v = r.json();
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone()), (json!(true), json!(0)), "{}", r.body);
    assert_eq!(v["MessageClassificationCollection"]["MessageClassifications"], json!([]));
}
