//! `Get-MailboxFolder` / `New-MailboxFolder` as an end user runs them (`invoke_as`, role `MyBaseOptions`, scope `Self`), compared with the
//! lab answers of `ZZr12d1` (analysis/112-ecp-options-trace.md section 14).

use ex_directory::rbac_model::Rbac;
use ex_directory::rbac_query::RbacContext;
use ex_directory::shell::invoke::{Invocation, Typed, invoke_as};
use ex_directory::shell::{Env, Value};
use ex_directory::{Directory, Options};
use ex_store::Store;
use std::time::Duration;

struct Lab {
    _dir: tempfile::TempDir,
    store: Store,
    env: Env,
}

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
    Lab { _dir: dir, store, env }
}

fn s(v: &str) -> Value {
    Value::Str(v.into())
}

impl Lab {
    async fn run(&self, who: &str, cmdlet: &str, p: &[(&str, Value)]) -> Result<Invocation, String> {
        let snap = Directory::with_options(self.store.clone(), Options { poll_interval: Duration::ZERO }).snapshot().await.unwrap();
        let rbac = Rbac::load(&self.store).await.unwrap();
        let id = self.store.account_by_address(who).await.unwrap().unwrap().id;
        let c = RbacContext::load(&rbac, &snap, id);
        invoke_as(&self.store, &self.env, &c, cmdlet, p).await.map_err(|e| e.record.message)
    }
}

fn text(o: &ex_directory::shell::invoke::Object, n: &str) -> String {
    match o.get(n) {
        Some(Typed::Str(v)) => v.clone(),
        Some(Typed::Bool(b)) => b.to_string(),
        Some(Typed::Int(i)) => i.to_string(),
        Some(Typed::List(v)) => v.join(", "),
        _ => String::new(),
    }
}

fn ids(i: &Invocation) -> Vec<String> {
    i.objects.iter().map(|o| text(o, "Identity")).collect()
}

#[tokio::test]
async fn a_user_lists_her_folders_like_the_lab() {
    let l = lab().await;
    let who = "ann@contoso.com";
    // the executing user's mailbox without an identity: the top of the information store (lab: `Get-MailboxFolder`)
    let root = l.run(who, "Get-MailboxFolder", &[]).await.unwrap();
    assert_eq!(root.objects.len(), 1);
    let o = &root.objects[0];
    assert_eq!(text(o, "Name"), "Top of Information Store");
    assert_eq!(text(o, "Identity"), "contoso.com/Users/Ann:\\");
    assert_eq!(text(o, "DefaultFolderType"), "Root");
    assert_eq!(text(o, "FolderPath"), "");
    assert_eq!(text(o, "MailboxOwnerId"), "contoso.com/Users/Ann");
    assert!(text(o, "FolderStoreObjectId").len() > 40);

    // -Recurse: the folder itself, then depth first by name (lab: Calendar, Contacts, Deleted Items, Drafts, Inbox ...)
    l.run(who, "New-MailboxFolder", &[("Name", s("ZZb")), ("Parent", s("ann@contoso.com:\\Inbox"))]).await.unwrap();
    l.run(who, "New-MailboxFolder", &[("Name", s("ZZc")), ("Parent", s("Ann:\\Inbox\\ZZb"))]).await.unwrap();
    l.run(who, "New-MailboxFolder", &[("Name", s("ZZa")), ("Parent", s(":\\Inbox"))]).await.unwrap();
    let all = l.run(who, "Get-MailboxFolder", &[("Recurse", Value::Bool(true))]).await.unwrap();
    let got = ids(&all);
    assert_eq!(got[0], "contoso.com/Users/Ann:\\");
    let pos = |n: &str| got.iter().position(|g| g == &format!("contoso.com/Users/Ann:\\{n}")).unwrap_or_else(|| panic!("{n} in {got:?}"));
    assert_eq!(pos("Inbox") + 1, pos("Inbox\\ZZa"));
    assert_eq!(pos("Inbox\\ZZa") + 1, pos("Inbox\\ZZb"));
    assert_eq!(pos("Inbox\\ZZb") + 1, pos("Inbox\\ZZb\\ZZc"));
    assert!(pos("Calendar") < pos("Contacts") && pos("Contacts") < pos("Inbox") && pos("Inbox\\ZZb\\ZZc") < pos("Sent Items"));
    let zb = all.objects.iter().find(|o| text(o, "Identity").ends_with("ZZb")).unwrap();
    assert_eq!(text(zb, "FolderPath"), "Inbox, ZZb");
    assert_eq!(text(zb, "ParentFolder"), "contoso.com/Users/Ann:\\Inbox");
    assert_eq!(text(zb, "HasSubfolders"), "true");
    assert_eq!(text(zb, "DefaultFolderType"), "None");
    assert_eq!(text(zb, "FolderClass"), "IPF.Note");

    // -GetChildren of the Inbox: the children, not the Inbox; the identity keeps the case typed for a single folder
    let kids = l.run(who, "Get-MailboxFolder", &[("Identity", s("Ann:\\Inbox")), ("GetChildren", Value::Bool(true))]).await.unwrap();
    assert_eq!(ids(&kids), ["contoso.com/Users/Ann:\\Inbox\\ZZa", "contoso.com/Users/Ann:\\Inbox\\ZZb"]);
    let typed = l.run(who, "Get-MailboxFolder", &[("Identity", s("Ann:\\inbox\\zza\\"))]).await.unwrap();
    assert_eq!(ids(&typed), ["contoso.com/Users/Ann:\\inbox\\zza"]);

    // -MailFolderOnly leaves the Calendar, Contacts, Tasks ... out and keeps the top of the store (lab)
    let mail = l.run(who, "Get-MailboxFolder", &[("Recurse", Value::Bool(true)), ("MailFolderOnly", Value::Bool(true))]).await.unwrap();
    let names: Vec<String> = mail.objects.iter().map(|o| text(o, "Name")).collect();
    assert!(names.contains(&"Top of Information Store".to_owned()) && names.contains(&"Inbox".to_owned()));
    assert!(!names.contains(&"Calendar".to_owned()) && !names.contains(&"Contacts".to_owned()), "{names:?}");

    // -ResultSize cuts the list and warns (lab: three folders and the warning)
    let cut = l.run(who, "Get-MailboxFolder", &[("Recurse", Value::Bool(true)), ("ResultSize", Value::Int(3))]).await.unwrap();
    assert_eq!(cut.objects.len(), 3);
    assert_eq!(cut.warnings, ["There are more results available than are currently displayed. To view them, increase the value for the ResultSize parameter."]);
}

#[tokio::test]
async fn errors_are_the_lab_texts() {
    let l = lab().await;
    let who = "ann@contoso.com";
    let err = |r: Result<Invocation, String>| r.expect_err("an error");
    assert_eq!(
        err(l.run(who, "Get-MailboxFolder", &[("Identity", s("Ann:\\Nope"))]).await),
        "The operation couldn't be performed because 'Ann:\\Nope' couldn't be found."
    );
    assert_eq!(err(l.run(who, "Get-MailboxFolder", &[("Identity", s("nobody:\\Inbox"))]).await), "The specified mailbox \"nobody\" doesn't exist.");
    // another mailbox is out of the end user's scope: as unknown as one that does not exist
    assert_eq!(err(l.run(who, "Get-MailboxFolder", &[("Identity", s("bob@contoso.com:\\Inbox"))]).await), "The specified mailbox \"bob@contoso.com\" doesn't exist.");
    assert_eq!(err(l.run(who, "Get-MailboxFolder", &[("Identity", s("Bob"))]).await), "The specified mailbox \"Bob\" doesn't exist.");
    for bad in ["Ann:Inbox", "Ann:", "Ann:/Inbox", "Ann:\\\\Inbox"] {
        let e = err(l.run(who, "Get-MailboxFolder", &[("Identity", s(bad))]).await);
        assert_eq!(
            e,
            format!("Cannot process argument transformation on parameter 'Identity'. Cannot convert value \"{bad}\" to type \"Microsoft.Exchange.Configuration.Tasks.MailboxFolderIdParameter\". Error: \"The mailbox folder identity \"{bad}\" isn't in the correct format. The correct format should look like this: \"<MailboxIdentity>:<FolderPath>\". \"")
        );
    }
    // parameter sets
    for p in [vec![("MailFolderOnly", Value::Bool(true))], vec![("ResultSize", Value::Int(2))], vec![("Recurse", Value::Bool(true)), ("GetChildren", Value::Bool(true))]] {
        assert_eq!(err(l.run(who, "Get-MailboxFolder", &p).await), "Parameter set cannot be resolved using the specified named parameters.");
    }
    // New-MailboxFolder
    l.run(who, "New-MailboxFolder", &[("Name", s("ZZa")), ("Parent", s("Ann:\\Inbox"))]).await.unwrap();
    assert_eq!(err(l.run(who, "New-MailboxFolder", &[("Name", s("zza")), ("Parent", s("Ann:\\Inbox"))]).await), "The folder name \"zza\" already exists. Choose a different name.");
    assert_eq!(
        err(l.run(who, "New-MailboxFolder", &[("Name", s("ZZq")), ("Parent", s("Ann:\\Nope"))]).await),
        "Can't find mailbox folder \"Ann:\\Nope\". Please make sure you typed the name correctly. Reason: The operation couldn't be performed because 'Ann:\\Nope' couldn't be found."
    );
    assert_eq!(err(l.run(who, "New-MailboxFolder", &[("Name", s("")), ("Parent", s("Ann:\\"))]).await), "Cannot bind argument to parameter 'Name' because it is an empty string.");
    assert!(err(l.run(who, "New-MailboxFolder", &[("Name", s("ZZq"))]).await).contains("missing mandatory parameters: Parent"));
    // a folder in another user's mailbox cannot be created
    assert_eq!(err(l.run(who, "New-MailboxFolder", &[("Name", s("ZZq")), ("Parent", s("Bob:\\Inbox"))]).await), "The specified mailbox \"Bob\" doesn't exist.");
}

#[tokio::test]
async fn a_folder_id_names_the_folder_in_its_own_mailbox_only() {
    let l = lab().await;
    let r = l.run("ann@contoso.com", "Get-MailboxFolder", &[("Identity", s("Ann:\\Inbox"))]).await.unwrap();
    let id = text(&r.objects[0], "FolderStoreObjectId");
    let by_id = l.run("ann@contoso.com", "Get-MailboxFolder", &[("Identity", s(&format!("Ann:{id}")))]).await.unwrap();
    assert_eq!(text(&by_id.objects[0], "Name"), "Inbox");
    assert!(l.run("bob@contoso.com", "Get-MailboxFolder", &[("Identity", s(&format!("Bob:{id}")))]).await.is_err());
}
