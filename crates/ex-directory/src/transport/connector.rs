//! Send Connectors: configuration (`SmtpSendConnectorConfig`) and the choice of the connector for a recipient domain.
//!

use ex_store::{Loaded, Shape};
use ex_store::Store;
use serde::{Deserialize, Serialize};

/// `dir_meta` key under which the connectors are stored (a JSON array). Exchange keeps them as objects in the
/// Configuration partition of Active Directory; this store is the directory of exmail.
const KEY: &str = "send_connectors";

/// `SmtpSendConnectorConfig.AuthMechanisms` (a flag set in Exchange, but the tasks refuse more than one value:
/// `SendConnectorAuthMechanismSetToMultipleValueException`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AuthMechanism {
    #[default]
    None,
    BasicAuth,
    BasicAuthRequireTLS,
    ExchangeServer,
    ExternalAuthoritative,
}

impl AuthMechanism {
    pub const NAMES: &'static [&'static str] = &[
        "None",
        "BasicAuth",
        "BasicAuthRequireTLS",
        "ExchangeServer",
        "ExternalAuthoritative",
    ];

    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize]
    }

    pub fn parse(s: &str) -> Option<AuthMechanism> {
        [
            Self::None,
            Self::BasicAuth,
            Self::BasicAuthRequireTLS,
            Self::ExchangeServer,
            Self::ExternalAuthoritative,
        ]
        .into_iter()
        .find(|m| m.name().eq_ignore_ascii_case(s))
    }

    pub fn is_basic(self) -> bool {
        matches!(
            self,
            AuthMechanism::BasicAuth | AuthMechanism::BasicAuthRequireTLS
        )
    }
}

/// `Microsoft.Exchange.Data.TlsAuthLevel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TlsAuthLevel {
    EncryptionOnly,
    CertificateValidation,
    DomainValidation,
}

impl TlsAuthLevel {
    pub const NAMES: &'static [&'static str] = &[
        "EncryptionOnly",
        "CertificateValidation",
        "DomainValidation",
    ];

    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize]
    }

    pub fn parse(s: &str) -> Option<TlsAuthLevel> {
        [
            Self::EncryptionOnly,
            Self::CertificateValidation,
            Self::DomainValidation,
        ]
        .into_iter()
        .find(|m| m.name().eq_ignore_ascii_case(s))
    }
}

/// `Microsoft.Exchange.Data.AddressSpace` of type `smtp`: `smtp:*.contoso.com;5`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressSpace {
    /// `*`, `contoso.com` or `*.contoso.com` (lower case).
    pub domain: String,
    pub cost: u32,
}

/// The inner message of a value that does not parse.
pub type ParseError = String;

fn valid_domain(d: &str) -> bool {
    !d.is_empty()
        && d.len() <= 255
        && d.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && l.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                && !l.starts_with('-')
                && !l.ends_with('-')
        })
}

impl AddressSpace {
    /// `AddressSpace.Parse`: `[type:]domain[;cost]`; the cost is 1 to 100 (default 1).
    pub fn parse(text: &str) -> Result<AddressSpace, ParseError> {
        let colon = text.find(':').filter(|i| *i > 0);
        let start = colon.map_or(0, |i| i + 1);
        let kind = colon.map_or("smtp", |i| &text[..i]);
        let (domain, cost) = match text.rfind(';').filter(|s| *s >= start) {
            Some(s) => {
                let tail = &text[s + 1..];
                let cost = if tail.is_empty() {
                    1
                } else {
                    tail.parse::<i64>()
                        .map_err(|_| format!("Cost value \"{tail}\" is not a valid number."))?
                };
                (&text[start..s], cost)
            }
            None => (&text[start..], 1),
        };
        if !(1..=100).contains(&cost) {
            return Err("Cost value must be from 1 through 100.".into());
        }
        if !kind.eq_ignore_ascii_case("smtp") {
            return Err(format!(
                "The address space type \"{kind}\" is not supported; only SMTP address spaces can be routed by this server."
            ));
        }
        let d = domain.trim().to_ascii_lowercase();
        if !(d == "*" || valid_domain(d.strip_prefix("*.").unwrap_or(&d))) {
            return Err(format!("\"{domain}\" isn't a valid SMTP domain."));
        }
        Ok(AddressSpace {
            domain: d,
            cost: cost as u32,
        })
    }

    /// `smtp:contoso.com;1`
    pub fn display(&self) -> String {
        format!("smtp:{};{}", self.domain, self.cost)
    }

    fn includes_subdomains(&self) -> bool {
        self.domain.starts_with('*')
    }

    /// The domain without the star (`contoso.com`); empty for `*`.
    fn name(&self) -> &str {
        if self.domain == "*" {
            ""
        } else {
            self.domain.strip_prefix("*.").unwrap_or(&self.domain)
        }
    }
}

/// `SmartHost.Parse`: an IP address (shown as `[1.2.3.4]`) or a host name.
pub fn parse_smart_host(text: &str) -> Result<String, ParseError> {
    let t = text.trim();
    let inner = t
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .unwrap_or(t);
    if let Ok(ip) = inner.parse::<std::net::IpAddr>() {
        if ip.is_unspecified() && ip.is_ipv4() {
            return Err("You can't use [0.0.0.0] as the smart host IP address.".into());
        }
        return Ok(format!("[{ip}]"));
    }
    if valid_domain(t) {
        Ok(t.to_owned())
    } else {
        Err(format!(
            "\"{text}\" is not a valid IP address or host name."
        ))
    }
}

/// A Send Connector (`SmtpSendConnectorConfig`), with the properties exmail honours.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SendConnector {
    pub name: String,
    pub address_spaces: Vec<AddressSpace>,
    /// `SmartHosts`, as shown (`[1.2.3.4]`, `relay.contoso.com`).
    pub smart_hosts: Vec<String>,
    pub dns_routing_enabled: bool,
    pub smart_host_auth: AuthMechanism,
    /// `AuthenticationCredential`: Exchange keeps the user name and password with the connector object.
    pub user: Option<String>,
    pub password: Option<String>,
    pub port: u16,
    pub require_tls: bool,
    pub tls_auth_level: Option<TlsAuthLevel>,
    pub tls_domain: Option<String>,
    pub ignore_starttls: bool,
    pub enabled: bool,
    /// `MaxMessageSize` in bytes; `None`: unlimited.
    pub max_message_size: Option<u64>,
    pub fqdn: Option<String>,
    pub comment: String,
    /// `ConnectionInactivityTimeOut` in seconds.
    pub connection_inactivity_timeout: u64,
    /// `ProtocolLoggingLevel` (`SmtpSendConnectorConfigSchema`, default `None`): true is `Verbose`, the SMTP send protocol
    /// log gets a row for every protocol event of the connector's sessions. Connectors stored before it existed have none.
    #[serde(default)]
    pub protocol_logging_verbose: bool,
    /// `ADObject.WhenChanged` (Unix seconds), stamped by New/Set-SendConnector; 0 for a connector stored before it existed.
    #[serde(default)]
    pub changed: i64,
}

impl SendConnector {
    /// The defaults of `SmtpSendConnectorConfigSchema` (`Enabled` true, `Port` 25, `ConnectionInactivityTimeout` 10
    /// minutes) and `NewSendConnector` (`MaxMessageSize` 35 MB).
    pub fn new(name: &str) -> SendConnector {
        SendConnector {
            name: name.to_owned(),
            address_spaces: Vec::new(),
            smart_hosts: Vec::new(),
            dns_routing_enabled: true,
            smart_host_auth: AuthMechanism::None,
            user: None,
            password: None,
            port: 25,
            require_tls: false,
            tls_auth_level: None,
            tls_domain: None,
            ignore_starttls: false,
            enabled: true,
            max_message_size: Some(35 * 1024 * 1024),
            fqdn: None,
            comment: String::new(),
            connection_inactivity_timeout: 600,
            protocol_logging_verbose: false,
            changed: 0,
        }
    }

    /// `SmartHostsString`: the smart hosts joined with `;`. This is the next hop domain of the connector's queue
    /// (`ConnectorDeliveryHop`: `nextHopDomain = smtpSendConnectorConfig.SmartHostsString`).
    pub fn smart_hosts_string(&self) -> String {
        self.smart_hosts.join(";")
    }

    /// `ValidateWrite` of `SmtpSendConnectorConfig`: the descriptions of the errors, in Exchange's order.
    pub fn validate(&self) -> Vec<&'static str> {
        let mut e = Vec::new();
        if self.address_spaces.is_empty() {
            e.push("Did you forget the address space? Please identify the domains to which this Send connector routes mail. Click Add, and then type the domain name. You can identify a specific domain, such as contoso.com, or you can include all domains in the specified address space.");
        }
        if !self.dns_routing_enabled && self.smart_hosts.is_empty() {
            e.push("You must specify a smart host if you are not using DNS to route mails.");
        }
        if self.smart_host_auth.is_basic() && self.user.is_none() {
            e.push("Credentials must be provided if the authentication mechanism is set to Basic Authentication or Basic Authentication over TLS.");
        }
        if self.tls_auth_level.is_some() && !self.require_tls {
            e.push("The TLSAuthLevel parameter can't be set if the RequireTLS parameter is set to $false.");
        }
        if self.tls_domain.is_some() {
            if self.tls_auth_level != Some(TlsAuthLevel::DomainValidation) {
                e.push("The TLSDomain parameter can only be set if the TLSAuthLevel parameter is set to DomainValidation.");
            }
        } else if !self.dns_routing_enabled
            && self.tls_auth_level == Some(TlsAuthLevel::DomainValidation)
        {
            e.push("The TLSAuthLevel parameter can't be set to DomainValidation on a smarthost Send connector without specifying a valid TLS domain in the TLSDomain parameter.");
        }
        e
    }

    /// `ConnectorRoutingDestination.MaxMessageSize` (`AbsoluteMaxMessageSize`).
    fn max_size(&self) -> u64 {
        self.max_message_size.unwrap_or(u64::MAX)
    }
}

/// Reads the connectors.
pub async fn load(store: &Store) -> ex_store::Result<Vec<SendConnector>> {
    Ok(match store.dir_meta(KEY).await? {
        Some(json) => serde_json::from_str(&json)
            .map_err(|e| ex_store::Error::Invalid(format!("send connectors: {e}")))?,
        None => Vec::new(),
    })
}

/// The connectors, to be changed and given to [`save`].
pub async fn edit(store: &Store) -> ex_store::Result<Loaded<Vec<SendConnector>>> {
    Ok(Loaded::read(load(store).await?))
}

/// Replaces all connectors (a first write; a writer that read them first uses [`save_changes`]).
pub async fn save(store: &Store, connectors: &[SendConnector]) -> ex_store::Result<()> {
    let json =
        serde_json::to_string(connectors).map_err(|e| ex_store::Error::Invalid(e.to_string()))?;
    store.set_dir_meta(KEY, (!connectors.is_empty()).then_some(json.as_str())).await
}

/// Stores the changes to the connectors.
pub async fn save_changes(store: &Store, connectors: &Loaded<Vec<SendConnector>>) -> ex_store::Result<()> {
    let shape = Shape::Objects { id: "name", name: Some("name"), item: &Shape::Record(&[]) };
    store.save_dir_meta(KEY, connectors, shape, Some(&Vec::new())).await.map(drop)
}

/// The outcome of the connector search (`ConnectorMatchResult`).
#[derive(Debug, Clone, PartialEq)]
pub enum Route<'a> {
    /// The connector and the address space that matched.
    Connector(&'a SendConnector, &'a AddressSpace),
    /// No enabled connector has an address space for the domain (`NoAddressMatch`): the message goes to the
    /// Unreachable queue (`UnreachableNextHop.NoMatchingConnector`).
    NoMatch,
    /// Connectors match but all have a smaller `MaxMessageSize` (`MaxMessageSizeExceeded`): the message is not
    /// deliverable (`NdrNextHop.MessageTooLargeForRoute`).
    TooLarge,
    /// The domain is not a valid SMTP domain (`InvalidSmtpAddress`).
    Invalid,
}

/// The most specific address space wins: the domain itself,
/// then its parent domains one label at a time (only `*.parent` address spaces match those), then `*`. Within one
/// address space the lowest cost wins, then the connector name (`ConnectorWithCost.CompareTo`); a connector whose
/// `MaxMessageSize` is smaller than the message is skipped. Disabled connectors take no part in routing.
pub fn find_best_connector<'a>(
    connectors: &'a [SendConnector],
    domain: &str,
    message_size: u64,
) -> Route<'a> {
    let address = domain.trim_end_matches('.').to_ascii_lowercase();
    if !valid_domain(&address) {
        return Route::Invalid;
    }
    let spaces = || {
        connectors
            .iter()
            .filter(|c| c.enabled)
            .flat_map(|c| c.address_spaces.iter().map(move |a| (c, a)))
    };
    let mut result = Route::NoMatch;
    // The domain, then the part after each dot.
    let mut candidates: Vec<&str> = vec![address.as_str()];
    candidates.extend(address.match_indices('.').map(|(i, _)| &address[i + 1..]));
    for cand in candidates {
        let node: Vec<_> = spaces()
            .filter(|(_, a)| a.domain != "*" && a.name() == cand)
            .collect();
        // `SmtpIndexNode.GetCorrectNode`: for the domain itself an address space without subdomains is the
        // exact one and is preferred; a name below the domain can only use `*.domain`.
        let chosen: Vec<_> = if cand == address {
            let exact: Vec<_> = node
                .iter()
                .copied()
                .filter(|(_, a)| !a.includes_subdomains())
                .collect();
            if exact.is_empty() { node } else { exact }
        } else {
            node.into_iter()
                .filter(|(_, a)| a.includes_subdomains())
                .collect()
        };
        match pick(chosen, message_size) {
            Picked::Found(c, a) => return Route::Connector(c, a),
            Picked::TooLarge => result = Route::TooLarge,
            Picked::None => {}
        }
    }
    match pick(
        spaces().filter(|(_, a)| a.domain == "*").collect(),
        message_size,
    ) {
        Picked::Found(c, a) => Route::Connector(c, a),
        Picked::TooLarge => Route::TooLarge,
        Picked::None => result,
    }
}

/// The delivery queue a message waits in: `NextHopSolutionKey` (delivery type, next hop domain, connector).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueKey {
    /// `DeliveryType`: `DnsConnectorDelivery`, `SmartHostConnectorDelivery` or `Unreachable`.
    pub delivery_type: String,
    /// `NextHopDomain`.
    pub next_hop: String,
    pub connector: Option<String>,
}

/// The name of the queue of messages no connector routes (`QueueIdentity`, `DataStrings.UnreachableQueueNextHopDomain`).
pub const UNREACHABLE_NEXT_HOP: &str = "Unreachable Domain";

pub fn queue_key(route: &Route<'_>, domain: &str) -> QueueKey {
    match route {
        Route::Connector(c, _) if c.dns_routing_enabled => QueueKey {
            delivery_type: "DnsConnectorDelivery".into(),
            next_hop: domain.to_ascii_lowercase(),
            connector: Some(c.name.clone()),
        },
        Route::Connector(c, _) => QueueKey {
            delivery_type: "SmartHostConnectorDelivery".into(),
            next_hop: c.smart_hosts_string(),
            connector: Some(c.name.clone()),
        },
        _ => QueueKey {
            delivery_type: "Unreachable".into(),
            next_hop: UNREACHABLE_NEXT_HOP.into(),
            connector: None,
        },
    }
}

enum Picked<'a> {
    Found(&'a SendConnector, &'a AddressSpace),
    TooLarge,
    None,
}

fn pick<'a>(mut list: Vec<(&'a SendConnector, &'a AddressSpace)>, size: u64) -> Picked<'a> {
    if list.is_empty() {
        return Picked::None;
    }
    list.sort_by(|(c1, a1), (c2, a2)| {
        a1.cost.cmp(&a2.cost).then_with(|| {
            c1.name
                .to_ascii_lowercase()
                .cmp(&c2.name.to_ascii_lowercase())
        })
    });
    match list.into_iter().find(|(c, _)| size <= c.max_size()) {
        Some((c, a)) => Picked::Found(c, a),
        None => Picked::TooLarge,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(name: &str, spaces: &[&str], max: Option<u64>) -> SendConnector {
        let mut c = SendConnector::new(name);
        c.address_spaces = spaces
            .iter()
            .map(|s| AddressSpace::parse(s).unwrap())
            .collect();
        c.max_message_size = max;
        c
    }

    #[test]
    fn stored_connectors_without_protocol_logging_still_load() {
        // Connectors saved before `ProtocolLoggingLevel` existed have no such key; they load with `None`.
        let mut json = serde_json::to_value(conn("Old", &["*"], None)).unwrap();
        assert_eq!(json["protocol_logging_verbose"], false);
        json.as_object_mut().unwrap().remove("protocol_logging_verbose");
        let c: SendConnector = serde_json::from_value(json).unwrap();
        assert!(!c.protocol_logging_verbose);
    }

    fn name_of<'a>(r: &Route<'a>) -> &'a str {
        match r {
            Route::Connector(c, _) => &c.name,
            _ => "-",
        }
    }

    #[test]
    fn address_space_syntax() {
        assert_eq!(
            AddressSpace::parse("*").unwrap(),
            AddressSpace {
                domain: "*".into(),
                cost: 1
            }
        );
        assert_eq!(
            AddressSpace::parse("smtp:*.Contoso.com;5")
                .unwrap()
                .display(),
            "smtp:*.contoso.com;5"
        );
        assert_eq!(AddressSpace::parse("contoso.com;").unwrap().cost, 1);
        assert!(
            AddressSpace::parse("contoso.com;0")
                .unwrap_err()
                .contains("from 1 through 100")
        );
        assert!(
            AddressSpace::parse("contoso.com;x")
                .unwrap_err()
                .contains("not a valid number")
        );
        assert!(
            AddressSpace::parse("bad domain")
                .unwrap_err()
                .contains("isn't a valid SMTP domain")
        );
        assert!(AddressSpace::parse("x400:c=us").is_err());
    }

    #[test]
    fn smart_host_syntax() {
        assert_eq!(parse_smart_host("10.0.0.5").unwrap(), "[10.0.0.5]");
        assert_eq!(parse_smart_host("[10.0.0.5]").unwrap(), "[10.0.0.5]");
        assert_eq!(
            parse_smart_host("relay.contoso.com").unwrap(),
            "relay.contoso.com"
        );
        assert!(
            parse_smart_host("[0.0.0.0]")
                .unwrap_err()
                .contains("0.0.0.0")
        );
        assert!(
            parse_smart_host("a b")
                .unwrap_err()
                .contains("not a valid IP address or host name")
        );
    }

    #[test]
    fn most_specific_address_space_then_lowest_cost() {
        let all = conn("All", &["*"], None);
        let sub = conn("Sub", &["*.example.com"], None);
        let exact = conn("Exact", &["mail.example.com"], None);
        let cheap = conn("Cheap", &["*.example.com;1"], None);
        let dear = conn("Dear", &["*.example.com;9"], None);
        let v = vec![all.clone(), sub, exact.clone()];
        assert_eq!(
            name_of(&find_best_connector(&v, "mail.example.com", 1)),
            "Exact"
        );
        assert_eq!(
            name_of(&find_best_connector(&v, "other.example.com", 1)),
            "Sub"
        );
        assert_eq!(
            name_of(&find_best_connector(&v, "example.com", 1)),
            "Sub",
            "*.example.com includes example.com"
        );
        assert_eq!(name_of(&find_best_connector(&v, "gmail.com", 1)), "All");
        // an address space without star does not match subdomains
        let v = vec![all, exact];
        assert_eq!(
            name_of(&find_best_connector(&v, "x.mail.example.com", 1)),
            "All"
        );
        // cost, then name
        let v = vec![dear, cheap];
        assert_eq!(
            name_of(&find_best_connector(&v, "a.example.com", 1)),
            "Cheap"
        );
        let (a, b) = (conn("B", &["*;3"], None), conn("A", &["*;3"], None));
        assert_eq!(name_of(&find_best_connector(&[a, b], "x.org", 1)), "A");
    }

    #[test]
    fn disabled_connectors_and_sizes() {
        let mut off = conn("Off", &["*"], None);
        off.enabled = false;
        assert_eq!(
            find_best_connector(std::slice::from_ref(&off), "x.org", 1),
            Route::NoMatch
        );
        let small = conn("Small", &["*"], Some(1000));
        assert_eq!(
            find_best_connector(std::slice::from_ref(&small), "x.org", 2000),
            Route::TooLarge
        );
        let big = conn("Big", &["*;5"], None);
        assert_eq!(
            name_of(&find_best_connector(&[small, big], "x.org", 2000)),
            "Big",
            "a connector that is too small is skipped"
        );
        assert_eq!(find_best_connector(&[], "x.org", 1), Route::NoMatch);
        assert_eq!(
            find_best_connector(&[off], "not a domain", 1),
            Route::Invalid
        );
    }
}
