//! Stable identifiers derived from account data, shared by every protocol that exposes them
//! (Autodiscover MailboxId, EWS ItemId mailbox GUID, MAPI/HTTP MailboxId, legacyExchangeDN).

use uuid::Uuid;

/// Namespace for our UUID v5 derivations (random, fixed forever: changing it changes every id).
const NAMESPACE: Uuid = Uuid::from_u128(0x6f1c_2b4e_93d7_4a0b_8e52_d1f0_7a3c_9e41);

/// The mailbox GUID (Exchange `ExchangeGuid`) of an account, from its primary SMTP address.
/// Case-insensitive, so it survives capitalisation changes of the address.
pub fn mailbox_guid(primary_address: &str) -> Uuid {
    // An archive mailbox's account has the synthetic address `<archiveGuid>@archive.invalid`: its mailbox GUID is the
    // ArchiveGuid.
    if let Some(g) = archive_guid_of_address(primary_address) {
        return g;
    }
    Uuid::new_v5(&NAMESPACE, format!("mailbox:{}", primary_address.to_ascii_lowercase()).as_bytes())
}

/// Domain of the synthetic address of an archive mailbox account (never routable).
pub const ARCHIVE_DOMAIN: &str = "archive.invalid";

/// The synthetic account address of the archive mailbox with this GUID.
pub fn archive_address(guid: Uuid) -> String {
    format!("{guid}@{ARCHIVE_DOMAIN}")
}

/// The ArchiveGuid an archive account address carries.
pub fn archive_guid_of_address(address: &str) -> Option<Uuid> {
    let (l, d) = address.rsplit_once('@')?;
    if !d.eq_ignore_ascii_case(ARCHIVE_DOMAIN) {
        return None;
    }
    Uuid::parse_str(l).ok()
}

/// The legacyDN Outlook sends to log on to an archive: the owner's DN plus `/guid=<ArchiveGuid>`
pub fn archive_legacy_dn(owner_address: &str, guid: Uuid) -> String {
    format!("{}/guid={guid}", legacy_dn(owner_address))
}

/// Splits `<dn>/guid=<guid>`.
pub fn split_guid_dn(dn: &str) -> Option<(&str, Uuid)> {
    let lower = dn.to_ascii_lowercase();
    let i = lower.rfind("/guid=")?;
    let g = Uuid::parse_str(dn.get(i + 6..)?).ok()?;
    Some((&dn[..i], g))
}

/// The organisation GUID (Exchange `DeploymentId`), from the server host name.
pub fn deployment_id(hostname: &str) -> Uuid {
    Uuid::new_v5(&NAMESPACE, format!("org:{}", hostname.to_ascii_lowercase()).as_bytes())
}

/// Organisation name used in legacy DNs.
pub const ORG_NAME: &str = "First Organization";
/// Administrative group of every Exchange 2007+ legacy DN.
pub const ADMIN_GROUP: &str = "Exchange Administrative Group (FYDIBOHF23SPDLT)";

/// The account's `legacyExchangeDN`, in the shape Exchange gives mailbox users:
/// `/o=First Organization/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=<guid-hex>-<alias>`.
pub fn legacy_dn(primary_address: &str) -> String {
    let alias = primary_address.split('@').next().unwrap_or(primary_address);
    let guid = mailbox_guid(primary_address).simple().to_string();
    format!("/o={ORG_NAME}/ou={ADMIN_GROUP}/cn=Recipients/cn={guid}-{alias}")
}

/// `<mailboxGuid>@<domain>`: the "personalised server" name Exchange 2013+ uses for MAPI endpoints.
pub fn personalized_server(primary_address: &str) -> String {
    let domain = primary_address.rsplit_once('@').map_or("", |(_, d)| d);
    format!("{}@{domain}", mailbox_guid(primary_address))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_and_case_insensitive() {
        assert_eq!(mailbox_guid("Bob@Example.com"), mailbox_guid("bob@example.com"));
        assert_ne!(mailbox_guid("bob@example.com"), mailbox_guid("eve@example.com"));
        // Pin the value: ids handed to clients must never change between versions.
        assert_eq!(mailbox_guid("bob@example.com").to_string(), "f3e8ef2e-eefa-52cf-bb4d-09b6a8ba6699");
        let dn = legacy_dn("bob@example.com");
        assert!(dn.starts_with("/o=First Organization/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn="));
        assert!(dn.ends_with("-bob"));
        assert!(personalized_server("bob@example.com").ends_with("@example.com"));
    }
}
