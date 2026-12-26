//! `New-ReceiveConnector`, `Get-ReceiveConnector`, `Set-ReceiveConnector`, `Remove-ReceiveConnector`.
//!
//! The five connectors of a fresh server are in
//! `transport::receive::defaults`.

use super::args::{Bound, Multi};
use super::common::apply_multi;
use super::fmt::{Cell, Obj};
use super::quota::{fmt_timespan, parse_timespan};
use super::{Ctx, Error, Out};
use crate::transport::receive::{
    self, MESSAGE_RATE_SOURCES, OPTIONS, ReceiveConnector, SIZE_MODES, auth, flags_text, perm,
};
use ex_store::{Limit, format_size};
use std::time::Duration;

/// The default table of `Get-ReceiveConnector`: the `TableControl` of `exchange.format.ps1xml` for
/// `Microsoft.Exchange.Data.Directory.SystemConfiguration.ReceiveConnector` (Identity, Bindings, Enabled).
const VIEW: &[&str] = &["Identity", "Bindings", "Enabled"];

fn bind_error(param: &str, value: &str, ty: &str, inner: &str) -> Error {
    Error::new(format!(
        "Cannot process argument transformation on parameter '{param}'. Cannot convert value \"{value}\" to type \"{ty}\". Error: \"{inner}\""
    ))
}

fn range_error(param: &str, shown: &str, lo: &str, hi: &str) -> Error {
    Error::new(format!(
        "Cannot bind parameter '{param}' to the target. Exception setting \"{param}\": \"The property, ({shown}), is out of range. The valid range is from {lo} to {hi}.\""
    ))
}

/// A number that must lie in `lo..=hi`.
fn ranged(param: &str, n: i64, lo: i64, hi: i64) -> Result<u32, Error> {
    if n < lo || n > hi {
        return Err(range_error(
            param,
            &n.to_string(),
            &lo.to_string(),
            &hi.to_string(),
        ));
    }
    Ok(n as u32)
}

/// `Unlimited<int>`: `-1` is "Unlimited".
fn unlimited(param: &str, n: i64, lo: i64, hi: i64) -> Result<Option<u32>, Error> {
    if n == -1 {
        Ok(None)
    } else {
        ranged(param, n, lo, hi).map(Some)
    }
}

fn size(param: &str, text: &str, lo: u64, hi: u64) -> Result<u64, Error> {
    let l = super::quota::parse_quota(param, text)?;
    match l.0 {
        Some(n) if (lo..=hi).contains(&n) => Ok(n),
        other => Err(range_error(
            param,
            &Limit(other).to_string(),
            &format_size(lo),
            &format_size(hi),
        )),
    }
}

fn span(param: &str, text: &str, lo: u64, hi: u64) -> Result<u64, Error> {
    let d = parse_timespan(param, text)?;
    if d.as_secs() < lo || d.as_secs() > hi {
        return Err(range_error(
            param,
            &fmt_timespan(d),
            &fmt_timespan(Duration::from_secs(lo)),
            &fmt_timespan(Duration::from_secs(hi)),
        ));
    }
    Ok(d.as_secs())
}

fn flags(list: &[String], table: &[(&str, u32)]) -> u32 {
    list.iter()
        .map(|n| {
            table
                .iter()
                .find(|(t, _)| t.eq_ignore_ascii_case(n))
                .map_or(0, |(_, b)| *b)
        })
        .fold(0, |a, b| a | b)
}

fn norm_multi(
    m: &Multi,
    f: impl Fn(&str) -> Result<String, String>,
    param: &str,
    ty: &str,
) -> Result<Multi, Error> {
    let conv = |items: &[String]| -> Result<Vec<String>, Error> {
        items
            .iter()
            .map(|i| f(i).map_err(|e| bind_error(param, i, ty, &e)))
            .collect()
    };
    Ok(Multi {
        replace: m.replace.as_deref().map(conv).transpose()?,
        add: conv(&m.add)?,
        remove: conv(&m.remove)?,
    })
}

fn binding_text(s: &str) -> Result<String, String> {
    receive::parse_binding(s).map(|(ip, port)| receive::show_binding(ip, port))
}

fn range_text(s: &str) -> Result<String, String> {
    receive::parse_range(s).map(|r| r.3)
}

/// `ADObjectId.ObjectGuid` of a connector (stable from its server and name; the control panel identifies a connector by it).
pub(crate) fn guid(c: &ReceiveConnector, fqdn: &str) -> String {
    crate::rbac_model::name_guid("ReceiveConnector", &identity(c, fqdn))
}

pub(crate) fn identity(c: &ReceiveConnector, fqdn: &str) -> String {
    format!("{}\\{}", receive::machine_name(fqdn), c.name)
}

pub(crate) fn dn(ctx: &Ctx<'_>, name: &str) -> String {
    let dc: Vec<String> = ctx
        .env
        .default_domain()
        .split('.')
        .map(|l| format!("DC={l}"))
        .collect();
    format!(
        "CN={name},CN=SMTP Receive Connectors,CN=Protocols,CN={},CN=Servers,CN=Exchange Administrative Group (FYDIBOHF23SPDLT),CN=Administrative Groups,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}",
        receive::machine_name(&ctx.env.hostname),
        dc.join(",")
    )
}

fn not_found(ctx: &Ctx<'_>, ident: &str) -> Error {
    Error::new(format!(
        "The operation couldn't be performed because object '{ident}' couldn't be found on '{}'.",
        ctx.env.hostname
    ))
}

/// `-Server`: this server's name or FQDN.
fn check_server(ctx: &Ctx<'_>, name: &str) -> Result<(), Error> {
    let me = &ctx.env.hostname;
    if name.eq_ignore_ascii_case(me) || name.eq_ignore_ascii_case(&receive::machine_name(me)) {
        return Ok(());
    }
    Err(Error::new(format!(
        "Exchange server '{name}' wasn't found. Please make sure you typed the name correctly."
    )))
}

/// `ReceiveConnectorIdParameter`: `name` or `server\name`; returns the connector's position.
pub(crate) fn find(ctx: &Ctx<'_>, all: &[ReceiveConnector], ident: &str) -> Result<usize, Error> {
    let parts: Vec<&str> = ident.split('\\').collect();
    if parts.len() > 2 || parts.iter().any(|p| p.is_empty()) {
        return Err(Error::new(format!(
            "'{ident}' is not a valid value for the identity."
        )));
    }
    if parts.len() == 2 && check_server(ctx, parts[0]).is_err() {
        return Err(not_found(ctx, ident));
    }
    let name = parts[parts.len() - 1];
    all.iter()
        .position(|c| c.name.eq_ignore_ascii_case(name) || (parts.len() == 1 && guid(c, &ctx.env.hostname).eq_ignore_ascii_case(name)))
        .ok_or_else(|| not_found(ctx, ident))
}

/// What the parameters changed (`IsModified`).
#[derive(Default)]
struct Given {
    bindings: bool,
    ranges: bool,
    perms: bool,
    auth: bool,
    chunking: bool,
    size_enabled: bool,
    percentage: bool,
    role: bool,
    tarpit: bool,
}

fn apply(c: &mut ReceiveConnector, b: &Bound) -> Result<Given, Error> {
    let mut g = Given::default();
    if let Some(m) = b.multi("Bindings") {
        let m = norm_multi(
            m,
            binding_text,
            "Bindings",
            "Microsoft.Exchange.Data.IPBinding",
        )?;
        let v = apply_multi(c.bindings.clone(), &m);
        if v.is_empty() {
            return Err(Error::new(
                "The value of property 'Bindings' can't be empty.",
            ));
        }
        c.bindings = v;
        g.bindings = true;
    }
    if let Some(m) = b.multi("RemoteIPRanges") {
        let m = norm_multi(
            m,
            range_text,
            "RemoteIPRanges",
            "Microsoft.Exchange.Data.IPRange",
        )?;
        let v = apply_multi(c.remote_ip_ranges.clone(), &m);
        if v.is_empty() {
            return Err(Error::new(
                "The value of property 'RemoteIPRanges' can't be empty.",
            ));
        }
        c.remote_ip_ranges = v;
        g.ranges = true;
    }
    if b.has("AuthMechanism") {
        c.auth_mechanism = flags(&b.list("AuthMechanism"), auth::NAMES);
        g.auth = true;
    }
    if b.has("PermissionGroups") {
        c.permission_groups = flags(&b.list("PermissionGroups"), perm::NAMES);
        g.perms = true;
    }
    if b.has("MessageRateSource") {
        let l = b.list("MessageRateSource");
        c.message_rate_source = if l.iter().any(|x| x.eq_ignore_ascii_case("All")) {
            3
        } else {
            flags(&l, MESSAGE_RATE_SOURCES)
        };
    }
    if let Some(v) = b.bool("Enabled") {
        c.enabled = v;
    }
    if let Some(v) = b.str("Comment") {
        if v.chars().count() > 1024 {
            return Err(Error::new(format!(
                "Cannot bind parameter 'Comment' to the target. Exception setting \"Comment\": \"The length of the property is too long. The maximum length is 1024 and the length of the value provided is {}.\"",
                v.chars().count()
            )));
        }
        c.comment = v.to_owned();
    }
    if b.is_null("Banner") {
        c.banner.clear();
    } else if let Some(v) = b.str("Banner") {
        c.banner = v.to_owned();
    }
    if let Some(v) = b.bool("RequireEHLODomain") {
        c.require_ehlo_domain = v;
    }
    if let Some(v) = b.bool("RequireTLS") {
        c.require_tls = v;
    }
    if let Some(v) = b.bool("EnableAuthGSSAPI") {
        c.enable_auth_gssapi = v;
    }
    if let Some(v) = b.bool("LiveCredentialEnabled") {
        c.live_credential_enabled = v;
    }
    if let Some(v) = b.str("ConnectionTimeout") {
        c.connection_timeout = span("ConnectionTimeout", v, 1, 86400)?;
    }
    if let Some(v) = b.str("ConnectionInactivityTimeout") {
        c.connection_inactivity_timeout = span("ConnectionInactivityTimeout", v, 1, 86400)?;
    }
    if let Some(v) = b.str("TarpitInterval") {
        c.tarpit_interval = span("TarpitInterval", v, 0, 600)?;
        g.tarpit = true;
    }
    if let Some(v) = b.str("AuthTarpitInterval") {
        c.auth_tarpit_interval = span("AuthTarpitInterval", v, 0, 600)?;
        g.tarpit = true;
    }
    if let Some(v) = b.str("MaxAcknowledgementDelay") {
        c.max_acknowledgement_delay = span("MaxAcknowledgementDelay", v, 0, 600)?;
    }
    if let Some(v) = b.str("MaxMessageSize") {
        c.max_message_size = size("MaxMessageSize", v, 64 * 1024, 2_147_483_647)?;
    }
    if let Some(v) = b.str("MaxHeaderSize") {
        c.max_header_size = size("MaxHeaderSize", v, 32 * 1024, 2_147_483_647)?;
    }
    if let Some(n) = b.int("MaxRecipientsPerMessage") {
        c.max_recipients_per_message = ranged("MaxRecipientsPerMessage", n, 1, 512_000)?;
    }
    if let Some(n) = b.int("MaxHopCount") {
        c.max_hop_count = ranged("MaxHopCount", n, 1, 500)?;
    }
    if let Some(n) = b.int("MaxLocalHopCount") {
        c.max_local_hop_count = ranged("MaxLocalHopCount", n, 0, 50)?;
    }
    if let Some(n) = b.int("MaxLogonFailures") {
        c.max_logon_failures = ranged("MaxLogonFailures", n, 0, 10)?;
    }
    if let Some(n) = b.int("MaxInboundConnectionPercentagePerSource") {
        c.max_inbound_connection_percentage_per_source =
            ranged("MaxInboundConnectionPercentagePerSource", n, 1, 100)?;
        g.percentage = true;
    }
    if let Some(n) = b.int("MaxProtocolErrors") {
        c.max_protocol_errors = unlimited("MaxProtocolErrors", n, 0, i32::MAX.into())?;
    }
    if let Some(n) = b.int("MaxInboundConnection") {
        c.max_inbound_connection = unlimited("MaxInboundConnection", n, 1, i32::MAX.into())?;
    }
    if let Some(n) = b.int("MaxInboundConnectionPerSource") {
        c.max_inbound_connection_per_source =
            unlimited("MaxInboundConnectionPerSource", n, 1, 10_000)?;
    }
    if let Some(n) = b.int("MessageRateLimit") {
        c.message_rate_limit = unlimited("MessageRateLimit", n, 1, i32::MAX.into())?;
    }
    if let Some(v) = b.str("ProtocolLoggingLevel") {
        c.protocol_logging_verbose = v.eq_ignore_ascii_case("Verbose");
    }
    if let Some(v) = b.str("SizeEnabled") {
        c.size_enabled = SIZE_MODES
            .iter()
            .position(|m| m.eq_ignore_ascii_case(v))
            .unwrap_or(1) as u8;
        g.size_enabled = true;
    }
    if b.is_null("Fqdn") {
        return Err(Error::new(
            "The cmdlet can't determine the fully qualified domain name. Use the FQDN parameter to specify one.",
        ));
    }
    if let Some(v) = b.str("Fqdn") {
        c.fqdn = valid_fqdn("Fqdn", v)?;
    }
    if b.is_null("ServiceDiscoveryFqdn") {
        c.service_discovery_fqdn = None;
    } else if let Some(v) = b.str("ServiceDiscoveryFqdn") {
        c.service_discovery_fqdn = Some(valid_fqdn("ServiceDiscoveryFqdn", v)?);
    }
    if b.is_null("TlsCertificateName") {
        c.tls_certificate_name = None;
    } else if let Some(v) = b.str("TlsCertificateName") {
        c.tls_certificate_name = Some(v.to_owned());
    }
    if let Some(v) = b.str("TransportRole") {
        c.transport_role = v.to_owned();
        g.role = true;
    }
    for (name, _) in OPTIONS {
        if let Some(v) = b.bool(name) {
            c.options.insert((*name).to_owned(), v);
            if *name == "ChunkingEnabled" {
                g.chunking = true;
            }
        }
    }
    Ok(g)
}

/// `Fqdn`: a host name with at least one label, 255 characters at most.
fn valid_fqdn(param: &str, v: &str) -> Result<String, Error> {
    let ok = !v.is_empty()
        && v.len() <= 255
        && v.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && l.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                && !l.starts_with('-')
                && !l.ends_with('-')
        });
    if ok {
        Ok(v.to_ascii_lowercase())
    } else {
        Err(bind_error(
            param,
            v,
            "Microsoft.Exchange.Data.Fqdn",
            &format!("\"{v}\" isn't a valid FQDN."),
        ))
    }
}

/// The checks `NewReceiveConnector.InternalValidate` and `SetReceiveConnector.InternalProcessRecord` do on the object
/// after the parameters were applied, then `ReceiveConnector.ValidateWrite`.
fn check(
    ctx: &mut Ctx<'_>,
    c: &ReceiveConnector,
    g: &Given,
    all: &[ReceiveConnector],
) -> Result<(), Error> {
    if g.perms && c.permission_groups & perm::CUSTOM != 0 {
        return Err(Error::new(
            "You can't use Custom to specify PermissionGroups.",
        ));
    }
    if g.chunking && !c.option("ChunkingEnabled") && c.option("BinaryMimeEnabled") {
        return Err(Error::new(
            "You can't set the ChunkingEnabled parameter to $false if the BinaryMimeEnabled parameter is set to $true.",
        ));
    }
    // This server has no `UseDowngradedExchangeServerAuth`.
    if c.option("SuppressXAnonymousTls") {
        return Err(Error::new(
            "The SuppressXAnonymousTls parameter can't be set to $true on a Receive connector unless UseDowngradedExchangeServerAuth is also set to $true for the Hub Transport server on which the Receive connector is configured.",
        ));
    }
    if g.role
        && !matches!(
            c.transport_role.as_str(),
            "HubTransport" | "FrontendTransport" | "Edge" | "Mailbox"
        )
    {
        return Err(Error::new(
            "TransportRole should be set only to HubTransport or FrontEndTransport or Edge.",
        ));
    }
    if let Some(e) = c.validate().into_iter().next() {
        return Err(Error::new(e));
    }
    if c.option("AdvertiseClientSettings")
        && c.permission_groups & perm::EXCHANGE_USERS != perm::EXCHANGE_USERS
    {
        return Err(Error::new(
            "The AdvertiseClientSettings parameter can't be set to $true on a Receive connector unless ExchangeUsers is added to the list specified in the PermissionGroups parameter.",
        ));
    }
    if let Some((other, role)) = receive::conflict(c, all) {
        let id = identity(other, &ctx.env.hostname);
        return Err(Error::new(if role {
            format!(
                "The values that you specified for the Bindings and RemoteIPRanges parameters conflict with the settings on Receive connector \"{id}\". Receive connectors assigned to different Transport roles on a single server must listen on unique local IP address & port bindings."
            )
        } else {
            format!(
                "The values that you specified for the Bindings and RemoteIPRanges parameters conflict with the settings on Receive connector \"{id}\". A Receive connector must have a unique combination of a local IP address & port bindings and remote IP address ranges. Change at least one of these values."
            )
        }));
    }
    if g.tarpit && (c.tarpit_interval > 15 || c.auth_tarpit_interval > 15) {
        ctx.warn("Setting the TarpitInterval or AuthTarpitInterval property to a value more than a few seconds can cause mailflow issues due to SMTP client timeouts.");
    }
    Ok(())
}

fn object(ctx: &Ctx<'_>, c: &ReceiveConnector) -> Obj {
    let fqdn = &ctx.env.hostname;
    let secs = |n: u64| Cell::text(fmt_timespan(Duration::from_secs(n)));
    let unl = |v: Option<u32>| v.map_or(Cell::text("Unlimited"), |n| Cell::Int(i64::from(n)));
    let rate_source = match c.message_rate_source {
        0 => "None".to_owned(),
        3 => "All".to_owned(),
        n => flags_text(MESSAGE_RATE_SOURCES, n),
    };
    let mut o = Obj::new()
        .with("Identity", Cell::text(identity(c, fqdn)))
        .with("Guid", Cell::text(guid(c, fqdn)))
        .with("WhenChanged", super::remotedomain::time(c.changed, false))
        .with("Name", Cell::text(&c.name))
        .with("Server", Cell::text(receive::machine_name(fqdn)))
        .with("TransportRole", Cell::text(&c.transport_role))
        .with("Bindings", Cell::multi(c.bindings.iter().cloned()))
        .with(
            "RemoteIPRanges",
            Cell::multi(c.remote_ip_ranges.iter().cloned()),
        )
        .with(
            "AuthMechanism",
            Cell::text(flags_text(auth::NAMES, c.auth_mechanism)),
        )
        .with(
            "PermissionGroups",
            Cell::text(flags_text(perm::NAMES, c.shown_permission_groups())),
        )
        .with("Enabled", Cell::Bool(c.enabled))
        .with("Comment", Cell::text(&c.comment))
        .with("Banner", Cell::text(&c.banner))
        .with("Fqdn", Cell::text(&c.fqdn))
        .with(
            "ServiceDiscoveryFqdn",
            Cell::opt(c.service_discovery_fqdn.as_deref()),
        )
        .with(
            "TlsCertificateName",
            Cell::opt(c.tls_certificate_name.as_deref()),
        )
        .with("DefaultDomain", Cell::opt(c.default_domain.as_deref()))
        .with("ConnectionTimeout", secs(c.connection_timeout))
        .with(
            "ConnectionInactivityTimeout",
            secs(c.connection_inactivity_timeout),
        )
        .with("TarpitInterval", secs(c.tarpit_interval))
        .with("AuthTarpitInterval", secs(c.auth_tarpit_interval))
        .with("MaxAcknowledgementDelay", secs(c.max_acknowledgement_delay))
        .with(
            "MaxMessageSize",
            Cell::text(format_size(c.max_message_size)),
        )
        .with("MaxHeaderSize", Cell::text(format_size(c.max_header_size)))
        .with(
            "MaxRecipientsPerMessage",
            Cell::Int(i64::from(c.max_recipients_per_message)),
        )
        .with("MaxHopCount", Cell::Int(i64::from(c.max_hop_count)))
        .with(
            "MaxLocalHopCount",
            Cell::Int(i64::from(c.max_local_hop_count)),
        )
        .with(
            "MaxLogonFailures",
            Cell::Int(i64::from(c.max_logon_failures)),
        )
        .with("MaxProtocolErrors", unl(c.max_protocol_errors))
        .with("MaxInboundConnection", unl(c.max_inbound_connection))
        .with(
            "MaxInboundConnectionPerSource",
            unl(c.max_inbound_connection_per_source),
        )
        .with(
            "MaxInboundConnectionPercentagePerSource",
            Cell::Int(i64::from(c.max_inbound_connection_percentage_per_source)),
        )
        .with("MessageRateLimit", unl(c.message_rate_limit))
        .with("MessageRateSource", Cell::text(rate_source))
        .with(
            "ProtocolLoggingLevel",
            Cell::text(if c.protocol_logging_verbose {
                "Verbose"
            } else {
                "None"
            }),
        )
        .with(
            "SizeEnabled",
            Cell::text(SIZE_MODES[usize::from(c.size_enabled).min(2)]),
        )
        .with("RequireEHLODomain", Cell::Bool(c.require_ehlo_domain))
        .with("RequireTLS", Cell::Bool(c.require_tls))
        .with("EnableAuthGSSAPI", Cell::Bool(c.enable_auth_gssapi))
        .with(
            "LiveCredentialEnabled",
            Cell::Bool(c.live_credential_enabled),
        )
        .with("ExtendedProtectionPolicy", Cell::text("None"));
    for (name, _) in OPTIONS {
        o = o.with(name, Cell::Bool(c.option(name)));
    }
    o
}

pub(crate) async fn new_receive_connector(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let name = b.str("Name").unwrap_or_default().to_owned();
    // `NewReceiveConnector.ValidateName`.
    if name.contains('\\') {
        return Err(Error::new(format!(
            "\"{name}\" isn't a valid value for the \"Name\" parameter. The value must not contain any of the following: {{ '\\' }}."
        )));
    }
    if let Some(s) = b.str("Server") {
        check_server(ctx, s)?;
    }
    let usage: Option<&str> = ["Custom", "Internet", "Internal", "Client", "Partner"]
        .into_iter()
        .find(|n| b.has(n))
        .or_else(|| b.str("Usage"));
    let usage = usage.map(|u| u.to_owned());
    let usage = usage.as_deref();
    // `CheckParameters`.
    match usage {
        Some("Internet") if !b.has("Bindings") => {
            return Err(Error::new(
                "You must specify a value for the Bindings parameter for connectors that are configured for Internet usage.",
            ));
        }
        Some("Internal") if !b.has("RemoteIPRanges") => {
            return Err(Error::new(
                "If you use the Internal switch, or if you set the value of the Usage parameter to Internal, you must also specify a value for the RemoteIPRanges parameter.",
            ));
        }
        Some("Custom") if !b.has("RemoteIPRanges") || !b.has("Bindings") => {
            return Err(Error::new(
                "Provide values for the Bindings and RemoteIPRanges parameters.",
            ));
        }
        _ => {}
    }
    let mut all = receive::edit(ctx.store, &ctx.env.hostname).await?;
    let mut c = ReceiveConnector::new(&name, &ctx.env.hostname);
    // `InitializeDefaults`: the defaults that depend on the usage, applied before the parameters win.
    let (perms, mech) = match usage {
        Some("Custom") | Some("Internet") => (
            if usage == Some("Custom") {
                0
            } else {
                perm::ANONYMOUS_USERS
            },
            auth::TLS,
        ),
        Some("Internal") => (
            perm::EXCHANGE_SERVERS | perm::EXCHANGE_LEGACY_SERVERS,
            auth::TLS | auth::EXCHANGE_SERVER,
        ),
        Some("Client") => (
            perm::EXCHANGE_USERS,
            auth::TLS | auth::INTEGRATED | auth::BASIC_AUTH | auth::BASIC_AUTH_REQUIRE_TLS,
        ),
        Some("Partner") => (perm::PARTNERS, auth::TLS),
        _ => (
            perm::EXCHANGE_USERS | perm::EXCHANGE_SERVERS | perm::EXCHANGE_LEGACY_SERVERS,
            auth::TLS
                | auth::INTEGRATED
                | auth::BASIC_AUTH
                | auth::BASIC_AUTH_REQUIRE_TLS
                | auth::EXCHANGE_SERVER,
        ),
    };
    c.permission_groups = perms;
    c.auth_mechanism = mech;
    if usage == Some("Partner") {
        c.options.insert("DomainSecureEnabled".into(), true);
    }
    if usage == Some("Client") && !b.has("Bindings") {
        c.bindings = vec!["0.0.0.0:587".into()];
    }
    let g = apply(&mut c, &b)?;
    if usage == Some("Internal") {
        // `SetUsageInternalProperties`.
        if !g.size_enabled {
            c.size_enabled = 2;
        }
        if !g.percentage {
            c.max_inbound_connection_percentage_per_source = 100;
        }
    }
    if let Some(d) = b.str("DefaultDomain") {
        match ctx.accepted_names().iter().find(|x| x.eq_ignore_ascii_case(d)) {
            Some(x) => c.default_domain = Some(x.clone()),
            None => {
                return Err(Error::new(format!(
                    "Exchange couldn't find the accepted domain \"{d}\". You must use one of the configured accepted domains. Please make sure you typed the name correctly."
                )));
            }
        }
    }
    check(ctx, &c, &g, &all)?;
    if all.iter().any(|x| x.name.eq_ignore_ascii_case(&name)) {
        return Err(Error::new(format!(
            "Active Directory operation failed on {}. The object '{}' already exists.",
            ctx.env.hostname,
            dn(ctx, &name)
        )));
    }
    c.changed = chrono::Utc::now().timestamp();
    all.push(c.clone());
    receive::save_changes(ctx.store, &all).await?;
    Ok(Out::table(vec![object(ctx, &c)], VIEW))
}

pub(crate) async fn get_receive_connector(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    if let Some(s) = b.str("Server") {
        check_server(ctx, s)?;
    }
    let mut all = receive::load(ctx.store, &ctx.env.hostname).await?;
    // the default connectors, which nothing stamped
    let installed = ctx.store.server_installed().await?;
    for c in all.iter_mut().filter(|c| c.changed == 0) {
        c.changed = installed;
    }
    let out: Vec<&ReceiveConnector> = match b.str("Identity") {
        Some(i) => vec![&all[find(ctx, &all, i)?]],
        None => all.iter().collect(),
    };
    Ok(Out::table(
        out.into_iter().map(|c| object(ctx, c)).collect(),
        VIEW,
    ))
}

pub(crate) async fn set_receive_connector(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = receive::edit(ctx.store, &ctx.env.hostname).await?;
    let pos = find(ctx, &all, &ident)?;
    let mut c = all[pos].clone();
    let g = apply(&mut c, &b)?;
    if b.has("DefaultDomain") {
        match b.str("DefaultDomain") {
            None => c.default_domain = None,
            Some(d) => match ctx.accepted_names().iter().find(|x| x.eq_ignore_ascii_case(d)) {
                Some(x) => c.default_domain = Some(x.clone()),
                None => {
                    return Err(Error::new(format!(
                        "Exchange couldn't find the accepted domain \"{d}\". You must use one of the configured accepted domains. Please make sure you typed the name correctly."
                    )));
                }
            },
        }
    }
    let others: Vec<ReceiveConnector> = all
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != pos)
        .map(|(_, x)| x.clone())
        .collect();
    check(ctx, &c, &g, &others)?;
    if g.perms {
        c.strip_group_rights();
    }
    c.changed = chrono::Utc::now().timestamp();
    all[pos] = c;
    super::common::mark_replaced(&b, &mut all, &[("Bindings", format!("/{pos}/bindings")), ("RemoteIPRanges", format!("/{pos}/remote_ip_ranges"))]);
    receive::save_changes(ctx.store, &all).await?;
    Ok(Out::none())
}

pub(crate) async fn remove_receive_connector(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = receive::edit(ctx.store, &ctx.env.hostname).await?;
    let pos = find(ctx, &all, &ident)?;
    all.remove(pos);
    receive::save_changes(ctx.store, &all).await?;
    Ok(Out::none())
}
