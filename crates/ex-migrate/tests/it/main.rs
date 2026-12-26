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
