//! Conversation view, categories and junk reports through the web mail API, cross-checked through EWS on the same
//! mailbox: the conversation list and threads (members across folders, Deleted Items left out), item categories (EWS
//! `Categories`), the master category list (EWS `GetUserConfiguration` `CategoryList` of the Calendar folder), Report
//! junk / Not junk (the junk e-mail lists OWA and EWS keep).

use crate::common;

use axum::http::{Method, StatusCode};
use base64::Engine as _;
use common::*;
use ex_store::{Flags, FolderRole};
use serde_json::{Value, json};

const NS: &str = "xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\" xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\"";

fn mail(from: &str, subject: &str, id: &str, reply_to: Option<&str>) -> Vec<u8> {
    let irt = reply_to.map(|r| format!("In-Reply-To: <{r}>\r\n")).unwrap_or_default();
    format!("From: {from}\r\nTo: alice@example.com\r\nSubject: {subject}\r\nMessage-ID: <{id}>\r\n{irt}\r\nBody of {id}\r\n").into_bytes()
}

async fn ews(env: &Env, xml: &str) -> String {
    let acct = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    ex_ews::run_operation(env.state.clone(), acct, "Exchange2016", xml.as_bytes()).await.unwrap_or_else(|f| panic!("{}: {}", f.code, f.message))
}

async fn get_json(env: &Env, u: &User, uri: &str) -> Value {
    let r = send(env, Method::GET, uri, &u.get(), "").await;
    assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.text());
    r.json()
}

fn ids(v: &Value) -> Vec<String> {
    v["value"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap().to_owned()).collect()
}

#[tokio::test]
async fn conversations_group_the_folder_and_thread_across_folders() {
    let env = enabled().await;
    let a = "alice@example.com";
    let first = deliver(&env, a, FolderRole::Inbox, &mail("Carol <carol@example.net>", "Project X", "p1@example.net", None), Flags::default(), 1).await;
    let sent = deliver(&env, a, FolderRole::SentItems, &mail("Alice Example <alice@example.com>", "Re: Project X", "p2@example.com", Some("p1@example.net")), Flags::SEEN, 2).await;
    let reply = deliver(&env, a, FolderRole::Inbox, &mail("Carol <carol@example.net>", "RE: Project X", "p3@example.net", Some("p2@example.com")), Flags::default(), 3).await;
    let other = deliver(&env, a, FolderRole::Inbox, &mail("Dan <dan@example.net>", "Lunch", "l1@example.net", None), Flags::SEEN, 4).await;
    let deleted = deliver(&env, a, FolderRole::DeletedItems, &mail("Carol <carol@example.net>", "Re: Project X", "p4@example.net", Some("p3@example.net")), Flags::SEEN, 5).await;
    let u = login(&env, a, "alice-pw").await;

    let check = |v: &Value| {
        let rows = v["value"].as_array().unwrap();
        assert_eq!(rows.len(), 2, "{v}");
        assert_eq!(v["@odata.count"], 2);
        // Newest delivery in the folder first.
        assert_eq!(rows[0]["message"]["id"], other.id.to_string());
        let px = &rows[1];
        assert_eq!(px["topic"], "Project X");
        assert_eq!(px["message"]["id"], reply.id.to_string(), "the newest message of the folder represents the row");
        assert_eq!(px["messageCount"], 2);
        assert_eq!(px["unreadCount"], 2);
        assert_eq!(px["globalMessageCount"], 3, "Sent Items counts, Deleted Items does not: {px}");
        assert_eq!(px["messageIds"], json!([reply.id.to_string(), first.id.to_string()]));
        assert_eq!(px["uniqueSenders"], json!(["Carol", "Alice Example"]));
        assert_eq!(px["id"], px["message"]["conversationId"]);
    };
    let v = get_json(&env, &u, "/mail/api/v1/me/mailFolders/inbox/conversations").await;
    check(&v);
    let conv = v["value"][1]["id"].as_str().unwrap().to_owned();

    // Paging.
    let p = get_json(&env, &u, "/mail/api/v1/me/mailFolders/inbox/conversations?$top=1").await;
    assert_eq!(p["value"].as_array().unwrap().len(), 1);
    assert!(p["@odata.nextLink"].as_str().unwrap().ends_with("$top=1&$skip=1"));

    // The thread: every folder but Deleted Items, newest first, with the reply chain.
    let t = get_json(&env, &u, &format!("/mail/api/v1/me/conversations/{conv}/messages")).await;
    assert_eq!(ids(&t), [reply.id.to_string(), sent.id.to_string(), first.id.to_string()]);
    assert_eq!(t["value"][1]["parentFolderId"], sent.folder_id.to_string());
    assert_eq!(t["value"][0]["internetMessageId"], "<p3@example.net>");
    assert_eq!(t["value"][0]["parentInternetMessageId"], "<p2@example.com>");
    assert_eq!(t["value"][2]["parentInternetMessageId"], Value::Null);
    // Read from Deleted Items, its message there belongs too.
    let t = get_json(&env, &u, &format!("/mail/api/v1/me/conversations/{conv}/messages?folderId=deleteditems")).await;
    assert_eq!(ids(&t)[0], deleted.id.to_string());
    assert_eq!(t["@odata.count"], 4);
    // Settings > Mail > Message List > Show deleted items: the client asks for Deleted Items to belong to the thread.
    let t = get_json(&env, &u, &format!("/mail/api/v1/me/conversations/{conv}/messages?includeDeleted=true")).await;
    assert!(ids(&t).contains(&deleted.id.to_string()) && t["@odata.count"] == 4, "{t}");
    let t = get_json(&env, &u, &format!("/mail/api/v1/me/conversations/{conv}/messages?$top=2")).await;
    assert_eq!(ids(&t).len(), 2);
    assert!(t["@odata.nextLink"].as_str().is_some());

    // Rows written before conversations were stored are grouped by their subject all the same.
    ex_store::fixture::clear_conversation_ids(&env.store).await.unwrap();
    check(&get_json(&env, &u, "/mail/api/v1/me/mailFolders/inbox/conversations").await);

    // Bad and foreign ids.
    for bad in ["xyz", "00000000000000000000000000000000"] {
        let r = send(&env, Method::GET, &format!("/mail/api/v1/me/conversations/{bad}/messages"), &u.get(), "").await;
        assert_eq!(r.status, StatusCode::NOT_FOUND);
    }
    let b = login(&env, "bob@example.com", "bob-pw").await;
    let r = send(&env, Method::GET, &format!("/mail/api/v1/me/conversations/{conv}/messages"), &b.get(), "").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "another mailbox's conversation");
    let r = send(&env, Method::GET, "/mail/api/v1/me/mailFolders/nope/conversations", &u.get(), "").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn categories_are_keywords_ews_reads_and_the_master_list_is_the_category_list_message() {
    let env = enabled().await;
    let a = "alice@example.com";
    let acct = env.store.account_by_address(a).await.unwrap().unwrap();
    let inbox = env.store.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap();
    // A protocol keyword (IMAP's $Forwarded) must survive a change of categories.
    let item = env.store.append_message(acct.id, inbox.id, &mail("Carol <carol@example.net>", "Tagged", "t1@example.net", None), Flags::default(), &["$Forwarded".to_owned()], None).await.unwrap();
    let u = login(&env, a, "alice-pw").await;
    let uri = format!("/mail/api/v1/me/messages/{}", item.id);

    let r = send(&env, Method::PATCH, &uri, &u.write(), &json!({ "categories": ["Red category", "Project", "project"] }).to_string()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["categories"], json!(["Red category", "Project"]));
    assert_eq!(get_json(&env, &u, &uri).await["categories"], json!(["Red category", "Project"]));
    let stored = env.store.item(acct.id, item.id).await.unwrap();
    assert!(stored.keywords.contains(&"$Forwarded".to_owned()), "{:?}", stored.keywords);
    // EWS GetItem shows them as Categories.
    let eid = ex_ews::EwsIds::new(&acct).item_of(&stored);
    let x = ews(&env, &format!("<m:GetItem {NS}><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI=\"item:Categories\"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id=\"{eid}\"/></m:ItemIds></m:GetItem>")).await;
    assert!(x.contains("<t:Categories><t:String>Red category</t:String><t:String>Project</t:String></t:Categories>"), "{x}");
    for bad in [json!({ "categories": "Red" }), json!({ "categories": ["a,b"] }), json!({ "categories": [""] }), json!({ "categories": ["$Junk"] })] {
        let r = send(&env, Method::PATCH, &uri, &u.write(), &bad.to_string()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    // Clearing keeps the protocol keyword.
    let r = send(&env, Method::PATCH, &uri, &u.write(), r#"{"categories":[]}"#).await;
    assert_eq!(r.json()["categories"], json!([]));
    assert_eq!(env.store.item(acct.id, item.id).await.unwrap().keywords, ["$Forwarded"]);

    // The master list: seeded with Exchange's six defaults.
    let mc = "/mail/api/v1/me/outlook/masterCategories";
    let v = get_json(&env, &u, mc).await;
    let names: Vec<&str> = v["value"].as_array().unwrap().iter().map(|c| c["displayName"].as_str().unwrap()).collect();
    assert_eq!(names, ["Red category", "Orange category", "Yellow category", "Green category", "Blue category", "Purple category"]);
    assert_eq!(v["value"][4]["color"], "preset7");
    let r = send(&env, Method::POST, mc, &u.write(), r#"{"displayName":"Project","color":"preset9"}"#).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_owned();
    let r = send(&env, Method::POST, mc, &u.write(), r#"{"displayName":"PROJECT","color":"preset1"}"#).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    for bad in [r#"{"displayName":"a,b"}"#, r#"{"displayName":"x","color":"preset25"}"#, r#"{"color":"preset1"}"#] {
        assert_eq!(send(&env, Method::POST, mc, &u.write(), bad).await.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let r = send(&env, Method::PATCH, &format!("{mc}/{id}"), &u.write(), r#"{"color":"preset3"}"#).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["color"], "preset3");
    assert_eq!(send(&env, Method::PATCH, &format!("{mc}/{id}"), &u.write(), r#"{"displayName":"New"}"#).await.status, StatusCode::BAD_REQUEST);

    // EWS reads the same list: the CategoryList configuration of the Calendar folder.
    let x = ews(&env, &format!("<m:GetUserConfiguration {NS}><m:UserConfigurationName Name=\"CategoryList\"><t:DistinguishedFolderId Id=\"calendar\"/></m:UserConfigurationName><m:UserConfigurationProperties>All</m:UserConfigurationProperties></m:GetUserConfiguration>")).await;
    let b64 = x.split("<t:XmlData>").nth(1).and_then(|s| s.split("</t:XmlData>").next()).unwrap_or_else(|| panic!("{x}"));
    let xml = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(b64.trim()).unwrap()).unwrap();
    assert!(xml.contains("name=\"Project\" color=\"3\""), "{xml}");
    assert!(xml.contains(&format!("guid=\"{{{}}}\"", id.to_uppercase())), "{xml}");

    assert_eq!(send(&env, Method::DELETE, &format!("{mc}/{id}"), &u.write(), "").await.status, StatusCode::NO_CONTENT);
    assert_eq!(send(&env, Method::DELETE, &format!("{mc}/{id}"), &u.write(), "").await.status, StatusCode::NOT_FOUND);
    assert_eq!(get_json(&env, &u, mc).await["value"].as_array().unwrap().len(), 6);
}

#[tokio::test]
async fn report_junk_blocks_the_sender_and_not_junk_trusts_it() {
    let env = enabled().await;
    let a = "alice@example.com";
    let item = deliver(&env, a, FolderRole::Inbox, &mail("Spammer <spam@example.net>", "Cheap pills", "s1@example.net", None), Flags::default(), 1).await;
    let u = login(&env, a, "alice-pw").await;
    let junk = get_json(&env, &u, "/mail/api/v1/me/mailFolders/junkemail").await;

    let r = send(&env, Method::POST, &format!("/mail/api/v1/me/messages/{}/markAsJunk", item.id), &u.write(), "").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let moved = r.json();
    assert_eq!(moved["parentFolderId"], junk["id"]);
    let s = get_json(&env, &u, "/mail/api/v1/me/settings/junkEmail").await;
    assert_eq!(s["blockedSendersAndDomains"], json!(["spam@example.net"]));

    let r = send(&env, Method::POST, &format!("/mail/api/v1/me/messages/{}/markAsNotJunk", moved["id"].as_str().unwrap()), &u.write(), "").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let back = r.json();
    let inbox = get_json(&env, &u, "/mail/api/v1/me/mailFolders/inbox").await;
    assert_eq!(back["parentFolderId"], inbox["id"]);
    let s = get_json(&env, &u, "/mail/api/v1/me/settings/junkEmail").await;
    assert_eq!(s["blockedSendersAndDomains"], json!([]));
    assert_eq!(s["trustedSendersAndDomains"], json!(["spam@example.net"]));

    // GET is not an action; another mailbox's message is not found.
    assert_eq!(send(&env, Method::GET, &format!("/mail/api/v1/me/messages/{}/markAsJunk", item.id), &u.get(), "").await.status, StatusCode::METHOD_NOT_ALLOWED);
    let b = login(&env, "bob@example.com", "bob-pw").await;
    assert_eq!(send(&env, Method::POST, &format!("/mail/api/v1/me/messages/{}/markAsJunk", back["id"].as_str().unwrap()), &b.write(), "").await.status, StatusCode::NOT_FOUND);
}

/// A flag can be completed and cleared: the API keeps Exchange's three states (`PidTagFlagStatus` 0 / 1 / 2) and the completion
/// time every other protocol reads (EWS `Flag/CompleteDate`).
#[tokio::test]
async fn flag_complete_is_kept_and_cleared() {
    let env = enabled().await;
    let item = deliver(&env, "alice@example.com", FolderRole::Inbox, &mail("Carol <carol@example.net>", "Flag me", "f1@example.net", None), Flags::default(), 1).await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let url = format!("/mail/api/v1/me/messages/{}", item.id);
    let r = send(&env, Method::PATCH, &url, &u.write(), r#"{"flag":{"flagStatus":"flagged"}}"#).await;
    assert_eq!(r.json()["flag"]["flagStatus"], "flagged");
    let r = send(&env, Method::PATCH, &url, &u.write(), r#"{"flag":{"flagStatus":"complete"}}"#).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["flag"]["flagStatus"], "complete");
    let acct = env.store.account_by_address("alice@example.com").await.unwrap().unwrap().id;
    let it = env.store.item(acct, item.id).await.unwrap();
    assert!(it.flags.contains(Flags::FLAG_COMPLETE) && !it.flags.contains(Flags::FLAGGED), "IMAP shows no \\Flagged");
    assert!(env.store.follow_up_info(acct, &it).await.complete_time.is_some());
    // The list shows it too.
    let list = send(&env, Method::GET, "/mail/api/v1/me/mailFolders/inbox/messages", &u.get(), "").await.json();
    assert_eq!(list["value"][0]["flag"]["flagStatus"], "complete");
    let r = send(&env, Method::PATCH, &url, &u.write(), r#"{"flag":{"flagStatus":"notFlagged"}}"#).await;
    assert_eq!(r.json()["flag"]["flagStatus"], "notFlagged");
    // A completion time given by the client is kept.
    let r = send(&env, Method::PATCH, &url, &u.write(), r#"{"flag":{"flagStatus":"complete","completedDateTime":{"dateTime":"2026-12-10T08:30:00.0000000","timeZone":"UTC"}}}"#).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let it = env.store.item(acct, item.id).await.unwrap();
    assert_eq!(env.store.follow_up_info(acct, &it).await.complete_time.map(|t| t.to_rfc3339()), Some("2026-12-10T08:30:00+00:00".to_owned()));
}

/// Pin: the message keeps `PidTagRenewTime` = 4500-09-01 and the list puts it first, on every page of the list.
#[tokio::test]
async fn pinned_messages_come_first_and_unpin_restores_the_order() {
    let env = enabled().await;
    let mut ids = vec![];
    for i in 1..=5 {
        ids.push(deliver(&env, "alice@example.com", FolderRole::Inbox, &mail("Carol <carol@example.net>", &format!("Msg {i}"), &format!("p{i}@example.net"), None), Flags::default(), i).await.id);
    }
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let r = send(&env, Method::PATCH, &format!("/mail/api/v1/me/messages/{}", ids[0]), &u.write(), r#"{"isPinned":true}"#).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["isPinned"], true);
    let acct = env.store.account_by_address("alice@example.com").await.unwrap().unwrap().id;
    assert!(ex_store::pin::is_pinned(&env.store.item_overlay(acct, ids[0]).await.unwrap()));
    let subjects = |v: &Value| v["value"].as_array().unwrap().iter().map(|m| m["subject"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    let page1 = send(&env, Method::GET, "/mail/api/v1/me/mailFolders/inbox/messages?$top=2", &u.get(), "").await.json();
    assert_eq!(subjects(&page1), ["Msg 1", "Msg 5"]);
    assert_eq!(page1["value"][0]["isPinned"], true);
    let page2 = send(&env, Method::GET, "/mail/api/v1/me/mailFolders/inbox/messages?$top=2&$skip=2", &u.get(), "").await.json();
    assert_eq!(subjects(&page2), ["Msg 4", "Msg 3"]);
    // The conversation view puts the pinned conversation first as well.
    let conv = send(&env, Method::GET, "/mail/api/v1/me/mailFolders/inbox/conversations", &u.get(), "").await.json();
    assert_eq!(conv["value"][0]["message"]["subject"], "Msg 1");
    assert_eq!(conv["value"][0]["isPinned"], true);
    let r = send(&env, Method::PATCH, &format!("/mail/api/v1/me/messages/{}", ids[0]), &u.write(), r#"{"isPinned":false}"#).await;
    assert_eq!(r.json()["isPinned"], false);
    let all = send(&env, Method::GET, "/mail/api/v1/me/mailFolders/inbox/messages", &u.get(), "").await.json();
    assert_eq!(subjects(&all), ["Msg 5", "Msg 4", "Msg 3", "Msg 2", "Msg 1"]);
}

/// Ignore: the conversation's messages go to Deleted Items and stay marked as ignored there; new ones are put there by the
/// delivery (`ex-smtp`); "stop ignoring" brings them back.
#[tokio::test]
async fn ignore_moves_the_conversation_to_deleted_items_and_stop_brings_it_back() {
    let env = enabled().await;
    let a = "alice@example.com";
    let m1 = deliver(&env, a, FolderRole::Inbox, &mail("Carol <carol@example.net>", "Offsite", "i1@example.net", None), Flags::default(), 1).await;
    let m2 = deliver(&env, a, FolderRole::Inbox, &mail("Carol <carol@example.net>", "Re: Offsite", "i2@example.net", None), Flags::default(), 2).await;
    deliver(&env, a, FolderRole::Inbox, &mail("Dan <dan@example.net>", "Other", "i3@example.net", None), Flags::default(), 3).await;
    let u = login(&env, a, "alice-pw").await;
    let conv = hex_of(&ex_store::conversation::id("Offsite"));
    let r = send(&env, Method::POST, &format!("/mail/api/v1/me/conversations/{conv}/ignore"), &u.write(), r#"{"ignore":true}"#).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!((r.json()["isIgnored"].as_bool(), r.json()["movedCount"].as_i64()), (Some(true), Some(2)));
    let acct = env.store.account_by_address(a).await.unwrap().unwrap().id;
    let deleted = env.store.folder_by_role(acct, FolderRole::DeletedItems).await.unwrap();
    assert_eq!(env.store.item(acct, m1.id).await.unwrap().folder_id, deleted.id);
    let inbox = send(&env, Method::GET, "/mail/api/v1/me/mailFolders/inbox/messages", &u.get(), "").await.json();
    assert_eq!(inbox["value"].as_array().unwrap().len(), 1);
    let del = send(&env, Method::GET, "/mail/api/v1/me/mailFolders/deleteditems/messages", &u.get(), "").await.json();
    assert!(del["value"].as_array().unwrap().iter().all(|m| m["isIgnored"] == true), "{del}");
    let r = send(&env, Method::POST, &format!("/mail/api/v1/me/conversations/{conv}/ignore"), &u.write(), r#"{"ignore":false}"#).await;
    assert_eq!((r.json()["isIgnored"].as_bool(), r.json()["movedCount"].as_i64()), (Some(false), Some(2)));
    assert_eq!(env.store.item(acct, m2.id).await.unwrap().folder_id, env.store.folder_by_role(acct, FolderRole::Inbox).await.unwrap().id);
    assert_eq!(send(&env, Method::POST, &format!("/mail/api/v1/me/conversations/{conv}/ignore"), &u.write(), r#"{"ignore":"yes"}"#).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(send(&env, Method::POST, "/mail/api/v1/me/conversations/00000000000000000000000000000000/ignore", &u.write(), r#"{"ignore":true}"#).await.status, StatusCode::NOT_FOUND);
}

fn hex_of(b: &[u8; 16]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
