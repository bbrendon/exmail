//! Outlook's search box over EWS: the four search operations, the query language and the shape of the answer.

use crate::kql::{self, Expr, Field};
use crate::tests::{Env, all, call, call_as, env, first, folder_id, subjects};
use chrono::{DateTime, TimeZone, Utc};
use ex_rules::ids::{MailboxIdentity, fid_for_folder_row, mid_for_item_row};
use ex_store::{Account, Flags, FolderRole, Item};

const SESSION: &str = "6f1c1c5e-5a55-4c55-9d0c-0123456789ab";

async fn account(e: &Env) -> Account {
    e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap()
}

fn mail(from: &str, to: &str, extra: &str, subject: &str, body: &str) -> Vec<u8> {
    format!("From: {from}\r\nTo: {to}\r\n{extra}Subject: {subject}\r\nDate: Mon, 05 Jan 2026 10:00:00 +0000\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n").into_bytes()
}

fn with_file(subject: &str, name: &str) -> Vec<u8> {
    format!("From: Carol <carol@ext.test>\r\nTo: alice@example.test\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"B\"\r\n\r\n--B\r\nContent-Type: text/plain\r\n\r\nsee file\r\n--B\r\nContent-Type: application/pdf; name=\"{name}\"\r\nContent-Disposition: attachment; filename=\"{name}\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQK\r\n--B--\r\n").into_bytes()
}

async fn put(e: &Env, role: FolderRole, raw: &[u8], flags: Flags, at: DateTime<Utc>) -> Item {
    let a = account(e).await;
    let f = e.state.store.folder_by_role(a.id, role).await.unwrap();
    e.state.store.append_message(a.id, f.id, raw, flags, &[], Some(at)).await.unwrap()
}

fn day(d: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, d, 12, 0, 0).unwrap()
}

/// The request as Outlook builds it: element order and constants.
fn outlook(query: &str, folder: &str, offset: i64, count: i64) -> String {
    let query = query.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!(
        r#"<m:ExecuteSearch><m:ApplicationId>Outlook</m:ApplicationId><m:Scenario>MailSearch</m:Scenario><m:SearchSessionId>{SESSION}</m:SearchSessionId><m:SearchScope><t:PrimaryMailboxSearchScope>{folder}<t:IsDeepTraversal>true</t:IsDeepTraversal></t:PrimaryMailboxSearchScope></m:SearchScope><m:Query>{query}</m:Query><m:ResultRowCount>{count}</m:ResultRowCount><m:ResultRowOffset>{offset}</m:ResultRowOffset><m:MaxResultsCountHint>250</m:MaxResultsCountHint><m:IdFormat>HexEntryId</m:IdFormat><m:ItemTypes>MailItems</m:ItemTypes><m:PropertySetName>Outlook16</m:PropertySetName></m:ExecuteSearch>"#
    )
}

/// The subjects a query finds in the whole mailbox, sorted.
async fn find(e: &Env, query: &str) -> Vec<String> {
    let (d, text) = call(e, &outlook(query, "", 0, 25)).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{query}: {text}");
    let mut s = subjects(&d);
    s.sort();
    s
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02X}")).collect()
}

#[tokio::test]
async fn outlook_finds_a_message_and_can_open_it_by_its_mapi_entry_id() {
    let e = env().await;
    let item = put(&e, FolderRole::Inbox, &mail("Bob Example <bob@example.test>", "alice@example.test", "Cc: Dan <dan@ext.test>\r\n", "RE: quarterly budget", "the numbers are here"), Flags::default(), day(5)).await;
    let (_, text) = call(&e, &outlook("budg", "", 0, 25)).await;
    // Outlook compares the names as written: no prefix from the response element down.
    let body = &text[text.find("<s:Body").unwrap()..];
    for name in ["<ExecuteSearchResponse ", "<SearchResults>", "<Items ", "<Item xsi:type=\"Message\">", "<MoreResultsAvailable ", "<SearchResultsCount "] {
        assert!(body.contains(name), "{name} missing: {body}");
    }
    assert!(!body.contains("<m:") && !body.contains("<t:"), "{body}");
    let a = account(&e).await;
    let id = MailboxIdentity::new(a.id, &a.primary_address, &a.display_name, "mail.example.test");
    let fid = fid_for_folder_row(item.folder_id);
    assert!(body.contains(&format!("<ItemId Id=\"{}\"/>", hex(&id.message_entry_id(fid, mid_for_item_row(item.id))))), "{body}");
    assert!(body.contains(&format!("<ParentFolderId Id=\"{}\"/>", hex(&id.folder_entry_id(fid)))), "{body}");
    // The order and values the lab writes.
    let order = [
        "<ItemId ", "<ParentFolderId ", "<ItemClass>IPM.Note<", "<Subject>RE: quarterly budget<", "<Sensitivity>Normal<", "<DateTimeReceived>2026-01-05T12:00:00Z<", "<Size>", "<Importance>Normal<",
        "<IsDraft>false<", "<DateTimeSent>", "<DateTimeCreated>", "<DisplayCc>Dan<", "<DisplayTo>Alice<", "<HasAttachments>false<", "<ExtendedProperty>", "<Value>quarterly budget<", "<LastModifiedTime>", "<ConversationId ",
        "<Preview>the numbers are here<", "<IconIndex>Default<", "<SearchKey>", "<SortKey>639032112000000000<", "<Sender><Mailbox><Name>Bob Example</Name><EmailAddress>bob@example.test</EmailAddress><RoutingType>EX</RoutingType></Mailbox></Sender>",
        "<ConversationIndex>", "<From>", "<IsRead>false<", "</Item></Items><MoreResultsAvailable ", "<RefinerTelemetryBatchId ", "<SearchResultsCount ", "<TotalResultsCount ", "<SearchTerms ", "<SearchTerm>budg<", "<QueryId ",
    ];
    let mut at = 0;
    for want in order {
        at = body[at..].find(want).unwrap_or_else(|| panic!("{want} not found after {at}: {body}")) + at;
    }
}

#[tokio::test]
async fn sessions_suggestions_and_errors_are_single_messages() {
    let e = env().await;
    let scope = "<m:SearchScope><t:PrimaryMailboxSearchScope><t:IsDeepTraversal>true</t:IsDeepTraversal></t:PrimaryMailboxSearchScope></m:SearchScope>";
    let start = |id: &str, warm: &str| format!("<m:StartSearchSession><m:SearchSessionId>{id}</m:SearchSessionId><m:WarmupOptions>{warm}</m:WarmupOptions><m:SuggestionTypes>Keywords People</m:SuggestionTypes>{scope}<m:IdFormat>HexEntryId</m:IdFormat><m:ApplicationId>Outlook</m:ApplicationId></m:StartSearchSession>");
    let suggest = |types: &str| format!("<m:GetSearchSuggestions><m:SearchSessionId>{SESSION}</m:SearchSessionId><m:Query>bu</m:Query><m:SuggestionTypes>{types}</m:SuggestionTypes><m:MaxSuggestionsCountPerSuggestionType>6</m:MaxSuggestionsCountPerSuggestionType></m:GetSearchSuggestions>");
    let end = format!("<m:EndSearchSession><m:SearchSessionId>{SESSION}</m:SearchSessionId></m:EndSearchSession>");
    for body in [start(SESSION, "All"), suggest("Keywords People"), end.clone(), end] {
        let (d, text) = call(&e, &body).await;
        assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");
        assert!(text.contains("Response ResponseClass=\"Success\" xmlns=") && !text.contains("ResponseMessages"), "{text}");
    }
    let nil = "00000000-0000-0000-0000-000000000000";
    let ok = outlook("x", "", 0, 25);
    let cases = [
        (start(nil, "All"), "The value specified for SessionId '00000000-0000-0000-0000-000000000000' is invalid"),
        (start(SESSION, "None"), "The specified WarmupOptions value 'None' is invalid. "),
        (suggest("None"), "The value specified for SuggestionType 'None' is invalid."),
        (ok.replace(SESSION, nil), "The value specified for SessionId '00000000-0000-0000-0000-000000000000' is invalid"),
        (ok.replace("MailItems", "None"), "The value specified for ItemTypesFilter 'None'is invalid."),
        (outlook("x", "", 0, -1), "The value specified for ResultRowCount '-1' is invalid."),
        (outlook("x", "", -1, 5), "The value specified for ResultRowOffset '-1' is invalid."),
        (ok.replace("HexEntryId", "StoreId"), "The specified IdFormat 'StoreId' is not supported for this operation."),
        (outlook("x", "<t:FolderScope/>", 0, 5), "The value specified for search scope 'PrimaryMailbox' is invalid."),
    ];
    for (body, message) in cases {
        let (d, text) = call(&e, &body).await;
        assert_eq!((first(&d, "ResponseCode").trimmed(), first(&d, "MessageText").text.as_str()), ("ErrorInvalidArgument", message), "{text}");
        assert!(text.contains("ResponseClass=\"Error\"") && text.contains("<DescriptiveLinkKey>0<") && !text.contains("SearchResults>"), "{text}");
    }
    let kind = |k: &str| ok.replace("PrimaryMailboxSearchScope", k);
    for (k, code) in [("CustomSearchScope", "ErrorSearchScopeDisabled"), ("SingleLargeArchiveSearchScope", "ErrorInvalidArgument"), ("LargeArchiveSearchScope", "NoError"), ("GroupSearchScope", "NoError")] {
        assert_eq!(first(&call(&e, &kind(k)).await.0, "ResponseCode").trimmed(), code, "{k}");
    }
}

#[tokio::test]
async fn fields_filter_the_property_they_name() {
    let e = env().await;
    let s = Flags::default();
    put(&e, FolderRole::Inbox, &mail("Bob Example <bob@example.test>", "alice@example.test", "Importance: high\r\n", "alpha budget", "gamma delta"), s, day(5)).await;
    put(&e, FolderRole::Inbox, &mail("Carol <carol@ext.test>", "alice@example.test", "Cc: Bob <bob@example.test>\r\n", "beta", "budget alpha from bob"), Flags::SEEN, day(6)).await;
    put(&e, FolderRole::Archive, &with_file("gamma", "zzreport.pdf"), Flags::FLAGGED, day(7)).await;
    let cases: &[(&str, &[&str])] = &[
        // Words: all of them, each the start of a word; quoted ones in a row (lab).
        ("alpha", &["alpha budget", "beta"]),
        ("alp BUDG", &["alpha budget", "beta"]),
        ("lpha", &[]),
        ("\"alpha budget\"", &["alpha budget"]),
        ("“budget alpha”", &["beta"]),
        ("alp*", &["alpha budget", "beta"]),
        ("*", &[]),
        // One field.
        ("subject:alpha", &["alpha budget"]),
        ("subject=alpha", &["alpha budget"]),
        ("body:budget", &["beta"]),
        ("from:bob", &["alpha budget"]),
        ("from:(bob@example.test)", &["alpha budget"]),
        ("From:\"Bob Example\"", &["alpha budget"]),
        ("cc:bob", &["beta"]),
        ("to:alice alpha", &["alpha budget", "beta"]),
        ("participants:bob", &["alpha budget", "beta"]),
        ("recipients:bob", &["beta"]),
        // The same field twice: either; with AND: both.
        ("subject:alpha subject:beta", &["alpha budget", "beta"]),
        ("subject:alpha AND subject:beta", &[]),
        ("from:bob from:carol", &["alpha budget", "beta", "gamma"]),
        ("subject:(alpha OR gamma)", &["alpha budget", "gamma"]),
        ("subject:(alpha gamma)", &[]),
        // Operators are upper case.
        ("alpha NOT gamma", &["beta"]),
        ("alpha -gamma", &["beta"]),
        // Lab: at most that many words between them, in either order.
        ("gamma NEAR(0) delta", &["alpha budget"]),
        ("delta NEAR gamma", &["alpha budget"]),
        ("from NEAR(1) budget", &["beta"]),
        ("\"alpha from\" NEAR(0) budget", &["beta"]),
        ("from NEAR(0) budget", &[]),
        ("NEAR", &[]),
        ("alpha NEAR(", &["alpha budget", "beta"]),
        ("gamma OR carol", &["alpha budget", "beta", "gamma"]),
        ("alpha and budget", &[]),
        ("(from:bob OR cc:bob) budget", &["alpha budget", "beta"]),
        ("NOT alpha", &["gamma"]),
        // Other properties.
        ("hasattachment:true", &["gamma"]),
        ("hasattachments:yes", &["gamma"]),
        ("attachment:zzrep", &["gamma"]),
        ("zzreport", &["gamma"]),
        ("importance:high", &["alpha budget"]),
        ("isread:no alpha", &["alpha budget"]),
        ("isread:true", &["beta"]),
        ("isflagged:true", &["gamma"]),
        ("kind:email", &["alpha budget", "beta", "gamma"]),
        ("kind:meetings", &[]),
        ("received:2026-01-06", &["beta"]),
        ("received>=2026-01-06", &["beta", "gamma"]),
        ("received>2026-01-06", &["gamma"]),
        ("received<1/6/2026", &["alpha budget"]),
        ("received<=2026-01-06", &["alpha budget", "beta"]),
        ("received:2026-01-06..2026-01-07", &["beta", "gamma"]),
        ("received:today", &[]),
        ("size>1", &["alpha budget", "beta", "gamma"]),
        ("size<10", &[]),
        // What is not a keyword is a word, and so is a keyword without a value.
        ("bogus:alpha", &[]),
        ("alpha subject:", &[]),
        // Unbalanced text is read as far as it goes.
        ("(alpha", &["alpha budget", "beta"]),
        ("\"alpha bud", &["alpha budget"]),
        ("alpha)", &["alpha budget", "beta"]),
    ];
    for indexed in [false, true] {
        if indexed {
            crate::enable_search_index(&e.state.store).await.unwrap();
            let mut after = 0;
            while let (_, Some(last)) = e.state.store.index_pending(after, 100).await.unwrap() {
                after = last;
            }
        }
        for (query, want) in cases {
            assert_eq!(find(&e, query).await, *want, "{query} (index: {indexed})");
        }
    }
}

#[tokio::test]
async fn the_scope_decides_which_folders_are_searched() {
    let e = env().await;
    for (role, name) in [(FolderRole::Inbox, "in"), (FolderRole::SentItems, "sent"), (FolderRole::DeletedItems, "deleted"), (FolderRole::JunkEmail, "junk")] {
        put(&e, role, &mail("Bob <bob@example.test>", "alice@example.test", "", &format!("needle {name}"), "x"), Flags::default(), day(5)).await;
    }
    let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let bob_inbox = e.state.store.folder_by_role(bob.id, FolderRole::Inbox).await.unwrap();
    e.state.store.append_message(bob.id, bob_inbox.id, &mail("x@example.test", "bob@example.test", "", "needle bob", "x"), Flags::default(), &[], None).await.unwrap();
    assert_eq!(find(&e, "needle").await, ["needle in", "needle sent"]);
    let mut with_deleted = subjects(&call(&e, &outlook("needle", "", 0, 25).replace("<m:ItemTypes>", "<m:IncludeDeleted>true</m:IncludeDeleted><m:ItemTypes>")).await.0);
    with_deleted.sort();
    assert_eq!(with_deleted, ["needle deleted", "needle in", "needle sent"]);
    let known = |n: &str| format!(r#"<t:FolderScope><t:WellKnownFolder Id="{n}"/></t:FolderScope>"#);
    for (name, want) in [("junkemail", "needle junk"), ("deleteditems", "needle deleted"), ("inbox", "needle in")] {
        assert_eq!(subjects(&call(&e, &outlook("needle", &known(name), 0, 25)).await.0), [want]);
    }
    // A folder by its entry id, as Outlook knows it, and its subfolders.
    let a = account(&e).await;
    let id = MailboxIdentity::new(a.id, &a.primary_address, &a.display_name, "mail.example.test");
    let inbox = e.state.store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let sub = e.state.store.create_folder(a.id, inbox.id, "Sub", "IPF.Note").await.unwrap();
    e.state.store.append_message(a.id, sub.id, &mail("x@example.test", "alice@example.test", "", "needle sub", "x"), Flags::default(), &[], Some(day(4))).await.unwrap();
    let by_id = |h: &str| format!(r#"<t:FolderScope><t:FolderId Id="{h}"/></t:FolderScope>"#);
    let entry = hex(&id.folder_entry_id(fid_for_folder_row(inbox.id)));
    let request = outlook("needle", &by_id(&entry), 0, 25);
    assert_eq!(subjects(&call(&e, &request).await.0), ["needle in", "needle sub"]);
    assert_eq!(subjects(&call(&e, &request.replace("IsDeepTraversal>true", "IsDeepTraversal>false")).await.0), ["needle in"]);
    // The EWS id format names folders by EWS ids.
    let ews = outlook("needle", &by_id(&folder_id(&e, "inbox").await), 0, 25).replace("HexEntryId", "EwsId");
    let (d, _) = call(&e, &ews).await;
    assert_eq!(subjects(&d), ["needle in", "needle sub"]);
    assert!(first(&d, "ItemId").attr("ChangeKey").is_some());
    // Another mailbox's folder, and text that is no id.
    let other = MailboxIdentity::new(bob.id, "bob@example.test", "Bob", "mail.example.test");
    for bad in [hex(&other.folder_entry_id(fid_for_folder_row(bob_inbox.id))), hex(&id.folder_entry_id(fid_for_folder_row(bob_inbox.id))), "zz".into(), "é".into(), String::new(), "00".repeat(5000)] {
        let (st, text, _) = call_as(&e, "alice@example.test", &outlook("needle", &by_id(&bad), 0, 25)).await;
        assert!(st.is_success() && text.contains("ResponseClass=\"Error\"") && !text.contains("needle"), "{bad:.80}: {text}");
    }
}

#[tokio::test]
async fn pages_are_newest_first_and_say_whether_there_is_more() {
    let e = env().await;
    for n in 0..60u32 {
        let role = if n % 2 == 0 { FolderRole::Inbox } else { FolderRole::SentItems };
        put(&e, role, &mail("Bob <bob@example.test>", "alice@example.test", "", &format!("page {n:02}"), "x"), Flags::default(), day(1) + chrono::Duration::hours(i64::from(n))).await;
    }
    let mut seen = Vec::new();
    // A first page holds 25 rows at most, a later one up to 200 (ExecuteSearchSettings).
    for (offset, count, rows, more) in [(0, 100, 25, "true"), (25, 25, 25, "true"), (50, 100, 10, "false")] {
        let (d, _) = call(&e, &outlook("page", "", offset, count)).await;
        assert_eq!((first(&d, "SearchResultsCount").trimmed(), first(&d, "MoreResultsAvailable").trimmed()), (rows.to_string().as_str(), if more == "true" { "true" } else { "false" }));
        seen.extend(subjects(&d));
    }
    assert_eq!(seen, (0..60).rev().map(|n| format!("page {n:02}")).collect::<Vec<_>>());
    // Lab: an empty query only warms up; no rows asked for; an offset past the limit; nothing found.
    for (q, offset, count, more) in [("", 0, 25, "true"), ("page", 0, 0, "true"), ("page", 1001, 25, "false"), ("nosuchword", 0, 25, "false")] {
        let (d, text) = call(&e, &outlook(q, "", offset, count)).await;
        assert_eq!((first(&d, "SearchResultsCount").trimmed(), first(&d, "MoreResultsAvailable").trimmed()), ("0", more), "{q} {text}");
        assert!(!text.contains("<Items"), "{text}");
    }
}

#[tokio::test]
async fn flags_categories_tasks_and_refiners() {
    let e = env().await;
    let a = account(&e).await;
    let inbox = e.state.store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    e.state.store.append_message(a.id, inbox.id, &mail("Bob <bob@example.test>", "alice@example.test", "", "marked thing", "x"), Flags::FLAGGED, &["Red zz".to_owned()], Some(day(5))).await.unwrap();
    e.state.store.append_message(a.id, inbox.id, &with_file("thing file", "a.pdf"), Flags::default(), &[], Some(day(4))).await.unwrap();
    let tasks = e.state.store.folder_by_role(a.id, FolderRole::Tasks).await.unwrap();
    let new = |class: &str, subject: &str| ex_store::NewItem { item_class: class.into(), subject: subject.into(), ..Default::default() };
    e.state.store.create_item(a.id, tasks.id, ex_store::NewItem { props: serde_json::json!({"subject": "thing task", "body": {"kind": "html", "text": "<p>a taskbody</p>"}}), ..new("IPM.Task", "thing task") }).await.unwrap();
    let contacts = e.state.store.folder_by_role(a.id, FolderRole::Contacts).await.unwrap();
    e.state.store.create_item(a.id, contacts.id, new("IPM.Contact", "thing person")).await.unwrap();
    // Lab: a task is found by a mail search, a contact is not.
    assert_eq!(find(&e, "thing").await, ["marked thing", "thing file", "thing task"]);
    let (_, text) = call(&e, &outlook("thing kind:tasks", "", 0, 25)).await;
    assert!(text.contains("<Item xsi:type=\"TaskType\">") && !text.contains("<IsRead>") && !text.contains("<Sender>"), "{text}");
    // Lab: free text finds a category and the text of a task, which the index does not hold.
    crate::enable_search_index(&e.state.store).await.unwrap();
    while let (n, Some(_)) = e.state.store.index_pending(0, 100).await.unwrap() {
        assert!(n > 0);
    }
    assert_eq!(find(&e, "thing red").await, ["marked thing"]);
    assert_eq!(find(&e, "taskbody").await, ["thing task"]);
    assert_eq!(find(&e, "thing isread:true").await, ["thing task"]);
    for q in ["category:red", "category:\"Red zz\"", "category:(red zz)"] {
        assert_eq!(find(&e, q).await, ["marked thing"], "{q}");
    }
    let (_, text) = call(&e, &outlook("marked", "", 0, 25)).await;
    assert!(text.contains("<Categories><String>Red zz</String></Categories><Importance>") && text.contains("<Flag><FlagStatus>Flagged</FlagStatus>"), "{text}");
    let request = outlook("thing", "", 0, 25).replace("<m:ItemTypes>", "<m:RetrieveRefiners>true</m:RetrieveRefiners><m:ItemTypes>");
    let (d, _) = call(&e, &request).await;
    let refiners: Vec<(String, String)> = all(&d, "SearchRefiner").iter().map(|r| (first(r, "RefinerQuery").trimmed().to_owned(), first(r, "ResultCount").trimmed().to_owned())).collect();
    assert_eq!(refiners.len(), 4, "{refiners:?}");
    let picked = |q: &str| request.replace("<m:ItemTypes>", &format!("<m:SearchRefiners><t:SearchRefiner><t:RefinerQuery>{q}</t:RefinerQuery></t:SearchRefiner></m:SearchRefiners><m:ItemTypes>"));
    for (q, n) in &refiners {
        assert_eq!(subjects(&call(&e, &picked(q)).await.0).len().to_string(), *n, "{q}");
    }
}

#[tokio::test]
async fn an_archive_scope_searches_the_archive_mailbox() {
    let e = env().await;
    let a = account(&e).await;
    let guid = uuid::Uuid::new_v4();
    let link = e.state.store.enable_archive(a.id, Some(guid), "Online Archive").await.unwrap();
    // The folders in use are below the top of the archive; its Inbox is not (`provision_archive_tree`).
    let top = e.state.store.folder_by_role(link.archive_id, FolderRole::MsgFolderRoot).await.unwrap();
    let inbox = e.state.store.create_folder(link.archive_id, top.id, "2024", "IPF.Note").await.unwrap();
    let item = e.state.store.append_message(link.archive_id, inbox.id, &mail("Bob <bob@example.test>", "alice@example.test", "", "needle archived", "x"), Flags::default(), &[], Some(day(5))).await.unwrap();
    put(&e, FolderRole::Inbox, &mail("Bob <bob@example.test>", "alice@example.test", "", "needle primary", "x"), Flags::default(), day(5)).await;
    assert_eq!(find(&e, "needle").await, ["needle primary"]);
    let at = e.state.store.account(link.archive_id).await.unwrap();
    let id = MailboxIdentity::new(at.id, &at.primary_address, &at.display_name, "mail.example.test");
    let request = |kind: &str, inner: &str| {
        outlook("needle", inner, 0, 25).replace("PrimaryMailboxSearchScope", kind)
    };
    let folder = format!(r#"<t:FolderScope><t:FolderId Id="{}"/></t:FolderScope>"#, hex(&id.folder_entry_id(fid_for_folder_row(inbox.id))));
    let named = format!("<t:MailboxGuid>{guid}</t:MailboxGuid>");
    for (kind, inner) in [("LargeArchiveSearchScope", ""), ("SingleLargeArchiveSearchScope", folder.as_str()), ("SingleLargeArchiveSearchScope", named.as_str())] {
        let (d, text) = call(&e, &request(kind, inner)).await;
        assert_eq!(subjects(&d), ["needle archived"], "{kind} {inner}: {text}");
        assert_eq!(first(&d, "ItemId").attr("Id").unwrap(), hex(&id.message_entry_id(fid_for_folder_row(inbox.id), mid_for_item_row(item.id))));
    }
    let wrong = format!("<t:MailboxGuid>{}</t:MailboxGuid>", uuid::Uuid::new_v4());
    let (d, _) = call(&e, &request("SingleLargeArchiveSearchScope", &wrong)).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "ErrorInvalidArchiveMailboxGuid");
}

#[test]
fn hostile_queries_are_bounded_and_never_panic() {
    let zone = ex_cal::Zone::utc();
    let now = Utc.with_ymd_and_hms(2026, 1, 7, 12, 0, 0).unwrap();
    let bits = ["(", ")", "\"", "AND", "OR", "NOT", "-", "+", ":", "NEAR(2)", "NEAR", "subject:", "received:", "received>", "size:", "..", "*", " ", "é", "日本", "from:(", "a", "\u{0}", "9999-12-31", "0001-01-01", "99999999999999999999", "=", "<>", "\u{301}", "ß"];
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    for _ in 0..20_000 {
        let mut q = String::new();
        for _ in 0..(x % 14) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            q.push_str(bits[(x % bits.len() as u64) as usize]);
        }
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        if let Some(p) = kql::parse(&q, &zone, now) {
            p.root.index_sets();
        }
    }
    for q in ["(".repeat(100_000), "NOT ".repeat(50_000), "a OR ".repeat(50_000), "subject:(".repeat(20_000), "\"".repeat(9999), "-".repeat(9999), ")".repeat(9999)] {
        let _ = kql::parse(&q, &zone, now);
    }
}

#[test]
fn search_terms_and_dates() {
    let zone = ex_cal::Zone::iana("America/Los_Angeles").unwrap();
    let now = Utc.with_ymd_and_hms(2026, 1, 8, 3, 0, 0).unwrap(); // Wednesday the 7th, 19:00 there.
    let parse = |q: &str| kql::parse(q, &zone, now).unwrap();
    // Lab: what is negated and a file name are no terms, an address is one.
    assert_eq!(parse("Budget NOT old from:bob@x.test attachment:rep subject:\"two words\"").terms, ["budget", "bob@x.test", "two", "words"]);
    let at = |m, d| Some(Utc.with_ymd_and_hms(2026, m, d, 8, 0, 0).unwrap());
    let last_year = |m, d| Some(Utc.with_ymd_and_hms(2025, m, d, 8, 0, 0).unwrap());
    assert_eq!(parse("received:today").root, Expr::Received(at(1, 7), at(1, 8)));
    assert_eq!(parse("received:yesterday").root, Expr::Received(at(1, 6), at(1, 7)));
    assert_eq!(parse("received:\"this week\"").root, Expr::Received(at(1, 4), at(1, 11)));
    assert_eq!(parse("sent:\"last month\"").root, Expr::Sent(last_year(12, 1), at(1, 1)));
    assert_eq!(parse("received>=\"1/7/2026 12:00:00 AM\"").root, Expr::Received(at(1, 7), None));
    // Lab: not a date Exchange knows, so words.
    assert!(matches!(parse("received:\"last week\"").root, Expr::And(_)));
    assert_eq!(parse("subject:a-b").root, Expr::Text(Field::Subject, vec!["a".into(), "b".into()]));
}
