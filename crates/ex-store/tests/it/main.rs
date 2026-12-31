//! The integration tests of ex-store, one module per area, linked into one test program.
//! A new test file goes into this directory with a `mod` line here: a file directly under `tests/` would be linked
//! as a test program of its own (analysis/121-build-time-and-disk.md).

mod archive;
mod bench_migration;
mod bounded_listing;
mod calendar_logging;
mod calendar_window;
mod changes_tombstones;
mod conv_action;
mod conversation_index;
mod default_search_folders;
mod delivered_to;
mod directory;
mod disconnected;
mod events;
mod followup;
mod ics_snapshot;
mod imap_listing;
mod item_times;
mod last_active_parent;
mod lazy_table_lists;
mod list_facts;
mod message_size;
mod receive_folder;
mod set_flags_many;
mod store;
mod versions;
