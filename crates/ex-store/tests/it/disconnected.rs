//! Removed and disabled mailboxes (analysis/124): kept, out of everybody's reach, purged after MailboxRetention.

use std::time::Duration;

use chrono::Utc;
use ex_store::{
    AccountKind, AppProtocol, Disconnect, Error, Flags, FolderRole, Member, NewGroup, NewItem, Source, Store, Trustee,
    attrs,
};
use sqlx::sqlite::SqliteConnectOptions;

struct Env {
    _dir: tempfile::TempDir,
    store: Store,
    ann: i64,
    bob: i64,
    group: i64,
    item: i64,
}

/// Ann with mail, an alias, an app password, a group membership, Full Access to Bob's mailbox and forwarding from Bob.
async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let ann = store.create_account("ann@example.com", "Ann", Some("hash")).await.unwrap().id;
    let bob = store.create_account("bob@example.com", "Bob", None).await.unwrap().id;
    store.add_address(ann, "ann.alias@example.com").await.unwrap();
    let group = store
        .create_group(NewGroup {
            name: "team".into(),
            address: Some("team@example.com".into()),
            display_name: "Team".into(),
            filter: None,
            include_kinds: None,
            room_list: false,
            source: Source::Local,
            ad_dn: None,
            security: false,
            precanned: None,
            member_join: None,
            member_depart: None,
            hidden: false,
            internal_only: false,
        })
        .await
        .unwrap()
        .id;
    store.add_group_member(group, Member::Account(ann), Source::Local).await.unwrap();
    store.grant_mailbox_rights(bob, Trustee::Account(ann), 1, None).await.unwrap();
    store.set_attr(bob, "forwarding_address", &format!("account:{ann}"), Source::Local).await.unwrap();
    store.set_attr(ann, attrs::TITLE, "Boss", Source::Local).await.unwrap();
    store.set_attr(ann, "owa.culture", "de-DE", Source::Local).await.unwrap();
    store.add_app_password(ann, "phone", "h", &[0; 16], &[AppProtocol::Imap]).await.unwrap();
    let inbox = store.folder_by_role(ann, FolderRole::Inbox).await.unwrap().id;
    let new = NewItem {
        item_class: "IPM.Note".into(),
        subject: "kept".into(),
        props: serde_json::json!({}),
        flags: Flags::default(),
        keywords: Vec::new(),
    };
    let item = store.create_item(ann, inbox, new).await.unwrap().id;
    Env { _dir: dir, store, ann, bob, group, item }
}

async fn attr(s: &Store, id: i64, name: &str) -> Option<String> {
    s.attrs(id).await.unwrap().into_iter().find(|a| a.name == name).map(|a| a.value)
}

/// Nothing that names the mailbox by address or id finds it, and what held its old id holds nothing.
async fn gone(e: &Env) {
    let s = &e.store;
    assert!(matches!(s.account(e.ann).await, Err(Error::NotFound)));
    for a in ["ann@example.com", "ANN.ALIAS@example.com"] {
        assert!(s.account_by_address(a).await.unwrap().is_none(), "{a}");
        assert!(!s.address_in_use(a).await.unwrap(), "{a}");
    }
    assert!(s.display_names(&["ann@example.com".into()]).await.unwrap().is_empty());
    assert!(s.accounts().await.unwrap().iter().all(|a| a.display_name != "Ann"));
    assert!(s.folders(e.ann).await.unwrap().is_empty());
    assert!(s.item(e.ann, e.item).await.is_err());
    assert!(s.app_passwords(e.ann).await.unwrap().is_empty());
    assert!(s.account_created_at(e.ann).await.unwrap().is_none());
    assert!(s.group_members(e.group).await.unwrap().is_empty());
    assert!(s.mailbox_grants(e.bob).await.unwrap().is_empty());
    assert_eq!(attr(s, e.bob, "forwarding_address").await, None);
    let inbox = s.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap().id;
    let new = NewItem { item_class: "IPM.Note".into(), subject: "x".into(), props: serde_json::json!({}), flags: Flags::default(), keywords: Vec::new() };
    assert!(s.create_item(e.ann, inbox, new).await.is_err(), "a held id writes nothing");
    assert!(s.set_password_hash(e.ann, "h").await.is_err());
}

#[tokio::test]
async fn a_disconnected_mailbox_is_out_of_reach_and_its_addresses_are_free() {
    for how in [Disconnect::Disable, Disconnect::Remove] {
        let e = env().await;
        let id = e.store.disconnect_mailbox(e.ann, how).await.unwrap();
        assert!(id > e.bob);
        gone(&e).await;
        assert!(matches!(e.store.account(id).await, Err(Error::NotFound)), "not by its new id either");
        assert!(e.store.items(id, 0).await.unwrap().is_empty());
        let list = e.store.disconnected_mailboxes().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!((list[0].id, list[0].display_name.as_str(), list[0].address.as_str()), (id, "Ann", "ann@example.com"));
        assert_eq!((list[0].items, list[0].removed), (1, how == Disconnect::Remove));
        assert_eq!(list[0].guid, ex_core::ids::mailbox_guid("ann@example.com"));
        assert!(matches!(e.store.disconnect_mailbox(id, how).await, Err(Error::NotFound)));

        // A new mailbox takes the address at once, and has an id of its own.
        let new = e.store.create_account("ann@example.com", "Ann Two", None).await.unwrap();
        assert!(new.id > id);
        let inbox = e.store.folder_by_role(new.id, FolderRole::Inbox).await.unwrap().id;
        assert!(e.store.items(new.id, inbox).await.unwrap().is_empty());
        // Disconnected too, the two are told apart.
        e.store.disconnect_mailbox(new.id, how).await.unwrap();
        let list = e.store.disconnected_mailboxes().await.unwrap();
        assert_ne!(list[0].guid, list[1].guid);
    }
}

#[tokio::test]
async fn a_disabled_mailbox_comes_back_with_what_its_user_held() {
    let e = env().await;
    let id = e.store.disconnect_mailbox(e.ann, Disconnect::Disable).await.unwrap();
    assert!(matches!(e.store.reconnect_mailbox(id, "bob@example.com", "Ann", None).await, Err(Error::Conflict(_))));
    e.store.reconnect_mailbox(id, "ann@example.com", "Ann Again", None).await.unwrap();
    let s = &e.store;
    let a = s.account_by_address("ann@example.com").await.unwrap().unwrap();
    assert_eq!((a.id, a.display_name.as_str(), a.password_hash.as_deref()), (id, "Ann Again", Some("hash")));
    assert!(s.account_by_address("ann.alias@example.com").await.unwrap().is_none(), "extra addresses do not come back");
    let inbox = s.folder_by_role(id, FolderRole::Inbox).await.unwrap().id;
    assert_eq!(s.items(id, inbox).await.unwrap()[0].subject, "kept");
    assert_eq!(s.group_members(e.group).await.unwrap().len(), 1);
    assert_eq!(s.mailbox_grants(e.bob).await.unwrap().len(), 1);
    assert_eq!(attr(s, e.bob, "forwarding_address").await, Some(format!("account:{id}")));
    assert_eq!(attr(s, id, attrs::TITLE).await, None);
    assert_eq!(attr(s, id, "owa.culture").await.as_deref(), Some("de-DE"));
    assert_eq!(attr(s, id, attrs::X500_ADDRESSES).await, None);
    assert!(s.disconnected_mailboxes().await.unwrap().is_empty());
    assert!(matches!(s.reconnect_mailbox(id, "x@example.com", "X", None).await, Err(Error::NotFound)));
}

#[tokio::test]
async fn a_removed_mailbox_comes_back_without_its_user() {
    let e = env().await;
    let id = e.store.disconnect_mailbox(e.ann, Disconnect::Remove).await.unwrap();
    e.store.reconnect_mailbox(id, "carol@example.com", "Carol", None).await.unwrap();
    let s = &e.store;
    let a = s.account(id).await.unwrap();
    assert_eq!((a.primary_address.as_str(), a.password_hash), ("carol@example.com", None));
    let inbox = s.folder_by_role(id, FolderRole::Inbox).await.unwrap().id;
    assert_eq!(s.items(id, inbox).await.unwrap().len(), 1);
    assert!(s.group_members(e.group).await.unwrap().is_empty());
    assert!(s.mailbox_grants(e.bob).await.unwrap().is_empty());
    assert_eq!(attr(s, e.bob, "forwarding_address").await, None);
    assert_eq!(attr(s, id, attrs::X500_ADDRESSES).await, Some(ex_core::ids::legacy_dn("ann@example.com")));
}

#[tokio::test]
async fn mailbox_retention_decides_when_it_is_purged() {
    let e = env().await;
    let hold = e.store.disconnect_mailbox(e.ann, Disconnect::Remove).await.unwrap();
    let now = Utc::now();
    // The default is 30 days.
    assert_eq!(e.store.purge_disconnected(now + chrono::Duration::days(29)).await.unwrap(), 0);
    e.store.purge_expired(now + chrono::Duration::days(29)).await.unwrap();
    assert_eq!(e.store.disconnected_mailboxes().await.unwrap()[0].items, 1);
    let mut d = e.store.database_defaults().await.unwrap();
    d.mailbox_retention = Duration::from_secs(40 * 86400);
    e.store.set_database_defaults(&d).await.unwrap();
    assert_eq!(e.store.purge_disconnected(now + chrono::Duration::days(31)).await.unwrap(), 0);
    assert_eq!(e.store.purge_disconnected(now + chrono::Duration::days(41)).await.unwrap(), 1);
    assert!(e.store.disconnected_mailboxes().await.unwrap().is_empty());
    assert!(matches!(e.store.reconnect_mailbox(hold, "ann@example.com", "Ann", None).await, Err(Error::NotFound)));
    assert!(matches!(e.store.purge_disconnected_mailbox(e.bob).await, Err(Error::NotFound)), "a connected mailbox is not purged");
    assert!(e.store.create_account("z@example.com", "Z", None).await.unwrap().id > hold);
}

#[tokio::test]
async fn the_archive_disconnects_with_its_mailbox_and_the_public_folder_mailbox_does_not() {
    let e = env().await;
    e.store.enable_archive(e.ann, None, "In-Place Archive -Ann").await.unwrap();
    e.store.disconnect_mailbox(e.ann, Disconnect::Disable).await.unwrap();
    let list = e.store.disconnected_mailboxes().await.unwrap();
    assert_eq!(list.iter().map(|m| m.kind.as_str()).collect::<Vec<_>>(), ["archive", "user"]);
    let user = list[1].id;
    e.store.reconnect_mailbox(user, "ann@example.com", "Ann", None).await.unwrap();
    assert!(e.store.archive_of(user).await.unwrap().is_none());
    assert!(e.store.reconnect_mailbox(list[0].id, "a@example.com", "A", None).await.is_err());
    let public = e.store.public_account().await.unwrap().id;
    assert!(e.store.disconnect_mailbox(public, Disconnect::Remove).await.is_err());
    assert!(e.store.create_account_kind("room@example.com", "Room", AccountKind::Room, None).await.is_ok());
}

/// A database of the build before 0047, with mail in it, comes through unchanged.
#[tokio::test]
async fn an_existing_store_is_upgraded_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let opts = SqliteConnectOptions::new().filename(dir.path().join("store.db")).create_if_missing(true).foreign_keys(true);
    let pool = sqlx::SqlitePool::connect_with(opts).await.unwrap();
    let mut m = sqlx::migrate!("./migrations");
    m.migrations = m.migrations.iter().filter(|x| x.version <= 46).cloned().collect();
    m.run(&pool).await.unwrap();
    for sql in [
        "INSERT INTO account (id, primary_address, display_name, password_hash, modseq, created_at) VALUES (7, 'bob@example.com', 'Bob', 'h', 5, '2020-01-01T00:00:00Z')",
        "INSERT INTO account_address (address, account_id) VALUES ('b@example.com', 7)",
        "INSERT INTO folder (id, account_id, parent_id, display_name, folder_class, role, uid_validity, modseq) VALUES (1, 7, NULL, 'Root', '', 'root', 1, 1), (2, 7, 1, 'Top', '', 'msgfolderroot', 1, 2), (3, 7, 2, 'Inbox', 'IPF.Note', 'inbox', 1, 3)",
        "INSERT INTO item (account_id, folder_id, uid, item_class, subject, received_at, size, modseq) VALUES (7, 3, 1, 'IPM.Note', 'old', '2021-03-04T05:06:07+00:00', 10, 4)",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    pool.close().await;

    let s = Store::open(dir.path()).await.unwrap();
    let a = s.account_by_address("b@example.com").await.unwrap().unwrap();
    assert_eq!((a.id, a.primary_address.as_str(), a.password_hash.as_deref(), a.modseq), (7, "bob@example.com", Some("h"), 5));
    assert_eq!(s.items(7, 3).await.unwrap()[0].subject, "old");
    let next = s.create_account("c@example.com", "C", None).await.unwrap();
    assert_eq!(next.id, 8);
    let id = s.disconnect_mailbox(7, Disconnect::Disable).await.unwrap();
    s.reconnect_mailbox(id, "bob@example.com", "Bob", None).await.unwrap();
    assert_eq!(s.items(id, 3).await.unwrap()[0].subject, "old");
    let broken: Vec<(String,)> = sqlx::query_as("SELECT \"table\" FROM pragma_foreign_key_check")
        .fetch_all(&sqlx::SqlitePool::connect(&format!("sqlite://{}", dir.path().join("store.db").display())).await.unwrap())
        .await
        .unwrap();
    assert!(broken.is_empty(), "{broken:?}");
}

