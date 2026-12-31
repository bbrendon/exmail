//! The notification events of moved, created and deleted items. The expected events were recorded on the lab server
//! (`tests/live/ews_move_events.py`).

use crate::tests::{Env, call, codes, env, first};

const TYPES: [&str; 6] = ["NewMailEvent", "CreatedEvent", "DeletedEvent", "ModifiedEvent", "MovedEvent", "CopiedEvent"];

async fn folder(e: &Env, name: &str) -> String {
    let (d, _) = call(
        e,
        &format!(r#"<m:CreateFolder><m:ParentFolderId><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>{name}</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>"#),
    )
    .await;
    first(&d, "FolderId").attr("Id").unwrap().to_owned()
}

async fn message(e: &Env, folder: &str) -> String {
    let (d, text) = call(
        e,
        &format!(r#"<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:FolderId Id="{folder}"/></m:SavedItemFolderId><m:Items><t:Message><t:Subject>moved</t:Subject></t:Message></m:Items></m:CreateItem>"#),
    )
    .await;
    assert_eq!(codes(&d), ["NoError"], "{text}");
    first(&d, "ItemId").attr("Id").unwrap().to_owned()
}

async fn move_to(e: &Env, id: &str, folder: &str) -> String {
    let (d, text) = call(e, &format!(r#"<m:MoveItem><m:ToFolderId><t:FolderId Id="{folder}"/></m:ToFolderId><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:MoveItem>"#)).await;
    assert_eq!(codes(&d), ["NoError"], "{text}");
    first(&d, "ItemId").attr("Id").unwrap().to_owned()
}

async fn delete(e: &Env, kind: &str, id: &str) {
    let (d, text) = call(e, &format!(r#"<m:DeleteItem DeleteType="{kind}"><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:DeleteItem>"#)).await;
    assert_eq!(codes(&d), ["NoError"], "{text}");
}

/// A pull subscription: its id and the watermark it is at.
struct Sub(String, String);

/// Subscribes to the folders (none: all of them) for every event type but `without`.
async fn subscribe(e: &Env, folders: &[&str], without: &str) -> Sub {
    let ids: String = folders.iter().map(|f| format!(r#"<t:FolderId Id="{f}"/>"#)).collect();
    let (every, ids) = if folders.is_empty() { (r#" SubscribeToAllFolders="true""#, ids) } else { ("", format!("<t:FolderIds>{ids}</t:FolderIds>")) };
    let types: String = TYPES.iter().filter(|t| **t != without).map(|t| format!("<t:EventType>{t}</t:EventType>")).collect();
    let (d, _) = call(e, &format!("<m:Subscribe><m:PullSubscriptionRequest{every}>{ids}<t:EventTypes>{types}</t:EventTypes><t:Timeout>10</t:Timeout></m:PullSubscriptionRequest></m:Subscribe>")).await;
    Sub(first(&d, "SubscriptionId").trimmed().to_owned(), first(&d, "Watermark").trimmed().to_owned())
}

/// The new item events: kind, item, folder and, for a moved item, the old id and folder.
async fn events(e: &Env, s: &mut Sub) -> Vec<(&'static str, String, String, Option<(String, String)>)> {
    let (d, _) = call(e, &format!("<m:GetEvents><m:SubscriptionId>{}</m:SubscriptionId><m:Watermark>{}</m:Watermark></m:GetEvents>", s.0, s.1)).await;
    let n = first(&d, "Notification");
    let mut out = Vec::new();
    for ev in &n.children {
        if let Some(w) = ev.t_text("Watermark") {
            s.1 = w.to_owned();
        }
        let id = |name: &str| ev.t(name).and_then(|i| i.attr("Id")).map(str::to_owned);
        if let (Some(kind), Some(item)) = (TYPES.iter().find(|t| **t == ev.name), id("ItemId")) {
            out.push((*kind, item, id("ParentFolderId").unwrap(), id("OldItemId").zip(id("OldParentFolderId"))));
        }
    }
    out
}

fn moved(id: &str, folder: &str, old: &str, old_folder: &str) -> (&'static str, String, String, Option<(String, String)>) {
    ("MovedEvent", id.into(), folder.into(), Some((old.into(), old_folder.into())))
}

fn plain(kind: &'static str, id: &str, folder: &str) -> (&'static str, String, String, Option<(String, String)>) {
    (kind, id.into(), folder.into(), None)
}

/// One moved event, for the watchers of either folder.
#[tokio::test]
async fn a_move_is_one_event_in_both_folders() {
    let e = env().await;
    let (a, b, c) = (folder(&e, "A").await, folder(&e, "B").await, folder(&e, "C").await);
    let m = message(&e, &a).await;
    let (mut on_a, mut on_b, mut on_c, mut on_all) = (subscribe(&e, &[&a], "").await, subscribe(&e, &[&b], "").await, subscribe(&e, &[&c], "").await, subscribe(&e, &[], "").await);
    let (mut a_without, mut b_without) = (subscribe(&e, &[&a], "MovedEvent").await, subscribe(&e, &[&b], "MovedEvent").await);
    let m2 = move_to(&e, &m, &b).await;
    assert_ne!(m, m2);
    let want = [moved(&m2, &b, &m, &a)];
    for s in [&mut on_a, &mut on_b, &mut on_all] {
        assert_eq!(events(&e, s).await, want);
        assert!(events(&e, s).await.is_empty(), "told once");
    }
    for s in [&mut on_c, &mut a_without, &mut b_without] {
        assert!(events(&e, s).await.is_empty());
    }
    // There and back again before the next question: both moves, for both.
    let m3 = move_to(&e, &m2, &a).await;
    let m4 = move_to(&e, &m3, &b).await;
    let want = [moved(&m3, &a, &m2, &b), moved(&m4, &b, &m3, &a)];
    for s in [&mut on_a, &mut on_b, &mut on_all] {
        assert_eq!(events(&e, s).await, want);
    }
    assert!(events(&e, &mut on_c).await.is_empty());
}

#[tokio::test]
async fn a_move_has_the_elements_of_the_schema_in_order() {
    let e = env().await;
    let (a, b) = (folder(&e, "A").await, folder(&e, "B").await);
    let m = message(&e, &a).await;
    let s = subscribe(&e, &[&a], "").await;
    move_to(&e, &m, &b).await;
    let (d, _) = call(&e, &format!("<m:GetEvents><m:SubscriptionId>{}</m:SubscriptionId><m:Watermark>{}</m:Watermark></m:GetEvents>", s.0, s.1)).await;
    let ev = first(&d, "MovedEvent");
    let got: Vec<_> = ev.children.iter().map(|c| (c.name.as_str(), c.attr("ChangeKey").unwrap_or(""))).collect();
    let want = [("Watermark", ""), ("TimeStamp", ""), ("ItemId", "CQAAAA=="), ("ParentFolderId", "AQAAAA=="), ("OldItemId", "CQAAAA=="), ("OldParentFolderId", "AQAAAA==")];
    assert_eq!(got, want);
}

#[tokio::test]
async fn deletes_that_keep_the_item_are_moves() {
    let e = env().await;
    let a = folder(&e, "A").await;
    let (m1, m2, m3) = (message(&e, &a).await, message(&e, &a).await, message(&e, &a).await);
    let mut s = subscribe(&e, &[&a], "").await;
    delete(&e, "MoveToDeletedItems", &m1).await;
    delete(&e, "SoftDelete", &m2).await;
    delete(&e, "HardDelete", &m3).await;
    let got = events(&e, &mut s).await;
    assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), ["MovedEvent", "MovedEvent", "DeletedEvent"]);
    assert_eq!((got[0].3.as_ref().unwrap(), got[1].3.as_ref().unwrap()), (&(m1, a.clone()), &(m2, a.clone())));
    assert!(got[0].2 != a && got[1].2 != a && got[0].2 != got[1].2);
    assert_eq!(got[2], plain("DeletedEvent", &m3, &a));
}

/// An item that came and left between two questions is told as created and moved, or created and deleted.
#[tokio::test]
async fn what_happened_before_and_after_a_move_is_told() {
    let e = env().await;
    let (a, b) = (folder(&e, "A").await, folder(&e, "B").await);
    let (mut on_a, mut on_b) = (subscribe(&e, &[&a], "NewMailEvent").await, subscribe(&e, &[&b], "NewMailEvent").await);
    let m = message(&e, &a).await;
    let m2 = move_to(&e, &m, &b).await;
    assert_eq!(events(&e, &mut on_a).await, [plain("CreatedEvent", &m, &a), moved(&m2, &b, &m, &a)]);
    assert_eq!(events(&e, &mut on_b).await, [moved(&m2, &b, &m, &a)]);
    let n = message(&e, &a).await;
    delete(&e, "HardDelete", &n).await;
    assert_eq!(events(&e, &mut on_a).await, [plain("CreatedEvent", &n, &a), plain("DeletedEvent", &n, &a)]);
    // Moved, then changed; moved, then deleted.
    let m3 = move_to(&e, &m2, &a).await;
    let change = format!(
        r#"<m:UpdateItem MessageDisposition="SaveOnly" ConflictResolution="AlwaysOverwrite"><m:ItemChanges><t:ItemChange><t:ItemId Id="{m3}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:Subject"/><t:Message><t:Subject>x</t:Subject></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#
    );
    assert_eq!(codes(&call(&e, &change).await.0), ["NoError"]);
    assert_eq!(events(&e, &mut on_a).await, [moved(&m3, &a, &m2, &b), plain("ModifiedEvent", &m3, &a)]);
    assert_eq!(events(&e, &mut on_b).await, [moved(&m3, &a, &m2, &b)]);
    let m4 = move_to(&e, &m3, &b).await;
    delete(&e, "HardDelete", &m4).await;
    assert_eq!(events(&e, &mut on_b).await, [moved(&m4, &b, &m3, &a), plain("DeletedEvent", &m4, &b)]);
    assert_eq!(events(&e, &mut on_a).await, [moved(&m4, &b, &m3, &a)]);
}

/// The messages of a deleted folder are deleted with it, for a watcher of all folders.
#[tokio::test]
async fn a_deleted_folder_takes_its_messages_along() {
    let e = env().await;
    let a = folder(&e, "A").await;
    let m = message(&e, &a).await;
    let mut s = subscribe(&e, &[], "").await;
    let (d, _) = call(&e, &format!(r#"<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds><t:FolderId Id="{a}"/></m:FolderIds></m:DeleteFolder>"#)).await;
    assert_eq!(codes(&d), ["NoError"]);
    assert_eq!(events(&e, &mut s).await, [plain("DeletedEvent", &m, &a)]);
}
