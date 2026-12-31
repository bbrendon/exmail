//! The notification events of copies, folder changes, saves and the event history's watermarks. The expected lines are
//! those recorded on the lab server.

use std::collections::HashMap;

use axum::{body::Body, http::Request};
use ex_store::Flags;

use crate::tests::{Env, call, codes, env, first};

const TYPES: [&str; 6] = ["NewMailEvent", "CreatedEvent", "DeletedEvent", "ModifiedEvent", "MovedEvent", "CopiedEvent"];
const DISTINGUISHED: [&str; 4] = ["inbox", "deleteditems", "recoverableitemsdeletions", "msgfolderroot"];

/// The mailbox with names for the ids of its events, as the lab record writes them.
struct Box_ {
    e: Env,
    names: HashMap<String, String>,
}

struct Sub(String, String);

fn id_of(n: &crate::xml::Node, name: &str) -> String {
    first(n, name).attr("Id").unwrap().to_owned()
}

fn fid(id: &str) -> String {
    if DISTINGUISHED.contains(&id) { format!(r#"<t:DistinguishedFolderId Id="{id}"/>"#) } else { format!(r#"<t:FolderId Id="{id}"/>"#) }
}

impl Box_ {
    async fn new() -> Self {
        let mut b = Self { e: env().await, names: HashMap::new() };
        for d in DISTINGUISHED {
            let n = b.ok(&format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds>{}</m:FolderIds></m:GetFolder>"#, fid(d))).await;
            b.names.insert(id_of(&n, "FolderId"), d.to_owned());
        }
        b
    }

    async fn ok(&self, body: &str) -> crate::xml::Node {
        let (d, text) = call(&self.e, body).await;
        assert!(codes(&d).iter().all(|c| *c == "NoError"), "{text}");
        d
    }

    async fn folder(&mut self, name: &str, parent: &str) -> String {
        let d = self.ok(&format!(r#"<m:CreateFolder><m:ParentFolderId>{}</m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>{name}</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>"#, fid(parent))).await;
        let id = id_of(&d, "FolderId");
        self.names.insert(id.clone(), name.to_owned());
        id
    }

    async fn message(&mut self, folder: &str, name: &str) -> String {
        let d = self.ok(&format!(r#"<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId>{}</m:SavedItemFolderId><m:Items><t:Message><t:Subject>{name}</t:Subject></t:Message></m:Items></m:CreateItem>"#, fid(folder))).await;
        let id = id_of(&d, "ItemId");
        self.names.insert(id.clone(), name.to_owned());
        id
    }

    /// CopyItem or MoveItem; the new id is named `name`.
    async fn item_op(&mut self, op: &str, id: &str, to: &str, name: &str) -> String {
        let d = self.ok(&format!(r#"<m:{op}Item><m:ToFolderId>{}</m:ToFolderId><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:{op}Item>"#, fid(to))).await;
        let new = id_of(&d, "ItemId");
        self.names.insert(new.clone(), name.to_owned());
        new
    }

    async fn folder_op(&mut self, op: &str, id: &str, to: &str, name: &str) -> String {
        let d = self.ok(&format!(r#"<m:{op}Folder><m:ToFolderId>{}</m:ToFolderId><m:FolderIds>{}</m:FolderIds></m:{op}Folder>"#, fid(to), fid(id))).await;
        let new = id_of(&d, "FolderId");
        self.names.entry(new.clone()).or_insert_with(|| name.to_owned());
        new
    }

    async fn subject(&self, id: &str, subject: &str) {
        self.ok(&format!(
            r#"<m:UpdateItem MessageDisposition="SaveOnly" ConflictResolution="AlwaysOverwrite"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:Subject"/><t:Message><t:Subject>{subject}</t:Subject></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#
        ))
        .await;
    }

    async fn rename(&self, folder: &str, name: &str) {
        self.ok(&format!(
            r#"<m:UpdateFolder><m:FolderChanges><t:FolderChange>{}<t:Updates><t:SetFolderField><t:FieldURI FieldURI="folder:DisplayName"/><t:Folder><t:DisplayName>{name}</t:DisplayName></t:Folder></t:SetFolderField></t:Updates></t:FolderChange></m:FolderChanges></m:UpdateFolder>"#,
            fid(folder)
        ))
        .await;
    }

    async fn delete(&self, kind: &str, id: &str) {
        self.ok(&format!(r#"<m:DeleteItem DeleteType="{kind}"><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:DeleteItem>"#)).await;
    }

    async fn delete_folder(&self, kind: &str, id: &str) {
        self.ok(&format!(r#"<m:DeleteFolder DeleteType="{kind}"><m:FolderIds>{}</m:FolderIds></m:DeleteFolder>"#, fid(id))).await;
    }

    async fn empty(&self, kind: &str, id: &str, subfolders: bool) {
        self.ok(&format!(r#"<m:EmptyFolder DeleteType="{kind}" DeleteSubFolders="{subfolders}"><m:FolderIds>{}</m:FolderIds></m:EmptyFolder>"#, fid(id))).await;
    }

    async fn subscribe_body(&self, folders: &[&str], watermark: Option<&str>) -> String {
        let ids: String = folders.iter().map(|f| fid(f)).collect();
        let (every, ids) = if folders.is_empty() { (r#" SubscribeToAllFolders="true""#, ids) } else { ("", format!("<t:FolderIds>{ids}</t:FolderIds>")) };
        let types: String = TYPES.iter().map(|t| format!("<t:EventType>{t}</t:EventType>")).collect();
        let watermark = watermark.map(|w| format!("<t:Watermark>{w}</t:Watermark>")).unwrap_or_default();
        format!("<m:Subscribe><m:PullSubscriptionRequest{every}>{ids}<t:EventTypes>{types}</t:EventTypes>{watermark}<t:Timeout>10</t:Timeout></m:PullSubscriptionRequest></m:Subscribe>")
    }

    async fn sub(&self, folders: &[&str]) -> Sub {
        let d = self.ok(&self.subscribe_body(folders, None).await).await;
        Sub(first(&d, "SubscriptionId").trimmed().to_owned(), first(&d, "Watermark").trimmed().to_owned())
    }

    /// One GetEvents: the lines of its events (none for a status event) and MoreEvents.
    async fn get(&self, s: &mut Sub) -> (Vec<String>, bool) {
        let d = self.ok(&format!("<m:GetEvents><m:SubscriptionId>{}</m:SubscriptionId><m:Watermark>{}</m:Watermark></m:GetEvents>", s.0, s.1)).await;
        let n = first(&d, "Notification");
        let mut lines = Vec::new();
        for ev in &n.children {
            let Some(w) = ev.t_text("Watermark") else { continue };
            s.1 = w.to_owned();
            if ev.name == "StatusEvent" {
                continue;
            }
            let mut line = ev.name.clone();
            for (tag, short) in [("ItemId", "Item"), ("FolderId", "F"), ("ParentFolderId", "ParentF"), ("OldItemId", "OldItem"), ("OldFolderId", "OldF"), ("OldParentFolderId", "OldParentF")] {
                if let Some(id) = ev.t(tag).and_then(|i| i.attr("Id")) {
                    line += &format!(" {short}={}", self.names.get(id).map_or("?", String::as_str));
                }
            }
            lines.push(line);
        }
        (lines, first(&d, "MoreEvents").trimmed() == "true")
    }

    async fn events(&self, s: &mut Sub) -> Vec<String> {
        self.get(s).await.0
    }
}

/// Lab: "copy msg A>B", "copy msg A>A", "copy msg to deleteditems", "copy, then change copy".
#[tokio::test]
async fn a_copy_is_a_copied_event() {
    let mut b = Box_::new().await;
    let (a, to) = (b.folder("A", "inbox").await, b.folder("B", "inbox").await);
    let m = b.message(&a, "m").await;
    let (mut on_a, mut on_b, mut all) = (b.sub(&[&a]).await, b.sub(&[&to]).await, b.sub(&[]).await);
    let copy = b.item_op("Copy", &m, &to, "copy").await;
    let want = ["CopiedEvent Item=copy ParentF=B OldItem=m OldParentF=A"];
    assert_eq!(b.events(&mut on_b).await, want);
    assert_eq!(b.events(&mut all).await, want);
    assert!(b.events(&mut on_a).await.is_empty(), "the old folder is matched for moves only");
    b.item_op("Copy", &m, &a, "same").await;
    assert_eq!(b.events(&mut on_a).await, ["CopiedEvent Item=same ParentF=A OldItem=m OldParentF=A"]);
    b.item_op("Copy", &m, "deleteditems", "binned").await;
    assert_eq!(b.events(&mut all).await, ["CopiedEvent Item=same ParentF=A OldItem=m OldParentF=A", "CopiedEvent Item=binned ParentF=deleteditems OldItem=m OldParentF=A"]);
    b.subject(&copy, "x").await;
    assert_eq!(b.events(&mut on_b).await, ["ModifiedEvent Item=copy ParentF=B"]);
}

/// Lab: "create", "create, change", "create, change, delete", "change subject", "two changes", "change, move".
#[tokio::test]
async fn saves_and_changes() {
    let mut b = Box_::new().await;
    let (a, to) = (b.folder("A", "inbox").await, b.folder("B", "inbox").await);
    let mut s = b.sub(&[&a]).await;
    let m = b.message(&a, "new").await;
    assert_eq!(b.events(&mut s).await, ["CreatedEvent Item=new ParentF=A"], "saved: no new mail, no modification");
    let n = b.message(&a, "other").await;
    b.subject(&n, "x").await;
    b.delete("HardDelete", &n).await;
    assert_eq!(b.events(&mut s).await, ["CreatedEvent Item=other ParentF=A", "ModifiedEvent Item=other ParentF=A", "DeletedEvent Item=other ParentF=A"]);
    // Two changes are one event, in the place of the last one.
    let o = b.message(&a, "third").await;
    b.events(&mut s).await;
    b.subject(&m, "one").await;
    b.subject(&o, "two").await;
    b.subject(&m, "three").await;
    assert_eq!(b.events(&mut s).await, ["ModifiedEvent Item=third ParentF=A", "ModifiedEvent Item=new ParentF=A"]);
    b.subject(&m, "four").await;
    let moved = b.item_op("Move", &m, &to, "moved").await;
    assert_eq!(b.events(&mut s).await, ["ModifiedEvent Item=new ParentF=A", "MovedEvent Item=moved ParentF=B OldItem=new OldParentF=A"]);
    assert_ne!(m, moved);
}

/// Lab: "folder create", "folder rename", "folder move A>B", "folder move then rename", "folder to deleteditems".
#[tokio::test]
async fn folder_changes_are_events() {
    let mut b = Box_::new().await;
    let (a, to) = (b.folder("A", "inbox").await, b.folder("B", "inbox").await);
    let mut on_a = b.sub(&[&a]).await;
    let g = b.folder("G", &a).await;
    assert_eq!(b.events(&mut on_a).await, ["CreatedEvent F=G ParentF=A"]);
    let (mut on_b, mut on_g, mut all) = (b.sub(&[&to]).await, b.sub(&[&g]).await, b.sub(&[]).await);
    b.rename(&g, "G2").await;
    for s in [&mut on_a, &mut on_g, &mut all] {
        assert_eq!(b.events(s).await, ["ModifiedEvent F=G ParentF=A"]);
    }
    assert!(b.events(&mut on_b).await.is_empty());
    b.folder_op("Move", &g, &to, "G").await;
    let want = ["MovedEvent F=G ParentF=B OldF=G OldParentF=A"];
    for s in [&mut on_a, &mut on_b, &mut on_g, &mut all] {
        assert_eq!(b.events(s).await, want);
    }
    b.rename(&g, "G3").await;
    assert_eq!(b.events(&mut on_b).await, ["ModifiedEvent F=G ParentF=B"]);
    b.events(&mut on_g).await;
    b.delete_folder("MoveToDeletedItems", &g).await;
    assert_eq!(b.events(&mut on_g).await, ["MovedEvent F=G ParentF=deleteditems OldF=G OldParentF=B"]);
    assert_eq!(b.events(&mut on_b).await, ["MovedEvent F=G ParentF=deleteditems OldF=G OldParentF=B"]);
}

/// A: folder G with a message and a subfolder H with a message, and a message of A itself.
async fn tree(b: &mut Box_) -> (String, String, String) {
    let a = b.folder("A", "inbox").await;
    let g = b.folder("G", &a).await;
    b.message(&g, "inG").await;
    let h = b.folder("H", &g).await;
    b.message(&h, "inH").await;
    b.message(&a, "m").await;
    (a, g, h)
}

/// Lab: "folder copy A>B".
#[tokio::test]
async fn a_folder_copy_copies_each_folder_and_item() {
    let mut b = Box_::new().await;
    let (_, g, _) = tree(&mut b).await;
    let to = b.folder("B", "inbox").await;
    let (mut on_b, mut all) = (b.sub(&[&to]).await, b.sub(&[]).await);
    let copy = b.folder_op("Copy", &g, &to, "Gcopy").await;
    let d = b.ok(&format!(r#"<m:FindFolder Traversal="Shallow"><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:ParentFolderIds>{}</m:ParentFolderIds></m:FindFolder>"#, fid(&copy))).await;
    b.names.insert(id_of(&d, "FolderId"), "Hcopy".to_owned());
    assert_eq!(b.events(&mut on_b).await, ["CopiedEvent F=Gcopy ParentF=B OldF=G OldParentF=A"]);
    assert_eq!(
        b.events(&mut all).await,
        [
            "CopiedEvent F=Gcopy ParentF=B OldF=G OldParentF=A",
            "CopiedEvent F=Hcopy ParentF=Gcopy OldF=H OldParentF=G",
            "CopiedEvent Item=? ParentF=Hcopy OldItem=inH OldParentF=H",
            "CopiedEvent Item=? ParentF=Gcopy OldItem=inG OldParentF=G",
        ]
    );
}

/// Lab: "folder hard delete", "folder soft delete".
#[tokio::test]
async fn deleted_folders_and_their_messages() {
    let mut b = Box_::new().await;
    let (a, g, _) = tree(&mut b).await;
    let mut all = b.sub(&[]).await;
    b.delete_folder("HardDelete", &g).await;
    // The folders go only after every item (the lab tells each folder right after its own items).
    assert_eq!(b.events(&mut all).await, ["DeletedEvent Item=inH ParentF=H", "DeletedEvent Item=inG ParentF=G", "DeletedEvent F=H ParentF=G", "DeletedEvent F=G ParentF=A"]);
    let g = b.folder("G2", &a).await;
    b.message(&g, "g").await;
    let h = b.folder("H2", &g).await;
    b.message(&h, "h").await;
    let (mut all, mut on_g) = (b.sub(&[]).await, b.sub(&[&g]).await);
    b.delete_folder("SoftDelete", &g).await;
    assert_eq!(
        b.events(&mut all).await,
        [
            "MovedEvent Item=? ParentF=recoverableitemsdeletions OldItem=h OldParentF=H2",
            "MovedEvent Item=? ParentF=recoverableitemsdeletions OldItem=g OldParentF=G2",
            "DeletedEvent F=H2 ParentF=G2",
            "DeletedEvent F=G2 ParentF=A",
        ]
    );
    assert_eq!(b.events(&mut on_g).await, ["MovedEvent Item=? ParentF=recoverableitemsdeletions OldItem=g OldParentF=G2", "DeletedEvent F=H2 ParentF=G2", "DeletedEvent F=G2 ParentF=A"]);
}

/// Lab: "empty A hard, subfolders", "empty A soft, subfolders".
#[tokio::test]
async fn an_emptied_folder() {
    let mut b = Box_::new().await;
    let (a, _, _) = tree(&mut b).await;
    let mut all = b.sub(&[]).await;
    b.empty("HardDelete", &a, true).await;
    assert_eq!(
        b.events(&mut all).await,
        ["DeletedEvent Item=inH ParentF=H", "DeletedEvent Item=inG ParentF=G", "DeletedEvent Item=m ParentF=A", "DeletedEvent F=H ParentF=G", "DeletedEvent F=G ParentF=A"]
    );
    let g = b.folder("G2", &a).await;
    b.message(&g, "g").await;
    let h = b.folder("H2", &g).await;
    b.message(&h, "h").await;
    b.message(&a, "own").await;
    let mut all = b.sub(&[]).await;
    b.empty("SoftDelete", &a, true).await;
    assert_eq!(
        b.events(&mut all).await,
        [
            "MovedEvent Item=? ParentF=recoverableitemsdeletions OldItem=own OldParentF=A",
            "MovedEvent Item=? ParentF=recoverableitemsdeletions OldItem=h OldParentF=H2",
            "MovedEvent Item=? ParentF=recoverableitemsdeletions OldItem=g OldParentF=G2",
            "DeletedEvent F=H2 ParentF=G2",
            "DeletedEvent F=G2 ParentF=A",
        ]
    );
}

/// Lab: delivery gives CreatedEvent then NewMailEvent.
#[tokio::test]
async fn delivered_mail_is_created_and_new() {
    let b = Box_::new().await;
    let mut s = b.sub(&["inbox"]).await;
    b.ok(r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:Message><t:Subject>hi</t:Subject><t:ToRecipients><t:Mailbox><t:EmailAddress>alice@example.test</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>"#).await;
    assert_eq!(b.events(&mut s).await, ["CreatedEvent Item=? ParentF=inbox", "NewMailEvent Item=? ParentF=inbox"]);
}

/// Lab: "50-event limit"; only the subscription's events count, and the watermark passes the others.
#[tokio::test]
async fn fifty_events_of_the_subscription_at_a_time() {
    let mut b = Box_::new().await;
    let (a, busy) = (b.folder("A", "inbox").await, b.folder("B", "inbox").await);
    let account = b.e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let folders = b.e.state.store.folders(account.id).await.unwrap();
    let row = |name: &str| folders.iter().find(|f| f.display_name == name).unwrap().id;
    let mut s = b.sub(&[&a]).await;
    let store = b.e.state.store.clone();
    let put = async |folder: i64| {
        store.append_message(account.id, folder, b"Subject: x\r\n\r\nx\r\n", Flags(0), &[], None).await.unwrap();
    };
    for _ in 0..60 {
        put(row("A")).await;
    }
    for _ in 0..30 {
        put(row("B")).await;
    }
    let (first_batch, more) = b.get(&mut s).await;
    assert_eq!((first_batch.len(), more), (50, true));
    let (rest, more) = b.get(&mut s).await;
    assert_eq!((rest.len(), more), (10, false));
    // Only events of the other folder: a status event whose watermark is past them.
    for _ in 0..60 {
        put(row("B")).await;
    }
    let before = s.1.clone();
    assert_eq!(b.get(&mut s).await, (Vec::new(), false));
    assert_ne!(s.1, before);
    let mut other = b.sub(&[&busy]).await;
    assert!(b.events(&mut other).await.is_empty());
}

fn refused(d: &crate::xml::Node) -> (String, &str) {
    (codes(d)[0].to_string(), first(d, "MessageText").trimmed())
}

/// Lab: "Subscribe with watermarks".
#[tokio::test]
async fn watermarks_of_the_history() {
    let mut b = Box_::new().await;
    let a = b.folder("A", "inbox").await;
    let old = b.sub(&[&a]).await;
    b.message(&a, "one").await;
    b.message(&a, "two").await;
    // An earlier watermark of the mailbox replays the events.
    let d = b.ok(&b.subscribe_body(&[&a], Some(&old.1)).await).await;
    let mut again = Sub(first(&d, "SubscriptionId").trimmed().to_owned(), old.1.clone());
    assert_eq!(b.events(&mut again).await, ["CreatedEvent Item=one ParentF=A", "CreatedEvent Item=two ParentF=A"]);
    // Of another database.
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut bytes = STANDARD.decode(&old.1).unwrap();
    assert_eq!((bytes.len(), bytes[0], bytes[28]), (29, 1, 0));
    bytes[4] ^= 1;
    let (d, _) = call(&b.e, &b.subscribe_body(&[&a], Some(&STANDARD.encode(&bytes))).await).await;
    assert_eq!(codes(&d), ["ErrorInvalidWatermark"]);
    // Its events have been removed.
    let store = &b.e.state.store;
    assert!(store.prune_events(chrono::Utc::now() + chrono::TimeDelta::days(8)).await.unwrap() >= 2);
    let (d, _) = call(&b.e, &b.subscribe_body(&[&a], Some(&old.1)).await).await;
    assert_eq!(refused(&d), ("ErrorEventNotFound".to_string(), "The watermark used for creating this subscription was not found., An exception occurred while reading the MDB event history."));
}

#[tokio::test]
async fn streaming_sends_every_event() {
    use http_body_util::BodyExt;
    let mut b = Box_::new().await;
    let a = b.folder("A", "inbox").await;
    let types: String = TYPES.iter().map(|t| format!("<t:EventType>{t}</t:EventType>")).collect();
    let d = b.ok(&format!("<m:Subscribe><m:StreamingSubscriptionRequest><t:FolderIds>{}</t:FolderIds><t:EventTypes>{types}</t:EventTypes></m:StreamingSubscriptionRequest></m:Subscribe>", fid(&a))).await;
    let sub = first(&d, "SubscriptionId").trimmed().to_owned();
    let body = crate::tests::envelope(Some("Exchange2013_SP1"), &format!("<m:GetStreamingEvents><m:SubscriptionIds><t:SubscriptionId>{sub}</t:SubscriptionId></m:SubscriptionIds><m:ConnectionTimeout>1</m:ConnectionTimeout></m:GetStreamingEvents>"));
    let auth = crate::tests::basic("alice@example.test", crate::tests::PW);
    let req = Request::builder().method("POST").uri("/EWS/Exchange.asmx").header("authorization", auth).header("content-type", "text/xml; charset=utf-8").body(Body::from(body)).unwrap();
    let mut body = crate::handle(b.e.state.clone(), req).await.into_body();
    let mut next = async || String::from_utf8_lossy(&tokio::time::timeout(std::time::Duration::from_secs(5), body.frame()).await.expect("timeout").expect("stream ended").unwrap().into_data().unwrap()).into_owned();
    assert!(next().await.contains("<m:ConnectionStatus>OK</m:ConnectionStatus>"));
    let account = b.e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let folder = b.e.state.store.folders(account.id).await.unwrap().iter().find(|f| f.display_name == "A").unwrap().id;
    for _ in 0..60 {
        b.e.state.store.append_message(account.id, folder, b"Subject: x\r\n\r\nx\r\n", Flags(0), &[], None).await.unwrap();
    }
    let mut got = 0;
    for _ in 0..30 {
        got += next().await.matches("<t:CreatedEvent>").count();
        if got == 60 {
            break;
        }
    }
    assert_eq!(got, 60);
}

/// An open GetStreamingEvents connection.
struct Stream(Body);

impl Stream {
    async fn open(b: &Box_, subs: &[&str]) -> Self {
        let ids: String = subs.iter().map(|s| format!("<t:SubscriptionId>{s}</t:SubscriptionId>")).collect();
        let body = crate::tests::envelope(Some("Exchange2013_SP1"), &format!("<m:GetStreamingEvents><m:SubscriptionIds>{ids}</m:SubscriptionIds><m:ConnectionTimeout>1</m:ConnectionTimeout></m:GetStreamingEvents>"));
        let auth = crate::tests::basic("alice@example.test", crate::tests::PW);
        let req = Request::builder().method("POST").uri("/EWS/Exchange.asmx").header("authorization", auth).header("content-type", "text/xml; charset=utf-8").body(Body::from(body)).unwrap();
        Self(crate::handle(b.e.state.clone(), req).await.into_body())
    }

    async fn raw(&mut self) -> Option<String> {
        use http_body_util::BodyExt;
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), self.0.frame()).await.expect("timeout")?;
        Some(String::from_utf8_lossy(&frame.unwrap().into_data().unwrap()).into_owned())
    }

    /// The next message that is not a heartbeat.
    async fn message(&mut self) -> String {
        loop {
            let m = self.raw().await.expect("stream ended");
            if !m.contains("<m:ConnectionStatus>OK</m:ConnectionStatus>") {
                return m;
            }
        }
    }

    async fn ok(&mut self) {
        let m = self.raw().await.expect("stream ended");
        assert!(m.contains("<m:ConnectionStatus>OK</m:ConnectionStatus>"), "{m}");
    }

    async fn closed(mut self) {
        assert!(self.message().await.contains("<m:ConnectionStatus>Closed</m:ConnectionStatus>"));
        assert!(self.raw().await.is_none());
    }
}

/// A streaming subscription to one folder, and a way to put a message there.
async fn streaming_sub(b: &mut Box_) -> (String, i64, i64) {
    let a = b.folder("A", "inbox").await;
    let types: String = TYPES.iter().map(|t| format!("<t:EventType>{t}</t:EventType>")).collect();
    let d = b.ok(&format!("<m:Subscribe><m:StreamingSubscriptionRequest><t:FolderIds>{}</t:FolderIds><t:EventTypes>{types}</t:EventTypes></m:StreamingSubscriptionRequest></m:Subscribe>", fid(&a))).await;
    let account = b.e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let folder = b.e.state.store.folders(account.id).await.unwrap().iter().find(|f| f.display_name == "A").unwrap().id;
    (first(&d, "SubscriptionId").trimmed().to_owned(), account.id, folder)
}

async fn put(b: &Box_, account: i64, folder: i64, count: usize) {
    for _ in 0..count {
        b.e.state.store.append_message(account, folder, b"Subject: x\r\n\r\nx\r\n", Flags(0), &[], None).await.unwrap();
    }
}

fn created(m: &str) -> usize {
    m.matches("<t:CreatedEvent>").count()
}

/// What happens before a connection, or between two, is told on the next; no watermarks (lab).
#[tokio::test]
async fn a_streaming_subscription_keeps_its_events_between_connections() {
    let mut b = Box_::new().await;
    let (sub, account, folder) = streaming_sub(&mut b).await;
    put(&b, account, folder, 1).await;
    let mut c = Stream::open(&b, &[&sub]).await;
    c.ok().await;
    let m = c.message().await;
    assert_eq!(created(&m), 1, "{m}");
    for absent in ["Watermark", "MoreEvents", "ConnectionStatus"] {
        assert!(!m.contains(absent), "{m}");
    }
    drop(c);
    put(&b, account, folder, 2).await;
    let mut c = Stream::open(&b, &[&sub]).await;
    c.ok().await;
    assert_eq!(created(&c.message().await), 2);
    // A hundred events in one message.
    drop(c);
    put(&b, account, folder, 150).await;
    let mut c = Stream::open(&b, &[&sub]).await;
    assert_eq!((created(&c.message().await), created(&c.message().await)), (100, 50));
}

/// More than 500 events waiting are dropped with an error and the subscription goes on.
#[tokio::test]
async fn too_many_waiting_events_are_missed() {
    let mut b = Box_::new().await;
    let (sub, account, folder) = streaming_sub(&mut b).await;
    put(&b, account, folder, 501).await;
    let mut c = Stream::open(&b, &[&sub]).await;
    let m = c.message().await;
    assert!(m.contains("<m:ResponseCode>ErrorMissedNotificationEvents</m:ResponseCode>") && m.contains(&format!("<m:ErrorSubscriptionIds><m:SubscriptionId>{sub}</m:SubscriptionId></m:ErrorSubscriptionIds>")), "{m}");
    put(&b, account, folder, 1).await;
    assert_eq!(created(&c.message().await), 1);
}

/// Lab: a second connection takes the subscription over; Unsubscribe ends the one that has it.
#[tokio::test]
async fn one_connection_per_subscription() {
    let mut b = Box_::new().await;
    let (sub, account, folder) = streaming_sub(&mut b).await;
    let mut one = Stream::open(&b, &[&sub]).await;
    one.ok().await;
    let mut two = Stream::open(&b, &[&sub]).await;
    two.ok().await;
    let m = one.message().await;
    assert!(m.contains("<m:ResponseCode>ErrorNewEventStreamConnectionOpened</m:ResponseCode>") && m.contains(&sub), "{m}");
    one.closed().await;
    put(&b, account, folder, 1).await;
    assert_eq!(created(&two.message().await), 1);
    b.ok(&format!("<m:Unsubscribe><m:SubscriptionId>{sub}</m:SubscriptionId></m:Unsubscribe>")).await;
    let m = two.message().await;
    assert!(m.contains("<m:ResponseCode>ErrorSubscriptionUnsubscribed</m:ResponseCode>"), "{m}");
    two.closed().await;
}

/// Lab: the status first, then the ids that cannot be served.
#[tokio::test]
async fn a_streaming_connection_serves_the_good_subscriptions() {
    let mut b = Box_::new().await;
    let (sub, account, folder) = streaming_sub(&mut b).await;
    let pull = b.sub(&["inbox"]).await;
    let mut c = Stream::open(&b, &[&sub, "bm90LWEtc3Vic2NyaXB0aW9u", &pull.0]).await;
    c.ok().await;
    let m = c.message().await;
    assert!(m.contains("<m:ResponseCode>ErrorInvalidSubscription</m:ResponseCode>") && m.contains(&pull.0) && !m.contains(&sub), "{m}");
    put(&b, account, folder, 1).await;
    assert_eq!(created(&c.message().await), 1);
    let c = Stream::open(&b, &["x"]).await;
    let mut c = c;
    assert!(c.message().await.contains("ErrorInvalidSubscription"));
    c.closed().await;
}

/// The heartbeat keeps its own time however much happens elsewhere in the mailbox.
#[tokio::test]
async fn the_heartbeat_is_not_starved() {
    crate::ops::notify::HEARTBEAT_MS.store(200, std::sync::atomic::Ordering::Relaxed);
    let mut b = Box_::new().await;
    let (sub, account, _) = streaming_sub(&mut b).await;
    let other = b.folder("B", "inbox").await;
    let other_row = b.e.state.store.folders(account).await.unwrap().iter().find(|f| f.display_name == "B").unwrap().id;
    drop(other);
    let mut c = Stream::open(&b, &[&sub]).await;
    c.ok().await;
    let busy = async {
        for _ in 0..200 {
            put(&b, account, other_row, 1).await;
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        _ = busy => panic!("no heartbeat while the mailbox was busy"),
        _ = c.ok() => {}
    }
}

/// Events that are no longer kept end the pull subscription.
#[tokio::test]
async fn an_old_watermark_ends_the_subscription() {
    let mut b = Box_::new().await;
    let a = b.folder("A", "inbox").await;
    let s = b.sub(&[&a]).await;
    b.message(&a, "one").await;
    b.message(&a, "two").await;
    assert!(b.e.state.store.prune_events(chrono::Utc::now() + chrono::TimeDelta::days(8)).await.unwrap() >= 2);
    let get = format!("<m:GetEvents><m:SubscriptionId>{}</m:SubscriptionId><m:Watermark>{}</m:Watermark></m:GetEvents>", s.0, s.1);
    let (d, _) = call(&b.e, &get).await;
    assert_eq!(codes(&d), ["ErrorEventNotFound"]);
    let (d, _) = call(&b.e, &get).await;
    assert_eq!(codes(&d), ["ErrorSubscriptionNotFound"]);
}

/// The subfolders move to Deleted Items with their contents (lab).
#[tokio::test]
async fn emptying_to_deleted_items_moves_the_subfolders() {
    let mut b = Box_::new().await;
    let a = b.folder("A", "inbox").await;
    let g = b.folder("G", &a).await;
    b.message(&g, "inG").await;
    let k = b.folder("K", &a).await;
    b.message(&a, "m").await;
    b.folder("G", "deleteditems").await;
    let parent = async |b: &Box_, f: &str| {
        let d = b.ok(&format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>AllProperties</t:BaseShape></m:FolderShape><m:FolderIds>{}</m:FolderIds></m:GetFolder>"#, fid(f))).await;
        b.names[first(&d, "ParentFolderId").attr("Id").unwrap()].clone()
    };
    let count = async |b: &Box_, f: &str| {
        let d = b.ok(&format!(r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ParentFolderIds>{}</m:ParentFolderIds></m:FindItem>"#, fid(f))).await;
        first(&d, "RootFolder").attr("TotalItemsInView").unwrap().to_owned()
    };
    // Deleted Items has a "G" already: that one stays, the rest goes.
    let body = |f: &str| format!(r#"<m:EmptyFolder DeleteType="MoveToDeletedItems" DeleteSubFolders="true"><m:FolderIds>{}</m:FolderIds></m:EmptyFolder>"#, fid(f));
    let (d, _) = call(&b.e, &body(&a)).await;
    assert_eq!(refused(&d), ("ErrorCannotEmptyFolder".to_string(), "The folder can't be emptied."));
    assert_eq!((parent(&b, &g).await, parent(&b, &k).await), ("A".to_owned(), "deleteditems".to_owned()));
    assert_eq!((count(&b, &a).await, count(&b, &g).await), ("0".to_owned(), "1".to_owned()));
    // Another name: it moves, contents and all.
    b.rename(&g, "G2").await;
    b.empty("MoveToDeletedItems", &a, true).await;
    assert_eq!((parent(&b, &g).await, count(&b, &g).await), ("deleteditems".to_owned(), "1".to_owned()));
    // Deleted Items itself: nothing changes (lab).
    let before = count(&b, "deleteditems").await;
    b.empty("MoveToDeletedItems", "deleteditems", true).await;
    assert_eq!((parent(&b, &g).await, count(&b, "deleteditems").await), ("deleteditems".to_owned(), before));
    // A folder inside Deleted Items: its contents move up.
    let h = b.folder("H", &g).await;
    b.empty("MoveToDeletedItems", &g, true).await;
    assert_eq!((parent(&b, &h).await, count(&b, &g).await), ("deleteditems".to_owned(), "0".to_owned()));
    // The refusals.
    let (d, _) = call(&b.e, &body("msgfolderroot")).await;
    assert_eq!(refused(&d).1, "Deleting a subfolder while emptying the root message folder isn't permitted.");
    let (d, _) = call(&b.e, r#"<m:EmptyFolder DeleteType="SoftDelete" DeleteSubFolders="false"><m:FolderIds><t:DistinguishedFolderId Id="calendar"/></m:FolderIds></m:EmptyFolder>"#).await;
    assert_eq!(refused(&d).1, "Emptying the calendar folder or search folder isn't permitted.");
}

/// Lab: a message sent without a copy is created, changed and deleted in Drafts.
#[tokio::test]
async fn a_send_without_a_copy_passes_through_drafts() {
    let b = Box_::new().await;
    let account = b.e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let types: String = TYPES.iter().map(|t| format!("<t:EventType>{t}</t:EventType>")).collect();
    let d = b.ok(&format!(r#"<m:Subscribe><m:PullSubscriptionRequest><t:FolderIds><t:DistinguishedFolderId Id="drafts"/></t:FolderIds><t:EventTypes>{types}</t:EventTypes><t:Timeout>10</t:Timeout></m:PullSubscriptionRequest></m:Subscribe>"#)).await;
    let (sub, mark) = (first(&d, "SubscriptionId").trimmed().to_owned(), first(&d, "Watermark").trimmed().to_owned());
    b.ok(r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:Message><t:Subject>gone</t:Subject><t:ToRecipients><t:Mailbox><t:EmailAddress>bob@example.test</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>"#).await;
    let d = b.ok(&format!("<m:GetEvents><m:SubscriptionId>{sub}</m:SubscriptionId><m:Watermark>{mark}</m:Watermark></m:GetEvents>")).await;
    let got: Vec<(&str, &str)> = first(&d, "Notification").children.iter().filter_map(|e| Some((e.name.as_str(), e.t("ItemId")?.attr("Id")?))).collect();
    assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), ["CreatedEvent", "ModifiedEvent", "DeletedEvent"]);
    assert!(got[0].1 == got[1].1 && got[1].1 == got[2].1);
    let drafts = b.e.state.store.folder_by_role(account.id, ex_store::FolderRole::Drafts).await.unwrap();
    assert!(b.e.state.store.items(account.id, drafts.id).await.unwrap().is_empty());
}
