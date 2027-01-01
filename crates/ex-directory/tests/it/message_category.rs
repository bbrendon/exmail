//! `Get-MessageCategory` as an end user runs it (`invoke_as`, role `MyBaseOptions`, scope `Self`), compared with the lab answers of
//! `ZZr12dcat1` (analysis/112-ecp-options-trace.md section 17).

use ex_directory::rbac_model::Rbac;
use ex_directory::rbac_query::RbacContext;
use ex_directory::shell::invoke::{Invocation, Typed, invoke_as};
use ex_directory::shell::{Env, Value};
use ex_directory::{Directory, Options};
use ex_store::{FolderRole, Store};
use std::time::Duration;

struct Lab {
    _dir: tempfile::TempDir,
    store: Store,
    env: Env,
}

/// The document of the lab mailbox: three categories and one whose name holds a comma (the original skips it).
const LIST: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?><categories xmlns=\"CategoryList.xsd\">\
<category name=\"ZZ Alpha\" color=\"1\" keyboardShortcut=\"0\" renameOnFirstUse=\"0\" guid=\"{11111111-2222-3333-4444-555555555501}\"/>\
<category name=\"zz beta, extra\" color=\"5\" guid=\"{11111111-2222-3333-4444-5555555555ff}\"/>\
<category name=\"zz beta\" color=\"5\" guid=\"{11111111-2222-3333-4444-555555555502}\"/>\
<category name=\"ZZ BETA\" color=\"6\" guid=\"{11111111-2222-3333-4444-555555555599}\"/>\
<category name=\"Mid category\" color=\"-1\" guid=\"{11111111-2222-3333-4444-555555555503}\"/></categories>";

async fn lab() -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let env = Env {
        hostname: "dc1.contoso.com".into(),
        domains: vec!["contoso.com".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: dir.path().to_path_buf(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    for (a, n) in [("ann@contoso.com", "Ann"), ("bob@contoso.com", "Bob")] {
        store.create_account(a, n, None).await.unwrap();
    }
    let ann = store.account_by_address("ann@contoso.com").await.unwrap().unwrap().id;
    let cal = store.folder_by_role(ann, FolderRole::Calendar).await.unwrap();
    let cfg = ex_store::userconfig::Stored { item: None, types: ex_store::userconfig::T_XML, dictionary: Vec::new(), xml: LIST.as_bytes().to_vec(), binary: Vec::new(), rev: 0 };
    ex_store::userconfig::save(&store, ann, &cal, "CategoryList", &cfg).await.unwrap();
    Lab { _dir: dir, store, env }
}

fn s(v: &str) -> Value {
    Value::Str(v.into())
}

impl Lab {
    async fn run(&self, who: &str, p: &[(&str, Value)]) -> Result<Invocation, String> {
        let snap = Directory::with_options(self.store.clone(), Options { poll_interval: Duration::ZERO }).snapshot().await.unwrap();
        let rbac = Rbac::load(&self.store).await.unwrap();
        let id = self.store.account_by_address(who).await.unwrap().unwrap().id;
        let c = RbacContext::load(&rbac, &snap, id);
        invoke_as(&self.store, &self.env, &c, "Get-MessageCategory", p).await.map_err(|e| e.record.message)
    }
}

fn text(o: &ex_directory::shell::invoke::Object, n: &str) -> String {
    match o.get(n) {
        Some(Typed::Str(v)) => v.clone(),
        Some(Typed::Bool(b)) => b.to_string(),
        Some(Typed::Int(i)) => i.to_string(),
        _ => String::new(),
    }
}

fn names(i: &Invocation) -> Vec<String> {
    i.objects.iter().map(|o| text(o, "Name")).collect()
}

const ANN: &str = "ann@contoso.com";
const G2: &str = "11111111-2222-3333-4444-555555555502";

#[tokio::test]
async fn a_user_lists_her_master_categories_like_the_lab() {
    let l = lab().await;
    let r = l.run(ANN, &[]).await.unwrap();
    // document order; the name with a comma and the duplicate name are skipped
    assert_eq!(names(&r), ["ZZ Alpha", "zz beta", "Mid category"]);
    let o = &r.objects[0];
    assert_eq!(text(o, "Identity"), "contoso.com/Users/Ann\\11111111-2222-3333-4444-555555555501");
    assert_eq!(text(o, "Color"), "1");
    assert_eq!(text(o, "Guid"), "11111111-2222-3333-4444-555555555501");
    assert_eq!(text(o, "MailboxOwnerId"), "contoso.com/Users/Ann");
    assert_eq!((text(o, "IsValid"), text(o, "ObjectState")), ("true".to_owned(), "Unchanged".to_owned()));
    assert_eq!(text(&r.objects[2], "Color"), "-1");
    // the mailbox of the identity (name, address, full identity) and no category part lists them all
    for id in ["Ann\\", "ann@contoso.com\\", "contoso.com/Users/Ann\\"] {
        assert_eq!(names(&l.run(ANN, &[("Identity", s(id))]).await.unwrap()).len(), 3, "{id}");
    }
    // a name (case-insensitive), a guid (with braces too), the mailbox before the name
    for (id, want) in [
        ("ZZ Alpha", "ZZ Alpha"),
        ("zz alpha", "ZZ Alpha"),
        (G2, "zz beta"),
        ("{11111111-2222-3333-4444-555555555502}", "zz beta"),
        ("Ann\\Mid category", "Mid category"),
        ("ann@contoso.com\\zz beta", "zz beta"),
        ("contoso.com/Users/Ann\\11111111-2222-3333-4444-555555555503", "Mid category"),
    ] {
        assert_eq!(names(&l.run(ANN, &[("Identity", s(id))]).await.unwrap()), [want], "{id}");
    }
}

#[tokio::test]
async fn identities_that_name_nothing_fail_with_the_texts_of_the_lab() {
    let l = lab().await;
    let err = |id: &str| {
        let id = id.to_owned();
        let l = &l;
        async move { l.run(ANN, &[("Identity", s(&id))]).await.err().unwrap_or_else(|| panic!("{id} found")) }
    };
    assert_eq!(err("nosuch").await, "The operation couldn't be performed because 'nosuch' couldn't be found.");
    // no wildcard matching, and an identity without a backslash is a category name even when it is the mailbox
    assert_eq!(err("ZZ*").await, "The operation couldn't be performed because 'ZZ*' couldn't be found.");
    assert_eq!(err("Ann").await, "The operation couldn't be performed because 'Ann' couldn't be found.");
    assert_eq!(err("nobody\\x").await, "The specified mailbox \"nobody\" doesn't exist.");
    // a guid the list does not hold: the lab answers a NullReferenceException
    assert_eq!(err("11111111-2222-3333-4444-5555555555aa").await, "Object reference not set to an instance of an object.");
}

#[tokio::test]
async fn a_user_reads_only_her_own_list() {
    let l = lab().await;
    // bob has no category stored: the cmdlet does not seed the defaults
    let r = l.run("bob@contoso.com", &[]).await.unwrap();
    assert!(r.objects.is_empty());
    // another mailbox is out of the scope `Self`: the lab answers like for a name that is not there, an unknown mailbox like a missing one
    for id in ["Bob\\", "bob@contoso.com\\x"] {
        let e = l.run(ANN, &[("Identity", s(id))]).await.err().unwrap();
        assert!(e.ends_with("couldn't be found."), "{id}: {e}");
    }
    let e = l.run("bob@contoso.com", &[("Identity", s("Ann\\"))]).await.err().unwrap();
    assert!(e.ends_with("couldn't be found."), "{e}");
    assert!(!e.contains("ZZ Alpha"));
    // -Mailbox is no parameter of the role (the lab: a parameter that cannot be found; the shell refuses it like every unlisted parameter)
    assert!(l.run("bob@contoso.com", &[("Mailbox", s("ann@contoso.com"))]).await.is_err());
}
