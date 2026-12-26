//! The Account page of the user options (`PersonalSettings/ViewAccount.slab`) against the lab capture of a ZZ mailbox user
//! (`analysis/raw/ecp-captures/o3-*`, git-ignored). Normalised: `__VIEWSTATE`, `ecpCanary` (see `options_tests::norm`) and the session's
//! download canary in the photo URLs of the answer (`msExchEcpCanary=` up to the next quote or ampersand).

use super::engine::Env;
use super::options_tests::{available, first_diff, norm, user_roles};
use super::shell::render_page;
use std::path::Path;

const DIR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";

fn rnd(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 + 3) as u8).collect()
}

/// The session's download canary has no fixed length: everything up to the end of the value is replaced.
fn canary(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("msExchEcpCanary=") {
        let (head, tail) = rest.split_at(i + "msExchEcpCanary=".len());
        out.push_str(head);
        out.push_str("CANARY");
        let end = tail.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')).unwrap_or(tail.len());
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

async fn render(path: &str, answer: &str) -> Result<String, String> {
    let (_d, ctx) = user_roles("ZZecp12g").await;
    // the lab user has POP and IMAP enabled (`PopImapDisabledQueryProcessor`)
    let ctx = ctx.with_named("PopImapDisabled", |c| Some(!c.allows("Get-CasMailbox")));
    let dir = Path::new(DIR);
    let roles = super::EcpRoles { ctx: &ctx, client_dir: dir };
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let preload = |kind: &str, q: &str, _: &str, _: &str| -> Option<String> {
        if kind == "ExecutingUserId" {
            // the identity of the answer (`Identity.FromExecutingUserId`)
            return answer.split("\"RawIdentity\":\"").nth(1).and_then(|r| r.split('"').next()).map(str::to_owned);
        }
        if kind != "GetObjectService" || !q.eq_ignore_ascii_case("/ecp/PersonalSettings/AccountInfo.svc") {
            return None;
        }
        answer.trim().strip_prefix("{\"d\":").and_then(|b| b.strip_suffix('}')).map(str::to_owned)
    };
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path, query: "rfr=owa", user_name: "ZZ Ecp Twelve G", canary: "x", random: &rnd, preload: &preload };
    render_page(&env).map(|r| r.html).map_err(|e| e.0)
}

#[tokio::test]
async fn account_page_matches_the_lab_capture() {
    let Some(want) = available("o3-PersonalSettings_ViewAccount.slab.body") else { return };
    let answer = include_str!("../../tests/data/acct-info-get.json");
    let got = render("/ecp/PersonalSettings/ViewAccount.slab", answer).await.unwrap_or_else(|e| panic!("refused: {e}"));
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    if let Some(d) = first_diff(&canary(&norm(&got)), &canary(&norm(&want))) {
        panic!("{d}");
    }
}
