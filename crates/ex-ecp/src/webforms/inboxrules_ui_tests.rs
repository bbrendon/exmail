//! The Inbox rules pages (slices 12c and 12d) against the lab captures of a ZZ mailbox (`analysis/raw/ecp-captures/r12c-*`, `r12d-*`).
//! The New and Edit pages are rendered with the lab's full catalogue; only these values are normalised in both pages: the canary and view state
//! (`norm`), `Today` of the date pickers, `UserIDHash`, the user name (`ZZr12d1` is `ZZecp12a`) and `NonWritablePhraseNames` (roles of the server).

use super::engine::Env;
use super::options_tests::{available, first_diff, norm, user_roles};
use super::shell::render_page;
use std::path::Path;

const DIR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";

fn rnd(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 + 3) as u8).collect()
}

async fn render(path: &str, query: &str, answers: &[(&str, &str)]) -> Result<String, String> {
    render_with(path, query, answers, false, None, None).await
}

async fn render_with(path: &str, query: &str, answers: &[(&str, &str)], full: bool, dss: Option<String>, details: Option<&str>) -> Result<String, String> {
    let (_d, ctx) = user_roles("ZZecp12a").await;
    let dir = Path::new(DIR);
    let roles = super::EcpRoles {
        ctx: &ctx,
        client_dir: dir,
    };
    let real = super::ResourceStrings {
        client_dir: dir,
        culture: "en-US",
    };
    let preload = |kind: &str, q: &str, _: &str, _: &str| -> Option<String> {
        if kind == "UserPreferences" {
            return Some("{\"TimeFormat\":\"h:mm tt\",\"DateFormat\":\"M/d/yyyy\",\"WeekStartDay\":0,\"Today\":\"2026/12/22 16:13:17\"}".to_owned());
        }
        if kind == "DssCall" || kind == "TypedService" {
            return dss.clone();
        }
        if kind == "InboxRuleDetails" {
            return details.map(str::to_owned);
        }
        if kind != "GetObjectService" {
            return None;
        }
        let (_, body) = answers.iter().find(|(p, _)| p.eq_ignore_ascii_case(q))?;
        body.trim()
            .strip_prefix("{\"d\":")
            .and_then(|b| b.strip_suffix('}'))
            .map(str::to_owned)
    };
    let env = Env {
        client_dir: dir,
        strings: &real,
        roles: &roles,
        build: "15.2.2562.57",
        culture: "en-US",
        path,
        query,
        user_name: "ZZecp12a",
        canary: "x",
        random: &rnd,
        preload: &preload,
    };
    let run = || render_page(&env).map(|r| r.html).map_err(|e| e.0);
    if full { super::inboxrules_ui::with_full_catalog(run) } else { run() }
}

async fn compare(capture: &str, path: &str, query: &str, answers: &[(&str, &str)]) {
    let Some(want) = available(capture) else {
        return;
    };
    let got = render(path, query, answers)
        .await
        .unwrap_or_else(|e| panic!("refused: {e}"));
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    if let Some(d) = first_diff(&norm(&got), &norm(&want)) {
        panic!("{d}");
    }
}

#[tokio::test]
async fn inbox_rules_slab_matches_the_lab_capture() {
    compare(
        "o2-RulesEditor_InboxRules.slab.body",
        "/ecp/RulesEditor/InboxRules.slab",
        "rfr=owa&exsvurl=1",
        &[],
    )
    .await;
}

/// The answer of `GetObject` that a page embeds as `JsonResults` (an escaped string in the descriptor of the `PropertyPage`).
fn json_results(page: &str) -> String {
    let k = page.find("\"JsonResults\":").expect("JsonResults") + "\"JsonResults\":".len();
    let mut it = serde_json::Deserializer::from_str(&page[k..]).into_iter::<String>();
    it.next().expect("a string").expect("valid JSON string")
}

fn rule_page_diff(capture: &str, got: &str) -> Option<String> {
    // the time the page was made (`Today` of the date picker) and the canary are the only values that differ between runs
    let fix = |s: &str| -> String {
        // the lab mailbox the pages were captured for is `ZZr12d1`, the test's user `ZZecp12a`
        let t = norm(s).replace("ZZr12d1", "ZZecp12a");
        // `UserIDHash` is a hash of the user name
        let mut t = t;
        if let Some(i) = t.find("\"UserIDHash\":\"") {
            let j = i + 14;
            let e = j + t[j..].find('"').unwrap_or(0);
            t.replace_range(j..e, "H");
        }
        // `NonWritablePhraseNames` depends on the roles of the server: the lab has the roles of the phrases it cannot run, exmail has not
        if let Some(i) = t.find("\"NonWritablePhraseNames\":[") {
            let j = i + 26;
            let e = j + t[j..].find(']').unwrap_or(0);
            t.replace_range(j..e, "N");
        }
        let mut o = String::new();
        let mut rest = t.as_str();
        while let Some(i) = rest.find("\"Today\":\"") {
            o.push_str(&rest[..i]);
            o.push_str("\"Today\":\"T\"");
            let tail = &rest[i + 9..];
            rest = &tail[tail.find('"').map_or(0, |j| j + 1)..];
        }
        o.push_str(rest);
        o
    };
    first_diff(&fix(got), &fix(capture))
}

#[tokio::test]
async fn new_inbox_rule_page_matches_the_lab_capture() {
    let Some(want) = available("r12d-NewInboxRule.aspx.body") else { return };
    let got = render_with("/ecp/RulesEditor/NewInboxRule.aspx", "rfr=owa&exsvurl=1", &[], true, None, None).await.unwrap_or_else(|e| panic!("refused: {e}"));
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    if let Some(d) = rule_page_diff(&want, &got) {
        panic!("{d}");
    }
}

#[tokio::test]
async fn edit_inbox_rule_page_matches_the_lab_capture() {
    let Some(want) = available("r12d-EditInboxRule.aspx.body") else { return };
    let results = json_results(&want);
    let got = render_with("/ecp/RulesEditor/EditInboxRule.aspx", "rfr=owa&exsvurl=1&id=61189d4e-a340-424b-a5bf-0d108c9d5e37%5c16936067873703460865", &[], true, Some(results), None).await.unwrap_or_else(|e| panic!("refused: {e}"));
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    if let Some(d) = rule_page_diff(&want, &got) {
        panic!("{d}");
    }
}

#[tokio::test]
async fn rule_details_page_matches_the_lab_capture() {
    let Some(want) = available("r12d-ViewInboxRuleDetails.aspx.body") else { return };
    // the rule's name and description lines are read from the capture itself (the lab's texts stay out of the source)
    let pane = |name: &str| -> Vec<String> {
        let Some(i) = want.find(&format!("_{name}_description\"")) else { return Vec::new() };
        let rest = &want[i..];
        let body = &rest[rest.find('>').unwrap() + 1..rest.find("</Div>").unwrap()];
        body.split("<br />").enumerate().map(|(n, l)| if n == 0 { l } else { l.split_once(' ').map_or(l, |x| x.1) }.replace("&#39;", "'").replace("&amp;", "&")).collect()
    };
    let n = want.find("RuleDetailsPanel_RuleName\">").unwrap() + "RuleDetailsPanel_RuleName\">".len();
    let name = &want[n..n + want[n..].find('<').unwrap()];
    let details = serde_json::json!({"Name": name, "Supported": true, "ConditionDescriptions": pane("divCondition"), "ActionDescriptions": pane("divAction"), "ExceptionDescriptions": pane("divException")}).to_string();
    let details = details.as_str();
    let got = render_with("/ecp/RulesEditor/ViewInboxRuleDetails.aspx", "rfr=owa&exsvurl=1&id=61189d4e-a340-424b-a5bf-0d108c9d5e37%5c16936067873703460865", &[], true, None, Some(details)).await.unwrap_or_else(|e| panic!("refused: {e}"));
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    if let Some(d) = rule_page_diff(&want, &got) {
        panic!("{d}");
    }
}

fn phrase_lists(page: &str) -> Vec<Vec<serde_json::Value>> {
    ["AllConditions", "AllActions", "AllExceptions"]
        .iter()
        .map(|k| {
            let i = page.find(&format!("\"{k}\":")).expect("list") + k.len() + 3;
            serde_json::Deserializer::from_str(&page[i..]).into_iter::<Vec<serde_json::Value>>().next().expect("an array").expect("valid JSON")
        })
        .collect()
}

/// The page offers the lab's phrases without the ones the engine cannot run (`NOT_OFFERED`, trace section 16): every other phrase is the
/// lab's, byte for byte as JSON, in the lab's order.
#[tokio::test]
async fn the_offered_catalogue_is_the_labs_without_the_phrases_the_engine_cannot_run() {
    let Some(want) = available("r12d-NewInboxRule.aspx.body") else { return };
    let got = render_with("/ecp/RulesEditor/NewInboxRule.aspx", "rfr=owa&exsvurl=1", &[], false, None, None).await.unwrap_or_else(|e| panic!("refused: {e}"));
    let (got, want) = (phrase_lists(&got), phrase_lists(&want));
    let removed = super::inboxrules_ui::not_offered();
    assert_eq!(removed.len(), 5);
    for (g, w) in got.iter().zip(&want) {
        let kept: Vec<&serde_json::Value> = w.iter().filter(|p| !removed.contains(&p["Name"].as_str().unwrap_or(""))).collect();
        assert_eq!(g.iter().collect::<Vec<_>>(), kept);
    }
    // 22 + 10 + 22 phrases of the lab, five of them not offered
    assert_eq!(want.iter().map(Vec::len).sum::<usize>(), 54);
    assert_eq!(got.iter().map(Vec::len).sum::<usize>(), 49);
    // the formlets of the rest are the same types, so the editor markup stays valid (the ids follow their first use)
    assert!(removed.iter().all(|r| !got.iter().flatten().any(|p| p["Name"] == *r)));
}
