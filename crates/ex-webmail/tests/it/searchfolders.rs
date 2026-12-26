//! Search folders through the web mail API (Graph `mailSearchFolder`): created, listed, edited and deleted, their messages
//! evaluated by the MAPI engine over the scope (with subfolders), and the same folder seen by EWS and the MAPI side.

use crate::common;

use axum::http::{Method, StatusCode};
use common::*;
use ex_store::{Flags, FolderRole};
use serde_json::{Value, json};

const FOLDERS: &str = "/mail/api/v1/me/mailFolders";
const SF: &str = "/mail/api/v1/me/mailFolders/searchfolders/childFolders";

fn mail(from: &str, subject: &str, extra: &str) -> Vec<u8> {
    format!("From: {from}\r\nTo: alice@example.com\r\nSubject: {subject}\r\nMessage-ID: <{}@example.net>\r\n{extra}\r\nbody\r\n", subject.replace(' ', ".")).into_bytes()
}

fn subjects(v: &Value) -> Vec<String> {
    v["value"].as_array().unwrap().iter().map(|m| m["subject"].as_str().unwrap().to_owned()).collect()
}

async fn call(env: &Env, u: &User, m: Method, uri: &str, body: Value) -> Resp {
    send(env, m, uri, &[("cookie", u.cookie.as_str()), ("x-csrf-token", u.csrf.as_str()), ("content-type", "application/json")], &body.to_string()).await
}

async fn create(env: &Env, u: &User, name: &str, query: &str, sources: &[&str], nested: bool) -> Resp {
    call(env, u, Method::POST, SF, json!({ "@odata.type": "#microsoft.graph.mailSearchFolder", "displayName": name, "includeNestedFolders": nested, "sourceFolderIds": sources, "filterQuery": query })).await
}

async fn contents(env: &Env, u: &User, id: &str) -> Vec<String> {
    let r = send(env, Method::GET, &format!("{FOLDERS}/{id}/messages"), &u.get(), "").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    subjects(&r.json())
}

#[tokio::test]
async fn a_search_folder_lists_matching_messages_of_its_scope_and_subfolders() {
    let env = enabled().await;
    let a = "alice@example.com";
    let u = login(&env, a, "alice-pw").await;
    let sub = call(&env, &u, Method::POST, &format!("{FOLDERS}/inbox/childFolders"), json!({ "displayName": "Projects" })).await;
    assert_eq!(sub.status, StatusCode::CREATED, "{}", sub.text());
    let sub_id: i64 = sub.json()["id"].as_str().unwrap().parse().unwrap();
    let acct = env.store.account_by_address(a).await.unwrap().unwrap();
    env.store.append_message(acct.id, sub_id, &mail("Dan <dan@example.net>", "in subfolder unread", ""), Flags::default(), &[], Some(chrono_at(2))).await.unwrap();
    env.store.append_message(acct.id, sub_id, &mail("Dan <dan@example.net>", "in subfolder read", ""), Flags::SEEN, &[], Some(chrono_at(3))).await.unwrap();
    deliver(&env, a, FolderRole::Inbox, &mail("Carol <carol@example.net>", "inbox unread", ""), Flags::default(), 1).await;
    deliver(&env, a, FolderRole::Inbox, &mail("Carol <carol@example.net>", "inbox read", ""), Flags::SEEN, 4).await;
    deliver(&env, a, FolderRole::SentItems, &mail("Alice <alice@example.com>", "sent unread", ""), Flags::default(), 5).await;
    deliver(&env, "bob@example.com", FolderRole::Inbox, &mail("Carol <carol@example.net>", "bobs unread", ""), Flags::default(), 6).await;

    // Shallow: only the Inbox itself.
    let r = create(&env, &u, "Unread inbox", "isRead eq false", &["inbox"], false).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let shallow = r.json();
    assert_eq!(shallow["@odata.type"], "#microsoft.graph.mailSearchFolder");
    assert_eq!((shallow["isSupported"].clone(), shallow["includeNestedFolders"].clone(), shallow["filterQuery"].clone()), (json!(true), json!(false), json!("isRead eq false")));
    assert_eq!(shallow["unreadItemCount"], 1);
    let sid = shallow["id"].as_str().unwrap().to_owned();
    assert_eq!(contents(&env, &u, &sid).await, ["inbox unread"]);

    // With subfolders, newest first; the Sent Items message and Bob's are not in scope.
    let r = create(&env, &u, "Unread nested", "isRead eq false", &["inbox"], true).await;
    let nested = r.json()["id"].as_str().unwrap().to_owned();
    assert_eq!(contents(&env, &u, &nested).await, ["in subfolder unread", "inbox unread"]);
    // Two sources.
    let r = create(&env, &u, "Unread two", "isRead eq false", &["inbox", "sentitems"], false).await;
    assert_eq!(contents(&env, &u, r.json()["id"].as_str().unwrap()).await, ["sent unread", "inbox unread"]);

    // Paging and ordering come with the normal list parameters.
    let page = send(&env, Method::GET, &format!("{FOLDERS}/{nested}/messages?$top=1"), &u.get(), "").await.json();
    assert_eq!(subjects(&page), ["in subfolder unread"]);
    assert!(page["@odata.nextLink"].as_str().unwrap().contains("$skip=1"));
    let asc = send(&env, Method::GET, &format!("{FOLDERS}/{nested}/messages?$orderby=receivedDateTime%20asc"), &u.get(), "").await.json();
    assert_eq!(subjects(&asc), ["inbox unread", "in subfolder unread"]);

    // The list and the folder GET.
    let list = send(&env, Method::GET, SF, &u.get(), "").await.json();
    assert_eq!(list["value"].as_array().unwrap().len(), 3);
    let one = send(&env, Method::GET, &format!("{FOLDERS}/{nested}"), &u.get(), "").await.json();
    assert_eq!(one["displayName"], "Unread nested");
    assert_eq!(one["sourceFolderIds"].as_array().unwrap().len(), 1);

    // A message found through the search folder opens through the normal messages endpoint.
    let first = send(&env, Method::GET, &format!("{FOLDERS}/{nested}/messages"), &u.get(), "").await.json();
    let mid = first["value"][0]["id"].as_str().unwrap();
    assert_eq!(send(&env, Method::GET, &format!("/mail/api/v1/me/messages/{mid}"), &u.get(), "").await.status, StatusCode::OK);

    // Another user never sees them.
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    assert!(send(&env, Method::GET, SF, &bob.get(), "").await.json()["value"].as_array().unwrap().is_empty());
    assert_eq!(send(&env, Method::GET, &format!("{FOLDERS}/{nested}/messages"), &bob.get(), "").await.status, StatusCode::NOT_FOUND);
    assert_eq!(call(&env, &bob, Method::DELETE, &format!("{SF}/{nested}"), json!({})).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn criteria_select_flagged_important_large_senders_and_categories() {
    let env = enabled().await;
    let a = "alice@example.com";
    let u = login(&env, a, "alice-pw").await;
    deliver(&env, a, FolderRole::Inbox, &mail("Carol <carol@example.net>", "plain", ""), Flags::SEEN, 1).await;
    let flagged = deliver(&env, a, FolderRole::Inbox, &mail("Dan <dan@example.net>", "flagged one", ""), Flags::SEEN, 2).await;
    deliver(&env, a, FolderRole::Inbox, &mail("Carol <carol@example.net>", "important one", "Importance: high\r\n"), Flags::SEEN, 3).await;
    let big = format!("{}\r\n", "x".repeat(60_000));
    deliver(&env, a, FolderRole::Inbox, &mail("Eve <eve@example.net>", "large one", &format!("X-Pad: {}\r\n", big.trim())), Flags::SEEN, 4).await;
    let red = deliver(&env, a, FolderRole::Inbox, &mail("Eve <eve@example.net>", "red one", ""), Flags::SEEN, 5).await;
    deliver(&env, a, FolderRole::Inbox, "From: Fay <fay@example.net>\r\nTo: alice@example.com\r\nSubject: with file\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nhi\r\n--b\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=\"a.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQ=\r\n--b--\r\n".as_bytes(), Flags::SEEN, 6).await;

    let r = call(&env, &u, Method::PATCH, &format!("/mail/api/v1/me/messages/{}", flagged.id), json!({ "flag": { "flagStatus": "flagged" } })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = call(&env, &u, Method::PATCH, &format!("/mail/api/v1/me/messages/{}", red.id), json!({ "categories": ["Red category", "Blue"] })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());

    let case = |name: &'static str, q: &'static str| {
        let (env, u) = (&env, &u);
        async move {
            let r = create(env, u, name, q, &["inbox"], false).await;
            assert_eq!(r.status, StatusCode::CREATED, "{q}: {}", r.text());
            let id = r.json()["id"].as_str().unwrap().to_owned();
            contents(env, u, &id).await
        }
    };
    assert_eq!(case("f", "flag/flagStatus eq 'flagged'").await, ["flagged one"]);
    assert_eq!(case("i", "importance eq 'high'").await, ["important one"]);
    assert_eq!(case("l", "size ge 50000").await, ["large one"]);
    assert_eq!(case("a", "hasAttachments eq true").await, ["with file"]);
    assert_eq!(case("s", "from/emailAddress/address eq 'EVE@example.net'").await, ["red one", "large one"]);
    assert_eq!(case("c", "categories/any(c:c eq 'red category')").await, ["red one"]);
    assert_eq!(case("c2", "(categories/any(c:c eq 'Blue') or flag/flagStatus eq 'flagged')").await, ["red one", "flagged one"]);
    assert_eq!(case("both", "from/emailAddress/address eq 'eve@example.net' and size ge 50000").await, ["large one"]);

    // Changing the criteria changes the contents.
    let list = send(&env, Method::GET, SF, &u.get(), "").await.json();
    let f = list["value"].as_array().unwrap().iter().find(|f| f["displayName"] == "f").unwrap()["id"].as_str().unwrap().to_owned();
    let r = call(&env, &u, Method::PATCH, &format!("{SF}/{f}"), json!({ "displayName": "Flagged mail", "filterQuery": "importance eq 'high'" })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["displayName"], "Flagged mail");
    assert_eq!(contents(&env, &u, &f).await, ["important one"]);
}

#[tokio::test]
async fn input_is_validated_and_deleting_keeps_the_messages() {
    let env = enabled().await;
    let a = "alice@example.com";
    let u = login(&env, a, "alice-pw").await;
    let kept = deliver(&env, a, FolderRole::Inbox, &mail("Carol <carol@example.net>", "keep me", ""), Flags::default(), 1).await;
    let bob_inbox = {
        let acct = env.store.account_by_address("bob@example.com").await.unwrap().unwrap();
        env.store.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap().id.to_string()
    };

    for (name, q, src) in [
        ("", "isRead eq false", "inbox"),
        ("x", "subject eq 'secret'", "inbox"),
        ("x", "isRead eq false; 1=1", "inbox"),
        ("x", "isRead eq false", "9999999"),
        ("x", "isRead eq false", bob_inbox.as_str()),
        ("x", "isRead eq false", "not-a-folder"),
    ] {
        let r = create(&env, &u, name, q, &[src], false).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{name:?} {q:?} {src}: {}", r.text());
    }
    assert_eq!(create(&env, &u, "x", "isRead eq false", &[], false).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(create(&env, &u, &"n".repeat(300), "isRead eq false", &["inbox"], false).await.status, StatusCode::BAD_REQUEST);

    let r = create(&env, &u, "Mine", "isRead eq false", &["inbox"], true).await;
    assert_eq!(r.status, StatusCode::CREATED);
    let id = r.json()["id"].as_str().unwrap().to_owned();
    assert_eq!(create(&env, &u, "mine", "isRead eq false", &["inbox"], true).await.status, StatusCode::CONFLICT, "names are unique ignoring case");

    // Not a regular folder: no folder commands of the normal tree apply, the message of a search result can be marked read.
    let r = call(&env, &u, Method::PATCH, &format!("/mail/api/v1/me/messages/{}", kept.id), json!({ "isRead": true })).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(contents(&env, &u, &id).await.is_empty(), "a search folder is evaluated when asked");

    assert_eq!(call(&env, &u, Method::DELETE, &format!("{SF}/{id}"), json!({})).await.status, StatusCode::NO_CONTENT);
    assert_eq!(send(&env, Method::GET, &format!("{SF}/{id}"), &u.get(), "").await.status, StatusCode::NOT_FOUND);
    assert_eq!(send(&env, Method::GET, &format!("{FOLDERS}/{id}/messages"), &u.get(), "").await.status, StatusCode::NOT_FOUND);
    // The message is where it was.
    assert_eq!(contents(&env, &u, "inbox").await, ["keep me"]);
    // A CSRF-less change is refused like everywhere.
    assert_eq!(send(&env, Method::POST, SF, &[("cookie", u.cookie.as_str()), ("content-type", "application/json")], "{}").await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_folder_is_the_exchange_search_folder_ews_and_mapi_see() {
    let env = enabled().await;
    let a = "alice@example.com";
    let u = login(&env, a, "alice-pw").await;
    let acct = env.store.account_by_address(a).await.unwrap().unwrap();
    deliver(&env, a, FolderRole::Inbox, &mail("Carol <carol@example.net>", "unread mail", ""), Flags::default(), 1).await;
    deliver(&env, a, FolderRole::Inbox, &mail("Carol <carol@example.net>", "read mail", ""), Flags::SEEN, 2).await;
    let r = create(&env, &u, "My unread", "isRead eq false", &["inbox"], true).await;
    let id: i64 = r.json()["id"].as_str().unwrap().parse().unwrap();

    // The store: a child of Finder with a recursive restriction over the Inbox.
    let finder = env.store.special_folder(acct.id, "finder").await.unwrap();
    let f = env.store.folder(acct.id, id).await.unwrap();
    assert!(f.is_search());
    assert_eq!(f.parent_id, Some(finder.id));
    let crit = env.store.search_criteria(acct.id, id).await.unwrap().unwrap();
    assert!(crit.recursive());
    assert_eq!(crit.scope, vec![env.store.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap().id]);
    // The MAPI engine (what RopGetContentsTable on this folder evaluates) gives the messages the web mail client lists.
    let items = ex_mapi::search::folder_items(&env.state, &acct, id).await.unwrap().unwrap();
    assert_eq!(items.iter().map(|i| i.subject.as_str()).collect::<Vec<_>>(), ["unread mail"]);

    // Outlook made another one with criteria this client does not edit: listed, not supported, renamable, deletable.
    let other = env.store.create_search_folder(acct.id, finder.id, "From Outlook").await.unwrap();
    let mut c = env.store.search_criteria(acct.id, other.id).await.unwrap().unwrap();
    c.restriction = Some(vec![0x08, 0x00, 0x00, 0x1F, 0x00, 0x37, 0x00]);
    c.scope = vec![env.store.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap().id];
    env.store.save_search_criteria(acct.id, &c).await.unwrap();
    let list = send(&env, Method::GET, SF, &u.get(), "").await.json();
    let theirs = list["value"].as_array().unwrap().iter().find(|f| f["displayName"] == "From Outlook").unwrap().clone();
    assert_eq!(theirs["isSupported"], false);
    assert!(theirs["filterQuery"].is_null());
    let oid = theirs["id"].as_str().unwrap();
    assert_eq!(call(&env, &u, Method::PATCH, &format!("{SF}/{oid}"), json!({ "filterQuery": "isRead eq false" })).await.status, StatusCode::FORBIDDEN);
    assert_eq!(call(&env, &u, Method::PATCH, &format!("{SF}/{oid}"), json!({ "displayName": "Renamed" })).await.status, StatusCode::OK);

    // EWS: the folder is an ordinary folder id to GetFolder and FindItem (EWS lists the children of Finder in no
    // hierarchy call: `Folder.listed_by_ews`), and its items are the messages the criteria select.
    let ews = |xml: String| {
        let (state, acct) = (env.state.clone(), acct.clone());
        async move { ex_ews::run_operation(state, acct, "Exchange2016", xml.as_bytes()).await.unwrap_or_else(|f| panic!("{}: {}", f.code, f.message)) }
    };
    const NS: &str = r#"xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types""#;
    let fid = ex_ews::EwsIds::new(&acct).folder(f.id);
    let got = ews(format!("<m:GetFolder {NS}><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:FolderIds><t:FolderId Id=\"{fid}\"/></m:FolderIds></m:GetFolder>")).await;
    assert!(got.contains("My unread") && got.contains("NoError"), "{got}");
    let found = ews(format!("<m:FindItem {NS} Traversal=\"Shallow\"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:FolderId Id=\"{fid}\"/></m:ParentFolderIds></m:FindItem>")).await;
    assert!(found.contains(">unread mail<") && !found.contains(">read mail<"), "{found}");

    // Deleting through the API removes it for Outlook and EWS too.
    assert_eq!(call(&env, &u, Method::DELETE, &format!("{SF}/{id}"), json!({})).await.status, StatusCode::NO_CONTENT);
    assert!(env.store.search_criteria(acct.id, id).await.unwrap().is_none());
}

#[tokio::test]
async fn the_folder_list_shows_the_search_folders_node_and_the_folder_commands_reach_them() {
    let env = enabled().await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let names = |v: &Value| v["value"].as_array().unwrap().iter().map(|f| f["wellKnownName"].as_str().unwrap_or_default().to_owned()).collect::<Vec<_>>();
    assert!(!names(&send(&env, Method::GET, FOLDERS, &u.get(), "").await.json()).contains(&"searchfolders".to_owned()), "no node without search folders");
    let id = create(&env, &u, "Unread", "isRead eq false", &["inbox"], true).await.json()["id"].as_str().unwrap().to_owned();

    let root = send(&env, Method::GET, FOLDERS, &u.get(), "").await.json();
    let node = root["value"].as_array().unwrap().iter().find(|f| f["wellKnownName"] == "searchfolders").expect("the Search Folders node").clone();
    assert_eq!((node["displayName"].clone(), node["childFolderCount"].clone()), (json!("Search Folders"), json!(1)));
    let kids = send(&env, Method::GET, &format!("{FOLDERS}/{}/childFolders", node["id"].as_str().unwrap()), &u.get(), "").await.json();
    assert_eq!(kids["value"][0]["id"], id.as_str());
    assert_eq!(kids["value"][0]["wellKnownName"], Value::Null);
    assert_eq!(kids["value"][0]["unreadItemCount"], 0);

    // The folder pane's rename and delete (`/mailFolders/{id}`) work on a search folder.
    let r = call(&env, &u, Method::PATCH, &format!("{FOLDERS}/{id}"), json!({ "displayName": "Renamed" })).await;
    assert_eq!((r.status, r.json()["displayName"].clone()), (StatusCode::OK, json!("Renamed")), "{}", r.text());
    assert_eq!(call(&env, &u, Method::DELETE, &format!("{FOLDERS}/{id}"), json!({})).await.status, StatusCode::NO_CONTENT);
    assert!(!names(&send(&env, Method::GET, FOLDERS, &u.get(), "").await.json()).contains(&"searchfolders".to_owned()));
}

fn mail_to(from: &str, to: &str, subject: &str, body: &str) -> Vec<u8> {
    format!("From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nMessage-ID: <{}@example.net>\r\n\r\n{body}\r\n", subject.replace(' ', ".")).into_bytes()
}

async fn ids_and_subjects(env: &Env, u: &User, name: &str, q: &str, sources: &[&str], nested: bool) -> Vec<String> {
    let r = create(env, u, name, q, sources, nested).await;
    assert_eq!(r.status, StatusCode::CREATED, "{q}: {}", r.text());
    assert_eq!(r.json()["isSupported"], true, "{q}");
    assert_eq!(r.json()["filterQuery"], q, "the query reads back as written");
    contents(env, u, r.json()["id"].as_str().unwrap()).await
}

// Criteria of 365's remaining search folder types: Exchange `PidTagMessageToMe` (view.rs 0x0057), recipient
// sub-restriction on `PidTagMessageRecipients` (MS-OXCDATA RES_SUBRESTRICTION), `PidTagMessageDeliveryTime`, content restriction
// FL_SUBSTRING|FL_IGNORECASE on subject and body, `PidTagRenewTime` (Exchange `PinMessageAction`, `Util.PinnedItemValue`).
#[tokio::test]
async fn criteria_select_to_me_people_groups_old_mail_words_and_pinned_over_the_whole_mailbox() {
    let env = enabled().await;
    let a = "alice@example.com";
    let u = login(&env, a, "alice-pw").await;
    let acct = env.store.account_by_address(a).await.unwrap().unwrap();
    let dan = "Dan <dan@example.net>";
    deliver(&env, a, FolderRole::Inbox, &mail_to(dan, a, "direct", "plain body"), Flags::SEEN, 1).await;
    deliver(&env, a, FolderRole::Inbox, &mail_to(dan, "team@example.com", "to the team", "Quarterly BUDGET numbers"), Flags::SEEN, 2).await;
    deliver(&env, a, FolderRole::Inbox, &mail_to(dan, "other@example.net", "cc only", "nothing"), Flags::SEEN, 3).await;
    deliver(&env, a, FolderRole::SentItems, &mail_to("Alice <alice@example.com>", "Dan <dan@example.net>", "sent to dan", "see you"), Flags::SEEN, 4).await;
    let pinned = deliver(&env, a, FolderRole::Inbox, &mail_to("Eve <eve@example.net>", a, "pin me", "x"), Flags::SEEN, 5).await;
    deliver(&env, a, FolderRole::Inbox, &mail_to("Eve <eve@example.net>", a, "budget in subject", "x"), Flags::SEEN, 6).await;
    env.store.set_pinned(acct.id, pinned.id, true).await.unwrap();
    let all = ["msgfolderroot"];

    assert_eq!(ids_and_subjects(&env, &u, "tome", "isToMe eq true", &all, true).await, ["budget in subject", "pin me", "direct"]);
    // From or to: Dan wrote three, and Alice wrote to him once; the whole mailbox is searched.
    assert_eq!(ids_and_subjects(&env, &u, "ft", "participants/any(p:p/emailAddress/address eq 'DAN@example.net')", &all, true).await, ["sent to dan", "cc only", "to the team", "direct"]);
    assert_eq!(ids_and_subjects(&env, &u, "ft2", "(participants/any(p:p/emailAddress/address eq 'eve@example.net') or participants/any(p:p/emailAddress/address eq 'team@example.com'))", &all, true).await, ["budget in subject", "pin me", "to the team"]);
    assert_eq!(ids_and_subjects(&env, &u, "grp", "recipients/any(r:r/emailAddress/address eq 'team@example.com')", &all, true).await, ["to the team"]);
    // Older than: delivered before 08:03 on the day of `chrono_at` (minutes 1 and 2).
    assert_eq!(ids_and_subjects(&env, &u, "old", "receivedDateTime lt 2027-01-15T08:03:00Z", &all, true).await, ["to the team", "direct"]);
    // Words: subject or body, ignoring case; two words are alternatives.
    assert_eq!(ids_and_subjects(&env, &u, "w", "subjectOrBody contains 'budget'", &all, true).await, ["budget in subject", "to the team"]);
    assert_eq!(ids_and_subjects(&env, &u, "w2", "(subjectOrBody contains 'SEE YOU' or subjectOrBody contains 'pin me')", &all, true).await, ["pin me", "sent to dan"]);
    assert_eq!(ids_and_subjects(&env, &u, "pin", "isPinned eq true", &all, true).await, ["pin me"]);
    // Combined with another condition.
    assert_eq!(ids_and_subjects(&env, &u, "both", "isToMe eq true and subjectOrBody contains 'budget'", &all, true).await, ["budget in subject"]);
    // The default scope (no folder chosen) is the whole mailbox: Sent Items is searched, a shallow search of the Inbox does not.
    assert_eq!(ids_and_subjects(&env, &u, "inb", "participants/any(p:p/emailAddress/address eq 'alice@example.com')", &["inbox"], false).await.len(), 3);
    assert_eq!(ids_and_subjects(&env, &u, "everywhere", "participants/any(p:p/emailAddress/address eq 'alice@example.com')", &all, true).await.len(), 4);

    // The edit PATCH takes the new criteria too.
    let list = send(&env, Method::GET, SF, &u.get(), "").await.json();
    let id = list["value"].as_array().unwrap().iter().find(|f| f["displayName"] == "pin").unwrap()["id"].as_str().unwrap().to_owned();
    let r = call(&env, &u, Method::PATCH, &format!("{SF}/{id}"), json!({ "filterQuery": "isToMe eq true" })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(contents(&env, &u, &id).await.len(), 3);
    // Unpinning takes the message out of the pinned folder.
    env.store.set_pinned(acct.id, pinned.id, false).await.unwrap();
    let r = call(&env, &u, Method::PATCH, &format!("{SF}/{id}"), json!({ "filterQuery": "isPinned eq true" })).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(contents(&env, &u, &id).await.is_empty());
}

#[tokio::test]
async fn the_new_criteria_are_validated() {
    let env = enabled().await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let many = |f: &dyn Fn(usize) -> String, n: usize| format!("({})", (0..n).map(f).collect::<Vec<_>>().join(" or "));
    let people = |n| many(&|i| format!("participants/any(p:p/emailAddress/address eq 'p{i}@example.net')"), n);
    let words = |n| many(&|i| format!("subjectOrBody contains 'w{i}'"), n);
    assert_eq!(create(&env, &u, "p10", &people(10), &["inbox"], false).await.status, StatusCode::CREATED);
    for (name, q) in [
        ("p11", people(11)),
        ("w11", words(11)),
        ("old-before-1970", "receivedDateTime lt 1960-01-01T00:00:00Z".into()),
        ("old-after-2100", "receivedDateTime lt 2200-01-01T00:00:00Z".into()),
        ("old-garbage", "receivedDateTime lt yesterday".into()),
        ("old-no-zone", "receivedDateTime lt 2027-01-01".into()),
        ("empty-word", "subjectOrBody contains '  '".into()),
        ("long-word", format!("subjectOrBody contains '{}'", "w".repeat(300))),
        ("bad-address", "participants/any(p:p/emailAddress/address eq 'a b')".into()),
        ("to-me-false", "isToMe eq false".into()),
        ("pinned-false", "isPinned eq false".into()),
        ("bad-group", "recipients/any(r:r/emailAddress/address eq '')".into()),
    ] {
        let r = create(&env, &u, name, &q, &["inbox"], false).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{name}: {}", r.text());
    }
}
