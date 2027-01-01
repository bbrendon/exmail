//! The calls the ECP pages make, run through the real handler against a store with real objects (the systematic check of the
//! 2026-12-23 browser walk): every DDI schema/workflow pair and `.svc` the served pages name must answer without a 500 and without
//! a fault that is not a role or feature refusal. `walk_calls_report` (ignored) prints every call; the other tests pin what was fixed.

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


async fn env() -> Option<Env> {
    let operator = std::path::Path::new(OPERATOR);
    if !operator.join("DDI/MailboxService.xaml").exists() {
        return None;
    }
    // The operator's install itself is the client directory (read only): its pages, schema files and `../../Bin` libraries.
    let dir = tempfile::tempdir().unwrap();
    let ecp = operator.to_path_buf();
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
    Some(e)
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


async fn get(e: &Env, path: &str) -> Resp {
    run(ex_ecp::handle(e.state.clone(), request("GET", path, &[("cookie", &e.admin)], Vec::new()))).await
}

/// The objects of every kind the pages list: a user mailbox, a room, a shared mailbox, a group, a dynamic group, a contact, a mail
/// user, connectors, an accepted domain (the config's), a mobile device (the ActiveSync request of a phone).
async fn populate(e: &Env) {
    use base64::Engine as _;
    use ex_wbxml::{Element, tags::folderhierarchy as fh};
    let lines: &[&[&str]] = &[
        &["New-DistributionGroup", "-Name", "ZZWalkDg", "-Alias", "zzwalkdg"],
        &["New-DynamicDistributionGroup", "-Name", "ZZWalkDyn", "-Alias", "zzwalkdyn", "-RecipientFilter", "Alias -eq 'bob'"],
        &["New-Mailbox", "-Name", "ZZWalkRoom", "-Alias", "zzwalkroom", "-Room"],
        &["New-Mailbox", "-Name", "ZZWalkEquip", "-Alias", "zzwalkequip", "-Equipment"],
        &["New-Mailbox", "-Name", "ZZWalkShared", "-Alias", "zzwalkshared", "-Shared"],
        &["New-MailContact", "-Name", "ZZWalkContact", "-ExternalEmailAddress", "zzwalkcontact@example.org"],
        &["New-MailUser", "-Password", "P@ssw0rd-1x", "-Name", "ZZWalkMu", "-Alias", "zzwalkmu", "-ExternalEmailAddress", "zzwalkmu@example.com"],
        &["New-SendConnector", "-Name", "ZZ walk send", "-Usage", "Custom", "-AddressSpaces", "smtp:zz-walk.test;5", "-DNSRoutingEnabled", "$false", "-SmartHosts", "relay.zz-walk.test", "-Comment", "zz"],
        &["New-AcceptedDomain", "-Name", "ZZ walk domain", "-DomainName", "zz-walk.test"],
        &["New-Mailbox", "-Name", "ZZWalkPfMbx", "-PublicFolder"],
        &["New-PublicFolder", "-Name", "ZZWalkPf"],
        &["New-PublicFolder", "-Name", "ZZWalkPfMail"],
        &["Enable-MailPublicFolder", "\\ZZWalkPfMail"],
        &["New-RemoteDomain", "-Name", "ZZ walk remote", "-DomainName", "zz-walkremote.test"],
    ];
    let env = ex_directory::shell::Env { hostname: HOST.into(), domains: vec!["example.test".into()], hash_password: Box::new(ex_auth::hash_password), nt_hash: Box::new(ex_auth::nt_hash), data_dir: e.state.config.data_dir.clone(), devices: None, inbox_rules: None, dkim: None, certificates: None };
    for line in lines {
        let args: Vec<String> = line.iter().map(|s| (*s).to_owned()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        if let Err(x) = ex_directory::shell::run(&e.state.store, &env, &args, &mut out, &mut err).await {
            println!("SETUP {line:?}: {x}");
        }
    }
    let body = ex_wbxml::encode(&Element::new(fh::FOLDER_SYNC).with(Element::text(fh::SYNC_KEY, "0")));
    let auth = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("bob@example.test:secret"));
    let req = request(
        "POST",
        "/Microsoft-Server-ActiveSync?Cmd=FolderSync&User=bob@example.test&DeviceId=ZZWalkDevice1&DeviceType=iPhone",
        &[("authorization", &auth), ("ms-asprotocolversion", "14.1"), ("content-type", "application/vnd.ms-sync.wbxml")],
        body,
    );
    let _ = run(ex_eas::handle(e.state.clone(), req)).await;
}

/// `schema=X` and `workflow=Y` references and `*.svc` paths of one page's text.
fn refs_of(text: &str, page_dir: &str, ddi: &mut Vec<(String, Option<String>)>, svc: &mut Vec<String>) {
    let lower = text.to_ascii_lowercase();
    let word = |from: usize| text[from..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect::<String>();
    let mut at = 0;
    while let Some(i) = lower[at..].find("schema=") {
        let start = at + i + 7;
        let name = word(start);
        let after = start + name.len();
        let wf = lower[after..].strip_prefix("&workflow=").map(|_| word(after + 10)).filter(|w| !w.is_empty());
        if !name.is_empty() && !ddi.iter().any(|(n, w)| *n == name && *w == wf) {
            ddi.push((name, wf));
        }
        at = start;
    }
    let mut at = 0;
    while let Some(i) = lower[at..].find(".svc") {
        let end = at + i + 4;
        let start = lower[..at + i].rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '~' | '.' | '-'))).map_or(0, |p| p + 1);
        let p = &text[start..end];
        at = end;
        if p.to_ascii_lowercase().contains("ddiservice") {
            continue;
        }
        let abs = if let Some(r) = p.strip_prefix("~/") { format!("/ecp/{r}") } else if p.starts_with('/') { p.to_owned() } else { format!("{page_dir}/{p}") };
        // fold `..`
        let mut parts: Vec<&str> = Vec::new();
        for s in abs.split('/') {
            match s {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                s => parts.push(s),
            }
        }
        let norm = format!("/{}", parts.join("/"));
        if !svc.contains(&norm) {
            svc.push(norm);
        }
    }
}

/// Whether the file has a `<tag ...>` element without a `Name` (the workflow the service runs by default).
fn has_unnamed(xaml: &str, tag: &str) -> bool {
    let mut at = 0;
    while let Some(i) = xaml[at..].find(tag) {
        let start = at + i;
        let end = xaml[start..].find('>').map_or(xaml.len(), |e| start + e);
        if !xaml[start..end].contains(" Name=\"") {
            return true;
        }
        at = end;
    }
    false
}

/// What kind of call a workflow of the schema file is: `Some(true)` list, `Some(false)` object, `None` writes or something else.
fn workflow_kind(xaml: &str, name: &str) -> Option<bool> {
    let needle = format!("Name=\"{name}\"");
    let at = xaml.find(&needle)?;
    let tag_start = xaml[..at].rfind('<')?;
    let tag: String = xaml[tag_start + 1..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
    let end = xaml[at..].find(&format!("</{tag}>")).map_or(xaml.len(), |e| at + e);
    let body = &xaml[at..end];
    match tag.as_str() {
        "GetListWorkflow" => Some(true),
        "GetObjectWorkflow" | "GetObjectForNewWorkflow" => Some(false),
        "Workflow" if body.contains("<GetListCmdlet") => Some(true),
        "Workflow" if body.contains("<GetCmdlet") && !body.contains("<SetCmdlet") && !body.contains("<NewCmdlet") && !body.contains("<RemoveCmdlet") => Some(false),
        _ => None,
    }
}

fn summary(r: &Resp) -> (bool, String) {
    let s = r.status.as_u16();
    if s != 200 {
        let m = r.json_opt().and_then(|v| v["Message"].as_str().map(str::to_owned)).unwrap_or_else(|| r.body().chars().take(160).collect());
        // the role refusal: Exchange answers a cmdlet the caller's roles lack (or exmail lacks) with this fault
        return (!m.contains("You don't have permission to open this page"), format!("{s} {m}"));
    }
    let v = r.json_opt().unwrap_or_default();
    let errs: Vec<String> = v["d"]["ErrorRecords"].as_array().map(|a| a.iter().map(|e| e["Message"].as_str().unwrap_or("?").chars().take(140).collect()).collect()).unwrap_or_default();
    if errs.is_empty() {
        return (false, format!("ok rows={}", v["d"]["Output"].as_array().map_or(0, Vec::len)));
    }
    let m = errs.join(" | ");
    // a role or feature refusal is the answer Exchange gives when the cmdlet is not for this deployment
    let refusal = ["is not recognized as", "not assigned to", "isn't available", "not authorized", "Access is denied", "doesn't have a role"].iter().any(|p| m.contains(p));
    (!refusal, format!("200 fault: {m}"))
}

impl Resp {
    fn json_opt(&self) -> Option<serde_json::Value> {
        serde_json::from_slice(&self.bytes).ok()
    }
}

/// Every call the served pages name, run once with the identities of the schema's own list. Returns `(call, bad, summary)` lines.
async fn walk_calls(e: &Env) -> Vec<(String, bool, String)> {
    let operator = std::path::Path::new(OPERATOR);
    let mut pages = Vec::new();
    let mut stack = vec![operator.to_path_buf()];
    while let Some(d) = stack.pop() {
        for f in std::fs::read_dir(&d).unwrap().flatten() {
            let p = f.path();
            let name = f.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if !matches!(name.as_str(), "DDI" | "bin" | "Themes" | "App_Themes" | "scripts" | "fonts") {
                    stack.push(p);
                }
            } else if name.ends_with(".aspx") || name.ends_with(".slab") || name.ends_with(".ascx") {
                pages.push(p);
            }
        }
    }
    pages.sort();
    let mut ddi_refs: Vec<(String, Option<String>)> = Vec::new();
    let mut svc_refs: Vec<String> = Vec::new();
    for p in &pages {
        let rel = p.strip_prefix(operator).unwrap().to_string_lossy().replace('\\', "/");
        if !rel.ends_with(".ascx") && get(e, &format!("/ecp/{rel}?showhelp=false")).await.status != StatusCode::OK {
            continue;
        }
        let dir = format!("/ecp/{}", rel.rsplit_once('/').map_or("", |(d, _)| d));
        let mut text = String::from_utf8_lossy(&std::fs::read(p).unwrap()).into_owned();
        // the master page's controls are part of the page
        if let Some(i) = text.find("MasterPageFile=\"") {
            let m: String = text[i + 16..].chars().take_while(|c| *c != '"').collect();
            let m = m.trim_start_matches("~/").to_owned();
            let path = if text[i + 16..].starts_with("~/") { operator.join(&m) } else { p.parent().unwrap().join(&m) };
            if let Ok(b) = std::fs::read(&path) {
                text.push_str(&String::from_utf8_lossy(&b));
            }
        }
        let (mut d, mut sv) = (Vec::new(), Vec::new());
        refs_of(&text, dir.trim_end_matches('/'), &mut d, &mut sv);
        // `WorkflowName="X"` names a workflow of the page's schema
        let lower = text.to_ascii_lowercase();
        let mut at = 0;
        while let Some(i) = lower[at..].find("workflowname=\"") {
            let start = at + i + 14;
            let w: String = text[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            at = start;
            let schemas: Vec<String> = d.iter().map(|(s, _)| s.clone()).collect();
            for s in schemas {
                if !w.is_empty() && !d.iter().any(|(n, x)| *n == s && x.as_deref() == Some(w.as_str())) {
                    d.push((s, Some(w.clone())));
                }
            }
        }
        for x in d {
            if !ddi_refs.contains(&x) {
                ddi_refs.push(x);
            }
        }
        for x in sv {
            if !svc_refs.contains(&x) {
                svc_refs.push(x);
            }
        }
    }
    let mut out = Vec::new();
    let mut schemas: Vec<String> = ddi_refs.iter().map(|(s, _)| s.clone()).collect();
    schemas.sort();
    schemas.dedup();
    let list_body = r#"{"filter":{"Parameters":{"__type":"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel"}},"sort":null}"#;
    for s in &schemas {
        // the receive connector list is always filtered by a server and role, as the page's view selector does
        let list_body = if s == "ReceiveConnectors" { r#"{"filter":{"Parameters":{"SelectedView":"mail.example.test,Mixed"}},"sort":null}"# } else { list_body };
        let Ok(xaml) = std::fs::read_to_string(operator.join(format!("DDI/{s}.xaml"))) else {
            out.push((s.clone(), true, "no schema file".to_owned()));
            continue;
        };
        let mut wfs: Vec<Option<String>> = Vec::new();
        for (_, w) in ddi_refs.iter().filter(|(n, _)| n == s) {
            let w = w.clone().or_else(|| Some("GetList".to_owned()));
            if !wfs.contains(&w) {
                wfs.push(w);
            }
        }
        // the default workflows (a workflow element without a name) and the details pane's
        for d in ["GetList", "GetObject", "GetObjectForNew"] {
            if has_unnamed(&xaml, &format!("<{d}Workflow")) {
                let w = Some(d.to_owned());
                if !wfs.contains(&w) {
                    wfs.push(w);
                }
            }
        }
        if xaml.contains("Name=\"GetForSDO\"") && !wfs.contains(&Some("GetForSDO".to_owned())) {
            wfs.push(Some("GetForSDO".to_owned()));
        }
        // the identities of the schema's own list
        let r = ddi(e, &e.admin, "GetList", &format!("schema={s}"), list_body).await;
        let ids: Vec<serde_json::Value> = r.json_opt().and_then(|v| v["d"]["Output"].as_array().map(|a| a.iter().filter_map(|o| o.get("Identity").filter(|i| i.is_object()).cloned()).take(4).collect())).unwrap_or_default();
        for wf in wfs {
            let name = wf.clone().unwrap_or_else(|| "GetList".to_owned());
            let kind = match name.as_str() {
                "GetList" if has_unnamed(&xaml, "<GetListWorkflow") => Some(true),
                "GetList" => workflow_kind(&xaml, "GetList"),
                "GetObject" | "GetObjectForNew" if has_unnamed(&xaml, &format!("<{name}Workflow")) => Some(false),
                _ => workflow_kind(&xaml, &name),
            };
            let q = match &wf {
                Some(w) if w != "GetList" && w != "GetObject" => format!("schema={s}&workflow={w}"),
                _ => format!("schema={s}"),
            };
            match kind {
                Some(true) => {
                    let r = ddi(e, &e.admin, "GetList", &q, list_body).await;
                    let (bad, m) = summary(&r);
                    out.push((format!("GetList?{q}"), bad, m));
                }
                Some(false) => {
                    let method = if name == "GetObjectForNew" { "GetObjectForNew" } else { "GetObject" };
                    if ids.is_empty() && method == "GetObject" {
                        out.push((format!("GetObject?{q}"), false, "skipped: the schema's list has no object".to_owned()));
                        continue;
                    }
                    let bodies: Vec<String> = if method == "GetObjectForNew" { vec![r#"{"identity":null}"#.to_owned()] } else { ids.iter().map(|i| format!("{{\"identity\":{i}}}")).collect() };
                    for b in bodies {
                        let r = ddi(e, &e.admin, method, &q, &b).await;
                        let (bad, m) = summary(&r);
                        out.push((format!("{method}?{q} {}", ids.iter().position(|i| format!("{{\"identity\":{i}}}") == b).map_or(String::new(), |n| format!("#{n}"))), bad, m));
                    }
                }
                None => {}
            }
        }
    }
    for s in &svc_refs {
        let c = canary(e, &e.admin).await;
        let all = format!("{}; msExchEcpCanary={c}", e.admin);
        let path = format!("{s}/GetList?msExchEcpCanary={c}");
        let r = run(ex_ecp::handle(e.state.clone(), request("POST", &path, &[("content-type", JSON), ("cookie", &all)], list_body.as_bytes().to_vec()))).await;
        let m = if r.status.as_u16() == 200 {
            let v = r.json_opt().unwrap_or_default();
            format!("ok rows={}", v["d"]["Output"].as_array().map_or(0, Vec::len))
        } else {
            format!("{} {}", r.status.as_u16(), r.body().chars().take(200).collect::<String>())
        };
        out.push((format!("POST {s}/GetList"), r.status.as_u16() >= 500 && !m.contains("You don't have permission to open this page"), m));
    }
    out
}

/// Prints every call of the served pages with its answer. `cargo nextest run -p ex-ecp --test walk_calls walk_calls_report --run-ignored all --no-capture`
/// The UPN suffix of the edited object is a process wide static (as in Exchange): the tests that set it take turns.
static UPN_SUFFIX: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
#[ignore = "exploration: runs every call of every served page"]
async fn walk_calls_report() {
    let Some(e) = env().await else { return };
    populate(&e).await;
    for (call, bad, m) in walk_calls(&e).await {
        println!("{} {call}: {m}", if bad { "BAD" } else { "ok " });
    }
}

fn capture(name: &str) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(format!("/srv/exchange/analysis/raw/ecp-captures/{name}")).ok()?).ok()
}

/// The first output object of an answer without the values that legitimately differ between the two servers.
fn first_output(v: &serde_json::Value, drop: &[&str]) -> serde_json::Map<String, serde_json::Value> {
    let mut o = v["d"]["Output"][0].as_object().cloned().unwrap_or_default();
    for k in drop {
        o.remove(*k);
    }
    o
}

/// `GetUPNDomainSuffixForEdit` (the Edit mailbox dialog's UPN list) and the public folder pages against the lab's answers of 2026-12-23
/// (`PublicFoldersService`: the folder `ZZwalkEpf`, created and removed again). Differences that remain: the identity and entry id (a
/// different database), the content mailbox (exmail has none), the change time (exmail keeps none for a folder).
#[tokio::test]
async fn upn_suffix_list_and_public_folder_pages_equal_the_lab() {
    let _alone = UPN_SUFFIX.lock().await;
    let Some(e) = env().await else { return };
    let (Some(lab_upn), Some(lab_list), Some(lab_new), Some(lab_general), Some(lab_sdo)) = (capture("dd-E-upn-edit.json"), capture("dd-E-pf-list.json"), capture("dd-E-pf-new.json"), capture("dd-E-pf-general.json"), capture("dd-E-pf-sdo.json")) else { return };
    cmdlet(&e, &["New-PublicFolder", "-Name", "ZZwalkEpf"]).await;
    // The suffix list: the forest's suffix, then nothing the object being edited adds (no object was read yet).
    let r = ddi(&e, &e.admin, "GetList", "schema=MailboxService&workflow=GetUPNDomainSuffixForEdit", r#"{"filter":{"Parameters":{}},"sort":{"Direction":0,"PropertyName":"UPNDomainName"}}"#).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    let mut mine = r.json_opt().unwrap();
    assert_eq!(mine["d"]["Output"][0]["UPNDomainName"], "example.test");
    mine["d"]["Output"][0]["UPNDomainName"] = lab_upn["d"]["Output"][0]["UPNDomainName"].clone();
    assert_eq!(mine["d"]["Output"], lab_upn["d"]["Output"]);
    assert_eq!(mine["d"]["Cmdlets"], lab_upn["d"]["Cmdlets"]);
    // The folder list.
    let r = ddi(&e, &e.admin, "GetList", "schema=PublicFoldersService", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    let mine = r.json_opt().unwrap();
    let drop = ["Identity", "EntryId", "ContentMailboxName"];
    assert_eq!(first_output(&mine, &drop), first_output(&lab_list, &drop), "{}", r.body());
    let id = mine["d"]["Output"][0]["Identity"].clone();
    assert_eq!(id["RawIdentity"], mine["d"]["Output"][0]["EntryId"]);
    // The New dialog.
    let r = ddi(&e, &e.admin, "GetObjectForNew", "schema=PublicFoldersService", r#"{"identity":null}"#).await;
    assert_eq!(r.json_opt().unwrap()["d"]["Output"], lab_new["d"]["Output"], "{}", r.body());
    // The edit and details panes.
    let body = format!("{{\"identity\":{id}}}");
    let drop = ["Identity", "EntryId", "LastModificationTime", "ContentMailboxName", "EmailAddressPolicyEnabled"];
    for (wf, lab) in [("General", &lab_general), ("GetSDOViewPublicFolderDetails", &lab_sdo)] {
        let r = ddi(&e, &e.admin, "GetObject", &format!("schema=PublicFoldersService&workflow={wf}"), &body).await;
        assert_eq!(r.status.as_u16(), 200, "{wf}: {}", r.body());
        let v = r.json_opt().unwrap();
        assert_eq!(first_output(&v, &drop), first_output(lab, &drop), "{wf}");
        assert_eq!(v["d"]["Cmdlets"], lab["d"]["Cmdlets"], "{wf}");
    }
    the_suffix_of_the_edited_mailbox_leads_the_suffix_list(&e).await;
}

/// The object being edited gives the suffix list its first entry (`GetEmailAddressesAndSetUpnSuffix` remembers the UPN suffix in a
/// static field of `MailboxPropertiesHelper`, `GetMailboxUpnSuffixPostAction` adds it when the forest's list lacks it).
/// (Run at the end of the test above: the suffix is a process wide static, as in Exchange.)
async fn the_suffix_of_the_edited_mailbox_leads_the_suffix_list(e: &Env) {
    cmdlet(e, &["Set-User", "bob@example.test", "-UserPrincipalName", "bob@zz-upn-suffix.test"]).await;
    let r = ddi(e, &e.admin, "GetList", "schema=MailboxService", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    let list = r.json_opt().unwrap();
    let id = list["d"]["Output"].as_array().unwrap().iter().find(|o| o["PrimarySmtpAddress"] == "bob@example.test").unwrap()["Identity"].clone();
    let r = ddi(e, &e.admin, "GetObject", "schema=MailboxService&workflow=UserAndMailbox", &format!("{{\"identity\":{id}}}")).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    let r = ddi(e, &e.admin, "GetList", "schema=MailboxService&workflow=GetUPNDomainSuffixForEdit", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    let out: Vec<String> = r.json_opt().unwrap()["d"]["Output"].as_array().unwrap().iter().map(|o| o["UPNDomainName"].as_str().unwrap().to_owned()).collect();
    assert_eq!(out, ["zz-upn-suffix.test", "example.test"], "{}", r.body());
    // The list that the New dialog uses is not changed by it.
    let r = ddi(e, &e.admin, "GetList", "schema=MailboxService&workflow=GetUPNDomainSuffix", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    assert_eq!(r.json_opt().unwrap()["d"]["Output"].as_array().map(Vec::len), Some(1));
}

/// Every call the served pages name answers without a 500 and without a fault that is not a role refusal, except the calls of the
/// schemas below, which are open (`analysis/114-ecp-walk-pages-trace.md`, slice ecpwalkE):
/// - features exmail does not have and whose code-behind runs before the cmdlet (`PreAction`, `ProviderActivity`, `NewDefaultObject`):
///   AuditingLog, MessageTrace, Quarantine, DiscoverySearch, ReviewPolicy and the New dialogs of Antimalware, OrganizationRelationship,
///   SharingPolicy, SpamContentFilter, TeamMailboxProperties, UnifiedGroups;
/// - the delegation tab of a mail enabled public folder (`Get-ADPermission` does not find a mail public folder);
/// - what the harness cannot ask like the page: DisconnectedMailbox (the page's server filter), MailUserService (a mail contact of the
///   list is not a mail user), the mail flow and delegation tabs of a folder that is not mail enabled;
/// - schemas the operator's install has no file for (BulkEditMailbox, DKIM, PowershellVirtualDirectory).
#[tokio::test]
async fn the_calls_of_the_served_pages_have_no_unexpected_fault() {
    let _alone = UPN_SUFFIX.lock().await;
    const OPEN: &[&str] = &[
        "Antimalware", "AuditingLog", "BulkEditMailbox", "DKIM", "DisconnectedMailbox", "DiscoverySearch", "MailUserService", "MessageTrace",
        "OrganizationRelationship", "PowershellVirtualDirectory", "Quarantine", "ReviewPolicy", "SharingPolicy", "SpamContentFilter",
        "TeamMailboxProperties", "UnifiedGroups", "PublicFoldersService&workflow=Delegation",
    ];
    let Some(e) = env().await else { return };
    populate(&e).await;
    let calls = walk_calls(&e).await;
    assert!(calls.len() > 200, "the walk found only {} calls", calls.len());
    let bad: Vec<String> = calls.iter().filter(|(c, bad, _)| *bad && !OPEN.iter().any(|o| c.contains(&format!("schema={o}")) || c == o)).map(|(c, _, m)| format!("{c}: {m}")).collect();
    assert!(bad.is_empty(), "{bad:#?}");
}

/// A cmdlet activity whose `PostAction` is not ported loads as the cmdlet (Exchange runs the code behind after the cmdlet): a cmdlet exmail
/// lacks answers with the role refusal, not with "not supported" (found by `walk_calls_report`: ActionCenter, Antimalware, ClientExtension ...).
#[tokio::test]
async fn an_unported_post_action_does_not_hide_the_role_refusal() {
    let Some(e) = env().await else { return };
    for schema in ["ActionCenter", "Antimalware", "ClientExtension"] {
        let r = ddi(&e, &e.admin, "GetList", &format!("schema={schema}"), r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
        assert!(r.body().contains("CmdletAccessDeniedException") && r.body().contains("You don't have permission to open this page"), "{schema}: {}", r.body());
    }
}

/// `SetObject` of the Edit Mailbox dialog with cleared values (browser walk 4: clearing the City answered "Cannot bind argument to parameter
/// 'City' because it is an empty string.").
#[tokio::test]
async fn clearing_the_text_fields_of_edit_mailbox_works_like_the_lab() {
    let Some(e) = env().await else { return };
    let id = r#"{"__type":"Identity:ECP","DisplayName":"Bob","RawIdentity":"bob@example.test"}"#;
    let t = r#""__type":"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel""#;
    let set = |props: String| {
        let body = format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{{t},{props}}}}}}}");
        let e = &e;
        async move { ddi(e, &e.admin, "SetObject", "schema=MailboxService", &body).await }
    };
    let read = || async {
        let r = ddi(&e, &e.admin, "GetObject", "schema=MailboxService&workflow=UserAndMailbox", &format!("{{\"identity\":{id},\"properties\":null}}")).await;
        assert_eq!(r.status.as_u16(), 200, "{}", r.body());
        r.json_opt().unwrap()["d"]["Output"][0].clone()
    };
    let texts = ["City", "Phone", "Notes", "Department", "StreetAddress", "Title", "HomePhone", "MobilePhone", "Fax", "Office", "Company", "PostalCode", "StateOrProvince", "WebPage", "CustomAttribute1", "CustomAttribute15"];
    let fill: Vec<String> = texts.iter().map(|n| format!("\"{n}\":\"zz {n}\"")).collect();
    let r = set(fill.join(",")).await;
    let v = r.json_opt().unwrap();
    assert_eq!(v["d"]["ErrorRecords"].as_array().map(Vec::len), Some(0), "{}", r.body());
    let o = read().await;
    for n in texts {
        assert_eq!(o[n], format!("zz {n}"), "{n}: {o}");
    }
    // Every property alone, as the dialog saves one changed field.
    for n in texts {
        let r = set(format!("\"{n}\":\"\"")).await;
        let v = r.json_opt().unwrap();
        assert_eq!(v["d"]["ErrorRecords"].as_array().map(Vec::len), Some(0), "{n}: {}", r.body());
        assert_eq!(read().await[n], "", "{n} not cleared");
    }
    // The drop-down: `null` clears the country, the empty text is the lab's conversion error (a record, status 200).
    assert_eq!(set(r#""CountryOrRegion":"US""#.into()).await.json_opt().unwrap()["d"]["ErrorRecords"].as_array().map(Vec::len), Some(0));
    assert_eq!(read().await["CountryOrRegion"], "US");
    let r = set(r#""CountryOrRegion":"""#.into()).await;
    assert_eq!(r.json_opt().unwrap()["d"]["ErrorRecords"][0]["Message"], "Value cannot be null.\r\nParameter name: name", "{}", r.body());
    let r = set(r#""CountryOrRegion":null"#.into()).await;
    assert_eq!(r.json_opt().unwrap()["d"]["ErrorRecords"].as_array().map(Vec::len), Some(0), "{}", r.body());
    assert_eq!(read().await["CountryOrRegion"], "");
}

/// The other Edit dialogs: every text property set and then cleared with `""` (and the multi-valued ones with `[]`) answers no error record,
/// and the cmdlets run are the lab's (svc session of 2026-12-23: `UniversalGroups`, `MailContact`, `DynamicDistributionGroup`,
/// `ResourceMailboxService`, `MailboxService`; the lab answered an empty `ErrorRecords` for every call below).
#[tokio::test]
async fn clearing_the_fields_of_the_other_edit_dialogs_works_like_the_lab() {
    let Some(e) = env().await else { return };
    populate(&e).await;
    let t = r#""__type":"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel""#;
    // `AcceptMessagesOnlyFromSendersOrMembers` of Set-Mailbox and `MailboxPropertiesHelper.ArrayToMvp` (`ArchiveName`) are features exmail
    // lacks: not part of this check (see analysis/114, ecpwalkF). `MailTip` is the `-MailTip` of Set-Mailbox/-DistributionGroup/-MailContact/-MailUser.
    let person = ["City", "Company", "Department", "Office", "Phone", "PostalCode", "StreetAddress", "StateOrProvince", "CustomAttribute1"];
    let cases: &[(&str, &str, &[&str], &[&str])] = &[
        ("UniversalGroups", "ZZWalkDg", &["Notes", "MailTip"], &["GrantSendOnBehalfTo", "AcceptMessagesOnlyFromSendersOrMembers", "ModeratedBy", "BypassModerationFromSendersOrMembers"]),
        ("MailContact", "ZZWalkContact", &["City", "Company", "Department", "Office", "Phone", "Title", "FirstName", "LastName", "PostalCode", "StreetAddress", "StateOrProvince", "CustomAttribute1", "MailTip"], &[]),
        ("DynamicDistributionGroup", "ZZWalkDyn", &["Notes", "MailTip"], &[]),
        ("ResourceMailboxService", "ZZWalkRoom", &[&person[..], &["Notes"]].concat(), &[]),
        ("MailUserService", "ZZWalkMu", &[&person[..], &["Notes", "Title", "MailTip"]].concat(), &[]),
        ("MailboxService", "bob@example.test", &["CustomAttribute2", "MailTip"], &["GrantSendOnBehalfTo"]),
    ];
    let mut bad = Vec::new();
    for (schema, name, texts, multis) in cases {
        let id = format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":\"{name}\",\"RawIdentity\":\"{name}\"}}");
        let mut calls: Vec<String> = Vec::new();
        for p in *texts {
            calls.push(format!("\"{p}\":\"zz v\""));
            calls.push(format!("\"{p}\":\"\""));
        }
        calls.extend(multis.iter().map(|p| format!("\"{p}\":[]")));
        for props in calls {
            let body = format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{{t},{props}}}}}}}");
            let r = ddi(&e, &e.admin, "SetObject", &format!("schema={schema}"), &body).await;
            let v = r.json_opt().unwrap_or_default();
            let n = v["d"]["ErrorRecords"].as_array().map(Vec::len);
            if r.status.as_u16() != 200 || n != Some(0) {
                bad.push(format!("{schema} {props}: {}", &r.body()[..r.body().len().min(300)]));
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// The MailTip section of the Edit dialogs saves and loads: the text the dialog posts is stored as the default tip (`Set-MailContact -MailTip`,
/// html as the lab stores it, analysis/live/ecp/bodies/g8d-set-get.json), `GetObject` answers it, an empty text clears it.
#[tokio::test]
async fn the_mailtip_section_sets_loads_and_clears_through_the_dialogs() {
    let Some(e) = env().await else { return };
    populate(&e).await;
    let t = r#""__type":"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel""#;
    for (schema, name) in [("MailContact", "ZZWalkContact"), ("UniversalGroups", "ZZWalkDg"), ("MailboxService", "bob@example.test"), ("MailUserService", "ZZWalkMu")] {
        let id = format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":\"{name}\",\"RawIdentity\":\"{name}\"}}");
        let set = |tip: &str| format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{{t},\"MailTip\":\"{tip}\"}}}}}}");
        let r = ddi(&e, &e.admin, "SetObject", &format!("schema={schema}"), &set("ZZ test mail tip")).await;
        assert_eq!(r.json_opt().unwrap()["d"]["ErrorRecords"].as_array().map(Vec::len), Some(0), "{schema}: {}", r.body());
        let q = if schema == "MailboxService" { "schema=MailboxService&workflow=UserAndMailbox".to_owned() } else { format!("schema={schema}") };
        let get = ddi(&e, &e.admin, "GetObject", &q, &format!("{{\"identity\":{id}}}")).await;
        assert!(get.body().contains("ZZ test mail tip"), "{schema}: {}", get.body());
        // Over the length limit the save fails with the lab's text.
        let long = "a".repeat(176);
        let r = ddi(&e, &e.admin, "SetObject", &format!("schema={schema}"), &set(&long)).await;
        assert!(r.body().contains("A MailTip can't exceed 175 displayed characters."), "{schema}: {}", r.body());
        let r = ddi(&e, &e.admin, "SetObject", &format!("schema={schema}"), &set("")).await;
        assert_eq!(r.json_opt().unwrap()["d"]["ErrorRecords"].as_array().map(Vec::len), Some(0), "{schema}: {}", r.body());
        let get = ddi(&e, &e.admin, "GetObject", &q, &format!("{{\"identity\":{id}}}")).await;
        assert!(!get.body().contains("ZZ test mail tip"), "{schema}: {}", get.body());
    }
}
