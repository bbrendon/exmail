//! The integration tests of ex-ecp, one module per area, linked into one test program.
//! A new test file goes into this directory with a `mod` line here: a file directly under `tests/` would be linked
//! as a test program of its own (analysis/121-build-time-and-disk.md).

mod connectors;
mod ddi;
mod ddi_ddg_8d;
mod ddi_groups;
mod ddi_groups_8c;
mod ddi_groups_save;
mod delivery_reports;
mod disconnected;
mod ecp;
mod ecp_servers;
mod ecp_vdirs;
mod inbox_rules;
mod inbox_rules_delivery;
mod journal_rules;
mod jsaxd;
mod mailbox_folders;
mod mailflow;
mod message_categories;
mod mobile;
mod mygroups;
mod options;
mod password;
mod permission_pages;
mod permission_services;
mod permissions;
mod pickers;
mod retention_tags;
mod transport_rules_svc;
mod walk_calls;
mod walk_writes;
