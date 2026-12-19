//! `SendReadReceipt`, `GetMime`, `SanitizeHtml`, `MaskAutoCompleteRecipient`, `GetRoomsInternal`, `CancelAttachment` and
//! `CreateAttachmentFromLocalFile` (`mailactions.rs`), with the parameter objects the OWA client posts.

use super::*;
use ex_store::{FolderRole, Flags, NewItem};

pub(super) fn hdr() -> Value {
    json!({"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013"})
}

pub(super) async fn account(e: &Env, address: &str) -> ex_store::Account {
    e.state.store.account_by_address(address).await.unwrap().unwrap()
}

/// Puts a raw message into a mailbox's inbox like a delivery does and answers its EWS id.
pub(super) async fn deliver(e: &Env, address: &str, raw: &[u8]) -> (ex_store::Item, String) {
    let acct = account(e, address).await;
    let inbox = e.state.store.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap();
    let item = e.state.store.append_message(acct.id, inbox.id, raw, ex_smtp::receipts::delivery_flags(raw), &[], None).await.unwrap();
    let id = ex_ews::EwsIds::new(&acct).item(item.id);
    (item, id)
}

pub(super) fn item_id(id: &str) -> Value {
    json!({"__type": "ItemId:#Exchange", "Id": id})
}

pub(super) fn fault_pair(r: &Resp) -> (String, String) {
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
    let b = &r.json()["Body"];
    (b["ExceptionName"].as_str().unwrap_or_default().to_owned(), b["FaultMessage"].as_str().unwrap_or_default().to_owned())
}

#[tokio::test]
async fn send_read_receipt_sends_the_pending_receipt_and_marks_the_message_read() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let raw = b"From: bob@example.test\r\nTo: alice@example.test\r\nSubject: please confirm\r\nMessage-ID: <rr@client.test>\r\nDisposition-Notification-To: bob@example.test\r\n\r\nhi\r\n";
    let (item, id) = deliver(&e, "alice@example.test", raw).await;
    assert!(item.flags.contains(Flags::READ_RECEIPT_PENDING));
    let r = service(&e, &alice, &canary, "SendReadReceipt", &json!({"itemId": item_id(&id)})).await;
    assert_eq!((r.status, r.json()), (StatusCode::OK, json!(true)), "{}", r.body);
    let acct = account(&e, "alice@example.test").await;
    let now = e.state.store.item(acct.id, item.id).await.unwrap();
    assert!(now.flags.contains(Flags::SEEN) && !now.flags.contains(Flags::READ_RECEIPT_PENDING), "{:?}", now.flags);
    let bob = account(&e, "bob@example.test").await;
    let inbox = e.state.store.folder_by_role(bob.id, FolderRole::Inbox).await.unwrap();
    let got = e.state.store.items(bob.id, inbox.id).await.unwrap();
    assert_eq!(got.iter().map(|i| i.subject.as_str()).collect::<Vec<_>>(), ["Read: please confirm"]);
    // Nothing is pending any more: the call answers true and sends nothing.
    let r = service(&e, &alice, &canary, "SendReadReceipt", &json!({"itemId": item_id(&id)})).await;
    assert_eq!(r.json(), json!(true), "{}", r.body);
    assert_eq!(e.state.store.items(bob.id, inbox.id).await.unwrap().len(), 1);
    // A message nobody asked a receipt for is only marked read.
    let (plain, plain_id) = deliver(&e, "alice@example.test", b"From: bob@example.test\r\nTo: alice@example.test\r\nSubject: plain\r\n\r\nhi\r\n").await;
    let r = service(&e, &alice, &canary, "SendReadReceipt", &json!({"itemId": item_id(&plain_id)})).await;
    assert_eq!(r.json(), json!(true), "{}", r.body);
    assert!(e.state.store.item(acct.id, plain.id).await.unwrap().flags.contains(Flags::SEEN));
    assert_eq!(e.state.store.items(bob.id, inbox.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn send_read_receipt_faults_like_the_item_binding() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let acct = account(&e, "alice@example.test").await;
    let r = service(&e, &alice, &canary, "SendReadReceipt", &json!({})).await;
    assert_eq!(fault_pair(&r).0, "ArgumentNullException");
    let r = service(&e, &alice, &canary, "SendReadReceipt", &json!({"itemId": item_id("not an id")})).await;
    assert_eq!(fault_pair(&r).0, "ServiceResponseException");
    let missing = ex_ews::EwsIds::new(&acct).item(987_654);
    let r = service(&e, &alice, &canary, "SendReadReceipt", &json!({"itemId": item_id(&missing)})).await;
    assert_eq!(fault_pair(&r).0, "ObjectNotFoundException");
}

#[tokio::test]
async fn get_mime_answers_the_message_as_ascii_text() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let raw = "From: bob@example.test\r\nTo: alice@example.test\r\nSubject: source\r\nContent-Type: text/plain; charset=utf-8\r\nBcc: carol@example.test\r\n\r\ncaf\u{e9}\r\n";
    let (_, id) = deliver(&e, "alice@example.test", raw.as_bytes()).await;
    let r = service(&e, &alice, &canary, "GetMime", &json!({"itemId": item_id(&id)})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // `Encoding.ASCII.GetString`: the two bytes of the e-acute are two question marks; the Bcc header stays (`DemoteBcc`).
    assert_eq!(r.json(), json!(raw.replace('\u{e9}', "??")));
    let r = service(&e, &alice, &canary, "GetMime", &json!({})).await;
    assert_eq!(fault_pair(&r).0, "ArgumentNullException");
}

#[tokio::test]
async fn sanitize_html_answers_the_filtered_fragment() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let r = service(&e, &alice, &canary, "SanitizeHtml", &json!({"input": "<p onclick=\"x()\">Hi <b>there</b><script>alert(1)</script></p>"})).await;
    assert_eq!((r.status, r.json()), (StatusCode::OK, json!("<p>Hi <b>there</b></p>")), "{}", r.body);
    let r = service(&e, &alice, &canary, "SanitizeHtml", &json!({})).await;
    assert_eq!(fault_pair(&r).0, "ArgumentNullException");
}

#[tokio::test]
async fn mask_auto_complete_recipient_removes_the_address_from_the_recipient_cache() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let acct = account(&e, "alice@example.test").await;
    let cache = e.state.store.special_folder(acct.id, "recipientcache").await.unwrap();
    for (name, address) in [("Dave", "dave@example.test"), ("Erin", "erin@example.test")] {
        let mut c = ex_pim::Contact::default();
        c.emails.insert("EmailAddress1".into(), address.into());
        let new = NewItem { item_class: "IPM.Contact".into(), subject: name.into(), props: c.to_props(), flags: Flags::default(), keywords: vec![] };
        e.state.store.create_item(acct.id, cache.id, new).await.unwrap();
    }
    let r = service(&e, &alice, &canary, "MaskAutoCompleteRecipient", &json!({"__type": "MaskAutoCompleteRecipientRequest:#Exchange", "EmailAddress": "Dave@Example.test"})).await;
    assert_eq!((r.status, r.json()), (StatusCode::OK, json!({"WasSuccessful": true})), "{}", r.body);
    let left: Vec<String> = e.state.store.items(acct.id, cache.id).await.unwrap().into_iter().map(|i| i.subject).collect();
    assert_eq!(left, ["Erin"]);
    // An address that is not in the cache is not an error; a request without an address is.
    let r = service(&e, &alice, &canary, "MaskAutoCompleteRecipient", &json!({"EmailAddress": "nobody@example.test"})).await;
    assert_eq!(r.json(), json!({"WasSuccessful": true}));
    let r = service(&e, &alice, &canary, "MaskAutoCompleteRecipient", &json!({"EmailAddress": ""})).await;
    assert_eq!(fault_pair(&r).0, "ArgumentException");
}

#[tokio::test]
async fn get_rooms_internal_lists_the_room_mailboxes_by_name() {
    let e = env().await;
    e.state.store.create_account_kind("zeta@example.test", "Zeta Room", ex_store::AccountKind::Room, None).await.unwrap();
    e.state.store.create_account_kind("alpha@example.test", "Alpha Room", ex_store::AccountKind::Room, None).await.unwrap();
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let r = service(&e, &alice, &canary, "GetRoomsInternal", &json!({"roomList": null})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.json(),
        json!([
            {"__type": "RoomType:#Exchange", "Id": {"__type": "EmailAddress:#Exchange", "Name": "Alpha Room", "EmailAddress": "alpha@example.test", "RoutingType": "SMTP", "MailboxType": "Mailbox"}},
            {"__type": "RoomType:#Exchange", "Id": {"__type": "EmailAddress:#Exchange", "Name": "Zeta Room", "EmailAddress": "zeta@example.test", "RoutingType": "SMTP", "MailboxType": "Mailbox"}},
        ])
    );
    // An address that is no room list is `ErrorNameResolutionNoResults` of `GetRooms`.
    let r = service(&e, &alice, &canary, "GetRoomsInternal", &json!({"roomList": "alice@example.test"})).await;
    assert_eq!(fault_pair(&r).0, "ServiceResponseException");
}

pub(super) fn urlencode(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// A draft in the Drafts folder (`CreateItem`, `SaveOnly`) and its id.
pub(super) async fn draft(e: &Env, cookies: &str, canary: &str) -> String {
    let item = json!({"__type": "Message:#Exchange", "Subject": "with a file", "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "HTML", "Value": "x"}});
    let r = service(e, cookies, canary, "CreateItem", &json!({"Header": hdr(), "Body": {"MessageDisposition": "SaveOnly", "Items": [item],
        "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "drafts"}}}})).await;
    let m = &r.json()["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!(m["ResponseCode"], "NoError", "{}", r.body);
    m["Items"][0]["ItemId"]["Id"].as_str().unwrap().to_owned()
}

async fn upload(e: &Env, cookies: &str, canary: &str, draft_id: &str, cancellation: Option<&str>, file: &str) -> Resp {
    let mut body = json!({"__type": "CreateAttachmentRequest:#Exchange", "ParentItemId": {"__type": "ItemId:#Exchange", "Id": draft_id},
        "Attachments": [{"__type": "FileAttachment:#Exchange", "Name": "notes.txt", "ContentType": "text/plain", "IsInline": false}]});
    if let Some(c) = cancellation {
        body["CancellationId"] = json!(c);
    }
    let post = json!({"__type": "CreateAttachmentJsonRequest:#Exchange", "Header": hdr(), "Body": body}).to_string();
    send(e, "POST", "/owa/service.svc?action=CreateAttachmentFromLocalFile&EP=1", &[
        ("cookie", cookies), ("x-owa-canary", canary), ("action", "CreateAttachmentFromLocalFile"), ("x-owa-urlpostdata", &urlencode(&post)),
        ("content-type", "application/octet-stream"),
    ], file).await
}

pub(super) async fn attachments_of(e: &Env, cookies: &str, canary: &str, draft_id: &str) -> Vec<Value> {
    let r = service(e, cookies, canary, "GetItem", &json!({"Header": hdr(), "Body": {"ItemShape": {"BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "Attachments"}]},
        "ItemIds": [{"__type": "ItemId:#Exchange", "Id": draft_id}]}})).await;
    r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["Attachments"].as_array().cloned().unwrap_or_default()
}

#[tokio::test]
async fn local_file_upload_attaches_the_request_body_to_the_draft() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let id = draft(&e, &alice, &canary).await;
    let r = upload(&e, &alice, &canary, &id, None, "line one\nline two\n").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let m = &r.json()["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!(m["ResponseCode"], "NoError", "{}", r.body);
    assert!(m["Attachments"][0]["AttachmentId"]["Id"].is_string(), "{}", r.body);
    let list = attachments_of(&e, &alice, &canary, &id).await;
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0]["Size"], 18, "{list:?}");
}

#[tokio::test]
async fn cancel_attachment_deletes_a_finished_upload_and_stops_one_that_has_not_arrived() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let id = draft(&e, &alice, &canary).await;
    let r = upload(&e, &alice, &canary, &id, Some("c-1"), "abc").await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    assert_eq!(attachments_of(&e, &alice, &canary, &id).await.len(), 1);
    let r = service(&e, &alice, &canary, "CancelAttachment", &json!({"cancellationId": "c-1"})).await;
    assert_eq!((r.status, r.json()), (StatusCode::OK, json!(true)), "{}", r.body);
    assert!(attachments_of(&e, &alice, &canary, &id).await.is_empty());
    // Cancelled before the upload arrived: the upload is answered `IsCancelled` and attaches nothing.
    let r = service(&e, &alice, &canary, "CancelAttachment", &json!({"cancellationId": "c-2"})).await;
    assert_eq!(r.json(), json!(true), "{}", r.body);
    let r = upload(&e, &alice, &canary, &id, Some("c-2"), "abc").await;
    let m = &r.json()["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!((m["IsCancelled"].clone(), m["ResponseClass"].clone()), (json!(true), json!("Success")), "{}", r.body);
    assert!(attachments_of(&e, &alice, &canary, &id).await.is_empty());
    // The id is required.
    let r = service(&e, &alice, &canary, "CancelAttachment", &json!({"cancellationId": ""})).await;
    assert_eq!(fault_pair(&r).0, "ArgumentException");
}

fn ndr(original: &str, returned: bool) -> String {
    let last = if returned { format!("--b1\r\nContent-Type: message/rfc822\r\n\r\n{original}\r\n") } else { format!("--b1\r\nContent-Type: text/rfc822-headers\r\n\r\n{original}\r\n") };
    format!(
        "From: postmaster@example.test\r\nTo: alice@example.test\r\nSubject: Undeliverable: hello\r\nMessage-ID: <ndr1@example.test>\r\nContent-Type: multipart/report; report-type=delivery-status;\r\n\tboundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/plain\r\n\r\nYour message could not be delivered.\r\n--b1\r\nContent-Type: message/delivery-status\r\n\r\nReporting-MTA: dns;example.test\r\n\r\nFinal-Recipient: rfc822;carol@example.test\r\nAction: failed\r\nStatus: 5.1.1\r\n\r\n{last}--b1--\r\n"
    )
}

#[tokio::test]
async fn create_resend_draft_makes_a_draft_of_the_returned_message_for_the_failed_recipients() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let acct = account(&e, "alice@example.test").await;
    let original = "From: alice@example.test\r\nTo: bob@example.test, carol@example.test\r\nCc: dan@example.test\r\nBcc: erin@example.test\r\nSubject: hello\r\nMessage-ID: <orig1@example.test>\r\n\r\nthe text\r\n";
    let (_, ndr_id) = deliver(&e, "alice@example.test", ndr(original, true).as_bytes()).await;
    let drafts = e.state.store.folder_by_role(acct.id, FolderRole::Drafts).await.unwrap();
    let drafts_id = ex_ews::EwsIds::new(&acct).folder(drafts.id);
    let ask = |ndr: &str, folder: &str| json!({"ndrMessageId": ndr, "draftsFolderId": folder});
    let r = service(&e, &alice, &canary, "CreateResendDraft", &ask(&ndr_id, &drafts_id)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let new_id = r.json().as_str().unwrap().to_owned();
    assert!(!new_id.is_empty(), "{}", r.body);
    let items = e.state.store.items(acct.id, drafts.id).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(ex_ews::EwsIds::new(&acct).item(items[0].id), new_id);
    assert!(items[0].flags.contains(Flags::DRAFT));
    let raw = String::from_utf8(e.state.store.item_content(&items[0]).await.unwrap()).unwrap();
    // `SetResendItem`: every recipient of the returned message stays (a failed one that is already a recipient is not added twice).
    assert!(raw.contains("To: bob@example.test, carol@example.test\r\n") && raw.contains("Cc: dan@example.test\r\n") && raw.contains("Bcc: erin@example.test\r\n"), "{raw}");
    assert_eq!(raw.matches("carol@example.test").count(), 1, "{raw}");
    assert!(raw.contains("Subject: hello\r\n") && raw.contains("the text"), "{raw}");
    assert!(!raw.contains("<orig1@example.test>") && raw.contains("orig1@example.test>"), "{raw}");
    // A report that returned only the headers has no message to send again.
    let (_, headers_only) = deliver(&e, "alice@example.test", ndr("Subject: hello\r\n", false).as_bytes()).await;
    let r = service(&e, &alice, &canary, "CreateResendDraft", &ask(&headers_only, &drafts_id)).await;
    assert_eq!(r.json(), json!(""), "{}", r.body);
    let (_, plain) = deliver(&e, "alice@example.test", b"From: bob@example.test\r\nTo: alice@example.test\r\nSubject: plain\r\n\r\nhi\r\n").await;
    let r = service(&e, &alice, &canary, "CreateResendDraft", &ask(&plain, &drafts_id)).await;
    assert_eq!(r.json(), json!(""), "{}", r.body);
    assert_eq!(e.state.store.items(acct.id, drafts.id).await.unwrap().len(), 1);
    // A malformed id is a fault; so is a missing one.
    let r = service(&e, &alice, &canary, "CreateResendDraft", &ask("nonsense", &drafts_id)).await;
    assert_eq!(fault_pair(&r).0, "ServiceResponseException");
    let r = service(&e, &alice, &canary, "CreateResendDraft", &json!({"draftsFolderId": drafts_id})).await;
    assert_eq!(fault_pair(&r).0, "ArgumentNullException");
}
