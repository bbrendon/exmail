//! Focused / Other classification of a delivered Inbox message.
//!
//! Exchange (`InferenceClassificationAgent`, store driver) runs a model on delivery and stores the result as
//! `ItemSchema.InferenceClassification` (`Focused` 0, `Other` 1). There is no model here; this is a deterministic
//! heuristic, first match wins:
//!
//! 1. a per-sender override ("Always move to Focused / Other", `ClassificationOverride`) decides;
//! 2. Focused when the sender is in the mailbox's Contacts, is someone the user has sent mail to (the To column of
//!    Sent Items), or is in an accepted domain (the same organization);
//! 3. Other when the message is bulk or automated: `List-Unsubscribe` / `List-Id`, `Precedence: bulk|list|junk`,
//!    `Auto-Submitted` other than `no`, or a no-reply sender (`noreply`, `no-reply`, `donotreply`, `mailer-daemon`);
//! 4. Focused otherwise.
//!
//! Mail delivered before this existed carries no classification and counts as Focused (`ex_store::focused`).

use crate::mime::{addresses_in, header_value};
use ex_store::FolderRole;
use ex_http::AppState;

/// What the delivery path knows about the sender.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Known {
    pub contact: bool,
    pub sent_to: bool,
    pub same_org: bool,
}

/// The classification: `true` is Other.
pub(crate) fn classify(raw: &[u8], over: Option<bool>, known: Known) -> bool {
    if let Some(o) = over {
        return o;
    }
    if known.contact || known.sent_to || known.same_org {
        return false;
    }
    is_bulk(raw)
}

fn is_bulk(raw: &[u8]) -> bool {
    let has = |n: &str| header_value(raw, n).is_some_and(|v| !v.trim().is_empty());
    if has("list-unsubscribe") || has("list-id") {
        return true;
    }
    if header_value(raw, "precedence").is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "bulk" | "list" | "junk")) {
        return true;
    }
    if header_value(raw, "auto-submitted").is_some_and(|v| !v.trim().eq_ignore_ascii_case("no") && !v.trim().is_empty()) {
        return true;
    }
    sender_address(raw).is_some_and(|a| is_no_reply(&a))
}

fn is_no_reply(addr: &str) -> bool {
    let local = addr.split('@').next().unwrap_or_default().to_ascii_lowercase().replace(['-', '_', '.'], "");
    matches!(local.as_str(), "noreply" | "donotreply" | "mailerdaemon")
}

/// The address of the From header (else Sender), lower case.
pub(crate) fn sender_address(raw: &[u8]) -> Option<String> {
    header_value(raw, "from")
        .or_else(|| header_value(raw, "sender"))
        .and_then(|v| addresses_in(&v).into_iter().next())
        .map(|a| a.to_ascii_lowercase())
}

/// Whether a message about to be stored in the Inbox is classified Other. Never fails the delivery.
pub(crate) async fn is_other(state: &AppState, account_id: i64, raw: &[u8]) -> bool {
    match try_classify(state, account_id, raw).await {
        Ok(o) => o,
        Err(e) => {
            tracing::warn!(error = %e, account = account_id, "Focused/Other classification failed");
            false
        }
    }
}

async fn try_classify(state: &AppState, account_id: i64, raw: &[u8]) -> ex_store::Result<bool> {
    let store = &state.store;
    let Some(sender) = sender_address(raw) else { return Ok(false) };
    let over = store.classification_overrides(account_id).await?.get(&sender).copied();
    let mut known = Known::default();
    if over.is_none() {
        known.same_org = sender.rsplit_once('@').is_some_and(|(_, d)| state.config.domains.iter().any(|x| x.eq_ignore_ascii_case(d)));
        if !known.same_org {
            if let Ok(f) = store.folder_by_role(account_id, FolderRole::SentItems).await {
                known.sent_to = store.folder_has_recipient(account_id, f.id, &sender).await?;
            }
            if !known.sent_to && let Ok(f) = store.folder_by_role(account_id, FolderRole::Contacts).await {
                known.contact = store
                    .folder_props_mentioning(account_id, f.id, &sender, 20)
                    .await?
                    .iter()
                    .any(|p| ex_pim::Contact::from_props(p).email_addresses().iter().any(|e| e.eq_ignore_ascii_case(&sender)));
            }
        }
    }
    Ok(classify(raw, over, known))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(headers: &str) -> Vec<u8> {
        format!("From: Someone <someone@elsewhere.example>\r\nTo: me@corp.example\r\nSubject: hi\r\n{headers}\r\nbody").into_bytes()
    }

    #[test]
    fn plain_mail_is_focused() {
        assert!(!classify(&msg(""), None, Known::default()));
    }

    #[test]
    fn bulk_markers_are_other() {
        for h in ["List-Unsubscribe: <mailto:u@x.example>\r\n", "List-Id: <l.x.example>\r\n", "Precedence: bulk\r\n", "Precedence: List\r\n", "Auto-Submitted: auto-generated\r\n"] {
            assert!(classify(&msg(h), None, Known::default()), "{h}");
        }
        assert!(!classify(&msg("Auto-Submitted: no\r\n"), None, Known::default()));
        assert!(!classify(&msg("Precedence: normal\r\n"), None, Known::default()));
    }

    #[test]
    fn noreply_sender_is_other() {
        for a in ["noreply@x.example", "No-Reply@x.example", "do-not-reply@x.example", "MAILER-DAEMON@x.example"] {
            let raw = format!("From: {a}\r\nSubject: s\r\n\r\nb").into_bytes();
            assert!(classify(&raw, None, Known::default()), "{a}");
        }
    }

    #[test]
    fn known_senders_are_focused_even_when_bulk() {
        let bulk = msg("List-Unsubscribe: <mailto:u@x.example>\r\n");
        for k in [Known { contact: true, ..Default::default() }, Known { sent_to: true, ..Default::default() }, Known { same_org: true, ..Default::default() }] {
            assert!(!classify(&bulk, None, k));
        }
    }

    #[test]
    fn override_wins() {
        let bulk = msg("List-Unsubscribe: <mailto:u@x.example>\r\n");
        assert!(!classify(&bulk, Some(false), Known::default()));
        assert!(classify(&msg(""), Some(true), Known { contact: true, ..Default::default() }));
    }
}
