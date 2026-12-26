//! Slice 10 (mail flow): golden diffs of the pages against lab captures (`analysis/raw/ecp-captures`, git-ignored; skipped when
//! the operator files or the capture are absent).

use super::engine::Env;
use super::shell::render_page;
use super::tests::{first_diff, ex_ecp_strings, rnd, LabRoles};
use std::path::Path;

const DIR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";
const CAPS: &str = "/srv/exchange/analysis/raw/ecp-captures";

/// The lab user: `LabRoles` without the cloud cmdlets the lab's organization has no role for (`Get-MessageTrace`, the historical search).
struct MailFlowRoles;
impl super::authz::Roles for MailFlowRoles {
    fn is_in_role(&self, role: &str) -> bool {
        const CLOUD: [&str; 4] = ["Get-MessageTrace@", "Get-MessageTraceDetail@", "Start-HistoricalSearch", "Get-HistoricalSearch"];
        !CLOUD.iter().any(|c| role.contains(c)) && LabRoles.is_in_role(role)
    }
}

/// The lab bodies of this checkout (`analysis/live/ecp/bodies`).
fn bodies() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../analysis/live/ecp/bodies")
}

/// What the lab's typed services answered while the page rendered (`analysis/live/ecp/bodies`, without the `d` wrapper).
fn lab_preload(kind: &str, svc: &str, _: &str, _: &str) -> Option<String> {
    // the pane's own `JsonResults` of the captured edit page (what the lab's `GetObject` answered while it rendered)
    if kind == "DssCall" && svc.eq_ignore_ascii_case("ruleseditor/journalrules.svc") {
        let t = std::fs::read_to_string(Path::new(CAPS).join("p-jr-edit.body")).ok()?;
        let i = t.find("\"JsonResults\":")? + "\"JsonResults\":".len();
        let b = t.as_bytes();
        let mut end = i + 1;
        while b[end] != b'"' {
            end += if b[end] == b'\\' { 2 } else { 1 };
        }
        return serde_json::from_str(&t[i..=end]).ok();
    }
    // `ReceiveConnectors.OnLoad`: `GetServerDropDown`
    if kind == "GetList" && svc.contains("workflow=GetServerDropDown") {
        let t = std::fs::read_to_string(bodies().join("rc-servers.json")).ok()?;
        return Some(t.trim().strip_prefix("{\"d\":")?.strip_suffix('}')?.to_owned());
    }
    if kind != "GetObjectService" && kind != "DssCall" {
        return None;
    }
    let file = match svc.to_ascii_lowercase().trim_start_matches("/ecp/") {
        "ruleseditor/journalreportndrto.svc" => "ndr-get.json",
        _ => return None,
    };
    let t = std::fs::read_to_string(Path::new("/srv/exchange/analysis/live/ecp/bodies").join(file)).ok()?;
    Some(t.trim().strip_prefix("{\"d\":")?.strip_suffix('}')?.to_owned())
}

/// Renders `path?query` as the lab user.
fn render_lab(path: &str, query: &str) -> Option<Result<String, String>> {
    let dir = Path::new(DIR);
    if !dir.join("default.aspx").exists() || ex_ecp_strings(dir).is_none() {
        eprintln!("skipped: no operator files");
        return None;
    }
    let roles = MailFlowRoles;
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path, query, user_name: "svc-rea", canary: "x", random: &rnd, preload: &lab_preload };
    Some(render_page(&env).map(|r| r.html).map_err(|e| e.0))
}

/// The capture without what exmail's test does not reproduce: the canary and view state lines, the preloaded DDI answers.
fn norm(s: &str) -> String {
    let mut s = s.replace("\r\n", "\n").split('\n').filter(|l| !l.contains("name=\"ecpCanary\"") && !l.contains("name=\"__VIEWSTATE\"")).collect::<Vec<_>>().join("\n");
    for key in ["\"PreLoadResultsString\":\"", " vm-PreLoadResults=\""] {
        if let Some(i) = s.find(key) {
            let b = s.as_bytes();
            let mut j = i + key.len();
            while j < b.len() && b[j] != b'"' {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            let end = if key.starts_with('"') { j + 2 } else { j + 1 };
            let end = end.min(s.len());
            s.replace_range(i..end, "");
        }
    }
    s
}

fn golden(path: &str, query: &str, capture: &str) {
    let cap = Path::new(CAPS).join(capture);
    if !cap.exists() {
        eprintln!("skipped: no capture");
        return;
    }
    let Some(out) = render_lab(path, query) else { return };
    let got = out.unwrap_or_else(|e| panic!("{path}: {e}"));
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    let want = std::fs::read_to_string(cap).unwrap();
    if let Some(d) = first_diff(&norm(&got), &norm(&want)) {
        panic!("{path}: {d}");
    }
}

const AD_ID: &str = "d7b79be0-0d06-422f-8b31-26e92a13325a";

#[test]
fn accepted_domains_slab_matches_the_lab_capture() {
    golden("/ecp/AcceptedDomain/AcceptedDomains.slab", "", "p-ad-slab.body");
}

#[test]
fn accepted_domain_details_match_the_lab_capture() {
    golden("/ecp/AcceptedDomain/AcceptedDomainsDetails.aspx", &format!("id={AD_ID}"), "p-ad-details.body");
}

#[test]
fn edit_accepted_domain_matches_the_lab_capture() {
    golden("/ecp/AcceptedDomain/EditAcceptedDomain.aspx", &format!("pwmcid=1&id={AD_ID}&exsvurl=1"), "p-ad-edit.body");
}

#[test]
fn new_accepted_domain_matches_the_lab_capture() {
    golden("/ecp/AcceptedDomain/NewAcceptedDomain.aspx", "pwmcid=1&exsvurl=1", "p-ad-new.body");
}


/// Message trace (`Get-MessageTrace` is a cloud cmdlet: no role on premises): the lab answers `200` with the page frame and an empty slab.
#[test]
fn message_trace_slab_is_the_empty_frame_of_the_lab() {
    golden("/ecp/MessageTrace/MessageTrace.slab", "", "p-mt-slab.body");
}

#[test]
fn journal_rules_slab_matches_the_lab_capture() {
    golden("/ecp/RulesEditor/JournalRules.slab", "", "p-jr-slab.body");
}

#[test]
fn new_journal_rule_matches_the_lab_capture() {
    golden("/ecp/RulesEditor/NewJournalRule.aspx", "pwmcid=1&exsvurl=1", "p-jr-new.body");
}

const JR_ID: &str = "d4e7568f-4f43-4fc9-b9ed-13a99bb76fbe";

#[test]
fn edit_journal_rule_matches_the_lab_capture() {
    golden("/ecp/RulesEditor/EditJournalRule.aspx", &format!("pwmcid=1&id={JR_ID}&exsvurl=1"), "p-jr-edit.body");
}

#[test]
fn edit_journal_report_ndr_address_matches_the_lab_capture() {
    golden("/ecp/RulesEditor/EditJournalReportNdrAddress.aspx", "pwmcid=1&exsvurl=1", "p-ndr-edit.body");
}


#[test]
fn transport_rules_slab_matches_the_lab_capture() {
    golden("/ecp/RulesEditor/TransportRules.slab", "", "p-tr-slab.body");
}

// `NewTransportRule.aspx` against the lab capture reduced to exmail's catalogue: `tests_tr.rs`

#[test]
fn receive_connectors_slab_matches_the_lab_capture() {
    if !bodies().join("rc-servers.json").exists() {
        eprintln!("skipped: no lab body");
        return;
    }
    golden("/ecp/ConnectorMgmt/ReceiveConnectors.slab", "", "p-rc-slab.body");
}

#[test]
fn send_connectors_slab_matches_the_lab_capture() {
    golden("/ecp/ConnectorMgmt/SendConnectors.slab", "", "p-sc-slab.body");
}

#[test]
fn new_receive_connector_matches_the_lab_capture() {
    golden("/ecp/ConnectorMgmt/NewReceiveConnector.aspx", "pwmcid=1&exsvurl=1", "p-rc-new.body");
}

#[test]
fn new_send_connector_matches_the_lab_capture() {
    golden("/ecp/ConnectorMgmt/NewSendConnector.aspx", "pwmcid=1&exsvurl=1", "p-sc-new.body");
}

const RC_DEFAULT_FRONTEND: &str = "1685a7ac-5512-4824-9587-9d530d81c061";

#[test]
fn edit_receive_connector_matches_the_lab_capture() {
    golden("/ecp/ConnectorMgmt/EditReceiveConnector.aspx", &format!("pwmcid=1&id={RC_DEFAULT_FRONTEND}&exsvurl=1"), "p-rc-edit-defaultfront.body");
}

#[test]
fn receive_connector_details_match_the_lab_capture() {
    golden("/ecp/ConnectorMgmt/ViewReceiveConnectorDetails.aspx", &format!("id={RC_DEFAULT_FRONTEND}"), "p-rc-view-defaultfront.body");
}

#[test]
fn connector_entry_dialogs_match_the_lab_captures() {
    for (page, query, capture) in [
        ("IPAddressEntry", "new=true&title=PWTRAS&caption=NIAE&pwmcid=1&exsvurl=1", "p-ip-new.body"),
        ("IPAddressEntry", "new=false&title=PWTRAS&caption=EIAE&pwmcid=1&exsvurl=1", "p-ip-edit.body"),
        ("IPBindingEntry", "new=true&title=PWTNAB&caption=NIAE&pwmcid=1&exsvurl=1", "p-ipb-new.body"),
        ("IPBindingEntry", "new=false&title=PWTNAB&caption=EIAE&pwmcid=1&exsvurl=1", "p-ipb-edit.body"),
        ("AddressSpaceEntry", "new=true&pwmcid=1&exsvurl=1", "p-as-new.body"),
        ("DomainEntry", "new=true&pwmcid=1&exsvurl=1", "p-dom-new.body"),
    ] {
        golden(&format!("/ecp/ConnectorMgmt/{page}.aspx"), query, capture);
    }
}

const SC_ZZ: &str = "86b8c4c6-a668-417a-9110-2c7c58761f88";

#[test]
fn edit_send_connector_matches_the_lab_capture() {
    golden("/ecp/ConnectorMgmt/EditSendConnector.aspx", &format!("pwmcid=1&id={SC_ZZ}&exsvurl=1"), "p-sc-edit-zz.body");
}

#[test]
fn send_connector_details_match_the_lab_capture() {
    golden("/ecp/ConnectorMgmt/ViewSendConnectorDetails.aspx", &format!("id={SC_ZZ}"), "p-sc-view-zz.body");
}

/// `showhelp=false` (`EcpContentPage.OnPreInit`; the navigation always sends it): the pages whose primary slab hides its caption and
/// publishes `window.getHelpLink`. Lab captures of `svc-rea`, 2026-12-23 (`sh-<page>.{true,false}.body`).
#[test]
fn pages_with_showhelp_false_match_the_lab_captures() {
    for (page, path) in [
        ("ReceiveConnectors.aspx", "/ecp/ConnectorMgmt/ReceiveConnectors.aspx"),
        ("SendConnectors.aspx", "/ecp/ConnectorMgmt/SendConnectors.aspx"),
        ("PublicFoldersMailboxes.aspx", "/ecp/PublicFolders/PublicFoldersMailboxes.aspx"),
    ] {
        golden(path, "", &format!("sh-{page}.true.body"));
        golden(path, "showhelp=false", &format!("sh-{page}.false.body"));
    }
}
