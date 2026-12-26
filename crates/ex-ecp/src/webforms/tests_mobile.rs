//! The mobile pages (`PhoneVoice/*`, `UsersGroups/EditMobileMailbox.aspx`) against the lab captures (`analysis/raw/ecp-captures/m-*.body`).

use super::authz::Roles;
use super::engine::Env;
use super::shell::render_page;
use super::tests::{LabRoles, edit_norm, ex_ecp_strings, first_diff, rnd};
use std::path::Path;

const DIR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";
const CAPS: &str = "/srv/exchange/analysis/raw/ecp-captures";
const POLICY: &str = "dc495226-006e-4e0d-ad58-73c874920042";

/// The lab user, whose role entries have no `Characteristic`/`QueryString` parameter on `Set-ActiveSyncDeviceAccessRule`: the controls of
/// `EditDeviceAccessRule.aspx` that need them are RBAC-disabled (the `LabRoles` table grants every parameter).
struct MobileLabRoles;
impl Roles for MobileLabRoles {
    fn is_in_role(&self, role: &str) -> bool {
        !role.starts_with("Set-ActiveSyncDeviceAccessRule?Characteristic") && LabRoles.is_in_role(role)
    }
}

/// `(path, query, capture)` of every page of the slice.
fn pages() -> Vec<(&'static str, String, &'static str)> {
    vec![
        ("/ecp/PhoneVoice/ActiveSyncAccess.aspx", String::new(), "m-ActiveSyncAccess.body"),
        ("/ecp/PhoneVoice/MobileDevicePolicies.slab", String::new(), "m-MobileDevicePolicies-slab.body"),
        ("/ecp/PhoneVoice/ActiveSyncSettings.slab", String::new(), "m-ActiveSyncSettings-slab.body"),
        ("/ecp/PhoneVoice/QuarantinedDevices.slab", String::new(), "m-QuarantinedDevices-slab.body"),
        ("/ecp/PhoneVoice/DeviceAccessRules.slab", String::new(), "m-DeviceAccessRules-slab.body"),
        ("/ecp/PhoneVoice/NewMobileDeviceMailboxPolicy.aspx", String::new(), "m-NewMobileDeviceMailboxPolicy-aspx.body"),
        ("/ecp/PhoneVoice/EditMobileDeviceMailboxPolicy.aspx", format!("id={POLICY}"), "m-EditMobileDeviceMailboxPolicy-aspx-id.body"),
        ("/ecp/PhoneVoice/ViewMobileDevicePolicyDetails.aspx", format!("id={POLICY}"), "m-ViewMobileDevicePolicyDetails-aspx-id.body"),
        ("/ecp/PhoneVoice/EditActiveSyncSettings.aspx", String::new(), "m-EditActiveSyncSettings-aspx.body"),
        ("/ecp/PhoneVoice/NewDeviceAccessRule.aspx", String::new(), "m-NewDeviceAccessRule-aspx.body"),
        ("/ecp/PhoneVoice/EditDeviceAccessRule.aspx", "id=x".into(), "m-EditDeviceAccessRule-aspx-id.body"),
    ]
}

/// Renders a page as the lab user; unknown controls become empty nodes and are listed in the second result.
fn render(path: &str, query: &str) -> Option<(Result<String, String>, Vec<String>)> {
    let dir = Path::new(DIR);
    if !dir.join("default.aspx").exists() || ex_ecp_strings(dir).is_none() {
        return None;
    }
    super::engine::LENIENT_ON.with(|l| l.set(true));
    super::engine::LENIENT.with(|l| l.borrow_mut().clear());
    let roles = MobileLabRoles;
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    // the lab's answers of the typed services (`GetObject` of `Properties.OnPreRender`)
    let preload = |kind: &str, q: &str, a: &str, _: &str| -> Option<String> {
        // `Properties.OnPreRender` of a typed service: `GetObject(null)`, `GetObjectForNew(null)` (null for a null identity)
        if kind == "DssCall" && q.eq_ignore_ascii_case("phonevoice/deviceaccessrules.svc") && a.eq_ignore_ascii_case("GetObjectForNew") {
            return Some("null".to_owned());
        }
        // `EditDeviceAccessRule.aspx?id=x`: the lab's answer for a rule that does not exist (the service golden tests cover the answer itself;
        // the page test takes the string the lab embedded in the page)
        if kind == "DssCall" && q.eq_ignore_ascii_case("phonevoice/deviceaccessrules.svc") && a.eq_ignore_ascii_case("GetObject") {
            let page = std::fs::read_to_string(Path::new(CAPS).join("m-EditDeviceAccessRule-aspx-id.body")).ok()?;
            let from = page.find("\"JsonResults\":")? + "\"JsonResults\":".len();
            let mut end = from + 1;
            let b = page.as_bytes();
            while end < b.len() && b[end] != b'"' {
                end += if b[end] == b'\\' { 2 } else { 1 };
            }
            return serde_json::from_str::<String>(&page[from..=end]).ok();
        }
        let file = match (kind, q.to_ascii_lowercase().as_str()) {
            ("GetObjectService", "/ecp/phonevoice/activesyncsettings.svc") | ("DssCall", "phonevoice/activesyncsettings.svc") => "m11b-as-get.json",
            _ => return None,
        };
        let body = std::fs::read_to_string(Path::new(CAPS).join(file)).ok()?;
        body.trim().strip_prefix("{\"d\":").and_then(|b| b.strip_suffix('}')).map(str::to_owned)
    };
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path, query, user_name: "svc-rea", canary: "x", random: &rnd, preload: &preload };
    let out = render_page(&env).map(|r| r.html).map_err(|e| e.0);
    let left = super::engine::LENIENT.with(|l| l.borrow().clone());
    super::engine::LENIENT_ON.with(|l| l.set(false));
    Some((out, left))
}

/// The pages that equal the lab capture (apart from the canary and the preloaded DDI answers, see `edit_norm`) and render without the
/// test-only leniency.
const PORTED: &[&str] = &[
    "/ecp/PhoneVoice/ActiveSyncAccess.aspx",
    "/ecp/PhoneVoice/QuarantinedDevices.slab",
    "/ecp/PhoneVoice/DeviceAccessRules.slab",
    "/ecp/PhoneVoice/ActiveSyncSettings.slab",
    "/ecp/PhoneVoice/MobileDevicePolicies.slab",
    "/ecp/PhoneVoice/NewMobileDeviceMailboxPolicy.aspx",
    "/ecp/PhoneVoice/EditMobileDeviceMailboxPolicy.aspx",
    "/ecp/PhoneVoice/ViewMobileDevicePolicyDetails.aspx",
    "/ecp/PhoneVoice/EditActiveSyncSettings.aspx",
    "/ecp/PhoneVoice/NewDeviceAccessRule.aspx",
    "/ecp/PhoneVoice/EditDeviceAccessRule.aspx",
];

#[test]
fn ported_mobile_pages_match_the_lab_captures() {
    for (path, query, cap) in pages().into_iter().filter(|(p, _, _)| PORTED.contains(p)) {
        let Some((out, left)) = render(path, &query) else { return };
        assert!(left.is_empty(), "{path}: unknown controls {left:?}");
        let got = edit_norm(&out.unwrap_or_else(|e| panic!("{path}: {e}")));
        let want = edit_norm(&std::fs::read_to_string(Path::new(CAPS).join(cap)).unwrap_or_default());
        assert_eq!(first_diff(&got, &want), None, "{path}");
    }
}

/// Lists what is left of every page (run with `--ignored --nocapture`).
#[test]
#[ignore]
fn mobile_gap_inventory() {
    for (path, query, cap) in pages() {
        let Some((out, left)) = render(path, &query) else { return };
        let verdict = match &out {
            Err(e) => format!("REFUSED: {e}"),
            Ok(html) => {
                let want = std::fs::read_to_string(Path::new(CAPS).join(cap)).unwrap_or_default();
                first_diff(&edit_norm(html), &edit_norm(&want)).unwrap_or_else(|| "EQUAL".into())
            }
        };
        let mut left = left;
        left.sort();
        left.dedup();
        eprintln!("== {path}: unknown controls {left:?}\n   {}", verdict.replace('\n', "\n   ").chars().take(900).collect::<String>());
    }
}

/// `PhoneVoice/ActiveSyncAccess.aspx?showhelp=false` (a table of several read-only slabs, `slabtable.rs`): what changes against the page
/// with the help is what changes in the lab's pair of captures (`sh-ActiveSyncAccess.aspx.{true,false}.body`, `svc-rea`, 2026-12-23):
/// the table's caption panel is replaced by the hidden help control (it takes `ctl02`, so the frames are renumbered from `ctl03`), the
/// content panel loses `topSpc`, and `window.getHelpLink` is published.
#[test]
fn active_sync_access_with_showhelp_false_changes_what_the_lab_changes() {
    let (Ok(lab_true), Ok(lab_false)) = (std::fs::read_to_string(Path::new(CAPS).join("sh-ActiveSyncAccess.aspx.true.body")), std::fs::read_to_string(Path::new(CAPS).join("sh-ActiveSyncAccess.aspx.false.body"))) else {
        eprintln!("skipped: no capture");
        return;
    };
    let page = "/ecp/PhoneVoice/ActiveSyncAccess.aspx";
    let (Some((Ok(got_true), _)), Some((Ok(got_false), _))) = (render(page, ""), render(page, "showhelp=false")) else {
        eprintln!("skipped: no operator files or not rendered");
        return;
    };
    let delta = |a: &str, b: &str| -> Vec<String> {
        let keep = |l: &str| l.contains("CaptionPanel") || l.contains("HelpLink") || l.contains("getHelpLink") || l.contains("helpLink") || l.contains("slbTblCtnPnl") || l.contains("<form method");
        let set: std::collections::HashSet<&str> = b.lines().collect();
        a.lines().filter(|l| keep(l) && !set.contains(l)).map(str::to_owned).collect()
    };
    let (g1, g2) = (delta(&got_true, &got_false), delta(&got_false, &got_true));
    let (w1, w2) = (delta(&lab_true, &lab_false), delta(&lab_false, &lab_true));
    assert!(!g1.is_empty() && !g2.is_empty());
    assert_eq!(g2, w2, "lines only with the help hidden");
    // the lines of the frames carry the renumbered ids; compare the table's own lines
    let own = |v: &[String]| -> Vec<String> { v.iter().filter(|l| l.contains("slbTblCtnPnl") || l.contains("helpLink") || l.contains("HelpLink") || l.contains("<form")).cloned().collect() };
    assert_eq!(own(&g1), own(&w1), "lines only with the help shown");
}
