//! Rules the OWA messages view showed against the lab: the order of rows with equal sort keys, the last verb of an answered
//! message, EX participants of Sent Items, `IsDeliveryReceiptRequested` and the HTML preview.

use crate::tests::{Env, all, call_as, codes, env, first};
use ex_store::{Flags, FolderRole};

const A: &str = "alice@example.test";
const B: &str = "bob@example.test";

async fn send(e: &Env, from: &str, to: &str, subject: &str, body: &str) {
    let (_, text, d) = call_as(
        e,
        from,
        &format!(
            r#"<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:Items><t:Message><t:Subject>{subject}</t:Subject><t:Body BodyType="HTML">{body}</t:Body><t:ToRecipients><t:Mailbox><t:EmailAddress>{to}</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>"#
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
}

/// (ItemId, Subject) of the rows of a FindItem with `sort` (a `<m:SortOrder>` element or nothing).
async fn rows(e: &Env, user: &str, folder: &str, sort: &str) -> Vec<(String, String)> {
    let (_, text, d) = call_as(
        e,
        user,
        &format!(
            r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/></t:AdditionalProperties></m:ItemShape>{sort}<m:ParentFolderIds><t:DistinguishedFolderId Id="{folder}"/></m:ParentFolderIds></m:FindItem>"#
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    first(&d, "Items").children.iter().map(|i| (first(i, "ItemId").attr("Id").unwrap().to_owned(), i.t_text("Subject").unwrap_or_default().to_owned())).collect()
}

fn order(field: &str, dir: &str) -> String {
    format!(r#"<m:SortOrder><t:FieldOrder Order="{dir}"><t:FieldURI FieldURI="{field}"/></t:FieldOrder></m:SortOrder>"#)
}

fn ids_of(rows: &[(String, String)]) -> Vec<i64> {
    rows.iter().map(|r| crate::ids::decode_item(&r.0).unwrap().id).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn from_sort_uses_the_stored_ex_address_of_a_local_sender() {
    // For a sender of the organization those properties
    // hold the EX address (the legacy DN, "/o=..."), so the local sender sorts before every SMTP sender even though
    // EWS renders the SMTP address (`FromProperty.GetParticipantSmtpAddressPropertyDefinition`).
    let e = env().await;
    let st = &e.state.store;
    let a = st.account_by_address(A).await.unwrap().unwrap();
    let inbox = st.folder_by_role(a.id, FolderRole::Inbox).await.unwrap().id;
    let at = Some(chrono::Utc::now());
    // bob is a mailbox; anna and zed are not.
    for (n, from) in [(1, "bob@example.test"), (2, "anna@other.test"), (3, "zed@other.test")] {
        let raw = format!("From: {from}\r\nSender: {from}\r\nTo: {A}\r\nSubject: m{n}\r\nMessage-ID: <m{n}@t>\r\n\r\nb\r\n");
        st.append_message(a.id, inbox, raw.as_bytes(), Flags::SEEN, &[], at).await.unwrap();
    }
    for field in ["message:From", "message:Sender"] {
        let got: Vec<String> = rows(&e, A, "inbox", &order(field, "Ascending")).await.into_iter().map(|r| r.1).collect();
        // The EX address starts with '/', before every SMTP address; anna then zed. Sorted by the SMTP addresses
        // alone the order would be anna, bob, zed.
        assert_eq!(got, ["m1", "m2", "m3"], "{field}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rows_with_equal_keys_follow_the_direction_of_the_sort() {
    // Lab: sorted ascending the rows with equal keys are oldest first, sorted descending newest first (the view reads the
    // index of the sort columns plus the message's creation order backwards).
    let e = env().await;
    let st = &e.state.store;
    let a = st.account_by_address(A).await.unwrap().unwrap();
    let inbox = st.folder_by_role(a.id, FolderRole::Inbox).await.unwrap().id;
    let same = chrono::Utc::now();
    for n in 0..4 {
        let raw = format!("From: x@example.test\r\nSubject: same\r\nImportance: high\r\nMessage-ID: <t{n}@t>\r\n\r\nb\r\n");
        st.append_message(a.id, inbox, raw.as_bytes(), Flags(0), &[], Some(same)).await.unwrap();
    }
    for field in ["message:From", "item:Subject", "item:Importance", "item:DateTimeReceived"] {
        let asc = ids_of(&rows(&e, A, "inbox", &order(field, "Ascending")).await);
        let desc = ids_of(&rows(&e, A, "inbox", &order(field, "Descending")).await);
        assert_eq!(asc.len(), 4);
        let mut sorted = asc.clone();
        sorted.sort_unstable();
        assert_eq!(asc, sorted, "{field} ascending: ties oldest first");
        sorted.reverse();
        assert_eq!(desc, sorted, "{field} descending: ties newest first");
    }
    // A request that filters (general path) answers as the one that does not (fast path) for a delivery-time sort.
    let sort = order("item:DateTimeReceived", "Descending");
    let restriction = r#"<m:Restriction><t:Not><t:IsEqualTo><t:FieldURI FieldURI="item:Subject"/><t:FieldURIOrConstant><t:Constant Value="none"/></t:FieldURIOrConstant></t:IsEqualTo></t:Not></m:Restriction>"#;
    let slow = rows(&e, A, "inbox", &format!("{restriction}{sort}")).await;
    assert_eq!(ids_of(&slow), ids_of(&rows(&e, A, "inbox", &sort).await));
}

async fn verb_of(e: &Env, user: &str, id: &str) -> Option<String> {
    let (_, text, d) = call_as(
        e,
        user,
        &format!(
            r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:IconIndex"/><t:ExtendedFieldURI PropertyTag="0x1081" PropertyType="Integer"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let icon = all(&d, "IconIndex").first().map(|n| n.trimmed().to_owned()).unwrap_or_default();
    all(&d, "Value").first().map(|n| format!("{}/{icon}", n.trimmed()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sending_an_answer_records_the_verb_on_the_original() {
    let e = env().await;
    for (n, kind, want) in [(1, "ReplyToItem", "102/MailReplied"), (2, "ReplyAllToItem", "103/MailReplied"), (3, "ForwardItem", "104/MailForwarded")] {
        send(&e, B, A, &format!("orig{n}"), "<p>hello</p>").await;
        let id = rows(&e, A, "inbox", "").await.into_iter().find(|r| r.1 == format!("orig{n}")).unwrap().0;
        assert_eq!(verb_of(&e, A, &id).await, None);
        let to = if kind == "ForwardItem" { r#"<t:ToRecipients><t:Mailbox><t:EmailAddress>bob@example.test</t:EmailAddress></t:Mailbox></t:ToRecipients>"# } else { "" };
        // The draft of the answer does not touch the original.
        let (_, text, d) = call_as(
            &e,
            A,
            &format!(r#"<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:{kind}><t:ReferenceItemId Id="{id}"/>{to}<t:NewBodyContent BodyType="Text">ok</t:NewBodyContent></t:{kind}></m:Items></m:CreateItem>"#),
        )
        .await;
        assert_eq!(codes(&d), vec!["NoError"], "{text}");
        assert_eq!(verb_of(&e, A, &id).await, None, "{kind}: a draft is not an answer");
        let item = first(&d, "ItemId");
        let (draft, ck) = (item.attr("Id").unwrap().to_owned(), item.attr("ChangeKey").unwrap_or("x").to_owned());
        let (_, text, d) = call_as(&e, A, &format!(r#"<m:SendItem SaveItemToFolder="true"><m:ItemIds><t:ItemId Id="{draft}" ChangeKey="{ck}"/></m:ItemIds></m:SendItem>"#)).await;
        assert_eq!(codes(&d), vec!["NoError"], "{text}");
        assert_eq!(verb_of(&e, A, &id).await.as_deref(), Some(want), "{kind}");
    }
    // A reply sent in one call (no draft) records it too.
    send(&e, B, A, "orig4", "<p>hello</p>").await;
    let id = rows(&e, A, "inbox", "").await.into_iter().find(|r| r.1 == "orig4").unwrap().0;
    let (_, text, d) = call_as(&e, A, &format!(r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:ReplyAllToItem><t:ReferenceItemId Id="{id}"/><t:NewBodyContent BodyType="Text">ok</t:NewBodyContent></t:ReplyAllToItem></m:Items></m:CreateItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert_eq!(verb_of(&e, A, &id).await.as_deref(), Some("103/MailReplied"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sent_items_carry_ex_participants_that_resolve_back() {
    let e = env().await;
    send(&e, A, B, "to bob", "<p>x</p>").await;
    let sent = rows(&e, A, "sentitems", "").await;
    let get = |id: &str| format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    let (_, text, d) = call_as(&e, A, &get(&sent[0].0)).await;
    let from = first(first(&d, "From"), "Mailbox");
    assert_eq!(from.t_text("RoutingType"), Some("EX"), "{text}");
    let dn = from.t_text("EmailAddress").unwrap().to_owned();
    assert!(dn.starts_with("/O=FIRST ORGANIZATION/OU=EXCHANGE ADMINISTRATIVE GROUP (FYDIBOHF23SPDLT)/CN=RECIPIENTS/CN="), "{dn}");
    // The copy bob received is an SMTP message.
    let got = rows(&e, B, "inbox", "").await;
    let (_, _, d) = call_as(&e, B, &get(&got[0].0)).await;
    assert_eq!(first(first(&d, "From"), "Mailbox").t_text("RoutingType"), Some("SMTP"));
    // A message addressed to the EX address reaches the mailbox.
    let (_, text, d) = call_as(
        &e,
        B,
        &format!(r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:Message><t:Subject>answer</t:Subject><t:Body BodyType="Text">hi</t:Body><t:ToRecipients><t:Mailbox><t:Name>Alice</t:Name><t:EmailAddress>{dn}</t:EmailAddress><t:RoutingType>EX</t:RoutingType></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>"#),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert!(rows(&e, A, "inbox", "").await.iter().any(|r| r.1 == "answer"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_x500_proxy_address_resolves_ex_recipients_and_resolve_names() {
    // The legacyExchangeDN of the old organisation is an x500 proxy address; the recipient lookup finds the mailbox by it.
    let e = env().await;
    let a = e.state.store.account_by_address(A).await.unwrap().unwrap();
    let old = "/o=Old/ou=First Administrative Group/cn=Recipients/cn=alice";
    e.state.store.set_attr(a.id, "x500_addresses", old, ex_store::Source::Local).await.unwrap();
    let (_, text, d) = call_as(
        &e,
        B,
        &format!(r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:Message><t:Subject>old dn</t:Subject><t:Body BodyType="Text">hi</t:Body><t:ToRecipients><t:Mailbox><t:Name>Alice</t:Name><t:EmailAddress>{}</t:EmailAddress><t:RoutingType>EX</t:RoutingType></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>"#, old.to_ascii_uppercase()),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert!(rows(&e, A, "inbox", "").await.iter().any(|r| r.1 == "old dn"));
    // ResolveNames takes the DN (the old one and the one exmail derives) as the name.
    for dn in [old.to_owned(), ex_core::ids::legacy_dn(A)] {
        let (_, text, d) = call_as(&e, B, &format!(r#"<m:ResolveNames SearchScope="ActiveDirectory"><m:UnresolvedEntry>{dn}</m:UnresolvedEntry></m:ResolveNames>"#)).await;
        assert_eq!(codes(&d), vec!["NoError"], "{text}");
        assert_eq!(first(first(&d, "Resolution"), "Mailbox").t_text("EmailAddress"), Some(A), "{dn}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delivery_receipt_flag_only_on_messages_written_through_ews() {
    let e = env().await;
    let st = &e.state.store;
    let a = st.account_by_address(A).await.unwrap().unwrap();
    let inbox = st.folder_by_role(a.id, FolderRole::Inbox).await.unwrap().id;
    st.append_message(a.id, inbox, b"From: x@y.test\r\nTo: alice@example.test\r\nSubject: smtp\r\nMessage-ID: <s@y.test>\r\n\r\nb\r\n", Flags(0), &[], None).await.unwrap();
    send(&e, A, B, "ews", "<p>x</p>").await;
    for (folder, subject, want) in [("inbox", "smtp", false), ("sentitems", "ews", true)] {
        let id = rows(&e, A, folder, "").await.into_iter().find(|r| r.1 == subject).unwrap().0;
        let (_, _, d) = call_as(&e, A, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="message:IsDeliveryReceiptRequested"/><t:FieldURI FieldURI="message:IsReadReceiptRequested"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)).await;
        assert_eq!(!all(&d, "IsDeliveryReceiptRequested").is_empty(), want, "{subject}");
        assert_eq!(all(&d, "IsReadReceiptRequested").len(), 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn html_preview_has_a_blank_line_between_paragraphs() {
    let e = env().await;
    let st = &e.state.store;
    let a = st.account_by_address(A).await.unwrap().unwrap();
    let inbox = st.folder_by_role(a.id, FolderRole::Inbox).await.unwrap().id;
    let html = "<html><body><p>Hello <b>there</b>, see <a href=\"http://example.org/x\">this link</a>.</p><img src=\"http://images.example.org/pic.png\"><p>End</p></body></html>";
    let raw = format!("From: x@y.test\r\nSubject: h\r\nContent-Type: text/html; charset=utf-8\r\nMessage-ID: <h@y.test>\r\n\r\n{html}\r\n");
    st.append_message(a.id, inbox, raw.as_bytes(), Flags(0), &[], None).await.unwrap();
    st.append_message(a.id, inbox, b"From: x@y.test\r\nSubject: p\r\nMessage-ID: <p@y.test>\r\n\r\nHello,\r\n\r\nBye\r\n", Flags(0), &[], None).await.unwrap();
    for (subject, want) in [("h", "Hello there, see this link.\r\n\r\nEnd"), ("p", "Hello,\r\n\r\nBye")] {
        let id = rows(&e, A, "inbox", "").await.into_iter().find(|r| r.1 == subject).unwrap().0;
        let (_, _, d) = call_as(&e, A, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Preview"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)).await;
        assert_eq!(first(&d, "Preview").text, want);
    }
}

// ------------------------------------------------------------------ distribution lists

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn distribution_list_is_created_read_updated_and_listed() {
    // Members have a Key and the status Normal; a member added twice is
    // dropped; Append adds, Set replaces, Delete clears.
    let e = env().await;
    let (_, text, d) = call_as(
        &e,
        A,
        r#"<m:CreateItem><m:SavedItemFolderId><t:DistinguishedFolderId Id="contacts"/></m:SavedItemFolderId><m:Items><t:DistributionList><t:DisplayName>Team</t:DisplayName><t:Members>
        <t:Member><t:Mailbox><t:Name>Ann</t:Name><t:EmailAddress>ann@other.test</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></t:Mailbox></t:Member>
        <t:Member><t:Mailbox><t:Name>Ann again</t:Name><t:EmailAddress>ANN@other.test</t:EmailAddress></t:Mailbox></t:Member>
        <t:Member><t:Mailbox><t:EmailAddress>bob@example.test</t:EmailAddress></t:Mailbox></t:Member></t:Members></t:DistributionList></m:Items></m:CreateItem>"#,
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    let get = |id: String| {
        format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)
    };
    let (_, text, d) = call_as(&e, A, &get(id.clone())).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert!(text.contains("<t:DistributionList>"), "{text}");
    assert!(text.contains("<t:DisplayName>Team</t:DisplayName>"), "{text}");
    assert_eq!(text.matches("<t:Member ").count(), 2, "{text}");
    assert!(text.contains("<t:MailboxType>Mailbox</t:MailboxType>") && text.contains("<t:MailboxType>OneOff</t:MailboxType>"), "{text}");
    assert!(text.contains("<t:Status>Normal</t:Status>"), "{text}");
    // Append one, then clear.
    let (_, text, d) = call_as(
        &e,
        A,
        &format!(
            r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:AppendToItemField><t:FieldURI FieldURI="distributionlist:Members"/><t:DistributionList><t:Members><t:Member><t:Mailbox><t:EmailAddress>cy@other.test</t:EmailAddress></t:Mailbox></t:Member></t:Members></t:DistributionList></t:AppendToItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let (_, text, _) = call_as(&e, A, &get(id.clone())).await;
    assert_eq!(text.matches("<t:Member ").count(), 3, "{text}");
    let (_, text, d) = call_as(
        &e,
        A,
        &format!(
            r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:DeleteItemField><t:FieldURI FieldURI="distributionlist:Members"/></t:DeleteItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let (_, text, _) = call_as(&e, A, &get(id)).await;
    assert_eq!(text.matches("<t:Member ").count(), 0, "{text}");
    assert!(text.contains("<t:DisplayName>Team</t:DisplayName>"), "{text}");
}

// ---------------------------------------------------------------- read / delivery receipt requests

/// `(IsReadReceiptRequested, IsDeliveryReceiptRequested)` of an item; `None` when the element is absent.
async fn receipt_flags(e: &Env, user: &str, id: &str) -> (Option<bool>, Option<bool>) {
    let (_, text, d) = call_as(
        e,
        user,
        &format!(
            r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="message:IsReadReceiptRequested"/><t:FieldURI FieldURI="message:IsDeliveryReceiptRequested"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let value = |name: &str| all(&d, name).first().map(|n| n.trimmed() == "true");
    (value("IsReadReceiptRequested"), value("IsDeliveryReceiptRequested"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receipt_requests_are_read_from_the_mime_headers() {
    let e = env().await;
    let st = &e.state.store;
    let a = st.account_by_address(A).await.unwrap().unwrap();
    let inbox = st.folder_by_role(a.id, FolderRole::Inbox).await.unwrap().id;
    let asked = "From: x@y.test\r\nTo: alice@example.test\r\nSubject: asked\r\nMessage-ID: <a@y.test>\r\nDisposition-Notification-To: <x@y.test>\r\nReturn-Receipt-To: <x@y.test>\r\n\r\nb\r\n";
    st.append_message(a.id, inbox, asked.as_bytes(), Flags(0), &[], None).await.unwrap();
    let plain = "From: x@y.test\r\nTo: alice@example.test\r\nSubject: plain\r\nMessage-ID: <p@y.test>\r\n\r\nb\r\n";
    st.append_message(a.id, inbox, plain.as_bytes(), Flags(0), &[], None).await.unwrap();
    let found = rows(&e, A, "inbox", "").await;
    let id_of = |s: &str| found.iter().find(|r| r.1 == s).unwrap().0.clone();
    assert_eq!(receipt_flags(&e, A, &id_of("asked")).await, (Some(true), Some(true)));
    // A message delivered without a request has IsReadReceiptRequested false (the computed MailFlags property always
    // exists) but no PidTagOriginatorDeliveryReportRequested, so IsDeliveryReceiptRequested is omitted.
    assert_eq!(receipt_flags(&e, A, &id_of("plain")).await, (Some(false), None));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn created_messages_store_receipt_requests_and_update_them() {
    let e = env().await;
    let (_, text, d) = call_as(
        &e,
        A,
        r#"<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="drafts"/></m:SavedItemFolderId><m:Items><t:Message><t:Subject>receipts</t:Subject><t:Body BodyType="Text">b</t:Body><t:IsReadReceiptRequested>true</t:IsReadReceiptRequested><t:IsDeliveryReceiptRequested>true</t:IsDeliveryReceiptRequested><t:ToRecipients><t:Mailbox><t:EmailAddress>bob@example.test</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>"#,
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    assert_eq!(receipt_flags(&e, A, &id).await, (Some(true), Some(true)));
    // Both requests are written as the MIME headers Exchange converts them from and to.
    let (_, _, d) = call_as(
        &e,
        A,
        &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:IncludeMimeContent>true</t:IncludeMimeContent></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#),
    )
    .await;
    let raw = String::from_utf8(base64::Engine::decode(&base64::engine::general_purpose::STANDARD, first(&d, "MimeContent").trimmed()).unwrap()).unwrap().to_ascii_lowercase();
    assert!(raw.contains("disposition-notification-to: <alice@example.test>"), "{raw}");
    assert!(raw.contains("return-receipt-to: <alice@example.test>"), "{raw}");
    // Setting them false keeps the delivery-report property (a message written by a client has it) and clears the headers.
    let set = |read: bool, delivery: bool| {
        format!(
            r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="message:IsReadReceiptRequested"/><t:Message><t:IsReadReceiptRequested>{read}</t:IsReadReceiptRequested></t:Message></t:SetItemField><t:SetItemField><t:FieldURI FieldURI="message:IsDeliveryReceiptRequested"/><t:Message><t:IsDeliveryReceiptRequested>{delivery}</t:IsDeliveryReceiptRequested></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#
        )
    };
    let (_, text, d) = call_as(&e, A, &set(false, false)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert_eq!(receipt_flags(&e, A, &id).await, (Some(false), Some(false)));
    let (_, text, d) = call_as(&e, A, &set(true, true)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert_eq!(receipt_flags(&e, A, &id).await, (Some(true), Some(true)));
    // Lab: the receipt-request properties implement set only; DeleteItemField is ErrorInvalidPropertyDelete and changes nothing.
    let (_, text, d) = call_as(
        &e,
        A,
        &format!(r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:DeleteItemField><t:FieldURI FieldURI="message:IsDeliveryReceiptRequested"/></t:DeleteItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#),
    )
    .await;
    assert_eq!(codes(&d), vec!["ErrorInvalidPropertyDelete"], "{text}");
    assert_eq!(receipt_flags(&e, A, &id).await, (Some(true), Some(true)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receipt_requests_survive_sending_and_local_delivery() {
    let e = env().await;
    let (_, text, d) = call_as(
        &e,
        A,
        &format!(
            r#"<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:Items><t:Message><t:Subject>receipts on the wire</t:Subject><t:Body BodyType="HTML">&lt;p&gt;x&lt;/p&gt;</t:Body><t:ToRecipients><t:Mailbox><t:EmailAddress>{B}</t:EmailAddress></t:Mailbox></t:ToRecipients><t:IsReadReceiptRequested>true</t:IsReadReceiptRequested><t:IsDeliveryReceiptRequested>true</t:IsDeliveryReceiptRequested></t:Message></m:Items></m:CreateItem>"#
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let sent = rows(&e, A, "sentitems", "").await.into_iter().find(|r| r.1 == "receipts on the wire").unwrap().0;
    assert_eq!(receipt_flags(&e, A, &sent).await, (Some(true), Some(true)));
    // The outbound conversion (ItemToMimeConverter.WriteReceiptHeaders) keeps both headers on the delivered copy.
    let got = rows(&e, B, "inbox", "").await.into_iter().find(|r| r.1 == "receipts on the wire").unwrap().0;
    assert_eq!(receipt_flags(&e, B, &got).await, (Some(true), Some(true)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receipt_requests_of_a_sent_message_cannot_be_updated() {
    let e = env().await;
    send(&e, A, B, "sent receipts", "<p>x</p>").await;
    let id = rows(&e, A, "sentitems", "").await.into_iter().find(|r| r.1 == "sent receipts").unwrap().0;
    for (field, element) in [
        ("message:IsReadReceiptRequested", "IsReadReceiptRequested"),
        ("message:IsDeliveryReceiptRequested", "IsDeliveryReceiptRequested"),
    ] {
        let (_, text, d) = call_as(
            &e,
            A,
            &format!(
                r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="{field}"/><t:Message><t:{element}>true</t:{element}></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#
            ),
        )
        .await;
        assert_eq!(codes(&d), vec!["ErrorInvalidPropertyUpdateSentMessage"], "{field}: {text}");
        assert_eq!(first(&d, "MessageText").trimmed(), "Update operation is invalid for property of a sent message.", "{field}");
        assert!(first(&d, "MessageXml").children.iter().any(|c| c.attr("FieldURI") == Some(field)), "{field}: {text}");
    }
}
