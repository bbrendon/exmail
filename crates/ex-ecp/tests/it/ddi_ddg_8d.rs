//! Slice 8d: the dynamic distribution group dialogs (`DynamicDistributionGroup.xaml`) through the real handler, against lab captures
//! (`analysis/live/ecp/bodies/g8d-*.json`). Tests skip when the operator files are absent.

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, StatusCode, header},
};
use ex_core::Config;
use ex_http::AppState;
use ex_store::Store;
use std::sync::Arc;

const HOST: &str = "mail.example.test";
const FORM: &str = "application/x-www-form-urlencoded";
const JSON: &str = "application/json; charset=utf-8";

/// A synthetic schema around the remote domain cmdlets (the data type name is the cmdlet noun).
const OPERATOR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";

struct Env {
    state: AppState,
    _dir: tempfile::TempDir,
    admin: String,
    user: String,
}

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
}

impl Resp {
    fn body(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
    fn set_cookies(&self) -> Vec<String> {
        self.headers.get_all(header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok()).map(str::to_owned).collect()
    }
    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.bytes).unwrap_or_else(|e| panic!("{e}: {}", self.body()))
    }
}

fn request(method: &str, path: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Request {
    let mut b = Request::builder().method(method).uri(path).header("host", HOST);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.body(Body::from(body)).unwrap()
}

async fn run(h: impl std::future::Future<Output = axum::response::Response>) -> Resp {
    let (parts, body) = h.await.into_parts();
    Resp { status: parts.status, headers: parts.headers, bytes: axum::body::to_bytes(body, 64 << 20).await.unwrap().to_vec() }
}

async fn login(state: &AppState, who: &str) -> String {
    let body = format!("destination=%2Fecp%2F&flags=4&username={}&password=secret&forcedownlevel=0", who.replace('@', "%40"));
    let r = run(ex_owa::handle(state.clone(), request("POST", "/owa/auth.owa", &[("content-type", FORM)], body.into_bytes()))).await;
    assert_eq!(r.status, StatusCode::FOUND);
    r.set_cookies().iter().filter_map(|c| c.split(';').next()).filter(|c| !c.ends_with('=')).collect::<Vec<_>>().join("; ")
}

async fn cmdlet(e: &Env, line: &[&str]) {
    let env = ex_directory::shell::Env {
        hostname: HOST.into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let args: Vec<String> = line.iter().map(|s| (*s).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    ex_directory::shell::run(&e.state.store, &env, &args, &mut out, &mut err).await.unwrap_or_else(|x| panic!("{line:?}: {x}"));
}

/// The error text of a cmdlet that must fail.
async fn try_cmdlet(e: &Env, line: &[&str]) -> String {
    let env = ex_directory::shell::Env {
        hostname: HOST.into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let args: Vec<String> = line.iter().map(|s| (*s).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    match ex_directory::shell::run(&e.state.store, &env, &args, &mut out, &mut err).await {
        Ok(()) => panic!("{line:?} succeeded: {}", String::from_utf8_lossy(&out)),
        Err(x) => x.to_string(),
    }
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let ecp = dir.path().join("ecp");
    std::fs::create_dir_all(ecp.join("DDI")).unwrap();
    std::fs::write(ecp.join("DDI/DDIService.svc"), "x").unwrap();
    // The operator's own schema files, when this machine has them (never committed).
    let operator = std::path::Path::new(OPERATOR);
    if operator.join("DDI/DistributionGroups.xaml").exists() {
        for f in std::fs::read_dir(operator.join("DDI")).unwrap().flatten() {
            let n = f.file_name();
            if n.to_string_lossy().ends_with(".xaml") {
                std::fs::copy(f.path(), ecp.join("DDI").join(&n)).unwrap();
            }
        }
        if operator.join("bin").is_dir() {
            std::os::unix::fs::symlink(operator.join("bin"), ecp.join("bin")).unwrap();
        }
    }
    let config = Config::from_toml(&format!("hostname = \"{HOST}\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n[ecp]\nclient_dir = {:?}\n", dir.path(), ecp)).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password("secret");
    store.create_account("alice@example.test", "Alice", Some(&hash)).await.unwrap();
    store.create_account("bob@example.test", "Bob", Some(&hash)).await.unwrap();
    let state = AppState { config: Arc::new(config), store, tls: None };
    let mut e = Env { state, _dir: dir, admin: String::new(), user: String::new() };
    cmdlet(&e, &["Add-RoleGroupMember", "Organization Management", "-Member", "alice@example.test"]).await;
    e.admin = login(&e.state, "alice@example.test").await;
    e.user = login(&e.state, "bob@example.test").await;
    e
}

async fn canary(e: &Env, cookies: &str) -> String {
    let r = run(ex_ecp::handle(e.state.clone(), request("GET", "/ecp/error.aspx?cause=unexpected", &[("cookie", cookies)], Vec::new()))).await;
    let c = r.set_cookies().into_iter().find(|c| c.starts_with("msExchEcpCanary=")).expect("canary");
    c.split(';').next().unwrap().trim_start_matches("msExchEcpCanary=").to_owned()
}

/// Posts to the DDI service as the account of `cookies`, with its canary (the cookie is sent too).
async fn ddi(e: &Env, cookies: &str, method: &str, query: &str, body: &str) -> Resp {
    let c = canary(e, cookies).await;
    let all = format!("{cookies}; msExchEcpCanary={c}");
    let path = format!("/ecp/DDI/DDIService.svc/{method}?{query}&msExchEcpCanary={c}");
    run(ex_ecp::handle(e.state.clone(), request("POST", &path, &[("content-type", JSON), ("cookie", &all)], body.as_bytes().to_vec()))).await
}



fn have_operator() -> bool {
    std::path::Path::new(OPERATOR).join("DDI/DistributionGroups.xaml").exists()
}

fn lab(name: &str) -> serde_json::Value {
    let p = format!("{}/../../analysis/live/ecp/bodies/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_slice(&std::fs::read(&p).unwrap_or_else(|e| panic!("{p}: {e}"))).unwrap()
}

fn keys(v: &serde_json::Value) -> Vec<String> {
    v.as_object().unwrap().keys().cloned().collect()
}

const LIST: &str = r#"{"filter":{"Parameters":{"__type":"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel"}},"sort":{"Direction":0,"PropertyName":"DisplayName"}}"#;

/// The identity (JSON) of a recipient: the list of `list_schema` answers it.
async fn ident(e: &Env, name: &str) -> String {
    for s in ["DistributionGroups", "MailUserService", "ResourceMailboxService", "SharedMailboxService"] {
        let l = ddi(e, &e.admin, "GetList", &format!("schema={s}"), LIST).await.json();
        if let Some(r) = l["d"]["Output"].as_array().and_then(|a| a.iter().find(|r| r["Identity"]["DisplayName"] == name)) {
            return r["Identity"].to_string();
        }
    }
    panic!("no {name}");
}

/// The paths at which two JSON values differ (at most a few), for a readable failure.
fn diff(a: &serde_json::Value, b: &serde_json::Value, path: &str, out: &mut Vec<String>) {
    if out.len() > 12 {
        return;
    }
    match (a, b) {
        (serde_json::Value::Object(x), serde_json::Value::Object(y)) => {
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => diff(p, q, &format!("{path}/{k}"), out),
                    (Some(_), None) => out.push(format!("{path}/{k}: only in exmail")),
                    _ => out.push(format!("{path}/{k}: only in the lab")),
                }
            }
        }
        (serde_json::Value::Array(x), serde_json::Value::Array(y)) if x.len() == y.len() => x.iter().zip(y).enumerate().for_each(|(i, (p, q))| diff(p, q, &format!("{path}/{i}"), out)),
        _ if a != b => out.push(format!("{path}: {a} <> {b}")),
        _ => {}
    }
}

/// A cmdlet's answer as `Format-List` text (the directory seen by the shell, not by the DDI service).
async fn shell_fl(e: &Env, line: &[&str], props: &str) -> String {
    let env = ex_directory::shell::Env {
        hostname: HOST.into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let mut args: Vec<String> = line.iter().map(|s| (*s).to_owned()).collect();
    args.extend(["--fl".to_owned(), props.to_owned()]);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    ex_directory::shell::run(&e.state.store, &env, &args, &mut out, &mut err).await.unwrap_or_else(|x| panic!("{line:?}: {x}"));
    String::from_utf8_lossy(&out).into_owned()
}

async fn set(e: &Env, schema: &str, name: &str, params: &str) -> Resp {
    let id = ident(e, name).await;
    let body = format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{\"__type\":\"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel\",{params}}}}}}}");
    ddi(e, &e.admin, "SetObject", &format!("schema={schema}"), &body).await
}

/// The envelope of a Set/New answer equals the lab's (cmdlets in order, no errors, the output columns); `norm` changes both sides.
fn same_save(r: &Resp, capture: &str, skip: &[&str]) {
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    let (ex, lab) = (r.json(), lab(capture));
    for k in ["Cmdlets", "ErrorRecords", "Informations", "Warnings", "NoAccessProperties", "ReadOnlyProperties"] {
        assert_eq!(ex["d"][k], lab["d"][k], "{k}: {}", r.body());
    }
    let (a, b) = (&ex["d"]["Output"][0], &lab["d"]["Output"][0]);
    assert_eq!(keys(a), keys(b), "output keys: {}", r.body());
    for k in keys(b) {
        if skip.contains(&k.as_str()) {
            continue;
        }
        assert_eq!(a[&k].to_string().to_lowercase().replace("@example.test", "@contoso.com").replace("example.test/", "contoso.com/"), b[&k].to_string().to_lowercase(), "{k}");
    }
}


const BOB: &str = r#"{"__type":"Identity:ECP","DisplayName":"Bob","RawIdentity":"bob@example.test"}"#;

async fn new_object(e: &Env, schema: &str, params: &str) -> Resp {
    let body = format!(r#"{{"properties":{{"Parameters":{{"__type":"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel",{params}}}}}}}"#);
    ddi(e, &e.admin, "NewObject", &format!("schema={schema}"), &body).await
}







/// The objects the lab captures were taken with (`ZZ8DDynP` precanned, `ZZ8DDynC` custom); the lab's `reatest1`/`reatest2` are `bob`.
async fn make(e: &Env) {
    cmdlet(e, &["New-DynamicDistributionGroup", "-Name", "ZZ8DDynP", "-Alias", "ZZ8DDynP", "-IncludedRecipients", "MailboxUsers,MailContacts", "-ConditionalDepartment", "ZZ8D", "-ConditionalCompany", "ca,cb"]).await;
    cmdlet(e, &["Set-DynamicDistributionGroup", "ZZ8DDynP", "-ManagedBy", "bob@example.test", "-ModerationEnabled", "$true", "-ModeratedBy", "bob@example.test", "-MailTip", "tip ZZ8D", "-Notes", "note ZZ8D"]).await;
    cmdlet(e, &["New-DynamicDistributionGroup", "-Name", "ZZ8DDynC", "-Alias", "ZZ8DDynC", "-RecipientFilter", "Alias -eq 'reatest1'"]).await;
}

fn norm(v: &serde_json::Value) -> serde_json::Value {
    // the lab's object GUID of its `Users` container, and the one exmail derives from the path
    let ours = ex_directory::shell::container_guid_of("example.test");
    serde_json::from_str(&v.to_string().replace("e34265e7-3c5b-4bba-b5f6-fa4be9d98cbe", "users-container").replace(&ours, "users-container").replace("@example.test", "@contoso.com").replace("example.test/", "contoso.com/").to_lowercase()).unwrap()
}

/// `Identity` is a new GUID, `ManagedBy`/`ModeratedBy` name the lab's own accounts (checked on their own), `ReadOnlyProperties` and
/// `Validators` are the property table of the cmdlet type (not the workflow).
const SKIP: [&str; 6] = ["Identity", "ManagedBy", "ModeratedBy", "DisplayedManagedBy", "DisplayedModeratedBy", "WhenChanged"];

fn same_output(r: &Resp, capture: &str, what: &str) {
    assert_eq!(r.status.as_u16(), 200, "{what}: {}", r.body());
    let (ex, lab) = (r.json(), lab(capture));
    let mut d = Vec::new();
    for k in ["Cmdlets", "ErrorRecords"] {
        diff(&norm(&ex["d"][k]), &norm(&lab["d"][k]), k, &mut d);
    }
    let (a, b) = (norm(&ex["d"]["Output"][0]), norm(&lab["d"]["Output"][0]));
    for key in keys(&b).into_iter().chain(keys(&a)) {
        if SKIP.iter().any(|s| s.eq_ignore_ascii_case(&key)) {
            continue;
        }
        diff(&a[&key], &b[&key], &key, &mut d);
    }
    assert!(d.is_empty(), "{what}: {d:#?}");
}

#[tokio::test]
async fn get_object_and_get_for_sdo_equal_the_lab() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make(&e).await;
    for (name, get, sdo) in [("ZZ8DDynP", "g8d-get-p.json", "g8d-sdo-p.json"), ("ZZ8DDynC", "g8d-get-c.json", "g8d-sdo-c.json")] {
        let id = ident(&e, name).await;
        let r = ddi(&e, &e.admin, "GetObject", "schema=DynamicDistributionGroup", &format!("{{\"identity\":{id}}}")).await;
        same_output(&r, get, name);
        if name == "ZZ8DDynP" {
            let o = &r.json()["d"]["Output"][0];
            assert_eq!(o["ManagedBy"]["__type"], "RecipientObjectResolverRow:ECP", "{}", r.body());
            assert_eq!(o["ManagedBy"]["PrimarySmtpAddress"], "bob@example.test");
            assert_eq!(o["ModeratedBy"][0]["PrimarySmtpAddress"], "bob@example.test");
        }
        let r = ddi(&e, &e.admin, "GetObject", "schema=DynamicDistributionGroup&workflow=GetForSDO", &format!("{{\"identity\":{id}}}")).await;
        same_output(&r, sdo, name);
    }
    let r = ddi(&e, &e.admin, "GetObject", "schema=DynamicDistributionGroup&workflow=GetObjectForNew", "{}").await;
    same_output(&r, "g8d-getnew.json", "GetObjectForNew");
}

/// The posted `Identity` of the `Users` container (the GUID the picker holds for it).
fn users_container() -> String {
    format!(r#"{{"__type":"Identity:ECP","DisplayName":"Users","RawIdentity":"{}"}}"#, ex_directory::shell::container_guid_of("example.test"))
}

const SAVE_SKIP: [&str; 3] = ["Identity", "WhenChanged", "EmailAddressesTxt"];

#[tokio::test]
async fn new_and_set_equal_the_lab_and_change_the_directory() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    let rc = users_container();
    // the body the lab capture was taken with (`analysis/live/ecp/bodies/g8d-new.json`)
    let params = format!(
        r#""Name":"ZZ8DNew","Alias":"ZZ8DNew","ManagedBy":{BOB},"IncludedRecipients":"MailboxUsers,MailContacts","ConditionalCompany":["ca","cb"],"ConditionalDepartment":["d1"],"RecipientContainer":{rc}"#
    );
    let r = new_object(&e, "DynamicDistributionGroup", &params).await;
    same_save(&r, "g8d-new.json", &SAVE_SKIP);
    let fl = shell_fl(&e, &["Get-DynamicDistributionGroup", "ZZ8DNew"], "ManagedBy,IncludedRecipients,ConditionalCompany,ConditionalDepartment,RecipientContainer,EmailAddressPolicyEnabled").await;
    assert!(fl.contains("Bob") && fl.contains("MailboxUsers, MailContacts") && fl.contains("cb") && fl.contains("d1") && fl.contains("example.test/Users"), "{fl}");
    // the second save of the same name is refused as the cmdlet refuses it
    let again = new_object(&e, "DynamicDistributionGroup", &params).await;
    assert_eq!(again.json()["d"]["ErrorRecords"].as_array().map(Vec::len), Some(1), "{}", again.body());

    // Set with every property the dialog posts (`g8d-set.json`); `ConditionalCompany` is cleared by an empty array
    let params = format!(
        r#""Notes":"n2","IncludedRecipients":"MailboxUsers,Resources,MailGroups","ConditionalCompany":[],"ConditionalDepartment":["d2","d3"],"MailTip":"tip2","ModerationEnabled":true,"ModeratedBy":[{BOB}],"RecipientContainer":{rc},"EmailAddressPolicyEnabled":false"#
    );
    let r = set(&e, "DynamicDistributionGroup", "ZZ8DNew", &params).await;
    same_save(&r, "g8d-set.json", &SAVE_SKIP);
    let id = ident(&e, "ZZ8DNew").await;
    let r = ddi(&e, &e.admin, "GetObject", "schema=DynamicDistributionGroup", &format!("{{\"identity\":{id}}}")).await;
    // the filter, its LDAP form and every column after the save equal the lab's
    same_output(&r, "g8d-set-get.json", "after Set");
    let fl = shell_fl(&e, &["Get-DynamicDistributionGroup", "ZZ8DNew"], "ModerationEnabled,EmailAddressPolicyEnabled,MailTip").await;
    assert!(fl.contains("True") && fl.contains("False") && fl.contains("tip2"), "{fl}");
    // a custom filter replaces the precanned conditions (the dialog's other radio) and the page flags follow
    let r = set(&e, "DynamicDistributionGroup", "ZZ8DNew", r#""RecipientFilter":"Alias -eq 'bob'""#).await;
    assert!(r.json()["d"]["ErrorRecords"].as_array().is_some_and(Vec::is_empty), "{}", r.body());
    let r = ddi(&e, &e.admin, "GetObject", "schema=DynamicDistributionGroup", &format!("{{\"identity\":{id}}}")).await;
    let o = &r.json()["d"]["Output"][0];
    assert_eq!((&o["IsCustomRecipientFilterType"], &o["IsPrecannedRecipientFilterType"]), (&serde_json::json!(true), &serde_json::json!(false)), "{}", r.body());
    assert_eq!(o["LdapRecipientFilter"], "(&(mailNickname=bob)(!(name=SystemMailbox{*))(!(name=CAS_{*))(!(msExchRecipientTypeDetails=16777216))(!(msExchRecipientTypeDetails=536870912))(!(msExchRecipientTypeDetails=68719476736))(!(msExchRecipientTypeDetails=8388608))(!(msExchRecipientTypeDetails=4398046511104))(!(msExchRecipientTypeDetails=70368744177664))(!(msExchRecipientTypeDetails=140737488355328)))");
    // an unknown container is refused with the cmdlet's text
    let r = set(&e, "DynamicDistributionGroup", "ZZ8DNew", r#""RecipientContainer":{"__type":"Identity:ECP","DisplayName":"Nope","RawIdentity":"contoso.com/Nope"}"#).await;
    let m = r.json()["d"]["ErrorRecords"][0]["Message"].as_str().unwrap_or_default().to_owned();
    assert!(m.contains("recipient container specified isn't a valid container"), "{}", r.body());
}

/// Sends one message to `rcpt` over a real SMTP session (the port 25 listener of `ex-smtp`).
async fn smtp_send(e: &Env, rcpt: &str, subject: &str) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let srv = tokio::spawn(ex_smtp::serve(l, e.state.clone(), ex_smtp::Mode::Relay));
    let s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let (r, mut w) = s.into_split();
    let mut r = BufReader::new(r);
    async fn reply(r: &mut BufReader<tokio::net::tcp::OwnedReadHalf>, want: &str) {
        loop {
            let mut l = String::new();
            tokio::time::timeout(std::time::Duration::from_secs(60), r.read_line(&mut l)).await.expect("reply").unwrap();
            assert!(!l.is_empty(), "closed");
            if l.as_bytes().get(3) == Some(&b' ') {
                assert!(l.starts_with(want), "wanted {want}, got {l}");
                return;
            }
        }
    }
    reply(&mut r, "220").await;
    for (line, want) in [
        ("EHLO client.remote.test".to_owned(), "250"),
        ("MAIL FROM:<ext@remote.test>".to_owned(), "250"),
        (format!("RCPT TO:<{rcpt}>"), "250"),
        ("DATA".to_owned(), "354"),
    ] {
        w.write_all(format!("{line}\r\n").as_bytes()).await.unwrap();
        reply(&mut r, want).await;
    }
    w.write_all(format!("From: ext@remote.test\r\nTo: {rcpt}\r\nSubject: {subject}\r\n\r\nbody\r\n.\r\n").as_bytes()).await.unwrap();
    reply(&mut r, "250").await;
    w.write_all(b"QUIT\r\n").await.unwrap();
    srv.abort();
}

/// The subjects in the Inbox of `addr`.
async fn inbox_subjects(e: &Env, addr: &str) -> Vec<String> {
    let st = &e.state.store;
    let acct = st.account_by_address(addr).await.unwrap().unwrap();
    let f = st.folder_by_role(acct.id, ex_store::FolderRole::Inbox).await.unwrap();
    let mut out = Vec::new();
    for it in st.items(acct.id, f.id).await.unwrap() {
        let raw = String::from_utf8_lossy(&st.item_content(&it).await.unwrap()).into_owned();
        out.extend(raw.lines().filter_map(|l| l.strip_prefix("Subject: ")).map(str::to_owned));
    }
    out
}

#[tokio::test]
async fn a_group_made_and_changed_in_the_dialog_expands_to_its_members_on_delivery() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    let hash = ex_auth::hash_password("secret");
    for (a, n, dept) in [("carol@example.test", "Carol", "Sales"), ("dave@example.test", "Dave", "Eng"), ("erin@example.test", "Erin", "Ops")] {
        e.state.store.create_account(a, n, Some(&hash)).await.unwrap();
        cmdlet(&e, &["Set-User", a, "-Department", dept]).await;
    }
    // New through the dialog service: user mailboxes of the Sales department
    let r = new_object(&e, "DynamicDistributionGroup", r#""Name":"ZZ8DSales","Alias":"ZZ8DSales","IncludedRecipients":"MailboxUsers","ConditionalDepartment":["Sales"]"#).await;
    assert!(r.json()["d"]["ErrorRecords"].as_array().is_some_and(Vec::is_empty), "{}", r.body());
    // the group takes mail from outside (the default requires an authenticated sender: 550 5.7.133, as Exchange answers)
    cmdlet(&e, &["Set-DynamicDistributionGroup", "ZZ8DSales", "-RequireSenderAuthenticationEnabled", "$false"]).await;
    smtp_send(&e, "ZZ8DSales@example.test", "first").await;
    assert_eq!(inbox_subjects(&e, "carol@example.test").await, ["first"]);
    for who in ["dave", "erin", "bob", "alice"] {
        assert!(inbox_subjects(&e, &format!("{who}@example.test")).await.is_empty(), "{who} is not a member");
    }
    // Set through the dialog service: the membership changes at once (the filter is the group's only state)
    let r = set(&e, "DynamicDistributionGroup", "ZZ8DSales", r#""IncludedRecipients":"MailboxUsers,MailUsers","ConditionalDepartment":["Eng","Sales"]"#).await;
    assert!(r.json()["d"]["ErrorRecords"].as_array().is_some_and(Vec::is_empty), "{}", r.body());
    smtp_send(&e, "ZZ8DSales@example.test", "second").await;
    assert_eq!(inbox_subjects(&e, "carol@example.test").await, ["first", "second"]);
    assert_eq!(inbox_subjects(&e, "dave@example.test").await, ["second"]);
    assert!(inbox_subjects(&e, "bob@example.test").await.is_empty());
    // clearing the conditions leaves the type flags only: every user mailbox is a member
    let r = set(&e, "DynamicDistributionGroup", "ZZ8DSales", r#""ConditionalDepartment":[]"#).await;
    assert!(r.json()["d"]["ErrorRecords"].as_array().is_some_and(Vec::is_empty), "{}", r.body());
    smtp_send(&e, "ZZ8DSales@example.test", "third").await;
    assert_eq!(inbox_subjects(&e, "bob@example.test").await, ["third"]);
    assert_eq!(inbox_subjects(&e, "dave@example.test").await, ["second", "third"]);
    assert_eq!(inbox_subjects(&e, "erin@example.test").await, ["third"], "erin (Ops) was no member until the conditions went");
}

#[tokio::test]
async fn remove_goes_through_the_distribution_groups_service_like_the_lab() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    let r = new_object(&e, "DynamicDistributionGroup", r#""Name":"ZZ8DRm","Alias":"ZZ8DRm","IncludedRecipients":"AllRecipients""#).await;
    assert!(r.json()["d"]["ErrorRecords"].as_array().is_some_and(Vec::is_empty), "{}", r.body());
    let id = ident(&e, "ZZ8DRm").await;
    let q = "schema=DistributionGroups&workflow=RemoveDynamicDistributionGroup";
    let body = format!("{{\"identities\":[{id}],\"parameters\":null}}");
    let r = ddi(&e, &e.admin, "RemoveObjects", q, &body).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    assert_eq!(r.json()["d"], lab("g8d-remove.json")["d"], "{}", r.body());
    let fl = try_cmdlet(&e, &["Get-DynamicDistributionGroup", "ZZ8DRm"]).await;
    assert!(fl.contains("couldn't be found"), "{fl}");
    // the second removal fails as the lab's does (`g8d-remove-bad.json`); the lab names the object by its display name and its domain
    // controller, exmail by the identity it was given and its host (the same for every `Remove-` task of the service).
    let r = ddi(&e, &e.admin, "RemoveObjects", q, &body).await;
    assert_eq!(r.json()["d"]["Cmdlets"], lab("g8d-remove-bad.json")["d"]["Cmdlets"], "{}", r.body());
    let shape = |v: &serde_json::Value| {
        let m = v["d"]["ErrorRecords"][0]["Message"].as_str().unwrap_or_default().to_owned();
        (m.starts_with("The operation couldn't be performed because object '"), m.contains("' couldn't be found on '"), v["d"]["ErrorRecords"].as_array().map(Vec::len))
    };
    assert_eq!(shape(&r.json()), shape(&lab("g8d-remove-bad.json")), "{}", r.body());
}

#[tokio::test]
async fn a_mail_user_or_mail_contact_owns_a_group_and_receives_its_approval_requests() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    cmdlet(&e, &["New-MailUser", "-Password", "P@ssw0rd-1x", "-Name", "ZZ8DMu", "-Alias", "zz8dmu", "-ExternalEmailAddress", "zz8dmu@example.com"]).await;
    cmdlet(&e, &["New-MailContact", "-Name", "ZZ8DCt", "-ExternalEmailAddress", "zz8dct@example.org"]).await;
    // the owner picker of the dynamic group dialog offers mail users: Set keeps the choice (it used to be refused)
    let r = new_object(&e, "DynamicDistributionGroup", r#""Name":"ZZ8DOwned","Alias":"ZZ8DOwned","IncludedRecipients":"AllRecipients""#).await;
    assert!(r.json()["d"]["ErrorRecords"].as_array().is_some_and(Vec::is_empty), "{}", r.body());
    let mu = ident(&e, "ZZ8DMu").await;
    let r = set(&e, "DynamicDistributionGroup", "ZZ8DOwned", &format!(r#""ManagedBy":{mu}"#)).await;
    assert!(r.json()["d"]["ErrorRecords"].as_array().is_some_and(Vec::is_empty), "{}", r.body());
    let id = ident(&e, "ZZ8DOwned").await;
    let r = ddi(&e, &e.admin, "GetObject", "schema=DynamicDistributionGroup", &format!("{{\"identity\":{id}}}")).await;
    let o = &r.json()["d"]["Output"][0];
    assert_eq!(o["ManagedBy"]["RecipientTypeDetailsString"], "MailUser", "{}", r.body());
    assert_eq!(o["ManagedBy"]["PrimarySmtpAddress"], "zz8dmu@example.com", "{}", r.body());

    // a distribution group: a mailbox and a mail contact own it; the owners moderate when `ModeratedBy` is empty
    cmdlet(&e, &["New-DistributionGroup", "-Name", "ZZ8DOwn", "-Alias", "zz8down"]).await;
    cmdlet(&e, &["Set-DistributionGroup", "ZZ8DOwn", "-ManagedBy", "bob@example.test,ZZ8DCt,ZZ8DMu"]).await;
    let fl = shell_fl(&e, &["Get-DistributionGroup", "ZZ8DOwn"], "ManagedBy").await;
    assert!(fl.contains("ZZ8DCt") && fl.contains("ZZ8DMu") && fl.contains("Users/Bob"), "{fl}");
    cmdlet(&e, &["Set-DistributionGroup", "ZZ8DOwn", "-ModerationEnabled", "$true"]).await;
    let st = &e.state.store;
    let carol = st.create_account("carol@example.test", "Carol", None).await.unwrap();
    let snap = ex_directory::Directory::new(st.clone()).snapshot().await.unwrap();
    let g = ex_directory::Target::Group(st.group_by_name("ZZ8DOwn").await.unwrap().unwrap().id);
    let m = snap.moderation_check(g, "zz8down@example.test", Some(carol.id)).expect("moderated");
    let mut who = m.moderators.clone();
    who.sort();
    assert_eq!(who, ["bob@example.test", "zz8dct@example.org", "zz8dmu@example.com"], "the approval requests go to every owner");
    let bob = st.account_by_address("bob@example.test").await.unwrap().unwrap();
    assert!(snap.moderation_check(g, "zz8down@example.test", Some(bob.id)).is_none(), "an owner with a mailbox is exempt");
    // the contact owner is not exempt by address: the sender is a mailbox user (no spoofing by a From header)
    // owners other than mailboxes and groups stay refused where Exchange refuses them (a room)
    cmdlet(&e, &["New-Mailbox", "-Name", "ZZ8DRoom", "-Alias", "zz8droom", "-Room"]).await;
    let m = try_cmdlet(&e, &["Set-DistributionGroup", "ZZ8DOwn", "-ManagedBy", "ZZ8DRoom"]).await;
    assert!(m.contains("can't be managed by recipient"), "{m}");
    // deleting the contact removes it from the owners
    cmdlet(&e, &["Remove-MailContact", "ZZ8DCt", "-Confirm:$false"]).await;
    let fl = shell_fl(&e, &["Get-DistributionGroup", "ZZ8DOwn"], "ManagedBy").await;
    assert!(!fl.contains("ZZ8DCt") && fl.contains("ZZ8DMu"), "{fl}");
}
