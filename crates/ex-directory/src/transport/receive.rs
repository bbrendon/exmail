//! Receive Connectors: configuration (`ReceiveConnector`, `ReceiveConnectorSchema`), the default connectors a fresh
//! Exchange SE server has, and the property syntax (`IPBinding`, `IPRange`).
//!

use ex_store::{Loaded, Shape};
use ex_store::Store;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// `dir_meta` key (a JSON array). Exchange keeps the connectors under the server object in the Configuration
/// partition of Active Directory. Absent: nobody changed anything, the five default connectors apply.
const KEY: &str = "receive_connectors";

/// `AuthMechanisms` (a flag set).
pub mod auth {
    pub const TLS: u32 = 1;
    pub const INTEGRATED: u32 = 2;
    pub const BASIC_AUTH: u32 = 4;
    pub const BASIC_AUTH_REQUIRE_TLS: u32 = 8;
    pub const EXCHANGE_SERVER: u32 = 0x10;
    pub const EXTERNAL_AUTHORITATIVE: u32 = 0x20;
    pub const NAMES: &[(&str, u32)] = &[
        ("Tls", TLS),
        ("Integrated", INTEGRATED),
        ("BasicAuth", BASIC_AUTH),
        ("BasicAuthRequireTLS", BASIC_AUTH_REQUIRE_TLS),
        ("ExchangeServer", EXCHANGE_SERVER),
        ("ExternalAuthoritative", EXTERNAL_AUTHORITATIVE),
    ];
}

/// `PermissionGroups` (a flag set).
pub mod perm {
    pub const ANONYMOUS_USERS: u32 = 1;
    pub const EXCHANGE_USERS: u32 = 2;
    pub const EXCHANGE_SERVERS: u32 = 4;
    pub const EXCHANGE_LEGACY_SERVERS: u32 = 8;
    pub const PARTNERS: u32 = 0x10;
    pub const CUSTOM: u32 = 0x20;
    pub const NAMES: &[(&str, u32)] = &[
        ("AnonymousUsers", ANONYMOUS_USERS),
        ("ExchangeUsers", EXCHANGE_USERS),
        ("ExchangeServers", EXCHANGE_SERVERS),
        ("ExchangeLegacyServers", EXCHANGE_LEGACY_SERVERS),
        ("Partners", PARTNERS),
        ("Custom", CUSTOM),
    ];
}

/// The SMTP permissions a session holds on a connector (`Microsoft.Exchange.Security.Authorization.Permission`), and
/// the extended rights of Active Directory that grant them (`WellKnownPermission`).
pub mod right {
    pub const SMTP_SUBMIT: u32 = 1;
    pub const SMTP_SUBMIT_FOR_MLS: u32 = 2;
    pub const SMTP_ACCEPT_ANY_RECIPIENT: u32 = 4;
    pub const SMTP_ACCEPT_AUTHENTICATION_FLAG: u32 = 8;
    pub const SMTP_ACCEPT_ANY_SENDER: u32 = 0x10;
    pub const SMTP_ACCEPT_AUTHORITATIVE_DOMAIN_SENDER: u32 = 0x20;
    pub const BYPASS_ANTI_SPAM: u32 = 0x40;
    pub const BYPASS_MESSAGE_SIZE_LIMIT: u32 = 0x80;
    pub const SMTP_SEND_EXCH50: u32 = 0x100;
    pub const SMTP_ACCEPT_EXCH50: u32 = 0x200;
    pub const ACCEPT_ROUTING_HEADERS: u32 = 0x400;
    pub const ACCEPT_FOREST_HEADERS: u32 = 0x800;
    pub const ACCEPT_ORGANIZATION_HEADERS: u32 = 0x1000;
    pub const SEND_ROUTING_HEADERS: u32 = 0x2000;
    pub const SEND_FOREST_HEADERS: u32 = 0x4000;
    pub const SEND_ORGANIZATION_HEADERS: u32 = 0x8000;
    pub const SEND_AS: u32 = 0x10000;
    pub const SMTP_SEND_XSHADOW: u32 = 0x20000;
    pub const SMTP_ACCEPT_XSHADOW: u32 = 0x40000;
    pub const SMTP_ACCEPT_XPROXY_FROM: u32 = 0x80000;
    pub const SMTP_ACCEPT_XSESSION_PARAMS: u32 = 0x10_0000;
    pub const SMTP_ACCEPT_XMESSAGE_CONTEXT_AD_RECIPIENT_CACHE: u32 = 0x20_0000;
    pub const SMTP_ACCEPT_XMESSAGE_CONTEXT_EXTENDED_PROPERTIES: u32 = 0x40_0000;
    pub const SMTP_ACCEPT_XMESSAGE_CONTEXT_FAST_INDEX: u32 = 0x80_0000;
    pub const SMTP_ACCEPT_XATTR: u32 = 0x100_0000;
    pub const SMTP_ACCEPT_XSYS_PROBE: u32 = 0x200_0000;

    /// The extended right names (`WellKnownPermission`, `[Description]`), in bit order.
    pub const NAMES: &[(&str, u32)] = &[
        ("ms-Exch-SMTP-Submit", SMTP_SUBMIT),
        ("ms-Exch-SMTP-Submit-For-MLS", SMTP_SUBMIT_FOR_MLS),
        ("ms-Exch-SMTP-Accept-Any-Recipient", SMTP_ACCEPT_ANY_RECIPIENT),
        ("ms-Exch-SMTP-Accept-Authentication-Flag", SMTP_ACCEPT_AUTHENTICATION_FLAG),
        ("ms-Exch-SMTP-Accept-Any-Sender", SMTP_ACCEPT_ANY_SENDER),
        ("ms-Exch-SMTP-Accept-Authoritative-Domain-Sender", SMTP_ACCEPT_AUTHORITATIVE_DOMAIN_SENDER),
        ("ms-Exch-Bypass-Anti-Spam", BYPASS_ANTI_SPAM),
        ("ms-Exch-Bypass-Message-Size-Limit", BYPASS_MESSAGE_SIZE_LIMIT),
        ("ms-Exch-SMTP-Send-Exch50", SMTP_SEND_EXCH50),
        ("ms-Exch-SMTP-Accept-Exch50", SMTP_ACCEPT_EXCH50),
        ("ms-Exch-Accept-Headers-Routing", ACCEPT_ROUTING_HEADERS),
        ("ms-Exch-Accept-Headers-Forest", ACCEPT_FOREST_HEADERS),
        ("ms-Exch-Accept-Headers-Organization", ACCEPT_ORGANIZATION_HEADERS),
        ("ms-Exch-Send-Headers-Routing", SEND_ROUTING_HEADERS),
        ("ms-Exch-Send-Headers-Forest", SEND_FOREST_HEADERS),
        ("ms-Exch-Send-Headers-Organization", SEND_ORGANIZATION_HEADERS),
        ("Send-As", SEND_AS),
        ("ms-Exch-SMTP-Send-XShadow", SMTP_SEND_XSHADOW),
        ("ms-Exch-SMTP-Accept-XShadow", SMTP_ACCEPT_XSHADOW),
        ("ms-Exch-SMTP-Accept-XProxyFrom", SMTP_ACCEPT_XPROXY_FROM),
        ("ms-Exch-SMTP-Accept-XSessionParams", SMTP_ACCEPT_XSESSION_PARAMS),
        ("ms-Exch-SMTP-Accept-XMessageContext-ADRecipientCache", SMTP_ACCEPT_XMESSAGE_CONTEXT_AD_RECIPIENT_CACHE),
        ("ms-Exch-SMTP-Accept-XMessageContext-ExtendedProperties", SMTP_ACCEPT_XMESSAGE_CONTEXT_EXTENDED_PROPERTIES),
        ("ms-Exch-SMTP-Accept-XMessageContext-FastIndex", SMTP_ACCEPT_XMESSAGE_CONTEXT_FAST_INDEX),
        ("ms-Exch-SMTP-Accept-XAttr", SMTP_ACCEPT_XATTR),
        ("ms-Exch-SMTP-Accept-XSysProbe", SMTP_ACCEPT_XSYS_PROBE),
    ];

    /// The bit of an extended right name (case-insensitive, like `ExtendedRightIdParameter`).
    pub fn parse(name: &str) -> Option<u32> {
        NAMES.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, b)| *b)
    }

    /// The names of the bits, in bit order.
    pub fn names(bits: u32) -> Vec<&'static str> {
        NAMES.iter().filter(|(_, b)| bits & b != 0).map(|(n, _)| *n).collect()
    }

    pub const ANONYMOUS: u32 = SMTP_SUBMIT | SMTP_ACCEPT_ANY_SENDER | SMTP_ACCEPT_AUTHORITATIVE_DOMAIN_SENDER | ACCEPT_ROUTING_HEADERS;
    pub const EXCHANGE_USERS: u32 = SMTP_SUBMIT | SMTP_ACCEPT_ANY_RECIPIENT | BYPASS_ANTI_SPAM | ACCEPT_ROUTING_HEADERS;
    /// `ExternallySecuredServers` (also `ExchangeLegacyServers`).
    pub const EXTERNALLY_SECURED_SERVERS: u32 = SMTP_SUBMIT
        | SMTP_ACCEPT_ANY_RECIPIENT
        | SMTP_ACCEPT_AUTHENTICATION_FLAG
        | SMTP_ACCEPT_ANY_SENDER
        | SMTP_ACCEPT_AUTHORITATIVE_DOMAIN_SENDER
        | BYPASS_ANTI_SPAM
        | BYPASS_MESSAGE_SIZE_LIMIT
        | SMTP_ACCEPT_EXCH50
        | ACCEPT_ROUTING_HEADERS;
    pub const EXCHANGE_LEGACY_SERVERS: u32 = EXTERNALLY_SECURED_SERVERS;
    pub const EXCHANGE_LEGACY_SERVERS_EXPLICIT_DENY: u32 = ACCEPT_FOREST_HEADERS | ACCEPT_ORGANIZATION_HEADERS;
    pub const EXCHANGE_SERVERS_E12: u32 = EXTERNALLY_SECURED_SERVERS | ACCEPT_FOREST_HEADERS | ACCEPT_ORGANIZATION_HEADERS;
    pub const EXCHANGE_SERVERS_E14: u32 = EXCHANGE_SERVERS_E12 | SMTP_ACCEPT_XSHADOW;
    pub const EXCHANGE_SERVERS: u32 = EXCHANGE_SERVERS_E14
        | SMTP_ACCEPT_XPROXY_FROM
        | SMTP_ACCEPT_XSESSION_PARAMS
        | SMTP_ACCEPT_XMESSAGE_CONTEXT_AD_RECIPIENT_CACHE
        | SMTP_ACCEPT_XMESSAGE_CONTEXT_EXTENDED_PROPERTIES
        | SMTP_ACCEPT_XMESSAGE_CONTEXT_FAST_INDEX
        | SMTP_ACCEPT_XATTR
        | SMTP_ACCEPT_XSYS_PROBE;
    pub const PARTNERS: u32 = SMTP_SUBMIT | ACCEPT_ROUTING_HEADERS;
    pub const ACCEPT_CROSS_FOREST_EMAIL: u32 = EXTERNALLY_SECURED_SERVERS | ACCEPT_ORGANIZATION_HEADERS | SMTP_ACCEPT_XATTR | SMTP_ACCEPT_XSYS_PROBE;
    pub const ACCEPT_CLOUD_SERVICES_EMAIL: u32 = ANONYMOUS;
    pub const ALLOW_SUBMIT: u32 = ANONYMOUS;
    pub const ACCEPT_RELEASED_MAIL: u32 =
        SMTP_ACCEPT_AUTHENTICATION_FLAG | BYPASS_MESSAGE_SIZE_LIMIT | ACCEPT_ROUTING_HEADERS | ACCEPT_ORGANIZATION_HEADERS;
}

/// A security principal of a connector's access control list. Exchange keeps them as SIDs in the connector's security
/// descriptor; the well-known ones are those `PermissionGroupPermissions.GetPermissionGroupInfos` maps the permission
/// groups to (`WellKnownSids`, `WellKnownSidType`), directory users and groups are kept by id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Principal {
    /// `NT AUTHORITY\ANONYMOUS LOGON` (S-1-5-7): every session that has not authenticated.
    Anonymous,
    /// `NT AUTHORITY\Authenticated Users` (S-1-5-11).
    AuthenticatedUsers,
    /// `Everyone` (S-1-1-0).
    Everyone,
    /// `<domain>\Exchange Servers` (the universal security group, `ExSWkGuid`).
    ExchangeServers,
    /// `<domain>\ExchangeLegacyInterop` (`E3iWkGuid`).
    ExchangeLegacyInterop,
    /// `MS Exchange\Partner Servers` (S-1-9-1419165041-1139599005-3936102811-1022490595-10).
    PartnerServers,
    /// `MS Exchange\Hub Transport Servers` (...-21).
    HubTransportServers,
    /// `MS Exchange\Edge Transport Servers` (...-22).
    EdgeTransportServers,
    /// `MS Exchange\Externally Secured Servers` (...-23): the identity of a session on an `ExternalAuthoritative`
    /// connector.
    ExternallySecuredServers,
    /// `MS Exchange\Legacy Exchange Servers` (...-24).
    LegacyExchangeServers,
    Account(i64),
    Group(i64),
}

const EXCHANGE_SID: &str = "S-1-9-1419165041-1139599005-3936102811-1022490595-";

impl Principal {
    /// The well-known principals, with the names `NTAccount` translation gives them (`netbios` is the domain's).
    pub fn well_known() -> &'static [Principal] {
        use Principal::*;
        &[
            Anonymous,
            AuthenticatedUsers,
            Everyone,
            ExchangeServers,
            ExchangeLegacyInterop,
            PartnerServers,
            HubTransportServers,
            EdgeTransportServers,
            ExternallySecuredServers,
            LegacyExchangeServers,
        ]
    }

    /// `DOMAIN\name` as Exchange shows the principal; `None` for directory objects (the caller names them).
    pub fn name(self, netbios: &str) -> Option<String> {
        use Principal::*;
        Some(match self {
            Anonymous => "NT AUTHORITY\\ANONYMOUS LOGON".into(),
            AuthenticatedUsers => "NT AUTHORITY\\Authenticated Users".into(),
            Everyone => "Everyone".into(),
            ExchangeServers => format!("{netbios}\\Exchange Servers"),
            ExchangeLegacyInterop => format!("{netbios}\\ExchangeLegacyInterop"),
            PartnerServers => "MS Exchange\\Partner Servers".into(),
            HubTransportServers => "MS Exchange\\Hub Transport Servers".into(),
            EdgeTransportServers => "MS Exchange\\Edge Transport Servers".into(),
            ExternallySecuredServers => "MS Exchange\\Externally Secured Servers".into(),
            LegacyExchangeServers => "MS Exchange\\Legacy Exchange Servers".into(),
            Account(_) | Group(_) => return None,
        })
    }

    /// A well-known principal from `DOMAIN\name`, the bare name or the SID (`SecurityPrincipalIdParameter`).
    pub fn parse_well_known(text: &str, netbios: &str) -> Option<Principal> {
        let t = text.trim();
        let sid = |p: Principal| -> Option<&'static str> {
            use Principal::*;
            Some(match p {
                Anonymous => "S-1-5-7",
                AuthenticatedUsers => "S-1-5-11",
                Everyone => "S-1-1-0",
                PartnerServers => "10",
                HubTransportServers => "21",
                EdgeTransportServers => "22",
                ExternallySecuredServers => "23",
                LegacyExchangeServers => "24",
                _ => return None,
            })
        };
        Self::well_known().iter().copied().find(|p| {
            let full = p.name(netbios).unwrap_or_default();
            let bare = full.rsplit('\\').next().unwrap_or_default();
            let by_sid = sid(*p).is_some_and(|s| {
                if s.starts_with("S-") {
                    t.eq_ignore_ascii_case(s)
                } else {
                    t.len() > EXCHANGE_SID.len()
                        && t[..EXCHANGE_SID.len()].eq_ignore_ascii_case(EXCHANGE_SID)
                        && &t[EXCHANGE_SID.len()..] == s
                }
            });
            t.eq_ignore_ascii_case(&full) || t.eq_ignore_ascii_case(bare) || by_sid
        })
    }
}

/// An access control entry an administrator added to a connector with `Add-ADPermission` (extended rights only). The
/// entries the permission groups imply are not stored: they follow `PermissionGroups`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorAce {
    pub principal: Principal,
    /// `right::*` bits.
    pub rights: u32,
    pub deny: bool,
}

/// The principals a permission group grants its rights to, with those rights (a Mailbox server, Exchange SE).
pub fn group_principals(group: u32) -> &'static [(Principal, u32)] {
    match group {
        perm::ANONYMOUS_USERS => &[(Principal::Anonymous, right::ANONYMOUS)],
        perm::EXCHANGE_USERS => &[(Principal::AuthenticatedUsers, right::EXCHANGE_USERS)],
        perm::EXCHANGE_SERVERS => &[
            (Principal::EdgeTransportServers, right::EXCHANGE_SERVERS),
            (Principal::ExternallySecuredServers, right::EXTERNALLY_SECURED_SERVERS),
            (Principal::HubTransportServers, right::EXCHANGE_SERVERS),
            (Principal::ExchangeServers, right::EXCHANGE_SERVERS),
        ],
        perm::PARTNERS => &[(Principal::PartnerServers, right::PARTNERS)],
        perm::EXCHANGE_LEGACY_SERVERS => &[(Principal::ExchangeLegacyInterop, right::EXCHANGE_LEGACY_SERVERS)],
        _ => &[],
    }
}

/// The permission groups in the order `GetPermissionGroupInfos` lists them.
const GROUPS: [u32; 5] = [
    perm::ANONYMOUS_USERS,
    perm::EXCHANGE_USERS,
    perm::EXCHANGE_SERVERS,
    perm::PARTNERS,
    perm::EXCHANGE_LEGACY_SERVERS,
];

/// Shows a flag set the way .NET prints `[Flags]` enums (ascending, `, ` between); `None` when empty.
pub fn flags_text(names: &[(&str, u32)], v: u32) -> String {
    let t: Vec<&str> = names
        .iter()
        .filter(|(_, b)| v & b != 0)
        .map(|(n, _)| *n)
        .collect();
    if t.is_empty() {
        "None".into()
    } else {
        t.join(", ")
    }
}

/// The `ProtocolOptions` bits that are plain booleans: parameter name and the value a new connector has
/// (`ProtocolOptions` default 65981, `ReceiveConnectorSchema`).
pub const OPTIONS: &[(&str, bool)] = &[
    ("BinaryMimeEnabled", true),
    ("ChunkingEnabled", true),
    ("DeliveryStatusNotificationEnabled", true),
    ("EightBitMimeEnabled", true),
    ("EnhancedStatusCodesEnabled", true),
    ("PipeliningEnabled", true),
    ("SmtpUtf8Enabled", true),
    ("BareLinefeedRejectionEnabled", false),
    ("DomainSecureEnabled", false),
    ("LongAddressesEnabled", false),
    ("OrarEnabled", false),
    ("SuppressXAnonymousTls", false),
    ("AdvertiseClientSettings", false),
    ("ProxyEnabled", false),
    ("RejectReservedTopLevelRecipientDomains", false),
    ("RejectReservedSecondLevelRecipientDomains", false),
    ("RejectSingleLabelRecipientDomains", false),
    ("AcceptConsumerMail", false),
];

/// A Receive Connector (`ReceiveConnector`), with the properties exmail keeps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReceiveConnector {
    pub name: String,
    /// `FrontendTransport`, `HubTransport`, `Mailbox`, `Edge`.
    pub transport_role: String,
    /// `IPBinding`s as shown (`0.0.0.0:25`, `[::]:25`).
    pub bindings: Vec<String>,
    /// `IPRange`s as shown.
    pub remote_ip_ranges: Vec<String>,
    pub auth_mechanism: u32,
    pub permission_groups: u32,
    pub enabled: bool,
    pub comment: String,
    pub banner: String,
    pub fqdn: String,
    pub service_discovery_fqdn: Option<String>,
    pub tls_certificate_name: Option<String>,
    pub default_domain: Option<String>,
    /// Seconds.
    pub connection_timeout: u64,
    pub connection_inactivity_timeout: u64,
    pub tarpit_interval: u64,
    pub auth_tarpit_interval: u64,
    pub max_acknowledgement_delay: u64,
    /// Bytes.
    pub max_message_size: u64,
    pub max_header_size: u64,
    pub max_recipients_per_message: u32,
    pub max_hop_count: u32,
    pub max_local_hop_count: u32,
    pub max_logon_failures: u32,
    /// `None`: Unlimited.
    pub max_protocol_errors: Option<u32>,
    pub max_inbound_connection: Option<u32>,
    pub max_inbound_connection_per_source: Option<u32>,
    pub max_inbound_connection_percentage_per_source: u32,
    pub message_rate_limit: Option<u32>,
    /// `MessageRateSourceFlags`: 0 None, 1 IPAddress, 2 User, 3 All.
    pub message_rate_source: u32,
    pub protocol_logging_verbose: bool,
    /// `SizeMode`: 0 Disabled, 1 Enabled, 2 EnabledWithoutValue.
    pub size_enabled: u8,
    pub require_ehlo_domain: bool,
    pub require_tls: bool,
    pub enable_auth_gssapi: bool,
    pub live_credential_enabled: bool,
    pub options: BTreeMap<String, bool>,
    /// The access control entries an administrator added (`Add-ADPermission`); stored lists from before have none.
    #[serde(default)]
    pub acl: Vec<ConnectorAce>,
    /// `ADObject.WhenChanged` (Unix seconds), stamped by New/Set-ReceiveConnector; 0 while the connector is a default one.
    #[serde(default)]
    pub changed: i64,
}

pub const SIZE_MODES: &[&str] = &["Disabled", "Enabled", "EnabledWithoutValue"];
pub const MESSAGE_RATE_SOURCES: &[(&str, u32)] = &[("IPAddress", 1), ("User", 2)];

impl ReceiveConnector {
    /// The defaults of `ReceiveConnectorSchema` plus what `NewReceiveConnector.InitializeDefaults` stamps
    /// (`MaxInboundConnection` 5000, `MaxInboundConnectionPerSource` 20, `MaxProtocolErrors` 5, `Fqdn`).
    pub fn new(name: &str, fqdn: &str) -> ReceiveConnector {
        ReceiveConnector {
            name: name.to_owned(),
            transport_role: "HubTransport".into(),
            bindings: vec!["0.0.0.0:25".into()],
            remote_ip_ranges: vec!["0.0.0.0-255.255.255.255".into()],
            auth_mechanism: auth::TLS,
            permission_groups: 0,
            enabled: true,
            comment: String::new(),
            banner: String::new(),
            fqdn: fqdn.to_owned(),
            service_discovery_fqdn: None,
            tls_certificate_name: None,
            default_domain: None,
            connection_timeout: 600,
            connection_inactivity_timeout: 300,
            tarpit_interval: 5,
            auth_tarpit_interval: 5,
            max_acknowledgement_delay: 30,
            max_message_size: 36 * 1024 * 1024,
            max_header_size: 262_144,
            max_recipients_per_message: 200,
            max_hop_count: 60,
            max_local_hop_count: 12,
            max_logon_failures: 3,
            max_protocol_errors: Some(5),
            max_inbound_connection: Some(5000),
            max_inbound_connection_per_source: Some(20),
            max_inbound_connection_percentage_per_source: 2,
            message_rate_limit: None,
            message_rate_source: 1,
            protocol_logging_verbose: false,
            size_enabled: 1,
            require_ehlo_domain: false,
            require_tls: false,
            enable_auth_gssapi: false,
            live_credential_enabled: false,
            options: OPTIONS.iter().map(|(n, d)| ((*n).to_owned(), *d)).collect(),
            acl: Vec::new(),
            changed: 0,
        }
    }

    /// The entries of the connector's security descriptor that are not inherited, in the order Exchange writes them:
    /// those of the permission groups (`SaveNewSecurityDescriptor`, `PrincipalPermissionList`), then the added ones.
    /// Each is `(principal, rights, deny)`.
    pub fn aces(&self) -> Vec<(Principal, u32, bool)> {
        let mut out = Vec::new();
        for g in GROUPS {
            if self.permission_groups & g == 0 {
                continue;
            }
            for (p, r) in group_principals(g) {
                out.push((*p, *r, false));
                if g == perm::EXCHANGE_LEGACY_SERVERS {
                    out.push((*p, right::EXCHANGE_LEGACY_SERVERS_EXPLICIT_DENY, true));
                }
            }
        }
        out.extend(self.acl.iter().map(|a| (a.principal, a.rights, a.deny)));
        out
    }

    /// The rights `principal` holds on the connector: the allowed extended rights less the denied ones.
    // SmtpInSessionUtils.GetPermissions / Util.GetPermissionsForSid use it
    pub fn permissions_for(&self, principal: Principal) -> u32 {
        let (mut allow, mut deny) = (0, 0);
        for (p, r, d) in self.aces() {
            if p == principal {
                if d { deny |= r } else { allow |= r }
            }
        }
        allow & !deny
    }

    /// The rights of a session before it authenticates: those of `MS Exchange\Externally Secured Servers` on a
    /// connector with the `ExternalAuthoritative` mechanism, else those of `ANONYMOUS LOGON`.
    pub fn initial_permissions(&self) -> u32 {
        if self.auth_mechanism & auth::EXTERNAL_AUTHORITATIVE != 0 {
            self.permissions_for(Principal::ExternallySecuredServers)
        } else {
            self.permissions_for(Principal::Anonymous)
        }
    }

    /// `PermissionGroups` as `Get-ReceiveConnector` shows it: computed from the security descriptor, so rights added to
    /// a group's principal beyond the group's own make it `Custom`.
    pub fn shown_permission_groups(&self) -> u32 {
        use right::*;
        // Rights the computation ignores (sending rights, SendAs).
        let ignored = SMTP_SUBMIT_FOR_MLS
            | SMTP_SEND_EXCH50
            | SEND_ROUTING_HEADERS
            | SEND_FOREST_HEADERS
            | SEND_ORGANIZATION_HEADERS
            | SEND_AS
            | SMTP_SEND_XSHADOW;
        let mut groups = 0;
        let mut seen: Vec<Principal> = Vec::new();
        for g in GROUPS {
            let mut all = true;
            for (p, default) in group_principals(g) {
                let have = self.permissions_for(*p) & !ignored;
                if have & default != *default {
                    all = false;
                }
                if have != 0 && have != *default {
                    groups |= perm::CUSTOM;
                }
                seen.push(*p);
            }
            if all {
                groups |= g;
            }
        }
        if groups & perm::CUSTOM == 0 {
            let predefined = [
                ANONYMOUS,
                EXCHANGE_SERVERS,
                EXCHANGE_SERVERS_E12,
                EXCHANGE_SERVERS_E14,
                EXCHANGE_USERS,
                EXTERNALLY_SECURED_SERVERS,
                PARTNERS,
                ACCEPT_CROSS_FOREST_EMAIL,
                ACCEPT_RELEASED_MAIL,
            ];
            for a in self.acl.iter().filter(|a| !a.deny) {
                if seen.contains(&a.principal) {
                    continue;
                }
                let have = self.permissions_for(a.principal);
                if have != 0 && !predefined.contains(&have) {
                    groups |= perm::CUSTOM;
                    break;
                }
                seen.push(a.principal);
            }
        }
        groups
    }

    /// After `PermissionGroups` changed: the rights any permission group grants a principal are taken off the added
    /// entries of that principal before the groups' entries are written again.
    pub fn strip_group_rights(&mut self) {
        for a in &mut self.acl {
            if a.deny {
                continue;
            }
            for g in GROUPS {
                for (p, r) in group_principals(g) {
                    if *p == a.principal {
                        a.rights &= !r;
                    }
                }
            }
        }
        self.acl.retain(|a| a.rights != 0);
    }

    pub fn option(&self, name: &str) -> bool {
        self.options.get(name).copied().unwrap_or_else(|| {
            OPTIONS
                .iter()
                .find(|(n, _)| *n == name)
                .is_some_and(|(_, d)| *d)
        })
    }

    /// `ValidateWrite`: the texts of the errors, in Exchange's order.
    pub fn validate(&self) -> Vec<String> {
        let mut e: Vec<String> = Vec::new();
        for b in &self.bindings {
            if let Ok(a) = parse_binding(b)
                && (a.0.is_multicast() || a.0 == IpAddr::V4(Ipv4Addr::BROADCAST))
            {
                e.push("Binding addresses cannot be a multicast or a broadcast address.".into());
                break;
            }
        }
        if !self.banner.is_empty() {
            let b = self.banner.as_bytes();
            let ok = self.banner.is_ascii()
                && self.banner.starts_with("220")
                && (b.len() == 3 || matches!(b[3], b' ' | b'-'));
            if !ok {
                e.push("The banner must start with a status code of 220 and contain only seven bit ASCII characters.".into());
            } else if self.banner.len() > 3 {
                let lines: Vec<&str> = self.banner.split("\r\n").collect();
                if lines.len() > 50 || lines.iter().any(|l| l.len() > 2000) {
                    e.push("The banner must start with a status code of 220 and contain only seven bit ASCII characters.".into());
                }
            }
        }
        let a = self.auth_mechanism;
        let has = |f: u32| a & f != 0;
        if has(auth::BASIC_AUTH_REQUIRE_TLS) && !has(auth::TLS) {
            e.push("If BasicAuthRequireTLS is set, TLS must also be set as an authentication mechanism.".into());
        }
        if has(auth::BASIC_AUTH_REQUIRE_TLS) && !has(auth::BASIC_AUTH) {
            e.push("If BasicAuthRequireTLS is set, BasicAuth must also be set as an authentication mechanism.".into());
        }
        if self.require_tls && !has(auth::TLS) {
            e.push(
                "If RequireTLS is set, TLS must also be set as an authentication mechanism.".into(),
            );
        }
        if has(auth::EXTERNAL_AUTHORITATIVE)
            && (has(auth::BASIC_AUTH)
                || has(auth::BASIC_AUTH_REQUIRE_TLS)
                || has(auth::EXCHANGE_SERVER)
                || has(auth::INTEGRATED))
        {
            e.push("ExternalAuthoritative cannot be set with BasicAuth, BasicAuthRequireTLS, ExchangeServer, or Integrated authentication mechanisms.".into());
        }
        if self.live_credential_enabled
            && !(has(auth::BASIC_AUTH) || has(auth::BASIC_AUTH_REQUIRE_TLS))
        {
            e.push("If LiveCredentialEnabled is set, the authentication mechanism must be set to either BasicAuth or BasicAuthRequireTLS.".into());
        }
        if self.connection_inactivity_timeout > self.connection_timeout {
            e.push(
                "ConnectionTimeout must be greater than or equal to ConnectionInactivityTimeout."
                    .into(),
            );
        }
        if self.option("DomainSecureEnabled") {
            if !has(auth::TLS) {
                e.push("The DomainSecureEnabled parameter can't be set to $True unless Transport Layer Security (TLS) is set on the AuthMechanism parameter.".into());
            }
            if has(auth::EXTERNAL_AUTHORITATIVE) {
                e.push("The DomainSecureEnabled parameter can't be set to $True if the AuthMechanism parameter is set to ExternalAuthoritative.".into());
            }
        }
        if has(auth::EXTERNAL_AUTHORITATIVE) && self.permission_groups & perm::EXCHANGE_SERVERS == 0
        {
            e.push("You must set the value for the PermissionGroups parameter to ExchangeServers when you set the AuthMechanism parameter to a value of ExternalAuthoritative.".into());
        }
        e
    }
}

/// The server's NetBIOS name as `[System.Environment]::MachineName` gives it (upper case first label).
pub fn machine_name(fqdn: &str) -> String {
    fqdn.split('.').next().unwrap_or(fqdn).to_ascii_uppercase()
}

fn all_ranges() -> Vec<String> {
    // lab (`Get-ReceiveConnector | fl RemoteIPRanges` of the five default connectors): the IPv6 range first
    vec![
        "::-ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff".into(),
        "0.0.0.0-255.255.255.255".into(),
    ]
}

/// The connectors of a fresh Exchange SE server (Mailbox role setup plus Frontend Transport setup), in the order
/// `Get-ReceiveConnector` lists them.
pub fn defaults(fqdn: &str) -> Vec<ReceiveConnector> {
    let m = machine_name(fqdn);
    let bind = |p: u16| vec![format!("[::]:{p}"), format!("0.0.0.0:{p}")];
    let full = auth::TLS
        | auth::INTEGRATED
        | auth::BASIC_AUTH
        | auth::BASIC_AUTH_REQUIRE_TLS
        | auth::EXCHANGE_SERVER;
    let mk = |name: String, role: &str, port: u16, perms: u32, a: u32| {
        let mut c = ReceiveConnector::new(&name, fqdn);
        c.transport_role = role.into();
        c.bindings = bind(port);
        c.remote_ip_ranges = all_ranges();
        c.permission_groups = perms;
        c.auth_mechanism = a;
        c.max_header_size = 262_144;
        c
    };
    // `MailboxRoleComponent`: `new-receiveconnector -Name "Default <server>" -MaxRecipientsPerMessage 5000
    // -MaxInboundConnectionPerSource Unlimited -MaxInboundConnectionPercentagePerSource 100 -SizeEnabled EnabledWithoutValue`;
    // the Frontend setup moves its port 25 binding to 2525.
    let mut default = mk(
        format!("Default {m}"),
        "HubTransport",
        2525,
        perm::EXCHANGE_USERS | perm::EXCHANGE_SERVERS | perm::EXCHANGE_LEGACY_SERVERS,
        full,
    );
    default.bindings = vec!["0.0.0.0:2525".into(), "[::]:2525".into()];
    default.max_recipients_per_message = 5000;
    default.max_inbound_connection_per_source = None;
    default.max_inbound_connection_percentage_per_source = 100;
    default.size_enabled = 2;
    // `-Name "Client Proxy <server>" -PermissionGroups ExchangeUsers,ExchangeServers -EnableAuthGSSAPI $true
    // -MessageRateLimit 5 -MessageRateSource User`.
    let mut proxy = mk(
        format!("Client Proxy {m}"),
        "HubTransport",
        465,
        perm::EXCHANGE_USERS | perm::EXCHANGE_SERVERS,
        full,
    );
    proxy.enable_auth_gssapi = true;
    proxy.message_rate_limit = Some(5);
    proxy.message_rate_source = 2;
    // `FrontendTransportComponent`: `-DomainSecureEnabled $true -ProtocolLoggingLevel Verbose -MaxHeaderSize 256KB`.
    let mut front = mk(
        format!("Default Frontend {m}"),
        "FrontendTransport",
        25,
        perm::ANONYMOUS_USERS | perm::EXCHANGE_SERVERS | perm::EXCHANGE_LEGACY_SERVERS,
        full,
    );
    front.options.insert("DomainSecureEnabled".into(), true);
    front.protocol_logging_verbose = true;
    let mut outbound = mk(
        format!("Outbound Proxy Frontend {m}"),
        "FrontendTransport",
        717,
        perm::EXCHANGE_SERVERS,
        full,
    );
    outbound.options.insert("DomainSecureEnabled".into(), true);
    outbound.protocol_logging_verbose = true;
    outbound.tarpit_interval = 0;
    // `-Name "Client Frontend <server>" -PermissionGroups ExchangeUsers -AuthMechanism Tls,BasicAuthRequireTls,BasicAuth,Integrated
    // -EnableAuthGSSAPI $true -MessageRateLimit 5 -MessageRateSource User`.
    let mut client = mk(
        format!("Client Frontend {m}"),
        "FrontendTransport",
        587,
        perm::EXCHANGE_USERS,
        auth::TLS | auth::INTEGRATED | auth::BASIC_AUTH | auth::BASIC_AUTH_REQUIRE_TLS,
    );
    client.enable_auth_gssapi = true;
    client.message_rate_limit = Some(5);
    client.message_rate_source = 2;
    vec![default, proxy, front, outbound, client]
}

/// The connectors an administrator changed; `None` while the defaults still apply.
pub async fn stored(store: &Store) -> ex_store::Result<Option<Vec<ReceiveConnector>>> {
    Ok(match store.dir_meta(KEY).await? {
        Some(json) => Some(
            serde_json::from_str(&json)
                .map_err(|e| ex_store::Error::Invalid(format!("receive connectors: {e}")))?,
        ),
        None => None,
    })
}

/// Reads the connectors (the defaults when nothing was stored).
pub async fn load(store: &Store, fqdn: &str) -> ex_store::Result<Vec<ReceiveConnector>> {
    Ok(stored(store).await?.unwrap_or_else(|| defaults(fqdn)))
}

/// The connectors, to be changed and given to [`save`].
pub async fn edit(store: &Store, fqdn: &str) -> ex_store::Result<Loaded<Vec<ReceiveConnector>>> {
    Ok(Loaded::new(load(store, fqdn).await?, &defaults(fqdn)))
}

/// Replaces all connectors (a first write; a writer that read them first uses [`save_changes`]).
pub async fn save(store: &Store, connectors: &[ReceiveConnector]) -> ex_store::Result<()> {
    let json =
        serde_json::to_string(connectors).map_err(|e| ex_store::Error::Invalid(e.to_string()))?;
    store.set_dir_meta(KEY, Some(&json)).await
}

/// Stores the changes to the connectors (an empty list stays stored: the defaults do not come back).
pub async fn save_changes(store: &Store, connectors: &Loaded<Vec<ReceiveConnector>>) -> ex_store::Result<()> {
    let shape = Shape::Objects { id: "name", name: Some("name"), item: &Shape::Record(&[]) };
    store.save_dir_meta(KEY, connectors, shape, None).await.map(drop)
}

/// The default connector that serves a listener of ex-smtp: port 25 is the Default Frontend connector, 587 the Client
/// Frontend connector, 465 the Client Proxy connector (the one Exchange gives that port).
pub fn for_listener(all: &[ReceiveConnector], kind: Listener) -> Option<&ReceiveConnector> {
    let prefix = match kind {
        Listener::Relay => "Default Frontend ",
        Listener::Submission => "Client Frontend ",
        Listener::Submissions => "Client Proxy ",
    };
    all.iter().find(|c| {
        c.name.len() >= prefix.len() && c.name[..prefix.len()].eq_ignore_ascii_case(prefix)
    })
}

/// What `SmtpInConnectorMap.Lookup` makes of a connection.
#[derive(Debug, PartialEq)]
pub enum Mapping<'a> {
    /// The connector that serves the connection.
    Connector(&'a ReceiveConnector),
    /// Enabled connectors listen on the port, but none has the remote address in its `RemoteIPRanges`
    /// (No connector mapping, `421 4.3.2 Service not available`).
    NoMatch,
    /// Connectors have a binding on the port but all are disabled: Exchange does not listen there.
    NotListening,
    /// No connector has a binding on the port at all (an administrator removed them).
    Unbound,
}

/// Whether `ip` lies in the `IPRange` `text` (the family must be the same).
pub fn range_contains(text: &str, ip: IpAddr) -> bool {
    range_span(text)
        .is_some_and(|(is6, lo, hi)| is6 == ip.is_ipv6() && (lo..=hi).contains(&v6_of(ip)))
}

/// Of the enabled connectors that have a binding on `port`, the one
/// whose smallest matching `RemoteIPRanges` entry is the smallest wins (`IPRangeRemote.Compare`: the size of the range;
/// the first one on a tie). A binding of exactly the local address is looked up first, then the wildcard binding of the
/// address family; the wildcard only wins with a strictly smaller range. The ranges are matched in the family of the client address (a proxy may hand over an IPv6 client on an IPv4 binding).
pub fn map_connection(
    all: &[ReceiveConnector],
    port: u16,
    local: IpAddr,
    remote: IpAddr,
) -> Mapping<'_> {
    let (local, remote) = (local.to_canonical(), remote.to_canonical());
    let wildcard = if local.is_ipv4() {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    } else {
        IpAddr::V6(Ipv6Addr::UNSPECIFIED)
    };
    let (mut any_binding, mut any_enabled) = (false, false);
    // (connector, size of the best matching range) for the exact and the wildcard binding.
    let mut exact: Option<(&ReceiveConnector, u128)> = None;
    let mut wild: Option<(&ReceiveConnector, u128)> = None;
    for c in all {
        for b in &c.bindings {
            let Ok((ip, p)) = parse_binding(b) else {
                continue;
            };
            if p != port {
                continue;
            }
            any_binding = true;
            any_enabled |= c.enabled;
            if !c.enabled || ip.is_ipv4() != local.is_ipv4() || (ip != local && ip != wildcard) {
                continue;
            }
            let best = c
                .remote_ip_ranges
                .iter()
                .filter_map(|r| range_span(r))
                .filter(|(is6, lo, hi)| {
                    *is6 == remote.is_ipv6() && (*lo..=*hi).contains(&v6_of(remote))
                })
                .map(|(_, lo, hi)| hi - lo)
                .min();
            let Some(size) = best else { continue };
            let slot = if ip == local { &mut exact } else { &mut wild };
            if slot.is_none_or(|(_, s)| size < s) {
                *slot = Some((c, size));
            }
        }
    }
    match (exact, wild) {
        (Some((e, es)), Some((w, ws))) => Mapping::Connector(if ws < es { w } else { e }),
        (Some((c, _)), None) | (None, Some((c, _))) => Mapping::Connector(c),
        (None, None) if !any_binding => Mapping::Unbound,
        (None, None) if any_enabled => Mapping::NoMatch,
        (None, None) => Mapping::NotListening,
    }
}

/// The port Exchange's default connector of a listener binds (Default Frontend 25, Client Frontend 587, Client Proxy 465).
pub fn listener_port(kind: Listener) -> u16 {
    match kind {
        Listener::Relay => 25,
        Listener::Submission => 587,
        Listener::Submissions => 465,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listener {
    Relay,
    Submission,
    Submissions,
}

/// `IPBinding.Parse`: `address:port`, `:port` (any address), `[::1]:25`, `:::717`. Returns the address and port.
pub fn parse_binding(text: &str) -> Result<(IpAddr, u16), String> {
    let mut t = text.trim();
    if t.ends_with(':') {
        t = &t[..t.len() - 1];
    }
    let Some(i) = t.rfind(':') else {
        return Err(format!(
            "The end point \"{t}\" is missing a separator between the IP address and the port."
        ));
    };
    let addr = &t[..i];
    let ip: IpAddr = if addr.is_empty() {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    } else {
        addr.trim_start_matches('[')
            .trim_end_matches(']')
            .parse()
            .map_err(|_| format!("The end point \"{t}\" has an invalid IP address."))?
    };
    let port: i64 = t[i + 1..]
        .parse()
        .map_err(|_| format!("The end point \"{t}\" has an invalid port."))?;
    if !(0..=65535).contains(&port) {
        return Err(format!(
            "The port, {port}, is out of range. The valid range is from 0 to 65535."
        ));
    }
    Ok((ip, port as u16))
}

pub fn show_binding(ip: IpAddr, port: u16) -> String {
    match ip {
        IpAddr::V4(a) => format!("{a}:{port}"),
        IpAddr::V6(a) => format!("[{a}]:{port}"),
    }
}

fn v6_of(ip: IpAddr) -> u128 {
    match ip {
        IpAddr::V4(a) => u128::from(u32::from(a)),
        IpAddr::V6(a) => u128::from(a),
    }
}

/// An `IPRange` as the numbers it covers: `(is IPv6, first, last)`.
pub fn range_span(text: &str) -> Option<(bool, u128, u128)> {
    let (is6, lo, hi, _) = parse_range(text).ok()?;
    Some((is6, lo, hi))
}

/// `IPRange.Parse`: a single address, `lo-hi`, or CIDR `address/length`. Returns the numbers and the display text.
pub fn parse_range(text: &str) -> Result<(bool, u128, u128, String), String> {
    let t = text.trim();
    let format_error = || {
        format!(
            "The input string \"{t}\" isn't formatted correctly. An example of an IP range is \"192.168.1.1-192.168.255.255\" where \"192.168.1.1\" is the starting address of the range and \"192.168.255.255\" is the ending address of the range."
        )
    };
    let addr = |s: &str| -> Result<IpAddr, String> {
        s.trim()
            .parse::<IpAddr>()
            .map_err(|_| format!("The IP address \"{}\" isn't formatted correctly.", s.trim()))
    };
    let show = |a: IpAddr| match a {
        IpAddr::V4(a) => a.to_string(),
        IpAddr::V6(a) => a.to_string(),
    };
    if t.is_empty() {
        return Err(format_error());
    }
    if let Some((l, h)) = t.split_once('-') {
        let (lo, hi) = (addr(l)?, addr(h)?);
        if lo.is_ipv4() != hi.is_ipv4() {
            return Err(
                "The start address and the end address must be of the same address family.".into(),
            );
        }
        let (a, b) = (v6_of(lo), v6_of(hi));
        if a > b {
            return Err(format!(
                "The start address {lo} must be less than or equal to the end address {hi}."
            ));
        }
        let text = if a == b {
            show(lo)
        } else {
            format!("{}-{}", show(lo), show(hi))
        };
        return Ok((lo.is_ipv6(), a, b, text));
    }
    if let Some((l, n)) = t.split_once('/') {
        let ip = addr(l)?;
        let len: u32 = n
            .trim()
            .parse()
            .map_err(|_| format!("The CIDR length \"{}\" isn't valid.", n.trim()))?;
        let bits = if ip.is_ipv4() { 32 } else { 128 };
        if len > bits {
            return Err(format!("The CIDR length \"{len}\" isn't valid."));
        }
        let host = if len == bits {
            0
        } else {
            (1u128 << (bits - len)) - 1
        };
        let lo = v6_of(ip) & !host;
        let hi = lo | host;
        let first: IpAddr = if ip.is_ipv4() {
            IpAddr::V4(Ipv4Addr::from(lo as u32))
        } else {
            IpAddr::V6(Ipv6Addr::from(lo))
        };
        return Ok((ip.is_ipv6(), lo, hi, format!("{}/{len}", show(first))));
    }
    let ip = addr(t)?;
    let v = v6_of(ip);
    Ok((ip.is_ipv6(), v, v, show(ip)))
}

/// `ReceiveConnectorNoMappingConflictCondition`: the id of the connector whose bindings and remote ranges clash.
pub fn conflict<'a>(
    c: &ReceiveConnector,
    others: &'a [ReceiveConnector],
) -> Option<(&'a ReceiveConnector, bool)> {
    let mine: Vec<(IpAddr, u16)> = c
        .bindings
        .iter()
        .filter_map(|b| parse_binding(b).ok())
        .collect();
    let spans: Vec<_> = c
        .remote_ip_ranges
        .iter()
        .filter_map(|r| range_span(r))
        .collect();
    for o in others
        .iter()
        .filter(|o| !o.name.eq_ignore_ascii_case(&c.name))
    {
        let theirs: Vec<(IpAddr, u16)> = o
            .bindings
            .iter()
            .filter_map(|b| parse_binding(b).ok())
            .collect();
        let (mut overlap, mut equal) = (false, false);
        'b: for a in &mine {
            for b in &theirs {
                if a == b {
                    equal = true;
                    overlap = true;
                    break 'b;
                }
                if a.0.is_ipv4() == b.0.is_ipv4()
                    && (a.0.is_unspecified() || b.0.is_unspecified())
                    && a.1 == b.1
                {
                    overlap = true;
                    break 'b;
                }
            }
        }
        if !overlap {
            continue;
        }
        if c.transport_role != o.transport_role {
            return Some((o, true));
        }
        let ospans: Vec<_> = o
            .remote_ip_ranges
            .iter()
            .filter_map(|r| range_span(r))
            .collect();
        let hit = spans.iter().any(|s| {
            ospans.iter().any(|t| {
                let partial = (s.1 > t.1 && s.1 <= t.2 && s.2 > t.2)
                    || (s.1 < t.1 && s.2 >= t.1 && s.2 < t.2);
                s.0 == t.0 && (partial || (equal && s.1 == t.1 && s.2 == t.2))
            })
        });
        if hit {
            return Some((o, false));
        }
    }
    None
}

#[cfg(test)]
mod mapping_tests {
    use super::*;

    fn conn(name: &str, bindings: &[&str], ranges: &[&str]) -> ReceiveConnector {
        let mut c = ReceiveConnector::new(name, "x.test");
        c.bindings = bindings.iter().map(|s| (*s).to_owned()).collect();
        c.remote_ip_ranges = ranges.iter().map(|s| (*s).to_owned()).collect();
        c
    }

    fn pick(all: &[ReceiveConnector], local: &str, remote: &str) -> String {
        match map_connection(all, 25, local.parse().unwrap(), remote.parse().unwrap()) {
            Mapping::Connector(c) => c.name.clone(),
            other => format!("{other:?}"),
        }
    }

    #[test]
    fn the_smallest_range_wins_and_an_exact_binding_wins_a_tie() {
        let all = [
            conn("wide", &["0.0.0.0:25"], &["0.0.0.0-255.255.255.255"]),
            conn("net", &["0.0.0.0:25"], &["10.0.0.0/8"]),
            conn("host", &["0.0.0.0:25"], &["10.1.2.3"]),
            conn("exact", &["192.168.0.5:25"], &["0.0.0.0-255.255.255.255"]),
            conn("other-port", &["0.0.0.0:26"], &["10.1.2.3"]),
        ];
        assert_eq!(pick(&all, "192.168.0.9", "8.8.8.8"), "wide");
        assert_eq!(pick(&all, "192.168.0.9", "10.9.9.9"), "net");
        assert_eq!(pick(&all, "192.168.0.9", "10.1.2.3"), "host");
        // Same range size on the exact and the wildcard binding: the exact one.
        assert_eq!(pick(&all, "192.168.0.5", "8.8.8.8"), "exact");
        // A narrower wildcard range beats the exact binding's wide one.
        assert_eq!(pick(&all, "192.168.0.5", "10.9.9.9"), "net");
        // IPv4-mapped addresses count as IPv4.
        assert_eq!(pick(&all, "::ffff:192.168.0.9", "::ffff:10.1.2.3"), "host");
    }

    #[test]
    fn unmatched_disabled_and_unbound() {
        let mut off = conn("off", &["0.0.0.0:25"], &["0.0.0.0-255.255.255.255"]);
        off.enabled = false;
        let narrow = conn("narrow", &["0.0.0.0:25"], &["10.0.0.0/8"]);
        assert_eq!(pick(&[off.clone()], "1.1.1.1", "8.8.8.8"), "NotListening");
        assert_eq!(pick(&[off, narrow], "1.1.1.1", "8.8.8.8"), "NoMatch");
        assert_eq!(pick(&[], "1.1.1.1", "8.8.8.8"), "Unbound");
    }
}

#[cfg(test)]
mod permission_tests {
    use super::*;

    fn frontend() -> ReceiveConnector {
        defaults("mail.x.test").into_iter().find(|c| c.name.starts_with("Default Frontend ")).unwrap()
    }

    #[test]
    fn group_rights_stay_with_their_principal() {
        // Default Frontend: AnonymousUsers, ExchangeServers, ExchangeLegacyServers. ExchangeServers grants
        // Accept-Any-Recipient, but to the server principals only: anonymous sessions must not relay.
        let c = frontend();
        assert_eq!(c.initial_permissions(), right::ANONYMOUS);
        assert_eq!(c.initial_permissions() & right::SMTP_ACCEPT_ANY_RECIPIENT, 0);
        assert_eq!(c.permissions_for(Principal::ExternallySecuredServers), right::EXTERNALLY_SECURED_SERVERS);
        // The legacy group's deny entry takes the forest and organization headers away.
        assert_eq!(c.permissions_for(Principal::ExchangeLegacyInterop), right::EXCHANGE_LEGACY_SERVERS);
        assert_eq!(c.shown_permission_groups(), c.permission_groups);
    }

    #[test]
    fn an_added_right_relays_and_shows_custom() {
        let mut c = ReceiveConnector::new("Relay", "mail.x.test");
        c.permission_groups = perm::ANONYMOUS_USERS;
        c.acl.push(ConnectorAce { principal: Principal::Anonymous, rights: right::SMTP_ACCEPT_ANY_RECIPIENT, deny: false });
        assert_eq!(c.initial_permissions(), right::ANONYMOUS | right::SMTP_ACCEPT_ANY_RECIPIENT);
        assert_eq!(c.shown_permission_groups(), perm::ANONYMOUS_USERS | perm::CUSTOM);
        // A deny entry wins over the allow.
        c.acl.push(ConnectorAce { principal: Principal::Anonymous, rights: right::SMTP_ACCEPT_ANY_RECIPIENT, deny: true });
        assert_eq!(c.initial_permissions(), right::ANONYMOUS);
        // Changing the groups keeps an added right no group grants.
        c.acl.truncate(1);
        c.acl[0].rights |= right::SMTP_SUBMIT;
        c.strip_group_rights();
        assert_eq!(c.acl[0].rights, right::SMTP_ACCEPT_ANY_RECIPIENT);
    }

    #[test]
    fn external_authoritative_sessions_are_externally_secured_servers() {
        let mut c = ReceiveConnector::new("Relay", "mail.x.test");
        c.auth_mechanism = auth::EXTERNAL_AUTHORITATIVE;
        c.permission_groups = perm::EXCHANGE_SERVERS;
        let p = c.initial_permissions();
        assert_eq!(p, right::EXTERNALLY_SECURED_SERVERS);
        assert_ne!(p & right::SMTP_ACCEPT_ANY_RECIPIENT, 0);
        assert_ne!(p & right::BYPASS_ANTI_SPAM, 0);
    }

    #[test]
    fn stored_connectors_without_an_acl_still_load() {
        let mut v = serde_json::to_value(ReceiveConnector::new("Old", "x.test")).unwrap();
        v.as_object_mut().unwrap().remove("acl");
        let c: ReceiveConnector = serde_json::from_value(v).unwrap();
        assert!(c.acl.is_empty());
    }

    #[test]
    fn principals_parse_by_name_and_sid() {
        assert_eq!(Principal::parse_well_known("NT AUTHORITY\\ANONYMOUS LOGON", "X"), Some(Principal::Anonymous));
        assert_eq!(Principal::parse_well_known("anonymous logon", "X"), Some(Principal::Anonymous));
        assert_eq!(Principal::parse_well_known("S-1-5-7", "X"), Some(Principal::Anonymous));
        assert_eq!(
            Principal::parse_well_known("MS Exchange\\Externally Secured Servers", "X"),
            Some(Principal::ExternallySecuredServers)
        );
        assert_eq!(
            Principal::parse_well_known("S-1-9-1419165041-1139599005-3936102811-1022490595-23", "X"),
            Some(Principal::ExternallySecuredServers)
        );
        assert_eq!(Principal::parse_well_known("CONTOSO\\Exchange Servers", "CONTOSO"), Some(Principal::ExchangeServers));
        assert_eq!(Principal::parse_well_known("alice", "X"), None);
    }
}
