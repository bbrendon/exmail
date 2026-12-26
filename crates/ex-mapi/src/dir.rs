//! The process-wide directory handle: one cached [`ex_directory::Directory`] per store, so every request reads
//! the same in-memory snapshot (groups, mailbox grants, folder ACLs) instead of the database.

use ex_directory::{Directory, Snapshot};
use ex_http::AppState;
use std::sync::Arc;

/// The directory of the store behind `state`: the process-wide handle of `ex_http::directory`.
pub fn directory(state: &AppState) -> Directory {
    ex_http::directory(state)
}

/// The current directory snapshot, or `None` when the directory cannot be read at all.
pub async fn snapshot(state: &AppState) -> Option<Arc<Snapshot>> {
    match directory(state).snapshot().await {
        Ok(s) => Some(s),
        Err(e) => {
            tracing::error!(error = %e, "directory unavailable");
            None
        }
    }
}

use ex_store::{AccountKind, Group, Trustee};

/// The address a group is known by in the address book: its own, or a synthetic one in the first domain
/// (groups without an address are not in the address list, but can still be named in folder permissions).
pub fn group_address(g: &Group, state: &AppState) -> String {
    g.address.clone().unwrap_or_else(|| format!("{}@{}", g.name, state.default_domain().as_deref().unwrap_or("localhost")))
}

/// PR_DISPLAY_TYPE.
pub mod dt {
    pub const MAILUSER: i32 = 0;
    pub const DISTLIST: i32 = 1;
    pub const FORUM: i32 = 2;
    pub const AGENT: i32 = 3;
    pub const REMOTE_MAILUSER: i32 = 6;
}

/// PR_DISPLAY_TYPE_EX.
pub mod dtex {
    pub const ACLABLE_MAILBOX_USER: i32 = 0x4000_0000;
    pub const PUBLIC_FOLDER: i32 = 2;
    pub const DYNAMIC_DISTRIBUTION_GROUP: i32 = 3;
    pub const REMOTE_MAIL_USER: i32 = 6;
    pub const EQUIPMENT_MAILBOX: i32 = 8;
    pub const ACLABLE_CONFERENCE_ROOM: i32 = 0x4000_0007;
    pub const SECURITY_DISTRIBUTION_GROUP: i32 = 0x4000_0009;
    pub const ROOM_LIST: i32 = 15;
}

/// The display type pair of a mailbox kind.
pub fn mailbox_display_types(kind: AccountKind) -> (i32, i32) {
    match kind {
        AccountKind::Room => (dt::MAILUSER, dtex::ACLABLE_CONFERENCE_ROOM),
        AccountKind::Equipment => (dt::MAILUSER, dtex::EQUIPMENT_MAILBOX),
        _ => (dt::MAILUSER, dtex::ACLABLE_MAILBOX_USER),
    }
}

/// The display type pair of a group: room lists, dynamic groups and (security) distribution groups.
pub fn group_display_types(g: &Group) -> (i32, i32) {
    if g.room_list {
        (dt::DISTLIST, dtex::ROOM_LIST)
    } else if g.is_dynamic() {
        (dt::AGENT, dtex::DYNAMIC_DISTRIBUTION_GROUP)
    } else {
        (dt::DISTLIST, dtex::SECURITY_DISTRIBUTION_GROUP)
    }
}

/// What the permissions table shows for a trustee: member id, name and address book EntryID.
pub fn member_id(t: Trustee) -> i64 {
    match t {
        Trustee::Default => 0,
        Trustee::Anonymous => -1,
        Trustee::Account(id) => id * 2,
        Trustee::Group(id) => id * 2 + 1,
        // a contact owns groups only; no folder ACL holds one (`Store::checked_trustee`)
        Trustee::Contact(_) => -2,
    }
}

pub fn trustee_of_member(id: i64) -> Option<Trustee> {
    match id {
        0 => Some(Trustee::Default),
        -1 => Some(Trustee::Anonymous),
        n if n > 0 && n % 2 == 0 => Some(Trustee::Account(n / 2)),
        n if n > 0 => Some(Trustee::Group(n / 2)),
        _ => None,
    }
}

/// `(display name, EntryID)` of a trustee that is a directory object; `None` if it no longer exists.
pub fn trustee_entry(snap: &Snapshot, state: &AppState, t: Trustee) -> Option<(String, Vec<u8>)> {
    match t {
        Trustee::Default => Some((String::new(), Vec::new())),
        Trustee::Anonymous => Some(("Anonymous".into(), Vec::new())),
        Trustee::Contact(_) => None,
        Trustee::Account(id) => {
            let a = snap.account(id)?;
            Some((a.display_name.clone(), crate::ids::address_book_entry_id_typed(&ex_core::ids::legacy_dn(&a.address), mailbox_display_types(a.kind).0)))
        }
        Trustee::Group(id) => {
            let g = snap.group(id)?;
            Some((g.display_name.clone(), crate::ids::address_book_entry_id_typed(&ex_core::ids::legacy_dn(&group_address(g, state)), group_display_types(g).0)))
        }
    }
}

/// The directory user or group an address book EntryID (or bare DN) names.
pub fn trustee_for_dn(snap: &Snapshot, state: &AppState, dn: &str) -> Option<Trustee> {
    let same = |addr: &str| ex_core::ids::legacy_dn(addr).eq_ignore_ascii_case(dn);
    if let Some(a) = snap.accounts().find(|a| a.kind != AccountKind::Public && (same(&a.address) || a.aliases.iter().any(|al| same(al)))) {
        return Some(Trustee::Account(a.id));
    }
    if let Some(g) = snap.groups().find(|g| same(&group_address(g, state))) {
        return Some(Trustee::Group(g.id));
    }
    // The legacyExchangeDN of the old organisation is an x500 proxy address of the recipient.
    match snap.resolve_x500(dn)? {
        ex_directory::Recipient::Mailbox(a) if a.kind != AccountKind::Public => Some(Trustee::Account(a.id)),
        ex_directory::Recipient::Group(g) => Some(Trustee::Group(g.id)),
        _ => None,
    }
}

/// The DN inside an address book EntryID (flags, provider UID, version, type, DN).
pub fn dn_from_entry_id(b: &[u8]) -> Option<String> {
    if b.len() < 29 || b[4..20] != crate::ids::PROVIDER_UID_ADDRESS_BOOK {
        return None;
    }
    let rest = &b[28..];
    let end = rest.iter().position(|c| *c == 0)?;
    Some(String::from_utf8_lossy(&rest[..end]).into_owned())
}

#[cfg(test)]
mod x500_tests {
    use super::*;

    #[tokio::test]
    async fn a_trustee_entry_id_naming_an_x500_address_finds_the_recipient() {
        // A permission entry or delegate stored by the old organisation's legacyExchangeDN still names the recipient.
        let e = crate::tests::env().await;
        let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
        let old = "/o=Old/ou=First Administrative Group/cn=Recipients/cn=alice";
        e.state.store.set_attr(alice, "x500_addresses", old, ex_store::Source::Local).await.unwrap();
        let snap = snapshot(&e.state).await.unwrap();
        assert_eq!(trustee_for_dn(&snap, &e.state, &old.to_ascii_uppercase()), Some(Trustee::Account(alice)));
        assert_eq!(trustee_for_dn(&snap, &e.state, &ex_core::ids::legacy_dn("alice@example.test")), Some(Trustee::Account(alice)));
        assert_eq!(trustee_for_dn(&snap, &e.state, "/o=Old/cn=Recipients/cn=nobody"), None);
        // resolve_dn of an EX recipient (ModifyRecipients, ICS upload, sender of a saved message) uses the same lookup.
        let r = snap.resolve_legacy_dn(old);
        assert!(matches!(r, Some(ex_directory::Recipient::Mailbox(a)) if a.id == alice));
    }
}
