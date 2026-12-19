//! Public folders are copied into existing (shared) mailboxes: the mapped folder's subfolders become top-level folders of the
//! target, its own items go to the well-known folder of its class, later passes are incremental, a dry run writes nothing,
//! the permission report lists the cmdlet lines to review, folders that are not mapped stay untouched.
//! The source is exmail's EWS. It does not serve `publicfoldersroot` (no public folder mailbox), so a layer answers it with a
//! folder tree below the source account's message root, the way Exchange routes the distinguished id to the public folder
//! mailbox (RemotePublicFolderOperations.Execute).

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
    migrate::{Migrator, Options, Report},
    publicfolders::PublicFolderMap,
    source::Source,
    transport::{AuthMode, Credentials, Transport, TransportConfig},
    verify::verify_public_folder,
};
use ex_pim::Contact;
use ex_store::{Flags, FolderRole, NewItem, Store, Trustee, folder_rights as fr};
use std::{sync::Arc, time::Duration};

const PW: &str = "s3cret";
const ADDR: &str = "alice@example.test";
const TARGET: &str = "jobs-archive@new.test";

type RootId = Arc<std::sync::Mutex<Option<String>>>;

async fn pf_layer(State(id): State<RootId>, req: Request, next: Next) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 64 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let body = match id.lock().unwrap().clone() {
        Some(id) => text.replace("<t:DistinguishedFolderId Id=\"publicfoldersroot\"/>", &format!("<t:FolderId Id=\"{id}\"/>")),
        None => text,
    };
    next.run(Request::from_parts(parts, Body::from(body))).await
}

struct Server {
    store: Store,
    root_id: RootId,
    url: String,
    _dir: tempfile::TempDir,
}

async fn start_source() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_toml(&format!("hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n", dir.path())).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    for (a, n) in [(ADDR, "Alice Example"), ("boss@example.test", "Boss"), ("clerk@example.test", "Clerk"), ("ed@example.test", "Ed")] {
        store.create_account(a, n, Some(&ex_auth::hash_password(PW))).await.unwrap();
    }
    let root_id: RootId = Default::default();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    let app = Router::new()
        .fallback(|State(st): State<AppState>, req: axum::extract::Request| async move { ex_ews::handle(st, req).await })
        .layer(axum::middleware::from_fn_with_state(root_id.clone(), pf_layer))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/EWS/Exchange.asmx", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server { store, root_id, url, _dir: dir }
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
    // No impersonation: the public folder tree is read as the account itself.
    Source::new(EwsClient::new(Arc::new(t), None, Throttle::default()))
}

fn mime(subject: &str) -> Vec<u8> {
    format!("From: Bob <bob@remote.test>\r\nTo: Jobs <jobs@example.test>\r\nSubject: {subject}\r\nMessage-ID: <{}@remote.test>\r\nDate: Tue, 01 Dec 2026 10:00:00 +0000\r\n\r\nbody\r\n", subject.replace(' ', "-")).into_bytes()
}

struct Tree {
    jobs: i64,
    deep: i64,
}

/// The public folder tree: Jobs (2 messages) with Estimates (1) and Estimates/2026 (1) and Bids; CRM_Contacts (a contact folder, 2
/// contacts); Receipts (1 message); test1 (1 message, not mapped).
async fn make_tree(server: &Server, src: &Source) -> Tree {
    let st = &server.store;
    let a = st.account_by_address(ADDR).await.unwrap().unwrap().id;
    let msg_root = st.folder_by_role(a, FolderRole::MsgFolderRoot).await.unwrap().id;
    let root = st.create_folder(a, msg_root, "PublicRoot", "IPF.Note").await.unwrap();
    let ews_id = src.sync_hierarchy("").await.unwrap().created.into_iter().find(|f| f.name == "PublicRoot").expect("PublicRoot in the hierarchy").id;
    *server.root_id.lock().unwrap() = Some(ews_id);
    let jobs = st.create_folder(a, root.id, "Jobs", "IPF.Note").await.unwrap().id;
    let est = st.create_folder(a, jobs, "Estimates", "IPF.Note").await.unwrap().id;
    let deep = st.create_folder(a, est, "2026", "IPF.Note").await.unwrap().id;
    st.create_folder(a, jobs, "Bids", "IPF.Note").await.unwrap();
    let cw = st.create_folder(a, root.id, "CRM_Contacts", "IPF.Contact").await.unwrap().id;
    let receipts = st.create_folder(a, root.id, "Receipts", "IPF.Note").await.unwrap().id;
    let test1 = st.create_folder(a, root.id, "test1", "IPF.Note").await.unwrap().id;
    for s in ["Job one", "Job two"] {
        st.append_message(a, jobs, &mime(s), Flags(0), &[], None).await.unwrap();
    }
    st.append_message(a, est, &mime("Estimate A"), Flags(0), &[], None).await.unwrap();
    st.append_message(a, deep, &mime("Estimate 2026"), Flags(0), &[], None).await.unwrap();
    st.append_message(a, receipts, &mime("Receipt 1"), Flags(0), &[], None).await.unwrap();
    st.append_message(a, test1, &mime("Left behind"), Flags(0), &[], None).await.unwrap();
    for (g, s) in [("Anna", "Lee"), ("Ben", "Ray")] {
        let c = Contact { given_name: g.into(), surname: s.into(), file_as: format!("{s}, {g}"), ..Default::default() };
        st.create_item(a, cw, NewItem { item_class: "IPM.Contact".into(), subject: format!("{s}, {g}"), props: c.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    }
    Tree { jobs, deep }
}

fn migrator(target: &Store, state_dir: &std::path::Path, dry_run: bool) -> Migrator {
    Migrator::new(Some(target.clone()), Options { state_dir: state_dir.to_path_buf(), quiet: true, dry_run, ..Default::default() })
}

async fn run(src: &Source, target: &Store, state_dir: &std::path::Path, map: &str) -> Report {
    let rep = migrator(target, state_dir, false).migrate_public_folder(src, &PublicFolderMap::parse(map).unwrap()).await;
    rep.print();
    assert!(rep.ok(), "{:?}", rep.errors);
    rep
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
async fn a_public_folder_is_copied_into_a_shared_mailbox_and_passes_are_incremental() {
    let server = start_source().await;
    let src = source_for(&server);
    let tree = make_tree(&server, &src).await;
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let t = target.create_account(TARGET, "Jobs Archive", None).await.unwrap().id;
    let t_root = target.folder_by_role(t, FolderRole::MsgFolderRoot).await.unwrap().id;
    let t_inbox = target.folder_by_role(t, FolderRole::Inbox).await.unwrap().id;
    let map = format!("\\Jobs={TARGET}");

    let rep = run(&src, &target, state_dir.path(), &map).await;
    assert_eq!(rep.totals().created, 4, "2 + 1 + 1 messages of the Jobs tree");
    // The folder's own items are in the Inbox; its subfolders are top-level folders of the target.
    assert_eq!(subjects(&target, t, t_inbox).await, ["Job one", "Job two"]);
    let est = child(&target, t, t_root, "Estimates").await.expect("top-level Estimates");
    assert_eq!(subjects(&target, t, est).await, ["Estimate A"]);
    let y2026 = child(&target, t, est, "2026").await.expect("Estimates/2026");
    assert_eq!(subjects(&target, t, y2026).await, ["Estimate 2026"]);
    assert!(child(&target, t, t_root, "Bids").await.is_some());
    assert!(child(&target, t, t_root, "Jobs").await.is_none(), "the mapped folder itself is not a folder of the target");
    // Not mapped: nothing of the other public folders arrived.
    for n in ["CRM_Contacts", "Receipts", "test1"] {
        assert!(child(&target, t, t_root, n).await.is_none(), "{n} must not be copied");
    }
    assert!(rep.folders.iter().any(|f| f.path == "Jobs/Estimates/2026" && f.created == 1));
    // The class of a subfolder is kept.
    let folders = target.folders_all(t).await.unwrap();
    assert_eq!(folders.iter().find(|f| f.id == est).unwrap().folder_class, "IPF.Note");
    // Own state file per mapping.
    assert!(PublicFolderMap::parse(&map).unwrap().state_db(state_dir.path()).exists());

    // Second pass: nothing is copied again.
    let rep = run(&src, &target, state_dir.path(), &map).await;
    let tot = rep.totals();
    assert_eq!((tot.created, tot.updated, tot.deleted), (0, 0, 0));
    assert_eq!(subjects(&target, t, t_inbox).await, ["Job one", "Job two"]);
    assert_eq!(target.folders_all(t).await.unwrap().iter().filter(|f| f.display_name == "Estimates").count(), 1);

    // Third pass: a new item in a subfolder and one in the mapped folder are copied.
    let a = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    server.store.append_message(a, tree.deep, &mime("Estimate 2027"), Flags(0), &[], None).await.unwrap();
    server.store.append_message(a, tree.jobs, &mime("Job three"), Flags(0), &[], None).await.unwrap();
    let rep = run(&src, &target, state_dir.path(), &map).await;
    assert_eq!(rep.totals().created, 2);
    assert_eq!(subjects(&target, t, y2026).await, ["Estimate 2026", "Estimate 2027"]);
    assert_eq!(subjects(&target, t, t_inbox).await, ["Job one", "Job three", "Job two"]);

    // verify covers the tree.
    let v = verify_public_folder(&src, &target, &PublicFolderMap::parse(&map).unwrap(), state_dir.path(), 3).await;
    v.print();
    assert!(v.ok(), "{:?} {:?}", v.problems, v.folders);
    assert!(v.folders.iter().any(|f| f.path == "Jobs/Estimates/2026" && f.target_total == 2 && f.source_total == Some(2)));
    assert!(v.folders.iter().any(|f| f.path == "Jobs" && f.target_total == 3));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_folder_class_decides_where_the_folders_own_items_go() {
    let server = start_source().await;
    let src = source_for(&server);
    make_tree(&server, &src).await;
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let t = target.create_account("cw@new.test", "CW", None).await.unwrap().id;
    run(&src, &target, state_dir.path(), "\\CRM_Contacts=cw@new.test").await;
    let contacts = target.folder_by_role(t, FolderRole::Contacts).await.unwrap().id;
    assert_eq!(subjects(&target, t, contacts).await, ["Lee, Anna", "Ray, Ben"]);
    let c = target.items(t, contacts).await.unwrap();
    assert!(c.iter().all(|i| i.item_class == "IPM.Contact"));
    // Nothing else came along, and the Inbox is untouched.
    let inbox = target.folder_by_role(t, FolderRole::Inbox).await.unwrap().id;
    assert!(target.items(t, inbox).await.unwrap().is_empty());
    // A second mapping into another mailbox has its own state: nothing collides.
    let r = target.create_account("r@new.test", "R", None).await.unwrap().id;
    let rep = run(&src, &target, state_dir.path(), "\\Receipts=r@new.test").await;
    assert_eq!(rep.totals().created, 1);
    let r_inbox = target.folder_by_role(r, FolderRole::Inbox).await.unwrap().id;
    assert_eq!(subjects(&target, r, r_inbox).await, ["Receipt 1"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dry_run_counts_and_writes_nothing_and_the_target_must_exist() {
    let server = start_source().await;
    let src = source_for(&server);
    make_tree(&server, &src).await;
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let map = PublicFolderMap::parse(&format!("\\Jobs={TARGET}")).unwrap();

    // No such mailbox: a real run refuses and creates nothing; a dry run says so and still counts.
    let rep = migrator(&target, state_dir.path(), false).migrate_public_folder(&src, &map).await;
    assert!(!rep.ok() && rep.errors.iter().any(|e| e.contains("does not exist")), "{:?}", rep.errors);
    assert!(target.account_by_address(TARGET).await.unwrap().is_none());
    let rep = migrator(&target, state_dir.path(), true).migrate_public_folder(&src, &map).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    assert_eq!(rep.totals().created, 4);
    assert!(rep.folders.iter().any(|f| f.path == "Jobs/Estimates" && f.created == 1));
    assert!(rep.folders.iter().any(|f| f.path == "Jobs" && f.created == 2));
    assert!(target.account_by_address(TARGET).await.unwrap().is_none());
    assert!(!map.state_db(state_dir.path()).exists());

    // With the mailbox present a dry run writes nothing either.
    let t = target.create_account(TARGET, "Jobs Archive", None).await.unwrap().id;
    let rep = migrator(&target, state_dir.path(), true).migrate_public_folder(&src, &map).await;
    assert_eq!(rep.totals().created, 4);
    let inbox = target.folder_by_role(t, FolderRole::Inbox).await.unwrap().id;
    assert!(target.items(t, inbox).await.unwrap().is_empty());
    assert!(target.folders_all(t).await.unwrap().iter().all(|f| f.display_name != "Estimates"));
    assert!(!map.state_db(state_dir.path()).exists() && !state_dir.path().join("public-folders").exists());

    // An unknown public folder is an error naming it.
    let bad = PublicFolderMap::parse(&format!("\\Nope={TARGET}")).unwrap();
    let rep = migrator(&target, state_dir.path(), false).migrate_public_folder(&src, &bad).await;
    assert!(rep.errors.iter().any(|e| e.contains("\\Nope") && e.contains("not found")), "{:?}", rep.errors);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_permission_report_lists_the_access_and_the_cmdlet_lines() {
    let server = start_source().await;
    let src = source_for(&server);
    let tree = make_tree(&server, &src).await;
    let s = &server.store;
    let id = |a: &str| {
        let s = s.clone();
        let a = a.to_owned();
        async move { s.account_by_address(&a).await.unwrap().unwrap().id }
    };
    let (boss, clerk, ed) = (id("boss@example.test").await, id("clerk@example.test").await, id("ed@example.test").await);
    s.set_folder_ace(tree.jobs, Trustee::Account(boss), fr::ROLE_OWNER).await.unwrap();
    s.set_folder_ace(tree.jobs, Trustee::Account(clerk), fr::ROLE_REVIEWER).await.unwrap();
    s.set_folder_ace(tree.jobs, Trustee::Default, fr::ROLE_AUTHOR).await.unwrap();
    s.set_folder_ace(tree.deep, Trustee::Account(ed), fr::ROLE_AUTHOR).await.unwrap();
    let (target_dir, state_dir, report_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    target.create_account(TARGET, "Jobs Archive", None).await.unwrap();
    let map = PublicFolderMap::parse(&format!("\\Jobs={TARGET}")).unwrap();
    let m = Migrator::new(Some(target.clone()), Options { state_dir: state_dir.path().to_path_buf(), report_dir: Some(report_dir.path().to_path_buf()), quiet: true, ..Default::default() });
    let rep = m.migrate_public_folder(&src, &map).await;
    rep.print();
    assert!(rep.ok(), "{:?}", rep.errors);
    assert!(rep.settings.iter().any(|x| x.contains("public folder permissions") && x.contains("nothing was applied")), "{:?}", rep.settings);

    let base = report_dir.path().join(map.report_base());
    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(format!("{}.json", base.display())).unwrap()).unwrap();
    let text = std::fs::read_to_string(format!("{}.txt", base.display())).unwrap();
    let cmds = std::fs::read_to_string(format!("{}-commands.txt", base.display())).unwrap();
    assert_eq!(json["publicFolder"], "\\Jobs");
    assert_eq!(json["target"], TARGET);
    assert_eq!(json["fullAccess"], serde_json::json!(["boss@example.test"]));
    assert!(cmds.contains(&format!("Add-MailboxPermission -Identity '{TARGET}' -User 'boss@example.test' -AccessRights FullAccess")), "{cmds}");
    assert!(cmds.contains(&format!("Add-MailboxFolderPermission -Identity '{TARGET}:\\Inbox' -User 'clerk@example.test' -AccessRights Reviewer")), "{cmds}");
    assert!(cmds.contains(&format!("Add-MailboxFolderPermission -Identity '{TARGET}:\\Estimates\\2026' -User 'ed@example.test' -AccessRights Author")), "{cmds}");
    // Default is reported only; nothing was applied on the target.
    assert!(!cmds.contains("Default"));
    assert!(text.contains("Default") && text.contains("Author") && text.contains("Jobs/Estimates/2026"));
    assert!(json["reportedOnly"].to_string().contains("Default"));
    // No address book entry of a mail-enabled folder: the report says where to get the addresses.
    assert!(json["notes"].to_string().contains("Get-MailPublicFolder"));
    let t = target.account_by_address(TARGET).await.unwrap().unwrap().id;
    let t_inbox = target.folder_by_role(t, FolderRole::Inbox).await.unwrap().id;
    assert!(target.folder_acl(t_inbox).await.unwrap().iter().all(|a| !matches!(a.trustee, Trustee::Account(x) if x != t)), "no permission may be applied");
    assert!(target.addresses(t).await.unwrap().iter().all(|a| a.eq_ignore_ascii_case(TARGET)), "no address may be added");

    // --no-permission-report writes nothing.
    let other = tempfile::tempdir().unwrap();
    let m = Migrator::new(Some(target.clone()), Options { state_dir: state_dir.path().to_path_buf(), report_dir: Some(other.path().to_path_buf()), skip_permission_report: true, quiet: true, ..Default::default() });
    let rep = m.migrate_public_folder(&src, &map).await;
    assert!(rep.ok());
    assert_eq!(std::fs::read_dir(other.path()).unwrap().count(), 0);
}

/// `--pf-map`: a public folder is copied to the same path of exmail's public folders (items, subfolders, client permissions);
/// the second pass is incremental, a user exmail does not have is reported, and one run can also copy to a shared mailbox.
#[tokio::test(flavor = "multi_thread")]
async fn a_public_folder_is_copied_to_the_public_folders_with_its_permissions() {
    let server = start_source().await;
    let src = source_for(&server);
    let _tree = make_tree(&server, &src).await;
    let s = &server.store;
    let a = s.account_by_address(ADDR).await.unwrap().unwrap().id;
    let cw = s.folders_all(a).await.unwrap().into_iter().find(|f| f.display_name == "CRM_Contacts").unwrap().id;
    let boss = s.account_by_address("boss@example.test").await.unwrap().unwrap().id;
    let ed = s.account_by_address("ed@example.test").await.unwrap().unwrap().id;
    s.set_folder_ace(cw, Trustee::Account(boss), fr::ROLE_OWNER).await.unwrap();
    s.set_folder_ace(cw, Trustee::Account(ed), fr::ROLE_EDITOR).await.unwrap();
    s.set_folder_ace(cw, Trustee::Default, fr::ROLE_NONE).await.unwrap();

    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    // exmail has boss, but not ed; the shared mailbox for the other mapping.
    let t_boss = target.create_account("boss@example.test", "Boss", None).await.unwrap().id;
    let shared = target.create_account(TARGET, "Jobs Archive", None).await.unwrap().id;
    // No public folder mailbox yet: refused with the hint.
    let m = PublicFolderMap::to_public("\\CRM_Contacts").unwrap();
    assert!(m.is_public());
    let rep = migrator(&target, state_dir.path(), false).migrate_public_folder(&src, &m).await;
    assert!(rep.errors.iter().any(|e| e.contains("New-Mailbox -PublicFolder")), "{:?}", rep.errors);

    let pf = target.public_account().await.unwrap().id;
    let root = target.public_root().await.unwrap().id;
    let rep = migrator(&target, state_dir.path(), false).migrate_public_folder(&src, &m).await;
    rep.print();
    assert!(rep.ok(), "{:?}", rep.errors);
    assert_eq!(rep.totals().created, 2);
    // Same path, same class; its items are in the folder itself (not in a Contacts folder of a mailbox).
    let cw_t = child(&target, pf, root, "CRM_Contacts").await.expect("CRM_Contacts below IPM_SUBTREE");
    assert_eq!(target.folders_all(pf).await.unwrap().iter().find(|f| f.id == cw_t).unwrap().folder_class, "IPF.Contact");
    assert_eq!(subjects(&target, pf, cw_t).await, ["Lee, Anna", "Ray, Ben"]);
    assert!(child(&target, pf, root, "Receipts").await.is_none());
    // Client permissions: boss maps, Default is copied, ed is not in exmail (reported, not guessed).
    let acl = target.folder_acl(cw_t).await.unwrap();
    assert!(acl.iter().any(|x| x.trustee == Trustee::Account(t_boss) && x.rights == fr::ROLE_OWNER), "{acl:?}");
    assert!(acl.iter().any(|x| x.trustee == Trustee::Default && x.rights == fr::ROLE_NONE));
    assert_eq!(acl.len(), 2);
    assert!(rep.warnings.iter().chain(rep.settings.iter()).any(|x| x.contains("ed@example.test")), "{:?} {:?}", rep.warnings, rep.settings);

    // Incremental: a new contact arrives, nothing is copied twice; ed joins exmail and gets his entry.
    let c = Contact { given_name: "Cy".into(), surname: "Moe".into(), file_as: "Moe, Cy".into(), ..Default::default() };
    s.create_item(a, cw, NewItem { item_class: "IPM.Contact".into(), subject: "Moe, Cy".into(), props: c.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    let t_ed = target.create_account("ed@example.test", "Ed", None).await.unwrap().id;
    let rep = migrator(&target, state_dir.path(), false).migrate_public_folder(&src, &m).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    assert_eq!(rep.totals().created, 1);
    assert_eq!(subjects(&target, pf, cw_t).await.len(), 3);
    assert!(target.folder_acl(cw_t).await.unwrap().iter().any(|x| x.trustee == Trustee::Account(t_ed) && x.rights == fr::ROLE_EDITOR));

    // Verify compares the copy with the source.
    let v = verify_public_folder(&src, &target, &m, state_dir.path(), 3).await;
    v.print();
    assert!(v.ok(), "{:?}", v.problems);

    // One run, both modes: Receipts to the shared mailbox, CRM_Contacts stays a public folder.
    let shared_map = PublicFolderMap::parse(&format!("\\Receipts={TARGET}")).unwrap();
    let mig = migrator(&target, state_dir.path(), false);
    for map in [&shared_map, &m] {
        let rep = mig.migrate_public_folder(&src, map).await;
        assert!(rep.ok(), "{:?}", rep.errors);
    }
    let inbox = target.folder_by_role(shared, FolderRole::Inbox).await.unwrap().id;
    assert_eq!(subjects(&target, shared, inbox).await, ["Receipt 1"]);
    assert!(child(&target, pf, root, "Receipts").await.is_none());
}
