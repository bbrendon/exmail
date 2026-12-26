//! The compose form's autosave and send of a draft: `UpdateItem` as the OWA client writes it
//! (`fixtures/owa_update_item_draft.json`, recorded from the client; the lab is sent the same request and answers
//! `NoError`, with `"Items": null` for the send).

use super::*;

fn recorded(id: &Value, subject: &str, disposition: &str) -> Value {
    let mut v: Value = serde_json::from_str(include_str!("fixtures/owa_update_item_draft.json")).unwrap();
    v["Body"]["MessageDisposition"] = json!(disposition);
    let change = &mut v["Body"]["ItemChanges"][0];
    change["ItemId"]["Id"] = id["Id"].clone();
    change["ItemId"]["ChangeKey"] = id["ChangeKey"].clone();
    for u in change["Updates"].as_array_mut().unwrap() {
        if u["Path"]["FieldURI"] == "Subject" {
            u["Item"]["Subject"] = json!(subject);
        }
    }
    v
}

struct User {
    cookies: String,
    canary: String,
}

async fn user(e: &Env, name: &str) -> User {
    let c = logon(e, &format!("{name}@example.test"), "secret", "4").await;
    let (cookies, canary) = get_canary(e, &c).await;
    User { cookies, canary }
}

/// The first response message of an action.
async fn call(e: &Env, u: &User, action: &str, body: Value) -> Value {
    let r = service(e, &u.cookies, &u.canary, action, &body).await;
    assert_eq!(r.status, StatusCode::OK, "{action}: {}", r.body);
    r.json()["Body"]["ResponseMessages"]["Items"][0].clone()
}

fn request(body: Value) -> Value {
    json!({"Header": {"RequestServerVersion": "Exchange2015"}, "Body": body})
}

async fn list(e: &Env, u: &User, folder: &str) -> Vec<Value> {
    let m = call(e, u, "FindItem", request(json!({"ItemShape": {"BaseShape": "Default"}, "Traversal": "Shallow",
        "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": folder}]}))).await;
    m["RootFolder"]["Items"].as_array().cloned().unwrap_or_default()
}

async fn arrival(e: &Env, u: &User, subject: &str) -> Value {
    for _ in 0..100 {
        if let Some(i) = list(e, u, "inbox").await.into_iter().find(|i| i["Subject"] == subject) {
            return i;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("{subject:?} did not arrive");
}

fn message(subject: &str) -> Value {
    json!({"__type": "Message:#Exchange", "Subject": subject, "Importance": "Normal", "From": null,
        "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "HTML", "Value": "<html><body><p><br></p></body></html>"},
        "ToRecipients": [{"__type": "EmailAddress:#Exchange", "MailboxType": "OneOff", "RoutingType": "SMTP", "EmailAddress": "bob@example.test", "Name": "bob@example.test"}],
        "CcRecipients": [], "BccRecipients": [], "Sensitivity": "Normal"})
}

async fn draft(e: &Env, u: &User, item: Value) -> Value {
    let m = call(e, u, "CreateItem", request(json!({"MessageDisposition": "SaveOnly", "Items": [item]}))).await;
    assert_eq!(m["ResponseCode"], "NoError", "{m}");
    m["Items"][0]["ItemId"].clone()
}

/// An autosave; returns the draft's new id.
async fn autosave(e: &Env, u: &User, id: &Value, subject: &str) -> Value {
    let m = call(e, u, "UpdateItem", recorded(id, subject, "SaveOnly")).await;
    assert_eq!(m["ResponseCode"], "NoError", "{m}");
    m["Items"][0]["ItemId"].clone()
}

async fn send_draft(e: &Env, u: &User, id: &Value, subject: &str) {
    let m = call(e, u, "UpdateItem", recorded(id, subject, "SendAndSaveCopy")).await;
    assert_eq!(m["ResponseCode"], "NoError", "{m}");
    // Lab: a sent draft is answered without the item.
    assert!(m.as_object().unwrap().contains_key("Items") && m["Items"].is_null(), "{m}");
    assert_eq!(list(e, u, "drafts").await.len(), 0, "the draft stayed behind");
}

#[tokio::test]
async fn draft_is_saved_repeatedly_and_sent() {
    let e = env().await;
    let (alice, bob) = (user(&e, "alice").await, user(&e, "bob").await);
    let first = draft(&e, &alice, message("one")).await;
    let second = autosave(&e, &alice, &first, "two").await;
    assert_ne!(first["ChangeKey"], second["ChangeKey"]);
    let third = autosave(&e, &alice, &second, "three").await;
    // A stale change key: the client writes `AlwaysOverwrite`; `NeverOverwrite` refuses it.
    let mut stale = recorded(&first, "stale", "SaveOnly");
    stale["Body"]["ConflictResolution"] = json!("NeverOverwrite");
    assert_eq!(call(&e, &alice, "UpdateItem", stale).await["ResponseCode"], "ErrorIrresolvableConflict");
    assert_eq!(list(&e, &alice, "drafts").await[0]["Subject"], "three");
    let fourth = autosave(&e, &alice, &first, "four").await;
    assert_ne!(third["ChangeKey"], fourth["ChangeKey"]);
    send_draft(&e, &alice, &first, "sent after autosaves").await;
    arrival(&e, &bob, "sent after autosaves").await;
    assert!(list(&e, &alice, "sentitems").await.iter().any(|i| i["Subject"] == "sent after autosaves"));
}

#[tokio::test]
async fn reply_and_forward_drafts_are_saved_and_sent() {
    let e = env().await;
    let (alice, bob) = (user(&e, "alice").await, user(&e, "bob").await);
    let first = draft(&e, &alice, message("question")).await;
    send_draft(&e, &alice, &first, "question").await;
    let original = arrival(&e, &bob, "question").await;
    for kind in ["ReplyToItem", "ForwardItem"] {
        let id = draft(&e, &bob, json!({"__type": format!("{kind}:#Exchange"), "ReferenceItemId": original["ItemId"],
            "NewBodyContent": {"__type": "BodyContentType:#Exchange", "BodyType": "HTML", "Value": "answer"}})).await;
        let id = autosave(&e, &bob, &id, kind).await;
        // The recorded request names bob: these go to bob himself.
        send_draft(&e, &bob, &id, kind).await;
        arrival(&e, &bob, kind).await;
    }
}

#[tokio::test]
async fn draft_with_an_attachment_is_sent() {
    let e = env().await;
    let (alice, bob) = (user(&e, "alice").await, user(&e, "bob").await);
    let id = draft(&e, &alice, message("with a file")).await;
    let m = call(&e, &alice, "CreateAttachment", request(json!({"ParentItemId": id,
        "Attachments": [{"__type": "FileAttachment:#Exchange", "Name": "zz.txt", "ContentType": "text/plain", "Content": "aGVsbG8="}]}))).await;
    assert_eq!(m["ResponseCode"], "NoError", "{m}");
    // The send carries the change key from before the attachment (`AlwaysOverwrite`).
    send_draft(&e, &alice, &id, "with a file").await;
    assert_eq!(arrival(&e, &bob, "with a file").await["HasAttachments"], true);
}
