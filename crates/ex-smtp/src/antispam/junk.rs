//! The mailbox Junk E-mail rule at delivery and the per-mailbox lists behind it.
//!
//!
//! The configuration of a mailbox is the account config `junk_email`, a JSON object with the properties of
//! `Get-MailboxJunkEmailConfiguration`.

use ex_http::AppState;
use ex_pim::Contact;
use ex_store::FolderRole;
use serde::{Deserialize, Serialize};

/// Account config key.
pub const KEY: &str = "junk_email";

/// `Get-MailboxJunkEmailConfiguration`. A list entry with an `@` is an SMTP address, one without is a domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct JunkConfig {
    /// Junk E-mail filtering of this mailbox (the rule is enabled).
    pub enabled: bool,
    /// Everything from a sender that is not trusted is junk.
    pub trusted_lists_only: bool,
    /// Senders in the mailbox's Contacts folder are trusted.
    pub contacts_trusted: bool,
    pub trusted_senders_and_domains: Vec<String>,
    pub blocked_senders_and_domains: Vec<String>,
    pub trusted_recipients_and_domains: Vec<String>,
}

impl Default for JunkConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            trusted_lists_only: false,
            contacts_trusted: false,
            trusted_senders_and_domains: vec![],
            blocked_senders_and_domains: vec![],
            trusted_recipients_and_domains: vec![],
        }
    }
}

/// What the rule needs to know about a mailbox: its configuration and, when contacts are trusted, their addresses.
#[derive(Debug, Clone, Default)]
pub struct Lists {
    pub config: JunkConfig,
    pub contacts: Vec<String>,
    /// The mailbox's own addresses: address entries equal to one of them are ignored.
    pub own_addresses: Vec<String>,
    /// The organization's accepted domains: domain entries equal to one of them are ignored.
    pub accepted_domains: Vec<String>,
}

// An address entry is a
// case-insensitive full-string match on the sender address; a domain entry is kept as "@domain" and is a
// case-insensitive substring match (ContentFlags.SubString | IgnoreCase), so "@evil.example" also catches
// "x@evil.example.org" but not "x@sub.evil.example". Entries equal to the mailbox's own addresses (address
// lists) or to an accepted domain (domain lists) are left out of the rule.
fn in_list(list: &[String], addr: &str, own: &[String], accepted: &[String]) -> (bool, bool) {
    let (mut email, mut domain) = (false, false);
    let addr_lc = addr.to_ascii_lowercase();
    for e in list {
        if e.is_empty() {
            continue;
        }
        if e.contains('@') && !e.starts_with('@') {
            if own.iter().any(|o| o.eq_ignore_ascii_case(e)) {
                continue;
            }
            email |= e.eq_ignore_ascii_case(addr);
        } else {
            let d = e.trim_start_matches('@');
            if d.is_empty() || accepted.iter().any(|a| a.trim_start_matches('@').eq_ignore_ascii_case(d)) {
                continue;
            }
            domain |= addr_lc.contains(&format!("@{}", d.to_ascii_lowercase()));
        }
    }
    (email, domain)
}

impl Lists {
    fn trusted_sender(&self, sender: &str) -> (bool, bool) {
        let (mut email, domain) = in_list(&self.config.trusted_senders_and_domains, sender, &self.own_addresses, &self.accepted_domains);
        if self.config.contacts_trusted {
            email |= self.contacts.iter().any(|c| c.eq_ignore_ascii_case(sender));
        }
        (email, domain)
    }

    /// `IsSafeSender`: the sender (or its domain) is a trusted sender, or a contact when contacts are trusted.
    pub fn is_safe_sender(&self, sender: &str) -> bool {
        let (e, d) = self.trusted_sender(sender);
        e || d
    }

    /// `IsBlockedSender`.
    pub fn is_blocked_sender(&self, sender: &str) -> bool {
        let (e, d) = in_list(&self.config.blocked_senders_and_domains, sender, &self.own_addresses, &self.accepted_domains);
        e || d
    }

    /// `CommonUtils.IsSafeRecipient`: one of the message's To/Cc recipients is on the trusted recipients list.
    pub fn is_safe_recipient(&self, p2_recipients: &[String]) -> bool {
        p2_recipients.iter().any(|r| {
            let (e, d) = in_list(&self.config.trusted_recipients_and_domains, r, &self.own_addresses, &self.accepted_domains);
            e || d
        })
    }

    /// Whether the Junk E-mail rule moves a message to the Junk Email folder.
    ///
    /// The condition (`BuildJunkEmailRestrictionTemplate`): a sender address in the blocked list, or (the SCL is
    /// greater than the threshold, or the sender's domain is blocked) unless the sender's or a recipient's domain
    /// is trusted; in every case not when the sender address, a recipient address or a contact is trusted. With
    /// `trusted_lists_only` the SCL test becomes "the sender is an SMTP address". SCL -1 (authenticated or
    /// internal mail, bypassed filtering) skips the rule; a message without SCL only meets the lists.
    pub fn moves_to_junk(&self, scl: Option<i32>, threshold: i32, sender: &str, p2_recipients: &[String]) -> bool {
        if !self.config.enabled || scl == Some(-1) {
            return false;
        }
        let (trusted_email, trusted_domain) = self.trusted_sender(sender);
        let (rcpt_email, rcpt_domain) = p2_recipients.iter().fold((false, false), |(e, d), r| {
            let (e2, d2) = in_list(&self.config.trusted_recipients_and_domains, r, &self.own_addresses, &self.accepted_domains);
            (e | e2, d | d2)
        });
        if trusted_email || rcpt_email {
            return false;
        }
        let (blocked_email, blocked_domain) = in_list(&self.config.blocked_senders_and_domains, sender, &self.own_addresses, &self.accepted_domains);
        if blocked_email {
            return true;
        }
        if trusted_domain || rcpt_domain {
            return false;
        }
        let by_scl = if self.config.trusted_lists_only { sender.contains('@') } else { scl.is_some_and(|s| s > threshold) };
        by_scl || blocked_domain
    }
}

/// The lists of a mailbox: the `junk_email` account config and, when contacts are trusted, the addresses in the
/// Contacts folder.
pub async fn load(state: &AppState, account_id: i64) -> Lists {
    let config = match state.store.get_config(account_id, KEY).await {
        Ok(Some(v)) => serde_json::from_value(v).unwrap_or_else(|e| {
            tracing::warn!(account = account_id, error = %e, "unreadable junk_email configuration; using the defaults");
            JunkConfig::default()
        }),
        Ok(None) => JunkConfig::default(),
        Err(e) => {
            tracing::warn!(account = account_id, error = %e, "reading junk_email configuration failed; using the defaults");
            JunkConfig::default()
        }
    };
    let mut contacts = vec![];
    if config.contacts_trusted
        && let Ok(folder) = state.store.folder_by_role(account_id, FolderRole::Contacts).await
        && let Ok(items) = state.store.items(account_id, folder.id).await
    {
        for it in items {
            contacts.extend(Contact::from_props(&it.props).email_addresses());
        }
    }
    let own_addresses = state.store.addresses(account_id).await.unwrap_or_default();
    Lists { config, contacts, own_addresses, accepted_domains: state.accepted_domains().names() }
}

/// The SCL a delivered message carries, as the store driver reads it (`X-MS-Exchange-Organization-SCL`, -1..9).
pub fn scl_of(raw: &[u8]) -> Option<i32> {
    crate::mime::header_value(raw, "x-ms-exchange-organization-scl")?.trim().parse::<i32>().ok().map(|n| n.clamp(-1, 9))
}

/// The sender the rule looks at: the address of the From header (`SenderEmailAddress`), else the envelope sender.
pub fn sender_of(raw: &[u8], envelope_sender: &str) -> String {
    crate::mime::header_value(raw, "from")
        .or_else(|| crate::mime::header_value(raw, "sender"))
        .and_then(|v| crate::mime::addresses_in(&v).into_iter().next())
        .unwrap_or_else(|| envelope_sender.to_owned())
}

/// The To and Cc addresses of the message.
pub fn p2_recipients(raw: &[u8]) -> Vec<String> {
    ["to", "cc"].iter().flat_map(|h| crate::mime::header_values(raw, h)).flat_map(|v| crate::mime::addresses_in(&v)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lists(f: impl FnOnce(&mut JunkConfig)) -> Lists {
        let mut c = JunkConfig::default();
        f(&mut c);
        Lists { config: c, ..Default::default() }
    }
    const S: &str = "someone@other.example";

    #[test]
    fn json_shape_is_get_mailboxjunkemailconfiguration() {
        let c: JunkConfig = serde_json::from_str(
            r#"{"Enabled":false,"TrustedListsOnly":true,"ContactsTrusted":true,"TrustedSendersAndDomains":["a@b.c","d.e"],"BlockedSendersAndDomains":["x@y.z"],"TrustedRecipientsAndDomains":["r.example"]}"#,
        )
        .unwrap();
        assert!(!c.enabled && c.trusted_lists_only && c.contacts_trusted);
        assert_eq!(c.trusted_senders_and_domains, ["a@b.c", "d.e"]);
        let back = serde_json::to_value(&c).unwrap();
        assert_eq!(back["TrustedRecipientsAndDomains"][0], "r.example");
        let d: JunkConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(d, JunkConfig::default());
        assert!(d.enabled && !d.trusted_lists_only && !d.contacts_trusted);
    }

    #[test]
    fn scl_threshold_is_strictly_greater() {
        let l = lists(|_| {});
        assert!(!l.moves_to_junk(Some(4), 4, S, &[]), "SCL equal to the threshold stays in the Inbox");
        assert!(l.moves_to_junk(Some(5), 4, S, &[]));
        assert!(!l.moves_to_junk(Some(0), 4, S, &[]));
        assert!(!l.moves_to_junk(None, 4, S, &[]), "no SCL, no verdict");
        assert!(!l.moves_to_junk(Some(-1), 4, S, &[]), "SCL -1 skips the rule");
        assert!(l.moves_to_junk(Some(9), 8, S, &[]));
        assert!(!l.moves_to_junk(Some(9), 9, S, &[]));
    }

    #[test]
    fn own_addresses_and_accepted_domains_are_left_out_of_the_lists() {
        let mut l = lists(|c| c.blocked_senders_and_domains = vec!["me@corp.example".into(), "corp.example".into(), "@evil.example".into()]);
        l.own_addresses = vec!["Me@Corp.Example".into()];
        l.accepted_domains = vec!["corp.example".into()];
        assert!(!l.moves_to_junk(Some(0), 4, "me@corp.example", &[]), "the mailbox's own address is ignored");
        assert!(!l.moves_to_junk(Some(0), 4, "colleague@corp.example", &[]), "an accepted domain is ignored");
        assert!(l.moves_to_junk(Some(0), 4, "x@evil.example", &[]), "entries with a leading @ are domains");
    }

    #[test]
    fn blocked_and_trusted_senders() {
        let blocked = lists(|c| c.blocked_senders_and_domains = vec!["bad@other.example".into(), "evil.example".into()]);
        assert!(blocked.moves_to_junk(None, 4, "BAD@other.example", &[]), "a blocked address is junk even without SCL");
        assert!(blocked.moves_to_junk(Some(0), 4, "anyone@Evil.Example", &[]), "a blocked domain");
        assert!(!blocked.moves_to_junk(Some(0), 4, "anyone@sub.evil.example", &[]), "\"@domain\" is not in a subdomain address");
        assert!(blocked.moves_to_junk(Some(0), 4, "anyone@evil.example.org", &[]), "substring match on \"@domain\", as Exchange");
        assert!(!blocked.moves_to_junk(Some(0), 4, S, &[]));
        assert!(!blocked.moves_to_junk(Some(-1), 4, "bad@other.example", &[]), "SCL -1: authenticated mail is never junk");
        let trusted = lists(|c| c.trusted_senders_and_domains = vec!["friend@other.example".into(), "partner.example".into()]);
        assert!(!trusted.moves_to_junk(Some(9), 4, "friend@other.example", &[]), "trusted address beats a high SCL");
        assert!(!trusted.moves_to_junk(Some(9), 4, "x@PARTNER.example", &[]), "trusted domain");
        assert!(trusted.moves_to_junk(Some(9), 4, S, &[]));
        // Trusted wins over blocked: the address check comes first, the domain check only guards the SCL branch.
        let both = lists(|c| {
            c.trusted_senders_and_domains = vec!["friend@other.example".into()];
            c.blocked_senders_and_domains = vec!["friend@other.example".into(), "other.example".into()];
        });
        assert!(!both.moves_to_junk(Some(9), 4, "friend@other.example", &[]));
        assert!(both.moves_to_junk(Some(0), 4, "zed@other.example", &[]), "blocked domain, sender not trusted");
        let dom = lists(|c| {
            c.trusted_senders_and_domains = vec!["other.example".into()];
            c.blocked_senders_and_domains = vec!["other.example".into()];
        });
        assert!(!dom.moves_to_junk(Some(0), 4, S, &[]), "a trusted domain stops the blocked-domain branch");
    }

    #[test]
    fn trusted_recipients_and_contacts() {
        let l = lists(|c| c.trusted_recipients_and_domains = vec!["list@me.example".into(), "lists.example".into()]);
        assert!(!l.moves_to_junk(Some(9), 4, S, &["x@y.z".into(), "LIST@me.example".into()]));
        assert!(!l.moves_to_junk(Some(9), 4, S, &["any@lists.example".into()]));
        assert!(l.moves_to_junk(Some(9), 4, S, &["x@y.z".into()]));
        assert!(l.is_safe_recipient(&["list@me.example".into()]) && !l.is_safe_recipient(&["x@y.z".into()]));
        let mut c = lists(|c| c.contacts_trusted = true);
        c.contacts = vec!["Pal@other.example".into()];
        assert!(!c.moves_to_junk(Some(9), 4, "pal@other.example", &[]));
        assert!(c.moves_to_junk(Some(9), 4, S, &[]));
        assert!(c.is_safe_sender("pal@other.example"));
        let mut off = lists(|_| {});
        off.contacts = vec!["pal@other.example".into()];
        assert!(off.moves_to_junk(Some(9), 4, "pal@other.example", &[]), "contacts count only when ContactsTrusted");
    }

    #[test]
    fn trusted_lists_only_and_disabled() {
        let t = lists(|c| {
            c.trusted_lists_only = true;
            c.trusted_senders_and_domains = vec!["friend@other.example".into()];
        });
        assert!(t.moves_to_junk(None, 4, S, &[]), "everything not trusted is junk, whatever the SCL");
        assert!(t.moves_to_junk(Some(0), 4, S, &[]));
        assert!(!t.moves_to_junk(Some(0), 4, "friend@other.example", &[]));
        assert!(!t.moves_to_junk(Some(-1), 4, S, &[]));
        let off = lists(|c| {
            c.enabled = false;
            c.blocked_senders_and_domains = vec![S.into()];
        });
        assert!(!off.moves_to_junk(Some(9), 4, S, &[]), "a disabled rule moves nothing");
    }

    #[test]
    fn message_properties() {
        let raw = b"From: A <A@X.example>\r\nTo: b@y.example, C <c@z.example>\r\nCc: d@w.example\r\nX-MS-Exchange-Organization-SCL: 12\r\n\r\nbody";
        assert_eq!(scl_of(raw), Some(9), "clamped like the store driver does");
        assert_eq!(scl_of(b"Subject: x\r\n\r\n"), None);
        assert_eq!(scl_of(b"X-MS-Exchange-Organization-SCL: -1\r\n\r\n"), Some(-1));
        assert_eq!(sender_of(raw, "env@x"), "A@X.example");
        assert_eq!(sender_of(b"Subject: x\r\n\r\n", "env@x"), "env@x");
        assert_eq!(p2_recipients(raw), ["b@y.example", "c@z.example", "d@w.example"]);
    }
}
