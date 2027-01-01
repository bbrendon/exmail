//! Which tabs the control panel shows, with the real role data, against the lab's navigation tree for the same two kinds
//! of user: a page cannot vanish unnoticed because a cmdlet or parameter its role expression asks for is missing.
//! The lab lists are the `NavTree` of the lab's `default.aspx` (captures `dn-p-admin.body`: a member of Organization
//! Management; `o-start.body`, `/ecp/?rfr=owa`: a mailbox user). A page exmail does not show is listed with its reason.

use super::engine::Env;
use super::shell::render_page;
use std::path::Path;

const DIR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";

const LAB_ADMIN: &[&str] = &[
    "/ecp/UsersGroups/Mailboxes.slab",
    "/ecp/UsersGroups/DistributionGroups.aspx",
    "/ecp/UsersGroups/ResourceMailboxes.slab",
    "/ecp/UsersGroups/Contacts.slab",
    "/ecp/UsersGroups/SharedMailboxes.slab",
    "/ecp/Migration/MigrationBatches.slab",
    "/ecp/UsersGroups/Default.aspx",
    "/ecp/UsersGroups/AdminRoleGroups.slab",
    "/ecp/UsersGroups/RoleAssignmentPolicies.slab",
    "/ecp/OwaMailboxPolicy/OwaMailboxPolicy.slab",
    "/ecp/Roles/Default.aspx",
    "/ecp/Reporting/MailboxSearches.aspx",
    "/ecp/Reporting/AuditReports.slab",
    "/ecp/DLPPolicy/DLPPolicy.slab",
    "/ecp/Organize/RetentionPolicies.slab",
    "/ecp/Organize/OrganizationRetentionPolicyTags.slab",
    "/ecp/RulesEditor/JournalRules.slab",
    "/ecp/DLPPolicy/Default.aspx",
    "/ecp/Federation/MainPage.aspx",
    "/ecp/Extension/OrgExtensions.slab",
    "/ecp/AddressList/AddressList.slab",
    "/ecp/OwaMailboxPolicy/Default.aspx",
    "/ecp/Antimalware/Antimalware.slab",
    "/ecp/ProtectionHygiene/Default.aspx",
    "/ecp/RulesEditor/TransportRules.slab",
    "/ecp/Reporting/DeliveryReports.slab",
    "/ecp/AcceptedDomain/AcceptedDomains.slab",
    "/ecp/EmailAddressPolicy/EmailAddressPolicy.slab",
    "/ecp/ConnectorMgmt/ReceiveConnectors.aspx",
    "/ecp/ConnectorMgmt/SendConnectors.aspx",
    "/ecp/RulesEditor/Default.aspx",
    "/ecp/PhoneVoice/ActiveSyncAccess.aspx",
    "/ecp/PhoneVoice/MobileDevicePolicies.slab",
    "/ecp/PhoneVoice/Default.aspx",
    "/ecp/PublicFolders/PublicFolders.slab",
    "/ecp/PublicFolders/PublicFoldersMailboxes.aspx",
    "/ecp/PublicFolders/Default.aspx",
    "/ecp/Servers/Servers.slab",
    "/ecp/DBMgmt/Databases.aspx",
    "/ecp/DBMgmt/DAGList.slab",
    "/ecp/VDirMgmt/VirtualDirectories.aspx",
    "/ecp/CertMgmt/Certificates.aspx",
    "/ecp/DBMgmt/Default.aspx",
    "/ecp/Hybrid/HybridConfiguration.slab",
    "/ecp/Hybrid/Default.aspx",
    "/ecp/UsersGroups/myorg.aspx",
    "/ecp/Helpdesk/default.aspx",
    "/ecp/default.aspx",
];

const LAB_USER: &[&str] = &[
    "/ecp/PersonalSettings/HomePage.aspx",
    "/ecp/PersonalSettings/Default.aspx",
    "/ecp/RulesEditor/InboxRules.slab",
    "/ecp/Organize/AutomaticReplies.slab",
    "/ecp/Organize/DeliveryReports.slab",
    "/ecp/Organize/Default.aspx",
    "/ecp/MyGroups/PersonalGroups.aspx",
    "/ecp/MyGroups/Default.aspx",
    "/ecp/TeamMailbox/TeamMailbox.slab",
    "/ecp/TeamMailbox/Default.aspx",
    "/ecp/Customize/Messaging.aspx",
    "/ecp/Customize/Calendar.aspx",
    "/ecp/Customize/Regional.aspx",
    "/ecp/PersonalSettings/Password.aspx",
    "/ecp/Customize/Default.aspx",
    "/ecp/TroubleShooting/MobileDevices.slab",
    "/ecp/SMS/TextMessaging.slab",
    "/ecp/Troubleshooting/Default.aspx",
    "/ecp/Security/BlockOrAllow.aspx",
    "/ecp/Security/Default.aspx",
    "/ecp/Extension/InstalledExtensions.slab",
    "/ecp/Extension/Default.aspx",
    "/ecp/PersonalSettings/myself.aspx",
    "/ecp/default.aspx",
];

/// Pages of Exchange whose feature exmail does not have (so no role names their cmdlets).
const HIDDEN_ADMIN: &[(&str, &str)] = &[
    ("/ecp/Migration/MigrationBatches.slab", "mailbox migration batches"),
    ("/ecp/OwaMailboxPolicy/OwaMailboxPolicy.slab", "OWA mailbox policies"),
    ("/ecp/Reporting/MailboxSearches.aspx", "eDiscovery search"),
    ("/ecp/Reporting/AuditReports.slab", "auditing"),
    ("/ecp/DLPPolicy/DLPPolicy.slab", "data loss prevention"),
    ("/ecp/Federation/MainPage.aspx", "federation and sharing policies"),
    ("/ecp/Extension/OrgExtensions.slab", "add-in management (no *-App cmdlets)"),
    ("/ecp/AddressList/AddressList.slab", "address lists"),
    ("/ecp/OwaMailboxPolicy/Default.aspx", "the area of the three pages above"),
    ("/ecp/Antimalware/Antimalware.slab", "malware filter"),
    ("/ecp/ProtectionHygiene/Default.aspx", "the area of the malware filter"),
    ("/ecp/EmailAddressPolicy/EmailAddressPolicy.slab", "email address policies"),
    ("/ecp/DBMgmt/DAGList.slab", "database availability groups"),
    ("/ecp/CertMgmt/Certificates.aspx", "certificate management"),
    ("/ecp/Hybrid/HybridConfiguration.slab", "hybrid"),
    ("/ecp/Hybrid/Default.aspx", "hybrid"),
];

const HIDDEN_USER: &[(&str, &str)] = &[
    ("/ecp/TeamMailbox/TeamMailbox.slab", "site mailboxes (SharePoint)"),
    ("/ecp/TeamMailbox/Default.aspx", "site mailboxes (SharePoint)"),
    ("/ecp/SMS/TextMessaging.slab", "text messaging"),
    ("/ecp/Extension/InstalledExtensions.slab", "add-in management (no *-App cmdlets)"),
    ("/ecp/Extension/Default.aspx", "add-in management (no *-App cmdlets)"),
];

/// The `Url` of every node of the `NavTree` of a `default.aspx`.
fn nav_urls(html: &str) -> Vec<String> {
    let Some(at) = html.find("\"NavTree\":") else { return Vec::new() };
    html[at..]
        .split("\"Url\":\"")
        .skip(1)
        .filter_map(|s| s.split('"').next())
        .map(|s| s.replace("\\/", "/"))
        .collect()
}

fn visible(roles: &ex_directory::rbac_query::RbacContext, query: &str) -> Option<Vec<String>> {
    let dir = Path::new(DIR);
    if !dir.join("default.aspx").exists() || super::tests::ex_ecp_strings(dir).is_none() {
        eprintln!("skipped: no operator files");
        return None;
    }
    let strings = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let roles = super::EcpRoles { ctx: roles, client_dir: dir };
    let env = Env { client_dir: dir, strings: &strings, roles: &roles, build: "15.2.2562.57", culture: "en-US", path: "/ecp/", query, user_name: "Ann", canary: "x", random: &super::tests::rnd, preload: &super::engine::no_preload };
    Some(nav_urls(&render_page(&env).expect("default.aspx renders").html))
}

fn check(got: &[String], lab: &[&str], hidden: &[(&str, &str)], capture: &str) {
    for (url, why) in hidden {
        assert!(lab.contains(url), "{url} ({why}) is not a page of the lab's list");
    }
    let want: Vec<&str> = lab.iter().copied().filter(|u| !hidden.iter().any(|(h, _)| h == u)).collect();
    let got: Vec<&str> = got.iter().map(String::as_str).collect();
    let missing: Vec<&&str> = want.iter().filter(|u| !got.contains(u)).collect();
    let extra: Vec<&&str> = got.iter().filter(|u| !want.contains(u)).collect();
    assert!(missing.is_empty() && extra.is_empty(), "missing {missing:?}, not expected {extra:?}");
    assert_eq!(got, want, "order");
    // the lists above are the lab's: checked against the capture where it is present
    if let Ok(html) = std::fs::read_to_string(Path::new("/srv/exchange/analysis/raw/ecp-captures").join(capture)) {
        assert_eq!(nav_urls(&html), lab, "{capture}");
    }
}

#[tokio::test]
async fn the_administrator_sees_the_tabs_of_the_lab() {
    let (_d, ctx) = super::tests::org_mgmt_roles().await;
    let Some(got) = visible(&ctx, "") else { return };
    check(&got, LAB_ADMIN, HIDDEN_ADMIN, "dn-p-admin.body");
}

#[tokio::test]
async fn a_mailbox_user_sees_the_options_tabs_of_the_lab() {
    let (_d, ctx) = super::options_tests::user_roles("bob").await;
    let Some(got) = visible(&ctx, "rfr=owa") else { return };
    check(&got, LAB_USER, HIDDEN_USER, "o-start.body");
}

/// With a small site map of our own, as the operator's is not in the repository.
#[test]
fn the_certificates_page_has_no_tab_whatever_the_roles_are() {
    struct All;
    impl super::authz::Roles for All {
        fn is_in_role(&self, _: &str) -> bool {
            true
        }
    }
    struct NoStrings;
    impl super::StringTable for NoStrings {
        fn get(&self, _: &str, _: &str) -> Option<String> {
            None
        }
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("Web.config"), "<configuration/>").unwrap();
    std::fs::write(
        dir.path().join("Web.sitemap"),
        r#"<siteMap><siteMapNode id="root" url="default.aspx" title="root"><siteMapNode id="Databases" url="DBMgmt/Databases.aspx" title="databases" contentPage="true"/><siteMapNode id="Certs" url="CertMgmt/Certificates.aspx" title="certificates" contentPage="true"/></siteMapNode></siteMap>"#,
    )
    .unwrap();
    let env = Env { client_dir: dir.path(), strings: &NoStrings, roles: &All, build: "15.2.2562.57", culture: "en-US", path: "/ecp/", query: "", user_name: "Ann", canary: "x", random: &super::tests::rnd, preload: &super::engine::no_preload };
    let tree = super::shell::create_nav_tree(&env, &super::authz::Config::new(dir.path())).unwrap();
    assert_eq!(tree.children.iter().map(|c| c.url.as_str()).collect::<Vec<_>>(), ["/ecp/DBMgmt/Databases.aspx"]);
}
