//! The integration tests of ex-eas, one module per area, linked into one test program.
//! A new test file goes into this directory with a `mod` line here: a file directly under `tests/` would be linked
//! as a test program of its own (analysis/121-build-time-and-disk.md).

mod ad_missing;
mod bench_large;
mod calendar_attachments;
mod cas_switches;
mod cross_protocol;
mod disconnected;
mod eas;
mod removed_mailbox;
