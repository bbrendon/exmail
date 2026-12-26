//! The picker pages (`Pickers/*.aspx` and the other `PickerForm`/`PopupForm` pages) against the lab captures
//! (`analysis/raw/ecp-captures/pk-*.body`, `pk2-*.body`). Normalised: the canary line (`edit_norm`) and the line ends (the captures were
//! read in text mode: LF).

use super::engine::Env;
use super::shell::render_page;
use super::tests::{LabRoles, edit_norm, ex_ecp_strings, first_diff, rnd};
use std::path::Path;

const DIR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";
const CAPS: &str = "/srv/exchange/analysis/raw/ecp-captures";

/// `(page, query, capture)`: the pages as the lab answered them with `pwmcid=1&exsvurl=1&mode=multiple`.
fn pages() -> Vec<(String, String, String)> {
    let all = [
        "CertMgmt/ServerPicker", "ConnectorMgmt/ServerPicker", "DLPPolicy/PolicyPicker", "EmailAddressPolicy/PreviewPicker", "Pickers/AcceptedDomainPicker", "Pickers/AdminPicker", "Pickers/AdUserPicker",
        "Pickers/AllowedSenderPicker", "Pickers/ApplyToPicker", "Pickers/ArbitrationMailboxPicker", "Pickers/BypassModerationPicker", "Pickers/CustomizedADUserPicker", "Pickers/DeliveryReportPicker",
        "Pickers/DiscoveryMailboxPicker", "Pickers/EsoPicker", "Pickers/ExtendedMailboxPicker", "Pickers/FullAccessPicker", "Pickers/GroupPicker", "Pickers/GroupsDelegationPicker",
        "Pickers/JournalRecipientPicker", "Pickers/JournalReportNdrPicker", "Pickers/MailboxDatabasePicker", "Pickers/MailboxPicker", "Pickers/MailUserAndMailboxPicker", "Pickers/MailUserPicker",
        "Pickers/ManagementRolePicker", "Pickers/ManagerPicker", "Pickers/MasterAccountPicker", "Pickers/MemberPicker", "Pickers/MobileMailboxPolicyPicker", "Pickers/ModeratorPicker",
        "Pickers/OfflineAddressBookPicker", "Pickers/OwnerPicker", "Pickers/PublicFolderPermissionPicker", "Pickers/RecipientPicker", "Pickers/ResourceDelegatesPicker", "Pickers/RetentionPolicyTagPicker",
        "Pickers/RoleGroupPicker", "Pickers/SearchMailboxPicker", "Pickers/SecurityGroupPicker", "Pickers/SecurityPrincipalPicker", "Pickers/SendAsPicker", "Pickers/SendOnBehalfOfPicker",
        "Pickers/SharedMailboxMemberPicker", "Pickers/SourceMailboxPicker", "Pickers/SourcePublicFolderPicker", "Pickers/ThrottledUserPicker", "Pickers/UMMailboxPicker", "Pickers/UnifiedGroupMemberPicker",
        "Pickers/UnifiedGroupOwnerPicker", "Pickers/UnifiedGroupSendersPicker", "RulesEditor/ADAttribute", "RulesEditor/FindMe", "RulesEditor/RecordGreeting", "UsersGroups/AddProxyEmailAddress",
        "UsersGroups/EditProxyEmailAddress",
    ];
    all.iter().map(|p| (format!("/ecp/{p}.aspx"), "pwmcid=1&exsvurl=1&mode=multiple".to_owned(), format!("pk-{}.aspx-multiple.body", p.replace('/', "_")))).collect()
}

/// Renders a page as the lab user; unknown controls become empty nodes and are listed in the second result.
fn render(path: &str, query: &str) -> Option<(Result<String, String>, Vec<String>)> {
    let dir = Path::new(DIR);
    if !dir.join("default.aspx").exists() || ex_ecp_strings(dir).is_none() {
        return None;
    }
    super::engine::LENIENT_ON.with(|l| l.set(true));
    super::engine::LENIENT.with(|l| l.borrow_mut().clear());
    let roles = LabRoles;
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    // the answer of `AcceptedDomains.svc` the lab page preloaded (the service itself is tested in `tests/pickers.rs`)
    let domains = std::fs::read_to_string(Path::new(CAPS).join("pk-UsersGroups_AddProxyEmailAddress.aspx-multiple.body")).ok().and_then(|t| {
        let i = t.find("\"Results\":")? + "\"Results\":".len();
        let j = t[i..].find("}]}")? + i + 3;
        Some(t[i..j].to_owned())
    });
    let preload = |kind: &str, q: &str, _: &str, _: &str| -> Option<String> { if kind == "DssCall" && q.eq_ignore_ascii_case("organization/accepteddomains.svc") { domains.clone() } else { None } };
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path, query, user_name: "svc-rea", canary: "x", random: &rnd, preload: &preload };
    let out = render_page(&env).map(|r| r.html).map_err(|e| e.0);
    let left = super::engine::LENIENT.with(|l| l.borrow().clone());
    super::engine::LENIENT_ON.with(|l| l.set(false));
    Some((out, left))
}

fn norm(s: &str) -> String {
    edit_norm(&s.replace("\r\n", "\n"))
}

/// The pages of feature areas exmail does not have (`pickers::refused_feature`).
const REFUSED: &[&str] = &[
    "/ecp/Pickers/UMMailboxPicker.aspx", "/ecp/RulesEditor/FindMe.aspx", "/ecp/RulesEditor/RecordGreeting.aspx", "/ecp/Pickers/UnifiedGroupMemberPicker.aspx", "/ecp/Pickers/UnifiedGroupOwnerPicker.aspx",
    "/ecp/Pickers/UnifiedGroupSendersPicker.aspx", "/ecp/Pickers/MasterAccountPicker.aspx", "/ecp/Pickers/EsoPicker.aspx", "/ecp/DLPPolicy/PolicyPicker.aspx", "/ecp/CertMgmt/ServerPicker.aspx",
    "/ecp/EmailAddressPolicy/PreviewPicker.aspx", "/ecp/Pickers/UMAutoAttendantPicker.aspx", "/ecp/Pickers/UMDialPlanPicker.aspx", "/ecp/Pickers/UMIPGatewayPicker.aspx", "/ecp/Pickers/UMMailboxPolicyPicker.aspx",
    "/ecp/Pickers/UMDialingRuleGroupPicker.aspx", "/ecp/Pickers/OngoingUMDialingRuleGroupPicker.aspx", "/ecp/Hybrid/HybridDomainPicker.aspx", "/ecp/DLPPolicy/SensitiveInformationPicker.aspx",
];

/// Pages whose popup form is not a picker (the property page of a popup form: `Properties` without a service).
const NOT_YET: &[&str] = &["/ecp/RulesEditor/ADAttribute.aspx"];

#[test]
fn picker_pages_match_the_lab_captures() {
    for (path, query, cap) in pages().into_iter().filter(|(p, _, _)| !REFUSED.contains(&p.as_str()) && !NOT_YET.contains(&p.as_str())) {
        let Some((out, left)) = render(&path, &query) else { return };
        assert!(left.is_empty(), "{path}: unknown controls {left:?}");
        let Ok(want) = std::fs::read_to_string(Path::new(CAPS).join(&cap)) else { return };
        let got = norm(&out.unwrap_or_else(|e| panic!("{path}: {e}")));
        assert_eq!(first_diff(&got, &norm(&want)), None, "{path}");
    }
}

#[test]
fn pickers_of_missing_features_are_refused() {
    for p in REFUSED {
        let Some((out, _)) = render(p, "pwmcid=1&exsvurl=1&mode=multiple") else { return };
        assert!(out.is_err(), "{p} rendered");
    }
}

/// `PickerForm.OnLoad`: the `mode` value is parsed like `Enum.Parse(.., ignoreCase)`; the other query values the lab was asked for.
#[test]
fn picker_modes_and_options_match_the_lab_captures() {
    let cases = [
        ("/ecp/Pickers/MailboxPicker.aspx", "pwmcid=1&exsvurl=1&mode=single", "pk2-mb-single.body"),
        ("/ecp/Pickers/MailboxPicker.aspx", "pwmcid=1&exsvurl=1&mode=Single", "pk2-mb-Single.body"),
        ("/ecp/Pickers/MailboxPicker.aspx", "mode=MULTIPLE", "pk2-mb-MULTIPLE.body"),
        ("/ecp/Pickers/MailboxPicker.aspx", "mode=1", "pk2-mb-1.body"),
        ("/ecp/Pickers/MailboxPicker.aspx", "mode=single&allowtyping=t", "pk2-mb-typing.body"),
        ("/ecp/Pickers/MailboxPicker.aspx", "mode=multiple&allowtyping=t", "pk2-mb-typing-multi.body"),
        ("/ecp/Pickers/MemberPicker.aspx", "mode=multiple&groupPicker=g", "pk2-mem-g.body"),
        ("/ecp/Pickers/DeviceTypePicker.aspx", "pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_DeviceTypePicker.aspx-multiple.body"),
        ("/ecp/Pickers/DeviceModelPicker.aspx", "mode=single", "dcp-dm.body"),
        ("/ecp/Pickers/DeviceModelPicker.aspx", "mode=single&dt=iPhone", "dcp-dm-dt.body"),
        ("/ecp/Pickers/MemberPicker.aspx", "mode=single", "pk2-mem-single.body"),
        ("/ecp/Pickers/MailboxPicker.aspx", "mode=multiple&showhelp=false", "pk2-mb-showhelp.body"),
        ("/ecp/Pickers/AcceptedDomainPicker.aspx", "pwmcid=1&exsvurl=1&mode=single", "pk2-acc-single.body"),
        ("/ecp/Pickers/SecurityGroupPicker.aspx", "pwmcid=1&exsvurl=1&mode=single", "pk2-secgrp-single.body"),
        ("/ecp/Pickers/SecurityGroupPicker.aspx", "mode=multiple&filter=abc", "pk2-secgrp-filter.body"),
        ("/ecp/Pickers/MailboxDatabasePicker.aspx", "mode=multiple", "pk2-mdb-multi.body"),
        ("/ecp/Pickers/MailboxDatabasePicker.aspx", "mode=single", "pk2-mdb-single.body"),
        ("/ecp/Pickers/AdUserPicker.aspx", "mode=single", "pk2-adu-single.body"),
        ("/ecp/Pickers/RoleGroupPicker.aspx", "mode=single", "pk2-rolegrp-single.body"),
    ];
    for (path, query, cap) in cases {
        let Some((out, left)) = render(path, query) else { return };
        assert!(left.is_empty(), "{path}?{query}: unknown controls {left:?}");
        let Ok(want) = std::fs::read_to_string(Path::new(CAPS).join(cap)) else { return };
        let got = norm(&out.unwrap_or_else(|e| panic!("{path}?{query}: {e}")));
        assert_eq!(first_diff(&got, &norm(&want)), None, "{path}?{query}");
    }
    // a missing, empty or unknown `mode` is a `BadQueryParameterException` (400 `badqueryparameter`)
    for q in ["pwmcid=1&exsvurl=1", "mode=x", "mode=", "mode=single,,multiple", "mode=99999999999"] {
        let Some((out, _)) = render("/ecp/Pickers/MailboxPicker.aspx", q) else { return };
        assert_eq!(out.err().as_deref(), Some(super::pickers::BAD_QUERY), "{q}");
    }
}

/// Lists what is left of every page (run with `--ignored --nocapture`).
#[test]
#[ignore]
fn picker_gap_inventory() {
    for (path, query, cap) in pages() {
        let Some((out, left)) = render(&path, &query) else { return };
        let verdict = match &out {
            Err(e) => format!("REFUSED: {e}"),
            Ok(html) => {
                let want = std::fs::read_to_string(Path::new(CAPS).join(&cap)).unwrap_or_default();
                first_diff(&norm(html), &norm(&want)).unwrap_or_else(|| "EQUAL".into())
            }
        };
        let mut left = left;
        left.sort();
        left.dedup();
        eprintln!("== {path}: unknown controls {left:?}\n   {}", verdict.replace('\n', "\n   ").chars().take(900).collect::<String>());
    }
}

/// Writes the rendered page of `WF_PAGE` (a `pages()` entry) to `WF_OUT` (debugging aid).
#[test]
#[ignore]
fn picker_dump() {
    let (Ok(p), Ok(o)) = (std::env::var("WF_PAGE"), std::env::var("WF_OUT")) else { return };
    let Some((path, query, _)) = pages().into_iter().find(|(x, _, _)| *x == p) else { return };
    let query = std::env::var("WF_QUERY").unwrap_or(query);
    let Some((out, _)) = render(&path, &query) else { return };
    let _ = std::fs::write(o, norm(&out.unwrap_or_else(|e| format!("ERROR {e}"))));
}
