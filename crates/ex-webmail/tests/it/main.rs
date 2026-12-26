//! The integration tests of ex-webmail, one module per area, linked into one test program.
//! A new test file goes into this directory with a `mod` line here: a file directly under `tests/` would be linked
//! as a test program of its own (analysis/121-build-time-and-disk.md).

mod common;

mod access;
mod account;
mod automation;
mod calendar;
mod compose;
mod contactlists;
mod conversations;
mod disconnected;
mod focused;
mod folder_permissions;
mod mailboxes;
mod oidc;
mod organize;
mod paging;
mod people;
mod retention;
mod searchfolders;
mod settings;
mod tasks;
mod view;
mod webmail;
