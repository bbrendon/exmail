//! The delivery report pages against the lab captures (`analysis/raw/ecp-captures/{dn,ua}-dr-*`): each page was fetched
//! without a `User-Agent` and with Edge's.

use super::browser::{Browser, EDGE};
use super::authz::Roles;
use super::engine::Env;
use super::shell::render_page_for;
use super::tests::{LabRoles, edit_norm, ex_ecp_strings, first_diff, rnd};
use std::path::Path;

const DIR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";
const CAPS: &str = "/srv/exchange/analysis/raw/ecp-captures";

/// `(path, capture)`, the user's pages as a mailbox user and the administrator's.
const PAGES: &[(&str, &str)] = &[
    ("/ecp/Organize/DeliveryReports.slab", "dr-user-slab.body"),
    ("/ecp/Reporting/DeliveryReports.slab", "dr-admin-slab.body"),
    ("/ecp/PersonalSettings/DeliveryReport.aspx", "dr-user-report.body"),
    ("/ecp/PersonalSettings/DeliveryReport.aspx", "dr-admin-report.body"),
    ("/ecp/PersonalSettings/DeliveryReportDetail.aspx", "dr-user-detail.body"),
    ("/ecp/PersonalSettings/DeliveryReportDetail.aspx", "dr-admin-detail.body"),
];

/// Normalised: the canary and line ends; the profile's user values.
fn norm(s: &str) -> String {
    edit_norm(&s.replace("\r\n", "\n")).lines().filter(|l| !l.starts_with("    $create(EcpProfile,")).collect::<Vec<_>>().join("\n")
}

/// The preload answer of the detail page, taken from the capture (the service itself is tested in `tests/delivery_reports.rs`):
/// its `JsonResults`, and the servers the page printed after each date.
fn detail_answer(capture: &str) -> Option<String> {
    let at = capture.find("\"JsonResults\":")? + "\"JsonResults\":".len();
    let json: String = serde_json::Deserializer::from_str(&capture[at..]).into_iter().next()?.ok()?;
    let servers: Vec<&str> = capture
        .split("<span>")
        .filter_map(|p| p.split_once("</span>").map(|(t, _)| t))
        .filter(|t| t.len() > 11 && t.as_bytes()[2] == b'/')
        .map(|t| t.splitn(4, ' ').nth(3).unwrap_or(""))
        .collect();
    Some(serde_json::json!({"Json": json, "Servers": servers}).to_string())
}

/// The JSON string that follows `key` in the capture.
fn string_after(capture: &str, key: &str) -> Option<String> {
    let at = capture.find(key)? + key.len();
    serde_json::Deserializer::from_str(&capture[at..]).into_iter().next()?.ok()
}

/// The roles of the lab's mailbox user (`user`) and of its administrator without a mailbox.
struct DrRoles {
    user: bool,
}

impl Roles for DrRoles {
    fn is_in_role(&self, role: &str) -> bool {
        role.split('+').filter(|p| !p.is_empty()).all(|p| {
            let (neg, w) = p.strip_prefix('!').map_or((false, p), |r| (true, r));
            let present = match w {
                "Mailbox" => self.user,
                "LogonUserMailbox" => self.user,
                _ => LabRoles.is_in_role(w),
            };
            present != neg
        })
    }
}

fn render(path: &str, query: &str, want: &str, user: bool, browser: Browser) -> Option<Result<String, String>> {
    let dir = Path::new(DIR);
    if !dir.join("default.aspx").exists() || ex_ecp_strings(dir).is_none() {
        return None;
    }
    let roles = DrRoles { user };
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let detail = detail_answer(want);
    // the report's `GetObject` answer and the address of the report page, as the capture has them
    let report = string_after(want, "\"JsonResults\":");
    let url = string_after(want, "\"DeliveryReportUrl\":");
    let preload = |kind: &str, _: &str, _: &str, _: &str| -> Option<String> {
        match kind {
            "DeliveryReportDetail" => detail.clone(),
            "DssCall" => report.clone(),
            "DeliveryReportUrl" => url.clone().map(|u| u.split('?').next().unwrap_or("").to_owned()).or_else(|| Some("https://texch.contoso.com/ecp/PersonalSettings/DeliveryReport.aspx".to_owned())),
            _ => None,
        }
    };
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path, query, user_name: "reatest1", canary: "x", random: &rnd, preload: &preload };
    Some(render_page_for(&env, browser).map(|r| r.html).map_err(|e| e.0))
}

fn query_of(capture: &str) -> String {
    capture.split_once("action=\"./").and_then(|(_, r)| r.split_once('"')).and_then(|(a, _)| a.split_once('?')).map(|(_, q)| q.replace("&amp;", "&")).unwrap_or_default()
}

fn browsers() -> [(&'static str, Browser); 2] {
    [("dn", Browser::default()), ("ua", Browser::from_user_agent(EDGE))]
}

/// Lists what is left of every page (run with `--ignored --nocapture`; `WF_OUT` receives both texts).
#[test]
#[ignore]
fn gap_inventory() {
    for (path, cap) in PAGES {
        for (prefix, browser) in browsers() {
            let name = format!("{prefix}-{cap}");
            let Ok(want) = std::fs::read_to_string(Path::new(CAPS).join(&name)) else { continue };
            super::engine::LENIENT_ON.with(|l| l.set(true));
            super::engine::LENIENT.with(|l| l.borrow_mut().clear());
            let Some(out) = render(path, &query_of(&want), &want, cap.contains("-user-"), browser) else { return };
            let left = super::engine::LENIENT.with(|l| l.borrow().clone());
            super::engine::LENIENT_ON.with(|l| l.set(false));
            let verdict = match &out {
                Err(e) => format!("REFUSED: {e}"),
                Ok(html) => {
                    if let Ok(o) = std::env::var("WF_OUT") {
                        let _ = std::fs::write(format!("{o}/{name}.ours"), norm(html));
                        let _ = std::fs::write(format!("{o}/{name}.lab"), norm(&want));
                    }
                    first_diff(&norm(html), &norm(&want)).unwrap_or_else(|| "EQUAL".into())
                }
            };
            eprintln!("== {name}: unknown {left:?}\n   {}", verdict.replace('\n', "\n   ").chars().take(700).collect::<String>());
        }
    }
}

/// Every delivery report page equals the lab in both renderings.
#[test]
fn report_pages_match_the_lab_captures() {
    for (path, cap) in PAGES {
        for (prefix, browser) in browsers() {
            let name = format!("{prefix}-{cap}");
            let Ok(want) = std::fs::read_to_string(Path::new(CAPS).join(&name)) else { return };
            let Some(out) = render(path, &query_of(&want), &want, cap.contains("-user-"), browser) else { return };
            let got = norm(&out.unwrap_or_else(|e| panic!("{name}: {e}")));
            assert_eq!(first_diff(&got, &norm(&want)), None, "{name}");
        }
    }
}
