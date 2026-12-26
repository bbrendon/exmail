//! The Calendar page (slice 12d) against the lab capture of `ZZecp12f` (`analysis/raw/ecp-captures/o3-calendar.aspx.body`).
//!
//! exmail has no `Get-CalendarNotification` and no text messaging, so the lab's `CalendarNotification` slab is dropped like a role failure
//! (`SlabTable.Refactor`). The capture is therefore normalised before the comparison; every change is listed here:
//! 1. the `CalendarNotification` frame and its script descriptors are removed (`ResultPanePlaceHolder_ctl00_ctl03`);
//! 2. the later frames move up one number (`ctl04` -> `ctl03`, `ctl05` -> `ctl04`), as the engine numbers the slabs it keeps;
//! 3. that slab's `Save` method leaves the id list of the table's `InvokeWebService`;
//! 4. the scripts the dropped slab brings: `wizard.js` and `sms.js` (the `resources=OWA` combined script stays: it follows from the page's own
//!    `ScriptManagerProxy` reference to `OwaOptions.js`, as on `Password.aspx`);
//! 5. the canary value; the answers of the services get non-ASCII characters escaped (`\u200E`) the way the service writes them.

use super::options_pages_tests::render_options_as;
use super::options_tests::{available, first_diff};

fn normalise(capture: &str) -> Option<String> {
    let a = capture.find("</div><div class=\"slbFrm&#32;slbLf\" testid=\"CalendarNotification\"")?;
    let b = capture.find("</div></td><td valign=\"top\" width=\"50%\"><div class=\"slbFrm&#32;slbTp\" testid=\"CalendarReminderOptions\"")?;
    let t = format!("{}{}", &capture[..a], &capture[b..]);
    // the descriptors of the dropped slab (each is one `Sys.Application.add_init(function() {` block)
    let mut out = String::new();
    for (i, block) in t.split("Sys.Application.add_init(function() {\r\n").enumerate() {
        if i == 0 {
            out.push_str(block);
            continue;
        }
        if block.contains("ResultPanePlaceHolder_ctl00_ctl03") && !block.contains("InvokeWebService") {
            // the block ends at `});\r\n`; what follows it belongs to the next one or to the page
            let end = block.find("});\r\n").map_or(block.len(), |e| e + 5);
            out.push_str(&block[end..]);
            continue;
        }
        out.push_str("Sys.Application.add_init(function() {\r\n");
        out.push_str(block);
    }
    let out = out.replace("ResultPanePlaceHolder_ctl00_ctl03_ctl01_Save,", "");
    let out = out.replace("ResultPanePlaceHolder_ctl00_ctl04", "ResultPanePlaceHolder_ctl00_ctl03").replace("ResultPanePlaceHolder$ctl00$ctl04", "ResultPanePlaceHolder$ctl00$ctl03");
    let out = out.replace("ResultPanePlaceHolder_ctl00_ctl05", "ResultPanePlaceHolder_ctl00_ctl04").replace("ResultPanePlaceHolder$ctl00$ctl05", "ResultPanePlaceHolder$ctl00$ctl04");
    let lines: Vec<&str> = out.split("\r\n").filter(|l| !["scripts/wizard.js", "scripts/sms.js"].iter().any(|p| l.contains(p))).collect();
    Some(lines.join("\r\n"))
}

fn canary(s: &str) -> String {
    let m = "ecpCanary\" id=\"ecpCanary\" value=\"";
    match s.find(m) {
        Some(i) => {
            let rest = &s[i + m.len()..];
            let end = rest.find('"').unwrap_or(0);
            format!("{}{}x{}", &s[..i], m, &rest[end..])
        }
        None => s.to_owned(),
    }
}

fn ascii_escape(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii() { c.to_string() } else { format!("\\u{:04X}", c as u32) }).collect()
}

#[tokio::test]
async fn calendar_page_matches_the_lab_capture() {
    let Some(want) = available("o3-calendar.aspx.body") else { return };
    let rd = |n: &str| ascii_escape(&std::fs::read_to_string(format!("/srv/exchange/analysis/raw/ecp-captures/{n}")).unwrap());
    let (a, r, w) = (rd("o3-cal-app-get.body"), rd("o3-cal-rem-get.body"), rd("o3-cal-wf-get.body"));
    let answers = [("/ecp/Customize/CalendarAppearance.svc", a.as_str()), ("/ecp/Customize/CalendarReminder.svc", r.as_str()), ("/ecp/Customize/CalendarWorkflow.svc", w.as_str())];
    let got = render_options_as("ZZecp12f", "/ecp/Customize/Calendar.aspx", &answers).await.unwrap_or_else(|e| panic!("refused: {e}"));
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(o, &got);
    }
    let want = normalise(&want).expect("the capture has the CalendarNotification slab");
    if let Some(d) = first_diff(&canary(&got), &canary(&want)) {
        panic!("{d}");
    }
}
