//! Writing mail through the web mail API: drafts, answers, attachments, sending, people search.

use crate::common;

use axum::http::{Method, StatusCode};
use base64::Engine as _;
use common::*;
use ex_store::{Flags, FolderRole, Item};
use serde_json::{Value, json};

const MSGS: &str = "/mail/api/v1/me/messages";

async fn items(env: &Env, user: &str, role: FolderRole) -> Vec<Item> {
    let a = env.store.account_by_address(user).await.unwrap().unwrap();
    let f = env.store.folder_by_role(a.id, role).await.unwrap();
    env.store.items(a.id, f.id).await.unwrap()
}

async fn mime(env: &Env, item: &Item) -> String {
    String::from_utf8_lossy(&env.store.item_content(item).await.unwrap()).into_owned()
}

fn header<'a>(raw: &'a str, name: &str) -> Option<&'a str> {
    let head = &raw[..raw.find("\r\n\r\n").unwrap_or(raw.len())];
    head.split("\r\n").find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim()))
}

async fn post(env: &Env, u: &User, uri: &str, body: &Value) -> Resp {
    send(env, Method::POST, uri, &u.write(), &body.to_string()).await
}

fn rcpt(addr: &str) -> Value {
    json!([{ "emailAddress": { "address": addr } }])
}

#[tokio::test]
async fn a_draft_is_created_changed_and_kept_in_drafts() {
    let env = enabled().await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let body = json!({
        "subject": "Plans",
        "body": { "contentType": "html", "content": "<p>Hello <b>Bob</b><script>x()</script></p>" },
        "toRecipients": [{ "emailAddress": { "address": "bob@example.com", "name": "Bob Example" } }],
        "ccRecipients": rcpt("carol@example.net"),
        "bccRecipients": rcpt("dave@example.net"),
        "importance": "high",
    });
    // CSRF is required.
    let r = send(&env, Method::POST, MSGS, &u.get(), &body.to_string()).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = post(&env, &u, MSGS, &body).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let j = r.json();
    let drafts = env.store.folder_by_role(env.store.account_by_address("alice@example.com").await.unwrap().unwrap().id, FolderRole::Drafts).await.unwrap();
    assert_eq!(j["parentFolderId"], drafts.id.to_string());
    assert_eq!((j["isDraft"].as_bool(), j["isRead"].as_bool(), j["importance"].as_str()), (Some(true), Some(true), Some("high")));
    assert_eq!(j["from"]["emailAddress"]["address"], "alice@example.com");
    assert_eq!(j["toRecipients"][0]["emailAddress"]["name"], "Bob Example");
    assert_eq!(j["ccRecipients"][0]["emailAddress"]["address"], "carol@example.net");
    assert_eq!(j["bccRecipients"][0]["emailAddress"]["address"], "dave@example.net");
    let content = j["body"]["content"].as_str().unwrap();
    assert!(content.contains("<b>Bob</b>") && !content.contains("script"), "shown filtered: {content}");
    // Stored as written (the filter is for showing).
    let stored = &items(&env, "alice@example.com", FolderRole::Drafts).await[0];
    assert!(stored.flags.contains(Flags::DRAFT));
    let raw = mime(&env, stored).await;
    assert!(raw.contains("<script>x()</script>") && header(&raw, "Bcc").is_some() && header(&raw, "Importance") == Some("high"), "{raw}");
    let id = j["id"].as_str().unwrap().to_owned();
    let url = format!("{MSGS}/{id}");

    // PATCH changes the draft's fields (the id stays) and still sets flags.
    let r = send(&env, Method::PATCH, &url, &u.write(), &json!({ "subject": "Plans v2", "body": { "contentType": "text", "content": "Plain now" }, "toRecipients": rcpt("bob@example.com"), "ccRecipients": [], "flag": { "flagStatus": "flagged" } }).to_string()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!((j["id"].as_str(), j["subject"].as_str(), j["body"]["contentType"].as_str(), j["body"]["content"].as_str()), (Some(id.as_str()), Some("Plans v2"), Some("text"), Some("Plain now")));
    assert_eq!((j["ccRecipients"].as_array().unwrap().len(), j["bccRecipients"].as_array().unwrap().len()), (0, 1));
    assert_eq!(j["flag"]["flagStatus"], "flagged");
    assert_eq!(send(&env, Method::GET, &url, &u.get(), "").await.json()["subject"], "Plans v2");

    // Bad input.
    let long = "x".repeat(256);
    let too_many: Vec<Value> = (0..501).map(|i| json!({ "emailAddress": { "address": format!("r{i}@example.net") } })).collect();
    for (bad, code) in [
        (json!({ "toRecipients": rcpt("not an address") }), "ErrorInvalidRecipients"),
        (json!({ "toRecipients": rcpt("a@b.c\r\nBcc: x@y.z") }), "ErrorInvalidRecipients"),
        (json!({ "toRecipients": [{ "emailAddress": { "address": "a@b.c", "name": "A\r\nBcc: x@y.z" } }] }), "ErrorInvalidRecipients"),
        (json!({ "subject": "a\r\nBcc: x@y.z" }), "ErrorInvalidPropertyValue"),
        (json!({ "subject": long }), "ErrorInvalidPropertyValue"),
        (json!({ "importance": "urgent" }), "ErrorInvalidPropertyValue"),
        (json!({ "body": { "contentType": "rtf", "content": "x" } }), "ErrorInvalidPropertyValue"),
        (json!({ "toRecipients": too_many }), "ErrorTooManyRecipients"),
    ] {
        let r = post(&env, &u, MSGS, &bad).await;
        assert_eq!((r.status, r.json()["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some(code)), "{bad}");
        let r = send(&env, Method::PATCH, &url, &u.write(), &bad.to_string()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    // A received message keeps its fields.
    let got = deliver(&env, "alice@example.com", FolderRole::Inbox, b"From: c@example.net\r\nTo: alice@example.com\r\nSubject: in\r\n\r\nx", Flags::default(), 1).await;
    let r = send(&env, Method::PATCH, &format!("{MSGS}/{}", got.id), &u.write(), r#"{"subject":"changed"}"#).await;
    assert_eq!((r.status, r.json()["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("ErrorInvalidOperation")));
    assert_eq!(env.store.item(got.account_id, got.id).await.unwrap().subject, "in");

    // Another account sees none of it.
    let b = login(&env, "bob@example.com", "bob-pw").await;
    for (m, uri, body) in [
        (Method::GET, url.clone(), String::new()),
        (Method::PATCH, url.clone(), r#"{"subject":"mine"}"#.to_owned()),
        (Method::POST, format!("{url}/send"), String::new()),
        (Method::POST, format!("{url}/createReply"), String::new()),
        (Method::POST, format!("{url}/attachments"), json!({ "name": "a.txt", "contentBytes": "eA==" }).to_string()),
        (Method::DELETE, format!("{url}/attachments/1"), String::new()),
    ] {
        let r = send(&env, m.clone(), &uri, &b.write(), &body).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{m} {uri}");
    }
    assert_eq!(items(&env, "alice@example.com", FolderRole::Drafts).await[0].subject, "Plans v2");
}

#[tokio::test]
async fn attachments_of_a_draft_are_added_capped_and_removed() {
    let env = enabled().await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let j = post(&env, &u, MSGS, &json!({ "subject": "files", "body": { "contentType": "html", "content": "<p>see</p>" } })).await.json();
    let url = format!("{MSGS}/{}/attachments", j["id"].as_str().unwrap());
    let b64 = |d: &[u8]| base64::engine::general_purpose::STANDARD.encode(d);
    let r = post(&env, &u, &url, &json!({ "@odata.type": "#microsoft.graph.fileAttachment", "name": "report.pdf", "contentType": "application/pdf", "contentBytes": b64(b"%PDF-1.4 data") })).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let a = r.json();
    assert_eq!((a["name"].as_str(), a["contentType"].as_str(), a["size"].as_u64(), a["isInline"].as_bool()), (Some("report.pdf"), Some("application/pdf"), Some(13), Some(false)));
    let listed = send(&env, Method::GET, &url, &u.get(), "").await.json();
    assert_eq!(listed["value"][0]["id"], a["id"]);
    let got = send(&env, Method::GET, &format!("{url}/{}/$value", a["id"].as_str().unwrap()), &u.get(), "").await;
    assert_eq!(got.body, b"%PDF-1.4 data");
    // An inline image: not in the attachment list, its id still deletes it.
    let img = post(&env, &u, &url, &json!({ "name": "logo.png", "contentType": "image/png", "contentBytes": b64(b"\x89PNG..."), "isInline": true, "contentId": "logo1" })).await;
    assert_eq!(img.status, StatusCode::CREATED, "{}", img.text());
    let img = img.json();
    assert_eq!((img["isInline"].as_bool(), img["contentId"].as_str()), (Some(true), Some("logo1")));

    // Bad attachments.
    for (bad, status) in [
        (json!({ "name": "x", "contentBytes": "!!!" }), StatusCode::BAD_REQUEST),
        (json!({ "name": "x" }), StatusCode::BAD_REQUEST),
        (json!({ "@odata.type": "#microsoft.graph.itemAttachment", "name": "x", "contentBytes": "eA==" }), StatusCode::BAD_REQUEST),
        (json!({ "name": "a\r\nb", "contentBytes": "eA==" }), StatusCode::BAD_REQUEST),
        (json!({ "name": "x", "contentBytes": "eA==", "isInline": true }), StatusCode::BAD_REQUEST),
        (json!({ "name": "x", "contentBytes": "eA==", "contentId": "a>b" }), StatusCode::BAD_REQUEST),
        // Over MaxSendSize (10 MB by default).
        (json!({ "name": "big.bin", "contentBytes": b64(&vec![7u8; 10 << 20]) }), StatusCode::PAYLOAD_TOO_LARGE),
        // Under the attachment bound but the message would be over it once encoded.
        (json!({ "name": "big.bin", "contentBytes": b64(&vec![7u8; 9 << 20]) }), StatusCode::PAYLOAD_TOO_LARGE),
    ] {
        let r = post(&env, &u, &url, &bad).await;
        assert_eq!(r.status, status, "{}", r.text());
    }
    // A header ignores an unsafe content type.
    let odd = post(&env, &u, &url, &json!({ "name": "odd", "contentType": "text/html\r\nX: y", "contentBytes": "eA==" })).await.json();
    assert_eq!(odd["contentType"], "application/octet-stream");

    // Ids stay what POST answered while other attachments come and go.
    let listed = send(&env, Method::GET, &url, &u.get(), "").await.json();
    assert!(listed["value"].as_array().unwrap().iter().any(|v| v["id"] == a["id"]), "{listed}");
    assert!(listed["value"].as_array().unwrap().iter().all(|v| v["id"] != img["id"]), "the inline image is not listed");
    // Removing: the listed one and the inline one (by the id POST gave); the draft keeps the rest.
    for id in [a["id"].as_str().unwrap(), img["id"].as_str().unwrap()] {
        let r = send(&env, Method::DELETE, &format!("{url}/{id}"), &u.write(), "").await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{id}: {}", r.text());
        assert_eq!(send(&env, Method::DELETE, &format!("{url}/{id}"), &u.write(), "").await.status, StatusCode::NOT_FOUND, "{id} again");
    }
    let raw = mime(&env, &items(&env, "alice@example.com", FolderRole::Drafts).await[0]).await;
    assert!(!raw.contains("report.pdf") && !raw.contains("logo1"), "{raw}");
    assert!(raw.contains("odd"), "{raw}");
    assert_eq!(send(&env, Method::DELETE, &format!("{url}/99999"), &u.write(), "").await.status, StatusCode::NOT_FOUND);
    assert_eq!(send(&env, Method::DELETE, &format!("{url}/x"), &u.write(), "").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn sending_delivers_locally_and_files_the_copy_in_sent_items() {
    let env = enabled().await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let j = post(&env, &u, MSGS, &json!({
        "subject": "Lunch",
        "body": { "contentType": "html", "content": "<p>At <i>noon</i>?</p>" },
        "toRecipients": rcpt("bob@example.com"),
        "bccRecipients": rcpt("hidden@example.net"),
    }))
    .await
    .json();
    let id = j["id"].as_str().unwrap().to_owned();
    // CSRF is required to send.
    assert_eq!(send(&env, Method::POST, &format!("{MSGS}/{id}/send"), &u.get(), "").await.status, StatusCode::FORBIDDEN);
    let r = send(&env, Method::POST, &format!("{MSGS}/{id}/send"), &u.write(), "").await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert!(r.body.is_empty());
    // Bob has it, without the Bcc.
    let inbox = items(&env, "bob@example.com", FolderRole::Inbox).await;
    assert_eq!(inbox.len(), 1);
    assert_eq!((inbox[0].subject.as_str(), inbox[0].from_addr.as_str()), ("Lunch", "alice@example.com"));
    let delivered = mime(&env, &inbox[0]).await;
    assert!(header(&delivered, "Bcc").is_none() && !delivered.contains("hidden@example.net"), "{delivered}");
    let parsed = mail_parser::MessageParser::default().parse(delivered.as_bytes()).unwrap();
    assert_eq!(parsed.body_html(0).as_deref(), Some("<p>At <i>noon</i>?</p>"));
    assert_eq!(parsed.body_text(0).as_deref(), Some("At noon?"), "a plain-text alternative");
    // Alice's Sent Items has the same message (same Message-ID), read, with the Bcc; Drafts is empty.
    let sent = items(&env, "alice@example.com", FolderRole::SentItems).await;
    assert_eq!(sent.len(), 1);
    assert!(sent[0].flags.contains(Flags::SEEN) && !sent[0].flags.contains(Flags::DRAFT));
    assert_eq!(sent[0].message_id, inbox[0].message_id);
    assert!(sent[0].message_id.is_some());
    assert!(header(&mime(&env, &sent[0]).await, "Bcc").is_some_and(|b| b.contains("hidden@example.net")));
    assert!(items(&env, "alice@example.com", FolderRole::Drafts).await.is_empty());
    // The draft is gone: a second send finds nothing.
    assert_eq!(send(&env, Method::POST, &format!("{MSGS}/{id}/send"), &u.write(), "").await.status, StatusCode::NOT_FOUND);

    // Not a draft: nothing to send.
    let r = send(&env, Method::POST, &format!("{MSGS}/{}/send", sent[0].id), &u.write(), "").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // No recipients.
    let empty = post(&env, &u, MSGS, &json!({ "subject": "nobody" })).await.json();
    let r = send(&env, Method::POST, &format!("{MSGS}/{}/send", empty["id"].as_str().unwrap()), &u.write(), "").await;
    assert_eq!((r.status, r.json()["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("ErrorInvalidRecipients")));
    assert_eq!(items(&env, "alice@example.com", FolderRole::Drafts).await.len(), 1, "a refused draft stays");

    // sendMail: no draft; saveToSentItems false leaves no copy; attachments come along.
    let r = post(&env, &u, "/mail/api/v1/me/sendMail", &json!({
        "message": {
            "subject": "Direct",
            "body": { "contentType": "text", "content": "hi" },
            "toRecipients": rcpt("bob@example.com"),
            "attachments": [{ "@odata.type": "#microsoft.graph.fileAttachment", "name": "n.txt", "contentType": "text/plain", "contentBytes": "bm90ZQ==" }],
        },
        "saveToSentItems": false,
    }))
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let inbox = items(&env, "bob@example.com", FolderRole::Inbox).await;
    let direct = inbox.iter().find(|i| i.subject == "Direct").unwrap();
    assert!(mime(&env, direct).await.contains("n.txt"));
    assert_eq!(items(&env, "alice@example.com", FolderRole::SentItems).await.len(), 1);
    let r = post(&env, &u, "/mail/api/v1/me/sendMail", &json!({ "message": { "subject": "x", "toRecipients": rcpt("bob@example.com") } })).await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    assert_eq!(items(&env, "alice@example.com", FolderRole::SentItems).await.len(), 2, "saveToSentItems defaults to true");
    for bad in [json!({}), json!({ "message": "x" }), json!({ "message": {}, "saveToSentItems": "yes" })] {
        assert_eq!(post(&env, &u, "/mail/api/v1/me/sendMail", &bad).await.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    assert_eq!(send(&env, Method::POST, "/mail/api/v1/me/sendMail", &u.get(), "{}").await.status, StatusCode::FORBIDDEN);
}

const ORIGINAL: &str = "From: \"Carol Sender\" <carol@example.net>\r\nTo: Alice Example <alice@example.com>, dan@example.net\r\n\
Cc: Erin <erin@example.net>\r\nSubject: Quarterly report\r\nDate: Mon, 15 Jan 2029 08:04:00 +0000\r\n\
Message-ID: <orig-1@example.net>\r\nReferences: <root-0@example.net>\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
<html><head><style>p{color:red}</style></head><body><p>Numbers attached.</p></body></html>\r\n\
--b\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=\"q4.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQ=\r\n--b--\r\n";

#[tokio::test]
async fn answers_quote_the_original_and_thread_like_outlook() {
    let env = enabled().await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let orig = deliver(&env, "alice@example.com", FolderRole::Inbox, ORIGINAL.as_bytes(), Flags::default(), 1).await;
    let base = format!("{MSGS}/{}", orig.id);

    // Reply: to the sender, RE:, threaded, the comment above Outlook's header block and the original.
    let r = post(&env, &u, &format!("{base}/createReply"), &json!({ "comment": "Thanks <Carol>!" })).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let j = r.json();
    assert_eq!((j["subject"].as_str(), j["isDraft"].as_bool()), (Some("RE: Quarterly report"), Some(true)));
    let to: Vec<&str> = j["toRecipients"].as_array().unwrap().iter().map(|r| r["emailAddress"]["address"].as_str().unwrap()).collect();
    assert_eq!(to, ["carol@example.net"]);
    assert!(j["ccRecipients"].as_array().unwrap().is_empty());
    assert!(!j["hasAttachments"].as_bool().unwrap(), "a reply leaves the attachments out");
    let html = j["body"]["content"].as_str().unwrap();
    for part in ["Thanks &lt;Carol&gt;!", "<b>From:</b> Carol Sender &lt;carol@example.net&gt;", "<b>Sent:</b> Monday, January 15, 2029 8:04 AM", "<b>To:</b> Alice Example &lt;alice@example.com&gt;; dan@example.net", "<b>Cc:</b> Erin &lt;erin@example.net&gt;", "<b>Subject:</b> Quarterly report", "Numbers attached."] {
        assert!(html.contains(part), "{part} in {html}");
    }
    assert!(html.find("Thanks").unwrap() < html.find("<b>From:</b>").unwrap() && html.find("<b>From:</b>").unwrap() < html.find("Numbers").unwrap());
    let draft = env.store.item(orig.account_id, j["id"].as_str().unwrap().parse().unwrap()).await.unwrap();
    let raw = mime(&env, &draft).await;
    let stored = mail_parser::MessageParser::default().parse(raw.as_bytes()).unwrap().body_html(0).unwrap().into_owned();
    assert!(stored.contains("<div id=\"divRplyFwdMsg\" dir=\"ltr\">") && stored.contains("<hr style=\"display:inline-block;width:98%\""), "Outlook's separator is stored: {stored}");
    assert_eq!(header(&raw, "In-Reply-To"), Some("<orig-1@example.net>"));
    assert_eq!(header(&raw, "References"), Some("<root-0@example.net> <orig-1@example.net>"));
    assert!(raw.contains("From: Carol Sender <carol@example.net>"), "text alternative carries the header block: {raw}");

    // Reply all: everyone but the user; overrides from `message`.
    let j = post(&env, &u, &format!("{base}/createReplyAll"), &json!({ "message": { "importance": "low" } })).await.json();
    let addrs = |k: &str| -> Vec<String> { j[k].as_array().unwrap().iter().map(|r| r["emailAddress"]["address"].as_str().unwrap().to_owned()).collect() };
    assert_eq!(addrs("toRecipients"), ["carol@example.net"]);
    assert_eq!(addrs("ccRecipients"), ["dan@example.net", "erin@example.net"]);
    assert_eq!(j["importance"], "low");

    // Forward: FW:, no recipients, the attachments, no In-Reply-To.
    let j = post(&env, &u, &format!("{base}/createForward"), &json!({})).await.json();
    assert_eq!(j["subject"], "FW: Quarterly report");
    assert!(j["toRecipients"].as_array().unwrap().is_empty());
    assert_eq!(j["attachments"][0]["name"], "q4.pdf");
    let fwd = env.store.item(orig.account_id, j["id"].as_str().unwrap().parse().unwrap()).await.unwrap();
    let raw = mime(&env, &fwd).await;
    assert!(header(&raw, "In-Reply-To").is_none());
    assert_eq!(header(&raw, "References"), Some("<root-0@example.net> <orig-1@example.net>"));
    // A body-less request works too, and answering needs the CSRF token.
    assert_eq!(send(&env, Method::POST, &format!("{base}/createForward"), &u.write(), "").await.status, StatusCode::CREATED);
    assert_eq!(send(&env, Method::POST, &format!("{base}/createReply"), &u.get(), "").await.status, StatusCode::FORBIDDEN);
    assert_eq!(send(&env, Method::GET, &format!("{base}/createReply"), &u.get(), "").await.status, StatusCode::METHOD_NOT_ALLOWED);

    // Sending the reply marks the original as answered.
    let r = send(&env, Method::POST, &format!("{MSGS}/{}/send", draft.id), &u.write(), r#"{"saveToSentItems":true}"#).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let now = env.store.item(orig.account_id, orig.id).await.unwrap();
    assert!(now.flags.contains(Flags::ANSWERED));
    assert_eq!(env.store.last_verb(orig.account_id, orig.id).await.unwrap().map(|v| v.0), Some(ex_store::last_verb::VERB_REPLY));
    let sent = items(&env, "alice@example.com", FolderRole::SentItems).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].subject, "RE: Quarterly report");
    assert!(header(&mime(&env, &sent[0]).await, "In-Reply-To") == Some("<orig-1@example.net>"));

    // Another account cannot answer Alice's message.
    let b = login(&env, "bob@example.com", "bob-pw").await;
    assert_eq!(post(&env, &b, &format!("{base}/createReply"), &json!({})).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn people_search_finds_directory_entries_and_recent_recipients() {
    let env = enabled().await;
    env.store.create_account("bobby@example.com", "Bobby Tables", None).await.unwrap();
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let r = send(&env, Method::GET, "/mail/api/v1/me/people?$search=bob", &u.get(), "").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let names = |j: &Value| -> Vec<String> { j["value"].as_array().unwrap().iter().map(|p| p["displayName"].as_str().unwrap().to_owned()).collect() };
    let j = r.json();
    assert_eq!(names(&j), ["Bob Example", "Bobby Tables"]);
    assert_eq!(j["value"][0]["scoredEmailAddresses"][0]["address"], "bob@example.com");
    assert_eq!(j["value"][0]["personType"]["subclass"], "OrganizationUser");
    // By a word of the name, by address, quoted; bounded by $top.
    assert_eq!(names(&send(&env, Method::GET, "/mail/api/v1/me/people?$search=%22tables%22", &u.get(), "").await.json()), ["Bobby Tables"]);
    assert_eq!(names(&send(&env, Method::GET, "/mail/api/v1/me/people?$search=bobby%40", &u.get(), "").await.json()), ["Bobby Tables"]);
    assert_eq!(names(&send(&env, Method::GET, "/mail/api/v1/me/people?$search=bob&$top=1", &u.get(), "").await.json()).len(), 1);
    assert_eq!(send(&env, Method::GET, "/mail/api/v1/me/people?$top=0", &u.get(), "").await.status, StatusCode::BAD_REQUEST);
    // Nothing searched: everyone (contacts, recent recipients, directory); a recent recipient moves to the front, once.
    let j = send(&env, Method::GET, "/mail/api/v1/me/people", &u.get(), "").await.json();
    assert_eq!(names(&j), ["Alice Example", "Bob Example", "Bobby Tables"]);
    let r = post(&env, &u, "/mail/api/v1/me/sendMail", &json!({ "message": { "subject": "x", "toRecipients": rcpt("bob@example.com") } })).await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    let j = send(&env, Method::GET, "/mail/api/v1/me/people", &u.get(), "").await.json();
    assert_eq!(names(&j), ["Bob Example", "Alice Example", "Bobby Tables"]);
    assert_eq!(j["value"][0]["personType"]["subclass"], "ImplicitContact");
    // A personal contact comes before both.
    let r = post(&env, &u, "/mail/api/v1/me/contacts", &json!({ "givenName": "Bob", "surname": "Contact", "emailAddresses": [{ "address": "bob.c@example.net", "name": "Bob Contact" }] })).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let j = send(&env, Method::GET, "/mail/api/v1/me/people?$search=bob", &u.get(), "").await.json();
    assert_eq!(j["value"][0]["personType"]["subclass"], "PersonalContact");
    assert_eq!(&names(&j)[1..], ["Bob Example", "Bobby Tables"]);
    // A session is needed.
    assert_eq!(send(&env, Method::GET, "/mail/api/v1/me/people?$search=bob", &[], "").await.status, StatusCode::UNAUTHORIZED);
}

// ------------------------------------------------------------------------------------------ send options

#[tokio::test]
async fn sensitivity_and_receipts_are_kept_and_sent_as_exchange_writes_them() {
    let env = enabled().await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let j = post(&env, &u, MSGS, &json!({
        "subject": "Options",
        "body": { "contentType": "text", "content": "x" },
        "toRecipients": rcpt("bob@example.com"),
        "sensitivity": "private",
        "isReadReceiptRequested": true,
    }))
    .await
    .json();
    let id = j["id"].as_str().unwrap().to_owned();
    assert_eq!((j["sensitivity"].as_str(), j["isReadReceiptRequested"].as_bool(), j["isDeliveryReceiptRequested"].as_bool()), (Some("private"), Some(true), Some(false)));
    // A later autosave of the body keeps them; a PATCH changes one at a time.
    let r = send(&env, Method::PATCH, &format!("{MSGS}/{id}"), &u.write(), &json!({ "body": { "contentType": "text", "content": "y" }, "isDeliveryReceiptRequested": true }).to_string()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!((j["sensitivity"].as_str(), j["isReadReceiptRequested"].as_bool(), j["isDeliveryReceiptRequested"].as_bool()), (Some("private"), Some(true), Some(true)));
    let r = send(&env, Method::PATCH, &format!("{MSGS}/{id}"), &u.write(), &json!({ "sensitivity": "bogus" }).to_string()).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = send(&env, Method::POST, &format!("{MSGS}/{id}/send"), &u.write(), "").await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let inbox = items(&env, "bob@example.com", FolderRole::Inbox).await;
    let delivered = mime(&env, &inbox[0]).await;
    assert_eq!(header(&delivered, "Sensitivity"), Some("private"), "{delivered}");
    assert!(header(&delivered, "Disposition-Notification-To").is_some_and(|v| v.contains("alice@example.com")), "{delivered}");
    assert!(header(&delivered, "Return-Receipt-To").is_some_and(|v| v.contains("alice@example.com")), "{delivered}");
    // What Bob's copy asks of him is pending, as for any message with `Disposition-Notification-To`.
    assert!(inbox[0].flags.contains(Flags::READ_RECEIPT_PENDING));
    let sent = items(&env, "alice@example.com", FolderRole::SentItems).await;
    assert!(header(&mime(&env, &sent[0]).await, "Sensitivity").is_some());
}

#[tokio::test]
async fn a_scheduled_message_waits_in_the_outbox_until_its_time() {
    let env = enabled().await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let at = chrono::Utc::now() + chrono::Duration::hours(1);
    let j = post(&env, &u, MSGS, &json!({
        "subject": "Later",
        "body": { "contentType": "text", "content": "x" },
        "toRecipients": rcpt("bob@example.com"),
        "deferredSendTime": at.to_rfc3339(),
    }))
    .await
    .json();
    assert!(j["deferredSendTime"].as_str().is_some(), "{j}");
    let id = j["id"].as_str().unwrap().to_owned();
    let r = send(&env, Method::POST, &format!("{MSGS}/{id}/send"), &u.write(), "").await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert!(items(&env, "bob@example.com", FolderRole::Inbox).await.is_empty());
    assert!(items(&env, "alice@example.com", FolderRole::Drafts).await.is_empty());
    assert_eq!(items(&env, "alice@example.com", FolderRole::Outbox).await.len(), 1);
    // Not yet.
    assert_eq!(ex_smtp::deferred::send_due(&env.state, chrono::Utc::now()).await, 0);
    assert!(items(&env, "bob@example.com", FolderRole::Inbox).await.is_empty());
    // Its time: delivered, filed in Sent Items, gone from the Outbox.
    assert_eq!(ex_smtp::deferred::send_due(&env.state, at + chrono::Duration::minutes(1)).await, 1);
    let inbox = items(&env, "bob@example.com", FolderRole::Inbox).await;
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].subject, "Later");
    assert!(items(&env, "alice@example.com", FolderRole::Outbox).await.is_empty());
    assert_eq!(items(&env, "alice@example.com", FolderRole::SentItems).await.len(), 1);
    assert_eq!(ex_smtp::deferred::send_due(&env.state, at + chrono::Duration::hours(2)).await, 0);
}

#[tokio::test]
async fn a_scheduled_reply_marks_the_original_when_it_goes_out_and_honours_save_to_sent_items() {
    let env = enabled().await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let orig = deliver(&env, "alice@example.com", FolderRole::Inbox, ORIGINAL.as_bytes(), Flags::default(), 1).await;
    let at = chrono::Utc::now() + chrono::Duration::hours(1);
    let j = post(&env, &u, &format!("{MSGS}/{}/createReply", orig.id), &json!({})).await.json();
    let id = j["id"].as_str().unwrap().to_owned();
    let r = send(&env, Method::PATCH, &format!("{MSGS}/{id}"), &u.write(), &json!({ "deferredSendTime": at.to_rfc3339() }).to_string()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = send(&env, Method::POST, &format!("{MSGS}/{id}/send"), &u.write(), r#"{"saveToSentItems":false}"#).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    // Scheduled, not sent: the original is not answered yet.
    assert!(!env.store.item(orig.account_id, orig.id).await.unwrap().flags.contains(Flags::ANSWERED));
    assert_eq!(ex_smtp::deferred::send_due(&env.state, at + chrono::Duration::minutes(1)).await, 1);
    assert!(env.store.item(orig.account_id, orig.id).await.unwrap().flags.contains(Flags::ANSWERED));
    assert_eq!(env.store.last_verb(orig.account_id, orig.id).await.unwrap().map(|v| v.0), Some(ex_store::last_verb::VERB_REPLY));
    assert!(items(&env, "alice@example.com", FolderRole::SentItems).await.is_empty(), "saveToSentItems false");
}

#[tokio::test]
async fn a_past_or_cleared_deferred_time_sends_now() {
    let env = enabled().await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let j = post(&env, &u, MSGS, &json!({
        "subject": "Now", "body": { "contentType": "text", "content": "x" }, "toRecipients": rcpt("bob@example.com"),
        "deferredSendTime": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
    }))
    .await
    .json();
    let id = j["id"].as_str().unwrap().to_owned();
    let r = send(&env, Method::PATCH, &format!("{MSGS}/{id}"), &u.write(), &json!({ "deferredSendTime": null }).to_string()).await;
    assert!(r.json()["deferredSendTime"].is_null(), "{}", r.text());
    assert_eq!(send(&env, Method::POST, &format!("{MSGS}/{id}/send"), &u.write(), "").await.status, StatusCode::ACCEPTED);
    assert_eq!(items(&env, "bob@example.com", FolderRole::Inbox).await.len(), 1);
}

// --------------------------------------------------------------------------------------- read receipts

const ASKS: &[u8] = b"From: Bob <bob@example.com>\r\nTo: alice@example.com\r\nSubject: Please confirm\r\nDisposition-Notification-To: bob@example.com\r\nMessage-ID: <rr1@example.com>\r\nDate: Mon, 7 Dec 2026 10:00:00 +0000\r\n\r\nhi\r\n";


#[tokio::test]
async fn a_read_receipt_is_asked_for_sent_or_refused() {
    let env = enabled().await;
    let watcher = tokio::spawn(ex_smtp::receipts::watch(env.state.clone()));
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let m = deliver(&env, "alice@example.com", FolderRole::Inbox, ASKS, Flags(0).with(Flags::READ_RECEIPT_PENDING), 1).await;
    let uri = format!("{MSGS}/{}", m.id);
    assert_eq!(send(&env, Method::GET, &uri, &u.get(), "").await.json()["readReceiptPending"], json!(true));
    // Default option: ask. Reading does not send.
    let r = send(&env, Method::PATCH, &uri, &u.write(), &json!({ "isRead": true }).to_string()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert!(items(&env, "bob@example.com", FolderRole::Inbox).await.is_empty());
    assert_eq!(send(&env, Method::GET, &uri, &u.get(), "").await.json()["readReceiptPending"], json!(true));
    // Send.
    let r = send(&env, Method::POST, &format!("{uri}/sendReadReceipt"), &u.write(), &json!({ "send": true }).to_string()).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    assert_eq!(send(&env, Method::GET, &uri, &u.get(), "").await.json()["readReceiptPending"], json!(false));
    let bob = items(&env, "bob@example.com", FolderRole::Inbox).await;
    assert_eq!(bob.len(), 1, "one receipt in Bob's Inbox");
    assert_eq!(bob[0].item_class, "REPORT.IPM.Note.IPNRN");

    // Don't send: cleared, nothing goes out.
    let m2 = deliver(&env, "alice@example.com", FolderRole::Inbox, &String::from_utf8_lossy(ASKS).replace("rr1@", "rr2@").into_bytes(), Flags(0).with(Flags::READ_RECEIPT_PENDING), 2).await;
    let uri2 = format!("{MSGS}/{}", m2.id);
    send(&env, Method::PATCH, &uri2, &u.write(), &json!({ "isRead": true }).to_string()).await;
    let r = send(&env, Method::POST, &format!("{uri2}/sendReadReceipt"), &u.write(), &json!({ "send": false }).to_string()).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert_eq!(items(&env, "bob@example.com", FolderRole::Inbox).await.len(), 1);
    assert_eq!(send(&env, Method::GET, &uri2, &u.get(), "").await.json()["readReceiptPending"], json!(false));

    // Never: the read mark clears it. Always: the read mark sends it.
    let set = |v: &'static str| json!({ "readReceipts": v }).to_string();
    let r = send(&env, Method::PATCH, "/mail/api/v1/me/settings/messageHandling", &u.write(), &set("never")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["readReceipts"], "never");
    let m3 = deliver(&env, "alice@example.com", FolderRole::Inbox, &String::from_utf8_lossy(ASKS).replace("rr1@", "rr3@").into_bytes(), Flags(0).with(Flags::READ_RECEIPT_PENDING), 3).await;
    let uri3 = format!("{MSGS}/{}", m3.id);
    let j = send(&env, Method::PATCH, &uri3, &u.write(), &json!({ "isRead": true }).to_string()).await;
    assert_eq!(j.status, StatusCode::OK);
    assert_eq!(send(&env, Method::GET, &uri3, &u.get(), "").await.json()["readReceiptPending"], json!(false));
    send(&env, Method::PATCH, "/mail/api/v1/me/settings/messageHandling", &u.write(), &set("always")).await;
    let m4 = deliver(&env, "alice@example.com", FolderRole::Inbox, &String::from_utf8_lossy(ASKS).replace("rr1@", "rr4@").into_bytes(), Flags(0).with(Flags::READ_RECEIPT_PENDING), 4).await;
    send(&env, Method::PATCH, &format!("{MSGS}/{}", m4.id), &u.write(), &json!({ "isRead": true }).to_string()).await;
    for _ in 0..20 {
        if items(&env, "bob@example.com", FolderRole::Inbox).await.len() == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(items(&env, "bob@example.com", FolderRole::Inbox).await.len(), 2);
    watcher.abort();
}

/// A hold keeps what is sent without a copy in Recoverable Items\Purges; a sent draft that has its copy leaves nothing there.
#[tokio::test]
async fn a_hold_keeps_only_what_has_no_copy() {
    let env = enabled().await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let alice = env.store.account_by_address("alice@example.com").await.unwrap().unwrap().id;
    env.store.set_attr(alice, ex_store::quota::attrs::LITIGATION_HOLD, "true", ex_store::Source::Local).await.unwrap();
    let rcpt = rcpt("bob@example.com");
    let purged = || async {
        let kept = env.store.dumpster_items(alice, ex_store::DumpsterFolder::Purges).await.unwrap();
        kept.iter().map(|i| i.item.subject.clone()).collect::<Vec<_>>()
    };
    let draft = post(&env, &u, MSGS, &json!({ "subject": "Saved", "toRecipients": rcpt })).await.json();
    let r = send(&env, Method::POST, &format!("{MSGS}/{}/send", draft["id"].as_str().unwrap()), &u.write(), "").await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert!(purged().await.is_empty(), "{:?}", purged().await);
    let body = json!({ "message": { "subject": "Unsaved", "toRecipients": rcpt }, "saveToSentItems": false });
    let r = post(&env, &u, "/mail/api/v1/me/sendMail", &body).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert_eq!(purged().await, ["Unsaved"]);
}
