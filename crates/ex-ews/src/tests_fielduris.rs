//! Real SOAP requests for the FieldURI schema checks.
//! Expected codes and texts were taken from the lab Exchange.

use super::tests::*;
use axum::http::StatusCode;

fn uris() -> Vec<&'static str> {
    include_str!("field_uris.txt").lines().collect()
}

async fn create_contact(e: &Env) -> String {
    let (d, _) = call(
        e,
        r#"<m:CreateItem><m:Items><t:Contact><t:Subject>Zed</t:Subject><t:GivenName>Zed</t:GivenName><t:Surname>Zeta</t:Surname><t:EmailAddresses><t:Entry Key="EmailAddress1">zed@zz.example.org</t:Entry></t:EmailAddresses><t:PhoneNumbers><t:Entry Key="MobilePhone">+1 555 0100</t:Entry></t:PhoneNumbers></t:Contact></m:Items></m:CreateItem>"#,
    )
    .await;
    first(&d, "ItemId").attr("Id").unwrap().to_owned()
}

async fn create_message(e: &Env) -> String {
    let (d, _) = call(
        e,
        r#"<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="drafts"/></m:SavedItemFolderId><m:Items><t:Message><t:Subject>Draft one</t:Subject><t:Body BodyType="Text">hello</t:Body></t:Message></m:Items></m:CreateItem>"#,
    )
    .await;
    first(&d, "ItemId").attr("Id").unwrap().to_owned()
}

#[test]
fn enumeration_has_every_property_uri() {
    assert_eq!(uris().len(), 829);
    for u in ["item:TextBody", "item:PredictedActionReasons", "message:IsDeliveryReceiptRequested", "conversation:GlobalItemIds", "persona:Birthdays", "folder:TotalCount", "calendar:ConflictingMeetingCount"] {
        assert!(uris().contains(&u), "{u}");
    }
}

#[tokio::test]
async fn every_enumerated_uri_is_accepted_in_a_shape() {
    let e = env().await;
    let id = create_message(&e).await;
    let list = uris();
    for chunk in list.chunks(120) {
        let props: String = chunk.iter().map(|u| format!(r#"<t:FieldURI FieldURI="{u}"/>"#)).collect();
        let (d, text) = call(&e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>{props}</t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)).await;
        assert_eq!(codes(&d), ["NoError"], "{text}");
        let props: String = chunk.iter().filter(|u| !u.starts_with("folder:")).map(|u| format!(r#"<t:FieldURI FieldURI="{u}"/>"#)).collect();
        let (st, text, _) = call_as(&e, "alice@example.test", &format!(r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>{props}</t:AdditionalProperties></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="drafts"/></m:ParentFolderIds></m:FindItem>"#)).await;
        assert_eq!(st, StatusCode::OK, "{text}");
    }
}

#[tokio::test]
async fn unknown_uri_is_an_invalid_request_fault() {
    let e = env().await;
    let id = create_message(&e).await;
    for p in [
        r#"<t:FieldURI FieldURI="item:Bogus"/>"#,
        r#"<t:IndexedFieldURI FieldURI="contacts:Bogus" FieldIndex="x"/>"#,
        r#"<t:IndexedFieldURI FieldURI="item:Subject" FieldIndex="x"/>"#,
    ] {
        let (st, text, _) = call_as(&e, "alice@example.test", &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>{p}</t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{p}");
        assert!(text.contains("ErrorInvalidRequest"), "{text}");
    }
}

async fn find_with(e: &Env, restriction_or_sort: &str) -> (Vec<String>, String) {
    let (d, text) = call(e, &format!(r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape>{restriction_or_sort}<m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>"#)).await;
    (codes(&d), text)
}

#[tokio::test]
async fn sort_paths_follow_the_search_schema() {
    let e = env().await;
    let sort = |u: &str| format!(r#"<m:SortOrder><t:FieldOrder Order="Ascending"><t:FieldURI FieldURI="{u}"/></t:FieldOrder></m:SortOrder>"#);
    assert_eq!(find_with(&e, &sort("item:Subject")).await.0, ["NoError"]);
    let (c, text) = find_with(&e, &sort("item:UniqueBody")).await;
    assert_eq!(c, ["ErrorUnsupportedPathForSortGroup"]);
    assert!(text.contains("The property can not be used for sorting or grouping results."), "{text}");
    assert!(text.contains(r#"FieldURI="item:UniqueBody""#), "{text}");
}

#[tokio::test]
async fn restriction_paths_follow_the_search_schema() {
    let e = env().await;
    let ex = |u: &str| format!(r#"<m:Restriction><t:Exists><t:FieldURI FieldURI="{u}"/></t:Exists></m:Restriction>"#);
    assert_eq!(find_with(&e, &ex("item:Subject")).await.0, ["NoError"]);
    let (c, text) = find_with(&e, &ex("item:UniqueBody")).await;
    assert_eq!(c, ["ErrorUnsupportedPathForQuery"]);
    assert!(text.contains("The property can not be used with this type of restriction."), "{text}");
    assert_eq!(find_with(&e, &ex("message:IsRead")).await.0, ["ErrorInvalidPropertyForExists"]);
    assert_eq!(find_with(&e, &ex("item:ItemId")).await.0, ["ErrorRestrictionTooComplex"]);
    let contains = r#"<m:Restriction><t:Contains ContainmentMode="Substring" ContainmentComparison="IgnoreCase"><t:FieldURI FieldURI="item:Size"/><t:Constant Value="1"/></t:Contains></m:Restriction>"#;
    let (c, text) = find_with(&e, contains).await;
    assert_eq!(c, ["ErrorContainsFilterWrongType"]);
    assert!(text.contains("The Contains filter can only be used for string properties."), "{text}");
}

#[tokio::test]
async fn find_folder_restriction_is_checked() {
    let e = env().await;
    let (d, text) = call(&e, r#"<m:FindFolder Traversal="Shallow"><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:Restriction><t:Exists><t:FieldURI FieldURI="item:UniqueBody"/></t:Exists></m:Restriction><m:ParentFolderIds><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderIds></m:FindFolder>"#).await;
    assert_eq!(codes(&d), ["ErrorUnsupportedPathForQuery"], "{text}");
}

async fn update(e: &Env, id: &str, class: &str, op: &str, path: &str, body: &str) -> String {
    let disp = if class == "Message" { r#" MessageDisposition="SaveOnly""# } else { "" };
    let (d, text) = call(e, &format!(r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite"{disp}><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:{op}>{path}{body}</t:{op}></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#)).await;
    let c = codes(&d);
    assert!(!c.is_empty(), "{text}");
    c[0].clone()
}

#[tokio::test]
async fn update_checks_schema_command_and_property_count() {
    let e = env().await;
    let id = create_message(&e).await;
    let subj = r#"<t:FieldURI FieldURI="item:Subject"/>"#;
    assert_eq!(update(&e, &id, "Message", "SetItemField", subj, "<t:Message><t:Subject>x</t:Subject></t:Message>").await, "NoError");
    assert_eq!(update(&e, &id, "Message", "SetItemField", subj, "<t:Message/>").await, "ErrorIncorrectUpdatePropertyCount");
    assert_eq!(update(&e, &id, "Message", "SetItemField", subj, "<t:Message><t:Subject>a</t:Subject><t:Importance>High</t:Importance></t:Message>").await, "ErrorIncorrectUpdatePropertyCount");
    assert_eq!(update(&e, &id, "Message", "SetItemField", subj, "<t:Message><t:Importance>High</t:Importance></t:Message>").await, "ErrorUpdatePropertyMismatch");
    // A property of another schema.
    assert_eq!(update(&e, &id, "Message", "SetItemField", r#"<t:FieldURI FieldURI="contacts:Surname"/>"#, "<t:Contact><t:Surname>q</t:Surname></t:Contact>").await, "ErrorInvalidPropertyRequest");
    // message:IsRead is a set on every type, with no count check.
    assert_eq!(update(&e, &id, "Message", "SetItemField", r#"<t:FieldURI FieldURI="message:IsRead"/>"#, "<t:Message/>").await, "NoError");
    let cid = create_contact(&e).await;
    assert_eq!(update(&e, &cid, "Contact", "SetItemField", r#"<t:FieldURI FieldURI="message:IsRead"/>"#, "<t:Contact/>").await, "NoError");
    assert_eq!(update(&e, &cid, "Contact", "DeleteItemField", r#"<t:FieldURI FieldURI="message:IsRead"/>"#, "").await, "ErrorInvalidPropertyRequest");
    assert_eq!(update(&e, &cid, "Contact", "SetItemField", r#"<t:FieldURI FieldURI="contacts:Surname"/>"#, "<t:Contact/>").await, "ErrorIncorrectUpdatePropertyCount");
    assert_eq!(update(&e, &id, "Message", "AppendToItemField", r#"<t:FieldURI FieldURI="item:Body"/>"#, "<t:Message/>").await, "ErrorIncorrectUpdatePropertyCount");
}

#[tokio::test]
async fn indexed_field_uris_in_shape_sort_and_update() {
    let e = env().await;
    let cid = create_contact(&e).await;
    let get = |p: &str| format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>{p}</t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{cid}"/></m:ItemIds></m:GetItem>"#);
    let (_, text) = call(&e, &get(r#"<t:IndexedFieldURI FieldURI="contacts:EmailAddress" FieldIndex="EmailAddress1"/>"#)).await;
    assert!(text.contains(r#"<t:Entry Key="EmailAddress1""#) && !text.contains("PhoneNumbers"), "{text}");
    let (_, text) = call(&e, &get(r#"<t:IndexedFieldURI FieldURI="contacts:PhoneNumber" FieldIndex="MobilePhone"/>"#)).await;
    assert!(text.contains("+1 555 0100") && !text.contains("EmailAddresses"), "{text}");
    let (_, text) = call(&e, &get(r#"<t:IndexedFieldURI FieldURI="contacts:EmailAddress" FieldIndex="EmailAddress2"/>"#)).await;
    assert!(!text.contains("EmailAddresses"), "{text}");
    // A sort on an index the schema map lacks.
    let bad = r#"<m:SortOrder><t:FieldOrder Order="Ascending"><t:IndexedFieldURI FieldURI="contacts:EmailAddress" FieldIndex="Bogus"/></t:FieldOrder></m:SortOrder>"#;
    assert_eq!(find_with(&e, bad).await.0, ["ErrorUnsupportedPathForSortGroup"]);
    let ok = r#"<m:SortOrder><t:FieldOrder Order="Ascending"><t:IndexedFieldURI FieldURI="contacts:EmailAddress" FieldIndex="EmailAddress1"/></t:FieldOrder></m:SortOrder>"#;
    assert_eq!(find_with(&e, ok).await.0, ["NoError"]);
    let ix = |i: &str| format!(r#"<t:IndexedFieldURI FieldURI="contacts:EmailAddress" FieldIndex="{i}"/>"#);
    assert_eq!(update(&e, &cid, "Contact", "AppendToItemField", &ix("EmailAddress2"), "<t:Contact/>").await, "ErrorInvalidPropertyAppend");
    assert_eq!(update(&e, &cid, "Contact", "DeleteItemField", &ix("Bogus"), "").await, "ErrorInvalidPropertyRequest");
    assert_eq!(update(&e, &cid, "Contact", "SetItemField", &ix("EmailAddress2"), "<t:Contact/>").await, "ErrorIncorrectUpdatePropertyCount");
}

#[tokio::test]
async fn message_members_clients_ask_for() {
    let e = env().await;
    let id = create_message(&e).await;
    // Outlook for Mac / Apple Mail style property set.
    let props = ["item:TextBody", "item:PredictedActionReasons", "item:ConversationThreadId", "item:MimeContentUTF8", "item:BlockStatus", "item:HasBlockedImages"];
    let p: String = props.iter().map(|u| format!(r#"<t:FieldURI FieldURI="{u}"/>"#)).collect();
    let (d, text) = call(&e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>{p}</t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)).await;
    assert_eq!(codes(&d), ["NoError"], "{text}");
    assert!(text.contains("<t:PredictedActionReason>None</t:PredictedActionReason>"), "{text}");
    assert!(text.contains(r#"<t:TextBody BodyType="Text" IsTruncated="false">"#), "{text}");
    assert!(text.contains(r#"<t:MimeContentUTF8 CharacterSet="UTF-8">"#), "{text}");
    assert!(text.contains("<t:ConversationThreadId Id="), "{text}");
    assert!(text.contains("<t:HasBlockedImages>false</t:HasBlockedImages>"), "{text}");
    // A property-bag read never carries the body family.
    let (_, text) = call(&e, r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Body"/><t:FieldURI FieldURI="item:TextBody"/><t:FieldURI FieldURI="item:MimeContent"/></t:AdditionalProperties></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="drafts"/></m:ParentFolderIds></m:FindItem>"#).await;
    assert!(!text.contains("<t:Body") && !text.contains("TextBody") && !text.contains("MimeContent"), "{text}");
}

/// `item:InferenceClassification` (`InferenceClassificationProperty`): a member only when the item has the property set and the
/// shape names it (AllProperties leaves it out, `ItemSchema`).
#[tokio::test]
async fn inference_classification_is_written_only_when_set_and_asked_for() {
    let e = env().await;
    let id = create_message(&e).await;
    let get = |shape: &str| format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>{shape}</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:InferenceClassification"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    let (_, text) = call(&e, &get("IdOnly")).await;
    assert!(!text.contains("InferenceClassification"), "{text}");
    let store = &e.state.store;
    let a = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let item_id = crate::EwsIds::new(&a).item_store_id(&id).unwrap();
    let item = store.item(a.id, item_id).await.unwrap();
    for (value, shown) in [(0, "Focused"), (1, "Other")] {
        let mut props = item.props.clone();
        props.as_object_mut().unwrap().insert("InferenceClassification".into(), serde_json::json!(value));
        store.update_props(a.id, item_id, &item.subject, &props).await.unwrap();
        let (d, text) = call(&e, &get("IdOnly")).await;
        assert_eq!(codes(&d), ["NoError"], "{text}");
        assert!(text.contains(&format!("<t:InferenceClassification>{shown}</t:InferenceClassification>")), "{text}");
        // Not asked for: no member.
        let (_, text) = call(&e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)).await;
        assert!(!text.contains("InferenceClassification"), "{text}");
    }
}

#[tokio::test]
async fn contact_members_clients_ask_for() {
    let e = env().await;
    let cid = create_contact(&e).await;
    let (d, text) = call(&e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:UniqueBody"/><t:FieldURI FieldURI="item:Preview"/><t:FieldURI FieldURI="item:PredictedActionReasons"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{cid}"/></m:ItemIds></m:GetItem>"#)).await;
    assert_eq!(codes(&d), ["NoError"], "{text}");
    assert!(text.contains("<t:UniqueBody BodyType=\"HTML\" IsTruncated=\"false\">"), "{text}");
    assert!(text.contains("<t:Preview"), "{text}");
}

#[tokio::test]
async fn a_comparison_constant_of_the_wrong_type_is_an_invalid_value() {
    let e = env().await;
    let eq = |op: &str, u: &str, v: &str| format!(r#"<m:Restriction><t:{op}><t:FieldURI FieldURI="{u}"/><t:FieldURIOrConstant><t:Constant Value="{v}"/></t:FieldURIOrConstant></t:{op}></m:Restriction>"#);
    let bad = [
        ("IsEqualTo", "item:Size", "abc"),
        ("IsEqualTo", "item:Size", "1.5"),
        ("IsGreaterThan", "item:Size", "3000000000"),
        ("IsEqualTo", "item:DateTimeReceived", "not a date"),
        ("IsLessThan", "item:DateTimeReceived", "1"),
        ("IsEqualTo", "message:IsRead", "maybe"),
        ("IsEqualTo", "item:Importance", "high"),
        ("IsNotEqualTo", "item:Sensitivity", "Secret"),
        ("IsEqualTo", "calendar:LegacyFreeBusyStatus", "free"),
        ("IsEqualTo", "calendar:AppointmentSequenceNumber", "x"),
        ("IsEqualTo", "task:PercentComplete", "half"),
        ("IsEqualTo", "message:ConversationIndex", "1"),
    ];
    for (op, uri, v) in bad {
        let (c, text) = find_with(&e, &eq(op, uri, v)).await;
        assert_eq!(c, ["ErrorInvalidValueForProperty"], "{uri} {v}: {text}");
        // Lab: dates answer with the date converter's text and no path.
        assert!(text.contains("The specified date isn&apos;t valid.") || text.contains(&format!(r#"FieldURI="{uri}""#)), "{text}");
    }
    let good = [
        ("IsEqualTo", "item:Size", "10"),
        ("IsEqualTo", "item:Size", " -1 "),
        ("IsGreaterThan", "item:DateTimeReceived", "2020-01-01T00:00:00Z"),
        ("IsEqualTo", "message:IsRead", "1"),
        ("IsEqualTo", "message:IsRead", "True"),
        ("IsEqualTo", "item:Importance", "High"),
        ("IsEqualTo", "item:Subject", "anything at all"),
        ("IsEqualTo", "task:PercentComplete", "12.5"),
        ("IsEqualTo", "message:ConversationIndex", "AAAA"),
    ];
    for (op, uri, v) in good {
        let (c, text) = find_with(&e, &eq(op, uri, v)).await;
        assert_eq!(c, ["NoError"], "{uri} {v}: {text}");
    }
    // The path is checked before the value (ErrorUnsupportedPathForQuery wins), and Exists / Contains carry no constant.
    let (c, _) = find_with(&e, &eq("IsEqualTo", "item:UniqueBody", "x")).await;
    assert_eq!(c, ["ErrorUnsupportedPathForQuery"]);
}
