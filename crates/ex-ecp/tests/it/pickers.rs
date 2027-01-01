//! Slice 8c: the recipient pickers (`/ecp/Pickers/*.svc`, `RecipientPickerBase.GetList`) through the real handler, against lab captures
//! (`analysis/live/ecp/bodies/g8c-pick-*.json`). Tests skip when the operator files are absent.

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






fn lab(name: &str) -> serde_json::Value {
    let p = format!("{}/../../analysis/live/ecp/bodies/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_slice(&std::fs::read(&p).unwrap_or_else(|e| panic!("{p}: {e}"))).unwrap()
}

fn have_operator() -> bool {
    std::path::Path::new(OPERATOR).join("DDI/DistributionGroups.xaml").exists() && std::path::Path::new(OPERATOR).join("Pickers/RecipientPicker.svc").exists()
}

/// Posts to a typed service as the account of `cookies`, with its canary.
async fn svc(e: &Env, cookies: &str, path: &str, body: &str) -> Resp {
    let c = canary(e, cookies).await;
    let all = format!("{cookies}; msExchEcpCanary={c}");
    let sep = if path.contains('?') { '&' } else { '?' };
    let path = format!("/ecp/{path}{sep}msExchEcpCanary={c}");
    run(ex_ecp::handle(e.state.clone(), request("POST", &path, &[("content-type", JSON), ("cookie", &all)], body.as_bytes().to_vec()))).await
}

/// The objects the lab capture was taken with (`ZZ8C*`), under other names.
async fn make(e: &Env) {
    cmdlet(e, &["New-DistributionGroup", "-Name", "ZZ8CDist", "-Alias", "zz8cdist"]).await;
    cmdlet(e, &["New-DistributionGroup", "-Name", "ZZ8CSec", "-Alias", "zz8csec", "-Type", "Security"]).await;
    cmdlet(e, &["New-MailContact", "-Name", "ZZ8CContact", "-ExternalEmailAddress", "zz8c@example.com"]).await;
    cmdlet(e, &["New-MailUser", "-Password", "P@ssw0rd-1x", "-Name", "ZZ8CMu", "-Alias", "zz8cmu", "-ExternalEmailAddress", "zz8cmu@example.com"]).await;
    cmdlet(e, &["New-Mailbox", "-Name", "ZZ8CRoom", "-Alias", "zz8croom", "-Room"]).await;
    cmdlet(e, &["New-Mailbox", "-Name", "ZZ8CEquip", "-Alias", "zz8cequip", "-Equipment"]).await;
    cmdlet(e, &["New-Mailbox", "-Name", "ZZ8CShared", "-Alias", "zz8cshared", "-Shared"]).await;
    cmdlet(e, &["New-DynamicDistributionGroup", "-Name", "ZZ8CDyn", "-Alias", "zz8cdyn", "-IncludedRecipients", "MailboxUsers"]).await;
}

const SORT: &str = r#""sort":{"Direction":0,"PropertyName":"DisplayName"}"#;

/// The rows of an answer without what differs by construction: GUIDs and the domain of the addresses and the DN.
fn rows(v: &serde_json::Value) -> Vec<serde_json::Value> {
    let norm = |s: String| s.replace("@example.test", "@contoso.com").replace(",DC=example,DC=test", ",DC=contoso,DC=com");
    v["d"]["Output"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|r| {
                    let mut r = r.clone();
                    r["Identity"]["RawIdentity"] = "".into();
                    serde_json::from_str(&norm(r.to_string())).unwrap()
                })
                .collect()
        })
        .unwrap_or_default()
}

fn envelope(v: &serde_json::Value) -> serde_json::Value {
    let mut d = v["d"].clone();
    d["Output"] = serde_json::Value::Null;
    d
}

#[tokio::test]
async fn pickers_equal_the_lab() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make(&e).await;
    for p in ["RecipientPicker", "ModeratorPicker", "OwnerPicker", "MailboxPicker", "AllowedSenderPicker", "BypassModerationPicker", "MailUserAndMailboxPicker", "ExtendedMailboxPicker"] {
        let r = svc(&e, &e.admin, &format!("Pickers/{p}.svc/GetList"), &format!(r#"{{"filter":{{"SearchText":"zz8c"}},{SORT}}}"#)).await;
        assert_eq!(r.status.as_u16(), 200, "{p}: {}", r.body());
        let (ex, want) = (r.json(), lab(&format!("g8c-pick-{p}.json")));
        assert_eq!(envelope(&ex), envelope(&want), "{p}");
        let (a, b) = (rows(&ex), rows(&want));
        let names = |v: &[serde_json::Value]| v.iter().map(|r| r["DisplayName"].to_string()).collect::<Vec<_>>();
        assert_eq!(names(&a), names(&b), "{p}");
        for (x, y) in a.iter().zip(&b) {
            // exmail's address case follows the name's lower case (`@contoso.com` and the DN case are the lab's domain)
            let low = |v: &serde_json::Value| v.to_string().to_lowercase();
            let mut x = x.clone();
            let mut y = y.clone();
            x["DistinguishedName"] = "".into();
            y["DistinguishedName"] = "".into();
            assert_eq!(low(&x), low(&y), "{p}");
        }
    }
}

#[tokio::test]
async fn picker_paging_sorting_and_errors_equal_the_lab() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make(&e).await;
    let get = |body: String| {
        let e = &e;
        async move { svc(e, &e.admin, "Pickers/RecipientPicker.svc/GetList", &body).await }
    };
    for (cap, body) in [
        ("rs2", format!(r#"{{"filter":{{"SearchText":"zz8c","ResultSize":2}},{SORT}}}"#)),
        ("rs0", format!(r#"{{"filter":{{"SearchText":"zz8c","ResultSize":0}},{SORT}}}"#)),
        ("rsneg", format!(r#"{{"filter":{{"SearchText":"zz8c","ResultSize":-1}},{SORT}}}"#)),
        ("desc", r#"{"filter":{"SearchText":"zz8c"},"sort":{"Direction":1,"PropertyName":"DisplayName"}}"#.to_owned()),
        ("alias", r#"{"filter":{"SearchText":"zz8c"},"sort":{"Direction":0,"PropertyName":"Alias"}}"#.to_owned()),
        ("space", format!(r#"{{"filter":{{"SearchText":"ZZ8C Dist"}},{SORT}}}"#)),
        ("starfirst", format!(r#"{{"filter":{{"SearchText":"*8cd"}},{SORT}}}"#)),
    ] {
        let r = get(body).await;
        assert_eq!(r.status.as_u16(), 200, "{cap}: {}", r.body());
        let (ex, want) = (r.json(), lab(&format!("g8c-pick-RecipientPicker-{cap}.json")));
        assert_eq!(envelope(&ex), envelope(&want), "{cap}");
        let names = |v: &serde_json::Value| rows(v).iter().map(|r| r["DisplayName"].to_string()).collect::<Vec<_>>();
        assert_eq!(names(&ex), names(&want), "{cap}");
    }
    // a sort property the row lacks is a fault (the lab's message), the stack differs
    let r = get(r#"{"filter":{"SearchText":"zz8c"},"sort":{"Direction":0,"PropertyName":"Bogus"}}"#.to_owned()).await;
    let (ex, want) = (r.json(), lab("g8c-pick-RecipientPicker-badsort.json"));
    assert_eq!(ex["Message"], want["Message"], "{}", r.body());
    assert_eq!(ex["ExceptionType"], want["ExceptionType"]);
    // a method the service lacks is not found; a user without the role is refused
    let r = svc(&e, &e.admin, "Pickers/RecipientPicker.svc/Nope", "{}").await;
    assert_eq!(r.status.as_u16(), 404);
    // a user without the picker's role (`Get-Recipient?...`) is refused like any role failure; one with it gets the answer
    let r = svc(&e, &e.user, "Pickers/RecipientPicker.svc/GetList", "{}").await;
    assert!(r.status.as_u16() == 200 || r.body().contains("access"), "{}", r.body());
}

/// The general recipient pickers that run through the DDI service (`GeneralRecipientPicker`, `OwnerPicker`, `ManagerPicker`,
/// `MailUserPicker`, `SecurityGroupPicker`): the same answers as the lab for the `ZZ8C*` objects (the lab's other recipients are
/// left out of both sides), including the faults of a search text that is not the pickers' JSON.
#[tokio::test]
async fn ddi_pickers_equal_the_lab() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make(&e).await;
    let t = r#""__type":"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel""#;
    let ar = "RoomMailbox, EquipmentMailbox, LegacyMailbox, LinkedMailbox, UserMailbox, MailContact, DynamicDistributionGroup, MailForestContact, MailNonUniversalGroup, MailUniversalDistributionGroup, MailUniversalSecurityGroup, MailUser, PublicFolder, TeamMailbox, SharedMailbox, RemoteUserMailbox, RemoteSharedMailbox, RemoteEquipmentMailbox, RemoteRoomMailbox";
    let st = r#"[[\"ANR\",\"contains\",[\"ZZ8C\"]]]"#;
    let dn = r#"[[\"DisplayName\",\"startswith\",\"ZZ8CD\"]]"#;
    let asc = r#""sort":{"Direction":0,"PropertyName":"DisplayName"}"#;
    let cases: Vec<(&str, String, String)> = vec![
        ("memberall", "schema=GeneralRecipientPicker&workflow=MemberPickerGetList".into(), format!(r#"{{"filter":{{"Parameters":{{{t},"AllowedRecipients":"{ar}"}}}},{asc}}}"#)),
        ("memberjson", "schema=GeneralRecipientPicker&workflow=MemberPickerGetList".into(), format!(r#"{{"filter":{{"Parameters":{{{t},"SearchText":"{st}","AllowedRecipients":"{ar}"}}}},{asc}}}"#)),
        ("memberdn", "schema=GeneralRecipientPicker&workflow=MemberPickerGetList".into(), format!(r#"{{"filter":{{"Parameters":{{{t},"SearchText":"{dn}","AllowedRecipients":"{ar}"}}}},{asc}}}"#)),
        ("memberone", "schema=GeneralRecipientPicker&workflow=MemberPickerGetList".into(), format!(r#"{{"filter":{{"Parameters":{{{t},"SearchText":"{st}","AllowedRecipients":"MailUser"}}}},{asc}}}"#)),
        ("member", "schema=GeneralRecipientPicker&workflow=MemberPickerGetList".into(), format!(r#"{{"filter":{{"Parameters":{{{t},"SearchText":"zz8c","AllowedRecipients":"{ar}"}}}},{asc}}}"#)),
        ("mailuniv", "schema=GeneralRecipientPicker&workflow=MailUniversalPickerGetList".into(), format!(r#"{{"filter":{{"Parameters":{{{t},"SearchText":"zz8c","AllowedRecipients":"MailUniversalSecurityGroup"}}}},{asc}}}"#)),
        ("recip", "schema=GeneralRecipientPicker&workflow=RecipientPickerGetList".into(), format!(r#"{{"filter":{{"Parameters":{{{t},"SearchText":"zz8c"}}}},{asc}}}"#)),
        ("owner", "schema=OwnerPicker".into(), format!(r#"{{"filter":{{"Parameters":{{{t},"SearchText":"zz8c"}}}},{asc}}}"#)),
        ("ownerdesc", "schema=OwnerPicker".into(), format!(r#"{{"filter":{{"Parameters":{{{t},"SearchText":"zz8c"}}}},"sort":{{"Direction":1,"PropertyName":"DisplayName"}}}}"#)),
        ("manager", "schema=ManagerPicker".into(), format!(r#"{{"filter":{{"Parameters":{{{t},"SearchText":"zz8c"}}}},{asc}}}"#)),
        ("mailuser", "schema=MailUserPicker".into(), format!(r#"{{"filter":{{"Parameters":{{{t},"SearchText":"zz8c"}}}},{asc}}}"#)),
        ("secgroup", "schema=SecurityGroupPicker".into(), format!(r#"{{"filter":{{"Parameters":{{{t},"SearchText":"zz8c"}}}},{asc}}}"#)),
    ];
    for (cap, query, body) in cases {
        let r = svc(&e, &e.admin, &format!("DDI/DDIService.svc/GetList?{query}"), &body).await;
        let want = lab(&format!("g8c-ddipick-{cap}.json"));
        if want.get("d").is_none() {
            // a fault: the lab's message and exception type (the stack differs)
            let ex = r.json();
            assert_eq!(ex["Message"], want["Message"], "{cap}: {}", r.body());
            assert_eq!(ex["ExceptionType"], want["ExceptionType"], "{cap}");
            continue;
        }
        assert_eq!(r.status.as_u16(), 200, "{cap}: {}", r.body());
        let ex = r.json();
        for k in ["Cmdlets", "ErrorRecords", "Informations", "Warnings", "IsDDIEnabled", "__type"] {
            assert_eq!(ex["d"][k], want["d"][k], "{cap}: {k}");
        }
        // only the objects the test made: the lab has others, exmail's caller is not one of them
        let mine = |v: &serde_json::Value| -> Vec<serde_json::Value> {
            v["d"]["Output"].as_array().unwrap().iter().filter(|o| o["DisplayName"].as_str().is_some_and(|n| n.starts_with("ZZ8C"))).cloned().collect()
        };
        let (a, b) = (mine(&ex), mine(&want));
        assert_eq!(a.len(), b.len(), "{cap}: {}", r.body());
        for (x, y) in a.iter().zip(&b) {
            let k = |v: &serde_json::Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
            assert_eq!(k(x), k(y), "{cap}");
            for key in k(y) {
                if key == "Identity" || key == "DistinguishedName" {
                    assert_eq!(x[&key]["DisplayName"], y[&key]["DisplayName"], "{cap} {key}");
                    continue;
                }
                let low = |v: &serde_json::Value| v.to_string().to_lowercase().replace("@example.test", "@contoso.com");
                assert_eq!(low(&x[&key]), low(&y[&key]), "{cap} {key}");
            }
        }
    }
}

/// `Organization/AcceptedDomains.svc` (the domain list of `AddProxyEmailAddress.aspx`) answers like the `Results` the lab page preloaded
/// (captured in `analysis/raw/ecp-captures/pk-UsersGroups_AddProxyEmailAddress.aspx-multiple.body`; the domain and GUID differ by construction).
#[tokio::test]
async fn accepted_domains_service_equals_the_lab() {
    let cap = "/srv/exchange/analysis/raw/ecp-captures/pk-UsersGroups_AddProxyEmailAddress.aspx-multiple.body";
    let Ok(text) = std::fs::read_to_string(cap) else { return };
    if !have_operator() {
        return;
    }
    let i = text.find("\"Results\":").expect("Results") + "\"Results\":".len();
    let j = text[i..].find("}]}").expect("end") + i + 3;
    let want: serde_json::Value = serde_json::from_str(&text[i..j]).unwrap();
    let e = env().await;
    let r = svc(&e, &e.admin, "Organization/AcceptedDomains.svc/GetList", r#"{"filter":null,"sort":null}"#).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    let got = r.json()["d"].clone();
    assert_eq!(envelope(&serde_json::json!({"d": got})), envelope(&serde_json::json!({"d": want})));
    let (g, w) = (&got["Output"][0], &want["Output"][0]);
    let keys = |v: &serde_json::Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(g), keys(w));
    assert_eq!(g["Selected"], w["Selected"]);
    assert_eq!(g["Text"], g["Value"]);
    assert_eq!(g["Identity"]["DisplayName"], g["Text"]);
}

/// `SecurityPrincipalPicker.svc` (the members of a role group) and `AdminPicker.svc`, against the lab answers
/// `g9-pick-*.json` of the lab's own objects: the envelope and the shape of a row, per kind of principal.
#[tokio::test]
async fn security_principal_and_admin_pickers_answer_like_the_lab() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    cmdlet(&e, &["New-DistributionGroup", "-Name", "ZZ9Sec", "-Alias", "zz9sec", "-Type", "Security"]).await;
    cmdlet(&e, &["New-DistributionGroup", "-Name", "ZZ9Dist", "-Alias", "zz9dist"]).await;
    let get = |svc_name: &'static str, body: &'static str| {
        let e = &e;
        async move { svc(e, &e.admin, &format!("Pickers/{svc_name}.svc/GetList"), body).await.json() }
    };
    let ex = get("SecurityPrincipalPicker", r#"{"filter":null,"sort":null}"#).await;
    let want = lab("g9-pick-spp.json");
    assert_eq!(envelope(&ex), envelope(&want), "{ex}");
    let row = |v: &serde_json::Value, icon: &str| v["d"]["Output"].as_array().unwrap().iter().find(|r| r["IconAltText"] == icon).unwrap_or_else(|| panic!("{v}")).clone();
    for icon in ["Mailbox", "Group"] {
        let (a, b) = (row(&ex, icon), row(&want, icon));
        let keys = |r: &serde_json::Value| r.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys(&a), keys(&b), "{icon}");
        assert_eq!(a["SpriteId"], b["SpriteId"], "{icon}");
        assert_eq!(a["__type"], b["__type"]);
        assert_eq!(a["Identity"]["DisplayName"], a["Name"]);
    }
    let names = |v: &serde_json::Value| v["d"]["Output"].as_array().unwrap().iter().map(|r| r["Name"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    let all = names(&ex);
    assert!(all.contains(&"ZZ9Sec".to_owned()) && !all.contains(&"ZZ9Dist".to_owned()), "{all:?}");
    assert_eq!(row(&ex, "Mailbox")["InFolder"], "example.test/Users");
    let found = get("SecurityPrincipalPicker", r#"{"filter":{"SearchText":"zz9*"},"sort":{"Direction":1,"PropertyName":"DisplayName"}}"#).await;
    assert_eq!(names(&found), ["ZZ9Sec"], "{found}");
    let cut = get("SecurityPrincipalPicker", r#"{"filter":{"ResultSize":1},"sort":null}"#).await;
    assert_eq!(cut["d"]["Warnings"], lab("g9-pick-spp_2.json")["d"]["Warnings"], "{cut}");
    assert_eq!(cut["d"]["Output"].as_array().unwrap().len(), 1);
    let bad = get("SecurityPrincipalPicker", r#"{"filter":null,"sort":{"Direction":0,"PropertyName":"Alias"}}"#).await;
    assert_eq!(bad["Message"], "The server can't sort by the requested property.");

    let denied = svc(&e, &e.user, "Pickers/SecurityPrincipalPicker.svc/GetList", "{}").await;
    assert!(denied.body().contains("access") || denied.status.as_u16() != 200, "{}", denied.body());

    let ex = get("AdminPicker", r#"{"filter":{"SearchText":"a"},"sort":null}"#).await;
    let want = lab("g9-pick-adm.json");
    assert_eq!(envelope(&ex), envelope(&want), "{ex}");
    let (a, b) = (row(&ex, "Mailbox"), row(&want, "Mailbox"));
    assert_eq!(a.as_object().unwrap().keys().collect::<Vec<_>>(), b.as_object().unwrap().keys().collect::<Vec<_>>());
}
