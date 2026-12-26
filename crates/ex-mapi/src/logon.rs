//! Which mailbox a RopLogon opens, and what the user may do there.
//!
//! The mailbox is found by the
//! legacyExchangeDN in the request (`FindExchangePrincipal`); unknown ones are `ecUnknownUser`. The session is opened
//! with the best access the user has (`MailboxSession.OpenWithBestAccess`): owner rights for the owner and for users
//! with FullAccess, a delegate session otherwise. A delegate is admitted whatever rights they hold: the store opens the
//! logon and refuses per folder afterwards (`MapiLogon` with `CheckOwnerRights`; the denial is `ecAccessDenied` on
//! the folder, not `ecLoginPerm` on the logon).

use crate::dir;
use crate::ids::MailboxIdentity;
use crate::props::ec;
use crate::rights::Access;
use ex_core::ids as core_ids;
use ex_directory::Snapshot;
use ex_http::AppState;
use ex_store::AccountKind;

/// The outcome of resolving a logon.
pub struct Opened {
    pub identity: MailboxIdentity,
    pub access: Access,
}

/// Does `essdn` name `id`? Outlook sends the mailbox's legacyExchangeDN, or the server DN with it appended.
fn dn_names(essdn: &str, legacy_dn: &str, id: &MailboxIdentity) -> bool {
    let e = essdn.to_ascii_lowercase();
    let l = legacy_dn.to_ascii_lowercase();
    e == l || (e.starts_with(&id.server_dn().to_ascii_lowercase()) && e.ends_with(&l))
}

/// Finds the mailbox account an ESSDN names: the primary address or one of the aliases.
fn find_account(snap: &Snapshot, essdn: &str, like: &MailboxIdentity) -> Option<i64> {
    let own = snap.accounts().filter(|a| a.kind != AccountKind::Public).find_map(|a| {
        let primary = dn_names(essdn, &core_ids::legacy_dn(&a.address), like);
        (primary || a.aliases.iter().any(|al| dn_names(essdn, &core_ids::legacy_dn(al), like))).then_some(a.id)
    });
    own.or_else(|| {
        let server = like.server_dn();
        let dn = if essdn.len() > server.len() && essdn.to_ascii_lowercase().starts_with(&server.to_ascii_lowercase()) { &essdn[server.len()..] } else { essdn };
        match snap.resolve_x500(dn)? {
            ex_directory::Recipient::Mailbox(a) if a.kind != AccountKind::Public => Some(a.id),
            _ => None,
        }
    })
}

/// Opens a private logon. `own` is the authenticated user's mailbox.
pub async fn private(state: &AppState, own: &MailboxIdentity, essdn: &str) -> Result<Opened, u32> {
    if let Some((base, guid)) = core_ids::split_guid_dn(essdn) {
        return archive(state, own, base, guid).await;
    }
    let own_access = || Access::owner(own.account_id, own.display_name.clone(), own.address_book_entry_id());
    // Exchange needs a mailbox DN; the empty one is read as "my own mailbox" (clients that omit it).
    if essdn.is_empty() || dn_names(essdn, &own.legacy_dn, own) {
        return Ok(Opened { identity: own.clone(), access: own_access() });
    }
    let Some(snap) = dir::snapshot(state).await else { return Err(ec::GENERAL_FAILURE) };
    let Some(target) = find_account(&snap, essdn, own) else { return Err(ec::UNKNOWN_USER) };
    if target == own.account_id {
        return Ok(Opened { identity: own.clone(), access: own_access() });
    }
    let info = snap.account(target).ok_or(ec::UNKNOWN_USER)?;
    let identity = MailboxIdentity::new(info.id, &info.address, &info.display_name, &state.config.hostname);
    let access = Access::delegate(own.account_id, target, own.display_name.clone(), own.address_book_entry_id(), snap.clone());
    Ok(Opened { identity, access })
}

/// The archive logon: the DN names a user, the GUID must be that user's archive (else `ObjectNotFound`, ecUnknownUser), and only
/// the owner may open it (`Logon.CreateStoreSession`: `ecLoginPerm`).
async fn archive(state: &AppState, own: &MailboxIdentity, base: &str, guid: uuid::Uuid) -> Result<Opened, u32> {
    let Some(snap) = dir::snapshot(state).await else { return Err(ec::GENERAL_FAILURE) };
    let owner = if base.is_empty() || dn_names(base, &own.legacy_dn, own) { own.account_id } else { find_account(&snap, base, own).ok_or(ec::UNKNOWN_USER)? };
    let link = match state.store.archive_by_guid(guid).await {
        Ok(Some(l)) if l.primary_id == owner => l,
        Ok(_) => return Err(ec::UNKNOWN_USER),
        Err(_) => return Err(ec::GENERAL_FAILURE),
    };
    if owner != own.account_id {
        return Err(ec::LOGIN_PERM);
    }
    let acct = state.store.account(link.archive_id).await.map_err(|_| ec::UNKNOWN_USER)?;
    let mut identity = MailboxIdentity::new(acct.id, &acct.primary_address, &acct.display_name, &state.config.hostname);
    identity.legacy_dn = core_ids::archive_legacy_dn(&snap.account(owner).map(|a| a.address.clone()).unwrap_or_default(), guid);
    let _ = state.store.archive_mark_active(owner).await;
    let access = Access::archive_owner(own.account_id, acct.id, own.display_name.clone(), own.address_book_entry_id());
    Ok(Opened { identity, access })
}

/// Opens the public folder store: the pseudo-account holds the tree, every authenticated user may log on and
/// the folder ACLs decide the rest.
pub async fn public(state: &AppState, own: &MailboxIdentity) -> Result<Opened, u32> {
    let Some(snap) = dir::snapshot(state).await else { return Err(ec::GENERAL_FAILURE) };
    let Some(pf) = snap.public_account_id() else { return Err(ec::LOGON_FAILED) };
    let acct = state.store.account(pf).await.map_err(|_| ec::LOGON_FAILED)?;
    let identity = MailboxIdentity::new(acct.id, &acct.primary_address, &acct.display_name, &state.config.hostname);
    let access = Access::delegate(own.account_id, pf, own.display_name.clone(), own.address_book_entry_id(), snap);
    Ok(Opened { identity, access })
}
