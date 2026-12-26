//! Slice 9b: the permission pages against the lab captures (`analysis/raw/ecp-captures/p9-*.body`, never committed).

use super::engine::{Env, StringTable};
use super::shell::render_page;
use super::tests::LabRoles;
use std::path::Path;

const DIR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";
const CAPS: &str = "/srv/exchange/analysis/raw/ecp-captures";
const RG: &str = "5fa286d0-443d-4ecb-83c5-b2181b3cfe89";
const POL: &str = "e8932c4d-b7c4-4ed9-a21e-f90f7d5f849d";

fn rnd(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 + 3) as u8).collect()
}

fn page(path: &str, query: &str, lenient: bool, pre: &dyn Fn(&str, &str, &str, &str) -> Option<String>) -> Option<(Result<String, String>, Vec<String>)> {
    let dir = Path::new(DIR);
    if !dir.join("default.aspx").exists() || crate::resources::strings(dir, "en-US", "Strings", "Loading").is_none() {
        eprintln!("skipped: no operator files");
        return None;
    }
    super::engine::LENIENT_ON.with(|l| l.set(lenient));
    super::engine::LENIENT.with(|l| l.borrow_mut().clear());
    let roles = LabRoles;
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let _: &dyn StringTable = &real;
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path, query, user_name: "svc-rea", canary: "x", random: &rnd, preload: pre };
    let out = render_page(&env).map(|r| r.html).map_err(|e| e.0);
    let left = super::engine::LENIENT.with(|l| l.borrow().clone());
    super::engine::LENIENT_ON.with(|l| l.set(false));
    Some((out, left))
}

/// The JSON a service answered, without the `d` wrapper of the web route.
fn lab_json(file: &str) -> Option<String> {
    let t = std::fs::read_to_string(Path::new(CAPS).join(file)).ok()?;
    Some(t.trim().strip_prefix("{\"d\":")?.strip_suffix('}')?.to_owned())
}

/// `JsonResults` of the pane in a captured page (the script literal, unescaped).
fn page_json(cap: &str) -> Option<String> {
    let t = std::fs::read_to_string(Path::new(CAPS).join(format!("p9-pg-{cap}.body"))).ok()?;
    let i = t.find("\"JsonResults\":")? + "\"JsonResults\":".len();
    let mut end = i + 1;
    let b = t.as_bytes();
    while b[end] != b'"' {
        end += if b[end] == b'\\' { 2 } else { 1 };
    }
    serde_json::from_str(&t[i..=end]).ok()
}

/// What the lab's services answered while the page rendered (`DssCall`): the objects are the pane's own `JsonResults`, the lists are the
/// service captures `j9-*.json`.
fn preload(cap: &'static str) -> impl Fn(&str, &str, &str, &str) -> Option<String> {
    move |kind, svc, method, _| {
        if kind != "DssCall" {
            return None;
        }
        match (svc.to_ascii_lowercase().as_str(), method) {
            ("usersgroups/adminrolegroups.svc" | "usersgroups/roleassignmentpolicies.svc" | "usersgroups/viewadminrolegroups.svc", "GetObject" | "GetObjectForNew") => page_json(cap),
            ("usersgroups/enduserroles.svc", "GetList") => lab_json("j9-eur-list-pol.json"),
            ("usersgroups/managementscopes.svc", "GetList") => lab_json("j9-scopes-list.json"),
            _ => None,
        }
    }
}

fn golden(cap: &'static str, path: &str, query: &str) {
    let capf = Path::new(CAPS).join(format!("p9-pg-{cap}.body"));
    if !capf.exists() {
        eprintln!("skipped: no capture {cap}");
        return;
    }
    let pre = preload(cap);
    let Some((out, left)) = page(path, query, false, &pre) else { return };
    assert!(left.is_empty(), "{cap}: {left:?}");
    let got = norm(&super::tests::edit_norm(&out.unwrap_or_else(|e| panic!("{cap}: {e}"))));
    let want = norm(&super::tests::edit_norm(&std::fs::read_to_string(capf).unwrap()));
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(format!("{o}-{cap}.html"), &got);
        let _ = std::fs::write(format!("{o}-{cap}.want"), &want);
    }
    assert_eq!(super::tests::first_diff(&got, &want), None, "{cap}");
}

fn dlg(cap: &'static str, name: &str, id: Option<&str>) {
    let q = match id {
        Some(i) => format!("pwmcid=1&id={i}&exsvurl=1"),
        None => "pwmcid=1&exsvurl=1".to_owned(),
    };
    golden(cap, &format!("/ecp/UsersGroups/{name}.aspx"), &q);
}

/// The lab's captures start without the master page's blank lines and use `\n`.
fn norm(s: &str) -> String {
    // the lab's capture tool lost the left-to-right mark of `DecodedDirectionMark` (it reads `?`)
    s.replace('\r', "").replace('\u{200e}', "?").trim().to_owned()
}

fn golden_slab(name: &str, cap: &str) {
    let capf = Path::new(CAPS).join(cap);
    if !capf.exists() {
        eprintln!("skipped: no capture {cap}");
        return;
    }
    let Some((out, left)) = page(&format!("/ecp/UsersGroups/{name}.slab"), "exsvurl=1", false, &super::engine::no_preload) else { return };
    assert!(left.is_empty(), "{name}: {left:?}");
    let got = norm(&super::tests::edit_norm(&out.unwrap_or_else(|e| panic!("{name}: {e}"))));
    let want = norm(&super::tests::edit_norm(&std::fs::read_to_string(capf).unwrap()));
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(format!("{o}-{name}.html"), &got);
        let _ = std::fs::write(format!("{o}-{name}.want"), &want);
    }
    // exmail has no asynchronous GetList manager: the list view does not carry `PreLoadResultsString`
    let strip = |s: &str| s.lines().map(|l| l.to_owned()).collect::<Vec<_>>().join("\n");
    assert_eq!(super::tests::first_diff(&strip(&got), &strip(&want)), None, "{name}");
}

#[test]
fn admin_role_groups_slab_matches_the_lab_capture() {
    golden_slab("AdminRoleGroups", "p9-pg-rg-slab.body");
}

#[test]
fn role_assignment_policies_slab_matches_the_lab_capture() {
    golden_slab("RoleAssignmentPolicies", "p9-pg-pol-slab.body");
}

#[test]
fn new_admin_role_group_matches_the_lab_capture() {
    dlg("rg-new", "NewAdminRoleGroup", None);
}

#[test]
fn copy_admin_role_group_matches_the_lab_capture() {
    dlg("rg-copy", "CopyAdminRoleGroup", Some(RG));
}

#[test]
fn edit_admin_role_group_matches_the_lab_capture() {
    dlg("rg-edit", "EditAdminRoleGroup", Some(RG));
}

#[test]
fn view_admin_role_group_matches_the_lab_capture() {
    dlg("rg-view", "ViewAdminRoleGroupDetails", Some(RG));
}

#[test]
fn new_role_assignment_policy_matches_the_lab_capture() {
    dlg("pol-new", "NewRoleAssignmentPolicy", None);
}

#[test]
fn edit_role_assignment_policy_matches_the_lab_capture() {
    dlg("pol-edit", "EditRoleAssignmentPolicy", Some(POL));
}

#[test]
fn view_role_assignment_policy_matches_the_lab_capture() {
    dlg("pol-view", "ViewRoleAssignmentPolicy", Some(POL));
}
