//! Recipient resolution, delivery restrictions and send-as checks on top of `ex-directory`: the transport
//! categorizer and the receive connector's sender checks of Exchange (see the comments for the classes).

use ex_directory::{Directory, FailureReason, Snapshot, SendPermission};
use ex_http::AppState;

use crate::{mime, session::valid_address};

/// The directory cache of the store this state belongs to. `AppState` carries only the store, so the cache is
/// kept per data directory. It checks the store's change counter on every use (a single SELECT) so that
/// changes made through other handles or processes apply at once.
pub(crate) fn directory(state: &AppState) -> Directory {
    ex_http::directory(state)
}

/// `(enhanced status, text)` of the refusal of one recipient.
pub(crate) fn refusal(reason: FailureReason) -> (&'static str, &'static str) {
    match reason {
        FailureReason::GroupRequiresAuthentication => (
            "5.7.133",
            "RESOLVER.RST.SenderNotAuthenticatedForGroup; authentication required; Delivery restriction check failed because the sender was not authenticated when sending to this group",
        ),
        FailureReason::GroupRestricted => (
            "5.7.124",
            "RESOLVER.RST.RestrictedToGroupPermission; not authorized to send to the distribution list because the distribution list is set up to accept mail from list members only, or specific recipients only",
        ),
        FailureReason::GroupRejectedSender => ("5.7.121", "RESOLVER.RST.NotAuthorizedRejectMessageFromForGroup; explicit RejectMessageFrom of sender for this group"),
        FailureReason::GroupRejectedSenderGroup => ("5.7.122", "RESOLVER.RST.NotAuthorizedRejectMessagesFromDLMembers; sender is member of rejected group(s)"),
        FailureReason::MailboxRequiresAuthentication => (
            "5.7.134",
            "RESOLVER.RST.SenderNotAuthenticatedForMailbox; authentication required; Delivery restriction check failed because the sender was not authenticated when sending to this mailbox",
        ),
        FailureReason::MailboxRestricted => (
            "5.7.129",
            "RESOLVER.RST.RestrictedToRecipientsPermission; not authorized to send to recipient because the sender isn't on the recipient's list of senders to accept mail from",
        ),
        FailureReason::MailboxRejectedSender => (
            "5.7.130",
            "RESOLVER.RST.NotAuthorizedRejectMessageFromForMailbox; not authorized to send to this mailbox because the mailbox is set up to reject mail from certain senders",
        ),
        FailureReason::ForwardingLoop => ("5.4.6", "RESOLVER.FWD.Loop; there is a forwarding loop configured in the directory"),
        FailureReason::ForwardingTargetNotFound => ("5.2.14", "RESOLVER.FWD.NotFound; misconfigured forwarding address"),
        FailureReason::PublicFolderDenied => (
            "5.7.13",
            "STOREDRV.AuthenticationRequiredForPublicFolder; Anonymous users are not permitted to add contents to mail enabled public folder, authenticated required",
        ),
    }
}

/// The reply for an address of an accepted domain that matches nothing (`LocalRecipientAddressUnknown`).
pub(crate) const NOT_FOUND: (&str, &str) = ("5.1.10", "RESOLVER.ADR.RecipientNotFound; Recipient not found by SMTP address lookup");

/// A mailbox refuses a message with several From addresses and no Sender (`SmtpResponse.MultipleP2FromDenied`; the
/// lab takes it at submission and fails it at mailbox delivery).
pub(crate) const MULTIPLE_FROM: &str = "550 5.1.20 SMTP; Multiple From addresses are not allowed without a Sender address";

/// Delivery to a mailbox over its ProhibitSendReceiveQuota.
pub(crate) const MAILBOX_FULL: (&str, &str) = (
    "5.2.2",
    "mailbox full; STOREDRV.Deliver.Exception:QuotaExceededException.MapiExceptionShutoffQuotaExceeded; Failed to process message due to a permanent exception with message The mailbox is over its quota",
);

/// The sentence the NDR gives the sender for a refusal, as the lab Exchange writes it. Falls back to the
/// diagnostic text for codes without a friendly text.
pub(crate) fn friendly(diagnostic: &str) -> Option<&'static str> {
    let d = diagnostic.split_once(' ').map_or(diagnostic, |(_, t)| t);
    if d.starts_with("RESOLVER.RST.SenderNotAuthenticatedForGroup") {
        Some("Your message couldn't be delivered because delivery to this group is restricted to authenticated senders. If the problem continues, please contact your email admin.")
    } else if d.starts_with("RESOLVER.RST.RestrictedToGroupPermission") {
        Some("Your message couldn't be delivered because you don't have permission to send to this distribution list. Ask the owner of the distribution list to grant you permission and then try again.")
    } else if diagnostic == MULTIPLE_FROM {
        // The NDR of the lab; `{server}` is this server's name.
        Some("Your message was rejected by the recipient email system. Please check the recipient's email address and try resending your message, or contact the recipient directly. The following organization rejected your message: {server}.")
    } else if d.starts_with("mailbox full;") {
        Some("The recipient's mailbox is full and can't accept messages now. Please try resending your message later, or contact the recipient directly.")
    } else {
        None
    }
}

// ------------------------------------------------------------------------------------------ client sender checks

/// Why an authenticated client may not send this message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Denied {
    /// `550 5.7.60` (`SmtpResponse.SendAsDenied`).
    SendAs,
    /// `550 5.7.62` (`SmtpResponse.SendOnBehalfOfDenied`).
    OnBehalf,
}

impl Denied {
    pub(crate) fn reply(self) -> (u16, &'static str) {
        match self {
            Denied::SendAs => (550, "5.7.60 SMTP; Client does not have permissions to send as this sender"),
            Denied::OnBehalf => (550, "5.7.62 SMTP; Client does not have permissions to send on behalf of the from address"),
        }
    }
}

/// An authenticated client (no `AcceptAnySender`
/// permission, as on the Client Frontend connector) may use an address of an accepted domain only when it is
/// its own or it holds SendAs on that mailbox (directly or through a group). Anything else is refused.
fn sender_ok(snap: &Snapshot, domains: &ex_store::accepted_domains::DomainSet, user: i64, address: &str) -> bool {
    if !valid_address(address) {
        return false;
    }
    let domain = address.rsplit_once('@').map_or("", |(_, d)| d);
    // The sender address must be one of an accepted domain (`AcceptedDomainMap.CheckAccepted`).
    if !domains.is_accepted(domain) {
        return false;
    }
    matches!(snap.send_permission(user, address), SendPermission::Own | SendPermission::SendAs)
}

fn first_address(raw: &[u8], header: &str) -> Option<String> {
    mime::header_value(raw, header).and_then(|v| mime::addresses_in(&v).into_iter().next()).filter(|a| valid_address(a))
}

/// A top-level text/calendar meeting request (`IPM.Schedule.Meeting.Request`), which the On Behalf check skips.
fn is_meeting_request(raw: &[u8]) -> bool {
    let (end, _) = mime::header_block(raw);
    let head = String::from_utf8_lossy(&raw[..end]).to_ascii_lowercase();
    head.contains("text/calendar") && head.contains("method=request")
}

/// Not an ordinary note (`IPM.Note`): a top-level calendar part.
pub(crate) fn is_calendar_message(raw: &[u8]) -> bool {
    let (end, _) = mime::header_block(raw);
    String::from_utf8_lossy(&raw[..end]).to_ascii_lowercase().contains("text/calendar")
}

/// Only when a valid Sender header differs from the From header: the Sender must hold SendOnBehalf on the
/// From mailbox (SendAs does not count here, as in Exchange). A From that is no object of ours passes.
fn on_behalf_ok(snap: &Snapshot, raw: &[u8]) -> Result<(), Denied> {
    let (Some(sender), Some(from)) = (first_address(raw, "sender"), first_address(raw, "from")) else { return Ok(()) };
    if sender.eq_ignore_ascii_case(&from) || is_meeting_request(raw) {
        return Ok(());
    }
    // Exchange throws when the Sender is not in the directory; the P2 check below would refuse it as well.
    let Some(sender_account) = snap.account_for_address(&sender) else { return Err(Denied::SendAs) };
    match snap.resolve(&from) {
        None => Ok(()),
        Some(ex_directory::Recipient::Mailbox(m)) => {
            if m.id == sender_account || snap.mailbox_access(sender_account, m.id).send_on_behalf {
                Ok(())
            } else {
                Err(Denied::OnBehalf)
            }
        }
        // Groups and the like carry no GrantSendOnBehalfTo here.
        Some(_) => Err(Denied::OnBehalf),
    }
}

/// The checks of the receive connector on a submitted message, in Exchange's order: SendOnBehalf (end of DATA),
/// then the envelope sender (P1, skipped for the null sender), then the P2 sender (Sender header, else From)
/// when it differs from P1. `Denied::reply` is the answer to DATA.
/// (`VerifyMultipleP2From` is behind a feature flag that is off in the lab: a message with two From addresses and
/// no Sender is accepted there, so it is here.)
pub(crate) fn verify_client(snap: &Snapshot, domains: &ex_store::accepted_domains::DomainSet, user: i64, p1: &str, raw: &[u8]) -> Result<(), Denied> {
    on_behalf_ok(snap, raw)?;
    if !p1.is_empty() && !sender_ok(snap, domains, user, p1) {
        return Err(Denied::SendAs);
    }
    let p2 = first_address(raw, "sender").or_else(|| first_address(raw, "from"));
    if let Some(p2) = p2
        && !p2.eq_ignore_ascii_case(p1)
        && !sender_ok(snap, domains, user, &p2)
    {
        return Err(Denied::SendAs);
    }
    Ok(())
}
