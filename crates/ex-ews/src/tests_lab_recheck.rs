//! Differences found by the 2026-12-12 EWS lab comparison (`analysis/live/ews-compare-2026-12-12.md`), through real SOAP requests:
//! meeting-message transport headers, `EnhancedLocation`, `StoreEntryId`, the item `ConversationId`.

use crate::tests::{all, call_as, codes, first};
use crate::tests_meeting::{attendee, create, listing, when, world};
use base64::Engine;

fn text_of(n: &crate::xml::Node, name: &str) -> String {
    n.t_text(name).unwrap_or_default().to_owned()
}

fn names(d: &crate::xml::Node) -> Vec<String> {
    all(d, "InternetMessageHeader").iter().map(|h| h.attr("HeaderName").unwrap_or_default().to_owned()).collect()
}

/// Lab: the transport headers of a meeting request that the organizer's client sent are those of a TNEF message (no From / To,
/// `Content-Type: application/ms-tnef`), in the transport's order.
#[tokio::test]
async fn store_submitted_meeting_messages_answer_tnef_transport_headers() {
    let e = world().await;
    call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendToAllAndSaveCopy""#, "Plan", 3, 10, &attendee("RequiredAttendees", "bob@example.test"))).await;
    let inbox = listing(&e, "bob@example.test", "inbox").await;
    let ask = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:InternetMessageHeaders"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{}"/></m:ItemIds></m:GetItem>"#, inbox[0].0);
    let (_, text, d) = call_as(&e, "bob@example.test", &ask).await;
    let n = names(&d);
    assert_eq!(n.first().map(String::as_str), Some("Received"), "{text}");
    for gone in ["From", "To", "Content-class", "X-MS-Has-Attach"] {
        assert!(!n.iter().any(|h| h == gone), "{gone}: {text}");
    }
    let pos = |h: &str| n.iter().position(|x| x == h).unwrap_or_else(|| panic!("{h}: {text}"));
    assert!(pos("Content-Type") < pos("Subject") && pos("Subject") < pos("Thread-Index") && pos("Thread-Index") < pos("Date") && pos("Date") < pos("Message-ID"), "{text}");
    assert!(pos("Message-ID") < pos("Accept-Language") && pos("Accept-Language") < pos("X-MS-Exchange-Organization-SCL") && pos("X-MS-TNEF-Correlator") < pos("MIME-Version"), "{text}");
    let value = |h: &str| all(&d, "InternetMessageHeader").into_iter().find(|x| x.attr("HeaderName") == Some(h)).map(|x| x.trimmed().to_owned()).unwrap();
    assert_eq!((value("Content-Type").as_str(), value("Content-Transfer-Encoding").as_str()), ("application/ms-tnef", "binary"), "{text}");
    assert_eq!(value("X-MS-TNEF-Correlator"), value("Message-ID"), "{text}");
    assert_eq!(value("X-MS-Exchange-Organization-MessageDirectionality"), "Originating", "{text}");
}

/// Lab: `EnhancedLocation` (asked for by name; AllProperties leaves it out) of an appointment without a stored enhanced location is
/// its `Location` as DisplayName with an empty PostalAddress; one saved without a source sets `Location`. `StoreEntryId` is the
/// wrapped store id (AllProperties leaves it out); the item `ConversationId` holds the processing-instruction byte.
#[tokio::test]
async fn enhanced_location_store_entry_id_and_conversation_id_follow_the_lab() {
    let e = world().await;
    let (s, en) = when(3, 10);
    let make = format!(r#"<m:CreateItem SendMeetingInvitations="SendToNone"><m:Items><t:CalendarItem><t:Subject>Loc</t:Subject><t:Start>{s}</t:Start><t:End>{en}</t:End><t:EnhancedLocation><t:DisplayName>Room Q</t:DisplayName><t:Annotation>note</t:Annotation><t:PostalAddress><t:LocationSource>None</t:LocationSource></t:PostalAddress></t:EnhancedLocation></t:CalendarItem></m:Items></m:CreateItem>"#);
    let (_, text, d) = call_as(&e, "alice@example.test", &make).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    let ask = |uris: &[&str]| {
        let f: String = uris.iter().map(|u| format!(r#"<t:FieldURI FieldURI="{u}"/>"#)).collect();
        format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>{f}</t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)
    };
    let (_, text, d) = call_as(&e, "alice@example.test", &ask(&["calendar:Location", "calendar:EnhancedLocation", "item:StoreEntryId", "item:ConversationId"])).await;
    assert_eq!(text_of(first(&d, "CalendarItem"), "Location"), "Room Q", "{text}");
    let el = first(&d, "EnhancedLocation");
    assert_eq!(text_of(el, "DisplayName"), "Room Q", "{text}");
    assert!(el.children.iter().all(|c| c.name != "Annotation"), "{text}");
    let pa = first(el, "PostalAddress");
    assert_eq!((text_of(pa, "Type").as_str(), text_of(pa, "LocationSource").as_str()), ("Home", "None"), "{text}");
    let b = base64::engine::general_purpose::STANDARD.decode(first(&d, "StoreEntryId").trimmed()).unwrap();
    assert_eq!(b.len(), 4 + 16 + 2 + 14 + 4 + 16 + 4 + b"mail.example.test\0".len() + 32, "{text}");
    assert_eq!(&b[4..20], &ex_rules::ids::PROVIDER_UID_STORE);
    assert_eq!(&b[22..36], b"EMSMDB.DLL\0\0\0\0");
    assert_eq!(&b[40..56], &ex_rules::ids::PROVIDER_UID_WRAPPED_MAILBOX);
    assert_eq!(&b[56..60], &[0x0c, 0, 0, 0]);
    assert_eq!(&b[60..78], b"mail.example.test\0");
    let c = base64::engine::general_purpose::STANDARD.decode(first(&d, "ConversationId").attr("Id").unwrap()).unwrap();
    assert_eq!((&c[..4], c.len(), c[40], &c[41..43]), (&[0u8, 4, 36, 0][..], 59, 0, &[16u8, 0][..]));
    let all_props = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    let (_, text, d) = call_as(&e, "alice@example.test", &all_props).await;
    assert!(!text.contains("EnhancedLocation") && !text.contains("StoreEntryId"), "{text}");
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    // The location came from the enhanced location's display name.
    assert_eq!(text_of(first(&d, "CalendarItem"), "Location"), "Room Q", "{text}");
}

/// Lab (tests/live/internet_headers_probe.py): `InternetMessageHeaders` has no address headers, and encoded words are decoded. The
/// quoted, encoded `From` is a bank's.
#[tokio::test]
async fn internet_message_headers_leave_out_addresses_and_decode_text() {
    let e = world().await;
    let who = "alice@example.test";
    let a = e.state.store.account_by_address(who).await.unwrap().unwrap();
    let inbox = e.state.store.folder_by_role(a.id, ex_store::FolderRole::Inbox).await.unwrap();
    let q = "\"=?utf-8?B?Q2l0aUJ1c2luZXNzIFRoYW5rWW91wq4=?= =?utf-8?B?IENhcmQ=?=\"\r\n <c@remote.test>";
    let raw = format!(
        "Received: one\r\nFrom: {q}\r\nTo: {q}\r\nCC: {q}\r\nSender: {q}\r\nReply-To: {q}\r\nReturn-Receipt-To: {q}\r\nApproved: =?utf-8?Q?caf=C3=A9?=\r\nSubject: =?utf-8?Q?caf=C3=A9?=\r\nReceived: two\r\nX-Text: =?utf-8?Q?caf=C3=A9?= \"=?utf-8?Q?caf=C3=A9?=\"\r\nX-Empty:\r\nThread-Topic: =?utf-8?Q?caf=C3=A9?=\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nx\r\n"
    );
    e.state.store.append_message(a.id, inbox.id, raw.as_bytes(), ex_store::Flags(0), &[], None).await.unwrap();
    let item = listing(&e, who, "inbox").await;
    let get = |uris: &str| format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>{uris}</t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{}"/></m:ItemIds></m:GetItem>"#, item[0].0);
    let shown = |d: &crate::xml::Node| all(d, "InternetMessageHeader").iter().map(|h| (h.attr("HeaderName").unwrap_or_default().to_owned(), h.trimmed().to_owned())).collect::<Vec<_>>();
    let want = |l: &[(&str, &str)]| l.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect::<Vec<_>>();
    let (_, text, d) = call_as(&e, who, &get(r#"<t:FieldURI FieldURI="item:InternetMessageHeaders"/>"#)).await;
    assert_eq!(
        shown(&d),
        want(&[
            ("Received", "one"), ("Received", "two"), ("Approved", "=?utf-8?Q?caf=C3=A9?="), ("Subject", "café"), ("X-Text", "café \"café\""),
            ("Thread-Topic", "café"), ("MIME-Version", "1.0"), ("Content-Type", "text/plain"),
        ]),
        "{text}"
    );
    let one = |n: &str| format!(r#"<t:IndexedFieldURI FieldURI="item:InternetMessageHeader" FieldIndex="{n}"/>"#);
    let (_, text, d) = call_as(&e, who, &get(&(one("From") + &one("X-Text")))).await;
    assert_eq!(shown(&d), want(&[("X-Text", "café \"café\"")]), "{text}");
}
