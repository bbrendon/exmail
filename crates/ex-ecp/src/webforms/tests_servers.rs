//! The Servers, Databases and Virtual directories pages against the lab captures of 2026-12-24
//! (`analysis/raw/ecp-captures/sv-p-*.body`, never committed). The tests skip when the operator files or a capture are absent.

use super::tests_walk::{check, done};

#[test]
fn servers_and_databases_pages_match_the_lab() {
    check("/ecp/Servers/Servers.slab", "showhelp=false", "sv-p-servers.body");
    check("/ecp/DBMgmt/Databases.aspx", "showhelp=false", "sv-p-databases.body");
    check("/ecp/DBMgmt/Databases.slab", "showhelp=false", "sv-p-databases-slab.body");
    done();
}

#[test]
fn virtual_directory_pages_match_the_lab() {
    check("/ecp/VDirMgmt/VirtualDirectories.aspx", "showhelp=false", "sv-p-vdirs.body");
    check("/ecp/VDirMgmt/VirtualDirectories.slab", "showhelp=false", "sv-p-vdirs-slab.body");
    done();
}

#[test]
fn details_panes_and_edit_dialogs_match_the_lab() {
    check("/ecp/Servers/ViewServerDetails.aspx", "showhelp=false&id=eb8282d2-f03a-4832-b836-485fe7016a0d", "sv-p-vsd.body");
    check("/ecp/Servers/EditServer.aspx", "showhelp=false&id=eb8282d2-f03a-4832-b836-485fe7016a0d", "sv-p-es.body");
    check("/ecp/DBMgmt/ViewDatabaseDetails.aspx", "showhelp=false&id=404978a9-0d8f-4adb-8b28-5312192037c0", "sv-p-vdd.body");
    check("/ecp/DBMgmt/EditDatabase.aspx", "showhelp=false&id=404978a9-0d8f-4adb-8b28-5312192037c0", "sv-p-ed.body");
    done();
}

#[test]
fn bulk_switch_dialogs_match_the_lab() {
    for k in ["DisableOWA", "EnableEAS", "DisableMAPI"] {
        check("/ecp/BulkEdit/CommonSwitchPage.aspx", &format!("showhelp=false&functionaltype={k}&helpid=BulkEdit{k}"), &format!("cas-bulk-{k}.body"));
    }
    done();
}

/// The mailbox's "message size restrictions" and "delivery options" (recipient limit) dialogs, captured 2026-12-24
/// (`cas-dlg-*.body`).
#[test]
fn mailbox_limit_dialogs_match_the_lab() {
    check("/ecp/UsersGroups/EditMailboxMsgSizeRestriction.aspx", "", "cas-dlg-msgsize.body");
    check("/ecp/UsersGroups/EditDeliveryOptions.aspx", "", "cas-dlg-delivery.body");
    done();
}
