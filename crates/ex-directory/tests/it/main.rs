//! The integration tests of ex-directory, one module per area, linked into one test program.
//! A new test file goes into this directory with a `mod` line here: a file directly under `tests/` would be linked
//! as a test program of its own (analysis/121-build-time-and-disk.md).

mod accepted_domain;
mod antiphish;
mod archive;
mod cas_switches;
mod concurrent_writes;
mod directory;
mod disconnected;
mod certificate;
mod dkim;
mod journal;
mod mailbox_folder;
mod mailtip;
mod message_category;
mod mobile_policy;
mod moderation;
mod mrm;
mod mrm_archive_run;
mod mrm_archive_tags;
mod mrm_never;
mod mrm_optin;
mod opath;
mod owa_vdir;
mod rbac;
mod rbac_guard;
mod rbac_roles;
mod recipient_props;
mod self_scope;
mod shell;
mod shell_params;
mod vdir_oauth;
