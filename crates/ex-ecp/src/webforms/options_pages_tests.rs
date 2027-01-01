//! The options pages of slice 12b against the lab captures of `ZZecp12a` (`analysis/raw/ecp-captures/o2-*`).

use super::engine::Env;
use super::options_tests::{available, first_diff, norm, user_roles};
use super::shell::render_page;
use std::path::Path;

const DIR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";

fn rnd(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 + 3) as u8).collect()
}

/// One options page; `answers` are the typed services' `GetObject` answers of the lab capture, keyed by lower case service path.
async fn render_options(path: &str, answers: &[(&str, &str)]) -> Result<String, String> {
    render_options_as("ZZecp12a", path, answers).await
}

/// The same for the lab ZZ user the capture was taken with.
pub(super) async fn render_options_as(user: &str, path: &str, answers: &[(&str, &str)]) -> Result<String, String> {
    render_options_query(user, path, "rfr=owa&exsvurl=1", answers).await
}

pub(super) async fn render_options_query(user: &str, path: &str, query: &str, answers: &[(&str, &str)]) -> Result<String, String> {
    let (_d, ctx) = user_roles(user).await;
    let dir = Path::new(DIR);
    let roles = super::EcpRoles { ctx: &ctx, client_dir: dir };
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let preload = |kind: &str, q: &str, _: &str, _: &str| -> Option<String> {
        if kind == "UserPreferences" {
            // the lab user's regional settings at the time of the capture (`Today` is the capture's time)
            return Some("{\"TimeFormat\":\"h:mm tt\",\"DateFormat\":\"M/d/yyyy\",\"WeekStartDay\":0,\"Today\":\"2026/12/22 16:13:17\"}".to_owned());
        }
        if kind != "GetObjectService" {
            return None;
        }
        let (_, body) = answers.iter().find(|(p, _)| p.eq_ignore_ascii_case(q))?;
        body.trim().strip_prefix("{\"d\":").and_then(|b| b.strip_suffix('}')).map(str::to_owned)
    };
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path, query, user_name: user, canary: "x", random: &rnd, preload: &preload };
    render_page(&env).map(|r| r.html).map_err(|e| e.0)
}

async fn compare(capture: &str, path: &str, answers: &[(&str, &str)]) {
    let Some(want) = available(capture) else { return };
    let got = render_options(path, answers).await.unwrap_or_else(|e| panic!("refused: {e}"));
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    if let Some(d) = first_diff(&norm(&got), &norm(&want)) {
        panic!("{d}");
    }
}

#[tokio::test]
async fn automatic_replies_page_matches_the_lab_capture() {
    let oof = include_str!("../../tests/data/opt-oof-get.json");
    compare("o2-Organize_AutomaticReplies.slab.body", "/ecp/Organize/AutomaticReplies.slab", &[("/ecp/Organize/AutomaticReplies.svc", oof)]).await;
}

#[tokio::test]
async fn mobile_devices_page_matches_the_lab_capture() {
    compare("o2-TroubleShooting_MobileDevices.slab.body", "/ecp/TroubleShooting/MobileDevices.slab", &[]).await;
}

/// The Messaging and Regional pages (slice 12c), captured with the lab user `ZZecp12e` (`o3-*`).
async fn compare_as(user: &str, capture: &str, path: &str, answers: &[(&str, &str)]) {
    let Some(want) = available(capture) else { return };
    let got = render_options_as(user, path, answers).await.unwrap_or_else(|e| panic!("refused: {e}"));
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    if let Some(d) = first_diff(&norm(&got), &norm(&want)) {
        panic!("{d}");
    }
}

#[tokio::test]
async fn messaging_page_matches_the_lab_capture() {
    let a = |p: &'static str, b: &'static str| (p, b);
    let answers = [
        a("/ecp/Customize/EMailSignature.svc", include_str!("../../tests/data/opt-sig-get.json")),
        a("/ecp/Customize/MessageFormat.svc", include_str!("../../tests/data/opt-msgfmt-get.json")),
        a("/ecp/Customize/MessageOptions.svc", include_str!("../../tests/data/opt-msgopt-get.json")),
        a("/ecp/Customize/ReadReceipts.svc", include_str!("../../tests/data/opt-rcpt-get.json")),
        a("/ecp/Customize/ReadingPane.svc", include_str!("../../tests/data/opt-rpane-get.json")),
        a("/ecp/Customize/Conversations.svc", include_str!("../../tests/data/opt-conv-get.json")),
    ];
    compare_as("ZZecp12e", "o3-Customize_Messaging.aspx.body", "/ecp/Customize/Messaging.aspx", &answers).await;
}

/// `Customize/Messaging.aspx?showhelp=false` (a table of several slabs with save buttons, `options_multi`) against the lab capture of
/// `reatest2` (`sh-Messaging.aspx.false.body`, 2026-12-23): the hidden help control takes `ctl02`, the frames start at `ctl03`, the content
/// panel has no `topSpc`, `window.getHelpLink` is published. The lab user's own data (the preloaded answers, the display name, the
/// canary, the form action's `exsvurl`, the pickers' `Today`) is not compared; those lines are cut from both pages.
#[tokio::test]
async fn messaging_page_with_showhelp_false_matches_the_lab_capture() {
    let Some(want) = available("sh-Messaging.aspx.false.body") else { return };
    let a = |p: &'static str, b: &'static str| (p, b);
    let answers = [
        a("/ecp/Customize/EMailSignature.svc", include_str!("../../tests/data/opt-sig-get.json")),
        a("/ecp/Customize/MessageFormat.svc", include_str!("../../tests/data/opt-msgfmt-get.json")),
        a("/ecp/Customize/MessageOptions.svc", include_str!("../../tests/data/opt-msgopt-get.json")),
        a("/ecp/Customize/ReadReceipts.svc", include_str!("../../tests/data/opt-rcpt-get.json")),
        a("/ecp/Customize/ReadingPane.svc", include_str!("../../tests/data/opt-rpane-get.json")),
        a("/ecp/Customize/Conversations.svc", include_str!("../../tests/data/opt-conv-get.json")),
    ];
    let got = render_options_query("ZZecp12e", "/ecp/Customize/Messaging.aspx", "showhelp=false&rfr=owa", &answers).await.unwrap_or_else(|e| panic!("refused: {e}"));
    let own = |s: &str| {
        norm(s).lines().filter(|l| !(l.starts_with("    $create(PropertyPage,") || l.starts_with("    $create(ReadingPaneProperties,") || l.starts_with("    $create(EcpProfile,") || l.contains("<form method=\"post\""))).collect::<Vec<_>>().join("\n")
    };
    if let Some(d) = first_diff(&own(&got), &own(&want)) {
        panic!("{d}");
    }
    assert!(got.contains("window.getHelpLink = function() {return 'http://o15.officeredir.microsoft.com"), "the help link is published");
}

/// `Organize/AutomaticReplies.slab?showhelp=false` (the slab handler's single slab page) against the lab capture of `reatest2`.
#[tokio::test]
async fn automatic_replies_with_showhelp_false_matches_the_lab_capture() {
    let Some(want) = available("sh-AutomaticReplies.slab.false.body") else { return };
    let oof = include_str!("../../tests/data/opt-oof-get.json");
    let got = render_options_query("ZZecp12a", "/ecp/Organize/AutomaticReplies.slab", "showhelp=false&rfr=owa", &[("/ecp/Organize/AutomaticReplies.svc", oof)]).await.unwrap_or_else(|e| panic!("refused: {e}"));
    let own = |s: &str| {
        norm(s).lines().filter(|l| !(l.starts_with("    $create(PropertyPage,") || l.starts_with("    $create(EcpProfile,") || l.starts_with("    $create(DateTimePicker,") || l.contains("<form method=\"post\"") || l.contains("vm-PreLoadResults") || l.contains("Identity:ECP"))).collect::<Vec<_>>().join("\n")
    };
    if let Some(d) = first_diff(&own(&got), &own(&want)) {
        panic!("{d}");
    }
}

/// The personal retention tags of a user (`Organize/RetentionPolicyTags.slab`, its picker and details pane) against the lab
/// captures of a ZZ user whose role assignment policy holds `MyRetentionPolicies` (`rpt-*`), as Chrome.
#[tokio::test]
async fn retention_tag_pages_match_the_lab_captures() {
    if available("rpt-slab.body").is_none() {
        return;
    }
    let dir = Path::new(DIR);
    let data = tempfile::tempdir().unwrap();
    let store = ex_store::Store::open(data.path()).await.unwrap();
    store.create_account("ZZrpt123@contoso.com", "ZZrpt123", None).await.unwrap();
    let env = ex_directory::shell::Env {
        hostname: "dc1.contoso.com".into(),
        domains: vec!["contoso.com".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: data.path().to_path_buf(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    for line in [
        &["New-ManagementRoleAssignment", "-Role", "MyRetentionPolicies", "-Policy", "Default Role Assignment Policy"][..],
        // the slab wants a mailbox with a retention policy (the `RetentionPolicy` word of its rule)
        &["Set-Mailbox", "ZZrpt123", "-RetentionPolicy", "Default MRM Policy"],
    ] {
        let line: Vec<String> = line.iter().map(|s| (*s).to_owned()).collect();
        ex_directory::shell::run(&store, &env, &line, &mut Vec::new(), &mut Vec::new()).await.unwrap_or_else(|e| panic!("{}", e.0));
    }
    let id = store.account_by_address("ZZrpt123@contoso.com").await.unwrap().unwrap().id;
    let snap = ex_directory::Directory::new(store.clone()).snapshot().await.unwrap();
    let rbac = ex_directory::rbac_model::Rbac::load(&store).await.unwrap();
    let mut ctx = ex_directory::rbac_query::RbacContext::load(&rbac, &snap, id);
    ctx.facts.has_retention_policy = true;
    let roles = super::EcpRoles { ctx: &ctx, client_dir: dir };
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let Some(details) = available("rpt-get.json") else { return };
    let preload = |kind: &str, _: &str, _: &str, _: &str| -> Option<String> { (kind == "DssCall").then(|| details.trim().strip_prefix("{\"d\":").and_then(|b| b.strip_suffix('}')).unwrap_or_default().to_owned()) };
    let chrome = super::browser::Browser::from_user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36");
    for (path, query, capture) in [
        ("/ecp/Organize/RetentionPolicyTags.slab", "showhelp=false", "rpt-slab.body"),
        ("/ecp/Pickers/OptionalRPTsPicker.aspx", "showhelp=false&mode=multiple", "rpt-picker.body"),
        ("/ecp/Organize/ViewRetentionPolicyTagDetails.aspx", "showhelp=false&id=1caa8de9-bbdd-42c4-8efd-0ad3738313e5", "rpt-details.body"),
    ] {
        let Some(want) = available(capture) else { return };
        let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path, query, user_name: "ZZrpt123", canary: "x", random: &rnd, preload: &preload };
        let got = super::shell::render_page_for(&env, chrome).unwrap_or_else(|e| panic!("{path}: {}", e.0)).html;
        if let Ok(o) = std::env::var("WF_OUT") {
            let _ = std::fs::write(format!("{o}-{capture}"), &got);
        }
        if let Some(d) = first_diff(&norm(&got), &norm(&want)) {
            panic!("{path}: {d}");
        }
    }
}
