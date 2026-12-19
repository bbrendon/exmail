//! `ApplyConversationThreadAction`, `GetThreadedConversationItems` and `CreateAttachmentFromUri` (`mailbulk.rs`).

use super::*;

#[tokio::test]
async fn thread_actions_and_threaded_items() {
    let e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    let b = logon(&e, "bob@example.test", "secret", "4").await;
    let (b, bc) = get_canary(&e, &b).await;
    let hdr = json!({"RequestServerVersion": "Exchange2013"});
    let r = service(&e, &a, &ac, "CreateItem", &json!({"Header": hdr, "Body": {"MessageDisposition": "SendAndSaveCopy",
        "Items": [{"__type": "Message:#Exchange", "Subject": "Thread me", "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": "hello"},
            "ToRecipients": [{"__type": "EmailAddress:#Exchange", "EmailAddress": "bob@example.test", "RoutingType": "SMTP", "MailboxType": "Mailbox"}]}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let inbox = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}});
    let mut conv = Value::Null;
    for _ in 0..50 {
        let v = service(&e, &b, &bc, "FindConversation", &json!({"Header": hdr, "Body": {"ConversationShape": {"BaseShape": "Default"}, "ParentFolderId": inbox}})).await.json();
        if v["Body"]["Conversations"][0]["MessageCount"] == 1 {
            conv = v["Body"]["Conversations"][0].clone();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(!conv.is_null());
    let cid = conv["ConversationId"].clone();

    let t = service(&e, &b, &bc, "GetThreadedConversationItems", &json!({"Header": hdr, "Body": {"__type": "GetThreadedConversationItemsRequest:#Exchange", "ItemShape": {"BaseShape": "Default"},
        "SortOrder": "DateOrderDescending", "Conversations": [{"__type": "ConversationRequestType:#Exchange", "ConversationId": {"__type": "ItemId:#Exchange", "Id": cid["Id"]}}]}})).await;
    assert_eq!(t.status, StatusCode::OK, "{}", t.body);
    let m = &t.json()["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!(m["ResponseClass"], "Success", "{m}");
    assert_eq!(m["Conversation"]["TotalThreadCount"], 1, "{m}");
    let th = &m["Conversation"]["ConversationThreads"][0];
    assert_eq!((th["GlobalMessageCount"].clone(), th["UnreadCount"].clone()), (json!(1), json!(1)), "{m}");
    assert_eq!(th["ThreadId"], m["Conversation"]["ConversationId"], "{m}");

    let act = |thread: Value| {
        let (e, b, bc, cid, inbox) = (&e, b.clone(), bc.clone(), cid.clone(), inbox.clone());
        async move {
            let mut action = json!({"__type": "ConversationAction:#Exchange", "Action": "SetReadState", "IsRead": true, "ConversationId": {"__type": "ItemId:#Exchange", "Id": cid["Id"]}, "ContextFolderId": inbox});
            if !thread.is_null() {
                action["ConversationThreadId"] = thread;
            }
            service(e, &b, &bc, "ApplyConversationThreadAction", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"ConversationActions": [action]}})).await
        }
    };
    assert_eq!(act(Value::Null).await.status, StatusCode::INTERNAL_SERVER_ERROR);
    let ok = act(json!({"__type": "ItemId:#Exchange", "Id": cid["Id"]})).await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.body);
    let v = service(&e, &b, &bc, "FindConversation", &json!({"Header": hdr, "Body": {"ConversationShape": {"BaseShape": "Default"}, "ParentFolderId": inbox}})).await.json();
    assert_eq!(v["Body"]["Conversations"][0]["UnreadCount"], 0, "{v}");

    // The attachment download is switched off in every build.
    let r = service(&e, &b, &bc, "CreateAttachmentFromUri", &json!({"itemId": {"Id": "x"}, "uri": "https://example.test/f", "name": "f", "subscriptionId": "s"})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
    assert!(r.body.contains("NotImplementedException"), "{}", r.body);
}

/// `ConvertAttachmentToInline`: the attachment gets a ContentId and IsInline, the ids of the draft and of its attachments
/// stay valid, and the failures answer as `ConvertAttachmentToInline.ConvertAttachmentToInlineInternal` sorts them.
#[tokio::test]
async fn convert_attachment_to_inline() {
    use base64::Engine;
    let e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    let hdr = json!({"RequestServerVersion": "Exchange2013"});
    let b64 = |d: &[u8]| base64::engine::general_purpose::STANDARD.encode(d);
    let atts = json!([
        {"__type": "FileAttachment:#Exchange", "Name": "first.txt", "ContentType": "text/plain", "Content": b64(b"one")},
        {"__type": "FileAttachment:#Exchange", "Name": "pic.png", "ContentType": "image/png", "Content": b64(b"\x89PNG-two")}]);
    let r = service(&e, &a, &ac, "CreateItem", &json!({"Header": hdr, "Body": {"MessageDisposition": "SaveOnly",
        "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "drafts"}},
        "Items": [{"__type": "Message:#Exchange", "Subject": "inline me", "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "HTML", "Value": "<p>x</p>"}, "Attachments": atts}]}})).await;
    let item = r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["ItemId"].clone();
    let list = |item: Value| {
        let (e, a, ac, hdr) = (&e, a.clone(), ac.clone(), hdr.clone());
        async move {
            let r = service(e, &a, &ac, "GetItem", &json!({"Header": hdr, "Body": {
                "ItemShape": {"BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "Attachments"}]},
                "ItemIds": [{"__type": "ItemId:#Exchange", "Id": item["Id"]}]}})).await;
            r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["Attachments"].clone()
        }
    };
    let before = list(item.clone()).await;
    let ids: Vec<String> = before.as_array().unwrap().iter().map(|x| x["AttachmentId"]["Id"].as_str().unwrap().to_owned()).collect();
    assert_eq!(ids.len(), 2, "{before}");
    let get = |id: String| {
        let (e, a, ac, hdr) = (&e, a.clone(), ac.clone(), hdr.clone());
        async move {
            service(e, &a, &ac, "GetAttachment", &json!({"Header": hdr, "Body": {"AttachmentIds": [{"__type": "AttachmentId:#Exchange", "Id": id}]}})).await.json()["Body"]["ResponseMessages"]["Items"][0]["Attachments"][0].clone()
        }
    };
    let names_before: Vec<Value> = vec![get(ids[0].clone()).await["Name"].clone(), get(ids[1].clone()).await["Name"].clone()];
    let pic = names_before.iter().position(|n| n == "pic.png").unwrap();

    let convert = |id: &str| {
        let (e, a, ac) = (&e, a.clone(), ac.clone());
        let body = json!({"requestObject": {"__type": "ConvertAttachmentToInlineRequest:#Exchange", "ewsAttachmentId": {"__type": "AttachmentIdType:#Exchange", "Id": id}, "itemId": item["Id"]}});
        async move { service(e, &a, &ac, "ConvertAttachmentToInline", &body).await }
    };
    let r = convert(&ids[pic]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v = r.json();
    let cid = v["ContentId"].as_str().expect("content id").to_owned();
    assert_eq!(cid.len(), 36, "{v}");
    assert!(v["ErrorMessage"].is_null(), "{v}");
    // The ids stay valid and name the same files; the converted one carries the ContentId.
    for (i, id) in ids.iter().enumerate() {
        let g = get(id.clone()).await;
        let raw = service(&e, &a, &ac, "GetAttachment", &json!({"Header": hdr, "Body": {"AttachmentIds": [{"__type": "AttachmentId:#Exchange", "Id": id}]}})).await.body;
        assert!(!g.is_null(), "{i} {raw} {}", list(item.clone()).await);
        assert_eq!(g["Name"], names_before[i], "{g}");
        assert_eq!(g["ContentId"].as_str().is_some(), i == pic, "{g}");
    }
    // Converting again keeps the ContentId.
    assert_eq!(convert(&ids[pic]).await.json()["ContentId"], cid.as_str());

    // A missing attachment of the message is `ErrorMessage` (the client turns it into an error), a missing member a fault.
    let r = convert("AAAA").await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
    assert!(r.body.contains("OwaInvalidRequestException"), "{}", r.body);
    let r = service(&e, &a, &ac, "ConvertAttachmentToInline", &json!({"requestObject": {"itemId": item["Id"]}})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
}

/// `SyncConversation`: the first call fills the client's window, the next one answers what changed, and a conversation that
/// left the folder (or the window) is a `DeletedConversation` with its id and folder.
#[tokio::test]
async fn sync_conversation_changes_and_deletions() {
    let e = env().await;
    let a = logon(&e, "alice@example.test", "secret", "4").await;
    let (a, ac) = get_canary(&e, &a).await;
    let b = logon(&e, "bob@example.test", "secret", "4").await;
    let (b, bc) = get_canary(&e, &b).await;
    let hdr = json!({"RequestServerVersion": "Exchange2013"});
    let send = |subject: &'static str| {
        let (e, b, bc, hdr) = (&e, b.clone(), bc.clone(), hdr.clone());
        async move {
            let r = service(e, &b, &bc, "CreateItem", &json!({"Header": hdr, "Body": {"MessageDisposition": "SendAndSaveCopy",
                "Items": [{"__type": "Message:#Exchange", "Subject": subject, "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": "hello"},
                    "ToRecipients": [{"__type": "EmailAddress:#Exchange", "EmailAddress": "alice@example.test", "RoutingType": "SMTP", "MailboxType": "Mailbox"}]}]}})).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        }
    };
    let inbox = json!({"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"});
    let sync = |state: Value, extra: Value| {
        let (e, a, ac, hdr, inbox) = (&e, a.clone(), ac.clone(), hdr.clone(), inbox.clone());
        async move {
            let mut body = json!({"__type": "SyncConversationRequest:#Exchange", "FolderIds": [inbox], "MaxChangesReturned": 50, "SyncState": state, "MaximumCount": 100,
                "ConversationShape": {"__type": "ConversationResponseShape:#Exchange", "BaseShape": "Default"}});
            for (k, v) in extra.as_object().into_iter().flatten() {
                body[k] = v.clone();
            }
            let r = service(e, &a, &ac, "SyncConversation", &json!({"Header": hdr, "Body": body})).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.body);
            r.json()["Body"].clone()
        }
    };
    let wait_for = |n: usize| {
        let (e, a, ac, hdr, inbox) = (&e, a.clone(), ac.clone(), hdr.clone(), inbox.clone());
        async move {
            for _ in 0..50 {
                let v = service(e, &a, &ac, "FindConversation", &json!({"Header": hdr, "Body": {"ConversationShape": {"BaseShape": "Default"},
                    "ParentFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": inbox}}})).await.json();
                if v["Body"]["Conversations"].as_array().is_some_and(|c| c.len() == n) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            panic!("{n} conversations did not arrive");
        }
    };
    send("Sync one").await;
    send("Sync two").await;
    wait_for(2).await;

    // First call: no state, the whole window comes and the state names the folder.
    let v = sync(json!(""), json!({})).await;
    assert_eq!(v["ResponseClass"], "Success", "{v}");
    assert_eq!((v["Conversations"].as_array().map(Vec::len), v["DeletedConversations"].as_array().map(Vec::len), v["IncludesLastItemInRange"].clone()), (Some(2), Some(0), json!(true)), "{v}");
    let state = v["SyncState"].as_str().unwrap().to_owned();
    assert!(state.starts_with("SS6,") && state.split(',').count() % 9 == 1, "{state}");
    assert_eq!(v["ConversationViewDataList"][0]["TotalConversationsInView"], 2, "{v}");
    assert!(v["Conversations"][0]["FolderId"]["Id"].is_string(), "{v}");

    // Nothing changed: nothing comes.
    let v = sync(json!(state), json!({})).await;
    assert_eq!((v["Conversations"].as_array().map(Vec::len), v["DeletedConversations"].as_array().map(Vec::len)), (Some(0), Some(0)), "{v}");
    let state = v["SyncState"].as_str().unwrap().to_owned();

    // A new conversation is a change; a quick sync answers it too but is not the last of the range.
    send("Sync three").await;
    wait_for(3).await;
    let quick = sync(json!(state), json!({"DoQuickSync": true})).await;
    assert_eq!((quick["Conversations"].as_array().map(Vec::len), quick["IncludesLastItemInRange"].clone()), (Some(1), json!(false)), "{quick}");
    let v = sync(json!(state), json!({})).await;
    assert_eq!(v["Conversations"].as_array().map(Vec::len), Some(1), "{v}");
    let state = v["SyncState"].as_str().unwrap().to_owned();

    // Moving a conversation to Deleted Items takes it out of the folder: a deleted conversation, with the id the client has.
    let gone = v["Conversations"][0]["ConversationId"]["Id"].as_str().unwrap().to_owned();
    let items = service(&e, &a, &ac, "GetConversationItems", &json!({"Header": hdr, "Body": {"ItemShape": {"BaseShape": "IdOnly"}, "Conversations": [{"__type": "ConversationRequestType:#Exchange", "ConversationId": {"__type": "ItemId:#Exchange", "Id": gone}}]}})).await.json();
    let item = items["Body"]["ResponseMessages"]["Items"][0]["Conversation"]["ConversationNodes"][0]["Items"][0]["ItemId"]["Id"].as_str().unwrap().to_owned();
    let d = service(&e, &a, &ac, "DeleteItem", &json!({"Header": hdr, "Body": {"DeleteType": "MoveToDeletedItems", "ItemIds": [{"__type": "ItemId:#Exchange", "Id": item}]}})).await;
    assert_eq!(d.status, StatusCode::OK, "{}", d.body);
    let v = sync(json!(state), json!({})).await;
    assert_eq!((v["Conversations"].as_array().map(Vec::len), v["DeletedConversations"].as_array().map(Vec::len)), (Some(0), Some(1)), "{v}");
    assert_eq!(v["DeletedConversations"][0]["ConversationId"]["Id"], gone.as_str(), "{v}");
    assert!(v["DeletedConversations"][0]["FolderId"]["Id"].is_string(), "{v}");

    // `MaxChangesReturned` cuts a call short: the rest comes with the next.
    let state = v["SyncState"].as_str().unwrap().to_owned();
    let v = sync(json!(""), json!({"MaxChangesReturned": 1})).await;
    assert_eq!((v["Conversations"].as_array().map(Vec::len), v["IncludesLastItemInRange"].clone()), (Some(1), json!(false)), "{v}");
    let v2 = sync(v["SyncState"].clone(), json!({"MaxChangesReturned": 1})).await;
    assert_eq!(v2["Conversations"].as_array().map(Vec::len), Some(1), "{v2}");
    assert_ne!(v["Conversations"][0]["ConversationId"], v2["Conversations"][0]["ConversationId"], "{v2}");

    // A state of the wrong shape is a full sync; a bad field an error response.
    let v = sync(json!("garbage"), json!({})).await;
    assert_eq!(v["Conversations"].as_array().map(Vec::len), Some(2), "{v}");
    let v = sync(json!(format!("SS6,{},,,maybe,0,0,0,False,", "AAAA")), json!({"IsPartialFolderList": true})).await;
    assert_eq!(v["ResponseCode"], "ErrorInvalidSyncStateData", "{v}");
    let _ = state;
}
