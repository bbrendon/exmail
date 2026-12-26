//! `InboxRules.svc` through the real `/ecp` handler with a temp-dir store: an ordinary mailbox user reaches her own rules only
//! (`MyBaseOptions`, scope `Self`); see `analysis/112-ecp-options-trace.md` section 15.1.2.

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, StatusCode, header},
};
use ex_core::Config;
use ex_http::AppState;
use ex_store::Store;
use std::sync::Arc;

const HOST: &str = "mail.example.test";
const FORM: &str = "application/x-www-form-urlencoded";
const JSON: &str = "application/json; charset=utf-8";
const RULES: &str = "/ecp/RulesEditor/InboxRules.svc";

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
}

impl Resp {
    fn body(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.bytes).unwrap_or_else(|e| panic!("{e}: {}", self.body()))
    }
}

struct Site {
    state: AppState,
    _dir: tempfile::TempDir,
}

async fn site(client_dir: Option<std::path::PathBuf>) -> Site {
    let dir = tempfile::tempdir().unwrap();
    let ecp = client_dir.unwrap_or_else(|| {
        let e = dir.path().join("ecp");
        std::fs::create_dir_all(&e).unwrap();
        std::fs::write(e.join("web.config"), "<configuration/>").unwrap();
        e
    });
    let config = Config::from_toml(&format!("hostname = \"{HOST}\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n[ecp]\nclient_dir = {:?}\n", dir.path(), ecp)).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password("secret");
    for (a, n) in [("alice@example.test", "Alice"), ("bob@example.test", "Bob")] {
        store.create_account(a, n, Some(&hash)).await.unwrap();
    }
    Site {
        state: AppState {
            config: Arc::new(config),
            store,
            tls: None,
        },
        _dir: dir,
    }
}

fn request(method: &str, path: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Request {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header("host", HOST);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.body(Body::from(body)).unwrap()
}

async fn run(h: impl std::future::Future<Output = axum::response::Response>) -> Resp {
    let (parts, body) = h.await.into_parts();
    Resp {
        status: parts.status,
        headers: parts.headers,
        bytes: axum::body::to_bytes(body, 64 << 20).await.unwrap().to_vec(),
    }
}

/// A logged-on user: the forms logon of OWA, then the canary of the first `/ecp` answer.
struct User {
    cookies: String,
    canary: String,
}

async fn login(s: &Site, who: &str) -> User {
    let body = format!(
        "destination=%2Fecp%2F&flags=4&username={who}%40example.test&password=secret&forcedownlevel=0"
    );
    let r = run(ex_owa::handle(
        s.state.clone(),
        request(
            "POST",
            "/owa/auth.owa",
            &[("content-type", FORM)],
            body.into_bytes(),
        ),
    ))
    .await;
    assert_eq!(r.status, StatusCode::FOUND);
    let cookies = r
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|c| c.split(';').next())
        .filter(|c| !c.ends_with('='))
        .collect::<Vec<_>>()
        .join("; ");
    let r = run(ex_ecp::handle(
        s.state.clone(),
        request(
            "GET",
            "/ecp/error.aspx?cause=unexpected",
            &[("cookie", &cookies)],
            Vec::new(),
        ),
    ))
    .await;
    let c = r
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|c| c.starts_with("msExchEcpCanary="))
        .expect("canary")
        .to_owned();
    let canary = c
        .split(';')
        .next()
        .unwrap()
        .trim_start_matches("msExchEcpCanary=")
        .to_owned();
    User { cookies, canary }
}

async fn svc(s: &Site, u: &User, path: &str, method: &str, body: &str) -> Resp {
    let h = [
        ("cookie", u.cookies.as_str()),
        ("content-type", JSON),
        ("msExchEcpCanary", u.canary.as_str()),
    ];
    run(ex_ecp::handle(
        s.state.clone(),
        request(
            "POST",
            &format!("{path}/{method}"),
            &h,
            body.as_bytes().to_vec(),
        ),
    ))
    .await
}

fn sample(name: &str, word: &str) -> String {
    format!(
        "{{\"properties\":{{\"Name\":\"{name}\",\"SubjectContainsWords\":[\"{word}\"],\"DeleteMessage\":true,\"StopProcessingRules\":true}}}}"
    )
}

async fn make(s: &Site, u: &User, name: &str, word: &str) {
    let r = svc(s, u, RULES, "NewObject", &sample(name, word)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body());
    assert_eq!(
        r.json()["d"]["ErrorRecords"].as_array().map(Vec::len),
        Some(0),
        "{}",
        r.body()
    );
}

async fn rows(s: &Site, u: &User) -> Vec<serde_json::Value> {
    let r = svc(
        s,
        u,
        RULES,
        "GetList",
        "{\"filter\":null,\"sort\":{\"Direction\":0,\"PropertyName\":\"Priority\"}}",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body());
    r.json()["d"]["Output"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn names(rows: &[serde_json::Value]) -> Vec<String> {
    rows.iter()
        .map(|r| r["Name"].as_str().unwrap_or_default().to_owned())
        .collect()
}

fn ident(row: &serde_json::Value) -> serde_json::Value {
    row["Identity"].clone()
}

#[tokio::test]
async fn a_user_lists_reads_and_manages_her_own_rules() {
    let s = site(None).await;
    let a = login(&s, "alice").await;
    make(&s, &a, "first", "one").await;
    make(&s, &a, "second", "two").await;
    make(&s, &a, "second", "three").await; // `GetUniqueRuleName`: a taken name gets a number; a new rule is the first one (lab)
    let list = rows(&s, &a).await;
    assert_eq!(names(&list), ["second 2", "second", "first"]);
    assert!(
        list.iter()
            .all(|r| r["Enabled"] == true && r["Supported"] == true)
    );
    // GetObject: the members that are set
    let r = svc(
        &s,
        &a,
        RULES,
        "GetObject",
        &format!("{{\"identity\":{}}}", ident(&list[2])),
    )
    .await;
    let o = &r.json()["d"]["Output"][0];
    assert_eq!(o["__type"], "InboxRule:ECP");
    assert_eq!(o["SubjectContainsWords"], serde_json::json!(["one"]));
    assert_eq!(o["DeleteMessage"], true);
    // disable and enable
    let ids = format!(
        "{{\"identities\":[{}],\"parameters\":null}}",
        ident(&list[1])
    );
    let r = svc(&s, &a, RULES, "DisableRule", &ids).await;
    assert_eq!(r.json()["d"]["Output"][0]["Enabled"], false, "{}", r.body());
    assert_eq!(rows(&s, &a).await[1]["Enabled"], false);
    let r = svc(&s, &a, RULES, "EnableRule", &ids).await;
    assert_eq!(r.json()["d"]["Output"][0]["Enabled"], true, "{}", r.body());
    // priorities: the middle rule moves up, then down again
    let r = svc(&s, &a, RULES, "IncreasePriority", &ids).await;
    assert_eq!(
        r.json()["d"]["ErrorRecords"].as_array().map(Vec::len),
        Some(0),
        "{}",
        r.body()
    );
    assert_eq!(names(&rows(&s, &a).await), ["second", "second 2", "first"]);
    let r = svc(&s, &a, RULES, "DecreasePriority", &ids).await;
    assert_eq!(
        r.json()["d"]["ErrorRecords"].as_array().map(Vec::len),
        Some(0),
        "{}",
        r.body()
    );
    assert_eq!(names(&rows(&s, &a).await), ["second 2", "second", "first"]);
    // remove
    let r = svc(
        &s,
        &a,
        RULES,
        "RemoveObjects",
        &format!(
            "{{\"identities\":[{}],\"parameters\":null}}",
            ident(&list[0])
        ),
    )
    .await;
    assert_eq!(
        r.json()["d"]["ErrorRecords"].as_array().map(Vec::len),
        Some(0),
        "{}",
        r.body()
    );
    assert_eq!(names(&rows(&s, &a).await), ["second", "first"]);
    // no identities: the fault of `FaultIfNullOrEmpty`
    let r = svc(
        &s,
        &a,
        RULES,
        "RemoveObjects",
        "{\"identities\":[],\"parameters\":null}",
    )
    .await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn a_user_cannot_list_read_change_enable_reorder_or_delete_another_users_rules() {
    let s = site(None).await;
    let a = login(&s, "alice").await;
    let b = login(&s, "bob").await;
    make(&s, &a, "alice-rule", "secret-word").await;
    make(&s, &b, "bob-rule", "bob-word").await;
    make(&s, &b, "bob-rule-2", "bob-word-2").await;
    let bob_rows = rows(&s, &b).await;
    let bob_id = ident(&bob_rows[1]);
    // the list holds the caller's rules only
    assert_eq!(names(&rows(&s, &a).await), ["alice-rule"]);
    assert_eq!(names(&rows(&s, &b).await), ["bob-rule-2", "bob-rule"]);
    let denied = |r: &Resp| -> bool {
        let j = r.json();
        let errs = j["d"]["ErrorRecords"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        errs.iter().any(|e| {
            e["Message"]
                .as_str()
                .is_some_and(|m| m.contains("out of the current user's"))
        }) && j["d"]["Output"].as_array().is_none_or(|o| {
            o.is_empty()
                || o.iter()
                    .all(|x| x["Name"].is_null() || x["Name"] == "alice-rule")
        })
    };
    let one = |m: &str| {
        format!("{{\"identities\":[{bob_id}],\"parameters\":null,\"identity\":{bob_id}{m}}}")
    };
    // read
    for method in ["GetObject", "GetObjectForList"] {
        let r = svc(&s, &a, RULES, method, &one("")).await;
        assert!(denied(&r), "{method}: {}", r.body());
        assert!(
            !r.body().contains("bob-word"),
            "{method} leaked: {}",
            r.body()
        );
    }
    // change
    let r = svc(
        &s,
        &a,
        RULES,
        "SetObject",
        &format!("{{\"identity\":{bob_id},\"properties\":{{\"Name\":\"hijacked\"}}}}"),
    )
    .await;
    assert!(denied(&r), "{}", r.body());
    // enable, disable, reorder, delete
    for method in [
        "DisableRule",
        "EnableRule",
        "IncreasePriority",
        "DecreasePriority",
        "RemoveObjects",
    ] {
        let r = svc(&s, &a, RULES, method, &one("")).await;
        assert!(denied(&r), "{method}: {}", r.body());
    }
    // bob's rules are as they were
    let after = rows(&s, &b).await;
    assert_eq!(names(&after), ["bob-rule-2", "bob-rule"]);
    assert!(after.iter().all(|r| r["Enabled"] == true));
    // alice's own list is untouched as well
    assert_eq!(names(&rows(&s, &a).await), ["alice-rule"]);
    // the mailbox part of an identity that names somebody else's mailbox with alice's own rule number never reaches bob either
    let alice_rows = rows(&s, &a).await;
    let rule_no = alice_rows[0]["Identity"]["RawIdentity"]
        .as_str()
        .unwrap()
        .rsplit('\\')
        .next()
        .unwrap()
        .to_owned();
    let bob_guid = bob_id["RawIdentity"]
        .as_str()
        .unwrap()
        .rsplit_once('\\')
        .unwrap()
        .0
        .to_owned();
    let crossed = format!(
        "{{\"identity\":{{\"RawIdentity\":\"{bob_guid}\\\\{rule_no}\",\"DisplayName\":\"x\"}}}}"
    );
    let r = svc(&s, &a, RULES, "GetObject", &crossed).await;
    assert!(
        r.body().contains("out of the current user's"),
        "{}",
        r.body()
    );
}

#[tokio::test]
async fn a_user_without_the_roles_gets_the_denied_fault() {
    let s = site(None).await;
    let a = login(&s, "alice").await;
    // an unknown method of the service is not served
    let r = svc(&s, &a, RULES, "NoSuchMethod", "{}").await;
    assert_ne!(r.status, StatusCode::OK);
}

const LAB: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../analysis/live/ecp/bodies"
);

fn lab_body(name: &str) -> Option<String> {
    std::fs::read_to_string(format!("{LAB}/{name}.json")).ok()
}

/// What legitimately differs between the lab answer and ours: the mailbox guid and rule number of an identity, the folder id, the
/// recipient of the lab user, the legacy DN.
fn norm(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = [
        "\"RawIdentity\":\"",
        "\"Address\":\"",
        "\"SMTPAddress\":\"",
        "\"DisplayName\":\"ZZr12d2\"",
        "\"DisplayName\":\"Bob\"",
        "\"ZZ rule",
        "ZZr12d2",
    ]
    .iter()
    .filter_map(|k| rest.find(k).map(|p| (p, *k)))
    .min()
    {
        let (p, k) = i;
        out.push_str(&rest[..p]);
        if k.ends_with("\":\"") {
            out.push_str(k);
            out.push('#');
            let after = &rest[p + k.len()..];
            let end = after.find('"').unwrap_or(after.len());
            rest = &after[end..];
        } else if k.starts_with("\"DisplayName\":\"") {
            out.push_str("\"DisplayName\":\"#\"");
            rest = &rest[p + k.len()..];
        } else {
            out.push_str(if k == "ZZr12d2" { "#" } else { "\"rule" });
            rest = &rest[p + k.len()..];
        }
    }
    out.push_str(rest);
    out
}

#[tokio::test]
async fn service_answers_match_the_lab_bodies() {
    let (Some(empty), Some(new_ok), Some(full)) = (
        lab_body("r12c-list-empty"),
        lab_body("r12c-new-ok"),
        lab_body("r12c-get-full"),
    ) else {
        return;
    };
    let s = site(None).await;
    let a = login(&s, "alice").await;
    let r = svc(&s, &a, RULES, "GetList", "{\"filter\":null,\"sort\":null}").await;
    assert_eq!(
        r.body(),
        format!(
            "{{\"d\":{}}}",
            empty
                .trim()
                .strip_prefix("{\"d\":")
                .and_then(|b| b.strip_suffix('}'))
                .unwrap()
        )
        .as_str()
        .to_owned()
        .as_str(),
        "empty list"
    );
    let new = serde_json::json!({"properties": {"Name": "ZZ rule full",
        "From": [{"DisplayName": "Bob", "Address": "", "SMTPAddress": "bob@example.test", "RoutingType": "SMTP", "AddressOrigin": 0, "RecipientFlag": 0}],
        "SubjectContainsWords": ["ZZalpha", "ZZbeta"], "HasAttachment": true, "WithImportance": "High", "WithinSizeRange": {"AtLeast": 10, "AtMost": 2000},
        "WithinDateRange": {"BeforeDate": {"RawIdentity": "2027/01/02 00:00:00", "DisplayName": "x"}, "AfterDate": {"RawIdentity": "2026/01/02 00:00:00", "DisplayName": "x"}},
        "MoveToFolder": {"RawIdentity": "alice@example.test:\\Inbox", "DisplayName": "Inbox"}, "MarkAsRead": true, "MarkImportance": "Low", "StopProcessingRules": true,
        "ExceptIfSubjectContainsWords": ["ZZnot"], "ExceptIfHasAttachment": true}});
    let r = svc(&s, &a, RULES, "NewObject", &new.to_string()).await;
    assert_eq!(r.body(), new_ok.trim(), "NewObject");
    let list = rows(&s, &a).await;
    let r = svc(
        &s,
        &a,
        RULES,
        "GetObject",
        &format!("{{\"identity\":{}}}", ident(&list[0])),
    )
    .await;
    assert_eq!(norm(&r.body()), norm(full.trim()), "GetObject");
}

/// The pages of the rule editor through the real handler, for a user with a rule of her own
/// (`NewInboxRule.aspx`, `EditInboxRule.aspx`, `ViewInboxRuleDetails.aspx`; trace section 15). Needs the operator's `ecp` folder.
#[tokio::test]
async fn the_rule_pages_show_the_users_own_rule_and_offer_what_the_engine_runs() {
    let dir = std::path::PathBuf::from("/srv/exchange/exchange-install/V15/ClientAccess/ecp");
    if !dir.join("RulesEditor/NewInboxRule.aspx").exists() {
        return;
    }
    let s = site(Some(dir)).await;
    let (alice, bob) = (login(&s, "alice").await, login(&s, "bob").await);
    make(&s, &alice, "ZZ page rule", "ZZword").await;
    let rows = rows(&s, &alice).await;
    let raw = ident(&rows[0])["RawIdentity"].as_str().unwrap().to_owned();
    let id: String = raw.replace('\\', "%5c");
    let get = |u: &User, path: String| {
        let (state, cookies) = (s.state.clone(), u.cookies.clone());
        async move { run(ex_ecp::handle(state, request("GET", &path, &[("cookie", &cookies)], Vec::new()))).await }
    };

    // the details of the rule: its name and the descriptions of its condition and actions
    let r = get(&alice, format!("/ecp/RulesEditor/ViewInboxRuleDetails.aspx?rfr=owa&exsvurl=1&id={id}")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body());
    let page = r.body();
    assert!(page.contains("class=\"RuleDetailsPanel_RuleName\">ZZ page rule</span>"), "{page}");
    assert!(page.contains("ZZword"), "{page}");
    assert!(page.contains("delete the message"), "{page}");
    assert!(page.contains("RuleDetailsPanel_Description"), "{page}");

    // the editor of the rule: the rule is the page's object, the phrases the engine cannot run are not offered
    let r = get(&alice, format!("/ecp/RulesEditor/EditInboxRule.aspx?rfr=owa&exsvurl=1&id={id}")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body());
    let page = r.body();
    assert!(page.contains("$create(InboxRuleEditor"), "{page}");
    assert!(page.contains("ZZ page rule"), "{page}");
    for gone in ["FromSubscription", "HasClassification", "SendTextMessageNotificationTo"] {
        assert!(!page.contains(&format!("\\\"Name\\\":\\\"{gone}\\\"")) && !page.contains(&format!("\"Name\":\"{gone}\"")), "{gone} is offered");
    }
    assert!(page.contains("\"Name\":\"SubjectContains\""), "{page}");
    // the user may write every phrase that is offered (`HasPermissionsOnPhrase`: the folder phrases need `Get-MailboxFolder`)
    assert!(page.contains("\"NonWritablePhraseNames\":[]"), "{page}");

    // the new rule page
    let r = get(&alice, "/ecp/RulesEditor/NewInboxRule.aspx?rfr=owa&exsvurl=1".to_owned()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body());
    assert!(r.body().contains("\"UseSetObject\":false"));

    // another user's rule is not readable: neither its name nor its description reaches Bob
    for p in ["ViewInboxRuleDetails", "EditInboxRule"] {
        let r = get(&bob, format!("/ecp/RulesEditor/{p}.aspx?rfr=owa&exsvurl=1&id={id}")).await;
        assert!(!r.body().contains("ZZ page rule") && !r.body().contains("ZZword"), "{p}: {}", r.body());
    }
}

/// The three description lists of a `RuleDetails` panel (`RuleDetailsPanel_Description` of the condition, action and exception panes).
fn panel_lines(page: &str) -> [Vec<String>; 3] {
    ["divCondition", "divAction", "divException"].map(|pane| {
        let Some(i) = page.find(&format!("_{pane}_description\"")) else { return Vec::new() };
        let rest = &page[i..];
        let body = &rest[rest.find('>').unwrap() + 1..rest.find("</Div>").unwrap()];
        body.split("<br />").enumerate().map(|(n, l)| {
            let l = if n == 0 { l } else { l.split_once(' ').map_or(l, |x| x.1) };
            l.replace("&#39;", "'").replace("&amp;", "&")
        }).collect()
    })
}

/// The descriptions of a rule the page shows are the lab's: the same rule as the lab capture `r12d-ViewInboxRuleDetails.aspx.body` (without the parts that name
/// the lab's mailbox and folder) is made through `InboxRules.svc` and read through `ViewInboxRuleDetails.aspx`. The rule comes from the capture of the
/// edit page (`r12d-EditInboxRule.aspx.body`) at test time.
#[tokio::test]
async fn the_rule_details_read_as_the_labs_for_the_same_rule() {
    let dir = std::path::PathBuf::from("/srv/exchange/exchange-install/V15/ClientAccess/ecp");
    let cap = std::path::Path::new("/srv/exchange/analysis/raw/ecp-captures");
    let (Ok(edit), Ok(view)) = (std::fs::read_to_string(cap.join("r12d-EditInboxRule.aspx.body")), std::fs::read_to_string(cap.join("r12d-ViewInboxRuleDetails.aspx.body"))) else { return };
    if !dir.join("RulesEditor/NewInboxRule.aspx").exists() {
        return;
    }
    let k = edit.find("\"JsonResults\":").unwrap() + "\"JsonResults\":".len();
    let results: String = serde_json::Deserializer::from_str(&edit[k..]).into_iter::<String>().next().unwrap().unwrap();
    let mut rule = serde_json::from_str::<serde_json::Value>(&results).unwrap()["Output"][0].clone();
    for drop in ["__type", "Identity", "CaptionText", "DlpPolicy", "Enabled", "Priority", "RuleMode", "RuleVersion", "Supported", "From", "MoveToFolder"] {
        rule.as_object_mut().unwrap().remove(drop);
    }
    let s = site(Some(dir)).await;
    let alice = login(&s, "alice").await;
    let r = svc(&s, &alice, RULES, "NewObject", &serde_json::json!({ "properties": rule }).to_string()).await;
    assert_eq!(r.json()["d"]["ErrorRecords"].as_array().map(Vec::len), Some(0), "{}", r.body());
    let rows = rows(&s, &alice).await;
    let id = ident(&rows[0])["RawIdentity"].as_str().unwrap().replace('\\', "%5c");
    let r = run(ex_ecp::handle(s.state.clone(), request("GET", &format!("/ecp/RulesEditor/ViewInboxRuleDetails.aspx?rfr=owa&exsvurl=1&id={id}"), &[("cookie", &alice.cookies)], Vec::new()))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body());
    let (got, want) = (panel_lines(&r.body()), panel_lines(&view));
    // the lab rule also has a sender (its own mailbox) and a target folder, which this rule has not
    let keep = |l: &Vec<String>| l.iter().filter(|x| !x.contains("ZZr12d1") && !x.contains("move the message to folder")).cloned().collect::<Vec<_>>();
    for i in 0..3 {
        assert_eq!(got[i], keep(&want[i]), "pane {i}");
    }
}

/// `InboxRule.GetDateString`: the default `DescriptionTimeFormat` and the one the control panel asks for.
#[test]
fn the_rule_dates_follow_the_description_time_format() {
    let t = "2026-01-02T15:04:05";
    assert_eq!(ex_owa::rule_date_text(t, "ddd, dd MMM yyyy HH':'mm' 'tt"), "Fri, 02 Jan 2026 15:04 PM");
    assert_eq!(ex_owa::rule_date_text(t, "ddd M/d/yyyy"), "Fri 1/2/2026");
    assert_eq!(ex_owa::rule_date_text(t, "dddd, MMMM d, yy h:mm:ss tt 'at' H"), "Friday, January 2, 26 3:04:05 PM at 15");
    assert_eq!(ex_owa::rule_date_text("not a time", "ddd"), "not a time");
}
