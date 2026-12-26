//! `Get-PopSettings`, `Set-PopSettings`, `Get-ImapSettings`, `Set-ImapSettings` and `Get-CASMailbox`,
//! `Set-CASMailbox` (the POP and IMAP parameters), limited to what `ex-pop` and `ex-imap` act on.
//!
//! The settings live in `crate::popimap`; the services read them for every new connection, so a change is seen without
//! restarting them although the original prints the restart warning.
//!
//! Differences: the object shows what the server acts on (no Kerberos/NTLM: `EnableGSSAPIAndNTLMAuth` is `False`;
//! the bindings are the ports the server listens on); settings the server has no use for are not parameters:
//! `UnencryptedOrTLSBindings`, `SSLBindings`, `InternalConnectionSettings`, `ExternalConnectionSettings`,
//! `X509CertificateName`, `ProxyTargetPort`, `OwaServerUrl`, `MaxCommandSize`, the protocol log settings,
//! `ExtendedProtectionPolicy`, `LiveIdBasicAuthReplacement`, `ShowHiddenFoldersEnabled`. The MIME format, calendar
//! retrieval, exact RFC 822 size and read receipt settings are stored and shown; the services do not use them yet.

use crate::casmailbox::{EwsAccessPolicy, Switches};

use super::args::Bound;
use super::common::{limit, result_size};
use super::fmt::{Cell, Obj};
use super::lookup::{self, Many, Miss, Scope};
use super::quota::{fmt_timespan, parse_timespan};
use super::{Ctx, Error, Out};
use crate::popimap::{
    Both, CALENDAR_OPTIONS, LoginType, MIME_FORMATS, Protocol, ServerSettings, UserSettings,
};
use crate::snapshot::{Snapshot, Target};
use std::time::Duration;

fn server(ctx: &Ctx<'_>) -> String {
    ctx.env
        .hostname
        .split('.')
        .next()
        .unwrap_or(&ctx.env.hostname)
        .to_ascii_uppercase()
}

/// `-Server`: this server by short or full name.
fn check_server(ctx: &Ctx<'_>, b: &Bound) -> Result<(), Error> {
    if let Some(s) = b.str("Server")
        && (!super::server::matches_server(ctx, s) || s.contains(['*', '?']))
    {
        return Err(Error::new(format!(
            "Exchange server \"{s}\" wasn't found. Please make sure you typed the name correctly."
        )));
    }
    Ok(())
}

fn out_of_range(param: &str, shown: &str, min: &str, max: &str) -> Error {
    Error::new(format!(
        "Cannot bind parameter '{param}' to the target. Exception setting \"{param}\": \"The property, ({shown}), is out of range. The valid range is from {min} to {max}.\""
    ))
}

fn ranged_int(b: &Bound, param: &str, min: i64, max: i64) -> Result<Option<i32>, Error> {
    match b.int(param) {
        None => Ok(None),
        Some(n) if (min..=max).contains(&n) => Ok(Some(n as i32)),
        Some(n) => Err(out_of_range(
            param,
            &n.to_string(),
            &min.to_string(),
            &max.to_string(),
        )),
    }
}

fn ranged_span(b: &Bound, param: &str, min: u64, max: u64) -> Result<Option<u64>, Error> {
    let Some(v) = b.str(param) else {
        return Ok(None);
    };
    let d = parse_timespan(param, v)?;
    if d.as_secs() < min || d.as_secs() > max {
        return Err(out_of_range(
            param,
            &fmt_timespan(d),
            &fmt_timespan(Duration::from_secs(min)),
            &fmt_timespan(Duration::from_secs(max)),
        ));
    }
    Ok(Some(d.as_secs()))
}

fn index_of(names: &[&str], v: &str) -> Option<u8> {
    names
        .iter()
        .position(|n| n.eq_ignore_ascii_case(v.trim()))
        .map(|i| i as u8)
}

fn enum_error(param: &str, v: &str, ty: &str, names: &[&str]) -> Error {
    Error::new(format!(
        "Cannot process argument transformation on parameter '{param}'. Cannot convert value \"{v}\" to type \"{ty}\". Error: \"Unable to match identifier name {v} to a valid enumerator name. Specify one of the following enumerator names and try again: {}\"",
        names.join(", ")
    ))
}

// ------------------------------------------------------------------------------------------ the server object

fn object(ctx: &Ctx<'_>, p: Protocol, s: &ServerSettings) -> Obj {
    let host = ctx.env.hostname.to_ascii_lowercase();
    let short = host.split('.').next().unwrap_or(&host).to_owned();
    let name = server(ctx);
    let (tls, ssl, proxy, log, cn) = match p {
        Protocol::Pop => (110, 995, 1995, "Pop3", "POP"),
        Protocol::Imap => (143, 993, 1993, "Imap4", "IMAP"),
    };
    let dc: Vec<String> = ctx
        .env
        .default_domain()
        .split('.')
        .map(|l| format!("DC={l}"))
        .collect();
    let o = Obj::new()
        .with("Name", Cell::text("1"))
        .with("ProtocolName", Cell::text(p.name()));
    let o = match p {
        Protocol::Pop => o.with("MaxCommandSize", Cell::Int(512)).with(
            "MessageRetrievalSortOrder",
            Cell::text(if s.sort_ascending {
                "Ascending"
            } else {
                "Descending"
            }),
        ),
        Protocol::Imap => o
            .with("MaxCommandSize", Cell::Int(10240))
            .with("ShowHiddenFoldersEnabled", Cell::Bool(false)),
    };
    o.with("UnencryptedOrTLSBindings", Cell::multi([format!("[::]:{tls}"), format!("0.0.0.0:{tls}")]))
        .with("SSLBindings", Cell::multi([format!("[::]:{ssl}"), format!("0.0.0.0:{ssl}")]))
        .with("InternalConnectionSettings", Cell::multi([format!("{host}:{ssl}:SSL"), format!("{host}:{tls}:TLS")]))
        .with("ExternalConnectionSettings", Cell::multi(Vec::<String>::new()))
        .with("X509CertificateName", Cell::text(short))
        .with("Banner", Cell::text(s.banner.clone()))
        .with("LoginType", Cell::text(s.login_type.name()))
        .with("AuthenticatedConnectionTimeout", Cell::text(fmt_timespan(Duration::from_secs(s.authenticated_timeout))))
        .with("PreAuthenticatedConnectionTimeout", Cell::text(fmt_timespan(Duration::from_secs(s.preauth_timeout))))
        .with("MaxConnections", Cell::Int(s.max_connections.into()))
        .with("MaxConnectionFromSingleIP", Cell::Int(s.max_connection_from_single_ip.into()))
        .with("MaxConnectionsPerUser", Cell::Int(s.max_connections_per_user.into()))
        .with("MessageRetrievalMimeFormat", Cell::text(MIME_FORMATS[usize::from(s.mime_format)]))
        .with("ProxyTargetPort", Cell::Int(proxy))
        .with("CalendarItemRetrievalOption", Cell::text(CALENDAR_OPTIONS[usize::from(s.calendar_option)]))
        .with("OwaServerUrl", Cell::Empty)
        .with("EnableExactRFC822Size", Cell::Bool(s.enable_exact_rfc822_size))
        .with("LiveIdBasicAuthReplacement", Cell::Bool(false))
        .with("SuppressReadReceipt", Cell::Bool(s.suppress_read_receipt))
        .with("ProtocolLogEnabled", Cell::Bool(false))
        .with("EnforceCertificateErrors", Cell::Bool(false))
        .with("LogFileLocation", Cell::text(format!("C:\\Program Files\\Microsoft\\Exchange Server\\V15\\Logging\\{log}")))
        .with("LogFileRollOverSettings", Cell::text("Hourly"))
        .with("LogPerFileSizeQuota", Cell::text("0 B (0 bytes)"))
        .with("ExtendedProtectionPolicy", Cell::text("None"))
        .with("EnableGSSAPIAndNTLMAuth", Cell::Bool(false))
        .with("Server", Cell::text(name.clone()))
        .with("AdminDisplayName", Cell::Empty)
        .with("ExchangeVersion", Cell::text("0.10 (14.0.100.0)"))
        .with(
            "DistinguishedName",
            Cell::text(format!("CN=1,CN={},CN=Protocols,CN={name},CN=Servers,CN=Exchange Administrative Group (FYDIBOHF23SPDLT),CN=Administrative Groups,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}", p.name(), dc.join(","))),
        )
        .with("Identity", Cell::text(format!("{name}\\1")))
        .with("ObjectCategory", Cell::text(format!("{}/Configuration/Schema/ms-Exch-Protocol-Cfg-{cn}-Server", ctx.env.default_domain())))
        .with("ObjectClass", Cell::multi(["top".to_owned(), "protocolCfg".to_owned(), format!("protocolCfg{cn}"), format!("protocolCfg{cn}Server")]))
        .with("Id", Cell::text(format!("{name}\\1")))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"))
}

pub(crate) async fn get_settings(ctx: &mut Ctx<'_>, b: Bound, p: Protocol) -> Result<Out, Error> {
    check_server(ctx, &b)?;
    let s = ServerSettings::load(ctx.store, p).await;
    Ok(Out::list(vec![object(ctx, p, &s)]))
}

pub(crate) async fn set_settings(ctx: &mut Ctx<'_>, b: Bound, p: Protocol) -> Result<Out, Error> {
    check_server(ctx, &b)?;
    let mut s = ServerSettings::edit(ctx.store, p).await;
    let cur = (*s).clone();
    if let Some(v) = b.str("Banner") {
        let n = v.chars().count();
        if n > 1024 {
            return Err(Error::new(format!(
                "Cannot bind parameter 'Banner' to the target. Exception setting \"Banner\": \"The length of the property is too long. The maximum length is 1024 and the length of the value provided is {n}.\""
            )));
        }
        s.banner = v.to_owned();
    }
    if let Some(v) = b.str("LoginType") {
        s.login_type = LoginType::parse(v).ok_or_else(|| {
            enum_error(
                "LoginType",
                v,
                "Microsoft.Exchange.Data.Directory.SystemConfiguration.LoginOptions",
                &LoginType::NAMES,
            )
        })?;
    }
    if let Some(v) = ranged_span(&b, "AuthenticatedConnectionTimeout", 30, 86400)? {
        s.authenticated_timeout = v;
    }
    if let Some(v) = ranged_span(&b, "PreAuthenticatedConnectionTimeout", 30, 3600)? {
        s.preauth_timeout = v;
    }
    if let Some(v) = ranged_int(&b, "MaxConnections", 1, i32::MAX.into())? {
        s.max_connections = v;
    }
    if let Some(v) = ranged_int(&b, "MaxConnectionFromSingleIP", 1, i32::MAX.into())? {
        s.max_connection_from_single_ip = v;
    }
    if let Some(v) = ranged_int(&b, "MaxConnectionsPerUser", 1, i32::MAX.into())? {
        s.max_connections_per_user = v;
    }
    if let Some(v) = b.str("MessageRetrievalMimeFormat") {
        s.mime_format = index_of(&MIME_FORMATS, v).ok_or_else(|| {
            enum_error(
                "MessageRetrievalMimeFormat",
                v,
                "Microsoft.Exchange.Data.Directory.SystemConfiguration.MimeTextFormat",
                &MIME_FORMATS,
            )
        })?;
    }
    if let Some(v) = b.str("CalendarItemRetrievalOption") {
        s.calendar_option = index_of(&CALENDAR_OPTIONS, v)
            .ok_or_else(|| enum_error("CalendarItemRetrievalOption", v, "Microsoft.Exchange.Data.Directory.SystemConfiguration.CalendarItemRetrievalOptions", &CALENDAR_OPTIONS))?;
    }
    if let Some(v) = b.bool("EnableExactRFC822Size") {
        s.enable_exact_rfc822_size = v;
    }
    if let Some(v) = b.bool("SuppressReadReceipt") {
        s.suppress_read_receipt = v;
    }
    if p == Protocol::Pop
        && let Some(v) = b.str("MessageRetrievalSortOrder")
    {
        s.sort_ascending = match v.trim().to_ascii_lowercase().as_str() {
            "ascending" => true,
            "descending" => false,
            _ => {
                return Err(enum_error(
                    "MessageRetrievalSortOrder",
                    v,
                    "Microsoft.Exchange.Data.SortOrder",
                    &["Ascending", "Descending"],
                ));
            }
        };
    }
    ServerSettings::save(&s, ctx.store, p).await?;
    if *s != cur {
        let (proto, host) = (p.name(), server(ctx));
        ctx.warn(format!("Changes to {proto} settings will only take effect after all Microsoft Exchange {proto} services are restarted on server {host}."));
    }
    Ok(Out::none())
}

// ------------------------------------------------------------------------------------------ CASMailbox

const CAS_VIEW: &[&str] = &[
    "Name",
    "ActiveSyncEnabled",
    "OWAEnabled",
    "PopEnabled",
    "ImapEnabled",
    "MAPIEnabled",
];

fn mailbox_of(ctx: &Ctx<'_>, snap: &Snapshot, ident: &str) -> Result<i64, Error> {
    match lookup::find_one(
        ctx,
        snap,
        ident,
        Scope::Mailbox,
        Miss::Object,
        Many::Entries,
    )? {
        Target::Account(id) => Ok(id),
        _ => Err(lookup::miss_error(ctx, ident, Miss::Object)),
    }
}

fn mime(u: &UserSettings) -> Cell {
    Cell::text(MIME_FORMATS[usize::from(u.messages_retrieval_mime_format.min(6))])
}

fn cas_object(
    ctx: &Ctx<'_>,
    snap: &Snapshot,
    id: i64,
    both: &Both,
    eas: &crate::activesync::UserSettings,
    policy: &(Cell, bool),
    sw: &Switches,
) -> Option<Obj> {
    let a = snap.account(id)?;
    let name = a.name().to_owned();
    let (p, i) = (&both.pop, &both.imap);
    Some(
        Obj::new()
            .with("PrimarySmtpAddress", Cell::text(a.address.clone()))
            .with("DisplayName", Cell::text(a.display_name.clone()))
            .with(
                "ActiveSyncAllowedDeviceIDs",
                Cell::multi(eas.allowed_device_ids.iter().cloned()),
            )
            .with(
                "ActiveSyncBlockedDeviceIDs",
                Cell::multi(eas.blocked_device_ids.iter().cloned()),
            )
            .with("ActiveSyncMailboxPolicy", policy.0.clone())
            .with("ActiveSyncMailboxPolicyIsDefaulted", Cell::Bool(policy.1))
            .with("ActiveSyncDebugLogging", Cell::Bool(eas.debug_logging))
            .with("ActiveSyncEnabled", Cell::Bool(sw.active_sync))
            .with("OWAEnabled", Cell::Bool(sw.owa))
            .with("OWAforDevicesEnabled", Cell::Bool(sw.owa_for_devices))
            .with("ECPEnabled", Cell::Bool(sw.ecp))
            .with("PopEnabled", Cell::Bool(p.enabled))
            .with("PopMessageDeleteEnabled", Cell::Bool(false))
            .with(
                "PopUseProtocolDefaults",
                Cell::Bool(p.use_protocol_defaults),
            )
            .with("PopMessagesRetrievalMimeFormat", mime(p))
            .with(
                "PopEnableExactRFC822Size",
                Cell::Bool(p.enable_exact_rfc822_size),
            )
            .with(
                "PopSuppressReadReceipt",
                Cell::Bool(p.suppress_read_receipt),
            )
            .with(
                "PopForceICalForCalendarRetrievalOption",
                Cell::Bool(p.force_ical_for_calendar_retrieval_option),
            )
            .with("ImapEnabled", Cell::Bool(i.enabled))
            .with(
                "ImapUseProtocolDefaults",
                Cell::Bool(i.use_protocol_defaults),
            )
            .with("ImapMessagesRetrievalMimeFormat", mime(i))
            .with(
                "ImapEnableExactRFC822Size",
                Cell::Bool(i.enable_exact_rfc822_size),
            )
            .with(
                "ImapSuppressReadReceipt",
                Cell::Bool(i.suppress_read_receipt),
            )
            .with(
                "ImapForceICalForCalendarRetrievalOption",
                Cell::Bool(i.force_ical_for_calendar_retrieval_option),
            )
            .with("MAPIEnabled", Cell::Bool(sw.mapi))
            .with("EwsEnabled", nullable(sw.ews_enabled))
            .with("EwsAllowOutlook", nullable(sw.ews_allow_outlook))
            .with("EwsAllowMacOutlook", nullable(sw.ews_allow_mac_outlook))
            .with("EwsAllowEntourage", nullable(sw.ews_allow_entourage))
            .with(
                "EwsApplicationAccessPolicy",
                sw.ews_access_policy
                    .map_or(Cell::Empty, |p| Cell::text(p.name())),
            )
            // The one list, under the name of the policy.
            .with("EwsAllowList", list_of(sw, EwsAccessPolicy::EnforceAllowList))
            .with("EwsBlockList", list_of(sw, EwsAccessPolicy::EnforceBlockList))
            .with("Identity", Cell::text(ctx.env.identity(&name)))
            .with("IsValid", Cell::Bool(true))
            .with("ExchangeVersion", Cell::text("0.20 (15.0.0.0)"))
            .with("Name", Cell::text(name))
            .with("ObjectState", Cell::text("Unchanged")),
    )
}

fn nullable(v: Option<bool>) -> Cell {
    v.map_or(Cell::Empty, Cell::Bool)
}

fn list_of(sw: &Switches, policy: EwsAccessPolicy) -> Cell {
    if sw.ews_access_policy == Some(policy) {
        Cell::multi(sw.ews_exceptions.iter().cloned())
    } else {
        Cell::Empty
    }
}

fn set_ews_lists(sw: &mut Switches, b: &Bound) -> Result<(), Error> {
    let (allow, block) = (b.has("EwsAllowList"), b.has("EwsBlockList"));
    if allow && block {
        return Err(Error::new(
            "The EwsAllowList and EwsBlockList parameters can't both be specified.",
        ));
    }
    let modified = b.has("EwsApplicationAccessPolicy");
    if modified {
        let policy = b.str("EwsApplicationAccessPolicy").and_then(|v| {
            [EwsAccessPolicy::EnforceAllowList, EwsAccessPolicy::EnforceBlockList]
                .into_iter()
                .find(|p| p.name().eq_ignore_ascii_case(v))
        });
        if policy == Some(EwsAccessPolicy::EnforceAllowList) && block {
            return Err(Error::new(
                "EwsBlockList can't be specified  with EwsApplicationAccessPolicy if the latter is set to EnforceAllowList.",
            ));
        }
        if policy == Some(EwsAccessPolicy::EnforceBlockList) && allow {
            return Err(Error::new(
                "The EwsAllowList parameter can't be specified together with the EwsApplicationAccessPolicy parameter if the value of EwsApplicationAccessPolicy is set to EnforceBlockList.",
            ));
        }
        sw.ews_access_policy = policy;
        if !allow && !block {
            sw.ews_exceptions.clear();
        }
    }
    for (name, policy) in [
        ("EwsAllowList", EwsAccessPolicy::EnforceAllowList),
        ("EwsBlockList", EwsAccessPolicy::EnforceBlockList),
    ] {
        if !b.has(name) {
            continue;
        }
        match b.multi(name) {
            Some(m) => {
                sw.ews_exceptions =
                    super::common::apply_multi(std::mem::take(&mut sw.ews_exceptions), m);
            }
            None => sw.ews_exceptions.clear(),
        }
        if !modified {
            sw.ews_access_policy = Some(policy);
        }
    }
    Ok(())
}

pub(crate) async fn get_cas_mailbox(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let ids: Vec<i64> = if let Some(ident) = b.str("Identity") {
        let id = mailbox_of(ctx, &snap, ident)?;
        let mut ts = vec![Target::Account(id)];
        super::mailbox::filter_found(&snap, &b, Scope::Mailbox, &mut ts)?;
        super::mailbox::identity_hit(ctx, &b, &ts)?;
        vec![id]
    } else {
        super::mailbox::select(ctx, &snap, &b, Scope::Mailbox, "Filter")?
            .into_iter()
            .filter_map(|t| {
                if let Target::Account(id) = t {
                    Some(id)
                } else {
                    None
                }
            })
            .collect()
    };
    let ids = limit(ctx, ids, result_size(&b, 1000));
    let mut objs = Vec::new();
    for id in ids {
        let both = UserSettings::load_both(ctx.store, id).await?;
        let eas = crate::activesync::load_user(ctx.store, id).await?;
        let policy = super::mobilepolicy::cas_view(ctx, id).await?;
        let sw = crate::casmailbox::load(ctx.store, id).await?;
        objs.extend(cas_object(ctx, &snap, id, &both, &eas, &policy, &sw));
    }
    Ok(Out::table(objs, CAS_VIEW))
}

pub(crate) async fn set_cas_mailbox(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = mailbox_of(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    let assignment = super::mobilepolicy::resolve_assignment(ctx, &b).await?;
    let mut both = UserSettings::edit_both(ctx.store, id).await?;
    for (p, pre) in [(Protocol::Pop, "Pop"), (Protocol::Imap, "Imap")] {
        let u = both.get_mut(p);
        if let Some(v) = b.bool(&format!("{pre}Enabled")) {
            u.enabled = v;
        }
        if let Some(v) = b.bool(&format!("{pre}UseProtocolDefaults")) {
            u.use_protocol_defaults = v;
        }
        let param = format!("{pre}MessagesRetrievalMimeFormat");
        if let Some(v) = b.str(&param) {
            u.messages_retrieval_mime_format = index_of(&MIME_FORMATS, v).ok_or_else(|| {
                enum_error(
                    &param,
                    v,
                    "Microsoft.Exchange.Data.Directory.SystemConfiguration.MimeTextFormat",
                    &MIME_FORMATS,
                )
            })?;
        }
        if let Some(v) = b.bool(&format!("{pre}EnableExactRFC822Size")) {
            u.enable_exact_rfc822_size = v;
        }
        if let Some(v) = b.bool(&format!("{pre}SuppressReadReceipt")) {
            u.suppress_read_receipt = v;
        }
        if let Some(v) = b.bool(&format!("{pre}ForceICalForCalendarRetrievalOption")) {
            u.force_ical_for_calendar_retrieval_option = v;
        }
    }
    let mut sw = crate::casmailbox::edit(ctx.store, id).await?;
    let before = (*sw).clone();
    let switches: &mut Switches = &mut sw;
    for (name, v) in [
        ("ActiveSyncEnabled", &mut switches.active_sync),
        ("OWAEnabled", &mut switches.owa),
        ("OWAforDevicesEnabled", &mut switches.owa_for_devices),
        ("ECPEnabled", &mut switches.ecp),
        ("MAPIEnabled", &mut switches.mapi),
    ] {
        if let Some(x) = b.bool(name) {
            *v = x;
        }
    }
    for (name, v) in [
        ("EwsEnabled", &mut switches.ews_enabled),
        ("EwsAllowOutlook", &mut switches.ews_allow_outlook),
        ("EwsAllowMacOutlook", &mut switches.ews_allow_mac_outlook),
        ("EwsAllowEntourage", &mut switches.ews_allow_entourage),
    ] {
        if b.has(name) {
            *v = b.bool(name);
        }
    }
    set_ews_lists(&mut sw, &b)?;
    // A list given as a whole (or cleared by a new policy) replaces the stored one.
    let cleared = b.has("EwsApplicationAccessPolicy") && !b.has("EwsAllowList") && !b.has("EwsBlockList");
    if cleared || super::common::is_replaced(&b, "EwsAllowList") || super::common::is_replaced(&b, "EwsBlockList") {
        sw.replaced("/ews_exceptions");
    }
    UserSettings::save_both(ctx.store, id, &both).await?;
    if *sw != before || cleared || b.has("EwsAllowList") || b.has("EwsBlockList") {
        crate::casmailbox::save(ctx.store, id, &sw).await?;
    }
    if let Some(a) = assignment {
        crate::mobilepolicy::assign(ctx.store, id, a.as_ref()).await?;
    }
    if b.has("ActiveSyncAllowedDeviceIDs")
        || b.has("ActiveSyncBlockedDeviceIDs")
        || b.has("ActiveSyncDebugLogging")
    {
        let mut eas = crate::activesync::edit_user(ctx.store, id).await?;
        if let Some(m) = b.multi("ActiveSyncAllowedDeviceIDs") {
            eas.allowed_device_ids =
                super::common::apply_multi(std::mem::take(&mut eas.allowed_device_ids), m);
        }
        if let Some(m) = b.multi("ActiveSyncBlockedDeviceIDs") {
            eas.blocked_device_ids =
                super::common::apply_multi(std::mem::take(&mut eas.blocked_device_ids), m);
        }
        if let Some(v) = b.bool("ActiveSyncDebugLogging") {
            eas.debug_logging = v;
        }
        super::common::mark_replaced(&b, &mut eas, &[("ActiveSyncAllowedDeviceIDs", "/allowed_device_ids".into()), ("ActiveSyncBlockedDeviceIDs", "/blocked_device_ids".into())]);
        crate::activesync::save_user(ctx.store, id, &eas).await?;
    }
    Ok(Out::none())
}
