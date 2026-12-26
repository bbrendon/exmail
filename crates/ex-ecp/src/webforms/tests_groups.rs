//! Slice 8: the group, contact and resource pages against the lab captures (`analysis/raw/ecp-captures/p-g8-*.body`, never committed).

use super::engine::{Env, StringTable};
use super::shell::render_page;
use std::path::Path;

const DIR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";
const CAPS: &str = "/srv/exchange/analysis/raw/ecp-captures";

use super::tests::LabRoles;

fn rnd(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 + 3) as u8).collect()
}

/// Renders a page as the lab user. Unknown controls are listed (test mode) instead of refused when `lenient`.
fn page(path: &str, query: &str, lenient: bool) -> Option<(Result<String, String>, Vec<String>)> {
    let dir = Path::new(DIR);
    if !dir.join("default.aspx").exists() || crate::resources::strings(dir, "en-US", "Strings", "Loading").is_none() {
        eprintln!("skipped: no operator files");
        return None;
    }
    super::engine::LENIENT_ON.with(|l| l.set(lenient));
    super::engine::LENIENT.with(|l| l.borrow_mut().clear());
    let roles = LabRoles;
    let real = super::ResourceStrings { client_dir: dir, culture: "en-US" };
    let _: &dyn StringTable = &real;
    let env = Env { client_dir: dir, strings: &real, roles: &roles, build: "15.2.2562.57", culture: "en-US", path, query, user_name: "svc-rea", canary: "x", random: &rnd, preload: &super::engine::no_preload };
    let out = render_page(&env).map(|r| r.html).map_err(|e| e.0);
    let left = super::engine::LENIENT.with(|l| l.borrow().clone());
    super::engine::LENIENT_ON.with(|l| l.set(false));
    Some((out, left))
}

/// The page equals the lab capture (apart from the canary and the preloaded DDI answers) and renders without the test-only leniency.
fn golden(name: &str, query: &str) {
    let cap = Path::new(CAPS).join(format!("p-g8-{name}.body"));
    if !cap.exists() {
        eprintln!("skipped: no capture {name}");
        return;
    }
    let Some((out, left)) = page(&format!("/ecp/UsersGroups/{name}.aspx"), query, false) else { return };
    assert!(left.is_empty(), "{name}: {left:?}");
    let got = super::tests::edit_norm(&out.unwrap_or_else(|e| panic!("{name}: {e}")));
    let want = super::tests::edit_norm(&std::fs::read_to_string(cap).unwrap());
    if let Ok(o) = std::env::var("WF_OUT") {
        let _ = std::fs::write(format!("{o}-{name}.html"), &got);
        let _ = std::fs::write(format!("{o}-{name}.want"), &want);
    }
    assert_eq!(super::tests::first_diff(&got, &want), None, "{name}");
}

macro_rules! golden_page {
    ($test:ident, $name:literal, $id:literal) => {
        #[test]
        fn $test() {
            golden($name, concat!("pwmcid=1&id=", $id, "&exsvurl=1"));
        }
    };
    ($test:ident, $name:literal) => {
        #[test]
        fn $test() {
            golden($name, "pwmcid=1&exsvurl=1");
        }
    };
}

golden_page!(edit_distribution_group_page, "EditDistributionGroup", "d5a3a16b-2df2-44b7-9567-85099534b335");
golden_page!(edit_security_group_page, "EditSecurityDistributionGroup", "eb170a93-03c3-40ac-9cee-bdac94dd7bea");
golden_page!(edit_contact_page, "EditContact", "fe9b16e9-c1ae-47de-a315-cdc561280f76");
golden_page!(edit_mail_user_page, "EditMailUser", "5ada2792-65fe-4802-b558-c204189b4bdb");
golden_page!(edit_room_page, "EditRoomMailbox", "fee7773a-4033-4c40-8bc9-664d03984013");
golden_page!(edit_equipment_page, "EditEquipmentMailbox", "d1e64431-9f52-45df-bd30-e00e2cdee96d");
golden_page!(edit_shared_page, "EditSharedMailbox", "0138f797-e30c-47b9-bd76-19cb1edd15fa");
golden_page!(new_distribution_group_page, "NewPlainDistributionGroup");
golden_page!(new_security_group_page, "NewSecurityDistributionGroup");
golden_page!(new_contact_page, "NewContact");
golden_page!(new_mail_user_page, "NewMailUser");
golden_page!(new_room_page, "NewRoomMailbox");
golden_page!(new_equipment_page, "NewEquipmentMailbox");
golden_page!(new_shared_page, "NewSharedMailbox");
golden_page!(view_group_details_page, "ViewDistributionGroupDetails", "d5a3a16b-2df2-44b7-9567-85099534b335");
golden_page!(view_dynamic_group_details_page, "ViewDynamicDistributionGroupDetails", "90c2c13a-6c92-4a2d-9db2-34b9336a5686");
golden_page!(view_recipient_details_page, "ViewRecipientDetails", "fe9b16e9-c1ae-47de-a315-cdc561280f76");
golden_page!(view_room_details_page, "ViewRoomMailboxDetails", "fee7773a-4033-4c40-8bc9-664d03984013");

// The dynamic distribution group dialogs (slice 8d): `WellKnownRecipientTypeControl`, `EnumCheckBoxList`, `RecipientConditionEditor`.
golden_page!(edit_dynamic_distribution_group, "EditDynamicDistributionGroup", "90c2c13a-6c92-4a2d-9db2-34b9336a5686");
golden_page!(new_dynamic_distribution_group, "NewDynamicDistributionGroup");
