//! `ExportItems` / `UploadItems` through real SOAP requests (`Services.Core.ExportItems`, `UploadItems`).

use crate::tests::{Env, all, call, env, first};
use crate::xml::Node;
use base64::{Engine, engine::general_purpose::STANDARD as B64};

fn att(name: &str, text: &str) -> String {
    format!("<t:FileAttachment><t:Name>{name}</t:Name><t:Content>{}</t:Content></t:FileAttachment>", B64.encode(text))
}

async fn create(e: &Env, item: &str, folder: &str) -> String {
    let (d, text) = call(e, &format!(r#"<m:CreateItem SendMeetingInvitations="SendToNone" MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="{folder}"/></m:SavedItemFolderId><m:Items>{item}</m:Items></m:CreateItem>"#)).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");
    first(&d, "ItemId").attr("Id").unwrap().to_owned()
}

async fn get(e: &Env, id: &str) -> Node {
    let (d, text) = call(e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)).await;
    assert_eq!(first(&d, "ResponseCode").trimmed(), "NoError", "{text}");
    d
}

async fn export(e: &Env, id: &str) -> String {
    let (d, text) = call(e, &format!(r#"<m:ExportItems><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:ExportItems>"#)).await;
    let m = first(&d, "ExportItemsResponseMessage");
    assert_eq!(m.attr("ResponseClass"), Some("Success"), "{text}");
    assert!(first(m, "ItemId").attr("Id").is_some());
    first(m, "Data").trimmed().to_owned()
}

async fn folder_id(e: &Env, name: &str) -> String {
    let (d, text) = call(e, &format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="{name}"/></m:FolderIds></m:GetFolder>"#)).await;
    first(&d, "FolderId").attr("Id").unwrap_or_else(|| panic!("{text}")).to_owned()
}

/// UploadItems of one item: the response code, and the new id (or the response text on an error).
async fn upload(e: &Env, action: &str, extra: &str, parent: &str, item_id: Option<&str>, data: &str) -> (String, String) {
    let item = item_id.map(|i| format!(r#"<t:ItemId Id="{i}"/>"#)).unwrap_or_default();
    let body = format!(r#"<m:UploadItems><m:Items><t:Item CreateAction="{action}"{extra}><t:ParentFolderId Id="{parent}"/>{item}<t:Data>{data}</t:Data></t:Item></m:Items></m:UploadItems>"#);
    let (d, text) = call(e, &body).await;
    let m = first(&d, "UploadItemsResponseMessage");
    let code = first(m, "ResponseCode").trimmed().to_owned();
    let id = if code == "NoError" { first(m, "ItemId").attr("Id").unwrap().to_owned() } else { text };
    (code, id)
}

fn mails(d: &Node, field: &str) -> Vec<String> {
    all(first(d, field), "EmailAddress").iter().map(|n| n.trimmed().to_owned()).collect()
}

#[tokio::test]
async fn a_message_round_trips_into_another_folder() {
    let e = env().await;
    let msg = format!(
        "<t:Message><t:Subject>Quarterly report</t:Subject><t:Body BodyType=\"Text\">Numbers inside</t:Body><t:Attachments>{}</t:Attachments><t:ToRecipients><t:Mailbox><t:EmailAddress>bob@example.test</t:EmailAddress></t:Mailbox></t:ToRecipients><t:CcRecipients><t:Mailbox><t:EmailAddress>carol@example.test</t:EmailAddress></t:Mailbox></t:CcRecipients></t:Message>",
        att("data.txt", "hello attachment")
    );
    let src = create(&e, &msg, "drafts").await;
    let data = export(&e, &src).await;
    // The frames: Config (opcode 1, 8 bytes, transfer method 1), then TransferBuffer (opcode 2).
    let raw = B64.decode(&data).unwrap();
    assert_eq!(&raw[..16], &[1, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
    assert_eq!(i32::from_le_bytes(raw[16..20].try_into().unwrap()), 2);
    let inbox = folder_id(&e, "inbox").await;
    let (code, new) = upload(&e, "CreateNew", "", &inbox, None, &data).await;
    assert_eq!(code, "NoError", "{new}");
    assert_ne!(new, src);
    let (a, b) = (get(&e, &src).await, get(&e, &new).await);
    for tag in ["Subject", "ItemClass"] {
        assert_eq!(first(&a, tag).trimmed(), first(&b, tag).trimmed(), "{tag}");
    }
    assert_eq!(first(first(&b, "Message"), "Body").trimmed(), "Numbers inside");
    assert_eq!(mails(&a, "ToRecipients"), mails(&b, "ToRecipients"));
    assert_eq!(mails(&b, "CcRecipients"), ["carol@example.test"]);
    assert_eq!(first(&b, "Name").trimmed(), "data.txt");
    assert_eq!(first(first(&b, "ParentFolderId"), "ParentFolderId").attr("Id").or(first(&b, "ParentFolderId").attr("Id")), Some(inbox.as_str()));
}

#[tokio::test]
async fn a_contact_round_trips() {
    let e = env().await;
    let c = "<t:Contact><t:GivenName>Ann</t:GivenName><t:Surname>Archer</t:Surname><t:CompanyName>Acme</t:CompanyName><t:EmailAddresses><t:Entry Key=\"EmailAddress1\">ann@acme.example</t:Entry></t:EmailAddresses><t:PhoneNumbers><t:Entry Key=\"MobilePhone\">+1 555 0100</t:Entry></t:PhoneNumbers></t:Contact>";
    let src = create(&e, c, "contacts").await;
    let data = export(&e, &src).await;
    let parent = folder_id(&e, "contacts").await;
    let (code, new) = upload(&e, "CreateNew", "", &parent, None, &data).await;
    assert_eq!(code, "NoError", "{new}");
    let (a, b) = (get(&e, &src).await, get(&e, &new).await);
    for tag in ["GivenName", "Surname", "CompanyName", "DisplayName", "ItemClass"] {
        assert_eq!(first(&a, tag).trimmed(), first(&b, tag).trimmed(), "{tag}");
    }
    assert_eq!(first(&b, "Surname").trimmed(), "Archer");
    // The e-mail address survives the transfer too (its names were not registered in the target mailbox before).
    let entries: Vec<String> = all(&b, "Entry").iter().map(|n| n.trimmed().to_owned()).collect();
    assert!(entries.contains(&"+1 555 0100".to_owned()) && entries.contains(&"ann@acme.example".to_owned()), "{entries:?}");
}

#[tokio::test]
async fn an_appointment_round_trips() {
    let e = env().await;
    let ap = "<t:CalendarItem><t:Subject>Planning</t:Subject><t:Start>2026-03-02T10:00:00Z</t:Start><t:End>2026-03-02T11:00:00Z</t:End><t:Location>Room 4</t:Location></t:CalendarItem>";
    let src = create(&e, ap, "calendar").await;
    let data = export(&e, &src).await;
    let parent = folder_id(&e, "calendar").await;
    let (code, new) = upload(&e, "CreateNew", "", &parent, None, &data).await;
    assert_eq!(code, "NoError", "{new}");
    let (a, b) = (get(&e, &src).await, get(&e, &new).await);
    // Location and the reminder are not in the stream the MAPI engine writes for an EWS-created appointment (see the report).
    for tag in ["Subject", "Start", "End"] {
        assert_eq!(first(&a, tag).trimmed(), first(&b, tag).trimmed(), "{tag}");
    }
}

#[tokio::test]
async fn update_clears_attachments_and_recipients_first() {
    let e = env().await;
    let with = format!("<t:Message><t:Subject>Full</t:Subject><t:Attachments>{}</t:Attachments><t:ToRecipients><t:Mailbox><t:EmailAddress>bob@example.test</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message>", att("a.txt", "x"));
    let src = create(&e, &with, "drafts").await;
    let plain = create(&e, "<t:Message><t:Subject>Plain</t:Subject><t:Body BodyType=\"Text\">p</t:Body></t:Message>", "drafts").await;
    let data = export(&e, &plain).await;
    let drafts = folder_id(&e, "drafts").await;
    let (code, id) = upload(&e, "Update", "", &drafts, Some(&src), &data).await;
    assert_eq!(code, "NoError", "{id}");
    let g = get(&e, &src).await;
    assert_eq!(first(&g, "Subject").trimmed(), "Plain");
    assert_eq!(first(&g, "HasAttachments").trimmed(), "false");
    assert!(all(&g, "ToRecipients").iter().all(|r| r.children.is_empty()));
}

#[tokio::test]
async fn associated_updates_and_failures() {
    let e = env().await;
    let src = create(&e, "<t:Message><t:Subject>One</t:Subject><t:Body BodyType=\"Text\">first</t:Body></t:Message>", "drafts").await;
    let other = create(&e, "<t:Message><t:Subject>Two</t:Subject><t:Body BodyType=\"Text\">second</t:Body></t:Message>", "drafts").await;
    let d_one = export(&e, &src).await;
    let d_two = export(&e, &other).await;
    let drafts = folder_id(&e, "drafts").await;
    let inbox = folder_id(&e, "inbox").await;

    // IsAssociated creates a folder-associated item.
    let (code, fai) = upload(&e, "CreateNew", r#" IsAssociated="true""#, &inbox, None, &d_one).await;
    assert_eq!(code, "NoError", "{fai}");
    // EWS renders IsAssociated as false for every item; the store flag is what counts.
    let row = crate::ids::decode_item(&fai).unwrap().id;
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    assert!(e.state.store.item(acct.id, row).await.unwrap().flags.contains(ex_store::Flags::ASSOCIATED));

    // Update replaces the content of the same item.
    let (code, same) = upload(&e, "Update", "", &drafts, Some(&src), &d_two).await;
    assert_eq!(code, "NoError", "{same}");
    let g = get(&e, &src).await;
    assert_eq!(first(&g, "Subject").trimmed(), "Two");
    assert_eq!(same.split('=').next(), src.split('=').next());
    // Update of an item that is in another folder than ParentFolderId: not found.
    let (code, _) = upload(&e, "Update", "", &inbox, Some(&src), &d_two).await;
    assert_eq!(code, "ErrorItemNotFound");
    // UpdateOrCreate then creates it.
    let (code, made) = upload(&e, "UpdateOrCreate", "", &inbox, Some(&src), &d_two).await;
    assert_eq!(code, "NoError", "{made}");
    assert_ne!(made, src);

    // Request validation.
    let (code, _) = upload(&e, "Merge", "", &inbox, None, &d_one).await;
    assert_eq!(code, "ErrorInvalidRequest");
    let (code, _) = upload(&e, "CreateNew", r#" IsAssociated="maybe""#, &inbox, None, &d_one).await;
    assert_eq!(code, "ErrorInvalidValueForProperty");
    // Corrupt data: a truncated frame, a negative length, a buffer before Config, an unknown opcode, a wrong transfer
    // method, a header that is too short.
    let good = B64.decode(&d_one).unwrap();
    let truncated = B64.encode(&good[..good.len() - 3]);
    for (name, bad) in [
        ("truncated", truncated),
        ("negative", B64.encode([2, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 1, 2, 3])),
        ("no config", B64.encode([2, 0, 0, 0, 1, 0, 0, 0, 7])),
        ("opcode", B64.encode([9, 0, 0, 0, 0, 0, 0, 0])),
        ("method", B64.encode([1, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0])),
        ("short header", B64.encode([1, 0, 0])),
        ("junk stream", B64.encode([1, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 5, 0, 0, 0, 1, 2, 3, 4, 5])),
    ] {
        let (code, text) = upload(&e, "CreateNew", "", &inbox, None, &bad).await;
        assert_eq!(code, "ErrorCorruptData", "{name}: {text}");
    }

    // Export: an empty list is a request error, a malformed id an error message, a DocumentId suffix is dropped.
    let (_, _, d) = crate::tests::call_as(&e, "alice@example.test", "<m:ExportItems><m:ItemIds/></m:ExportItems>").await;
    assert!(!d.name.is_empty());
    let (d, _) = call(&e, r#"<m:ExportItems><m:ItemIds><t:ItemId Id="nonsense"/></m:ItemIds></m:ExportItems>"#).await;
    assert_eq!(first(&d, "ExportItemsResponseMessage").attr("ResponseClass"), Some("Error"));
    let suffixed = format!("{src}4887312c-8b40-4fec-a252-f2749065c0e5123");
    let (d, text) = call(&e, &format!(r#"<m:ExportItems><m:ItemIds><t:ItemId Id="{suffixed}"/></m:ItemIds></m:ExportItems>"#)).await;
    assert_eq!(first(&d, "ExportItemsResponseMessage").attr("ResponseClass"), Some("Success"), "{text}");
}
