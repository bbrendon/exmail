//! Outlook's synchronization logs in Sync Issues: messages saved over MAPI whose only body is PidTagRtfCompressed (the MIME
//! has an empty text part), in an internal folder of the IPM subtree. The reading pane opens them.

use super::mailactions_tests::{account, hdr, item_id};
use super::*;

/// The overlay encoding of a binary value: the 0xFF "has value" marker, the length, the bytes.
fn overlay_binary(data: &[u8]) -> Vec<u8> {
    let mut v = vec![0xFF];
    v.extend_from_slice(&(data.len() as u32).to_le_bytes());
    v.extend_from_slice(data);
    v
}

const LOG_RTF: &[u8] = br"{\rtf1\ansi\deff0{\fonttbl{\f0\froman\fcharset0\fprq2 Arial;}{\f1\fswiss\fprq2\fcharset0 Arial;}}{\colortbl\red0\green0\blue0;\red128\green0\blue0;}\plain\fs18
\uc1 22:36:13 Synchronizer Version 16.0\par
22:36:13 Synchronizing Mailbox '\f1 Alice\f0 '\par
22:36:13 \cf1 Done\cf0\par
}";

/// Alice's Sync Issues folder, made like Outlook does (a folder below the IPM root that Outlook then registers).
async fn sync_issues(e: &Env) -> i64 {
    let acct = account(e, "alice@example.test").await;
    let root = e.state.store.folder_by_role(acct.id, ex_store::FolderRole::MsgFolderRoot).await.unwrap();
    let si = e.state.store.create_folder(acct.id, root.id, "Sync Issues", "IPF.Note").await.unwrap();
    assert!(e.state.store.register_sync_issue_folders(acct.id, &[("syncissues", si.id)]).await.unwrap());
    si.id
}

/// A message as Outlook saves its synchronization log: MIME with an empty text part, the RTF body in the overlay.
async fn rtf_message(e: &Env, folder: i64, subject: &str, rtf: &[u8]) -> String {
    let acct = account(e, "alice@example.test").await;
    let raw = format!(
        "From: Alice <alice@example.test>\r\nTo: Alice <alice@example.test>\r\nSubject: {subject}\r\nDate: Sat, 12 Dec 2026 22:36:13 +0000\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=\"utf-8\"\r\nContent-Transfer-Encoding: 7bit\r\n\r\n"
    );
    let item = e.state.store.append_message(acct.id, folder, raw.as_bytes(), ex_store::Flags::default(), &[], None).await.unwrap();
    let set = [
        ex_store::PropBlob { tag: 0x1009_0102, value: overlay_binary(&ex_eas::rtf::compress(rtf)) },
        // Outlook's 16-byte PidTagConversationIndex / PidTagSearchKey of the log.
        ex_store::PropBlob { tag: 0x0071_0102, value: overlay_binary(&[7u8; 16]) },
        ex_store::PropBlob { tag: 0x300B_0102, value: overlay_binary(&[9u8; 16]) },
    ];
    e.state.store.set_item_overlay(acct.id, item.id, &set, &[]).await.unwrap();
    ex_ews::EwsIds::new(&acct).item(item.id)
}

async fn get_item(e: &Env, cookies: &str, canary: &str, id: &str, shape: Value) -> Value {
    let mut body = shape;
    body["ItemIds"] = json!([item_id(id)]);
    let r = service(e, cookies, canary, "GetItem", &json!({"Header": hdr(), "Body": body})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let m = r.json()["Body"]["ResponseMessages"]["Items"][0].clone();
    assert_eq!(m["ResponseCode"], "NoError", "{m}");
    m["Items"][0].clone()
}

/// The conversation view of Sync Issues: the logs' conversation lives only in that internal folder, and GetConversationItems
/// opens it (it answered ErrorItemNotFound, which the reading pane shows as "Your request can't be completed right now").
#[tokio::test]
async fn a_conversation_in_sync_issues_opens_with_its_rtf_bodies() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let si = sync_issues(&e).await;
    for _ in 0..3 {
        rtf_message(&e, si, "Synchronization Log: ", LOG_RTF).await;
    }
    let acct = account(&e, "alice@example.test").await;
    let fid = ex_ews::EwsIds::new(&acct).folder(si);
    let r = service(&e, &cookies, &canary, "FindConversation", &json!({"Header": hdr(), "Body": {"__type": "FindConversationRequest:#Exchange",
        "ConversationShape": {"__type": "ConversationResponseShape:#Exchange", "BaseShape": "Default"},
        "ParentFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "FolderId:#Exchange", "Id": fid}},
        "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 25}}})).await;
    let convs = r.json()["Body"]["Conversations"].clone();
    assert_eq!(convs.as_array().map(Vec::len), Some(1), "{}", r.body);
    assert_eq!((convs[0]["MessageCount"].clone(), convs[0]["GlobalMessageCount"].clone()), (json!(3), json!(3)), "{convs}");
    assert!(convs[0]["Preview"].as_str().is_some_and(|p| p.starts_with("22:36:13 Synchronizer Version 16.0")), "{convs}");
    let r = service(&e, &cookies, &canary, "GetConversationItems", &json!({"Header": hdr(), "Body": {"__type": "GetConversationItemsRequest:#Exchange",
        "ShapeName": "ItemPart", "SortOrder": "DateOrderDescending", "MailboxScope": "PrimaryOnly", "MaxItemsToReturn": 20,
        "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly", "MaximumBodySize": 51200},
        "Conversations": [{"__type": "ConversationRequestType:#Exchange", "ConversationId": {"__type": "ItemId:#Exchange", "Id": convs[0]["ConversationId"]["Id"]}}]}})).await;
    let m = r.json()["Body"]["ResponseMessages"]["Items"][0].clone();
    assert_eq!(m["ResponseCode"], "NoError", "{}", r.body);
    assert_eq!(m["Conversation"]["TotalConversationNodesCount"], 3, "{m}");
    let item = &m["Conversation"]["ConversationNodes"][0]["Items"][0];
    let unique = item["UniqueBody"]["Value"].as_str().unwrap_or_default();
    assert!(unique.contains("Synchronizer Version 16.0") && unique.contains("Synchronizing Mailbox '<font face=\"Arial\">Alice</font>'"), "{item}");
}

/// GetItem converts the RTF body to the body type asked for; PidTagNativeBody says RTF (2).
#[tokio::test]
async fn get_item_answers_the_rtf_body_as_html_and_text() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let si = sync_issues(&e).await;
    let id = rtf_message(&e, si, "Synchronization Log: ", LOG_RTF).await;

    let part = get_item(&e, &cookies, &canary, &id, json!({"ShapeName": "ItemPart", "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"}})).await;
    assert!(part["UniqueBody"]["Value"].as_str().is_some_and(|b| b.contains("22:36:13 <font color=\"maroon\">Done</font>")), "{part}");
    assert!(part["Preview"].as_str().is_some_and(|p| p.starts_with("22:36:13 Synchronizer Version 16.0\r\n22:36:13 Synchronizing")), "{part}");
    let native = part["ExtendedProperty"].as_array().and_then(|a| a.iter().find(|p| p["ExtendedFieldURI"]["PropertyTag"] == "0x1016")).map(|p| p["Value"].clone());
    assert_eq!(native, Some(json!("2")), "{part}");

    let html = get_item(&e, &cookies, &canary, &id, json!({"ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "AllProperties", "BodyType": "HTML"}})).await;
    assert_eq!(html["Body"]["BodyType"], "HTML", "{html}");
    assert!(html["Body"]["Value"].as_str().is_some_and(|b| b.contains("Synchronizer Version 16.0") && b.contains(">Done</font>")), "{html}");
    let text = get_item(&e, &cookies, &canary, &id, json!({"ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "AllProperties", "BodyType": "Text"}})).await;
    assert_eq!(text["Body"]["BodyType"], "Text", "{text}");
    assert_eq!(text["Body"]["Value"], "22:36:13 Synchronizer Version 16.0\r\n22:36:13 Synchronizing Mailbox 'Alice'\r\n22:36:13 Done\r\n", "{text}");
}

/// RTF that encapsulates HTML (`\fromhtml1`, MS-OXRTFEX) is answered as that HTML.
#[tokio::test]
async fn encapsulated_html_in_the_rtf_body_is_answered_as_html() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let acct = account(&e, "alice@example.test").await;
    let inbox = e.state.store.folder_by_role(acct.id, ex_store::FolderRole::Inbox).await.unwrap();
    let rtf = br"{\rtf1\ansi\fromhtml1 {\*\htmltag64}\htmlrtf {\b\htmlrtf0 {\*\htmltag <b>}Bold{\*\htmltag </b>}\htmlrtf }\htmlrtf0}";
    let id = rtf_message(&e, inbox.id, "encapsulated", rtf).await;
    let html = get_item(&e, &cookies, &canary, &id, json!({"ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "AllProperties", "BodyType": "HTML"}})).await;
    assert!(html["Body"]["Value"].as_str().is_some_and(|b| b.contains("<b>Bold</b>")), "{html}");
    let text = get_item(&e, &cookies, &canary, &id, json!({"ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "AllProperties", "BodyType": "Text"}})).await;
    assert!(text["Body"]["Value"].as_str().is_some_and(|b| b.trim() == "Bold"), "{text}");
}
