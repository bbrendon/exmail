//! `New-SendConnector`, `Get-SendConnector`, `Set-SendConnector`, `Remove-SendConnector`.
//!

use super::args::Bound;
use super::common::apply_multi;
use super::fmt::{Cell, Obj};
use super::quota::{fmt_timespan, parse_quota, parse_timespan};
use super::{Ctx, Error, Out};
use crate::transport::connector::{
    self, AddressSpace, AuthMechanism, SendConnector, TlsAuthLevel, parse_smart_host,
};
use ex_store::Limit;

const VIEW: &[&str] = &["Identity", "AddressSpaces", "Enabled"];

fn bind_error(param: &str, value: &str, ty: &str, inner: &str) -> Error {
    Error::new(format!(
        "Cannot process argument transformation on parameter '{param}'. Cannot convert value \"{value}\" to type \"{ty}\". Error: \"{inner}\""
    ))
}

fn address_spaces(items: &[String]) -> Result<Vec<AddressSpace>, Error> {
    let mut out: Vec<AddressSpace> = Vec::new();
    for i in items {
        let a = AddressSpace::parse(i).map_err(|e| {
            bind_error(
                "AddressSpaces",
                i,
                "Microsoft.Exchange.Data.AddressSpace",
                &e,
            )
        })?;
        if !out.contains(&a) {
            out.push(a);
        }
    }
    Ok(out)
}

fn smart_hosts(items: &[String]) -> Result<Vec<String>, Error> {
    let mut out: Vec<String> = Vec::new();
    for i in items {
        let h = parse_smart_host(i)
            .map_err(|e| bind_error("SmartHosts", i, "Microsoft.Exchange.Data.SmartHost", &e))?;
        if !out.iter().any(|x| x.eq_ignore_ascii_case(&h)) {
            out.push(h);
        }
    }
    Ok(out)
}

fn current_spaces(c: &SendConnector) -> Vec<String> {
    c.address_spaces.iter().map(AddressSpace::display).collect()
}

/// `-AuthenticationCredential user:password` (the shell has no credential prompt). Without a password the
/// credential is not set, as `AuthenticationCredentialSetter` does.
fn credential(text: &str) -> Result<(String, String), Error> {
    match text.split_once(':') {
        Some((u, p)) if !u.is_empty() && !p.is_empty() => Ok((u.to_owned(), p.to_owned())),
        _ => Err(bind_error(
            "AuthenticationCredential",
            "<hidden>",
            "System.Management.Automation.PSCredential",
            "Use the form user:password.",
        )),
    }
}

/// The parameters the two cmdlets share, applied to the connector. Returns which of the properties the checks of
/// `SendConnectorUtils` ask about were given (`IsModified`).
#[derive(Default)]
struct Modified {
    smart_hosts: bool,
    auth: bool,
    dns: bool,
}

fn apply(c: &mut SendConnector, b: &Bound) -> Result<Modified, Error> {
    let mut m = Modified::default();
    if let Some(mv) = b.multi("AddressSpaces") {
        let items = apply_multi(current_spaces(c), mv);
        c.address_spaces = address_spaces(&items)?;
    }
    if let Some(mv) = b.multi("SmartHosts") {
        let items = apply_multi(c.smart_hosts.clone(), mv);
        c.smart_hosts = smart_hosts(&items)?;
        m.smart_hosts = true;
    }
    if let Some(v) = b.bool("DNSRoutingEnabled") {
        c.dns_routing_enabled = v;
        m.dns = true;
    }
    if let Some(v) = b.str("SmartHostAuthMechanism") {
        c.smart_host_auth = AuthMechanism::parse(v).unwrap_or_default();
        m.auth = true;
    }
    if b.is_null("AuthenticationCredential") {
        c.user = None;
        c.password = None;
    } else if let Some(v) = b.str("AuthenticationCredential") {
        let (u, p) = credential(v)?;
        c.user = Some(u);
        c.password = Some(p);
    }
    if let Some(n) = b.int("Port") {
        if !(0..=65535).contains(&n) {
            return Err(Error::new(format!(
                "Cannot validate argument on parameter 'Port'. The property, ({n}), is out of range. The valid range is from 0 to 65535."
            )));
        }
        c.port = n as u16;
    }
    if let Some(v) = b.bool("RequireTLS") {
        c.require_tls = v;
    }
    if b.is_null("TlsAuthLevel") {
        c.tls_auth_level = None;
    } else if let Some(v) = b.str("TlsAuthLevel") {
        c.tls_auth_level = TlsAuthLevel::parse(v);
    }
    if b.is_null("TlsDomain") {
        c.tls_domain = None;
    } else if let Some(v) = b.str("TlsDomain") {
        let d = v.to_ascii_lowercase();
        if d.contains('*') {
            return Err(bind_error(
                "TlsDomain",
                v,
                "Microsoft.Exchange.Data.SmtpDomainWithSubdomains",
                "The star domain isn't allowed here.",
            ));
        }
        c.tls_domain = Some(d);
    }
    if let Some(v) = b.bool("IgnoreSTARTTLS") {
        c.ignore_starttls = v;
    }
    if let Some(v) = b.bool("Enabled") {
        c.enabled = v;
    }
    if let Some(v) = b.str("MaxMessageSize") {
        c.max_message_size = parse_quota("MaxMessageSize", v)?.0;
    }
    if b.is_null("Fqdn") {
        c.fqdn = None;
    } else if let Some(v) = b.str("Fqdn") {
        c.fqdn = Some(v.to_ascii_lowercase());
    }
    if let Some(v) = b.str("Comment") {
        c.comment = v.to_owned();
    }
    if let Some(v) = b.str("ProtocolLoggingLevel") {
        c.protocol_logging_verbose = v.eq_ignore_ascii_case("Verbose");
    }
    if let Some(v) = b.str("ConnectionInactivityTimeOut") {
        let d = parse_timespan("ConnectionInactivityTimeOut", v)?;
        if !(1..=86400).contains(&d.as_secs()) {
            return Err(Error::new(format!(
                "Cannot bind parameter 'ConnectionInactivityTimeOut' to the target. Exception setting \"ConnectionInactivityTimeOut\": \"The property, ({}), is out of range. The valid range is from 00:00:01 to 1.00:00:00.\"",
                fmt_timespan(d)
            )));
        }
        c.connection_inactivity_timeout = d.as_secs();
    }
    Ok(m)
}

fn check(c: &mut SendConnector, m: &Modified) -> Result<(), Error> {
    // `CheckDNSAndSmartHostParameters`, `CheckDNSAndSmartHostAuthMechanismParameters`.
    if c.dns_routing_enabled {
        if m.smart_hosts && !c.smart_hosts.is_empty() {
            return Err(Error::new(
                "You must not set the DNSRoutingEnabled parameter to $true if smart hosts are used.",
            ));
        }
        if c.smart_host_auth != AuthMechanism::None && m.auth && !m.dns {
            return Err(Error::new(
                "You must set the DNSRoutingEnabled parameter to $false to be able to specify SmartHostAuthMechanism.",
            ));
        }
    }
    // `CheckTLSParameters`.
    if c.require_tls && c.ignore_starttls {
        return Err(Error::new("RequireTLS and IgnoreTLS can't both be set."));
    }
    // `ClearSmartHostsListIfNecessary`, `SetSmartHostAuthMechanismIfNecessary`.
    if c.dns_routing_enabled {
        c.smart_hosts.clear();
        if c.smart_host_auth != AuthMechanism::None {
            c.smart_host_auth = AuthMechanism::None;
            c.user = None;
            c.password = None;
        }
    }
    if let Some(e) = c.validate().first() {
        return Err(Error::new(*e));
    }
    // What this server does not do: it speaks no Kerberos/NTLM and does not validate certificates.
    if c.smart_host_auth == AuthMechanism::ExchangeServer {
        return Err(Error::new(
            "SmartHostAuthMechanism ExchangeServer isn't supported by this server. Use None, BasicAuth, BasicAuthRequireTLS or ExternalAuthoritative.",
        ));
    }
    if matches!(
        c.tls_auth_level,
        Some(TlsAuthLevel::CertificateValidation | TlsAuthLevel::DomainValidation)
    ) {
        return Err(Error::new(
            "TlsAuthLevel CertificateValidation and DomainValidation aren't supported by this server. Use EncryptionOnly.",
        ));
    }
    Ok(())
}

/// `ADObjectId.ObjectGuid` of a connector (stable from its name; the control panel identifies a connector by it).
pub(crate) fn guid(name: &str) -> String {
    crate::rbac_model::name_guid("SendConnector", name)
}

/// `SendConnectorIdParameter`: the connector's name or its object GUID.
fn is_named(c: &SendConnector, ident: &str) -> bool {
    c.name.eq_ignore_ascii_case(ident) || guid(&c.name).eq_ignore_ascii_case(ident)
}

fn object(ctx: &Ctx<'_>, c: &SendConnector) -> Obj {
    let cred = if c.user.is_some() {
        Cell::text("System.Management.Automation.PSCredential")
    } else {
        Cell::Empty
    };
    Obj::new()
        .with("Identity", Cell::text(&c.name))
        .with("Guid", Cell::text(guid(&c.name)))
        .with("WhenChanged", super::remotedomain::time(c.changed, false))
        .with("Name", Cell::text(&c.name))
        .with(
            "AddressSpaces",
            Cell::multi(c.address_spaces.iter().map(AddressSpace::display)),
        )
        .with("DNSRoutingEnabled", Cell::Bool(c.dns_routing_enabled))
        .with("SourceTransportServers", Cell::multi([crate::transport::receive::machine_name(&ctx.env.hostname)]))
        .with("SmartHosts", Cell::multi(c.smart_hosts.iter().cloned()))
        .with(
            "SmartHostAuthMechanism",
            Cell::text(c.smart_host_auth.name()),
        )
        .with("AuthenticationCredential", cred)
        .with("Port", Cell::Int(i64::from(c.port)))
        .with("RequireTLS", Cell::Bool(c.require_tls))
        .with(
            "TlsAuthLevel",
            Cell::opt(c.tls_auth_level.map(TlsAuthLevel::name)),
        )
        .with("TlsDomain", Cell::opt(c.tls_domain.as_deref()))
        .with("IgnoreSTARTTLS", Cell::Bool(c.ignore_starttls))
        .with("Enabled", Cell::Bool(c.enabled))
        .with(
            "MaxMessageSize",
            Cell::text(Limit(c.max_message_size).to_string()),
        )
        .with("Fqdn", Cell::opt(c.fqdn.as_deref()))
        .with("Comment", Cell::text(&c.comment))
        .with(
            "ProtocolLoggingLevel",
            Cell::text(if c.protocol_logging_verbose { "Verbose" } else { "None" }),
        )
        .with(
            "ConnectionInactivityTimeOut",
            Cell::text(fmt_timespan(std::time::Duration::from_secs(
                c.connection_inactivity_timeout,
            ))),
        )
}

fn not_found(ctx: &Ctx<'_>, ident: &str) -> Error {
    Error::new(format!(
        "The operation couldn't be performed because object '{ident}' couldn't be found on '{}'.",
        ctx.env.hostname
    ))
}

fn dn(ctx: &Ctx<'_>, name: &str) -> String {
    let dc: Vec<String> = ctx
        .env
        .default_domain()
        .split('.')
        .map(|l| format!("DC={l}"))
        .collect();
    format!(
        "CN={name},CN=Connections,CN=Exchange Routing Group (DWBGZMFD01QNBJR),CN=Routing Groups,CN=Exchange Administrative Group (FYDIBOHF23SPDLT),CN=Administrative Groups,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}",
        dc.join(",")
    )
}

pub(crate) async fn new_send_connector(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    // `NewSendConnector.InternalValidate`: at most one usage parameter.
    let usage_params = ["Usage", "Internet", "Internal", "Partner", "Custom"]
        .iter()
        .filter(|n| b.has(n))
        .count();
    if usage_params > 1 {
        return Err(Error::new(
            "At most one of the following parameters can be specified: -usage, -internet, -internal, -partner, -custom.",
        ));
    }
    let usage = if b.switch("Internet") {
        "Internet"
    } else if b.switch("Internal") {
        "Internal"
    } else if b.switch("Partner") {
        "Partner"
    } else if b.switch("Custom") {
        "Custom"
    } else {
        b.str("Usage").unwrap_or("")
    };
    let name = b.str("Name").unwrap_or_default().to_owned();
    let mut all = connector::edit(ctx.store).await?;
    if all.iter().any(|c| c.name.eq_ignore_ascii_case(&name)) {
        return Err(Error::new(format!(
            "Active Directory operation failed on {}. The object '{}' already exists.",
            ctx.env.hostname,
            dn(ctx, &name)
        )));
    }
    let mut c = SendConnector::new(&name);
    // `NewSendConnector.PrepareDataObject`: Internal has no size limit; `InternalValidate`: Partner defaults to DNS routing.
    if usage == "Internal" {
        c.max_message_size = None;
    }
    let mut m = apply(&mut c, &b)?;
    // `SmtpSendConnectorConfig.DNSRoutingEnabled`: not set means "no smart hosts".
    if !b.has("DNSRoutingEnabled") {
        if usage == "Partner" {
            c.dns_routing_enabled = true;
            m.dns = true;
        } else {
            c.dns_routing_enabled = c.smart_hosts.is_empty();
        }
    }
    check(&mut c, &m)?;
    c.changed = chrono::Utc::now().timestamp();
    all.push(c.clone());
    connector::save_changes(ctx.store, &all).await?;
    Ok(Out::table(vec![object(ctx, &c)], VIEW))
}

pub(crate) async fn get_send_connector(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let mut all = connector::load(ctx.store).await?;
    // a connector stored before `changed` was stamped
    let installed = ctx.store.server_installed().await?;
    for c in all.iter_mut().filter(|c| c.changed == 0) {
        c.changed = installed;
    }
    let mut out: Vec<&SendConnector> = match b.str("Identity") {
        Some(i) => {
            let found: Vec<&SendConnector> = all
                .iter()
                .filter(|c| is_named(c, i))
                .collect();
            if found.is_empty() {
                return Err(not_found(ctx, i));
            }
            found
        }
        None => all.iter().collect(),
    };
    out.sort_by_key(|c| c.name.to_ascii_lowercase());
    Ok(Out::table(out.into_iter().map(|c| object(ctx, c)).collect(), VIEW))
}

pub(crate) async fn set_send_connector(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = connector::edit(ctx.store).await?;
    let Some(pos) = all.iter().position(|c| is_named(c, &ident)) else {
        return Err(not_found(ctx, &ident));
    };
    let mut c = all[pos].clone();
    // `SetSendConnector.StampChangesOn`: DNSRoutingEnabled starts out as "has no smart hosts".
    c.dns_routing_enabled = c.smart_hosts.is_empty();
    let m = apply(&mut c, &b)?;
    check(&mut c, &m)?;
    c.changed = chrono::Utc::now().timestamp();
    all[pos] = c;
    super::common::mark_replaced(&b, &mut all, &[("AddressSpaces", format!("/{pos}/address_spaces")), ("SmartHosts", format!("/{pos}/smart_hosts"))]);
    connector::save_changes(ctx.store, &all).await?;
    Ok(Out::none())
}

pub(crate) async fn remove_send_connector(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = connector::edit(ctx.store).await?;
    let Some(pos) = all.iter().position(|c| is_named(c, &ident)) else {
        return Err(not_found(ctx, &ident));
    };
    all.remove(pos);
    connector::save_changes(ctx.store, &all).await?;
    Ok(Out::none())
}
