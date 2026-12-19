//! Recurrence: the rule model and its expansion ([`rule`]), the mapping to [`ex_pim::Recurrence`] ([`pim`])
//! and series with exceptions ([`crate::series`]).

pub mod pim;
pub mod rule;

pub use pim::{check_limits, rule_from_pim, rule_to_pim};
pub use rule::{ByDay, Freq, RRule, Until, parse_rrule};
