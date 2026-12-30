//! `ExchangeImpersonation`: a caller with the `ApplicationImpersonation` role runs the request as another mailbox.
//!
//! The rights are `ex_directory::rbac::impersonation_allowed`.

use crate::access::no_mailbox_smtp;
use crate::error::{EwsError, R};
use crate::{Ctx, ids};
use ex_store::AccountKind;
use ex_directory::Recipient;

/// The `ConnectingSID` of the header: one of four forms.
#[derive(Debug, Clone, Default)]
pub(crate) struct ConnectingSid {
    pub principal_name: String,
    pub sid: String,
    pub primary_smtp: String,
    pub smtp: String,
}

fn valid_smtp(a: &str) -> bool {
    let Some((local, domain)) = a.split_once('@') else { return false };
    a.len() <= 571
        && !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !a.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// A SID in its string form: `S-1-<authority>-<sub>(-<sub>)*`.
fn valid_sid(s: &str) -> bool {
    let mut parts = s.split('-');
    parts.next().is_some_and(|p| p.eq_ignore_ascii_case("S"))
        && parts.next() == Some("1")
        && {
            let rest: Vec<&str> = parts.collect();
            (2..=16).contains(&rest.len()) && rest.iter().all(|p| !p.is_empty() && p.len() <= 10 && p.bytes().all(|b| b.is_ascii_digit()))
        }
}

fn upn_error() -> EwsError {
    EwsError::new("ErrorInvalidUserPrincipalName")
}

/// The context the request runs in: the target mailbox is both the caller and the mailbox (`AuthZClientInfo.FromUserIdentity`).
fn as_target(ctx: &Ctx, target: ex_store::Account) -> Ctx {
    Ctx {
        state: ctx.state.clone(),
        ids: ids::IdCtx { guid: ex_core::ids::mailbox_guid(&target.primary_address), address: target.primary_address.clone(), smtp_based: ctx.ids.smtp_based },
        caller: target.clone(),
        acct: target,
        ver: ctx.ver,
        dir: ctx.dir.clone(),
        owa: ctx.owa,
        tz: ctx.tz.clone(),
        culture: ctx.culture.clone(),
    }
}

/// Resolves the header and checks the caller's right; the answer is the context to run the request in.
pub(crate) async fn apply(ctx: &Ctx, c: &ConnectingSid) -> R<Ctx> {
    let snap = ctx.snapshot().await?;
    // The first non-empty of PrincipalName, SID, PrimarySmtpAddress, SmtpAddress (string.IsNullOrEmpty).
    let target_id = if !c.principal_name.is_empty() {
        // Not an SMTP-shaped name, or no recipient with the UPN: ErrorInvalidUserPrincipalName.
        let upn = c.principal_name.trim();
        if !valid_smtp(upn) {
            return Err(upn_error());
        }
        snap.accounts()
            .find(|a| {
                a.kind != AccountKind::Public && a.attr("user_principal_name").map_or(a.address.eq_ignore_ascii_case(upn), |u| u.eq_ignore_ascii_case(upn))
            })
            .map(|a| a.id)
            .ok_or_else(upn_error)?
    } else if !c.sid.is_empty() {
        // exmail's mailboxes have the
        // SID `ex_http::backend_cookie::sid` hands out (their RID is 1000 + the account id).
        let sid = c.sid.trim();
        if !valid_sid(sid) {
            return Err(EwsError::new("ErrorInvalidUserSid"));
        }
        // The real `objectSid` of an AD-synced account wins; local accounts have the derived one.
        let real = snap.accounts().find(|a| a.kind != AccountKind::Public && a.attr(ex_store::attrs::OBJECT_SID).is_some_and(|s| s.eq_ignore_ascii_case(sid)));
        if let Some(a) = real {
            a.id
        } else {
            let host = &ctx.state.config.hostname;
            sid.rsplit('-')
                .next()
                .and_then(|rid| rid.parse::<i64>().ok())
                .map(|rid| rid - 1000)
                .filter(|id| *id > 0 && ex_http::backend_cookie::sid(host, *id).eq_ignore_ascii_case(sid))
                .and_then(|id| snap.account(id))
                .filter(|a| a.kind != AccountKind::Public && a.attr(ex_store::attrs::OBJECT_SID).is_none())
                .map(|a| a.id)
                .ok_or_else(|| EwsError::new("ErrorInvalidUserSid"))?
        }
    } else if !c.primary_smtp.is_empty() || !c.smtp.is_empty() {
        let (address, require_primary) = if c.primary_smtp.is_empty() { (c.smtp.as_str(), false) } else { (c.primary_smtp.as_str(), true) };
        let address = address.trim();
        // Invalid syntax and unknown address are ErrorNonExistentMailbox.
        if !valid_smtp(address) {
            return Err(no_mailbox_smtp(address));
        }
        let Some(Recipient::Mailbox(a)) = snap.resolve(address).filter(|r| matches!(r, Recipient::Mailbox(a) if a.kind != AccountKind::Public)) else {
            return Err(no_mailbox_smtp(address));
        };
        if require_primary && !address.eq_ignore_ascii_case(&a.address) {
            let mut e = EwsError::msg("ErrorNonPrimarySmtpAddress", "The primary SMTP address must be specified when referencing a mailbox.");
            let mut o = crate::xml::Out::new();
            o.el_attrs("t:Value", &[("Name", "Primary")], &a.address);
            e.message_xml = Some(o.finish());
            return Err(e);
        }
        a.id
    } else {
        return Err(EwsError::new("ErrorInvalidExchangeImpersonationHeaderData"));
    };
    // ErrorImpersonateUserDenied, for the caller's own mailbox too (lab). An impersonating request skips the caller's EWS
    // access settings (CallContext.CallerHasAccess), so an exception for oneself would let a mailbox with EWS disabled in.
    // The assignments are read per request (the cmdlets run in another process).
    let denied = || EwsError::new("ErrorImpersonateUserDenied");
    let (assignments, scopes) = match (ex_directory::rbac::load_assignments(ctx.store()).await, ex_directory::rbac::load_scopes(ctx.store()).await) {
        (Ok(a), Ok(s)) => (a, s),
        (a, s) => {
            tracing::error!(assignments = ?a.err(), scopes = ?s.err(), "EWS: the role assignments cannot be read, impersonation is denied");
            return Err(denied());
        }
    };
    if !ex_directory::rbac::impersonation_allowed(&snap, &assignments, &scopes, ctx.caller.id, target_id) {
        return Err(denied());
    }
    let target = ctx.store().account(target_id).await.map_err(|_| denied())?;
    Ok(as_target(ctx, target))
}
