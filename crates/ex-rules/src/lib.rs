//! Inbox rules (MS-OXORULE). The MAPI wire layer (`wire`, `props`, `ids`, `restrict`) lives here because both the MAPI
//! front end and the SMTP delivery path (which runs the rules) need it; `ex-mapi` re-exports it.

pub mod eval;
pub mod ids;
pub mod limits;
pub mod props;
pub mod restrict;
pub mod rule;
pub mod wire;
