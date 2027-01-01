//! MAPI over HTTP ([MS-OXCMAPIHTTP]): EMSMDB (mailbox, ROPs) and NSPI (address book).
//!
//! Layers, bottom up: [`wire`] (bounds-checked reader/writer), [`props`] (MS-OXCDATA property values),
//! [`ids`] (FID/MID/EntryIDs), [`lz`] and [`ext`] (MS-OXCRPC extended buffers), [`rop`] (ROP dispatcher),
//! [`nspi`] (address book bodies), [`session`] and [`http`] (transport). See DESIGN.md.
//!
//! Not advertised by Autodiscover until it can serve Outlook (see ex-autodiscover `MAPI_HTTP_ENABLED`).

pub use ex_rules::{ids, props, restrict, wire};
pub mod aux;
pub mod dir;
mod embedded;
pub mod env;
pub mod ext;
pub mod fx;
pub mod gal;
pub mod http;
pub mod ics;
pub mod ics_sync;
pub mod junk_rule;
pub mod logon;
pub mod lz;
pub mod meetmsg;
pub mod msgfile;
pub mod mimeview;
pub mod named;
#[allow(dead_code)]
mod named_defs;
pub mod notify;
pub mod nspi;
pub mod oab;
pub mod oab_diff;
pub mod objects;
pub mod pim;
#[allow(dead_code)]
mod ptags;
mod schema;
pub mod pv;
mod read_flag;
pub mod rights;
pub mod rop;
pub mod rop_folder;
pub mod rop_ics;
pub mod rop_ics_up;
pub mod rop_msg;
pub mod rop_perm;
pub mod rop_logon_misc;
pub mod rop_rules;
pub mod rop_prop;
pub mod rop_table;
pub mod rtf;
pub mod smime;
pub mod search;
pub mod ropids;
pub mod session;
pub mod table;
pub mod templates;
pub mod view;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod msgfile_tests;
#[cfg(test)]
mod scenario_tests;
#[cfg(test)]
mod rop_gap_tests;
#[cfg(test)]
mod rop_logon_misc_tests;
#[cfg(test)]
mod search_state_tests;
#[cfg(test)]
mod verb_quota_tests;
#[cfg(test)]
mod multimailbox_tests;
#[cfg(test)]
mod archive_tests;
#[cfg(test)]
mod rules_tests;
#[cfg(test)]
mod junk_rule_tests;
#[cfg(test)]
mod ics_tests;

use axum::{extract::Request, response::Response};
use ex_http::AppState;

/// Entry point for `/mapi/emsmdb` and `/mapi/nspi`.
pub async fn handle(state: AppState, req: Request) -> Response {
    http::handle(state, req).await
}
#[cfg(test)]
mod table_tests;
#[cfg(test)]
mod meeting_tests;
#[cfg(test)]
mod moderation_tests;
#[cfg(test)]
mod pim_names_tests;
#[cfg(test)]
mod exception_tests;
#[cfg(test)]
mod embedded_tests;
#[cfg(test)]
mod rtf_tests;
#[cfg(test)]
mod assoc_tests;
#[cfg(test)]
mod bench_large;
#[cfg(test)]
mod cal_sync_tests;
#[cfg(test)]
mod table_incremental_tests;
#[cfg(test)]
mod table_lazy_tests;
#[cfg(test)]
mod read_flags_tests;
#[cfg(test)]
mod report_tests;
#[cfg(test)]
mod ics_lean_tests;
#[cfg(test)]
mod notify_tests;
#[cfg(test)]
mod notify_move_tests;
