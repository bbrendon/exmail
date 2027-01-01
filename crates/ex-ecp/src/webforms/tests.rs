//! Tests of the engine: synthetic files written by the test, and the operator's real `default.aspx` when present.

use super::authz::Roles;
use super::engine::{Env, StringTable};
use super::shell::render_page;
use std::path::Path;

/// Every string is its own key (the real table is slice 5's), or the test's own map.
struct Echo;
impl StringTable for Echo {
    fn get(&self, table: &str, key: &str) -> Option<String> {
        Some(format!("[{table}.{key}]"))
    }
}

struct All;
impl Roles for All {
    fn is_in_role(&self, role: &str) -> bool {
        !role.starts_with('!') && !matches!(role, "LiveID" | "HybridAdmin" | "XPremiseEnt" | "XPremiseDC")
    }
}

pub(super) fn rnd(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 + 3) as u8).collect()
}

fn render(dir: &Path, path: &str, query: &str) -> Result<String, String> {
    let roles = All;
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let use_real = real.get("Strings", "Loading").is_some();
    let strings: &dyn StringTable = if use_real { &real } else { &Echo };
    let env = Env { client_dir: dir, strings, roles: &roles, build: "15.2.2562.57", culture: "en-US", path, query, user_name: "svc-rea", canary: "CANARY", random: &rnd, preload: &super::engine::no_preload };
    render_page(&env).map(|r| r.html).map_err(|e| e.0)
}

#[test]
fn real_default_aspx_renders() {
    let dir = Path::new("/srv/exchange/exchange-install/V15/ClientAccess/ecp");
    if !dir.join("default.aspx").exists() {
        eprintln!("skipped: no operator files");
        return;
    }
    let out = render(dir, "/ecp/", "");
    if let Ok(p) = std::env::var("WF_OUT") {
        let _ = std::fs::write(p, out.clone().unwrap_or_else(|e| format!("ERROR {e}")));
    }
    out.expect("renders");
}

/// The real role data: an Organization Management member.
pub(super) async fn org_mgmt_roles() -> (tempfile::TempDir, ex_directory::rbac_query::RbacContext) {
    use ex_directory::rbac_model::Rbac;
    use ex_directory::shell::{Env as ShEnv, run};
    let dir = tempfile::tempdir().unwrap();
    let store = ex_store::Store::open(dir.path()).await.unwrap();
    store.create_account("ann@contoso.com", "Ann", None).await.unwrap();
    let env = ShEnv {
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
    let args: Vec<String> = ["Add-RoleGroupMember", "Organization Management", "-Member", "ann@contoso.com"].iter().map(|s| (*s).to_owned()).collect();
    run(&store, &env, &args, &mut Vec::new(), &mut Vec::new()).await.unwrap();
    let id = store.account_by_address("ann@contoso.com").await.unwrap().unwrap().id;
    let snap = ex_directory::Directory::new(store.clone()).snapshot().await.unwrap();
    let ctx = ex_directory::rbac_query::RbacContext::load(&Rbac::load(&store).await.unwrap(), &snap, id);
    (dir, ctx)
}

/// The lab's answer for `/ecp/` (git-ignored capture, contains Microsoft's text): byte equal apart from `__VIEWSTATE`
/// and the user's own `UserIDHash`. Skipped when the capture or the operator's files are missing.
#[tokio::test]
async fn admin_shell_matches_the_lab_capture() {
    let dir = Path::new("/srv/exchange/exchange-install/V15/ClientAccess/ecp");
    let cap = Path::new("/srv/exchange/analysis/raw/ecp-captures/p-admin.body");
    if !dir.join("default.aspx").exists() || !cap.exists() || ex_ecp_strings(dir).is_none() {
        eprintln!("skipped: no operator files or capture");
        return;
    }
    let (_d, ctx) = org_mgmt_roles().await;
    let roles = super::EcpRoles { ctx: &ctx, client_dir: dir };
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path: "/ecp/", query: "", user_name: "svc-rea", canary: "x", random: &rnd, preload: &super::engine::no_preload };
    // svc-rea has no display name in the lab (EcpProfile.DisplayName is left out when empty); the test user has "svc-rea" as its name
    let got = render_page(&env).expect("renders").html.replace("\"DisplayName\":\"svc-rea\",", "");
    let want = std::fs::read_to_string(cap).unwrap();
    // The navigation tree depends on the role entries of `ex-directory` (`rbac_data.rs` has no entry for many cmdlets the
    // sitemap asks for, e.g. Get-AcceptedDomain: open item), so the tree lines are checked as a subset below.
    let tree = |l: &str| l.contains("class=\"priNavLnk\"") || l.contains("id=\"secNav\"") || l.contains("$create(Navigation,");
    let norm = |s: &str| s.lines().filter(|l| !l.contains("__VIEWSTATE\" id=\"__VIEWSTATE\" value=\"") && !tree(l)).collect::<Vec<_>>().join("\n");
    let ids = |s: &str| -> std::collections::BTreeSet<String> { s.split("\"ID\":\"").skip(1).filter_map(|r| r.split('"').next().map(str::to_owned)).collect() };
    let (gi, wi) = (ids(&got), ids(&want));
    eprintln!("navigation ids rendered: {} of {}; missing: {:?}", gi.len(), wi.len(), wi.difference(&gi).collect::<Vec<_>>());
    assert!(gi.len() >= 24, "the Organization Management tree lost nodes: {} of {}", gi.len(), wi.len());
    assert!(!gi.is_empty() && gi.is_subset(&wi), "tree nodes the lab does not show: {:?}", gi.difference(&wi).collect::<Vec<_>>());
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    let (g, w) = (norm(&got), norm(&want));
    if g != w {
        let (gl, wl): (Vec<_>, Vec<_>) = (g.lines().collect(), w.lines().collect());
        for (i, (a, b)) in gl.iter().zip(wl.iter()).enumerate() {
            if a != b {
                let n = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
                panic!("line {i} differs at {n}:\n got: {}\nwant: {}", a[a.char_indices().nth(n.saturating_sub(40)).map_or(0, |x| x.0)..].chars().take(200).collect::<String>(), b[b.char_indices().nth(n.saturating_sub(40)).map_or(0, |x| x.0)..].chars().take(200).collect::<String>());
            }
        }
        panic!("different line counts {} vs {}", gl.len(), wl.len());
    }
}

pub(super) fn ex_ecp_strings(dir: &Path) -> Option<String> {
    crate::resources::strings(dir, "en-US", "Strings", "Loading")
}

// ---- synthetic operator files ------------------------------------------------------------------------------------

fn put(dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

const WEB_CONFIG: &str = "<configuration><appSettings><add key=\"ShowPerformanceConsole\" value=\"false\"/><add key=\"ClientInstrumentationProbability\" value=\"0.0\"/><add key=\"ResilienceEnabled\" value=\"true\"/></appSettings><system.web><authorization><allow roles=\"Admin,MyBaseOptions\"/><deny users=\"*\"/></authorization></system.web></configuration>";

fn page(dir: &Path, rel: &str, query: &str) -> Result<String, String> {
    let roles = All;
    let strings = Echo;
    let env = Env { client_dir: dir, strings: &strings, roles: &roles, build: "15.2.2562.57", culture: "en-US", path: rel, query, user_name: "svc-rea", canary: "CANARY", random: &rnd, preload: &super::engine::no_preload };
    render_page(&env).map(|r| r.html).map_err(|e| e.0)
}

fn synthetic() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    put(d.path(), "Web.config", WEB_CONFIG);
    d
}

#[test]
fn a_plain_page_with_controls_and_expression_builders() {
    let d = synthetic();
    put(d.path(), "p.aspx", "<%@ Page Language=\"C#\" %>\r\n<html><head runat=\"server\"><title></title></head><body>\r\n<form id=\"f\" runat=\"server\">\r\n<asp:Label ID=\"l\" runat=\"server\" CssClass=\"c\" Text=\"<%$ Strings:Hello %>\" />\r\n<asp:Literal runat=\"server\" Text=\"raw <b>\" /></form></body></html>");
    let out = page(d.path(), "/ecp/p.aspx", "x=1").unwrap();
    assert!(out.contains("<span id=\"l\" class=\"c\">[Strings.Hello]</span>"), "{out}");
    assert!(out.contains("raw <b>"), "a literal is raw text");
    assert!(out.contains("<form method=\"post\" action=\"./p.aspx?x=1\" id=\"f\">"), "{out}");
    assert!(out.contains("name=\"__VIEWSTATE\""));
    assert!(!out.contains("runat"), "server attributes are not output");
}

#[test]
fn master_and_content_merge_and_the_content_page_form() {
    let d = synthetic();
    put(d.path(), "M.Master", "<%@ Master Language=\"C#\" %>\r\n<html><head runat=\"server\"><title></title></head><body><form runat=\"server\" id=\"mf\"><asp:ContentPlaceHolder ID=\"Body\" runat=\"server\" /></form></body></html>");
    put(d.path(), "c.aspx", "<%@ Page MasterPageFile=\"~/M.Master\" Title=\"My title\" %>\r\n<asp:Content ContentPlaceHolderID=\"Body\" runat=\"server\"><p>hello</p></asp:Content>");
    let out = page(d.path(), "/ecp/c.aspx", "").unwrap();
    assert!(out.contains("<p>hello</p>"), "{out}");
    assert!(out.contains("<input type=\"hidden\" name=\"ecpCanary\" id=\"ecpCanary\" value=\"CANARY\" />"), "content pages carry the canary: {out}");
    assert!(out.contains("My title"), "{out}");
    assert!(!out.contains("ContentPlaceHolder"));
    // content for a placeholder the master does not have
    put(d.path(), "bad.aspx", "<%@ Page MasterPageFile=\"~/M.Master\" %>\r\n<asp:Content ContentPlaceHolderID=\"Nope\" runat=\"server\">x</asp:Content>");
    assert!(page(d.path(), "/ecp/bad.aspx", "").is_err());
}

#[test]
fn user_controls_are_naming_containers_and_auto_ids_count_per_container() {
    let d = synthetic();
    put(d.path(), "u.ascx", "<%@ Control Language=\"C#\" %>\r\n<asp:Literal runat=\"server\" Text=\"a\" /><asp:Label ID=\"in\" runat=\"server\" />");
    put(d.path(), "p.aspx", "<%@ Page %>\r\n<%@ Register Src=\"~/u.ascx\" TagName=\"U\" TagPrefix=\"ecp\" %>\r\n<html><body><form runat=\"server\"><ecp:U ID=\"uc\" runat=\"server\" /><ecp:CmdLogCtrl runat=\"server\" /></form></body></html>");
    let out = page(d.path(), "/ecp/p.aspx", "").unwrap();
    assert!(out.contains("<span id=\"uc_in\">"), "{out}");
    // the form is ctl00 (no id), the user control's literal is its own container's ctl00, CmdLogCtrl continues the page's count
    assert!(out.contains("$create(CmdLogCtrl, {\"id\":\"ctl01\"}"), "{out}");
}

#[test]
fn operator_files_are_never_executed_and_unknown_things_are_errors() {
    let d = synthetic();
    put(d.path(), "x.aspx", "<%@ Page %>\r\n<html><body><% System.IO.File.Delete(\"x\"); %></body></html>");
    let e = page(d.path(), "/ecp/x.aspx", "").unwrap_err();
    assert!(e.contains("code block"), "{e}");
    put(d.path(), "y.aspx", "<%@ Page %>\r\n<html><body><form runat=\"server\"><asp:GridView runat=\"server\" /></form></body></html>");
    assert!(page(d.path(), "/ecp/y.aspx", "").unwrap_err().contains("unknown control"));
    put(d.path(), "z.aspx", "<%@ Page Inherits=\"Some.Other.Page\" %>\r\n<html></html>");
    assert!(page(d.path(), "/ecp/z.aspx", "").unwrap_err().contains("not ported"));
    put(d.path(), "e.aspx", "<%@ Page %>\r\n<html><body><%= Foo.Bar() %></body></html>");
    assert!(page(d.path(), "/ecp/e.aspx", "").is_err());
    assert!(page(d.path(), "/ecp/missing.aspx", "").is_err());
    assert!(page(d.path(), "/ecp/../etc/passwd.aspx", "").is_err());
}

#[test]
fn limits_on_size_depth_and_user_control_recursion() {
    let d = synthetic();
    put(d.path(), "big.aspx", &format!("<%@ Page %>\r\n{}", "a".repeat((1 << 20) + 10)));
    assert!(page(d.path(), "/ecp/big.aspx", "").is_err());
    let deep = "<asp:Panel runat=\"server\">".repeat(200) + &"</asp:Panel>".repeat(200);
    put(d.path(), "deep.aspx", &format!("<%@ Page %>\r\n<html><body><form runat=\"server\">{deep}</form></body></html>"));
    assert!(page(d.path(), "/ecp/deep.aspx", "").is_err());
    put(d.path(), "r.ascx", "<%@ Control %>\r\n<%@ Register Src=\"~/r.ascx\" TagName=\"R\" TagPrefix=\"ecp\" %>\r\n<ecp:R runat=\"server\" />");
    put(d.path(), "rec.aspx", "<%@ Page %>\r\n<%@ Register Src=\"~/r.ascx\" TagName=\"R\" TagPrefix=\"ecp\" %>\r\n<html><body><form runat=\"server\"><ecp:R runat=\"server\" /></form></body></html>");
    assert!(page(d.path(), "/ecp/rec.aspx", "").unwrap_err().contains("too deep"));
}

// ---- the script controls (golden: the lab's `$create` lines) ------------------------------------------------------------

fn startup_of(body: &str) -> String {
    let d = synthetic();
    put(d.path(), "s.aspx", &format!("<%@ Page %>\r\n<html><body><form runat=\"server\"><ajaxToolkit:ToolkitScriptManager ID=\"sm\" runat=\"server\" />{body}</form></body></html>"));
    let out = page(d.path(), "/ecp/s.aspx", "").unwrap();
    let i = out.find("//<![CDATA[").unwrap();
    out[i..].to_owned()
}

#[test]
fn modal_dialog_and_application_descriptors_match_the_lab() {
    let out = startup_of("<ecp:ModalDialog ID=\"dlgModalError\" runat=\"server\" /><ecp:EcpApplication ID=\"ecpApplication\" runat=\"server\" NavigationID=\"navigation\" />");
    let want = "Sys.Application.add_init(function() {\r\n    $create(AjaxControlToolkit.ModalPopupBehavior, {\"BackgroundCssClass\":\"ModalDlgBackground\",\"PopupControlID\":\"dlgModalError\",\"id\":\"modalpopupextenderDialog\"}, null, null, $get(\"dlgModalError_hiddenPanel\"));\r\n});\r\nSys.Application.add_init(function() {\r\n    $create(MessageBox, {\"Buttons\":4}, null, null, $get(\"dlgModalError\"));\r\n});\r\nSys.Application.add_init(function() {\r\n    $create(EcpApplication, {\"id\":\"ecpApplication\"}, null, {\"Navigation\":\"navigation\"});\r\n});\r\n";
    assert!(out.contains(want), "{out}");
}

#[test]
fn ecp_profile_descriptor_has_the_users_hash_and_sorted_properties() {
    let out = startup_of("<ecp:EcpProfile ID=\"userContext\" runat=\"server\" />");
    assert!(out.contains("\"UserIDHash\":\"1275641453\""), "{out}");
    let keys: Vec<&str> = out.split("$create(EcpProfile, {").nth(1).unwrap().split("}, null").next().unwrap().split("\":").filter_map(|p| p.rsplit('"').next()).collect();
    let _ = keys;
    let i = out.find("$create(EcpProfile").unwrap();
    let line = &out[i..out[i..].find("\r\n").unwrap() + i];
    let (a, b) = (line.find("\"AllowMailboxArchiveOnlyMigration\"").unwrap(), line.find("\"id\":\"userContext\"").unwrap());
    assert!(a < b, "capitals sort before `id` (ordinal)");
}

#[test]
fn a_second_modal_dialog_is_refused() {
    let d = synthetic();
    put(d.path(), "m.aspx", "<%@ Page %>\r\n<html><body><form runat=\"server\"><ecp:ModalDialog ID=\"a\" runat=\"server\" /><ecp:ModalDialog ID=\"b\" runat=\"server\" /></form></body></html>");
    assert!(page(d.path(), "/ecp/m.aspx", "").is_err());
}

// ---- default.aspx logic on a synthetic page (sitemap, p, rfr, topnav) ------------------------------------------------------

fn shell_dir() -> tempfile::TempDir {
    let d = synthetic();
    put(d.path(), "Web.sitemap", "<siteMap><siteMapNode url=\"\" id=\"root\" title=\"r\"><siteMapNode url=\"Me/Default.aspx\" id=\"myself\" title=\"Me\"><siteMapNode url=\"Me/C.slab\" id=\"C\" title=\"c\" contentPage=\"true\"/></siteMapNode><siteMapNode url=\"Org/Default.aspx\" id=\"myorg\" title=\"Org\"><siteMapNode url=\"Org/A.slab\" id=\"A\" title=\"a\" contentPage=\"true\"/><siteMapNode url=\"Org/B.slab\" id=\"B\" title=\"b\" contentPage=\"true\"/></siteMapNode></siteMapNode></siteMap>");
    put(d.path(), "default.aspx", "<%@ Page Inherits=\"Microsoft.Exchange.Management.ControlPanel._Default\" %>\r\n<html><body><form runat=\"server\"><ajaxToolkit:ToolkitScriptManager ID=\"sm\" runat=\"server\" /><ecp:Navigation ID=\"navigation\" runat=\"server\" /></form></body></html>");
    d
}

fn nav_json(out: &str) -> String {
    let i = out.find("\"NavTree\":").unwrap() + 10;
    let rest = &out[i..];
    let end = rest.find(",\"RbacData\"").unwrap();
    rest[..end].to_owned()
}

#[test]
fn the_start_page_follows_p_rfr_and_the_admin_role() {
    let d = shell_dir();
    let out = page(d.path(), "/ecp/", "").unwrap();
    let t = nav_json(&out);
    assert!(t.contains("\"ID\":\"myorg\"") && !t.contains("\"ID\":\"myself\""), "the personal branch is removed for an administrator: {t}");
    // `p`: a url of the tree selects its branch (and the second child here)
    let t = nav_json(&page(d.path(), "/ecp/", "p=Org/B.slab").unwrap());
    assert!(t.contains("\"Selected\":1"), "{t}");
    // `p` that is not in the tree: not found or no access
    assert!(page(d.path(), "/ecp/", "p=Nope/X.slab").is_err());
    // the personal branch (options): `FeatureSet.Options` (the theme is checked by the golden test), no administrator branch
    let o = page(d.path(), "/ecp/", "p=Me/C.slab").expect("options start page");
    // (`_Default.InitFeatureSetAndStartPage` keeps the first two children of the root, here both of the synthetic tree)
    assert!(nav_json(&o).contains("\"ID\":\"myself\""), "{}", nav_json(&o));
    // topnav other than 0/1
    assert!(page(d.path(), "/ecp/", "topnav=7").is_err());
    // `rfr=owa`: the options UI; `rfr=admin`: the administrator one
    let o = page(d.path(), "/ecp/", "rfr=owa").expect("options start page");
    assert!(nav_json(&o).contains("\"ID\":\"myself\""));
    assert!(nav_json(&page(d.path(), "/ecp/", "rfr=admin").unwrap()).contains("\"ID\":\"myorg\""));
}

#[test]
fn the_navigation_tree_is_trimmed_by_url_authorization() {
    let d = shell_dir();
    put(d.path(), "Org/Web.config", "<configuration><location path=\"B.slab\"><system.web><authorization><deny users=\"*\"/></authorization></system.web></location></configuration>");
    let t = nav_json(&page(d.path(), "/ecp/", "").unwrap());
    assert!(t.contains("\"ID\":\"A\"") && !t.contains("\"ID\":\"B\""), "{t}");
    // no content page left under the branch: the branch goes
    put(d.path(), "Org/Web.config", "<configuration><location path=\"A.slab\"><system.web><authorization><deny users=\"*\"/></authorization></system.web></location><location path=\"B.slab\"><system.web><authorization><deny users=\"*\"/></authorization></system.web></location></configuration>");
    assert!(!nav_json(&page(d.path(), "/ecp/", "").unwrap_or_else(|_| "\"NavTree\":x,\"RbacData\"".into())).contains("myorg"));
}

#[test]
fn slab_requests_render_the_user_control_in_the_master() {
    let d = synthetic();
    put(d.path(), "CommonMaster.Master", "<%@ Master %>\r\n<html><head runat=\"server\"><title></title></head><body><form runat=\"server\"><asp:ContentPlaceHolder ID=\"ResultPanePlaceHolder\" runat=\"server\" /></form></body></html>");
    put(d.path(), "Sub/Thing.ascx", "<%@ Control Inherits=\"Microsoft.Exchange.Management.ControlPanel.SlabControl\" Title=\"A title\" HelpId=\"Thing\" %>\r\n<asp:Label ID=\"x\" runat=\"server\" Text=\"slab body\" />");
    let out = page(d.path(), "/ecp/Sub/Thing.slab", "").unwrap();
    assert!(out.contains("slab body"), "{out}");
    assert!(out.contains("ecpCanary"));
    assert!(out.contains("class=\"slbFrm&#32;slbLf&#32;slbTp\"") && out.contains("testid=\"Thing\""), "the slab is framed: {out}");
    // a slab class that is not ported, a control the engine does not know and a user without the slab's role are refused, not run
    put(d.path(), "Sub/Other.ascx", "<%@ Control Inherits=\"Some.Other.Slab\" %>\r\n<asp:Label ID=\"x\" runat=\"server\" />");
    assert!(page(d.path(), "/ecp/Sub/Other.slab", "").unwrap_err().contains("not ported"));
    put(d.path(), "Sub/Odd.ascx", "<%@ Control Inherits=\"Microsoft.Exchange.Management.ControlPanel.SlabControl\" %>\r\n<ecp:Mystery runat=\"server\" />");
    assert!(page(d.path(), "/ecp/Sub/Odd.slab", "").unwrap_err().contains("unknown control"));
}

// ---- slice 7: the Mailboxes slab ------------------------------------------------------------------------------------

/// First line that differs, with some context; `None` when equal.
pub(super) fn first_diff(got: &str, want: &str) -> Option<String> {
    if got == want {
        return None;
    }
    let (gl, wl): (Vec<_>, Vec<_>) = (got.split('\n').collect(), want.split('\n').collect());
    for (i, (a, b)) in gl.iter().zip(wl.iter()).enumerate() {
        if a != b {
            let n = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
            let cut = |s: &str| s.chars().skip(n.saturating_sub(60)).take(260).collect::<String>();
            return Some(format!("line {i} differs at {n}:\n got: {}\nwant: {}", cut(a), cut(b)));
        }
    }
    Some(format!("different line counts {} vs {}", gl.len(), wl.len()))
}

/// The lab user (`svc-rea`, Organization Management with every admin role): each `+` part holds unless it names a role the lab's
/// organization does not have (`LiveID`, `MultiTenant`, `XPremiseEnt`, `FFO`...). `exmail`'s own role data is incomplete (open item of
/// slice 6), so the golden tests use this table to check the rendering itself.
pub(super) struct LabRoles;
impl Roles for LabRoles {
    fn is_in_role(&self, role: &str) -> bool {
        role.split('+').filter(|p| !p.is_empty()).all(|p| {
            let (neg, w) = match p.strip_prefix('!') {
                Some(r) => (true, r),
                None => (false, p),
            };
            let absent = w
                .strip_prefix("Eac.")
                .is_some_and(|f| !super::eac_flights::enabled(f))
                || w.contains("MailboxPlan")
                || w.contains("UnifiedGroup")
                || w.contains("MailboxImportRequest")
                || w.contains("MailboxExportRequest")
                || matches!(
                    w,
                    "LiveID"
                        | "HybridAdmin"
                        | "XPremiseEnt"
                        | "XPremiseDC"
                        | "MultiTenant"
                        | "FFO"
                        | "FFODatacenter"
                        | "SoftDeletedFeatureEnabled"
                        | "EOPStandardOnly"
                        | "EOPPremium"
                        | "Hosted"
                        | "Dedicated"
                        | "Partner"
                        | "DelegatedAdmin"
                        | "ByoidAdmin"
                        | "Consumer"
                        | "BposUser"
                        | "Mailbox"
                );
            absent == neg
        })
    }
}

/// Page of the lab user against a lab capture; the canary and view state differ.
pub(super) async fn golden(path: &str, query: &str, capture: &str) {
    let dir = Path::new("/srv/exchange/exchange-install/V15/ClientAccess/ecp");
    let cap = Path::new("/srv/exchange/analysis/raw/ecp-captures").join(capture);
    if !dir.join("default.aspx").exists() || !cap.exists() || ex_ecp_strings(dir).is_none() {
        eprintln!("skipped: no operator files or capture");
        return;
    }
    let roles = LabRoles;
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path, query, user_name: "svc-rea", canary: "x", random: &rnd, preload: &super::engine::no_preload };
    let got = render_page(&env).expect("renders").html;
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    let want = std::fs::read_to_string(cap).unwrap();
    // exmail has no asynchronous GetList manager: the list view does not carry `PreLoadResultsString` (the client then asks for the list)
    let norm = |s: &str| {
        let s = s.split('\n').filter(|l| !l.contains("name=\"ecpCanary\"") && !l.contains("name=\"__VIEWSTATE\"")).collect::<Vec<_>>().join("\n");
        match s.find("\"PreLoadResultsString\":\"") {
            Some(i) => {
                let b = s.as_bytes();
                let mut j = i + "\"PreLoadResultsString\":\"".len();
                while j < b.len() && b[j] != b'"' {
                    j += if b[j] == b'\\' { 2 } else { 1 };
                }
                format!("{}{}", &s[..i], s[j + 2..].to_owned())
            }
            None => s,
        }
    };
    if let Some(d) = first_diff(&norm(&got), &norm(&want)) {
        panic!("{path}: {d}");
    }
}

#[tokio::test]
async fn mailboxes_slab_matches_the_lab_capture() {
    golden("/ecp/UsersGroups/Mailboxes.slab", "", "p-slab.body").await;
}

#[tokio::test]
async fn distribution_groups_slab_matches_the_lab_capture() {
    golden("/ecp/UsersGroups/DistributionGroups.slab", "", "p-slab-DistributionGroups.body").await;
}

#[tokio::test]
async fn contacts_slab_matches_the_lab_capture() {
    golden("/ecp/UsersGroups/Contacts.slab", "", "p-slab-Contacts.body").await;
}

#[tokio::test]
async fn resource_mailboxes_slab_matches_the_lab_capture() {
    golden("/ecp/UsersGroups/ResourceMailboxes.slab", "", "p-slab-ResourceMailboxes.body").await;
}

#[tokio::test]
async fn shared_mailboxes_slab_matches_the_lab_capture() {
    golden("/ecp/UsersGroups/SharedMailboxes.slab", "", "p-slab-SharedMailboxes.body").await;
}


// ---- slice 7c: the mailbox properties dialog -------------------------------------------------------------------------

const EDIT_DIR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";
const EDIT_CAP: &str = "/srv/exchange/analysis/raw/ecp-captures/p-editmailbox.body";

const NEW_CAP: &str = "/srv/exchange/analysis/raw/ecp-captures/p-newmailbox.body";

/// Renders `NewMailboxOnPremises.aspx` as the lab user (lenient: unknown controls are listed in the second result).
fn new_mailbox(lenient: bool) -> Option<(Result<String, String>, Vec<String>)> {
    let dir = Path::new(EDIT_DIR);
    if !dir.join("default.aspx").exists() || !Path::new(NEW_CAP).exists() || ex_ecp_strings(dir).is_none() {
        eprintln!("skipped: no operator files or capture");
        return None;
    }
    super::engine::LENIENT_ON.with(|l| l.set(lenient));
    super::engine::LENIENT.with(|l| l.borrow_mut().clear());
    let roles = LabRoles;
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path: "/ecp/UsersGroups/NewMailboxOnPremises.aspx", query: "pwmcid=1&exsvurl=1", user_name: "svc-rea", canary: "x", random: &rnd, preload: &super::engine::no_preload };
    let out = render_page(&env).map(|r| r.html).map_err(|e| e.0);
    let left = super::engine::LENIENT.with(|l| l.borrow().clone());
    super::engine::LENIENT_ON.with(|l| l.set(false));
    Some((out, left))
}

/// `NewMailboxOnPremises.aspx` (the page of the list's New command) equals the lab capture, apart from the canary and the preloaded DDI
/// answers, and renders without the test-only leniency.
#[test]
fn new_mailbox_matches_the_lab_capture() {
    let Some((out, left)) = new_mailbox(false) else { return };
    assert!(left.is_empty());
    let got = edit_norm(&out.expect("renders"));
    let want = edit_norm(&std::fs::read_to_string(NEW_CAP).unwrap());
    assert_eq!(first_diff(&got, &want), None);
}

/// Renders `EditMailbox.aspx` for the lab capture's mailbox as the lab user. Unknown controls become empty nodes (test mode)
/// and are listed in the second result.
fn edit_mailbox(lenient: bool) -> Option<(Result<String, String>, Vec<String>)> {
    let dir = Path::new(EDIT_DIR);
    if !dir.join("default.aspx").exists() || !Path::new(EDIT_CAP).exists() || ex_ecp_strings(dir).is_none() {
        eprintln!("skipped: no operator files or capture");
        return None;
    }
    super::engine::LENIENT_ON.with(|l| l.set(lenient));
    super::engine::LENIENT.with(|l| l.borrow_mut().clear());
    let roles = LabRoles;
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let id = "d920935c-6ba0-4dad-b144-cbbf6cabd8e2";
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path: "/ecp/UsersGroups/EditMailbox.aspx", query: &format!("pwmcid=1&id={id}&exsvurl=1"), user_name: "svc-rea", canary: "x", random: &rnd, preload: &super::engine::no_preload };
    let out = render_page(&env).map(|r| r.html).map_err(|e| e.0);
    let left = super::engine::LENIENT.with(|l| l.borrow().clone());
    super::engine::LENIENT_ON.with(|l| l.set(false));
    Some((out, left))
}

/// The capture with what exmail does not reproduce taken out: the canary, and the preloaded `GetObject` answer (the test has no
/// DDI service; production fills it from `MailboxService`).
pub(super) fn edit_norm(s: &str) -> String {
    let mut s = s.split('\n').filter(|l| !l.contains("name=\"ecpCanary\"")).collect::<Vec<_>>().join("\n");
    if let Some(i) = s.find(" vm-PreLoadResults=\"") {
        let j = s[i + 20..].find('"').map_or(i, |e| i + 20 + e + 1);
        s.replace_range(i..j, "");
    }
    // the preloaded `GetList` answers of the drop downs (`"Results":{..}`) come from the DDI service
    while let Some(i) = s.find("\"Results\":{") {
        let start = i + 10;
        let (mut depth, mut instr, mut esc, mut end) = (0i32, false, false, start);
        for (k, ch) in s[start..].char_indices() {
            if instr {
                match (esc, ch) {
                    (true, _) => esc = false,
                    (false, '\\') => esc = true,
                    (false, '"') => instr = false,
                    _ => {}
                }
                continue;
            }
            match ch {
                '"' => instr = true,
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = start + k + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        // the key with its comma, or the whole object if it is the only property
        let (a, b) = if s[end..].starts_with(',') {
            (i, end + 1)
        } else if s[..i].ends_with(',') {
            (i - 1, end)
        } else {
            (i, end)
        };
        s.replace_range(a..b, "");
    }
    s.replace(
        "$create(WebServiceDropDown, {}",
        "$create(WebServiceDropDown, null",
    )
}

fn cut_sections(s: &str) -> Vec<String> {
    const P: &str = "<div id=\"ResultPanePlaceHolder_Mailbox_";
    let mut cuts = vec![0];
    let mut from = 0;
    while let Some(i) = s[from..].find(P) {
        let at = from + i;
        let tail = &s[at + P.len()..];
        if tail.split_once('"').is_some_and(|(_, r)| r.starts_with(" class=\"section\"")) {
            cuts.push(at);
        }
        from = at + P.len();
    }
    cuts.push(s.len());
    cuts.windows(2).map(|w| s[w[0]..w[1]].to_owned()).collect()
}

fn creates(s: &str, needle: &str) -> Vec<String> {
    s.split("Sys.Application.add_init(function() {\r\n").skip(1).map(|b| b.split("\r\n});").next().unwrap_or("").to_owned()).filter(|b| b.contains(needle)).collect()
}

/// Sections of `EditMailbox.aspx` that are ported are equal to the lab page (markup and script descriptors); the frame is equal
/// apart from the preloaded data. The others are listed in the trace (`analysis/104-ecp-mailboxes-trace.md`).
#[test]
fn edit_mailbox_ported_parts_match_the_lab_capture() {
    let Some((out, _)) = edit_mailbox(true) else { return };
    let got = edit_norm(&out.expect("renders"));
    let want = edit_norm(&std::fs::read_to_string(EDIT_CAP).unwrap());
    let (g, w) = (cut_sections(&got), cut_sections(&want));
    assert_eq!(g.len(), w.len(), "section count");
    // frame: everything before the first section, bookmarks included
    assert_eq!(first_diff(&g[0], &w[0]), None, "frame");
    // General
    assert_eq!(first_diff(&g[1], &w[1]), None, "NameAndAccount");
    assert_eq!(first_diff(&g[7], &w[7]), None, "MemberOf");
    for id in ["NameAndAccount", "MemberOf"] {
        assert_eq!(creates(&got, id), creates(&want, id), "descriptors of {id}");
    }
    // the form level descriptors
    for t in ["$create(BaseForm", "$create(FVASettings", "$create(PropertyPageSheet", "$create(EllipsisLabel"] {
        assert_eq!(creates(&got, t), creates(&want, t), "{t}");
    }
    // every section and every descriptor
    for (i, (a, b)) in g.iter().zip(w.iter()).enumerate() {
        assert_eq!(first_diff(a, b), None, "chunk {i}");
    }
    assert_eq!(first_diff(&got, &want), None, "the whole page");
}

/// Without the test-only leniency (production) the page renders: every control of it is ported.
#[test]
fn edit_mailbox_renders_without_leniency() {
    let Some((out, left)) = edit_mailbox(false) else {
        return;
    };
    assert!(left.is_empty());
    out.expect("renders");
}

#[test]
fn edit_mailbox_dump() {
    let Some((out, left)) = edit_mailbox(true) else { return };
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, out.as_deref().unwrap_or(""));
    }
    eprintln!("unsupported: {:?}", {
        let mut l = left;
        l.sort();
        l.dedup();
        l
    });
    if std::env::var("WF_DIFF").is_ok() {
        let got = edit_norm(out.as_deref().unwrap_or(""));
        let want = edit_norm(&std::fs::read_to_string(EDIT_CAP).unwrap());
        let (g, w) = (cut_sections(&got), cut_sections(&want));
        eprintln!("sections {} {}", g.len(), w.len());
        for (i, (a, b)) in g.iter().zip(w.iter()).enumerate() {
            eprintln!("section {i}: {:?}", first_diff(a, b));
        }
    }
    out.expect("renders");
}

/// With exmail's own role data (not the lab's table) the page renders, trimming sections by role; nothing panics or is refused.
#[tokio::test]
async fn edit_mailbox_with_exmail_roles_renders() {
    let dir = Path::new(EDIT_DIR);
    if !dir.join("default.aspx").exists() || ex_ecp_strings(dir).is_none() {
        eprintln!("skipped: no operator files");
        return;
    }
    let (_d, ctx) = org_mgmt_roles().await;
    let roles = super::EcpRoles { ctx: &ctx, client_dir: dir };
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    super::engine::LENIENT_ON.with(|l| l.set(true));
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path: "/ecp/UsersGroups/EditMailbox.aspx", query: "id=x", user_name: "ann", canary: "x", random: &rnd, preload: &super::engine::no_preload };
    let out = render_page(&env);
    super::engine::LENIENT_ON.with(|l| l.set(false));
    let html = out.expect("renders").html;
    assert!(html.contains("ResultPanePlaceHolder_Mailbox_NameAndAccount"));
}
