//! The integration tests of ex-auth, one module per area, linked into one test program.
//! A new test file goes into this directory with a `mod` line here: a file directly under `tests/` would be linked
//! as a test program of its own (analysis/121-build-time-and-disk.md).

mod authenticate;
mod ldap_fake;
mod ldap_sync;
mod oauth;
