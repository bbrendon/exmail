//! The virtual directory details pane and Edit dialogs against the lab captures of 2026-12-24
//! (`analysis/raw/ecp-captures/sv-p-vd*.body`, never committed; asked without a `User-Agent`). The tests skip when the operator files or a capture are absent.

use super::tests_walk::{check, done};

#[test]
fn details_panes_and_edit_dialogs_match_the_lab() {
    for (t, schema, edit, id) in [
        ("OWA", "OWAVirtualDirectory", "EditOWAVDir", "60a72ff9-2f69-408c-a12d-e80ddf9cf6b9"),
        ("ECP", "ECPVirtualDirectory", "EditECPVDir", "6e724932-ef59-42df-afb9-70da13a98d23"),
        ("EWS", "EWSVirtualDirectory", "EditEWSVDir", "ba09dd1d-38f5-45e5-af73-5b11e2ff7425"),
        ("OAB", "OABVirtualDirectory", "EditOABVDir", "113f5dca-0ea8-4093-81e2-da16bbb4f987"),
        ("Mapi", "MapiVirtualDirectory", "EditMapiVDir", "e712643f-8ad4-4e64-a1b5-104d62d69556"),
        ("EAS", "EASVirtualDirectory", "EditEASVDir", "9ea45592-dd33-4210-90b4-ce8cedc56e34"),
    ] {
        check("/ecp/VDirMgmt/ViewVirtualDirectory.aspx", &format!("schema={schema}&id={id}"), &format!("sv-p-vd-view-{t}.body"));
        check(&format!("/ecp/VDirMgmt/{edit}.aspx"), &format!("showhelp=false&id={id}"), &format!("sv-p-vd-edit-{t}.body"));
    }
    done();
}
