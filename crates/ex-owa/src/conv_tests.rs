//! The conversation view of a mailbox that was filled through the import path (`exmail-migrate`: `Store::append_message`, no SMTP
//! delivery). The reading pane asks `GetConversationItems` again whenever the answer does not match the list row
//! (`ConversationItemParts.DoesNeedUpdateForConversationHelper` of the OWA client), so the rows and the answer must agree and
//! the answer must be the same the next time it is asked.

use super::*;
use chrono::{TimeZone, Utc};
use ex_store::{Flags, FolderRole};

fn mime(subject: &str, id: Option<&str>, reply_to: Option<&str>, from: &str, to: &str, day: u32, body: &str) -> Vec<u8> {
    let mut s = format!("From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nDate: {day:02} Nov 2026 10:00:00 +0000\r\n");
    if let Some(id) = id {
        s += &format!("Message-ID: <{id}>\r\n");
    }
    if let Some(r) = reply_to {
        s += &format!("In-Reply-To: <{r}>\r\nReferences: <{r}>\r\n");
    }
    s += &format!("MIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{body}");
    s.into_bytes()
}

struct Mailbox {
    e: Env,
    cookies: String,
    canary: String,
}

impl Mailbox {
    async fn call(&self, action: &str, body: Value) -> Value {
        let r = service(&self.e, &self.cookies, &self.canary, action, &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": body})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.json()["Body"].clone()
    }

    async fn rows(&self, folder: &str) -> Vec<Value> {
        let b = self
            .call(
                "FindConversation",
                json!({"__type": "FindConversationRequest:#Exchange", "ShapeName": "ConversationListView",
                    "ConversationShape": {"__type": "ConversationResponseShape:#Exchange", "BaseShape": "IdOnly"},
                    "ParentFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": folder}},
                    "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 25},
                    "SortOrder": [{"__type": "SortResults:#Exchange", "Order": "Descending", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "ConversationLastDeliveryTime"}}]}),
            )
            .await;
        b["Conversations"].as_array().cloned().unwrap_or_else(|| panic!("{b}"))
    }

    async fn items(&self, id: &Value, sync: Option<&str>, max: u32) -> Value {
        let mut c = json!({"__type": "ConversationRequestType:#Exchange", "ConversationId": {"__type": "ItemId:#Exchange", "Id": id["Id"]}});
        if let Some(s) = sync {
            c["SyncState"] = json!(s);
        }
        let b = self
            .call(
                "GetConversationItems",
                json!({"__type": "GetConversationItemsRequest:#Exchange", "ShapeName": "ItemPart", "SortOrder": "DateOrderDescending", "MailboxScope": "PrimaryOnly",
                    "MaxItemsToReturn": max, "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly", "MaximumBodySize": 51200},
                    "Conversations": [c]}),
            )
            .await;
        b["ResponseMessages"]["Items"][0].clone()
    }
}

#[tokio::test]
async fn imported_conversations_answer_what_their_rows_say_and_the_same_again() {
    let e = env().await;
    let cookies = logon(&e, "bob@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let store = e.state.store.clone();
    let aid = store.account_by_address("bob@example.test").await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(aid, FolderRole::Inbox).await.unwrap().id;
    let sent = store.folder_by_role(aid, FolderRole::SentItems).await.unwrap().id;
    let deleted = store.folder_by_role(aid, FolderRole::DeletedItems).await.unwrap().id;
    let at = |d: u32| Some(Utc.with_ymd_and_hms(2026, 11, d, 10, 0, 0).unwrap());
    let put = |f: i64, raw: Vec<u8>, flags: Flags, d: u32| {
        let s = store.clone();
        async move { s.append_message(aid, f, &raw, flags, &[], at(d)).await.unwrap() }
    };
    let (a, b) = ("alice@example.test", "bob@example.test");
    // Inbox and Sent Items share a thread.
    put(inbox, mime("Plan", Some("p1@x"), None, a, b, 1, "<p>one</p>"), Flags::default(), 1).await;
    put(inbox, mime("RE: Plan", Some("p2@x"), Some("p1@x"), a, b, 2, "<p>two</p>"), Flags::default(), 2).await;
    put(sent, mime("RE: Plan", Some("p3@x"), Some("p2@x"), b, a, 3, "<p>three</p>"), Flags::SEEN, 3).await;
    // No Message-ID, no threading headers.
    put(inbox, mime("Lonely", None, None, a, b, 4, "plain words"), Flags::SEEN, 4).await;
    // The same message in two folders (duplicate Message-ID).
    put(inbox, mime("Twice", Some("t1@x"), None, a, b, 5, "<p>twice</p>"), Flags::default(), 5).await;
    put(sent, mime("Twice", Some("t1@x"), None, a, b, 5, "<p>twice</p>"), Flags::SEEN, 5).await;
    // Only in Deleted Items besides one inbox message.
    put(inbox, mime("Gone", Some("g1@x"), None, a, b, 6, "<p>g1</p>"), Flags::SEEN, 6).await;
    put(deleted, mime("RE: Gone", Some("g2@x"), Some("g1@x"), b, a, 7, "<p>g2</p>"), Flags::SEEN, 7).await;
    // Unusual markup only.
    put(inbox, mime("Markup", Some("m1@x"), None, a, b, 8, "<table><tr><td style=\"x:y\"><o:p>&nbsp;</o:p><font face=Arial>hi</td></table><![if !vml]><img src=cid:x>"), Flags::default(), 8).await;
    // A long thread, more nodes than a page of the reading pane.
    for i in 0..30u32 {
        let reply = (i > 0).then(|| format!("big{}@x", i - 1));
        put(inbox, mime(if i == 0 { "Big" } else { "RE: Big" }, Some(&format!("big{i}@x")), reply.as_deref(), a, b, 9, "<p>big</p>"), Flags::default(), 9).await;
    }

    let m = Mailbox { e, cookies, canary };
    let rows = m.rows("inbox").await;
    assert_eq!(rows.len(), 6, "{rows:#?}");
    for row in &rows {
        let topic = &row["ConversationTopic"];
        // The row the client compares the loaded conversation with: the change time is there (the client reloads without it).
        assert!(row["LastModifiedTime"].is_string(), "{topic}: {row}");
        assert!(row["LastDeliveryTime"].is_string(), "{topic}: {row}");
        let first = m.items(&row["ConversationId"], None, 20).await;
        assert_eq!(first["ResponseCode"], "NoError", "{topic}: {first}");
        let conv = &first["Conversation"];
        let nodes = conv["ConversationNodes"].as_array().unwrap();
        let loaded: usize = nodes.iter().map(|n| n["Items"].as_array().unwrap().len()).sum();
        let global = row["GlobalMessageCount"].as_u64().unwrap() as usize;
        if nodes.len() < 20 {
            assert_eq!(loaded, global, "{topic}: the row counts what the answer holds: {row} {conv}");
            assert_eq!(conv["TotalConversationNodesCount"], nodes.len(), "{topic}");
        } else {
            assert!(conv["TotalConversationNodesCount"].as_u64().unwrap() > nodes.len() as u64, "{topic}: {}", conv["TotalConversationNodesCount"]);
        }
        // The client feeds the sync state back; nothing changed, so the answer holds no change, and asking in full gives the same.
        let sync = conv["SyncState"].as_str().unwrap_or_default().to_owned();
        let full = m.items(&row["ConversationId"], None, 20).await;
        assert_eq!(first, full, "{topic}: the same question twice");
        let again = m.items(&row["ConversationId"], Some(&sync), 20).await;
        assert_eq!(again["ResponseCode"], "NoError", "{topic}: {again}");
        assert_eq!(again["Conversation"]["SyncState"], conv["SyncState"], "{topic}: the sync state of an unchanged conversation");
        // The rows do not change either.
    }
    assert_eq!(m.rows("inbox").await, rows);
}

/// "Show as: Messages" and every folder the client lists as messages (Junk Email) ask `FindItem` with `ShapeName` `MailListItem` over an
/// `IdOnly` base shape; the named shape supplies the row's properties (`WellKnownShapes.MailListItem`). Without it the rows were blank.
#[tokio::test]
async fn message_list_rows_carry_the_mail_list_item_shape_in_every_folder() {
    let e = env().await;
    let cookies = logon(&e, "bob@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let store = e.state.store.clone();
    let aid = store.account_by_address("bob@example.test").await.unwrap().unwrap().id;
    let at = Some(Utc.with_ymd_and_hms(2026, 11, 3, 10, 0, 0).unwrap());
    for role in [FolderRole::Inbox, FolderRole::JunkEmail] {
        let f = store.folder_by_role(aid, role).await.unwrap().id;
        let raw = mime("Win a prize", Some("j1@x"), None, "alice@example.test", "bob@example.test", 3, "<p>Hello there, claim it</p>");
        store.append_message(aid, f, &raw, Flags::SEEN, &[], at).await.unwrap();
    }
    let m = Mailbox { e, cookies, canary };
    for folder in ["inbox", "junkemail"] {
        let find = |shape: Value, name: Option<&str>| {
            let mut b = json!({"__type": "FindItemRequest:#Exchange", "ItemShape": shape, "Traversal": "Shallow",
                "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": folder}],
                "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 25}});
            if let Some(n) = name {
                b["ShapeName"] = json!(n);
            }
            let m = &m;
            async move {
                let r = m.call("FindItem", b).await;
                r["ResponseMessages"]["Items"][0]["RootFolder"]["Items"][0].clone()
            }
        };
        let row = find(json!({"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"}), Some("MailListItem")).await;
        let default = find(json!({"__type": "ItemResponseShape:#Exchange", "BaseShape": "Default"}), None).await;
        for k in ["Subject", "From", "Preview", "DateTimeReceived", "ItemClass", "Size"] {
            assert!(!row[k].is_null(), "{folder}: {k} missing in {row}");
        }
        assert_eq!(row["Subject"], "Win a prize");
        for k in ["Subject", "IsRead"] {
            assert_eq!(row[k], default[k], "{folder}: {k}");
        }
        // The list row carries the participant unresolved (`OneOff`, as the lab does), the address and name are the same.
        assert_eq!(row["From"]["Mailbox"]["EmailAddress"], default["From"]["Mailbox"]["EmailAddress"]);
        assert_eq!(row["From"]["Mailbox"]["Name"], default["From"]["Mailbox"]["Name"]);
        assert_eq!(row["From"]["Mailbox"]["MailboxType"], "OneOff");
        assert_eq!(row["IsRead"], true);
        assert!(row["Preview"].as_str().unwrap().contains("Hello there"), "{row}");
        // An unknown name leaves the client's own shape.
        let plain = find(json!({"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"}), Some("NoSuchShape")).await;
        assert!(plain["Subject"].is_null(), "{plain}");
        // Every property of the shape that exmail keeps is in the row (`WellKnownShapes.MailListItem`).
        let missing: Vec<&str> = ["ItemId", "ParentFolderId", "ConversationId", "Subject", "Importance", "Sensitivity", "DateTimeReceived", "DateTimeCreated", "DateTimeSent",
            "LastModifiedTime", "HasAttachments", "IsDraft", "IsSubmitted", "ItemClass", "From", "Sender", "InstanceKey", "Size", "IsRead", "Preview", "DisplayTo",
            "IsDeliveryReceiptRequested", "IsReadReceiptRequested", "IconIndex", "Categories", "Flag"]
            .into_iter()
            .filter(|k| row[*k].is_null())
            .collect();
        // Exchange leaves out a default icon and an empty category list, and the delivery-report property of a message that was
        // not written by a client of the organization (lab: rows of mail delivered over SMTP lack it).
        assert_eq!(missing, ["IsDeliveryReceiptRequested", "IconIndex", "Categories"], "{folder}: {row}");
    }
    // The shapes of the other actions.
    let g = m.call("GetFolder", json!({"__type": "GetFolderRequest:#Exchange", "ShapeName": "Folder", "FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "IdOnly"},
        "FolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "junkemail"}]})).await;
    let f = &g["ResponseMessages"]["Items"][0]["Folders"][0];
    assert_eq!(f["DisplayName"], "Junk Email", "{g}");
    assert_eq!(f["TotalCount"], 1, "{g}");
    assert!(f["FolderClass"].is_string() && f["UnreadCount"].is_number(), "{g}");
}
