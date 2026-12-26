//! `js.axd` and the managed resource reader (plan slice 5, `analysis/102-ecp-resources-trace.md`).
//!
//! The synthetic assemblies are generated here (no Microsoft bytes). The tests against the operator's real files read
//! `exchange-install` (or `EXMAIL_ECP_DIR`) and the lab captures in `analysis/raw/ecp-captures`; they are skipped when
//! either is missing.

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, StatusCode, header},
};
use ex_core::Config;
use ex_ecp::resources::{Assembly, ResourceSet, Resources};
use ex_http::AppState;
use ex_store::Store;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const HOST: &str = "mail.example.test";
const CP: &str = "Microsoft.Exchange.Management.ControlPanel";

// ----- generators for a minimal managed assembly and `.resources` file

fn seven(out: &mut Vec<u8>, mut v: usize) {
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            break;
        }
        out.push(b | 0x80);
    }
}

/// `System.Resources.ResourceWriter` output for string values (the entries stay in the given order).
fn resources_file(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut o = Vec::new();
    o.extend(0xBEEF_CACEu32.to_le_bytes());
    o.extend(1u32.to_le_bytes());
    o.extend(4u32.to_le_bytes());
    o.extend([1, b'X', 1, b'X']);
    o.extend(2u32.to_le_bytes());
    o.extend((entries.len() as u32).to_le_bytes());
    o.extend(0u32.to_le_bytes());
    while !o.len().is_multiple_of(8) {
        o.push(b'P');
    }
    for _ in entries {
        o.extend(0u32.to_le_bytes());
    }
    let (mut names, mut data, mut pos) = (Vec::new(), Vec::new(), Vec::new());
    for (k, v) in entries {
        pos.push(names.len() as u32);
        let units: Vec<u8> = k.encode_utf16().flat_map(u16::to_le_bytes).collect();
        seven(&mut names, units.len());
        names.extend(units);
        names.extend((data.len() as u32).to_le_bytes());
        data.push(1);
        seven(&mut data, v.len());
        data.extend(v.as_bytes());
    }
    for p in &pos {
        o.extend(p.to_le_bytes());
    }
    o.extend(((o.len() + 4 + names.len()) as u32).to_le_bytes());
    o.extend(names);
    o.extend(data);
    o
}

/// ECMA-335 II.23.2 compressed unsigned integer (blob lengths).
fn compressed(out: &mut Vec<u8>, v: usize) {
    if v < 0x80 {
        out.push(v as u8);
    } else {
        out.extend((0x8000 | v as u16).to_be_bytes());
    }
}

fn pad4(v: &mut Vec<u8>) {
    while !v.len().is_multiple_of(4) {
        v.push(0);
    }
}

/// A PE32 file with CLI metadata: the given embedded resources and, optionally, `[assembly: ScriptResource(a, b, c)]`.
fn assembly(resources: &[(&str, Vec<u8>)], script: Option<(&str, &str, &str)>) -> Vec<u8> {
    let mut strings = vec![0u8];
    let mut add = |s: &str| {
        let i = strings.len() as u16;
        strings.extend(s.as_bytes());
        strings.push(0);
        i
    };
    let mut blob = vec![0u8];
    let mut tables = Vec::new();
    let mut valid = 0u64;
    let mut rows = Vec::new();
    // Tables in id order: TypeRef 1, MemberRef 0x0A, CustomAttribute 0x0C, Assembly 0x20, ManifestResource 0x28.
    if let Some((a, b, c)) = script {
        valid |= 1 << 0x01 | 1 << 0x0A | 1 << 0x0C;
        rows.extend([1u32, 1, 1]);
        // TypeRef: ResolutionScope, Name, Namespace.
        tables.extend(0u16.to_le_bytes());
        tables.extend(add("ScriptResourceAttribute").to_le_bytes());
        tables.extend(add("System.Web.UI").to_le_bytes());
        // MemberRef: Class (TypeRef 1), Name, Signature.
        tables.extend(((1u16 << 3) | 1).to_le_bytes());
        tables.extend(add(".ctor").to_le_bytes());
        tables.extend(0u16.to_le_bytes());
        // CustomAttribute: Parent (Assembly 1), Type (MemberRef 1), Value.
        tables.extend(((1u16 << 5) | 14).to_le_bytes());
        tables.extend(((1u16 << 3) | 3).to_le_bytes());
        let mut v = vec![1, 0];
        for s in [a, b, c] {
            compressed(&mut v, s.len());
            v.extend(s.as_bytes());
        }
        v.extend([0, 0]);
        tables.extend((blob.len() as u16).to_le_bytes());
        compressed(&mut blob, v.len());
        blob.extend(v);
    }
    valid |= 1 << 0x20;
    rows.push(1);
    tables.extend(0u32.to_le_bytes());
    tables.extend([0u8; 8]);
    tables.extend(0u32.to_le_bytes());
    tables.extend(0u16.to_le_bytes());
    tables.extend(add("Synthetic").to_le_bytes());
    tables.extend(0u16.to_le_bytes());
    let mut res_area = Vec::new();
    if !resources.is_empty() {
        valid |= 1 << 0x28;
        rows.push(resources.len() as u32);
        for (name, bytes) in resources {
            tables.extend((res_area.len() as u32).to_le_bytes());
            tables.extend(1u32.to_le_bytes());
            tables.extend(add(name).to_le_bytes());
            tables.extend(0u16.to_le_bytes());
            res_area.extend((bytes.len() as u32).to_le_bytes());
            res_area.extend(bytes);
            pad4(&mut res_area);
        }
    }
    let mut tstream = vec![0, 0, 0, 0, 2, 0, 0, 1];
    tstream.extend(valid.to_le_bytes());
    tstream.extend(0u64.to_le_bytes());
    for r in rows {
        tstream.extend(r.to_le_bytes());
    }
    tstream.extend(tables);
    pad4(&mut tstream);
    pad4(&mut strings);
    pad4(&mut blob);
    // Metadata root.
    let mut md = Vec::new();
    md.extend(0x424A_5342u32.to_le_bytes());
    md.extend([1, 0, 1, 0]);
    md.extend(0u32.to_le_bytes());
    md.extend(12u32.to_le_bytes());
    md.extend(b"v4.0.30319\0\0");
    md.extend([0, 0, 3, 0]);
    let hdr = |name: &[u8]| 8 + (name.len() + 1).div_ceil(4) * 4;
    let names: [&[u8]; 3] = [b"#~", b"#Strings", b"#Blob"];
    let mut off = md.len() + names.iter().map(|n| hdr(n)).sum::<usize>();
    for (n, s) in names.iter().zip([&tstream, &strings, &blob]) {
        md.extend((off as u32).to_le_bytes());
        md.extend((s.len() as u32).to_le_bytes());
        md.extend(*n);
        md.push(0);
        pad4(&mut md);
        off += s.len();
    }
    md.extend(&tstream);
    md.extend(&strings);
    md.extend(&blob);
    // Section: CLI header, resources, metadata.
    let va = 0x2000u32;
    let res_rva = va + 72;
    let md_rva = res_rva + res_area.len() as u32;
    let mut cli = vec![0u8; 72];
    cli[0..4].copy_from_slice(&72u32.to_le_bytes());
    cli[8..12].copy_from_slice(&md_rva.to_le_bytes());
    cli[12..16].copy_from_slice(&(md.len() as u32).to_le_bytes());
    cli[24..28].copy_from_slice(&res_rva.to_le_bytes());
    cli[28..32].copy_from_slice(&(res_area.len() as u32).to_le_bytes());
    let mut section = cli;
    section.extend(&res_area);
    section.extend(&md);
    let mut f = vec![0u8; 0x200];
    f[0..2].copy_from_slice(b"MZ");
    f[0x3c] = 0x80;
    f[0x80..0x84].copy_from_slice(b"PE\0\0");
    f[0x84 + 2..0x84 + 4].copy_from_slice(&1u16.to_le_bytes());
    f[0x84 + 16..0x84 + 18].copy_from_slice(&224u16.to_le_bytes());
    let opt = 0x98;
    f[opt..opt + 2].copy_from_slice(&0x10bu16.to_le_bytes());
    f[opt + 96 + 14 * 8..opt + 96 + 14 * 8 + 4].copy_from_slice(&va.to_le_bytes());
    let sh = opt + 224;
    f[sh + 8..sh + 12].copy_from_slice(&(section.len() as u32).to_le_bytes());
    f[sh + 12..sh + 16].copy_from_slice(&va.to_le_bytes());
    f[sh + 16..sh + 20].copy_from_slice(&(section.len() as u32).to_le_bytes());
    f[sh + 20..sh + 24].copy_from_slice(&0x200u32.to_le_bytes());
    f.extend(section);
    f
}

// ----- the operator folder

const SKIN: &str = r#"<%-- comment --%>
<ajaxToolkit:ToolkitScriptManager runat="server" CombineScriptsHandlerUrl="js.axd" SkinID="Default">
<ScriptsBuckets>
<ajaxToolkit:CombinableScripts Alias="jQuery">
 <Scripts><ajaxToolkit:ScriptEntry Assembly="Microsoft.Exchange.Management.ControlPanel, Version=15.0.0.0" Name="jQuery.js" /></Scripts>
</ajaxToolkit:CombinableScripts>
<ajaxToolkit:CombinableScripts Alias="Common" DependsOn="jQuery">
 <Scripts><ajaxToolkit:ScriptEntry Assembly="Microsoft.Exchange.Management.ControlPanel, Version=15.0.0.0" Name="Microsoft.Exchange.Management.ControlPanel.Client.Common.js" /></Scripts>
</ajaxToolkit:CombinableScripts>
</ScriptsBuckets></ajaxToolkit:ToolkitScriptManager>"#;

const CLIENT_BASE: &str = "Microsoft.Exchange.Management.ControlPanel.ClientStrings";

fn write_client(ecp: &Path) {
    std::fs::create_dir_all(ecp.join("App_Themes/Default")).unwrap();
    std::fs::create_dir_all(ecp.join("bin/de")).unwrap();
    std::fs::create_dir_all(ecp.join("bin/pt-pt")).unwrap();
    std::fs::write(ecp.join("App_Themes/Default/Fixed.skin"), SKIN).unwrap();
    let inv = resources_file(&[("Zeta", "z <'\" \\"), ("Alpha", "a\r\nb"), ("OnlyInvariant", "inv"), ("Uml", "\u{e4}")]);
    let main = assembly(
        &[(&format!("{CLIENT_BASE}.resources"), inv), (&format!("{CP}.Strings.resources"), resources_file(&[("Hello", "Hello")]))],
        Some((&format!("{CP}.Client.Common.js"), &format!("{CLIENT_BASE}.resources"), "ImportedStrings")),
    );
    std::fs::write(ecp.join(format!("bin/{CP}.dll")), main).unwrap();
    let de = assembly(&[(&format!("{CLIENT_BASE}.de.resources"), resources_file(&[("Zeta", "Zeta-de"), ("Alpha", "Alpha-de"), ("Uml", "\u{fc}")])), (&format!("{CP}.Strings.de.resources"), resources_file(&[("Hello", "Hallo")]))], None);
    std::fs::write(ecp.join(format!("bin/de/{CP}.resources.dll")), de).unwrap();
    let pt = assembly(&[(&format!("{CLIENT_BASE}.pt-PT.resources"), resources_file(&[("Alpha", "Alpha-pt")]))], None);
    std::fs::write(ecp.join(format!("bin/pt-pt/{CP}.resources.dll")), pt).unwrap();
}

struct Env {
    state: AppState,
    _dir: tempfile::TempDir,
    cookies: String,
    ecp: PathBuf,
}

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
}

impl Resp {
    fn h(&self, n: &str) -> &str {
        self.headers.get(n).and_then(|v| v.to_str().ok()).unwrap_or("")
    }
    fn body(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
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

async fn env_with(client: impl FnOnce(&Path)) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let ecp = dir.path().join("ecp");
    std::fs::create_dir_all(ecp.join("Current/scripts")).unwrap();
    client(&ecp);
    let config = Config::from_toml(&format!("hostname = \"{HOST}\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n[ecp]\nclient_dir = {:?}\n", dir.path(), ecp)).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    store.create_account("alice@example.test", "Alice", Some(&ex_auth::hash_password("secret"))).await.unwrap();
    let state = AppState { config: Arc::new(config), store, tls: None };
    let body = "destination=%2Fecp%2F&flags=4&username=alice%40example.test&password=secret&forcedownlevel=0";
    let r = run(ex_owa::handle(state.clone(), request("POST", "/owa/auth.owa", &[("content-type", "application/x-www-form-urlencoded")], body.as_bytes().to_vec()))).await;
    assert_eq!(r.status, StatusCode::FOUND);
    let cookies = r.headers.get_all(header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok()).filter_map(|c| c.split(';').next()).filter(|c| !c.ends_with('=')).collect::<Vec<_>>().join("; ");
    Env { state, _dir: dir, cookies, ecp }
}

async fn env() -> Env {
    env_with(write_client).await
}

async fn get_h(e: &Env, path: &str, extra: &[(&str, &str)]) -> Resp {
    let mut h: Vec<(&str, &str)> = extra.to_vec();
    h.push(("cookie", &e.cookies));
    run(ex_ecp::handle(e.state.clone(), request("GET", path, &h, Vec::new()))).await
}

async fn get(e: &Env, path: &str) -> Resp {
    get_h(e, path, &[]).await
}

const AXD: &str = "/ecp/Current/scripts/js.axd";

// ----- reader

#[test]
fn synthetic_assembly_is_read() {
    let a = Assembly::parse(assembly(&[("x.resources", resources_file(&[("k", "v")]))], Some(("a.js", "x.resources", "T")))).unwrap();
    assert_eq!(a.script_resources.len(), 1);
    assert_eq!((a.script_resources[0].script_name.as_str(), a.script_resources[0].type_name.as_str()), ("a.js", "T"));
    let set = ResourceSet::parse(a.resource("X.RESOURCES").unwrap()).unwrap();
    assert_eq!(set.get("k"), Some("v"));
    assert!(a.resource("nope").is_none());
    // An assembly without the attribute table.
    assert!(Assembly::parse(assembly(&[("x.resources", resources_file(&[]))], None)).unwrap().script_resources.is_empty());
}

#[test]
fn every_truncation_and_bit_flip_is_an_error_or_a_value_never_a_panic() {
    let f = assembly(&[("x.resources", resources_file(&[("k", "v")]))], Some(("a.js", "x.resources", "T")));
    for cut in 0..f.len() {
        let _ = Assembly::parse(f[..cut].to_vec());
    }
    for i in (0..f.len()).step_by(3) {
        let mut g = f.clone();
        g[i] ^= 0xFF;
        let _ = Assembly::parse(g);
    }
    let r = resources_file(&[("k", "v"), ("l", "w")]);
    for i in 0..r.len() {
        let mut g = r.clone();
        g[i] ^= 0xFF;
        let _ = ResourceSet::parse(&g);
    }
}

#[test]
fn strings_api_follows_the_culture_chain() {
    let dir = tempfile::tempdir().unwrap();
    write_client(dir.path());
    let r = Resources::new(dir.path());
    assert_eq!(r.strings("en-US", "ClientStrings", "Alpha").as_deref(), Some("a\r\nb"));
    assert_eq!(r.strings("de-DE", "ClientStrings", "Alpha").as_deref(), Some("Alpha-de"));
    assert_eq!(r.strings("de", "Strings", "Hello").as_deref(), Some("Hallo"));
    // Missing in the satellite: the invariant text.
    assert_eq!(r.strings("de", "ClientStrings", "OnlyInvariant").as_deref(), Some("inv"));
    // Satellite folder `pt-pt` (lower case) and the resource name `pt-PT`.
    assert_eq!(r.strings("pt-PT", "ClientStrings", "Alpha").as_deref(), Some("Alpha-pt"));
    assert_eq!(r.strings("pt-BR", "ClientStrings", "Alpha").as_deref(), Some("a\r\nb"));
    assert_eq!(r.strings("xx", "Strings", "Hello").as_deref(), Some("Hello"));
    assert_eq!(r.strings("de", "ClientStrings", "Nope"), None);
    assert_eq!(r.strings("de", "NoSuchTable", "Alpha"), None);
    assert_eq!(r.strings("../..", "Strings", "Hello").as_deref(), Some("Hello"));
    assert_eq!(ex_ecp::resources::strings(dir.path(), "de", "Strings", "Hello").as_deref(), Some("Hallo"));
}

// ----- the handler

fn text(e: &Env, resp: &Resp) -> String {
    let _ = e;
    resp.body()
}

#[tokio::test]
async fn js_axd_writes_the_bucket_in_the_toolkit_format() {
    let e = env().await;
    let r = get(&e, &format!("{AXD}?resources=Common&v=15.2.2562.57&c=en-US")).await;
    assert_eq!(r.status, StatusCode::OK);
    let want = "//START \r\nImportedStrings={\r\n\"Zeta\":\"z \\u003c\\u0027\\\" \\\\\",\"Alpha\":\"a\\r\\nb\",\"OnlyInvariant\":\"inv\",\"Uml\":\"\u{e4}\"};\r\n//END \r\nif(typeof(Sys)!=='undefined')Sys.Application.notifyScriptLoaded();\r\n";
    assert_eq!(text(&e, &r), want);
    assert_eq!(r.h("content-type"), "application/x-javascript");
    assert_eq!(r.h("cache-control"), "private");
    assert_eq!(r.h("x-frame-options"), "SameOrigin");
    assert_eq!(r.h("x-ua-compatible"), "IE=10");
    assert_eq!(r.h("x-content-type-options"), "nosniff");
    // Expires is one year ahead; Last-Modified is the write time of the assembly (never in the future).
    let exp = chrono::DateTime::parse_from_rfc2822(r.h("expires")).unwrap();
    let days = (exp.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_days();
    assert!((364..=365).contains(&days), "{days}");
    assert!(chrono::DateTime::parse_from_rfc2822(r.h("last-modified")).is_ok());
    // Same on the build's folder; the alias is case-insensitive; `v` is not looked at.
    let r2 = get(&e, "/ecp/15.2.2562.57/scripts/js.axd?resources=common").await;
    assert_eq!(r2.body(), want);
    // A bucket whose entries have no ScriptResource attribute is just the frame.
    let r3 = get(&e, &format!("{AXD}?resources=jQuery")).await;
    assert_eq!(r3.body(), "//START \r\n//END \r\nif(typeof(Sys)!=='undefined')Sys.Application.notifyScriptLoaded();\r\n");
}

#[tokio::test]
async fn js_axd_uses_the_satellite_and_falls_back_per_key() {
    let e = env().await;
    let r = get(&e, &format!("{AXD}?resources=Common&c=de-DE")).await;
    assert_eq!(
        r.body(),
        "//START \r\nImportedStrings={\r\n\"Zeta\":\"Zeta-de\",\"Alpha\":\"Alpha-de\",\"OnlyInvariant\":\"inv\",\"Uml\":\"\u{fc}\"};\r\n//END \r\nif(typeof(Sys)!=='undefined')Sys.Application.notifyScriptLoaded();\r\n"
    );
    // A culture the original refuses or one without satellite is the server's (English) text.
    let en = get(&e, &format!("{AXD}?resources=Common&c=en-US")).await.body();
    for c in ["c=zz", "c=", "c=%3Cx", "c=x-y-z-q"] {
        assert_eq!(get(&e, &format!("{AXD}?resources=Common&{c}")).await.body(), en, "{c}");
    }
    assert_eq!(get(&e, &format!("{AXD}?resources=Common")).await.body(), en);
}

#[tokio::test]
async fn js_axd_unknown_or_missing_resources_is_the_bad_request_page() {
    let e = env().await;
    for (q, has_headers) in [("resources=Nope", true), ("resources=Common%20", true), ("resources=", false), ("v=1", false), ("", false)] {
        let r = get(&e, &format!("{AXD}?{q}")).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{q}");
        assert_eq!(r.h("x-ecp-error"), "Microsoft.Exchange.Management.ControlPanel.BadRequestException", "{q}");
        assert_eq!(r.h("x-frame-options"), "SameOrigin");
        assert_eq!(r.h("content-type"), "text/html; charset=utf-8");
        assert!(r.body().contains("Bad Request"), "{q}");
        // The handler set Expires and Last-Modified before it failed.
        assert_eq!(!r.h("expires").is_empty(), has_headers, "{q}");
        assert_eq!(!r.h("last-modified").is_empty(), has_headers, "{q}");
    }
}

#[tokio::test]
async fn js_axd_compression_as_the_toolkit() {
    let e = env().await;
    let plain = get(&e, &format!("{AXD}?resources=Common")).await.bytes;
    let g = get_h(&e, &format!("{AXD}?resources=Common"), &[("accept-encoding", "gzip, deflate")]).await;
    assert_eq!(g.h("content-encoding"), "gzip");
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(&g.bytes[..]).read_to_end(&mut out).unwrap();
    assert_eq!(out, plain);
    let d = get_h(&e, &format!("{AXD}?resources=Common"), &[("accept-encoding", "deflate")]).await;
    assert_eq!(d.h("content-encoding"), "deflate");
    let mut out = Vec::new();
    flate2::read::DeflateDecoder::new(&d.bytes[..]).read_to_end(&mut out).unwrap();
    assert_eq!(out, plain);
    // Internet Explorer 6 never reaches the handler: `ErrorHandlingModule.Application_PostAcquireRequestState` answers
    // `browsernotsupported` first, so the toolkit's own "no compression for IE 6" branch is not observable (lab: 412).
    let ie6 = get_h(&e, &format!("{AXD}?resources=Common"), &[("accept-encoding", "gzip"), ("user-agent", "Mozilla/4.0 (compatible; MSIE 6.0; Windows NT 5.1)")]).await;
    assert_eq!((ie6.status.as_u16(), ie6.h("content-encoding")), (412, ""));
}

#[tokio::test]
async fn js_axd_is_get_only_and_needs_the_operator_files() {
    let e = env().await;
    let r = run(ex_ecp::handle(e.state.clone(), request("POST", &format!("{AXD}?resources=Common"), &[("cookie", &e.cookies)], Vec::new()))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = run(ex_ecp::handle(e.state.clone(), request("HEAD", &format!("{AXD}?resources=Common"), &[("cookie", &e.cookies)], Vec::new()))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // Without a logon: the front end's redirect, as for every other file.
    let r = run(ex_ecp::handle(e.state.clone(), request("GET", &format!("{AXD}?resources=Common"), &[], Vec::new()))).await;
    assert_eq!(r.status, StatusCode::FOUND);
    // A folder without the assemblies answers the bad request page, not a panic.
    let bare = env_with(|ecp| std::fs::create_dir_all(ecp.join("bin")).unwrap()).await;
    assert_eq!(get(&bare, &format!("{AXD}?resources=Common")).await.status, StatusCode::BAD_REQUEST);
    // A truncated assembly too.
    let broken = env_with(|ecp| {
        write_client(ecp);
        let p = ecp.join(format!("bin/{CP}.dll"));
        let b = std::fs::read(&p).unwrap();
        std::fs::write(&p, &b[..b.len() / 2]).unwrap();
    })
    .await;
    assert_eq!(get(&broken, &format!("{AXD}?resources=Common")).await.status, StatusCode::BAD_REQUEST);
    let _ = &e.ecp;
}

// ----- the operator's real files and the lab captures

fn operator_dir() -> Option<PathBuf> {
    let d = std::env::var_os("EXMAIL_ECP_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/srv/exchange/exchange-install/V15/ClientAccess/ecp"));
    d.join(format!("bin/{CP}.dll")).is_file().then_some(d)
}

fn captures_dir() -> PathBuf {
    std::env::var_os("EXMAIL_ECP_CAPTURES").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/srv/exchange/analysis/raw/ecp-captures"))
}

#[test]
fn operator_assemblies_are_read() {
    let Some(dir) = operator_dir() else {
        eprintln!("skipped: no operator ECP folder");
        return;
    };
    let a = Assembly::open(&dir.join(format!("bin/{CP}.dll"))).unwrap();
    assert!(a.script_resources.iter().any(|s| s.script_name == format!("{CP}.Client.Common.js") && s.resource_name == CLIENT_BASE && s.type_name == "ImportedStrings"));
    let r = Resources::new(&dir);
    for table in ["Strings", "ClientStrings", "EnumStrings"] {
        let set = r.set(CP, &format!("{CP}.{table}"), None).unwrap_or_else(|| panic!("{table}"));
        assert!(set.entries.len() > 50, "{table}: {}", set.entries.len());
        let (k, v) = set.entries.iter().find_map(|(k, v)| v.as_ref().map(|v| (k.clone(), v.clone()))).unwrap();
        assert_eq!(r.strings("en-US", table, &k).as_deref(), Some(v.as_str()));
    }
    // A satellite text differs from the invariant one.
    let en = r.strings("en-US", "ClientStrings", "Loading").unwrap();
    let de = r.strings("de-DE", "ClientStrings", "Loading").unwrap();
    assert!(!en.is_empty() && !de.is_empty() && en != de, "{en} / {de}");
}

#[tokio::test]
async fn js_axd_matches_the_lab_captures_byte_for_byte() {
    let Some(dir) = operator_dir() else {
        eprintln!("skipped: no operator ECP folder");
        return;
    };
    let cap = captures_dir();
    let e = env_with(|ecp| {
        for sub in ["bin", "App_Themes"] {
            copy_dir(&dir.join(sub), &ecp.join(sub));
        }
    })
    .await;
    let mut compared = 0;
    for (file, query) in [
        ("jsaxd-Common-en-US.js", "resources=Common&v=15.2.2562.57&c=en-US"),
        ("jsaxd-Common-de-DE.js", "resources=Common&v=1&c=de-DE"),
        ("jsaxd-Common-fr-FR.js", "resources=Common&v=1&c=fr-FR"),
        ("jsaxd-Common-ja-JP.js", "resources=Common&v=1&c=ja-JP"),
        ("jsaxd-Common-pt-PT.js", "resources=Common&v=1&c=pt-PT"),
        ("jsaxd-Common-sr-Cyrl-RS.js", "resources=Common&v=1&c=sr-Cyrl-RS"),
        ("jsaxd-OWA-en-US.js", "resources=OWA&c=en-US"),
        ("jsaxd-OWA-de.js", "resources=OWA&c=de"),
        ("jsaxd-jquery.js", "resources=jQuery"),
    ] {
        let Ok(want) = std::fs::read(cap.join(file)) else { continue };
        let got = get(&e, &format!("{AXD}?{query}")).await;
        assert_eq!(got.status, StatusCode::OK, "{file}");
        assert_eq!(got.bytes.len(), want.len(), "{file}");
        assert!(got.bytes == want, "{file} differs");
        compared += 1;
    }
    eprintln!("compared {compared} captures");
    if compared == 0 {
        eprintln!("skipped: no lab captures in {}", cap.display());
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let p = e.path();
        let t = to.join(e.file_name());
        if p.is_dir() {
            copy_dir(&p, &t);
        } else {
            std::fs::copy(&p, &t).unwrap();
        }
    }
}


/// Every `FVAResource="X"` of the operator's pages and slabs (`BaseForm`/`SlabControl.FVAResource`) is a bucket of
/// `ToolkitScriptManager.AddScriptResourceFromAssembly` (`ResourceAssemblyNames` of `CommonMaster.Master`): `js.axd` answers 200.
#[tokio::test]
async fn every_fva_resource_of_the_operator_pages_is_served() {
    let Some(dir) = operator_dir() else {
        eprintln!("skipped: no operator ECP folder");
        return;
    };
    fn collect(dir: &Path, out: &mut std::collections::BTreeSet<String>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                collect(&p, out);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("aspx") || x.eq_ignore_ascii_case("ascx")) {
                let text = String::from_utf8_lossy(&std::fs::read(&p).unwrap()).into_owned();
                let lower = text.to_ascii_lowercase();
                let mut at = 0;
                while let Some(i) = lower[at..].find("fvaresource=\"") {
                    let from = at + i + "fvaresource=\"".len();
                    let Some(j) = text[from..].find('"') else { break };
                    let v = &text[from..from + j];
                    if !v.is_empty() && !v.contains("<%") {
                        out.insert(v.to_owned());
                    }
                    at = from + j;
                }
            }
        }
    }
    let mut names = std::collections::BTreeSet::new();
    collect(&dir, &mut names);
    assert!(names.len() > 100, "found only {} FVA resources", names.len());
    let e = env_with(|ecp| {
        for sub in ["bin", "App_Themes"] {
            copy_dir(&dir.join(sub), &ecp.join(sub));
        }
        std::fs::copy(dir.join("CommonMaster.Master"), ecp.join("CommonMaster.Master")).unwrap();
    })
    .await;
    // The lab (`texch`, 2026-12-23) answers 400 for these four: their pages name a resource that no `ScriptResource` of the
    // control panel assemblies defines, so `GetScriptByAlias` finds no bucket.
    const UNDEFINED: [&str; 4] = ["AllowDomainListFVA", "AllowSenderListFVA", "BlockDomainListFVA", "BlockSenderListFVA"];
    let captures = captures_dir().join("fva");
    let mut compared = 0;
    for n in &names {
        let got = get(&e, &format!("{AXD}?resources={n}&v=15.2.2562.57&c=en-US")).await;
        if UNDEFINED.contains(&n.as_str()) {
            assert_eq!(got.status, StatusCode::BAD_REQUEST, "js.axd?resources={n}");
            continue;
        }
        assert_eq!(got.status, StatusCode::OK, "js.axd?resources={n}");
        assert!(String::from_utf8_lossy(&got.bytes).starts_with("//START "), "{n}");
        // byte-equal to the lab's answer (git-ignored capture, `analysis/raw/ecp-captures/fva/<name>.js`)
        if let Ok(want) = std::fs::read(captures.join(format!("{n}.js"))) {
            assert!(got.bytes == want, "{n} differs from the lab");
            compared += 1;
        }
    }
    eprintln!("compared {compared} lab captures");
    // Case-insensitive alias, like every bucket.
    let got = get(&e, &format!("{AXD}?resources=editmailbox&c=en-US")).await;
    assert_eq!(got.status, StatusCode::OK);
}

/// The server layout: `[ecp] client_dir` holds `bin/` with the control panel's assemblies and the libraries the operator copied there; there is
/// no `../../Bin` and no `../Owa/Bin`. Every lookup falls back to `<client_dir>/bin` (`install_bin`, `owa_bin`).
#[test]
fn flat_deployment_finds_the_copied_libraries_in_the_ecp_bin() {
    let install = PathBuf::from("/srv/exchange/exchange-install/V15");
    let files = [
        ("Bin", "Microsoft.Exchange.Data.Storage.dll"),
        ("Bin", "Microsoft.Exchange.Data.Storage.ClientStrings.dll"),
        ("Bin", "Microsoft.Exchange.Core.Strings.dll"),
        ("Bin", "Microsoft.Exchange.MessagingPolicies.Rules.dll"),
        ("Bin", "Microsoft.Exchange.AirSync.Common.dll"),
        ("ClientAccess/Owa/Bin", "Microsoft.Exchange.Clients.Strings.dll"),
    ];
    if files.iter().any(|(d, f)| !install.join(d).join(f).is_file()) {
        eprintln!("skipped: no operator install");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ecp = dir.path().join("ecp");
    std::fs::create_dir_all(ecp.join("bin")).unwrap();
    for (d, f) in files {
        std::fs::copy(install.join(d).join(f), ecp.join("bin").join(f)).unwrap();
    }
    use ex_ecp::resources as r;
    assert!(r::clients_string(&ecp, "en-US", "FormatbarTooltipsBold").is_some_and(|s| !s.is_empty()));
    assert!(r::core_string(&ecp, "en-US", "RoleTypeDescription_MailRecipients").is_some_and(|s| !s.is_empty()));
    assert!(r::storage_string(&ecp, "en-US", "FirstFullWeek").is_some_and(|s| !s.is_empty()));
    // ... and absent files stay absent (no panic, no made-up text)
    assert!(r::clients_string(&dir.path().join("none"), "en-US", "FormatbarTooltipsBold").is_none());
}
