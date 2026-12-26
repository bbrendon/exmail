//! Slice 10c: the transport rule editor against the lab capture. exmail offers a part of the lab's catalogue (26 conditions, 26
//! exceptions, 15 actions), so the expectation is the lab page REDUCED to that catalogue: the phrases of the three arrays are cut by
//! name, the formlet controls no kept phrase needs are dropped and the others renumbered (`ctlNN` ids and names, in the order the
//! phrases first need them), and `NonWritablePhraseNames` loses the phrases exmail does not offer and gains the settings it does not
//! honour. Normalised (analysis/110d-ecp-transportrule-editor-trace.md): the canary and view state lines (as everywhere) and the
//! `Today` of the date pickers.

use super::engine::Env;
use super::shell::render_page;
use super::tests::{LabRoles, ex_ecp_strings, first_diff, rnd};
use std::path::Path;

const DIR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";
const CAPS: &str = "/srv/exchange/analysis/raw/ecp-captures";
const CONDITIONS: [&str; 26] = [
    "From", "SentTo", "FromScope", "SentToScope", "FromMemberOf", "SentToMemberOf", "SubjectOrBodyContains", "FromAddressContains", "RecipientAddressContains", "SubjectOrBodyMatchesPatterns", "FromAddressMatchesPatterns",
    "RecipientAddressMatchesPatterns", "AnyOfRecipientAddressContainsWords", "AnyOfRecipientAddressMatchesPatterns", "AttachmentNameMatchesPatterns", "SubjectContainsWords", "SubjectMatchesPatterns", "SCLOver", "WithImportance",
    "HeaderContains", "HeaderMatches", "AttachmentExtensionMatchesWords", "AttachmentSizeOver", "MessageSizeOver", "SenderDomainIs", "RecipientDomainIs",
];
const ACTIONS: [&str; 15] = [
    "ModerateMessageByUser", "RedirectMessage", "RejectMessage", "RejectMessageEnhancedStatusCode", "DeleteMessage", "BlindCopyTo", "AppendHtmlDisclaimer", "PrependHtmlDisclaimer", "RemoveHeader", "AddToRecipient", "CopyTo",
    "ModerateMessageByManager", "PrependSubject", "SetHeaderName", "SetSCL",
];
/// What exmail does not honour (`TransportRuleEditor.NonWritablePhraseNameList`): added to the lab's list.
const NOT_HONOURED: [&str; 2] = ["SetAuditSeverity", "DlpPolicy"];

/// Index after the matching close of the bracket at `open` (strings are skipped).
fn close_of(s: &str, open: usize) -> usize {
    let b = s.as_bytes();
    let (mut d, mut i, mut ins) = (0i32, open, false);
    while i < b.len() {
        let c = b[i];
        if ins {
            if c == b'\\' {
                i += 1;
            } else if c == b'"' {
                ins = false;
            }
        } else if c == b'"' {
            ins = true;
        } else if c == b'[' || c == b'{' {
            d += 1;
        } else if c == b']' || c == b'}' {
            d -= 1;
            if d == 0 {
                return i + 1;
            }
        }
        i += 1;
    }
    panic!("unbalanced");
}

/// The phrase objects of `"Key":[...]`, byte for byte.
fn phrase_objects<'a>(s: &'a str, key: &str) -> (usize, usize, Vec<&'a str>) {
    let start = s.find(&format!("\"{key}\":[")).unwrap() + key.len() + 3;
    let end = close_of(s, start);
    let mut out = Vec::new();
    let mut i = start + 1;
    while i < end - 1 {
        let e = close_of(s, i);
        out.push(&s[i..e]);
        i = e + 1;
    }
    (start, end, out)
}

fn phrase_name(o: &str) -> &str {
    let i = o.find("\"Name\":\"").unwrap() + 8;
    // the phrase's own `Name` is the one before `"Parameters"`
    let j = o.find(",\"Parameters\":[").unwrap();
    let k = o[..j].rfind("\"Name\":\"").unwrap() + 8;
    let _ = i;
    &o[k..j - 1]
}

/// The formlet of a parameter, by the lab's number (`ctlNN`).
fn formlet_of(o: &str) -> Vec<u32> {
    let mut v = Vec::new();
    let mut rest = o;
    while let Some(i) = rest.find("\"__type\":\"") {
        rest = &rest[i + 10..];
        let ty = &rest[..rest.find(':').unwrap()];
        let n = match ty {
            "PeopleParameter" => 1,
            "EnumParameter" | "NumberEnumParameter" => 2,
            "StringArrayParameter" => 3,
            "StringParameter" => {
                if rest.contains("\"MultiLine\":true") && rest.find("\"MultiLine\":true") < rest.find("\"__type\"").or(Some(usize::MAX)) { 10 } else { 6 }
            }
            "ByteQuantifiedSizeParameter" => 7,
            _ => 0,
        };
        if n != 0 {
            v.push(n);
        }
    }
    v
}

/// The lab page reduced to exmail's catalogue.
pub(super) fn reduce(lab: &str) -> String {
    let mut s = lab.to_owned();
    let mut order: Vec<u32> = Vec::new();
    let mut kept_names: Vec<String> = Vec::new();
    // the arrays, last first (the offsets of the earlier ones stay valid)
    let mut cuts = Vec::new();
    for (key, keep) in [("AllConditions", CONDITIONS.iter().map(|c| (*c).to_owned()).collect::<Vec<_>>()), ("AllActions", ACTIONS.iter().map(|c| (*c).to_owned()).collect()), ("AllExceptions", CONDITIONS.iter().map(|c| format!("ExceptIf{c}")).collect())] {
        let (a, b, objs) = phrase_objects(&s, key);
        let kept: Vec<&str> = objs.iter().copied().filter(|o| keep.iter().any(|k| k == phrase_name(o))).collect();
        assert_eq!(kept.len(), keep.len(), "{key}: every catalogue phrase is in the lab");
        for o in &kept {
            kept_names.push(phrase_name(o).to_owned());
        }
        cuts.push((a, b, format!("[{}]", kept.join(","))));
    }
    // the formlets of the kept phrases in the order they first appear (conditions, actions, exceptions)
    let mut by_key = Vec::new();
    for (a, b, _) in &cuts {
        by_key.push(s[*a..*b].to_owned());
    }
    for (i, (_, _, kept)) in cuts.iter().enumerate() {
        let _ = i;
        let mut j = 1;
        while j < kept.len() {
            if kept.as_bytes()[j] == b'{' {
                let e = close_of(kept, j);
                for n in formlet_of(&kept[j..e]) {
                    if !order.contains(&n) {
                        order.push(n);
                    }
                }
                j = e;
            }
            j += 1;
        }
    }
    cuts.sort_by_key(|c| std::cmp::Reverse(c.0));
    for (a, b, text) in cuts {
        s.replace_range(a..b, &text);
    }
    // NonWritablePhraseNames: the lab's list without the phrases exmail does not offer, then what it does not honour
    let key = "\"NonWritablePhraseNames\":[";
    let a = s.find(key).unwrap() + key.len() - 1;
    let b = close_of(&s, a);
    let lab_list: Vec<String> = s[a + 1..b - 1].split(',').filter(|x| !x.is_empty()).map(|x| x.trim_matches('"').to_owned()).collect();
    let mut list: Vec<String> = lab_list.into_iter().filter(|n| kept_names.contains(n)).collect();
    list.extend(NOT_HONOURED.iter().map(|n| (*n).to_owned()));
    s.replace_range(a..b, &format!("[{}]", list.iter().map(|n| format!("\"{n}\"")).collect::<Vec<_>>().join(",")));

    // the formlet markup
    // the editor's id: `transportRuleEditor` on the new page, `TransportRuleEditor` on the edit page
    let eid = if s.contains("_transportRuleEditor_ctl01\"") { "transportRuleEditor" } else { "TransportRuleEditor" };
    let p = &format!("ResultPanePlaceHolder_contentContainer_{eid}");
    let start = |n: u32| s.find(&format!("<div id=\"{p}_ctl{n:02}\"")).unwrap();
    let hidden_end = s.find(&format!("<div id=\"{p}_staticOptionsPanel\"")).unwrap();
    let mut segs: Vec<(u32, String)> = Vec::new();
    for n in 1..=13u32 {
        let from = start(n);
        let to = if n == 13 { hidden_end } else { start(n + 1) };
        let mut seg = s[from..to].to_owned();
        if n == 13 {
            let cut = seg.rfind("\r\n").unwrap();
            seg.truncate(cut);
        }
        segs.push((n, seg));
    }
    let tail = {
        let from = start(13);
        let seg = &s[from..hidden_end];
        seg[seg.rfind("\r\n").unwrap()..].to_owned()
    };
    let renumber = |text: &str, from: u32, to: u32| text.replace(&format!("{p}_ctl{from:02}"), &format!("{p}_ctl{to:02}")).replace(&format!("{eid}$ctl{from:02}$"), &format!("{eid}$ctl{to:02}$"));
    let kept_markup: String = order.iter().enumerate().map(|(i, n)| renumber(&segs.iter().find(|(m, _)| m == n).unwrap().1, *n, i as u32 + 1)).collect();
    let first = start(1);
    s.replace_range(first..hidden_end, &format!("{kept_markup}{tail}"));

    // the descriptors of the formlets
    let sa = s.find("Sys.Application.add_init(function() {").unwrap();
    // (an uplevel page has the `WebForm_OnSubmit` script before it)
    let sb = sa + s[sa..].find("//]]>").unwrap();
    let script = s[sa..sb].to_owned();
    let mut blocks: Vec<String> = script.split("Sys.Application.add_init(function() {").skip(1).map(|b| format!("Sys.Application.add_init(function() {{{b}")).collect();
    let marker = format!("{p}_ctl");
    blocks.retain_mut(|b| {
        let Some(i) = b.find(&marker) else { return true };
        let nn: u32 = b[i + marker.len()..i + marker.len() + 2].parse().unwrap_or(0);
        if (1..=13).contains(&nn) && !b.contains("$create(NumericInputBehavior, {\"id\":\"") || (1..=13).contains(&nn) && b.contains(&format!("{marker}{nn:02}_ctl00_ctl00")) {
            match order.iter().position(|n| *n == nn) {
                Some(pos) => {
                    *b = renumber(b, nn, pos as u32 + 1);
                    true
                }
                None => false,
            }
        } else {
            if b.contains(&format!("\"id\":\"{marker}14\"")) {
                *b = b.replace(&format!("\"id\":\"{marker}14\""), &format!("\"id\":\"{marker}{:02}\"", order.len() + 1));
            }
            true
        }
    });
    s.replace_range(sa..sb, &blocks.concat());
    s
}

/// The `Today` of the capture's date pickers (the regional settings the host answers: the time of the capture).
fn today_of(lab: &str) -> String {
    // a page without date pickers has none
    let Some(i) = lab.find("\"Today\":\"").map(|i| i + 9) else { return String::new() };
    lab[i..i + lab[i..].find('"').unwrap()].to_owned()
}

fn render(path: &str, query: &str, today: &str, preload: &dyn Fn(&str, &str, &str, &str) -> Option<String>) -> Option<Result<String, String>> {
    let dir = Path::new(DIR);
    if !dir.join("default.aspx").exists() || ex_ecp_strings(dir).is_none() {
        eprintln!("skipped: no operator files");
        return None;
    }
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let roles = LabRoles;
    let pre = |kind: &str, q: &str, a: &str, b: &str| -> Option<String> {
        if kind == "UserPreferences" {
            return Some(format!("{{\"TimeFormat\":\"h:mm tt\",\"DateFormat\":\"M/d/yyyy\",\"WeekStartDay\":0,\"Today\":\"{today}\"}}"));
        }
        preload(kind, q, a, b)
    };
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path, query, user_name: "svc-rea", canary: "x", random: &rnd, preload: &pre };
    Some(render_page(&env).map(|r| r.html).map_err(|e| e.0))
}

fn norm(s: &str) -> String {
    s.split('\n').filter(|l| !l.contains("name=\"ecpCanary\"") && !l.contains("name=\"__VIEWSTATE\"")).collect::<Vec<_>>().join("\n")
}

fn no_preload(_: &str, _: &str, _: &str, _: &str) -> Option<String> {
    None
}

/// The page against the reduced lab capture.
fn golden(path: &str, query: &str, capture: &str, preload: &dyn Fn(&str, &str, &str, &str) -> Option<String>) {
    let cap = Path::new(CAPS).join(capture);
    if !cap.exists() {
        eprintln!("skipped: no capture");
        return;
    }
    let lab = std::fs::read_to_string(&cap).unwrap();
    let Some(out) = render(path, query, &today_of(&lab), preload) else { return };
    let got = out.unwrap_or_else(|e| panic!("{path}?{query}: {e}"));
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    let want = reduce(&lab);
    if let Ok(o) = std::env::var("WF_WANT") {
        let _ = std::fs::write(o, &want);
    }
    if let Some(d) = first_diff(&norm(&got), &norm(&want)) {
        panic!("{path}?{query}: {d}");
    }
}

/// What the lab's typed service answered while the page rendered: the pane's own `JsonResults` of the captured page.
fn answer_of(capture: &'static str) -> impl Fn(&str, &str, &str, &str) -> Option<String> {
    move |kind, svc, _, _| {
        if kind != "DssCall" || !["ruleseditor/transportrules.svc", "usersgroups/managementroles.svc"].iter().any(|s| svc.eq_ignore_ascii_case(s)) {
            return None;
        }
        let t = std::fs::read_to_string(Path::new(CAPS).join(capture)).ok()?;
        let i = t.find("\"JsonResults\":")? + "\"JsonResults\":".len();
        let b = t.as_bytes();
        let mut end = i + 1;
        while b[end] != b'"' {
            end += if b[end] == b'\\' { 2 } else { 1 };
        }
        serde_json::from_str(&t[i..=end]).ok()
    }
}

#[test]
fn new_transport_rule_matches_the_reduced_lab_capture() {
    golden("/ecp/RulesEditor/NewTransportRule.aspx", "pwmcid=1&exsvurl=1", "p-tr-new.body", &no_preload);
}

/// The ids of the rule the lab pages were captured with (`ZZ-tr10c-editor`, removed afterwards).
const RULE_ID: &str = "10c23eb8-b141-4abd-af8f-c1b6ce09fa81";

#[test]
fn edit_transport_rule_matches_the_reduced_lab_capture() {
    golden("/ecp/RulesEditor/EditTransportRule.aspx", &format!("pwmcid=1&id={RULE_ID}&exsvurl=1"), "p-tr-edit.body", &answer_of("p-tr-edit.body"));
}

#[test]
fn copy_transport_rule_matches_the_reduced_lab_capture() {
    golden("/ecp/RulesEditor/NewTransportRule.aspx", &format!("pwmcid=1&mode=copy&id={RULE_ID}&exsvurl=1"), "p-tr-copy.body", &answer_of("p-tr-copy.body"));
}

#[test]
fn view_management_role_matches_the_lab_capture() {
    let cap = Path::new(CAPS).join("ec-ViewManagementRoles.body");
    if !cap.exists() {
        eprintln!("skipped: no capture");
        return;
    }
    let preload = answer_of("ec-ViewManagementRoles.body");
    let query = "isNarrow=t&id=e46ee498-f097-495a-80fb-bd164247bd0a";
    let Some(out) = render("/ecp/Pickers/ViewManagementRoles.aspx", query, "", &preload) else { return };
    let got = out.unwrap_or_else(|e| panic!("{e}"));
    let lab = std::fs::read_to_string(&cap).unwrap();
    assert_eq!(norm(&got.replace('\r', "")).trim(), norm(&lab.trim_start_matches('\u{feff}').replace('\r', "")).trim());
}

/// The presets of the `configId` menu items of `TransportRules.slab` that exmail's catalogue can show.
#[test]
fn new_transport_rule_presets_match_the_reduced_lab_captures() {
    for n in [3, 4, 6, 7, 8, 9, 10, 11] {
        golden("/ecp/RulesEditor/NewTransportRule.aspx", &format!("pwmcid=1&configId={n}&exsvurl=1"), &format!("p-tr-new-c{n}.body"), &no_preload);
    }
}
