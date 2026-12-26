//! `Get-ExchangeServer` and `Get-SecurityPrincipal`.
//!
//! exmail is one server and has no SIDs, wellknown principals or computer accounts: those are not listed.

use super::args::{Bound, EnumDef};
use super::fmt::{Cell, Obj};
use super::remotedomain::name_matches;
use super::{Ctx, Error, Out};
use crate::snapshot::Target;
use crate::transport::receive::machine_name;

pub static SECURITY_PRINCIPAL_TYPE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.Management.SecurityPrincipalType",
    names: &["None", "User", "Group", "Computer", "WellknownSecurityPrincipal", "UniversalSecurityGroup", "GlobalSecurityGroup"],
};

const SERVER_TABLE: &[&str] = &["Name", "Site", "ServerRole", "Edition", "AdminDisplayVersion"];
const PRINCIPAL_TABLE: &[&str] = &["Name", "UserFriendlyName", "RecipientTypeDetails", "SID"];

fn dc_parts(ctx: &Ctx<'_>) -> String {
    ctx.env.default_domain().split('.').map(|l| format!("DC={l}")).collect::<Vec<_>>().join(",")
}

fn server_obj(ctx: &Ctx<'_>) -> Obj {
    let fqdn = ctx.env.hostname.clone();
    let name = machine_name(&fqdn);
    let domain = ctx.env.default_domain().to_owned();
    let none = Cell::Empty;
    Obj::new()
        .with("Name", Cell::text(&name))
        .with("DataPath", Cell::Empty)
        .with("Domain", Cell::text(&domain))
        .with("Edition", Cell::text("Standard"))
        .with("ExchangeLegacyDN", Cell::text(format!("/o=First Organization/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Configuration/cn=Servers/cn={name}")))
        .with("ExchangeLegacyServerRole", Cell::Int(0))
        .with("Fqdn", Cell::text(&fqdn))
        .with("CustomerFeedbackEnabled", none.clone())
        .with("InternetWebProxy", none.clone())
        .with("InternetWebProxyBypassList", none.clone())
        .with("IsHubTransportServer", Cell::Bool(true))
        .with("IsClientAccessServer", Cell::Bool(true))
        .with("IsExchange2007OrLater", Cell::Bool(true))
        .with("IsEdgeServer", Cell::Bool(false))
        .with("IsMailboxServer", Cell::Bool(true))
        .with("IsE14OrLater", Cell::Bool(true))
        .with("IsE15OrLater", Cell::Bool(true))
        .with("IsProvisionedServer", Cell::Bool(false))
        .with("IsUnifiedMessagingServer", Cell::Bool(false))
        .with("IsFrontendTransportServer", Cell::Bool(true))
        .with("OrganizationalUnit", Cell::text(format!("{domain}/{name}")))
        .with("AdminDisplayVersion", Cell::text("Version 15.2 (Build 2562.57)"))
        .with("Site", Cell::text(format!("{domain}/Configuration/Sites/Default-First-Site-Name")))
        .with("ServerRole", Cell::text("Mailbox"))
        .with("ErrorReportingEnabled", none.clone())
        .with("StaticDomainControllers", Cell::Multi(Vec::new()))
        .with("StaticGlobalCatalogs", Cell::Multi(Vec::new()))
        .with("StaticConfigDomainController", none.clone())
        .with("StaticExcludedDomainControllers", Cell::Multi(Vec::new()))
        .with("MonitoringGroup", none.clone())
        .with("CurrentDomainControllers", Cell::Multi(Vec::new()))
        .with("CurrentGlobalCatalogs", Cell::Multi(Vec::new()))
        .with("CurrentConfigDomainController", none)
        // an unlicensed server has an empty product id, not no value
        .with("ProductID", Cell::Text(String::new()))
        .with("IsExchangeTrialEdition", Cell::Bool(false))
        .with("IsExpiredExchangeTrialEdition", Cell::Bool(false))
        .with("Identity", Cell::text(&name))
        .with("Guid", Cell::text(server_guid(ctx)))
        // `ServerSchema.RemainingTrialPeriod`: zero outside a trial edition.
        .with("RemainingTrialPeriod", Cell::text("00:00:00"))
        .with("DistinguishedName", Cell::text(format!("CN={name},CN=Servers,CN=Exchange Administrative Group (FYDIBOHF23SPDLT),CN=Administrative Groups,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}", dc_parts(ctx))))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"))
}

/// The object GUID of this server.
pub(crate) fn server_guid(ctx: &Ctx<'_>) -> String {
    guid_of(&ctx.env.hostname)
}

fn guid_of(hostname: &str) -> String {
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, hostname.to_lowercase().as_bytes()).to_string()
}

/// Is `identity` the one server, by name, FQDN or object GUID?
pub fn is_this_server(hostname: &str, identity: &str) -> bool {
    identity.eq_ignore_ascii_case(&machine_name(hostname)) || identity.eq_ignore_ascii_case(hostname) || identity.eq_ignore_ascii_case(&guid_of(hostname))
}

/// `ServerIdParameter` for the one server there is: its name, FQDN (both may carry wildcards) or object GUID.
pub(crate) fn matches_server(ctx: &Ctx<'_>, identity: &str) -> bool {
    name_matches(identity, &machine_name(&ctx.env.hostname)) || name_matches(identity, &ctx.env.hostname) || identity.eq_ignore_ascii_case(&server_guid(ctx))
}

pub(crate) async fn get_exchange_server(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let o = server_obj(ctx);
    if let Some(i) = b.str("Identity").map(str::trim)
        && !matches_server(ctx, i)
    {
        if i.contains(['*', '?']) {
            return Ok(Out::table(Vec::new(), SERVER_TABLE));
        }
        return Err(Error::new(format!("The operation couldn't be performed because object '{i}' couldn't be found on '{}'.", ctx.env.hostname)));
    }
    Ok(Out::table(vec![o], SERVER_TABLE))
}

fn principal_obj(ctx: &Ctx<'_>, snap: &crate::snapshot::Snapshot, t: Target, ty: &'static str) -> Option<Obj> {
    let f = snap.facts(t)?;
    let dn = snap.distinguished_name(t)?;
    let ou = crate::objprops::organizational_unit(&dn);
    let ident = if ou.is_empty() { f.name.clone() } else { format!("{ou}/{}", f.name) };
    let domain = ctx.env.default_domain();
    let netbios = domain.split('.').next().unwrap_or(domain).to_uppercase();
    let (cat, classes): (&str, &[&str]) = if ty == "User" { ("Person", &["top", "person", "organizationalPerson", "user"]) } else { ("Group", &["top", "group"]) };
    Some(
        Obj::new()
            .with("SID", Cell::Empty)
            .with("DisplayName", Cell::text(&f.display_name))
            .with("RecipientTypeDetails", Cell::text(f.details))
            .with("Type", Cell::text(ty))
            .with("InFolder", Cell::text(ou))
            .with("UserFriendlyName", Cell::text(format!("{netbios}\\{}", f.name)))
            .with("AdminDisplayName", Cell::Empty)
            .with("ExchangeVersion", Cell::text("0.20 (15.0.0.0)"))
            .with("Name", Cell::text(&f.name))
            .with("DistinguishedName", Cell::text(&dn))
            .with("Identity", Cell::text(&ident))
            .with("Guid", Cell::text(snap.object_guid(t).to_string()))
            .with("ObjectCategory", Cell::text(format!("{domain}/Configuration/Schema/{cat}")))
            .with("ObjectClass", Cell::multi(classes.iter().copied()))
            .with("OrganizationId", Cell::Empty)
            .with("Id", Cell::text(&ident))
            .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
            .with("IsValid", Cell::Bool(true))
            .with("ObjectState", Cell::text("Unchanged")),
    )
}

pub(crate) async fn get_security_principal(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    // No Types means wellknown, user, computer, group.
    let types: Vec<String> = b.list("Types");
    let want = |t: &str| types.is_empty() || types.iter().any(|x| x.eq_ignore_ascii_case(t));
    let users = want("User");
    let groups = want("Group") || want("UniversalSecurityGroup");
    let snap = ctx.snapshot().await?;
    let ident = b.str("Identity").map(str::trim);
    let filter = match b.str("Filter") {
        Some(q) => super::common::parse_filter("Filter", q)?,
        None => None,
    };
    let mut out = Vec::new();
    for t in snap.filter_recipients(filter.as_ref()) {
        let ty = match t {
            Target::Account(_) if users => "User",
            Target::Group(id) if groups && snap.group(id).is_some_and(|g| g.security) => "Group",
            _ => continue,
        };
        const ASSIGNABLE: &[&str] = &["None", "UserMailbox", "LinkedMailbox", "SharedMailbox", "TeamMailbox", "LegacyMailbox", "MailUser", "RemoteUserMailbox", "RemoteSharedMailbox", "RemoteTeamMailbox", "MailUniversalSecurityGroup", "User", "UniversalSecurityGroup", "LinkedUser", "RoleGroup"];
        if b.switch("RoleGroupAssignable") && !snap.facts(t).is_some_and(|f| ASSIGNABLE.contains(&f.details)) {
            continue;
        }
        if let Some(o) = principal_obj(ctx, &snap, t, ty) {
            let name = o.get("Name").map(Cell::render).unwrap_or_default();
            let friendly = o.get("UserFriendlyName").map(Cell::render).unwrap_or_default();
            let guid = o.get("Guid").map(Cell::render).unwrap_or_default();
            if ident.is_none_or(|i| name_matches(i, &name) || name_matches(i, &friendly) || i.eq_ignore_ascii_case(&guid)) {
                out.push(o);
            }
        }
    }
    if out.is_empty()
        && let Some(i) = ident.filter(|i| !i.contains(['*', '?']))
    {
        return Err(Error::new(format!("The operation couldn't be performed because object '{i}' couldn't be found on '{}'.", ctx.env.hostname)));
    }
    out.sort_by_key(|o| o.get("Name").map(Cell::render).unwrap_or_default().to_lowercase());
    let size = super::common::result_size(&b, 1000);
    let out = super::common::limit(ctx, out, size);
    Ok(Out::table(out, PRINCIPAL_TABLE))
}
