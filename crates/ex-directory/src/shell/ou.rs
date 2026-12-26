//! `-OrganizationalUnit` of the `New-*` recipient cmdlets, and `Get-OrganizationalUnit`.
//!
//! exmail's directory keeps every recipient in the `Users` container of the default domain (the `OrganizationalUnit` property
//! shows `<domain>/Users`). The parameter is accepted for that container, by canonical name or distinguished name; any other
//! container fails as Exchange fails an unknown one.

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::{Ctx, Error, Out};

pub(crate) fn check(ctx: &Ctx<'_>, b: &Bound) -> Result<(), Error> {
    let Some(ou) = b.str("OrganizationalUnit").map(str::trim).filter(|o| !o.is_empty()) else { return Ok(()) };
    let domain = ctx.env.default_domain();
    let canonical = format!("{domain}/Users");
    let dn = ctx.env.dn("x").split_once(',').map(|(_, rest)| rest.to_owned()).unwrap_or_default();
    // the unit picker of the admin center sends the object's GUID
    if ou.eq_ignore_ascii_case(&canonical) || ou.eq_ignore_ascii_case(&dn) || ou.eq_ignore_ascii_case(&container_guid(ctx)) {
        return Ok(());
    }
    Err(Error::new(format!("Organizational unit \"{ou}\" was not found. Please make sure you have typed it correctly.")))
}

/// `Get-OrganizationalUnit`: the domain and, with `-IncludeContainers`, the `Users` container (exmail's one container; the lab lists
/// its domain, its units and `Users`). An `-Identity` that names none of them writes nothing, without an error (lab).
pub(crate) fn get(ctx: &mut Ctx<'_>, b: &Bound) -> Result<Out, Error> {
    let domain = ctx.env.default_domain().to_owned();
    let dc = ctx.env.dn("x").split_once(",CN=Users,").map(|(_, d)| d.to_owned()).unwrap_or_default();
    let dc = if dc.is_empty() { domain.split('.').map(|l| format!("DC={l}")).collect::<Vec<_>>().join(",") } else { dc };
    let containers = b.switch("IncludeContainers");
    let unit = |kind: &str, canonical: &str, name: &str, dn: String, guid: String, well_known: bool, category: &str, class: &[&str]| {
        Obj::new()
            .with("Type", Cell::text(kind))
            .with("CanonicalName", Cell::text(canonical))
            .with("IsWellKnownContainer", Cell::Bool(well_known))
            .with("Name", Cell::text(name))
            .with("DistinguishedName", Cell::text(dn))
            .with("Identity", Cell::text(canonical))
            .with("Guid", Cell::text(guid))
            .with("ObjectCategory", Cell::text(format!("{domain}/Configuration/Schema/{category}")))
            .with("ObjectClass", Cell::Multi(class.iter().map(|c| (*c).to_owned()).collect()))
            .with("Id", Cell::text(canonical))
            .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
            .with("IsValid", Cell::Bool(true))
            .with("ObjectState", Cell::text("Unchanged"))
    };
    let users_name = format!("{domain}/Users");
    let first = domain.split('.').next().unwrap_or(&domain).to_owned();
    let mut all = vec![(domain.clone(), first.clone(), dc.clone(), domain_guid_of(&domain))];
    if containers {
        all.push((users_name.clone(), "Users".to_owned(), format!("CN=Users,{dc}"), container_guid_of(&domain)));
    }
    let search = b.str("SearchText").map(str::to_lowercase).unwrap_or_default();
    let ident = b.str("Identity").map(str::trim);
    let single = b.switch("SingleNodeOnly");
    let out: Vec<Obj> = all
        .iter()
        .filter(|(canonical, name, dn, guid)| match ident {
            // `-SingleNodeOnly` adds the first level below the unit
            Some(i) => [canonical, name, dn, guid].iter().any(|v| v.eq_ignore_ascii_case(i)) || (single && (i.eq_ignore_ascii_case(&domain) || i.eq_ignore_ascii_case(&dc))),
            None => (!single || *canonical == domain) && canonical.to_lowercase().contains(&search),
        })
        .map(|(canonical, name, dn, guid)| {
            if *canonical == domain {
                unit("Domain", canonical, name, dn.clone(), guid.clone(), false, "Domain-DNS", &["top", "domain", "domainDNS"])
            } else {
                unit("Container", canonical, name, dn.clone(), guid.clone(), true, "Container", &["top", "container"])
            }
        })
        .collect();
    Ok(Out::table(out, &["Name", "CanonicalName", "Type"]))
}

pub fn domain_guid_of(domain: &str) -> String {
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, domain.to_ascii_lowercase().as_bytes()).to_string()
}

/// Which cmdlet checks `-RecipientContainer`.
#[derive(Clone, Copy)]
pub(crate) enum Op {
    New,
    Set,
}

/// `-RecipientContainer` of the dynamic group cmdlets: the one container exmail has (a unit it does not know fails as Exchange fails
/// one that does not exist; `Set-` with a null value is refused).
pub(crate) fn check_container(ctx: &Ctx<'_>, b: &Bound, op: Op) -> Result<(), Error> {
    if !b.has("RecipientContainer") {
        return Ok(());
    }
    if b.is_null("RecipientContainer") {
        return match op {
            Op::Set => Err(Error::new("The value of RecipientContainer can not be null.").with_param("RecipientContainer")),
            Op::New => Ok(()),
        };
    }
    let given = b.str("RecipientContainer").map(str::trim).unwrap_or_default();
    let domain = ctx.env.default_domain();
    let canonical = format!("{domain}/Users");
    let dn = ctx.env.dn("x").split_once(',').map(|(_, rest)| rest.to_owned()).unwrap_or_default();
    if given.eq_ignore_ascii_case(&canonical) || given.eq_ignore_ascii_case(&dn) || given.eq_ignore_ascii_case(&container_guid(ctx)) {
        return Ok(());
    }
    Err(Error::new(match op {
        Op::New => format!("Couldn't find organizational unit \"{given}\". Make sure you have typed the name correctly."),
        Op::Set => "The recipient container specified isn't a valid container or doesn't reference an existing container.".to_owned(),
    })
    .with_param("RecipientContainer"))
}

/// The object GUID of the `Users` container (a name based GUID: the client addresses the container by it).
pub fn container_guid(ctx: &Ctx<'_>) -> String {
    container_guid_of(ctx.env.default_domain())
}

pub fn container_guid_of(domain: &str) -> String {
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, format!("{}/Users", domain.to_ascii_lowercase()).as_bytes()).to_string()
}
