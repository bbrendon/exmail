//! The integration tests of ex-migrate, one module per area, linked into one test program.
//! A new test file goes into this directory with a `mod` line here: a file directly under `tests/` would be linked
//! as a test program of its own (analysis/121-build-time-and-disk.md).

mod adopt;
mod archive;
mod calendar;
mod items;
mod mail_flags;
mod progress;
mod public_folders;
mod robustness;
mod roundtrip;
mod rules;
mod rules_fai;
mod settings;
mod tls_backend;
mod views;

/// Gives a mailbox of the source server the `ApplicationImpersonation` role, as docs/migration.md asks for the migration
/// account: the tests copy a mailbox by impersonating it, also where the account is that mailbox itself.
/// (`New-ManagementRoleAssignment -Role ApplicationImpersonation -User <address>`)
async fn grant_impersonation(store: &ex_store::Store, address: &str) {
    const KEY: &str = "rbac_role_assignments";
    let id = store.account_by_address(address).await.unwrap().unwrap().id;
    let mut all: Vec<serde_json::Value> = store.dir_meta(KEY).await.unwrap().map_or_else(Vec::new, |j| serde_json::from_str(&j).unwrap());
    all.push(serde_json::json!({
        "name": format!("ApplicationImpersonation-{id}"), "role": "ApplicationImpersonation", "assignee": {"User": id},
        "delegation": "Regular", "enabled": true, "scope": "Organization", "custom_scope": null,
        "guid": format!("00000000-0000-0000-0000-{id:012}"), "created": 0, "changed": 0
    }));
    store.set_dir_meta(KEY, Some(&serde_json::to_string(&all).unwrap())).await.unwrap();
}
