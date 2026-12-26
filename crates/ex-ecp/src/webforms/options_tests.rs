//! The user options pages (`/ecp/?rfr=owa`): the page of a mailbox user against the lab capture of a ZZ test mailbox.

use super::engine::Env;
use super::shell::render_page;
use std::path::Path;

const DIR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";
const CAP: &str = "/srv/exchange/analysis/raw/ecp-captures";

fn rnd(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 + 3) as u8).collect()
}

/// An ordinary mailbox user: the roles of the default role assignment policy only.
pub(super) async fn user_roles(name: &str) -> (tempfile::TempDir, ex_directory::rbac_query::RbacContext) {
    use ex_directory::rbac_model::Rbac;
    let dir = tempfile::tempdir().unwrap();
    let store = ex_store::Store::open(dir.path()).await.unwrap();
    store.create_account(&format!("{name}@contoso.com"), name, None).await.unwrap();
    let id = store.account_by_address(&format!("{name}@contoso.com")).await.unwrap().unwrap().id;
    let snap = ex_directory::Directory::new(store.clone()).snapshot().await.unwrap();
    let ctx = ex_directory::rbac_query::RbacContext::load(&Rbac::load(&store).await.unwrap(), &snap, id);
    (dir, ctx)
}

pub(super) fn available(capture: &str) -> Option<String> {
    let dir = Path::new(DIR);
    let cap = Path::new(CAP).join(capture);
    if !dir.join("default.aspx").exists() || !cap.exists() || crate::resources::strings(dir, "en-US", "Strings", "Loading").is_none() {
        eprintln!("skipped: no operator files or capture {capture}");
        return None;
    }
    std::fs::read_to_string(cap).ok()
}

/// First differing line of two pages, as a message.
pub(super) fn first_diff(got: &str, want: &str) -> Option<String> {
    let (gl, wl): (Vec<_>, Vec<_>) = (got.lines().collect(), want.lines().collect());
    for (i, (a, b)) in gl.iter().zip(wl.iter()).enumerate() {
        if a != b {
            let n = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
            let cut = |s: &str| s[s.char_indices().nth(n.saturating_sub(60)).map_or(0, |x| x.0)..].chars().take(300).collect::<String>();
            return Some(format!("line {i} differs at {n}:\n got: {}\nwant: {}", cut(a), cut(b)));
        }
    }
    (gl.len() != wl.len()).then(|| format!("different line counts {} vs {}", gl.len(), wl.len()))
}

pub(super) fn norm(s: &str) -> String {
    // `__VIEWSTATE` is random per response; `ecpCanary` is the session's token (the lab's, not the test's)
    s.lines().filter(|l| !l.contains("__VIEWSTATE\" id=\"__VIEWSTATE\" value=\"") && !l.contains("name=\"ecpCanary\" id=\"ecpCanary\"")).collect::<Vec<_>>().join("\n")
}

#[tokio::test]
async fn options_start_page_matches_the_lab_capture() {
    let Some(want) = available("o-start.body") else { return };
    let (_d, ctx) = user_roles("ZZecp12a").await;
    let dir = Path::new(DIR);
    let roles = super::EcpRoles { ctx: &ctx, client_dir: dir };
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path: "/ecp/", query: "rfr=owa", user_name: "ZZecp12a", canary: "x", random: &rnd, preload: &super::engine::no_preload };
    let got = render_page(&env).expect("renders").html;
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    // The navigation tree depends on the cmdlets exmail implements (a node whose page needs a missing cmdlet is trimmed like
    // a role failure): it is checked as a subset below. Site mailboxes (`Get-SiteMailbox`, SharePoint) is the known gap.
    let tree = |l: &str| l.contains("class=\"priNavLnk\"") || l.contains("id=\"secNav\"") || l.contains("$create(Navigation,");
    let strip = |s: &str| norm(s).lines().filter(|l| !tree(l)).collect::<Vec<_>>().join("\n");
    let ids = |s: &str| -> std::collections::BTreeSet<String> { s.split("\"ID\":\"").skip(1).filter_map(|r| r.split('"').next().map(str::to_owned)).collect() };
    let (gi, wi) = (ids(&got), ids(&want));
    let missing: Vec<_> = wi.difference(&gi).collect();
    eprintln!("navigation ids missing against the lab: {missing:?}");
    assert!(gi.is_subset(&wi), "tree nodes the lab does not show: {:?}", gi.difference(&wi).collect::<Vec<_>>());
    // Known gaps (cmdlets exmail lacks): site mailboxes (Get-SiteMailbox), apps
    // (Get-App), text messaging.
    let known = ["Extension", "Installed", "MyTeamMailbox", "TeamMailbox", "TextMessaging"];
    assert!(missing.iter().all(|m| known.contains(&m.as_str())), "unexpected missing nodes {missing:?}");
    if let Some(d) = first_diff(&strip(&got), &strip(&want)) {
        panic!("{d}");
    }
}

/// One options page of the mailbox user against its lab capture; `Err` is the engine's refusal. The typed services' answers
/// are the ones of the lab capture (`GetObject` of the junk e-mail configuration of `ZZecp12a`, defaults), not a live call.
async fn render_options(path: &str, query: &str) -> Result<String, String> {
    let (_d, ctx) = user_roles("ZZecp12a").await;
    let dir = Path::new(DIR);
    let roles = super::EcpRoles { ctx: &ctx, client_dir: dir };
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let preload = |kind: &str, q: &str, _: &str, _: &str| -> Option<String> {
        if kind == "GetObjectService" && q.eq_ignore_ascii_case("/ecp/Security/JunkEmailConfiguration.svc") {
            let body = include_str!("../../tests/data/opt-junk-get.json");
            return body.trim().strip_prefix("{\"d\":").and_then(|b| b.strip_suffix('}')).map(str::to_owned);
        }
        None
    };
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path, query, user_name: "ZZecp12a", canary: "x", random: &rnd, preload: &preload };
    render_page(&env).map(|r| r.html).map_err(|e| e.0)
}

async fn compare_page(capture: &str, path: &str) {
    let Some(want) = available(capture) else { return };
    let got = render_options(path, "rfr=owa&exsvurl=1").await.unwrap_or_else(|e| panic!("refused: {e}"));
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    if let Some(d) = first_diff(&norm(&got), &norm(&want)) {
        panic!("{d}");
    }
}

#[tokio::test]
async fn block_or_allow_page_matches_the_lab_capture() {
    compare_page("o-blockorallow.body", "/ecp/Security/BlockOrAllow.aspx").await;
}

// ---- refusals: a layout or attribute the engine does not port is `Unsupported`, never a panic or made-up markup -----------

/// A copy of the operator's directory (symlinks) with `Security/BlockOrAllow.aspx` or `Security/JunkEmail.ascx` rewritten.
fn variant(page: Option<&dyn Fn(&str) -> String>, slab: Option<&dyn Fn(&str) -> String>) -> Option<tempfile::TempDir> {
    let src = Path::new(DIR);
    if !src.join("Security/JunkEmail.ascx").exists() {
        eprintln!("skipped: no operator files");
        return None;
    }
    let tmp = tempfile::tempdir().unwrap();
    for e in std::fs::read_dir(src).unwrap().flatten() {
        if e.file_name() != "Security" {
            std::os::unix::fs::symlink(e.path(), tmp.path().join(e.file_name())).unwrap();
        }
    }
    std::fs::create_dir(tmp.path().join("Security")).unwrap();
    for e in std::fs::read_dir(src.join("Security")).unwrap().flatten() {
        let name = e.file_name();
        let to = tmp.path().join("Security").join(&name);
        let edit = if name == "BlockOrAllow.aspx" { page } else if name == "JunkEmail.ascx" { slab } else { None };
        match edit {
            Some(f) => std::fs::write(to, f(&std::fs::read_to_string(e.path()).unwrap())).unwrap(),
            None => std::os::unix::fs::symlink(e.path(), to).unwrap(),
        }
    }
    Some(tmp)
}

async fn render_in(dir: &Path, query: &str, answer: Option<&str>) -> Result<String, String> {
    let (_d, ctx) = user_roles("ZZecp12a").await;
    let roles = super::EcpRoles { ctx: &ctx, client_dir: dir };
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let preload = |kind: &str, _: &str, _: &str, _: &str| -> Option<String> { if kind == "GetObjectService" { answer.map(str::to_owned) } else { None } };
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path: "/ecp/Security/BlockOrAllow.aspx", query, user_name: "ZZecp12a", canary: "x", random: &rnd, preload: &preload };
    render_page(&env).map(|r| r.html).map_err(|e| e.0)
}

const ANSWER: &str = "{\"__type\":\"JunkEmailConfigurationResults:ECP\",\"Output\":[]}";

fn slab_edit(from: &'static str, to: &'static str) -> impl Fn(&str) -> String {
    move |s: &str| {
        assert!(s.contains(from), "{from} not in the slab");
        s.replacen(from, to, 1)
    }
}

#[tokio::test]
async fn the_slab_renders_with_the_answer_and_is_refused_without_one() {
    let Some(t) = variant(None, None) else { return };
    let ok = render_in(t.path(), "rfr=owa", Some(ANSWER)).await.unwrap();
    assert!(ok.contains("JunkEmailConfigurationResults:ECP"), "the preloaded answer is the pane's JsonResults");
    // no answer of the service: the page is refused, no data is made up
    assert!(render_in(t.path(), "rfr=owa", None).await.unwrap_err().contains("did not answer"));
}

#[tokio::test]
async fn a_slab_the_user_lacks_the_roles_for_is_dropped_and_an_empty_table_is_refused() {
    let f = |s: &str| {
        // every alternative of the slab's `Roles` needs a role the user does not have
        let from = s.find("Roles=\"").unwrap() + 7;
        let to = from + s[from..].find('"').unwrap();
        format!("{}NoSuchRole,NoSuchRole+Mailbox{}", &s[..from], &s[to..])
    };
    let Some(t) = variant(None, Some(&f)) else { return };
    let e = render_in(t.path(), "rfr=owa", Some(ANSWER)).await.unwrap_err();
    assert!(e.contains("0 accessible slabs"), "{e}");
}

#[tokio::test]
async fn unported_attributes_and_layouts_are_refused() {
    type Case = (&'static str, bool, Box<dyn Fn(&str) -> String>, &'static str, &'static str);
    let cases: Vec<Case> = vec![
        ("close button of the slab", false, Box::new(slab_edit("IsPrimarySlab=\"True\"", "IsPrimarySlab=\"True\" ShowCloseButton=\"True\"")), "rfr=owa", "ShowCloseButton on a slab with a save method"),
        ("other feature set", false, Box::new(slab_edit("FeatureSet=\"Options\"", "FeatureSet=\"Unified\"")), "rfr=owa", "FeatureSet"),
        ("table attribute", true, Box::new(slab_edit("HelpId=\"BlockOrAllowPage\"", "HelpId=\"BlockOrAllowPage\" UseGlobalSaveButton=\"True\"")), "rfr=owa", "SlabTable attribute"),
        ("slab column", true, Box::new(slab_edit("<ecp:SlabRow  runat=\"server\">", "<ecp:SlabColumn runat=\"server\"></ecp:SlabColumn><ecp:SlabRow  runat=\"server\">")), "rfr=owa", "SlabTable content other than columns"),
        ("row attribute", true, Box::new(slab_edit("<ecp:SlabRow  runat=\"server\">", "<ecp:SlabRow  runat=\"server\" Width=\"5\">")), "rfr=owa", "SlabRow attribute"),
        ("properties attribute", false, Box::new(slab_edit("UrlRequiresId=\"false\"", "UrlRequiresId=\"false\" SaveMethod=\"X\"")), "rfr=owa", "Properties attribute"),
        ("properties needs an id", false, Box::new(slab_edit("UrlRequiresId=\"false\"", "UrlRequiresId=\"true\"")), "rfr=owa", "needs an id"),
        ("properties caption field", false, Box::new(slab_edit("CaptionTextField=\"\"", "CaptionTextField=\"Identity.DisplayName\"")), "rfr=owa", "Properties attribute"),
        ("an object identity in the query", false, Box::new(|s: &str| s.to_owned()), "rfr=owa&id=abc", "object identity"),
        ("inline editor read only", false, Box::new(slab_edit("CssClass=\"inlineEditorFormlet\"", "CssClass=\"inlineEditorFormlet\" ReadOnly=\"true\"")), "rfr=owa", "InlineEditor"),
        ("unknown regex", false, Box::new(slab_edit("Regex:EmailOrDomain", "Regex:NoSuchRegex")), "rfr=owa", "regex"),
        ("bad mandatory value", false, Box::new(slab_edit("MandatoryParam=\"true\" \r\n                    SetRoles=\"Set-MailboxJunkEmailConfiguration?ContactsTrusted", "MandatoryParam=\"yes\" \r\n                    SetRoles=\"Set-MailboxJunkEmailConfiguration?ContactsTrusted")), "rfr=owa", "MandatoryParam"),
        ("unknown strings group", false, Box::new(slab_edit("Strings:OwaOption.JunkEmailConfiguration", "Strings:NoGroup.JunkEmailConfiguration")), "rfr=owa", "Strings expression group"),
    ];
    for (name, on_page, edit, query, want) in cases {
        let t = if on_page { variant(Some(&*edit), None) } else { variant(None, Some(&*edit)) };
        let Some(t) = t else { return };
        match render_in(t.path(), query, Some(ANSWER)).await {
            Err(e) => assert!(e.contains(want), "{name}: refused for another reason: {e}"),
            Ok(_) => panic!("{name}: rendered although the engine does not port it"),
        }
    }
}

#[tokio::test]
async fn a_control_hidden_by_its_roles_has_no_binding() {
    // `NoRoleState="Hide"`: the control is hidden and takes no part in the bindings (Properties.ApplyRolesFilterRecursive)
    let f = slab_edit("SetRoles=\"Set-MailboxJunkEmailConfiguration?ContactsTrusted@W:Self\"", "NoRoleState=\"Hide\" SetRoles=\"NoSuchRole\"");
    let Some(t) = variant(None, Some(&f)) else { return };
    let page = render_in(t.path(), "rfr=owa", Some(ANSWER)).await.unwrap();
    assert!(!page.contains("ContactsTrustedCheckBox"), "the hidden control is not written or bound");
    assert!(page.contains("TrustedListsOnlyCheckBox"));
}

// ---- `showhelp=false` (EcpContentPage.OnPreInit; navigation always sends it): lab captures of `reatest2`, 2026-12-23 ------------------------------------

/// The page of the lab mailbox user `reatest2` (display name `REA Test reatest2`), the junk e-mail configuration being the lab's.
async fn render_reatest2(path: &str, query: &str) -> Result<String, String> {
    let (_d, ctx) = user_roles("reatest2").await;
    let dir = Path::new(DIR);
    let roles = super::EcpRoles { ctx: &ctx, client_dir: dir };
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let preload = |kind: &str, q: &str, _: &str, _: &str| -> Option<String> {
        if kind == "GetObjectService" && q.eq_ignore_ascii_case("/ecp/Security/JunkEmailConfiguration.svc") {
            let body = include_str!("../../tests/data/opt-junk-get.json");
            // the lab's answer of `ZZecp12a` with the identity of `reatest2` (the only per-user values)
            let body = body.replace("ZZecp12a", "reatest2").replace("54fbc8dd-f6cf-495b-b026-3df1bfeb2a68", "d4c3b104-6d73-4216-80bf-0555f7ba4a5b");
            return body.trim().strip_prefix("{\"d\":").and_then(|b| b.strip_suffix('}')).map(str::to_owned);
        }
        None
    };
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path, query, user_name: "REA Test reatest2", canary: "x", random: &rnd, preload: &preload };
    render_page(&env).map(|r| r.html).map_err(|e| e.0)
}

#[tokio::test]
async fn block_or_allow_with_showhelp_false_matches_the_lab_capture() {
    for (capture, query) in [("sh-BlockOrAllow.aspx.false.body", "showhelp=false&rfr=owa"), ("sh-BlockOrAllow.aspx.true.body", "rfr=owa")] {
        let Some(want) = available(capture) else { return };
        let got = render_reatest2("/ecp/Security/BlockOrAllow.aspx", query).await.unwrap_or_else(|e| panic!("refused: {e}"));
        if let Ok(o) = std::env::var("WF_OUT") {
            let _ = std::fs::write(format!("{o}.{capture}"), &got);
        }
        if let Some(d) = first_diff(&norm(&got), &norm(&want)) {
            panic!("{capture}: {d}");
        }
    }
}
