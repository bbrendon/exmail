//! The In-Place Archive is copied into the folder "Online Archive" of the main mailbox: its folders become subfolders of it
//! (never merged into the primary well-known folders), later passes are incremental, a mailbox without an archive is
//! skipped and `--no-archive` leaves the archive alone.
//! The source is exmail's EWS. It has no archive mailbox, so a layer answers `archivemsgfolderroot` with a folder tree that
//! lies outside `msgfolderroot` (below the store root), the way Exchange routes the archive distinguished folders to the
//! archive mailbox (IdConverter.GetServerInfoForDistinguishedFolderId).

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use ex_core::Config;
use ex_http::AppState;
use ex_migrate::{
    ews::{EwsClient, Throttle},
    migrate::{MailboxSpec, Migrator, Options, Report},
    source::Source,
    transport::{AuthMode, Credentials, Transport, TransportConfig},
    verify::verify_mailbox,
};
use ex_store::{Flags, FolderRole, Store};
use std::{sync::Arc, time::Duration};

const PW: &str = "s3cret";
const ADDR: &str = "alice@example.test";

/// EWS id of the folder that stands for `archivemsgfolderroot` (`None`: the mailbox has no archive).
type ArchiveId = Arc<std::sync::Mutex<Option<String>>>;

async fn archive_layer(State(id): State<ArchiveId>, req: Request, next: Next) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 64 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let id = id.lock().unwrap().clone();
    let body = match id {
        Some(id) => text.replace("<t:DistinguishedFolderId Id=\"archivemsgfolderroot\"/>", &format!("<t:FolderId Id=\"{id}\"/>")),
        None => text,
    };
    next.run(Request::from_parts(parts, Body::from(body))).await
}

struct Server {
    store: Store,
    archive_id: ArchiveId,
    url: String,
    _dir: tempfile::TempDir,
}

async fn start_source() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_toml(&format!("hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n", dir.path())).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    store.create_account(ADDR, "Alice Example", Some(&ex_auth::hash_password(PW))).await.unwrap();
    crate::grant_impersonation(&store, ADDR).await;
    let archive_id: ArchiveId = Default::default();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    let app = Router::new()
        .fallback(|State(st): State<AppState>, req: axum::extract::Request| async move { ex_ews::handle(st, req).await })
        .layer(axum::middleware::from_fn_with_state(archive_id.clone(), archive_layer))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/EWS/Exchange.asmx", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server { store, archive_id, url, _dir: dir }
}

fn source_for(server: &Server) -> Source {
    let t = Transport::new(TransportConfig {
        url: server.url.clone(),
        auth: AuthMode::Basic,
        creds: Credentials { user: ADDR.into(), password: PW.into() },
        insecure: false,
        ca_file: None,
        timeout: Duration::from_secs(60),
    })
    .unwrap();
    Source::new(EwsClient::new(Arc::new(t), Some(ADDR.into()), Throttle::default()))
}

fn spec() -> MailboxSpec {
    MailboxSpec { source: ADDR.into(), target: "alice@new.test".into(), password: Some("newpw".into()), ..Default::default() }
}

async fn migrate(src: &Source, target: &Store, state_dir: &std::path::Path, archive: bool) -> Report {
    let m = Migrator::new(Some(target.clone()), Options { state_dir: state_dir.to_path_buf(), quiet: true, archive, ..Default::default() });
    let rep = m.migrate_mailbox(src, &spec()).await;
    rep.print();
    assert!(rep.ok(), "{:?}", rep.errors);
    rep
}

fn mime(subject: &str) -> Vec<u8> {
    format!("From: Bob <bob@remote.test>\r\nTo: Alice <alice@example.test>\r\nSubject: {subject}\r\nMessage-ID: <{}@remote.test>\r\nDate: Tue, 01 Dec 2026 10:00:00 +0000\r\n\r\nbody\r\n", subject.replace(' ', "-")).into_bytes()
}

/// The archive tree of the source: `ArchiveRoot` below the store root (outside `msgfolderroot`) with Inbox (2 messages),
/// Sent Items (1), Calendar (1 message in a calendar folder class is not needed) and `Projects/2019` (1).
/// Returns the folder ids (Inbox, Projects/2019).
async fn make_archive(server: &Server, src: &Source, a: i64) -> (i64, i64) {
    let st = &server.store;
    let msg_root = st.folder_by_role(a, FolderRole::MsgFolderRoot).await.unwrap().id;
    let root = st.create_folder(a, msg_root, "ArchiveRoot", "IPF.Note").await.unwrap();
    let ews_id = src.sync_hierarchy("").await.unwrap().created.into_iter().find(|f| f.name == "ArchiveRoot").expect("ArchiveRoot in the hierarchy").id;
    let store_root = st.folder_by_role(a, FolderRole::Root).await.unwrap().id;
    st.update_folder(a, root.id, None, Some(store_root)).await.unwrap();
    *server.archive_id.lock().unwrap() = Some(ews_id);
    let inbox = st.create_folder(a, root.id, "Inbox", "IPF.Note").await.unwrap().id;
    let sent = st.create_folder(a, root.id, "Sent Items", "IPF.Note").await.unwrap().id;
    let projects = st.create_folder(a, root.id, "Projects", "IPF.Note").await.unwrap().id;
    let y2019 = st.create_folder(a, projects, "2019", "IPF.Note").await.unwrap().id;
    for s in ["Old one", "Old two"] {
        st.append_message(a, inbox, &mime(s), Flags(0), &[], None).await.unwrap();
    }
    st.append_message(a, sent, &mime("Old sent"), Flags(0), &[], None).await.unwrap();
    st.append_message(a, y2019, &mime("Project 2019"), Flags(0), &[], None).await.unwrap();
    (inbox, y2019)
}

async fn subjects(store: &Store, a: i64, folder: i64) -> Vec<String> {
    let mut v: Vec<String> = store.items(a, folder).await.unwrap().into_iter().map(|i| i.subject).collect();
    v.sort();
    v
}

async fn child(store: &Store, a: i64, parent: i64, name: &str) -> Option<i64> {
    store.folders_all(a).await.unwrap().into_iter().find(|f| f.parent_id == Some(parent) && f.display_name == name).map(|f| f.id)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_archive_is_copied_below_online_archive_and_passes_are_incremental() {
    let server = start_source().await;
    let a = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let inbox = server.store.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    server.store.append_message(a, inbox, &mime("Primary mail"), Flags(0), &[], None).await.unwrap();
    let src = source_for(&server);
    let (arch_inbox, _) = make_archive(&server, &src, a).await;
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();

    let rep = migrate(&src, &target, state_dir.path(), true).await;
    assert!(rep.archive_found);
    assert_eq!(rep.totals().created, 5, "1 primary + 4 archive items");
    let t = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let root = target.folder_by_role(t, FolderRole::MsgFolderRoot).await.unwrap().id;
    let online = child(&target, t, root, "Online Archive").await.expect("Online Archive folder");
    // The archive's Inbox is a subfolder, not the primary Inbox; the primary Inbox holds only its own mail.
    let t_inbox = target.folder_by_role(t, FolderRole::Inbox).await.unwrap().id;
    assert_eq!(subjects(&target, t, t_inbox).await, ["Primary mail"]);
    let a_inbox = child(&target, t, online, "Inbox").await.expect("archive Inbox");
    assert_ne!(a_inbox, t_inbox);
    assert_eq!(subjects(&target, t, a_inbox).await, ["Old one", "Old two"]);
    let a_sent = child(&target, t, online, "Sent Items").await.expect("archive Sent Items");
    assert_eq!(subjects(&target, t, a_sent).await, ["Old sent"]);
    let a_proj = child(&target, t, online, "Projects").await.expect("archive Projects");
    let a_2019 = child(&target, t, a_proj, "2019").await.expect("archive Projects/2019");
    assert_eq!(subjects(&target, t, a_2019).await, ["Project 2019"]);
    assert!(rep.folders.iter().any(|f| f.path == "Online Archive/Projects/2019"));
    // No archive folder was merged into a primary well-known folder.
    let t_sent = target.folder_by_role(t, FolderRole::SentItems).await.unwrap().id;
    assert!(target.items(t, t_sent).await.unwrap().is_empty());
    // Separate state: the archive's folder rows are not in the primary's state database.
    let dir = ex_migrate::migrate::mailbox_dir(state_dir.path(), ADDR);
    assert!(dir.join("archive.db").exists() && dir.join("state.db").exists());

    // Second pass: nothing is copied again, nothing duplicates.
    let rep = migrate(&src, &target, state_dir.path(), true).await;
    let tot = rep.totals();
    assert_eq!((tot.created, tot.updated, tot.deleted), (0, 0, 0));
    assert_eq!(subjects(&target, t, a_inbox).await, ["Old one", "Old two"]);
    assert_eq!(target.folders_all(t).await.unwrap().iter().filter(|f| f.display_name == "Online Archive").count(), 1);

    // Third pass: a new archive item is copied.
    server.store.append_message(a, arch_inbox, &mime("Fresh archive item"), Flags(0), &[], None).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path(), true).await;
    assert_eq!(rep.totals().created, 1);
    assert_eq!(subjects(&target, t, a_inbox).await, ["Fresh archive item", "Old one", "Old two"]);

    // verify covers the archive tree.
    let v = verify_mailbox(&src, &target, &spec(), state_dir.path(), 3).await;
    v.print();
    assert!(v.ok(), "{:?}", v.problems);
    assert!(v.folders.iter().any(|f| f.path == "Online Archive/Inbox" && f.target_total == 3 && f.source_total == Some(3)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mailbox_without_an_archive_is_copied_without_an_archive_folder() {
    let server = start_source().await;
    let a = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let inbox = server.store.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    server.store.append_message(a, inbox, &mime("Primary mail"), Flags(0), &[], None).await.unwrap();
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path(), true).await;
    assert!(!rep.archive_found);
    assert_eq!(rep.totals().created, 1);
    let t = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    assert!(target.folders_all(t).await.unwrap().iter().all(|f| f.display_name != "Online Archive"));
    assert!(!ex_migrate::migrate::mailbox_dir(state_dir.path(), ADDR).join("archive.db").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn no_archive_leaves_the_archive_alone_and_a_dry_run_counts_it() {
    let server = start_source().await;
    let a = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let src = source_for(&server);
    make_archive(&server, &src, a).await;
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path(), false).await;
    assert!(!rep.archive_found);
    assert_eq!(rep.totals().created, 0);
    let t = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    assert!(target.folders_all(t).await.unwrap().iter().all(|f| f.display_name != "Online Archive"));

    // A dry run lists the archive folders and item counts and writes nothing.
    let m = Migrator::new(Some(target.clone()), Options { dry_run: true, state_dir: state_dir.path().join("dry"), quiet: true, ..Default::default() });
    let rep = m.migrate_mailbox(&src, &spec()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    assert!(rep.archive_found);
    assert_eq!(rep.totals().created, 4);
    assert!(rep.folders.iter().any(|f| f.path == "Online Archive/Inbox" && f.created == 2));
    assert!(target.folders_all(t).await.unwrap().iter().all(|f| f.display_name != "Online Archive"));
}

#[tokio::test(flavor = "multi_thread")]
async fn adopting_a_lost_state_covers_the_archive_tree() {
    let server = start_source().await;
    let a = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let inbox = server.store.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    server.store.append_message(a, inbox, &mime("Primary mail"), Flags(0), &[], None).await.unwrap();
    let src = source_for(&server);
    let (arch_inbox, _) = make_archive(&server, &src, a).await;
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    migrate(&src, &target, state_dir.path(), true).await;
    let dir = ex_migrate::migrate::mailbox_dir(state_dir.path(), ADDR);
    std::fs::remove_dir_all(&dir).unwrap();
    server.store.append_message(a, arch_inbox, &mime("Fresh archive item"), Flags(0), &[], None).await.unwrap();
    let t = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let before = target.account_by_address("alice@new.test").await.unwrap().unwrap().modseq;

    let rep = Migrator::new(Some(target.clone()), Options { state_dir: state_dir.path().to_path_buf(), quiet: true, ..Default::default() }).adopt_mailbox(&src, &spec()).await;
    rep.print();
    assert!(rep.ok() && rep.state_written && rep.archive_found, "{:?}", rep.errors);
    let line = rep.folders.iter().find(|f| f.path == "Online Archive/Inbox").unwrap();
    assert_eq!((line.source_items, line.matched, line.to_copy), (3, 2, 1));
    assert!(dir.join("archive.db").exists() && dir.join("state.db").exists());
    assert_eq!(target.account_by_address("alice@new.test").await.unwrap().unwrap().modseq, before);

    let rep = migrate(&src, &target, state_dir.path(), true).await;
    assert_eq!((rep.totals().created, rep.totals().updated, rep.totals().deleted), (1, 0, 0));
    assert_eq!(rep.folders_created, 0);
    let root = target.folder_by_role(t, FolderRole::MsgFolderRoot).await.unwrap().id;
    let online = child(&target, t, root, "Online Archive").await.unwrap();
    let a_inbox = child(&target, t, online, "Inbox").await.unwrap();
    assert_eq!(subjects(&target, t, a_inbox).await, ["Fresh archive item", "Old one", "Old two"]);
}
