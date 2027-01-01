//! The follow-up flag (`Flag`: Flagged, Complete with its dates) and the conversation actions that stay on (`AlwaysDelete`).

use crate::tests::{call, env};
use ex_store::{Flags, FolderRole};

fn mail(subject: &str, n: u32) -> Vec<u8> {
    format!("From: carol@remote.test\r\nTo: alice@example.test\r\nSubject: {subject}\r\nMessage-ID: <f{n}@remote.test>\r\n\r\nbody\r\n").into_bytes()
}

fn idctx() -> crate::ids::IdCtx {
    crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid("alice@example.test"), address: "alice@example.test".into(), smtp_based: false }
}

#[tokio::test]
async fn flag_complete_round_trips_through_update_and_get() {
    let e = env().await;
    let store = e.state.store.clone();
    let a = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let item = store.append_message(a.id, inbox.id, &mail("flagtest", 1), Flags(0), &[], None).await.unwrap();
    let id = crate::ids::encode_item(&idctx(), item.id);
    let update = |flag: &str| {
        format!(
            r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:Flag"/><t:Message><t:Flag>{flag}</t:Flag></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#
        )
    };
    let get = format!(
        r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Flag"/><t:ExtendedFieldURI PropertyTag="0x1090" PropertyType="Integer"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#
    );

    let r = call(&e, &update("<t:FlagStatus>Flagged</t:FlagStatus><t:StartDate>2026-12-10T08:00:00Z</t:StartDate><t:DueDate>2026-12-12T08:00:00Z</t:DueDate>")).await.1;
    assert!(r.contains("NoError"), "{r}");
    let g = call(&e, &get).await.1;
    assert!(g.contains("<t:FlagStatus>Flagged</t:FlagStatus>") && g.contains("<t:DueDate>2026-12-12T08:00:00Z</t:DueDate>"), "{g}");
    assert!(g.contains("<t:Value>2</t:Value>"), "{g}");
    assert!(store.item(a.id, item.id).await.unwrap().flags.contains(Flags::FLAGGED));

    let r = call(&e, &update("<t:FlagStatus>Complete</t:FlagStatus><t:CompleteDate>2026-12-11T00:00:00Z</t:CompleteDate>")).await.1;
    assert!(r.contains("NoError"), "{r}");
    let g = call(&e, &get).await.1;
    assert!(g.contains("<t:FlagStatus>Complete</t:FlagStatus>") && g.contains("<t:CompleteDate>2026-12-11T00:00:00Z</t:CompleteDate>"), "{g}");
    assert!(g.contains("<t:Value>1</t:Value>"), "{g}");
    let it = store.item(a.id, item.id).await.unwrap();
    assert!(it.flags.contains(Flags::FLAG_COMPLETE) && !it.flags.contains(Flags::FLAGGED), "IMAP shows no \\Flagged for a complete flag");

    let r = call(&e, &update("<t:FlagStatus>NotFlagged</t:FlagStatus>")).await.1;
    assert!(r.contains("NoError"), "{r}");
    let g = call(&e, &get).await.1;
    assert!(g.contains("<t:FlagStatus>NotFlagged</t:FlagStatus>"), "{g}");
    assert_eq!(store.item(a.id, item.id).await.unwrap().flags.follow_up_status(), 0);
}

#[tokio::test]
async fn apply_conversation_action_always_delete_ignores_the_conversation() {
    let e = env().await;
    let store = e.state.store.clone();
    let a = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let deleted = store.folder_by_role(a.id, FolderRole::DeletedItems).await.unwrap();
    let m1 = store.append_message(a.id, inbox.id, &mail("Quarterly plan", 1), Flags(0), &[], None).await.unwrap();
    let m2 = store.append_message(a.id, inbox.id, &mail("Re: Quarterly plan", 2), Flags(0), &[], None).await.unwrap();
    let conv = ex_store::conversation::id("Quarterly plan");
    let cid = crate::ids::encode_conversation(&idctx(), &conv);
    let action = |enable: bool| {
        format!(
            r#"<m:ApplyConversationAction><m:ConversationActions><t:ConversationAction><t:Action>AlwaysDelete</t:Action><t:ConversationId Id="{cid}"/><t:ProcessRightAway>true</t:ProcessRightAway><t:EnableAlwaysDelete>{enable}</t:EnableAlwaysDelete></t:ConversationAction></m:ConversationActions></m:ApplyConversationAction>"#
        )
    };
    let r = call(&e, &action(true)).await.1;
    assert!(r.contains("NoError"), "{r}");
    assert_eq!(store.item(a.id, m1.id).await.unwrap().folder_id, deleted.id);
    assert_eq!(store.item(a.id, m2.id).await.unwrap().folder_id, deleted.id);
    assert!(store.conversation_action(a.id, &conv).await.unwrap().unwrap().always_delete);
    let r = call(&e, &action(false)).await.1;
    assert!(r.contains("NoError"), "{r}");
    assert_eq!(store.item(a.id, m1.id).await.unwrap().folder_id, inbox.id);
    assert!(store.conversation_delivery_action(a.id, &conv).await.unwrap().is_none());
}

/// Apple Mail (request version Exchange2007_SP1, which has no `item:Flag`) flags a message by setting the flag's
/// properties and removes the flag by deleting them.
#[tokio::test]
async fn deleting_the_flag_status_property_removes_the_flag() {
    let e = crate::tests::env().await;
    let (made, _) = crate::tests::call(
        &e,
        r#"<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:Message><t:Subject>flagged</t:Subject></t:Message></m:Items></m:CreateItem>"#,
    )
    .await;
    let id = crate::tests::first(&made, "ItemId").attr("Id").unwrap().to_owned();
    let uri = |tag: &str| format!(r#"<t:ExtendedFieldURI PropertyTag="{tag}" PropertyType="Integer"/>"#);
    let update = async |updates: String| {
        let body = format!(
            r#"<m:UpdateItem MessageDisposition="SaveOnly" ConflictResolution="AlwaysOverwrite"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates>{updates}</t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#
        );
        let (d, text) = crate::tests::call_ver(&e, "Exchange2007_SP1", &body).await;
        assert_eq!(crate::tests::codes(&d), ["NoError"], "{text}");
    };
    let state = async || {
        let body = format!(
            r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Flag"/>{}{}</t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#,
            uri("0x1090"),
            uri("0x1095")
        );
        let (d, _) = crate::tests::call(&e, &body).await;
        let props: Vec<_> = crate::tests::all(&d, "ExtendedProperty")
            .iter()
            .map(|p| (p.t("ExtendedFieldURI").unwrap().attr("PropertyTag").unwrap().to_owned(), p.t_text("Value").unwrap().to_owned()))
            // exmail reports the status of an unflagged message as 0, the lab leaves it out.
            .filter(|(tag, value)| (tag.as_str(), value.as_str()) != ("0x1090", "0"))
            .collect();
        (crate::tests::first(&d, "FlagStatus").trimmed().to_owned(), props)
    };
    let set = |tag: &str, v: i32| {
        let u = uri(tag);
        format!("<t:SetItemField>{u}<t:Message><t:ExtendedProperty>{u}<t:Value>{v}</t:Value></t:ExtendedProperty></t:Message></t:SetItemField>")
    };
    let delete = |tag: &str| format!("<t:DeleteItemField>{}</t:DeleteItemField>", uri(tag));
    let flagged = ("Flagged".to_owned(), vec![("0x1090".to_owned(), "2".to_owned()), ("0x1095".to_owned(), "6".to_owned())]);
    let none = ("NotFlagged".to_owned(), vec![]);
    update(set("0x1090", 2) + &set("0x1095", 6)).await;
    assert_eq!(state().await, flagged);
    update(delete("0x1090") + &delete("0x1095")).await;
    assert_eq!(state().await, none);
    // The status alone, and a delete of what is not there.
    update(set("0x1090", 2)).await;
    assert_eq!(state().await.0, "Flagged");
    update(delete("0x1090")).await;
    update(delete("0x1090")).await;
    assert_eq!(state().await.0, "NotFlagged");
}

#[tokio::test]
async fn the_reminder_a_client_stored_on_a_message_is_answered() {
    let e = env().await;
    let store = e.state.store.clone();
    let a = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let item = store.append_message(a.id, inbox.id, &mail("reminder", 2), Flags(0), &[], None).await.unwrap();
    let id = crate::ids::encode_item(&idctx(), item.id);
    let get = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    assert!(!call(&e, &get).await.1.contains("ReminderIsSet"), "a message without a reminder has no member");
    // PidLidReminderSet, ReminderTime, ReminderSignalTime and ReminderDelta, as Outlook stores them.
    for set in ["true", "false"] {
        let fields: String = [(34051, "Boolean", set), (34050, "SystemTime", "2027-03-01T09:00:00Z"), (34144, "SystemTime", "2027-03-01T09:00:00Z"), (34049, "Integer", "0")]
            .iter()
            .map(|(lid, ty, v)| {
                let uri = format!(r#"<t:ExtendedFieldURI DistinguishedPropertySetId="Common" PropertyId="{lid}" PropertyType="{ty}"/>"#);
                format!("<t:SetItemField>{uri}<t:Message><t:ExtendedProperty>{uri}<t:Value>{v}</t:Value></t:ExtendedProperty></t:Message></t:SetItemField>")
            })
            .collect();
        let r = call(&e, &format!(r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates>{fields}</t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#)).await.1;
        assert!(r.contains("NoError"), "{r}");
        let g = call(&e, &get).await.1;
        let want = format!("<t:ReminderDueBy>2027-03-01T09:00:00Z</t:ReminderDueBy><t:ReminderIsSet>{set}</t:ReminderIsSet><t:ReminderNextTime>2027-03-01T09:00:00Z</t:ReminderNextTime><t:ReminderMinutesBeforeStart>0</t:ReminderMinutesBeforeStart><t:DisplayCc");
        assert!(g.contains(&want), "{g}");
    }
}
