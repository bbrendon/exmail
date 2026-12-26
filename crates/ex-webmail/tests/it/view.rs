//! The message list's Filter and Sort: `$filter`, `$orderby` and `keep` of the message and conversation lists.

use crate::common;

use axum::http::{Method, StatusCode};
use common::*;
use ex_store::{Flags, FolderRole, Item, MessageUpdate};
use serde_json::Value;

struct Mail<'a> {
    from: &'a str,
    to: &'a str,
    subject: &'a str,
    /// Further header lines, each ending in CRLF.
    head: &'a str,
    body: &'a str,
}

const PLAIN: Mail<'static> = Mail { from: "Carol <carol@example.net>", to: "List <list@example.net>", subject: "plain", head: "", body: "Hello." };

fn mime(m: &Mail<'_>) -> Vec<u8> {
    format!("From: {}\r\nTo: {}\r\nSubject: {}\r\n{}\r\n{}\r\n", m.from, m.to, m.subject, m.head, m.body).into_bytes()
}

const ATTACHED: &str = "MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n";
const ATTACHED_BODY: &str = "--b\r\nContent-Type: text/plain\r\n\r\nSee the file.\r\n--b\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=\"a.pdf\"\r\n\r\nxxxx\r\n--b--";

async fn put(env: &Env, role: FolderRole, m: &Mail<'_>, flags: Flags, minute: i64) -> Item {
    deliver(env, "alice@example.com", role, &mime(m), flags, minute).await
}

async fn page(env: &Env, u: &User, uri: &str) -> Value {
    let r = send(env, Method::GET, &uri.replace(' ', "%20"), &u.get(), "").await;
    assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.text());
    r.json()
}

fn subjects(v: &Value) -> Vec<&str> {
    v["value"].as_array().unwrap().iter().map(|m| m["subject"].as_str().or(m["message"]["subject"].as_str()).unwrap()).collect()
}

/// The subjects of a folder's messages under `query`.
async fn list(env: &Env, u: &User, folder: &str, query: &str) -> Vec<String> {
    subjects(&page(env, u, &format!("/mail/api/v1/me/mailFolders/{folder}/messages?{query}")).await).into_iter().map(str::to_owned).collect()
}

async fn convs(env: &Env, u: &User, query: &str) -> Value {
    page(env, u, &format!("/mail/api/v1/me/mailFolders/inbox/conversations?{query}")).await
}

#[tokio::test]
async fn every_filter_lists_its_messages() {
    let env = enabled().await;
    let i = FolderRole::Inbox;
    put(&env, i, &Mail { subject: "read", ..PLAIN }, Flags::SEEN, 1).await;
    put(&env, i, &Mail { subject: "unread", ..PLAIN }, Flags::default(), 2).await;
    put(&env, i, &Mail { subject: "flagged", ..PLAIN }, Flags::SEEN.with(Flags::FLAGGED), 3).await;
    put(&env, i, &Mail { subject: "to me", to: "List <list@example.net>, Alice <ALICE@example.com>", ..PLAIN }, Flags::SEEN, 4).await;
    put(&env, i, &Mail { subject: "cc me", head: "Cc: alice@example.com\r\n", ..PLAIN }, Flags::SEEN, 5).await;
    put(&env, i, &Mail { subject: "file", head: ATTACHED, body: ATTACHED_BODY, ..PLAIN }, Flags::SEEN, 6).await;
    put(&env, i, &Mail { subject: "mentioned", head: "X-Mentions: bob@example.com, Alice@Example.com\r\n", ..PLAIN }, Flags::SEEN, 7).await;
    put(&env, i, &Mail { subject: "another mentioned", head: "X-Mentions: bob@example.com\r\n", ..PLAIN }, Flags::SEEN, 8).await;
    put(&env, i, &Mail { subject: "all mentioned", head: "X-AtAllMention: true\r\n", ..PLAIN }, Flags::SEEN, 9).await;
    // The Calendar Attendant gives an invitation its class.
    let m = put(&env, i, &Mail { subject: "invite", ..PLAIN }, Flags::SEEN, 10).await;
    let class = MessageUpdate { item_class: Some("IPM.Schedule.Meeting.Request".into()), ..Default::default() };
    env.store.update_message(m.account_id, m.id, class).await.unwrap();
    let u = login(&env, "alice@example.com", "alice-pw").await;

    for (filter, want) in [
        ("isRead eq false", vec!["unread"]),
        ("flag/flagStatus eq 'flagged'", vec!["flagged"]),
        ("toOrCcMe eq true", vec!["cc me", "to me"]),
        ("hasAttachments eq true", vec!["file"]),
        ("mentionsMe eq true", vec!["all mentioned", "mentioned"]),
        ("hasCalendarInvite eq true", vec!["invite"]),
    ] {
        assert_eq!(list(&env, &u, "inbox", &format!("$filter={filter}")).await, want, "{filter}");
        assert_eq!(subjects(&convs(&env, &u, &format!("$filter={filter}")).await), want, "conversations: {filter}");
        // With Focused Inbox's views (nothing here is Other).
        assert_eq!(list(&env, &u, "inbox", &format!("$filter=inferenceClassification eq 'focused' and {filter}")).await, want, "{filter}");
        assert!(list(&env, &u, "inbox", &format!("$filter=inferenceClassification eq 'other' and {filter}")).await.is_empty());
    }
    for bad in ["$filter=subject eq 'x'", "$orderby=body"] {
        for kind in ["messages", "conversations"] {
            let r = send(&env, Method::GET, &format!("/mail/api/v1/me/mailFolders/inbox/{kind}?{bad}").replace(' ', "%20"), &u.get(), "").await;
            assert_eq!(r.status, StatusCode::BAD_REQUEST, "{kind} {bad}");
        }
    }
}

#[tokio::test]
async fn every_column_sorts_both_ways_then_newest_first() {
    let env = enabled().await;
    let i = FolderRole::Inbox;
    let big = "x".repeat(60).repeat(400);
    put(&env, i, &Mail { subject: "banana", from: "carol <c@example.net>", to: "Zoe <z@example.net>", ..PLAIN }, Flags::SEEN.with(Flags::FLAGGED), 1).await;
    put(&env, i, &Mail { subject: "RE: Apple", from: "Bob <b@example.net>", to: "adam <a@example.net>", head: "Importance: High\r\n", ..PLAIN }, Flags::SEEN, 2).await;
    put(&env, i, &Mail { subject: "cherry", from: "\"Älva\" <z@example.net>", to: "Mia <m@example.net>", head: "Importance: Low\r\n", body: &big }, Flags::SEEN, 3).await;
    // Equal to "banana" in everything but the time: it comes before it either way.
    put(&env, i, &Mail { subject: "Banana", from: "Carol <c@example.net>", to: "zoe <z@example.net>", ..PLAIN }, Flags::SEEN.with(Flags::FLAGGED), 4).await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    for (column, asc, desc) in [
        ("receivedDateTime", ["banana", "RE: Apple", "cherry", "Banana"], ["Banana", "cherry", "RE: Apple", "banana"]),
        ("from", ["RE: Apple", "Banana", "banana", "cherry"], ["cherry", "Banana", "banana", "RE: Apple"]),
        ("toRecipients", ["RE: Apple", "cherry", "Banana", "banana"], ["Banana", "banana", "cherry", "RE: Apple"]),
        ("subject", ["RE: Apple", "Banana", "banana", "cherry"], ["cherry", "Banana", "banana", "RE: Apple"]),
        ("importance", ["cherry", "Banana", "banana", "RE: Apple"], ["RE: Apple", "Banana", "banana", "cherry"]),
        ("flag", ["cherry", "RE: Apple", "Banana", "banana"], ["Banana", "banana", "cherry", "RE: Apple"]),
    ] {
        assert_eq!(list(&env, &u, "inbox", &format!("$orderby={column} asc")).await, asc, "{column} asc");
        assert_eq!(list(&env, &u, "inbox", &format!("$orderby={column} desc")).await, desc, "{column} desc");
    }
    let v = page(&env, &u, "/mail/api/v1/me/mailFolders/inbox/messages?$orderby=size desc").await;
    let sizes: Vec<i64> = v["value"].as_array().unwrap().iter().map(|m| m["size"].as_i64().unwrap()).collect();
    assert_eq!(subjects(&v)[0], "cherry");
    assert!(sizes[0] > 24_000 && sizes.windows(2).all(|w| w[0] >= w[1]), "{sizes:?}");
}

#[tokio::test]
async fn categories_and_types_sort_with_the_missing_ones_lowest() {
    let env = enabled().await;
    let i = FolderRole::Inbox;
    let a = put(&env, i, &Mail { subject: "a", ..PLAIN }, Flags::SEEN, 1).await;
    put(&env, i, &Mail { subject: "none", ..PLAIN }, Flags::SEEN, 2).await;
    let b = put(&env, i, &Mail { subject: "b", ..PLAIN }, Flags::SEEN, 3).await;
    for (it, cat) in [(&a, "Red"), (&b, "blue")] {
        env.store.set_flags(it.account_id, it.id, it.flags, Some(&["$Forwarded".to_owned(), cat.to_owned()])).await.unwrap();
    }
    let u = login(&env, "alice@example.com", "alice-pw").await;
    assert_eq!(list(&env, &u, "inbox", "$orderby=categories asc").await, ["none", "b", "a"]);
    assert_eq!(list(&env, &u, "inbox", "$orderby=categories desc").await, ["a", "b", "none"]);
    let v = page(&env, &u, "/mail/api/v1/me/mailFolders/inbox/messages?$orderby=itemClass asc").await;
    assert_eq!((subjects(&v), v["value"][0]["itemClass"].as_str()), (vec!["b", "none", "a"], Some("IPM.Note")));
    // Columns of the message list only.
    for c in ["categories", "subject", "itemClass"] {
        let r = send(&env, Method::GET, &format!("/mail/api/v1/me/mailFolders/inbox/conversations?$orderby={c}"), &u.get(), "").await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{c}");
    }
}

#[tokio::test]
async fn conversations_sort_by_what_their_messages_add_up_to() {
    let env = enabled().await;
    let i = FolderRole::Inbox;
    let big = "x".repeat(60).repeat(100);
    // Two middling messages outweigh the largest one; one of them is important, the older one is flagged.
    put(&env, i, &Mail { subject: "pair", from: "Zed <z@example.net>", body: &big, ..PLAIN }, Flags::SEEN.with(Flags::FLAGGED), 1).await;
    put(&env, i, &Mail { subject: "RE: pair", from: "Mia <m@example.net>", head: "Importance: High\r\n", body: &big, ..PLAIN }, Flags::default(), 2).await;
    let largest = "x".repeat(60).repeat(150);
    put(&env, i, &Mail { subject: "single", from: "Nora <n@example.net>", body: &largest, ..PLAIN }, Flags::SEEN, 3).await;
    put(&env, i, &Mail { subject: "done", from: "Adam <a@example.net>", ..PLAIN }, Flags::SEEN.with(Flags::FLAG_COMPLETE), 4).await;
    let u = login(&env, "alice@example.com", "alice-pw").await;

    let v = convs(&env, &u, "$orderby=size desc").await;
    assert_eq!(subjects(&v), ["RE: pair", "single", "done"]);
    assert!(v["value"][0]["size"].as_i64().unwrap() > v["value"][1]["size"].as_i64().unwrap());
    let v = convs(&env, &u, "$orderby=importance desc").await;
    assert_eq!((subjects(&v), v["value"][0]["importance"].as_str(), v["value"][1]["importance"].as_str()), (vec!["RE: pair", "done", "single"], Some("high"), Some("normal")));
    // Flagged above completed above none.
    assert_eq!(subjects(&convs(&env, &u, "$orderby=flag desc").await), ["RE: pair", "done", "single"]);
    assert_eq!(subjects(&convs(&env, &u, "$orderby=flag asc").await), ["single", "done", "RE: pair"]);
    // The newest message's sender names the conversation.
    assert_eq!(subjects(&convs(&env, &u, "$orderby=from asc").await), ["done", "RE: pair", "single"]);

    // Under a filter the conversation is its matching messages: its one flagged message, without the important one.
    let v = convs(&env, &u, "$filter=flag/flagStatus eq 'flagged'&$orderby=importance desc").await;
    let c = &v["value"][0];
    assert_eq!((subjects(&v), c["messageCount"].as_i64(), c["importance"].as_str(), c["globalMessageCount"].as_i64()), (vec!["pair"], Some(1), Some("normal"), Some(2)));
}

#[tokio::test]
async fn next_links_carry_the_view() {
    let env = enabled().await;
    for n in 0..7 {
        let subject = format!("s{n}");
        put(&env, FolderRole::Inbox, &Mail { subject: &subject, ..PLAIN }, if n == 3 { Flags::SEEN } else { Flags::default() }, n).await;
    }
    let u = login(&env, "alice@example.com", "alice-pw").await;
    for kind in ["messages", "conversations"] {
        let mut uri = format!("/mail/api/v1/me/mailFolders/inbox/{kind}?$top=2&$filter=inferenceClassification eq 'focused' and isRead eq false&$orderby=receivedDateTime asc");
        let mut all: Vec<String> = Vec::new();
        for _ in 0..3 {
            let v = page(&env, &u, &uri).await;
            all.extend(subjects(&v).into_iter().map(str::to_owned));
            uri = v["@odata.nextLink"].as_str().unwrap_or_default().to_owned();
        }
        assert_eq!((all, uri.as_str()), (["s0", "s1", "s2", "s4", "s5", "s6"].map(str::to_owned).to_vec(), ""), "{kind}");
    }
}

#[tokio::test]
async fn a_message_read_under_unread_stays_while_it_is_kept() {
    let env = enabled().await;
    let a = put(&env, FolderRole::Inbox, &Mail { subject: "a", ..PLAIN }, Flags::SEEN, 1).await;
    put(&env, FolderRole::Inbox, &Mail { subject: "b", ..PLAIN }, Flags::default(), 2).await;
    let archived = put(&env, FolderRole::Archive, &Mail { subject: "moved", ..PLAIN }, Flags::SEEN, 3).await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    assert_eq!(list(&env, &u, "inbox", "$filter=isRead eq false").await, ["b"]);
    let keep = format!("$filter=isRead eq false&keep={},{}", a.id, archived.id);
    assert_eq!(list(&env, &u, "inbox", &keep).await, ["b", "a"]);
    assert_eq!(subjects(&convs(&env, &u, &keep).await), ["b", "a"]);
    // Other filters keep nothing.
    assert!(list(&env, &u, "inbox", &format!("$filter=flag/flagStatus eq 'flagged'&keep={}", a.id)).await.is_empty());
}

#[tokio::test]
async fn pinned_messages_lead_only_newest_first_and_not_in_every_folder() {
    let env = enabled().await;
    let u = login(&env, "alice@example.com", "alice-pw").await;
    for role in [FolderRole::Inbox, FolderRole::DeletedItems] {
        let old = put(&env, role, &Mail { subject: "old", from: "Zed <z@example.net>", ..PLAIN }, Flags::default(), 1).await;
        put(&env, role, &Mail { subject: "new", from: "Adam <a@example.net>", ..PLAIN }, Flags::default(), 2).await;
        env.store.set_pinned(old.account_id, old.id, true).await.unwrap();
    }
    let unread = "$filter=isRead eq false";
    assert_eq!(list(&env, &u, "inbox", "").await, ["old", "new"]);
    assert_eq!(list(&env, &u, "inbox", unread).await, ["old", "new"]);
    assert_eq!(subjects(&convs(&env, &u, unread).await), ["old", "new"]);
    assert_eq!(list(&env, &u, "inbox", "$orderby=from asc").await, ["new", "old"]);
    assert_eq!(list(&env, &u, "deleteditems", "").await, ["new", "old"]);
    assert_eq!(list(&env, &u, "deleteditems", unread).await, ["new", "old"]);
    let v = page(&env, &u, "/mail/api/v1/me/mailFolders/deleteditems/conversations").await;
    assert_eq!(subjects(&v), ["new", "old"]);
}
