//! The stamps and the depth limit of messages an agent generated while another message was delivered: what the Mailbox
//! Rules Agent submits (out-of-office replies, rule replies, forwards, redirects, delegate copies, not-read notices).
//!
//! Lab: tests/live/agent_header_probe.py (2026-12-15) shows the same three headers on a forward, a redirect and an
//! out-of-office reply; `X-MS-Exchange-Organization-Generated-Message-Source` is not on the delivered copy, so the
//! organization's chain is passed on in-process ([`AgentStamp::chain`]).
//! Not ported: `CheckInSmtp` (the same limit on mail received over SMTP) and Set-TransportConfig's switches for it.

use crate::mime;

/// The agent's name as the header carries it (lab).
pub const MAILBOX_RULES_AGENT: &str = "Mailbox Rules Agent";
/// The agents that generated the chain of messages so far, outside the organization included.
pub const SOURCE_HEADER: &str = "X-MS-Exchange-Generated-Message-Source";
const MAX_DEPTH: usize = 3;
const MAX_DEPTH_PER_AGENT: usize = 2;

/// What a generated message carries through the transport.
#[derive(Debug, Clone, Default)]
pub struct AgentStamp {
    /// The agents that generated the chain inside the organization, oldest first
    /// (`X-MS-Exchange-Organization-Generated-Message-Source`).
    pub chain: Vec<String>,
    /// The header lines, empty for a message no agent generated.
    pub headers: String,
}

/// The stamps of a message `agent` generates while `original` (as delivered, with `original_chain`) is delivered;
/// `None` when the chain is too long, and the generated message must not be sent.
pub fn check_and_stamp(original: &[u8], original_chain: &[String], agent: &str) -> Option<AgentStamp> {
    let one_line = |v: String| v.replace(['\r', '\n'], "").trim().to_owned();
    let agent = agent.replace(',', "_");
    let prior = mime::header_value(original, SOURCE_HEADER).map(one_line);
    let depth = prior.as_deref().map_or(0, |v| v.split(',').count());
    let by_agent = original_chain.iter().filter(|a| a.eq_ignore_ascii_case(&agent)).count();
    if depth >= MAX_DEPTH || original_chain.len() >= MAX_DEPTH || by_agent >= MAX_DEPTH_PER_AGENT {
        return None;
    }
    let mut headers = String::new();
    // StampDiagnosticHeaders.
    for (from, to) in [("message-id", "X-MS-Exchange-Parent-Message-Id"), ("x-ms-exchange-message-is-ndr", "X-MS-Exchange-Message-Is-Ndr")] {
        if let Some(v) = mime::header_value(original, from).map(one_line).filter(|v| !v.is_empty()) {
            headers.push_str(&format!("{to}: {v}\r\n"));
        }
    }
    headers.push_str("Auto-Submitted: auto-generated\r\n");
    let source = prior.map_or_else(|| agent.clone(), |p| format!("{p},{agent}"));
    headers.push_str(&format!("{SOURCE_HEADER}: {source}\r\n"));
    let mut chain = original_chain.to_vec();
    chain.push(agent);
    Some(AgentStamp { chain, headers })
}

/// [`check_and_stamp`] for the Mailbox Rules Agent; a refusal is logged (Exchange fails the recipients of the message
/// with `554 5.4.11 Agent generated message depth exceeded` and never submits it, so nobody gets a report).
pub fn rules_agent(original: &[u8], original_chain: &[String], account: i64) -> Option<AgentStamp> {
    let stamp = check_and_stamp(original, original_chain, MAILBOX_RULES_AGENT);
    if stamp.is_none() {
        tracing::warn!(account, "554 5.4.11 Agent generated message depth exceeded: rule or out-of-office message not sent");
    }
    stamp
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = "Mailbox Rules Agent";

    #[test]
    fn the_stamps_are_the_ones_of_the_lab_and_extend_a_chain() {
        let s = check_and_stamp(b"Message-ID: <m1@x>\r\n\r\nhi", &[], ONE).unwrap();
        assert_eq!(s.headers, "X-MS-Exchange-Parent-Message-Id: <m1@x>\r\nAuto-Submitted: auto-generated\r\nX-MS-Exchange-Generated-Message-Source: Mailbox Rules Agent\r\n");
        assert_eq!(s.chain, [ONE]);
        // A folded chain of another organization, an NDR marker, an agent name with the separator, no Message-ID.
        let s = check_and_stamp(b"X-MS-Exchange-Generated-Message-Source: A,\r\n B\r\nX-MS-Exchange-Message-Is-Ndr: 1\r\n\r\n", &[], "C,D").unwrap();
        assert!(s.headers.starts_with("X-MS-Exchange-Message-Is-Ndr: 1\r\nAuto-Submitted: auto-generated\r\n"), "{}", s.headers);
        assert!(s.headers.ends_with(",C_D\r\n") && s.headers.lines().count() == 3, "{}", s.headers);
    }

    #[test]
    fn three_generated_messages_or_two_of_one_agent_end_the_chain() {
        let raw = |v: &str| format!("{SOURCE_HEADER}: {v}\r\n\r\n").into_bytes();
        assert!(check_and_stamp(&raw("A,B"), &[], ONE).is_some());
        assert!(check_and_stamp(&raw("A,B,C"), &[], ONE).is_none());
        // Per agent only inside the organization (the header alone does not count).
        assert!(check_and_stamp(&raw(&format!("{ONE},{ONE}")), &[], ONE).is_some());
        assert!(check_and_stamp(b"\r\n", &[ONE.to_owned()], ONE).is_some());
        assert!(check_and_stamp(b"\r\n", &[ONE.to_owned(), ONE.to_lowercase()], ONE).is_none());
    }
}
