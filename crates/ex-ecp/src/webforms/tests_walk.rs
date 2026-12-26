//! Pages of the real-browser walk (slice `ecpwalkC`) against the lab captures `analysis/raw/ecp-captures/w-*.body` (administrator
//! `svc-rea`, `?showhelp=false` as the navigation appends it) and `o2-*` (a ZZ mailbox user). The tests skip when the operator files
//! or the capture are absent.
//!
//! Normalised: the canary, `__VIEWSTATE`, the GUID in the id of a watermark extender (`new Guid()` per request).

use super::authz::Roles;
use super::engine::Env;
use super::shell::render_page;
use super::tests::{LabRoles, edit_norm, ex_ecp_strings, first_diff, rnd};
use std::path::Path;

const DIR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";
const CAPS: &str = "/srv/exchange/analysis/raw/ecp-captures";
const SERVER_DROP_DOWN: &str = r#"{"__type":"JsonDictionaryOfanyTypeResults:ECP","Cmdlets":["Get-ClientAccessService"],"ErrorRecords":[],"Informations":[],"IsDDIEnabled":false,"Warnings":[],"Output":[{"__type":"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel","Fqdn":"texch.contoso.com"}]}"#;
const MBX: &str = "2f5a465b-6ac4-4c58-8761-7ffb246c3771";

fn guid_norm(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("watermarkBehavior") {
        let end = i + "watermarkBehavior".len();
        out.push_str(&rest[..end]);
        rest = &rest[end..];
        let b = rest.as_bytes();
        let is_guid = b.len() >= 36 && rest[..36].chars().enumerate().all(|(k, ch)| if [8, 13, 18, 23].contains(&k) { ch == '-' } else { ch.is_ascii_hexdigit() });
        if is_guid {
            out.push_str("GUID");
            rest = &rest[36..];
        }
    }
    out.push_str(rest);
    out
}

/// The lab user's roles: the dummy cmdlets of the markup (`Set-DummyVirtualDirectory`, no role has them) are denied.
struct WalkRoles;
impl Roles for WalkRoles {
    fn is_in_role(&self, role: &str) -> bool {
        !role.contains("Set-DummyVirtualDirectory") && LabRoles.is_in_role(role)
    }
}

fn render(path: &str, query: &str) -> Option<Result<String, String>> {
    let dir = Path::new(DIR);
    if !dir.join("default.aspx").exists() || ex_ecp_strings(dir).is_none() {
        return None;
    }
    let roles = WalkRoles;
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    // the server list of the virtual directory slab, as the lab's `GetServerDropDown` answered it
    let preload = |_: &str, q: &str, _: &str, _: &str| -> Option<String> {
        if q.is_empty() {
            return Some(r#"{"TimeFormat":"h:mm tt"}"#.to_owned());
        }
        (q == "schema=VirtualDirectory&workflow=GetServerDropDown").then(|| SERVER_DROP_DOWN.to_owned())
    };
    let env = Env { client_dir: dir, strings: &real, roles: &roles as &dyn Roles, build: "15.2.2562.57", culture: "en-US", path, query, user_name: "svc-rea", canary: "x", random: &rnd, preload: &preload };
    Some(render_page(&env).map(|r| r.html).map_err(|e| e.0))
}

thread_local! {
    static FAILS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Collects the differences of a test's pages and fails once at the end.
pub(super) fn done() {
    let f = FAILS.with(|f| std::mem::take(&mut *f.borrow_mut()));
    assert!(f.is_empty(), "{}", f.join("\n"));
}

/// `ctlNN` of the unnamed controls after literal runs: the engine does not count the literal runs (see `rules.rs`), so a page with many of
/// them only equals the lab up to these numbers (the ids stay unique and the references stay consistent).
fn ctl_norm(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("_ctl") {
        out.push_str(&rest[..i + 4]);
        rest = &rest[i + 4..];
        let n = rest.bytes().take_while(u8::is_ascii_digit).count();
        if n >= 2 {
            out.push('N');
            rest = &rest[n..];
        }
    }
    out.push_str(rest);
    out
}

pub(super) fn check(path: &str, query: &str, cap: &str) {
    check_with(path, query, cap, false);
}

fn check_with(path: &str, query: &str, cap: &str, ctl: bool) {
    let Ok(want) = std::fs::read_to_string(Path::new(CAPS).join(cap)) else { return };
    let Some(got) = render(path, query) else { return };
    let got = match got {
        Ok(g) => g,
        Err(e) => {
            FAILS.with(|f| f.borrow_mut().push(format!("{path}: refused: {e}")));
            return;
        }
    };
    let (mut g, mut w) = (guid_norm(&edit_norm(&got)), guid_norm(&edit_norm(&want)));
    if ctl {
        (g, w) = (ctl_norm(&g), ctl_norm(&w));
    }
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    if let Some(d) = first_diff(&g, &w) {
        FAILS.with(|f| f.borrow_mut().push(format!("{path}: {d}")));
    }
}

#[test]
fn bulk_edit_vdir_pages_match_the_lab() {
    for (n, cap) in [("Autodiscover", "Autodiscover"), ("EAS", "EAS"), ("ECP", "ECP"), ("EWS", "EWS"), ("Mapi", "Mapi"), ("OAB", "OAB"), ("Owa", "Owa"), ("Powershell", "Powershell")] {
        check(&format!("/ecp/VDirMgmt/BulkEdit{n}VDir.aspx"), "showhelp=false", &format!("w-Bulk{cap}.body"));
    }
    check("/ecp/VDirMgmt/BulkEditExternalUrl.aspx", "showhelp=false", "w-BulkExtUrl.body");
    check("/ecp/VDirMgmt/BulkEditMixedVDir.aspx", "showhelp=false", "w-BulkMixedV.body");
    done();
}

#[test]
fn bulk_edit_mailbox_pages_match_the_lab() {
    check("/ecp/BulkEdit/bulkeditmixed.aspx", "showhelp=false", "w-bulkeditmixed.body");
    check("/ecp/BulkEdit/bulkeditmailbox.aspx", "showhelp=false", "w-bulkeditmailbox.body");
    done();
}

#[test]
fn groups_tab_and_email_address_dialog_match_the_lab() {
    check("/ecp/UsersGroups/DistributionGroups.aspx", "", "w-DistributionGroups.body");
    check("/ecp/UsersGroups/AddEmaiLAddress.aspx", "showhelp=false", "w-AddEmail.body");
    done();
}

#[test]
fn mailbox_details_pane_matches_the_lab() {
    check_with("/ecp/UsersGroups/ViewUserMailboxDetails.aspx", &format!("id={MBX}"), "w-ViewUserMbx.body", true);
    done();
}

/// Exploration for the triage of `analysis/114`: the refusal of every page of the walk list (`WALK_URLS`, one path per line) under the lab roles.
/// Not a check: it only prints (`cargo nextest run ... --run-ignored all --no-capture`).
#[test]
#[ignore]
fn list_refusals_of_the_walk_pages() {
    let Ok(urls) = std::env::var("WALK_URLS").and_then(|p| std::fs::read_to_string(p).map_err(|_| std::env::VarError::NotPresent)) else { return };
    for u in urls.lines() {
        let (p, q) = u.split_once('?').unwrap_or((u, ""));
        match render(p, q) {
            Some(Ok(_)) => println!("WALK ok {u}"),
            Some(Err(e)) => println!("WALK refused {u}\t{e}"),
            None => println!("WALK none {u}"),
        }
    }
}

/// A mailbox user without admin roles: the role claims of `LabRoles` that name the mailbox hold for this one.
struct UserRoles;
impl Roles for UserRoles {
    fn is_in_role(&self, role: &str) -> bool {
        role.split('+').all(|p| matches!(p, "Mailbox" | "!LiveID" | "!Impersonated") || LabRoles.is_in_role(p))
    }
}

/// `PersonalSettings/Password.aspx` as a `ZZ` mailbox user (the administrator of the lab gets the 403 page).
#[test]
fn change_password_page_matches_the_lab() {
    let dir = Path::new(DIR);
    let Ok(want) = std::fs::read_to_string(Path::new(CAPS).join("ec-Password-user.body")) else { return };
    if !dir.join("default.aspx").exists() || ex_ecp_strings(dir).is_none() {
        return;
    }
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let env = Env { client_dir: dir, strings: &real, roles: &UserRoles, build: "15.2.2562.57", culture: "en-US", path: "/ecp/PersonalSettings/Password.aspx", query: "showhelp=false", user_name: "ZZecpcontrols", canary: "x", random: &rnd, preload: &super::engine::no_preload };
    let got = render_page(&env).expect("renders").html;
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    if let Some(d) = first_diff(&guid_norm(&edit_norm(&got)), &guid_norm(&edit_norm(&want))) {
        panic!("{d}");
    }
}

/// The read-only boxes of the details pane for a browser: `ec-ViewUserMbx-ua.body` is the lab page asked with Edge's `User-Agent`
/// (the other captures were asked without one and get ASP.NET's downlevel rendering, which drops `BorderStyle`).
#[test]
fn a_browser_gets_the_borderless_boxes_of_the_details_pane() {
    let dir = Path::new(DIR);
    let Ok(want) = std::fs::read_to_string(Path::new(CAPS).join("ec-ViewUserMbx-ua.body")) else { return };
    if !dir.join("default.aspx").exists() || ex_ecp_strings(dir).is_none() {
        return;
    }
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let query = "showhelp=false&id=e71e1a00-e7b4-4ee6-a151-2173baf3e8e4";
    let env = Env { client_dir: dir, strings: &real, roles: &WalkRoles, build: "15.2.2562.57", culture: "en-US", path: "/ecp/UsersGroups/ViewUserMailboxDetails.aspx", query, user_name: "svc-rea", canary: "x", random: &rnd, preload: &super::engine::no_preload };
    let got = super::shell::render_page_for(&env, super::browser::Browser::from_user_agent(super::browser::EDGE)).expect("renders").html;
    // `id` and `style` of every read-only box
    let boxes = |s: &str| -> Vec<(String, String)> {
        let attr = |t: &str, n: &str| t.split_once(&format!(" {n}=\"")).and_then(|(_, r)| r.split_once('"')).map(|(v, _)| v.to_owned()).unwrap_or_default();
        s.split("<input").skip(1).filter_map(|t| t.split_once('>').map(|(t, _)| t)).filter(|t| t.contains("readonly=")).map(|t| (attr(t, "id").rsplit('_').next().unwrap_or_default().to_owned(), attr(t, "style"))).collect()
    };
    let want = boxes(&want);
    assert!(want.len() > 5 && want.iter().any(|(_, s)| s == "border-style:None;"), "{want:?}");
    assert_eq!(boxes(&got), want);
}

#[test]
fn single_dialog_controls_match_the_lab() {
    check("/ecp/UsersGroups/EditCustomAttributes.aspx", "showhelp=false", "ec-EditCustomAttributes.body");
    check("/ecp/RulesEditor/ADAttribute.aspx", "showhelp=false", "ec-ADAttribute.body");
    check("/ecp/PublicFolders/NewPublicFolderPermission.aspx", "showhelp=false", "ec-NewPublicFolderPermission.body");
    check("/ecp/BulkEdit/customattributes.aspx", "showhelp=false", "ec-BulkCustomAttributes.body");
    done();
}

/// The same controls for a browser (`Ctx.uplevel`): only the tags these controls write, the rest of the uplevel page is not theirs.
#[test]
fn single_dialog_controls_for_a_browser_match_the_lab() {
    let dir = Path::new(DIR);
    if !dir.join("default.aspx").exists() || ex_ecp_strings(dir).is_none() {
        return;
    }
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let preload = |_: &str, _: &str, _: &str, _: &str| -> Option<String> { None };
    for (path, cap, needles) in [
        ("/ecp/UsersGroups/EditCustomAttributes.aspx", "ec-EditCustomAttributes-up.body", vec!["customAttributeTable\"", "tbxCustomAttribute1\"", "tbxCustomAttribute15\""]),
        ("/ecp/RulesEditor/ADAttribute.aspx", "ec-ADAttribute-up.body", vec!["<select role=\"combobox\"", "_IdentityValue\"", "_AttributeValue\""]),
        ("/ecp/PublicFolders/PublicFolders.slab", "ec-PublicFolders-up.body", vec!["class=\"SearchBar\"", "$create(FilterTextBox", "$create(WebServiceListSource"]),
    ] {
        let Ok(want) = std::fs::read_to_string(Path::new(CAPS).join(cap)) else { return };
        let env = Env { client_dir: dir, strings: &real, roles: &WalkRoles, build: "15.2.2562.57", culture: "en-US", path, query: "showhelp=false", user_name: "svc-rea", canary: "x", random: &rnd, preload: &preload };
        let got = super::shell::render_page_for(&env, super::browser::Browser::from_user_agent(super::browser::EDGE)).expect("renders").html;
        for n in needles {
            let line = |s: &str| s.lines().find(|l| l.contains(n)).map(|l| ctl_norm(l.trim()));
            assert!(line(&want).is_some(), "{path}: {n}");
            assert_eq!(line(&got), line(&want), "{path}: {n}");
        }
    }
}

#[test]
fn public_folders_list_matches_the_lab() {
    let Ok(want) = std::fs::read_to_string(Path::new(CAPS).join("ec-PublicFolders.body")) else { return };
    let Some(got) = render("/ecp/PublicFolders/PublicFolders.slab", "showhelp=false") else { return };
    let got = got.expect("renders");
    // the preloaded rows come from the DDI service at request time (none here): left out of both
    let want = match want.split_once(",\"PreLoadResultsString\":") {
        Some((a, b)) => format!("{a},\"SortProperty\"{}", b.split_once(",\"SortProperty\"").expect("sort property").1),
        None => want,
    };
    let norm = |s: &str| ctl_norm(&guid_norm(&edit_norm(s)));
    assert_eq!(first_diff(&norm(&got), &norm(&want)), None);
}

#[test]
fn retention_pages_match_the_lab() {
    for t in ["Personal", "SystemFolder", "All"] {
        check_with("/ecp/Organize/NewRetentionPolicyTag.aspx", &format!("showhelp=false&typeGroup={t}"), &format!("ec-NewRPT-{t}.body"), true);
    }
    check("/ecp/Organize/ViewRetentionPolicyDetails.aspx", "showhelp=false&id=cbf01373-d46e-4801-a550-bc338d6b007a", "ec-ViewRP.body");
    done();
}

/// The edit dialog: the code behind reads the tag's type from the preloaded `GetObject` answer.
#[test]
fn edit_retention_tag_pages_match_the_lab() {
    let dir = Path::new(DIR);
    if !dir.join("default.aspx").exists() || ex_ecp_strings(dir).is_none() {
        return;
    }
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    for (id, kind, cap) in [("840ff7b9-3d0b-4e46-b40f-7c2fe8894ddd", "Personal", "ec-EditRPT-p.body"), ("8da0d11a-1f73-45b7-9fd3-fb07af8a64bf", "All", "ec-EditRPT-d.body")] {
        let Ok(want) = std::fs::read_to_string(Path::new(CAPS).join(cap)) else { return };
        let preload = |m: &str, _: &str, _: &str, _: &str| -> Option<String> { (m == "GetObject").then(|| format!(r#"{{"Output":[{{"Type":"{kind}"}}]}}"#)) };
        let query = format!("showhelp=false&id={id}");
        let env = Env { client_dir: dir, strings: &real, roles: &WalkRoles, build: "15.2.2562.57", culture: "en-US", path: "/ecp/Organize/EditRetentionPolicyTag.aspx", query: &query, user_name: "svc-rea", canary: "x", random: &rnd, preload: &preload };
        let got = render_page(&env).expect("renders").html;
        assert_eq!(first_diff(&ctl_norm(&guid_norm(&edit_norm(&got))), &ctl_norm(&guid_norm(&edit_norm(&want)))), None, "{kind}");
    }
}

/// `NewRemoteDomain.OnLoad` (the lab refuses its administrator these pages: no capture): both lists hold the 39 character sets.
#[test]
fn remote_domain_dialogs_list_the_character_sets() {
    for (page, query) in [("NewRemoteDomain", "showhelp=false"), ("EditRemoteDomain", "showhelp=false&id=Default")] {
        let Some(got) = render(&format!("/ecp/RemoteDomain/{page}.aspx"), query) else { return };
        let got = got.expect("renders");
        assert_eq!(got.matches("value=\"ks_c_5601-1987\"").count(), 2, "{page}");
        assert_eq!(got.matches("value=\"big5\"").count(), 2, "{page}");
    }
}

/// The group pages of a mailbox user without admin roles, against `ec-<capture>.body` (no `User-Agent`) and `-up.body` (Edge's).
fn user_page(path: &str, query: &str, capture: &str, roles: &dyn Roles) {
    // the lab account the capture was taken as (`UserIDHash`)
    let user_name = if capture == "ColumnChooserDialog" { "svc-rea" } else { "ZZecpcontrols" };
    let dir = Path::new(DIR);
    if !dir.join("default.aspx").exists() || ex_ecp_strings(dir).is_none() {
        return;
    }
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    for (suffix, agent) in [("", ""), ("-up", super::browser::EDGE)] {
        let Ok(want) = std::fs::read_to_string(Path::new(CAPS).join(format!("ec-{capture}{suffix}.body"))) else { return };
        // the answer the typed service gave, out of the capture (the services have their own lab tests)
        let answer = want.split_once("\"JsonResults\":").and_then(|(_, rest)| serde_json::Deserializer::from_str(rest).into_iter::<String>().next()?.ok());
        let preload = |_: &str, _: &str, _: &str, _: &str| answer.clone();
        let env = Env { client_dir: dir, strings: &real, roles, build: "15.2.2562.57", culture: "en-US", path, query, user_name, canary: "x", random: &rnd, preload: &preload };
        let got = super::render_page_for(&env, super::browser::Browser::from_user_agent(agent)).unwrap_or_else(|e| panic!("{path}{suffix}: {e:?}")).html;
        if let Ok(o) = std::env::var("WF_OUT") {
            let _ = std::fs::write(format!("{o}{suffix}"), &got);
        }
        if let Some(d) = first_diff(&guid_norm(&edit_norm(&got)), &guid_norm(&edit_norm(&want))) {
            panic!("{path}{suffix}: {d}");
        }
    }
}

/// The same user as the lab's captures of these pages: no `MyDistributionGroups` role (joining and leaving come from
/// `MyDistributionGroupMembership`).
struct MemberRoles;
impl Roles for MemberRoles {
    fn is_in_role(&self, role: &str) -> bool {
        !role.split('+').any(|p| ["New-DistributionGroup", "Set-DistributionGroup", "Remove-DistributionGroup@"].iter().any(|c| p.starts_with(c))) && UserRoles.is_in_role(role)
    }
}

#[test]
fn personal_groups_page_matches_the_lab() {
    user_page("/ecp/MyGroups/PersonalGroups.aspx", "showhelp=false", "PersonalGroups", &MemberRoles);
}

/// With the `MyDistributionGroups` role: the second column of owned groups.
#[test]
fn personal_groups_page_of_an_owner_matches_the_lab() {
    user_page("/ecp/MyGroups/PersonalGroups.aspx", "showhelp=false", "PersonalGroupsOwner", &UserRoles);
}

/// The "join a group" window of the groups page: a list slab with `UsePropertyPageStyle` and the table's Close button.
#[test]
fn search_all_groups_slab_matches_the_lab() {
    user_page("/ecp/MyGroups/SearchAllGroups.slab", "showhelp=false", "SearchAllGroups", &MemberRoles);
}

#[test]
fn new_distribution_group_page_matches_the_lab() {
    user_page("/ecp/MyGroups/NewDistributionGroup.aspx", "showhelp=false", "NewDistributionGroup", &UserRoles);
}

#[test]
fn view_distribution_group_page_matches_the_lab() {
    user_page("/ecp/MyGroups/ViewDistributionGroup.aspx", "showhelp=false&id=20d5e342-ffd7-4ae8-ba73-2d5a1c07ea7e", "ViewDG", &MemberRoles);
}

/// `OrgMgmControlPanel` dialog of the recipient lists' export.
#[test]
fn column_chooser_dialog_matches_the_lab() {
    user_page("/ecp/UsersGroups/ColumnChooserDialog.aspx", "showhelp=false", "ColumnChooserDialog", &WalkRoles);
}

/// The retention tag and policy dialogs for a browser (`ec-*-up.body`, Edge's `User-Agent`).
#[test]
fn retention_pages_for_a_browser_match_the_lab() {
    let dir = Path::new(DIR);
    if !dir.join("default.aspx").exists() || ex_ecp_strings(dir).is_none() {
        return;
    }
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let tag = |id: &str| format!("showhelp=false&id={id}");
    let cases = [
        ("NewRetentionPolicyTag", "showhelp=false&typeGroup=Personal".to_owned(), "ec-NewRPT-Personal-up.body", ""),
        ("NewRetentionPolicyTag", "showhelp=false&typeGroup=SystemFolder".to_owned(), "ec-NewRPT-SystemFolder-up.body", ""),
        ("NewRetentionPolicyTag", "showhelp=false&typeGroup=All".to_owned(), "ec-NewRPT-All-up.body", ""),
        ("EditRetentionPolicyTag", tag("840ff7b9-3d0b-4e46-b40f-7c2fe8894ddd"), "ec-EditRPT-p-up.body", "Personal"),
        ("EditRetentionPolicyTag", tag("8da0d11a-1f73-45b7-9fd3-fb07af8a64bf"), "ec-EditRPT-d-up.body", "All"),
        ("ViewRetentionPolicyDetails", tag("cbf01373-d46e-4801-a550-bc338d6b007a"), "ec-ViewRP-up.body", ""),
    ];
    let mut failed = Vec::new();
    for (page, query, cap, kind) in cases {
        let Ok(want) = std::fs::read_to_string(Path::new(CAPS).join(cap)) else { continue };
        let preload = |m: &str, _: &str, _: &str, _: &str| -> Option<String> { (m == "GetObject" && !kind.is_empty()).then(|| format!(r#"{{"Output":[{{"Type":"{kind}"}}]}}"#)) };
        let path = format!("/ecp/Organize/{page}.aspx");
        let env = Env { client_dir: dir, strings: &real, roles: &WalkRoles, build: "15.2.2562.57", culture: "en-US", path: &path, query: &query, user_name: "svc-rea", canary: "x", random: &rnd, preload: &preload };
        match super::render_page_for(&env, super::browser::Browser::from_user_agent(super::browser::EDGE)) {
            Ok(p) => {
                if let Ok(o) = std::env::var("WF_OUT") {
                    let _ = std::fs::write(format!("{o}-{cap}"), &p.html);
                }
                if let Some(d) = first_diff(&ctl_norm(&guid_norm(&edit_norm(&p.html))), &ctl_norm(&guid_norm(&edit_norm(&want)))) {
                    failed.push(format!("{cap}: {d}"));
                }
            }
            Err(e) => failed.push(format!("{cap}: {e:?}")),
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// The device list of one mailbox (`MobileMailboxService`); the data of the page is the lab's own answer, out of the capture.
#[test]
fn edit_mobile_mailbox_page_matches_the_lab() {
    let dir = Path::new(DIR);
    if !dir.join("default.aspx").exists() || ex_ecp_strings(dir).is_none() {
        return;
    }
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let id = "showhelp=false&id=8b72a6e5-2ab2-43fb-8a6f-33d234f9d2e7";
    // `-dtm`: opened by the details pane's "View details" (`PropertyCommand`, `dtm=Isolation`)
    for (suffix, agent, dtm) in [("", "", ""), ("-up", super::browser::EDGE, ""), ("-dtm", "", "&dtm=Isolation")] {
        let Ok(want) = std::fs::read_to_string(Path::new(CAPS).join(format!("ec-EditMobileMailbox{suffix}.body"))) else { return };
        let answer = want.split_once("vm-PreLoadResults=\"json:").and_then(|(_, rest)| Some(rest.split_once('"')?.0.replace("&quot;", "\"").replace("&#32;", " ").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")));
        let preload = |_: &str, _: &str, _: &str, _: &str| answer.clone();
        let query = format!("{id}{dtm}");
        let query = query.as_str();
        let env = Env { client_dir: dir, strings: &real, roles: &WalkRoles, build: "15.2.2562.57", culture: "en-US", path: "/ecp/UsersGroups/EditMobileMailbox.aspx", query, user_name: "svc-rea", canary: "x", random: &rnd, preload: &preload };
        let got = super::render_page_for(&env, super::browser::Browser::from_user_agent(agent)).unwrap_or_else(|e| panic!("{suffix}: {e:?}")).html;
        if let Ok(o) = std::env::var("WF_OUT") {
            let _ = std::fs::write(format!("{o}{suffix}"), &got);
        }
        assert!(got.contains(if dtm.is_empty() { "vm-DataTransferMode=\"json:0\"" } else { "vm-DataTransferMode=\"json:2\"" }), "{suffix}");
        if let Some(d) = first_diff(&ctl_norm(&guid_norm(&edit_norm(&got))), &ctl_norm(&guid_norm(&edit_norm(&want)))) {
            panic!("{suffix}: {d}");
        }
    }
}

/// The archive dialog as the details pane opens it (`dtm=2&sn=EditArchiveMailbox`): the sheet's markup names no `ServiceUrl`
/// (`PropertyPageSheet.ResolveServiceUrl`). Compared with the lab's page for the same parameters.
#[test]
fn the_archive_dialog_of_the_details_pane_matches_the_lab_capture() {
    let dir = Path::new(DIR);
    if !dir.join("default.aspx").exists() || ex_ecp_strings(dir).is_none() {
        return;
    }
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let Ok(want) = std::fs::read_to_string(Path::new(CAPS).join("ec-EditArchiveMailbox-dtm2.body")) else { return };
    let answer = want.split_once("vm-PreLoadResults=\"json:").and_then(|(_, rest)| Some(rest.split_once('"')?.0.replace("&quot;", "\"").replace("&#32;", " ").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")));
    let preload = |_: &str, schema: &str, _: &str, _: &str| {
        assert_eq!(schema, "schema=EditArchiveMailbox");
        answer.clone()
    };
    let query = "pwmcid=1&ReturnObjectType=1&dtm=2&sn=EditArchiveMailbox&id=039abd49-2adc-4409-9a36-0f567b45ee84";
    let env = Env { client_dir: dir, strings: &real, roles: &WalkRoles, build: "15.2.2562.57", culture: "en-US", path: "/ecp/UsersGroups/EditArchiveMailbox.aspx", query, user_name: "svc-rea", canary: "x", random: &rnd, preload: &preload };
    let got = render_page(&env).unwrap_or_else(|e| panic!("{e:?}")).html;
    if let Some(d) = first_diff(&ctl_norm(&guid_norm(&edit_norm(&got))), &ctl_norm(&guid_norm(&edit_norm(&want)))) {
        panic!("{d}");
    }
}

#[test]
fn a_sheet_takes_its_data_transfer_mode_from_the_query() {
    let dir = Path::new(DIR);
    if !dir.join("default.aspx").exists() || ex_ecp_strings(dir).is_none() {
        return;
    }
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let preload = |_: &str, _: &str, _: &str, _: &str| -> Option<String> { Some("{}".to_owned()) };
    for (dtm, mode, preloaded) in [("", "json:0", true), ("&dtm=Default", "json:0", true), ("&dtm=Collaboration", "json:1", false), ("&dtm=Isolation", "json:2", true), ("&dtm=2", "json:2", true), ("&dtm=Default,%20Isolation", "json:2", true), ("&dtm=isolation", "", false), ("&dtm=Default,", "", false), ("&dtm=1,2", "", false)] {
        let query = format!("showhelp=false&id=8b72a6e5-2ab2-43fb-8a6f-33d234f9d2e7{dtm}");
        let env = Env { client_dir: dir, strings: &real, roles: &WalkRoles, build: "15.2.2562.57", culture: "en-US", path: "/ecp/UsersGroups/EditMobileMailbox.aspx", query: &query, user_name: "svc-rea", canary: "x", random: &rnd, preload: &preload };
        match render_page(&env) {
            Ok(p) => {
                assert!(p.html.contains(&format!("vm-DataTransferMode=\"{mode}\"")), "{dtm}");
                assert_eq!(p.html.contains("vm-PreLoadResults"), preloaded, "{dtm}");
            }
            Err(e) => assert!(mode.is_empty() && e.0 == super::BAD_QUERY, "{dtm}: {e:?}"),
        }
    }
}
