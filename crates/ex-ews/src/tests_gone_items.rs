//! What a client is told about items that are gone: DeleteItem in a batch, GetItem, sync answers and notifications. The
//! expected answers were recorded on the lab server.

use crate::tests::{Env, all, call, call_ver, codes, env, first};

const NOT_FOUND: &str = "ErrorItemNotFound";

async fn create(e: &Env, folder: &str, attrs: &str, item: &str) -> (String, String) {
    let body = format!(r#"<m:CreateItem {attrs}><m:SavedItemFolderId><t:DistinguishedFolderId Id="{folder}"/></m:SavedItemFolderId><m:Items>{item}</m:Items></m:CreateItem>"#);
    let (d, text) = call(e, &body).await;
    assert_eq!(codes(&d), ["NoError"], "{text}");
    let id = first(&d, "ItemId");
    (id.attr("Id").unwrap().to_owned(), id.attr("ChangeKey").unwrap().to_owned())
}

async fn message(e: &Env) -> (String, String) {
    create(e, "inbox", r#"MessageDisposition="SaveOnly""#, "<t:Message><t:Subject>gone</t:Subject></t:Message>").await
}

fn refs(items: &[(&str, &str)]) -> String {
    items.iter().map(|(id, key)| if key.is_empty() { format!(r#"<t:ItemId Id="{id}"/>"#) } else { format!(r#"<t:ItemId Id="{id}" ChangeKey="{key}"/>"#) }).collect()
}

fn delete(kind: &str, items: &[(&str, &str)]) -> String {
    format!(
        r#"<m:DeleteItem DeleteType="{kind}" SendMeetingCancellations="SendToNone" AffectedTaskOccurrences="AllOccurrences"><m:ItemIds>{}</m:ItemIds></m:DeleteItem>"#,
        refs(items)
    )
}

#[tokio::test]
async fn a_batch_delete_ignores_missing_items() {
    let e = env().await;
    let (a, b, c) = (message(&e).await, message(&e).await, message(&e).await);
    let (a, b, c) = ((a.0.as_str(), a.1.as_str()), (b.0.as_str(), b.1.as_str()), (c.0.as_str(), c.1.as_str()));
    let run = async |body: String| codes(&call(&e, &body).await.0);
    assert_eq!(run(delete("HardDelete", &[a, b])).await, ["NoError", "NoError"]);
    for kind in ["HardDelete", "SoftDelete", "MoveToDeletedItems"] {
        assert_eq!(run(delete(kind, &[a])).await, [NOT_FOUND], "one item is no batch");
        assert_eq!(run(delete(kind, &[a, b])).await, ["NoError", "NoError"], "{kind}");
    }
    // The type comes from the ChangeKey: without one, or with the type of a calendar item or a task, there is no batch.
    assert_eq!(run(delete("HardDelete", &[(a.0, ""), (b.0, "")])).await, [NOT_FOUND, NOT_FOUND]);
    assert_eq!(run(delete("HardDelete", &[a, (b.0, "")])).await, [NOT_FOUND, NOT_FOUND]);
    assert_eq!(run(delete("HardDelete", &[(a.0, "CQAAAA=="), (b.0, "CQAAAA==")])).await, ["NoError", "NoError"]);
    assert_eq!(run(delete("HardDelete", &[a, (b.0, "DwAAAA==")])).await, [NOT_FOUND, NOT_FOUND]);
    // The items that are there are deleted, also when a malformed id rules the batch out.
    assert_eq!(run(delete("HardDelete", &[a, c])).await, ["NoError", "NoError"]);
    assert_eq!(run(delete("HardDelete", &[c])).await, [NOT_FOUND]);
    let d = message(&e).await;
    assert_eq!(run(delete("HardDelete", &[("AAAA", "CQAAAA=="), (&d.0, &d.1)])).await, ["ErrorInvalidIdMalformed", "NoError"]);
}

/// Calendar items and tasks are deleted one by one.
#[tokio::test]
async fn missing_calendar_items_and_tasks_are_errors() {
    let e = env().await;
    let cal = "<t:CalendarItem><t:Subject>gone</t:Subject><t:Start>2027-02-01T10:00:00Z</t:Start><t:End>2027-02-01T11:00:00Z</t:End></t:CalendarItem>";
    let sets = [
        ("calendar", r#"SendMeetingInvitations="SendToNone""#, cal, "DwAAAB", NOT_FOUND),
        ("tasks", "", "<t:Task><t:Subject>gone</t:Subject></t:Task>", "EwAAAB", NOT_FOUND),
        ("contacts", "", "<t:Contact><t:GivenName>gone</t:GivenName></t:Contact>", "EQAAAB", "NoError"),
    ];
    for (folder, attrs, item, key, again) in sets {
        let (a, b) = (create(&e, folder, attrs, item).await, create(&e, folder, attrs, item).await);
        assert!(a.1.starts_with(key), "{folder}: {}", a.1);
        let body = delete("HardDelete", &[(&a.0, &a.1), (&b.0, &b.1)]);
        assert_eq!(codes(&call(&e, &body).await.0), ["NoError", "NoError"], "{folder}");
        assert_eq!(codes(&call(&e, &body).await.0), [again, again], "{folder}");
    }
}

#[tokio::test]
async fn the_text_for_a_missing_item_depends_on_the_shape() {
    let e = env().await;
    let gone = message(&e).await;
    call(&e, &delete("HardDelete", &[(&gone.0, &gone.1)])).await;
    let text = async |base: &str, more: &str| {
        let body = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>{base}</t:BaseShape>{more}</m:ItemShape><m:ItemIds>{}</m:ItemIds></m:GetItem>"#, refs(&[(&gone.0, &gone.1)]));
        let (d, _) = call(&e, &body).await;
        assert_eq!(codes(&d), [NOT_FOUND]);
        first(&d, "MessageText").trimmed().to_owned()
    };
    let read = "The specified object was not found in the store., The process failed to get the correct properties.";
    let names = "The specified object was not found in the store., Cannot get ID from name.";
    assert_eq!(text("IdOnly", "").await, read);
    assert_eq!(text("IdOnly", "<t:IncludeMimeContent>true</t:IncludeMimeContent>").await, read);
    assert_eq!(text("Default", "").await, names);
    assert_eq!(text("AllProperties", "").await, names);
    let uri = r#"<t:ExtendedFieldURI PropertySetId="7a1c2d0e-2f6b-4d3c-9a55-0c1d2e3f4a5b" PropertyName="ZZgone" PropertyType="String"/>"#;
    let ext = format!("<t:AdditionalProperties>{uri}</t:AdditionalProperties>");
    assert_eq!(text("IdOnly", &ext).await, names);
    create(
        &e,
        "inbox",
        r#"MessageDisposition="SaveOnly""#,
        &format!("<t:Message><t:Subject>x</t:Subject><t:ExtendedProperty>{uri}<t:Value>a</t:Value></t:ExtendedProperty></t:Message>"),
    )
    .await;
    assert_eq!(text("IdOnly", &ext).await, read, "the mailbox has the name now");
}

#[tokio::test]
async fn deletions_and_events_carry_a_change_key_with_just_the_type() {
    let e = env().await;
    let gone = message(&e).await;
    let sync = |state: &str| {
        format!(r#"<m:SyncFolderItems><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:SyncFolderId><t:DistinguishedFolderId Id="inbox"/></m:SyncFolderId>{state}<m:MaxChangesReturned>10</m:MaxChangesReturned></m:SyncFolderItems>"#)
    };
    let tree = |state: &str| format!("<m:SyncFolderHierarchy><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape>{state}</m:SyncFolderHierarchy>");
    let state = |d: &crate::xml::Node| format!("<m:SyncState>{}</m:SyncState>", first(d, "SyncState").trimmed());
    let (made, _) = call(
        &e,
        r#"<m:CreateFolder><m:ParentFolderId><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>gone</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>"#,
    )
    .await;
    let folder = first(&made, "FolderId").attr("Id").unwrap().to_owned();
    let items = state(&call(&e, &sync("")).await.0);
    let items_2007 = state(&call_ver(&e, "Exchange2007", &sync("")).await.0);
    let folders = state(&call(&e, &tree("")).await.0);
    let (sub, _) = call(&e, r#"<m:Subscribe><m:PullSubscriptionRequest><t:FolderIds><t:DistinguishedFolderId Id="inbox"/></t:FolderIds><t:EventTypes><t:EventType>DeletedEvent</t:EventType></t:EventTypes><t:Timeout>10</t:Timeout></m:PullSubscriptionRequest></m:Subscribe>"#).await;

    call(&e, &delete("HardDelete", &[(&gone.0, &gone.1)])).await;
    call(&e, &format!(r#"<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds><t:FolderId Id="{folder}"/></m:FolderIds></m:DeleteFolder>"#)).await;

    let (d, _) = call(&e, &sync(&items)).await;
    let id = first(first(&d, "Delete"), "ItemId");
    assert_eq!((id.attr("Id"), id.attr("ChangeKey")), (Some(gone.0.as_str()), Some("CQAAAA==")));
    let (d, _) = call_ver(&e, "Exchange2007", &sync(&items_2007)).await;
    assert_eq!(first(first(&d, "Delete"), "ItemId").attr("ChangeKey"), Some("AAAAAA=="));
    let (d, _) = call(&e, &tree(&folders)).await;
    let id = first(first(&d, "Delete"), "FolderId");
    assert_eq!((id.attr("Id"), id.attr("ChangeKey")), (Some(folder.as_str()), Some("AQAAAA==")));

    let get = format!("<m:GetEvents><m:SubscriptionId>{}</m:SubscriptionId><m:Watermark>{}</m:Watermark></m:GetEvents>", first(&sub, "SubscriptionId").trimmed(), first(&sub, "Watermark").trimmed());
    let (d, _) = call(&e, &get).await;
    let events = all(&d, "DeletedEvent");
    let keys: Vec<_> = events.iter().map(|ev| (ev.t("ItemId").or_else(|| ev.t("FolderId")).unwrap().attr("ChangeKey"), ev.t("ParentFolderId").unwrap().attr("ChangeKey"))).collect();
    assert_eq!(keys, [(Some("CQAAAA=="), Some("AQAAAA==")), (Some("AQAAAA=="), Some("AQAAAA=="))]);
}
