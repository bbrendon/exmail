//! The Regional settings page (slice 12d) against the lab capture of `ZZecp12e` (`analysis/raw/ecp-captures/o3-Customize_Regional.aspx.body`).
//!
//! The language options and the date/time sample sets come from the cultures of the OWA client (the .NET/ICU tables of the lab are not available),
//! so they are compared as lists below: the page without them is byte equal to the lab's, the time zone list is equal, and the language list is
//! a subset of the lab's, in the lab's order, whose names equal the lab's apart from the listed spelling differences.

use super::engine::Env;
use super::options_tests::{available, first_diff, norm, user_roles};
use super::shell::render_page;
use std::path::Path;

const DIR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";
const OWA: &str = "/srv/exchange/exchange-install/V15/ClientAccess/Owa";

fn rnd(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 + 3) as u8).collect()
}

async fn render() -> Result<String, String> {
    render_query("rfr=owa&exsvurl=1").await
}

async fn render_query(query: &str) -> Result<String, String> {
    let (_d, ctx) = user_roles("ZZecp12e").await;
    let dir = Path::new(DIR);
    let roles = super::EcpRoles { ctx: &ctx, client_dir: dir };
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let preload = |kind: &str, q: &str, _: &str, _: &str| -> Option<String> {
        match kind {
            "GetObjectService" if q.eq_ignore_ascii_case("/ecp/Customize/RegionalSettings.svc") => {
                let body = include_str!("../../tests/data/opt-regional-get.json");
                body.trim().strip_prefix("{\"d\":").and_then(|b| b.strip_suffix('}')).map(str::to_owned)
            }
            "RegionalData" => Some(super::regional_ui::encode(&super::regional_ui::page_data(Some(Path::new(OWA))))),
            _ => None,
        }
    };
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path: "/ecp/Customize/Regional.aspx", query, user_name: "ZZecp12e", canary: "x", random: &rnd, preload: &preload };
    render_page(&env).map(|r| r.html).map_err(|e| e.0)
}

/// The text between `<select ... id="...suffix"` and its `</select>`, and the page with that text taken out.
fn cut(page: &str, suffix: &str) -> (String, String) {
    let Some(at) = page.find(&format!("{suffix}\"")) else { return (String::new(), page.to_owned()) };
    let start = page[at..].find('>').map_or(at, |i| at + i + 1);
    let end = page[start..].find("</select>").map_or(page.len(), |i| start + i);
    (page[start..end].to_owned(), format!("{}{}", &page[..start], &page[end..]))
}

fn options(list: &str) -> Vec<(String, String)> {
    list.split("<option value=\"").skip(1).filter_map(|o| {
        let (v, rest) = o.split_once("\">")?;
        Some((v.to_owned(), rest.split("</option>").next()?.to_owned()))
    }).collect()
}

/// The descriptor line with the two dictionaries cut out.
fn without_sets(page: &str) -> String {
    page.lines().map(|l| {
        let Some(a) = l.find("\"LanguageDateSets\":") else { return l.to_owned() };
        let b = l.find("\"ProgressPopup").or_else(|| l[a..].find("\"NameProperty\"").map(|i| a + i)).unwrap_or(l.len());
        format!("{}{}", &l[..a], &l[b..])
    }).collect::<Vec<_>>().join("\n")
}

#[tokio::test]
async fn regional_page_matches_the_lab_capture() {
    let Some(want) = available("o3-Customize_Regional.aspx.body") else { return };
    if !Path::new(OWA).exists() {
        eprintln!("skipped: no OWA client");
        return;
    }
    let got = render().await.unwrap_or_else(|e| panic!("refused: {e}"));
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    let (mut g, mut w) = (norm(&got), norm(&want));
    let (gl, rest_g) = cut(&g, "ddlLanguage");
    let (wl, rest_w) = cut(&w, "ddlLanguage");
    g = rest_g;
    w = rest_w;
    let (gz, rest_g) = cut(&g, "ddlTimeZone");
    let (wz, rest_w) = cut(&w, "ddlTimeZone");
    assert!(options(&gz) == options(&wz), "time zone list differs");
    assert!(gz == wz, "time zone list markup differs");
    assert!(!options(&gz).is_empty());
    if let Some(d) = first_diff(&without_sets(&rest_g), &without_sets(&rest_w)) {
        panic!("{d}");
    }
    // languages: the cultures the lab also lists keep the lab's relative order where the native name is the same text; the others
    // (names the client's culture files spell differently, cultures without a language pack in the lab) are counted
    let (go, wo) = (options(&gl), options(&wl));
    assert!(!go.is_empty());
    let (mut last, mut same, mut order_breaks, mut other_name, mut unknown) = (0, 0, Vec::new(), 0, Vec::new());
    for (v, t) in &go {
        match wo.iter().position(|(x, _)| x == v) {
            None => unknown.push(v.clone()),
            Some(p) if wo[p].1 != *t => other_name += 1,
            Some(p) => {
                same += 1;
                if p < last {
                    order_breaks.push(v.clone());
                }
                last = last.max(p);
            }
        }
    }
    eprintln!("languages: {} of the lab's {}; same name {same}, other spelling {other_name}, not in the lab {unknown:?}, order breaks {order_breaks:?}", go.len(), wo.len());
    assert!(same > 20, "{same}");
    assert!(unknown.is_empty(), "{unknown:?}");
    assert!(order_breaks.is_empty(), "{order_breaks:?}");
}

#[test]
fn sample_sets_use_the_culture_names_and_patterns() {
    if !Path::new(OWA).exists() {
        return;
    }
    let d = super::regional_ui::page_data(Some(Path::new(OWA)));
    let v: serde_json::Value = serde_json::from_str(&d.date_sets).unwrap();
    // en-GB: lab `dd/MM/yyyy` -> 01/09/2013 in a left-to-right mark pair
    assert_eq!(v["en-GB"]["dd/MM/yyyy"], "\u{200E}01/09/2013\u{200E}");
    assert_eq!(v["de-DE"]["dd. MMM. yyyy"].as_str().map(|s| s.contains("2013")), Some(true));
    let t: serde_json::Value = serde_json::from_str(&d.time_sets).unwrap();
    assert_eq!(t["en-GB"]["HH:mm"], "\u{200E}01:01\u{200E} - \u{200E}23:59\u{200E}");
    // a right-to-left culture uses the right-to-left mark
    assert_eq!(v["ar-SA"]["dd/MM/yyyy"].as_str().map(|s| s.starts_with('\u{200F}')), Some(true));
}

/// `Customize/Regional.aspx?showhelp=false` (a primary slab on a slab page): what changes against `showhelp=true` is what changes in the
/// lab's pair of captures of `reatest2` (`sh-Regional.aspx.{true,false}.body`): the caption panel is `display:none`, the help link is not
/// written and `window.getHelpLink` is published (the form action also carries the query).
#[tokio::test]
async fn regional_page_with_showhelp_false_changes_what_the_lab_changes() {
    let (Some(lab_true), Some(lab_false)) = (available("sh-Regional.aspx.true.body"), available("sh-Regional.aspx.false.body")) else { return };
    if !Path::new(OWA).exists() {
        eprintln!("skipped: no OWA client");
        return;
    }
    let got_true = render_query("rfr=owa").await.unwrap_or_else(|e| panic!("refused: {e}"));
    let got_false = render_query("showhelp=false&rfr=owa").await.unwrap_or_else(|e| panic!("refused: {e}"));
    // the lines that exist on one side only, apart from the lab user's data
    let delta = |a: &str, b: &str| -> Vec<String> {
        let keep = |l: &str| l.contains("CaptionPanel\"") || l.contains("HelpLink") || l.contains("getHelpLink") || l.contains("helpLink") || l.contains("<form method");
        let (na, nb) = (norm(a), norm(b));
        let set: std::collections::HashSet<&str> = nb.lines().collect();
        na.lines().filter(|l| keep(l) && !set.contains(l)).map(str::to_owned).collect()
    };
    let (g1, g2) = (delta(&got_true, &got_false), delta(&got_false, &got_true));
    let (w1, w2) = (delta(&lab_true, &lab_false), delta(&lab_false, &lab_true));
    assert!(!g1.is_empty() && !g2.is_empty());
    assert_eq!(g1, w1, "lines only with the help shown");
    assert_eq!(g2, w2, "lines only with the help hidden");
}
