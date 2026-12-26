//! Searching and organizing mail through the web mail API: `$search` with KQL-lite, folder create / rename / move /
//! delete, mark all as read, empty, Archive, attachment previews in the list, and the time zone of an answer's quote.

use crate::common;

use axum::http::{Method, StatusCode};
use common::*;
use ex_store::{Flags, FolderRole};
use serde_json::{Value, json};

const FOLDERS: &str = "/mail/api/v1/me/mailFolders";
const MSGS: &str = "/mail/api/v1/me/messages";

fn mail(from: &str, to: &str, subject: &str, body: &str) -> Vec<u8> {
    format!("From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nMessage-ID: <{}@example.net>\r\n\r\n{body}\r\n", subject.replace(' ', ".")).into_bytes()
}

const WITH_ATTACHMENT: &str = "From: Dana <dana@example.net>\r\nTo: alice@example.com\r\nSubject: Slides for review\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nSee attached.\r\n\
--b\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=\"deck.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQ=\r\n\
--b\r\nContent-Type: text/csv\r\nContent-Disposition: attachment; filename=\"numbers.csv\"\r\n\r\na,b\r\n--b--\r\n";

fn subjects(v: &Value) -> Vec<String> {
    v["value"].as_array().unwrap().iter().map(|m| m["subject"].as_str().unwrap().to_owned()).collect()
}

async fn search(env: &Env, u: &User, path: &str, q: &str) -> Value {
    let q = q.replace('%', "%25").replace(' ', "%20").replace('"', "%22").replace(':', "%3A").replace('>', "%3E").replace('<', "%3C").replace('=', "%3D");
    let r = send(env, Method::GET, &format!("{path}?$search=%22{q}%22"), &u.get(), "").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()
}

async fn seed(env: &Env) {
    let a = "alice@example.com";
    deliver(env, a, FolderRole::Inbox, &mail("Carol Sender <carol@example.net>", a, "Budget plan", "The numbers for the zebra project."), Flags::default(), 1).await;
    deliver(env, a, FolderRole::Inbox, &mail("Dan <dan@example.net>", a, "Lunch", "Pizza on Friday? Budget is fine."), Flags::default(), 2).await;
    deliver(env, a, FolderRole::SentItems, &mail("Alice Example <alice@example.com>", "Carol Sender <carol@example.net>", "Re: Budget plan", "Agreed."), Flags::SEEN, 3).await;
    deliver(env, a, FolderRole::Inbox, WITH_ATTACHMENT.as_bytes(), Flags::default(), 4).await;
    // Bob's mail must never show up in Alice's results.
    deliver(env, "bob@example.com", FolderRole::Inbox, &mail("Carol Sender <carol@example.net>", "bob@example.com", "Budget plan for Bob", "zebra"), Flags::default(), 5).await;
}

#[tokio::test]
async fn search_finds_by_text_and_kql_fields() {
    let env = enabled().await;
    seed(&env).await;
    let u = login(&env, "alice@example.com", "alice-pw").await;

    // Free text over subject and body, every folder, newest first; another mailbox is never searched.
    assert_eq!(subjects(&search(&env, &u, MSGS, "budget").await), ["Re: Budget plan", "Lunch", "Budget plan"]);
    assert_eq!(subjects(&search(&env, &u, MSGS, "zebra").await), ["Budget plan"], "body text");
    assert_eq!(subjects(&search(&env, &u, MSGS, "zeb").await), ["Budget plan"], "a word matches the start of a word");
    assert!(subjects(&search(&env, &u, MSGS, "ebra").await).is_empty());
    assert_eq!(subjects(&search(&env, &u, MSGS, "deck").await), ["Slides for review"], "attachment names");
    assert_eq!(subjects(&search(&env, &u, MSGS, "\"budget plan\"").await), ["Re: Budget plan", "Budget plan"], "a phrase");

    // KQL fields.
    assert_eq!(subjects(&search(&env, &u, MSGS, "from:carol").await), ["Budget plan"]);
    assert_eq!(subjects(&search(&env, &u, MSGS, "to:carol").await), ["Re: Budget plan"]);
    assert_eq!(subjects(&search(&env, &u, MSGS, "subject:budget").await), ["Re: Budget plan", "Budget plan"]);
    assert_eq!(subjects(&search(&env, &u, MSGS, "budget from:dan").await), ["Lunch"]);
    assert_eq!(subjects(&search(&env, &u, MSGS, "hasattachments:yes").await), ["Slides for review"]);
    assert_eq!(subjects(&search(&env, &u, MSGS, "hasattachments:no subject:lunch").await), ["Lunch"]);
    // Received: the messages are a minute apart from 2027-01-15T08:00Z (common::chrono_at).
    assert_eq!(search(&env, &u, MSGS, "received>=2027-01-15").await["value"].as_array().unwrap().len(), 4);
    assert!(subjects(&search(&env, &u, MSGS, "received<2027-01-15").await).is_empty());

    // One folder (the folder's list with $search).
    assert_eq!(subjects(&search(&env, &u, &format!("{FOLDERS}/inbox/messages"), "budget").await), ["Lunch", "Budget plan"]);
    assert_eq!(subjects(&search(&env, &u, &format!("{FOLDERS}/sentitems/messages"), "budget").await), ["Re: Budget plan"]);

    // Paging.
    let r = send(&env, Method::GET, &format!("{MSGS}?$search=%22budget%22&$top=2"), &u.get(), "").await.json();
    assert_eq!(subjects(&r), ["Re: Budget plan", "Lunch"]);
    let next = r["@odata.nextLink"].as_str().unwrap().to_owned();
    let r = send(&env, Method::GET, &next, &u.get(), "").await.json();
    assert_eq!(subjects(&r), ["Budget plan"]);
    assert!(r.get("@odata.nextLink").is_none());

    // Bad input; nothing to search for is an empty list.
    assert_eq!(send(&env, Method::GET, MSGS, &u.get(), "").await.status, StatusCode::BAD_REQUEST);
    let long = "x".repeat(300);
    assert_eq!(send(&env, Method::GET, &format!("{MSGS}?$search={long}"), &u.get(), "").await.status, StatusCode::BAD_REQUEST);
    assert!(subjects(&search(&env, &u, MSGS, "  ").await).is_empty());
    assert_eq!(send(&env, Method::GET, &format!("{FOLDERS}/999999/messages?$search=x"), &u.get(), "").await.status, StatusCode::NOT_FOUND);
    // A session is required.
    assert_eq!(send(&env, Method::GET, &format!("{MSGS}?$search=budget"), &[], "").await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn search_uses_the_full_text_index_when_it_is_on() {
    let env = enabled().await;
    ex_eas::enable_search_index(&env.store).await.unwrap();
    seed(&env).await;
    while env.store.index_pending(0, 1000).await.unwrap().1.is_some() {}
    let u = login(&env, "alice@example.com", "alice-pw").await;
    assert_eq!(subjects(&search(&env, &u, MSGS, "zebra").await), ["Budget plan"]);
    assert_eq!(subjects(&search(&env, &u, MSGS, "budget from:dan").await), ["Lunch"]);
    assert_eq!(subjects(&search(&env, &u, MSGS, "deck").await), ["Slides for review"]);
}

#[tokio::test]
async fn the_list_carries_attachment_previews() {
    let env = enabled().await;
    seed(&env).await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let r = send(&env, Method::GET, &format!("{FOLDERS}/inbox/messages"), &u.get(), "").await.json();
    let m = r["value"].as_array().unwrap().iter().find(|m| m["subject"] == "Slides for review").unwrap().clone();
    assert_eq!(m["hasAttachments"], true);
    let p = m["attachmentPreviews"].as_array().unwrap();
    assert_eq!(p.len(), 2);
    assert_eq!((p[0]["name"].as_str(), p[0]["contentType"].as_str(), p[0]["size"].as_u64()), (Some("deck.pdf"), Some("application/pdf"), Some(8)));
    assert_eq!(p[1]["name"], "numbers.csv");
    let plain = r["value"].as_array().unwrap().iter().find(|m| m["subject"] == "Lunch").unwrap();
    assert!(plain["attachmentPreviews"].as_array().unwrap().is_empty());
}

async fn post(env: &Env, u: &User, path: &str, body: Value) -> Resp {
    send(env, Method::POST, path, &u.write(), &body.to_string()).await
}

async fn get(env: &Env, u: &User, path: &str) -> Value {
    send(env, Method::GET, path, &u.get(), "").await.json()
}

async fn folder_named(env: &Env, u: &User, parent: &str, name: &str) -> Option<Value> {
    let path = if parent.is_empty() { FOLDERS.to_owned() } else { format!("{FOLDERS}/{parent}/childFolders") };
    send(env, Method::GET, &path, &u.get(), "").await.json()["value"].as_array().unwrap().iter().find(|f| f["displayName"] == name).cloned()
}

#[tokio::test]
async fn folders_are_created_renamed_moved_and_deleted_like_outlook() {
    let env = enabled().await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let w = u.write();

    // Create at the top and below Inbox; CSRF required; names checked; siblings unique ignoring case.
    assert_eq!(send(&env, Method::POST, FOLDERS, &u.get(), &json!({ "displayName": "X" }).to_string()).await.status, StatusCode::FORBIDDEN);
    let r = post(&env, &u, FOLDERS, json!({ "displayName": "  Projects " })).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let projects = r.json();
    assert_eq!((projects["displayName"].as_str(), projects["wellKnownName"].is_null()), (Some("Projects"), true));
    let pid = projects["id"].as_str().unwrap().to_owned();
    assert_eq!(post(&env, &u, FOLDERS, json!({ "displayName": "projects" })).await.status, StatusCode::CONFLICT);
    for bad in [json!({}), json!({ "displayName": "  " }), json!({ "displayName": "a\u{1}b" }), json!({ "displayName": "n".repeat(257) })] {
        assert_eq!(post(&env, &u, FOLDERS, bad.clone()).await.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let r = post(&env, &u, &format!("{FOLDERS}/inbox/childFolders"), json!({ "displayName": "Receipts" })).await;
    assert_eq!(r.status, StatusCode::CREATED);
    let rid = r.json()["id"].as_str().unwrap().to_owned();
    assert!(folder_named(&env, &u, "inbox", "Receipts").await.is_some());
    assert_eq!(post(&env, &u, &format!("{FOLDERS}/999999/childFolders"), json!({ "displayName": "Y" })).await.status, StatusCode::NOT_FOUND);

    // Rename: a user folder only.
    let r = send(&env, Method::PATCH, &format!("{FOLDERS}/{pid}"), &w, &json!({ "displayName": "Clients" }).to_string()).await;
    assert_eq!((r.status, r.json()["displayName"].as_str().map(str::to_owned)), (StatusCode::OK, Some("Clients".to_owned())));
    for wk in ["inbox", "deleteditems", "sentitems"] {
        let r = send(&env, Method::PATCH, &format!("{FOLDERS}/{wk}"), &w, &json!({ "displayName": "Mine" }).to_string()).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{wk}");
    }
    let r = send(&env, Method::PATCH, &format!("{FOLDERS}/{rid}"), &w, &json!({ "displayName": "Clients" }).to_string()).await;
    assert_eq!(r.status, StatusCode::OK, "a different parent: no conflict");

    // Move: below another folder, not into itself, not a well-known folder, not onto a same-named sibling.
    let r = post(&env, &u, &format!("{FOLDERS}/{rid}/move"), json!({ "destinationId": pid })).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.json()["parentFolderId"], pid);
    assert_eq!(post(&env, &u, &format!("{FOLDERS}/{pid}/move"), json!({ "destinationId": rid })).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(post(&env, &u, &format!("{FOLDERS}/inbox/move"), json!({ "destinationId": pid })).await.status, StatusCode::FORBIDDEN);
    let dup = post(&env, &u, FOLDERS, json!({ "displayName": "Clients" })).await;
    assert_eq!(dup.status, StatusCode::CONFLICT);
    let r = post(&env, &u, &format!("{FOLDERS}/{rid}/move"), json!({ "destinationId": "msgfolderroot" })).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "Clients exists at the top");

    // Delete: into Deleted Items, then from there for good; well-known folders are protected.
    for wk in ["inbox", "drafts", "deleteditems", "junkemail"] {
        assert_eq!(send(&env, Method::DELETE, &format!("{FOLDERS}/{wk}"), &w, "").await.status, StatusCode::FORBIDDEN, "{wk}");
    }
    assert_eq!(send(&env, Method::DELETE, &format!("{FOLDERS}/{pid}"), &w, "").await.status, StatusCode::NO_CONTENT);
    let moved = folder_named(&env, &u, "deleteditems", "Clients").await.expect("in Deleted Items");
    assert_eq!(moved["childFolderCount"], 1, "with its subfolder");
    assert!(folder_named(&env, &u, "", "Clients").await.is_none());
    assert_eq!(send(&env, Method::DELETE, &format!("{FOLDERS}/{pid}"), &w, "").await.status, StatusCode::NO_CONTENT);
    assert!(folder_named(&env, &u, "deleteditems", "Clients").await.is_none());
    assert_eq!(send(&env, Method::GET, &format!("{FOLDERS}/{pid}"), &u.get(), "").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn one_account_cannot_change_anothers_folders() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    let r = send(&env, Method::POST, FOLDERS, &alice.write(), &json!({ "displayName": "Private" }).to_string()).await;
    let id = r.json()["id"].as_str().unwrap().to_owned();
    let bob_inbox = send(&env, Method::GET, &format!("{FOLDERS}/inbox"), &bob.get(), "").await.json()["id"].as_str().unwrap().to_owned();
    let w = bob.write();
    assert_eq!(send(&env, Method::PATCH, &format!("{FOLDERS}/{id}"), &w, &json!({ "displayName": "Mine" }).to_string()).await.status, StatusCode::NOT_FOUND);
    assert_eq!(send(&env, Method::DELETE, &format!("{FOLDERS}/{id}"), &w, "").await.status, StatusCode::NOT_FOUND);
    assert_eq!(send(&env, Method::POST, &format!("{FOLDERS}/{id}/childFolders"), &w, &json!({ "displayName": "In" }).to_string()).await.status, StatusCode::NOT_FOUND);
    assert_eq!(send(&env, Method::POST, &format!("{FOLDERS}/{id}/markAllAsRead"), &w, "").await.status, StatusCode::NOT_FOUND);
    assert_eq!(send(&env, Method::POST, &format!("{FOLDERS}/{id}/empty"), &w, "").await.status, StatusCode::NOT_FOUND);
    assert_eq!(send(&env, Method::GET, &format!("{FOLDERS}/{id}/messages?$search=x"), &bob.get(), "").await.status, StatusCode::NOT_FOUND);
    // Bob's own folder cannot be moved into Alice's.
    let r = send(&env, Method::POST, FOLDERS, &w, &json!({ "displayName": "Mine" }).to_string()).await;
    let mine = r.json()["id"].as_str().unwrap().to_owned();
    let r = send(&env, Method::POST, &format!("{FOLDERS}/{mine}/move"), &w, &json!({ "destinationId": id }).to_string()).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // Alice's folder is untouched.
    let a = send(&env, Method::GET, &format!("{FOLDERS}/{id}"), &alice.get(), "").await.json();
    assert_eq!((a["displayName"].as_str(), a["childFolderCount"].as_u64()), (Some("Private"), Some(0)));
    assert_ne!(bob_inbox, id);
}

#[tokio::test]
async fn mark_all_read_empty_and_archive() {
    let env = enabled().await;
    seed(&env).await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let w = u.write();
    assert_eq!(get(&env, &u, &format!("{FOLDERS}/inbox")).await["unreadItemCount"], 3);
    assert_eq!(send(&env, Method::POST, &format!("{FOLDERS}/inbox/markAllAsRead"), &w, "").await.status, StatusCode::NO_CONTENT);
    assert_eq!(get(&env, &u, &format!("{FOLDERS}/inbox")).await["unreadItemCount"], 0);

    // Archive: the folder does not exist yet in a new mailbox; the first archive makes it, visible in the tree.
    assert!(folder_named(&env, &u, "", "Archive").await.is_none());
    let list = send(&env, Method::GET, &format!("{FOLDERS}/inbox/messages"), &u.get(), "").await.json();
    let first = list["value"][0]["id"].as_str().unwrap().to_owned();
    let r = send(&env, Method::POST, &format!("{MSGS}/{first}/move"), &w, &json!({ "destinationId": "archive" }).to_string()).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let archive = folder_named(&env, &u, "", "Archive").await.expect("Archive made");
    assert_eq!((archive["wellKnownName"].as_str(), archive["totalItemCount"].as_u64()), (Some("archive"), Some(1)));
    let second = list["value"][1]["id"].as_str().unwrap().to_owned();
    assert_eq!(send(&env, Method::POST, &format!("{MSGS}/{second}/move"), &w, &json!({ "destinationId": "archive" }).to_string()).await.status, StatusCode::CREATED);
    assert_eq!(folder_named(&env, &u, "", "Archive").await.unwrap()["totalItemCount"], 2);

    // Empty a normal folder: its items go to Deleted Items. Empty Deleted Items: gone for good, subfolders too.
    send(&env, Method::POST, &format!("{FOLDERS}/deleteditems/childFolders"), &w, &json!({ "displayName": "Old" }).to_string()).await;
    assert_eq!(send(&env, Method::POST, &format!("{FOLDERS}/inbox/empty"), &w, "").await.status, StatusCode::NO_CONTENT);
    assert_eq!(get(&env, &u, &format!("{FOLDERS}/inbox")).await["totalItemCount"], 0);
    let del = send(&env, Method::GET, &format!("{FOLDERS}/deleteditems"), &u.get(), "").await.json();
    assert_eq!((del["totalItemCount"].as_u64(), del["childFolderCount"].as_u64()), (Some(1), Some(1)));
    assert_eq!(send(&env, Method::POST, &format!("{FOLDERS}/deleteditems/empty"), &w, "").await.status, StatusCode::NO_CONTENT);
    let del = send(&env, Method::GET, &format!("{FOLDERS}/deleteditems"), &u.get(), "").await.json();
    assert_eq!((del["totalItemCount"].as_u64(), del["childFolderCount"].as_u64()), (Some(0), Some(0)));
    assert_eq!(send(&env, Method::GET, &format!("{FOLDERS}/inbox/empty"), &u.get(), "").await.status, StatusCode::METHOD_NOT_ALLOWED);
}

const ORIGINAL: &str = "From: Carol Sender <carol@example.net>\r\nTo: Alice Example <alice@example.com>\r\nSubject: Evening update\r\n\
Date: Mon, 14 Dec 2026 03:18:00 +0000\r\nMessage-ID: <eve-1@example.net>\r\n\r\nAll done.\r\n";

#[tokio::test]
async fn the_quote_header_is_in_the_users_time_zone() {
    let env = enabled().await;
    let orig = deliver(&env, "alice@example.com", FolderRole::Inbox, ORIGINAL.as_bytes(), Flags::default(), 1).await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    async fn answer(env: &Env, u: &User, id: i64, zone: Option<&str>, which: &str) -> String {
        {
            let pref = zone.map(|z| format!("outlook.timezone=\"{z}\""));
            let mut h: Vec<(&str, &str)> = u.write().to_vec();
            if let Some(p) = &pref {
                h.push(("prefer", p.as_str()));
            }
            let r = send(env, Method::POST, &format!("{MSGS}/{id}/{which}"), &h, "{}").await;
            assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
            r.json()["body"]["content"].as_str().unwrap().to_owned()
        }
    }
    let reply = |zone: Option<&'static str>, which: &'static str| answer(&env, &u, orig.id, zone, which);
    // 03:18 UTC on the 14th is 7:18 PM on Sunday the 13th in Los Angeles (IANA or Windows name).
    for z in ["America/Los_Angeles", "Pacific Standard Time"] {
        let html = reply(Some(z), "createReply").await;
        assert!(html.contains("<b>Sent:</b> Sunday, December 13, 2026 7:18 PM"), "{z}: {html}");
    }
    let html = reply(Some("Europe/Berlin"), "createForward").await;
    assert!(html.contains("<b>Sent:</b> Monday, December 14, 2026 4:18 AM"), "{html}");
    let html = reply(Some("W. Europe Standard Time"), "createReplyAll").await;
    assert!(html.contains("<b>Sent:</b> Monday, December 14, 2026 4:18 AM"), "{html}");
    // No preference or an unknown zone: UTC.
    assert!(reply(None, "createReply").await.contains("<b>Sent:</b> Monday, December 14, 2026 3:18 AM"));
    assert!(reply(Some("Mars/Olympus"), "createReply").await.contains("<b>Sent:</b> Monday, December 14, 2026 3:18 AM"));
}

#[tokio::test]
async fn search_unread_flagged_filters_and_file_search() {
    let env = enabled().await;
    let a = "alice@example.com";
    deliver(&env, a, FolderRole::Inbox, &mail("Carol <carol@example.net>", a, "Read one", "alpha"), Flags::SEEN, 1).await;
    deliver(&env, a, FolderRole::Inbox, &mail("Carol <carol@example.net>", a, "Unread one", "alpha"), Flags::default(), 2).await;
    deliver(&env, a, FolderRole::Inbox, &mail("Carol <carol@example.net>", a, "Flagged one", "alpha"), Flags(Flags::FLAGGED.0 | Flags::SEEN.0), 3).await;
    deliver(&env, a, FolderRole::Inbox, WITH_ATTACHMENT.as_bytes(), Flags::default(), 4).await;
    let u = login(&env, a, "alice-pw").await;
    assert_eq!(subjects(&search(&env, &u, MSGS, "alpha isread:no").await), ["Unread one"]);
    assert_eq!(subjects(&search(&env, &u, MSGS, "alpha isflagged:yes").await), ["Flagged one"]);
    assert_eq!(subjects(&search(&env, &u, MSGS, "alpha isread:yes isflagged:no").await), ["Read one"]);
    assert!(subjects(&search(&env, &u, MSGS, "alpha ismentioned:yes").await).is_empty());

    let files = |q: &str| {
        let q = q.replace(' ', "%20").replace(':', "%3A");
        let (env, u) = (&env, &u);
        async move {
            let r = send(env, Method::GET, &format!("/mail/api/v1/me/attachments?$search=%22{q}%22"), &u.get(), "").await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text());
            r.json()["value"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
        }
    };
    assert_eq!(files("deck").await, ["deck.pdf"]);
    assert_eq!(files("num").await, ["numbers.csv"]);
    assert!(files("alpha").await.is_empty(), "body words are not file names");
    assert_eq!(files("from:dana").await.len(), 2);
}

#[tokio::test]
async fn a_message_is_copied_and_downloaded_as_eml() {
    let env = enabled().await;
    seed(&env).await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let list = get(&env, &u, &format!("{FOLDERS}/inbox/messages")).await;
    let id = list["value"].as_array().unwrap().iter().find(|m| m["subject"] == "Lunch").unwrap()["id"].as_str().unwrap().to_owned();

    // Copy to a folder: a new message there, the original stays.
    let r = post(&env, &u, FOLDERS, json!({ "displayName": "Keep" })).await;
    let fid = r.json()["id"].as_str().unwrap().to_owned();
    let r = post(&env, &u, &format!("{MSGS}/{id}/copy"), json!({ "destinationId": fid })).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_ne!(r.json()["id"].as_str().unwrap(), id);
    assert_eq!(subjects(&get(&env, &u, &format!("{FOLDERS}/{fid}/messages")).await), ["Lunch"]);
    assert_eq!(subjects(&get(&env, &u, &format!("{FOLDERS}/inbox/messages")).await).iter().filter(|s| *s == "Lunch").count(), 1);
    assert_eq!(post(&env, &u, &format!("{MSGS}/{id}/copy"), json!({})).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(post(&env, &u, &format!("{MSGS}/{id}/copy"), json!({ "destinationId": "999999" })).await.status, StatusCode::BAD_REQUEST);

    // The .eml: the raw message, as an attachment named after the subject.
    let r = send(&env, Method::GET, &format!("{MSGS}/{id}/$value"), &u.get(), "").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.text().contains("Subject: Lunch"));
    assert_eq!(send(&env, Method::GET, &format!("{MSGS}/nope/$value"), &u.get(), "").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn search_cc_category_and_subfolder_scope() {
    let env = enabled().await;
    let a = "alice@example.com";
    let acct = env.store.account_by_address(a).await.unwrap().unwrap();
    let inbox = env.store.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap();
    let cc_mail = "From: Carol <carol@example.net>\r\nTo: alice@example.com\r\nCc: Dave Cc <dave@example.net>\r\nSubject: With cc\r\nMessage-ID: <cc1@example.net>\r\n\r\nomega\r\n";
    env.store.append_message(acct.id, inbox.id, cc_mail.as_bytes(), Flags::default(), &["Red category".to_owned()], Some(chrono_at(1))).await.unwrap();
    deliver(&env, a, FolderRole::Inbox, &mail("Dan <dan@example.net>", a, "Plain", "omega"), Flags::default(), 2).await;
    let u = login(&env, a, "alice-pw").await;
    assert_eq!(subjects(&search(&env, &u, MSGS, "omega cc:dave").await), ["With cc"]);
    assert!(subjects(&search(&env, &u, MSGS, "omega to:dave").await).is_empty(), "Cc is not To");
    assert_eq!(subjects(&search(&env, &u, MSGS, "omega category:\"red category\"").await), ["With cc"]);
    assert!(subjects(&search(&env, &u, MSGS, "omega category:red").await).is_empty(), "whole names");
    assert_eq!(subjects(&search(&env, &u, MSGS, "category:Red category").await).len(), 0, "an unquoted space ends the term");

    // Subfolders: the folder and the folders below it.
    let r = post(&env, &u, &format!("{FOLDERS}/inbox/childFolders"), json!({ "displayName": "Receipts" })).await;
    let rid = r.json()["id"].as_str().unwrap().to_owned();
    let list = get(&env, &u, &format!("{FOLDERS}/inbox/messages")).await;
    let plain = list["value"].as_array().unwrap().iter().find(|m| m["subject"] == "Plain").unwrap()["id"].as_str().unwrap().to_owned();
    assert_eq!(post(&env, &u, &format!("{MSGS}/{plain}/move"), json!({ "destinationId": rid })).await.status, StatusCode::CREATED);
    let inbox_only = send(&env, Method::GET, &format!("{FOLDERS}/inbox/messages?$search=%22omega%22"), &u.get(), "").await.json();
    assert_eq!(subjects(&inbox_only), ["With cc"]);
    let with_sub = send(&env, Method::GET, &format!("{FOLDERS}/inbox/messages?$search=%22omega%22&scope=subfolders"), &u.get(), "").await.json();
    assert_eq!(subjects(&with_sub), ["Plain", "With cc"]);
}
