//! `Get-AcceptedDomain`, `New-AcceptedDomain`, `Set-AcceptedDomain`, `Remove-AcceptedDomain`.
//!
//! Error texts and orders as the lab's (2026-12-22, `analysis/live/ecp`).

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::remotedomain::{name_matches, time};
use super::{Ctx, Error, Out};
use crate::transport::accepteddomain::{self as ad, AcceptedDomain};

/// `exchange.format.ps1xml` table of `AcceptedDomain`.
const TABLE: &[&str] = &["Name", "DomainName", "DomainType", "Default"];

fn dn(ctx: &Ctx<'_>, name: &str) -> String {
    let dc: Vec<String> = ctx.env.default_domain().split('.').map(|l| format!("DC={l}")).collect();
    format!("CN={name},CN=Accepted Domains,CN=Transport Settings,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}", dc.join(","))
}

fn not_found(ctx: &Ctx<'_>, ident: &str) -> Error {
    Error::new(format!("The operation couldn't be performed because object '{ident}' couldn't be found on '{}'.", ctx.env.hostname))
}

fn exists(ctx: &Ctx<'_>, name: &str) -> Error {
    Error::new(format!("Active Directory operation failed on {}. The object '{}' already exists.", ctx.env.hostname, dn(ctx, name)))
}

fn object(ctx: &Ctx<'_>, d: &AcceptedDomain) -> Obj {
    Obj::new()
        .with("DomainName", Cell::text(&d.domain_name))
        .with("CatchAllRecipientID", Cell::Empty)
        .with("DomainType", Cell::text(&d.domain_type))
        .with("MatchSubDomains", Cell::Bool(d.match_sub_domains))
        .with("AddressBookEnabled", Cell::Bool(d.address_book_enabled))
        .with("Default", Cell::Bool(d.default))
        .with("EmailOnly", Cell::Bool(d.email_only))
        .with("ExternallyManaged", Cell::Bool(false))
        .with("AuthenticationType", Cell::Empty)
        .with("LiveIdInstanceType", Cell::Empty)
        .with("PendingRemoval", Cell::Bool(d.pending_removal))
        .with("PendingCompletion", Cell::Bool(d.pending_completion))
        .with("FederatedOrganizationLink", Cell::Empty)
        .with("MailFlowPartner", Cell::Empty)
        .with("OutboundOnly", Cell::Bool(d.outbound_only))
        .with("PendingFederatedAccountNamespace", Cell::Bool(false))
        .with("PendingFederatedDomain", Cell::Bool(false))
        .with("IsCoexistenceDomain", Cell::Bool(false))
        .with("PerimeterDuplicateDetected", Cell::Bool(false))
        .with("IsDefaultFederatedDomain", Cell::Bool(false))
        .with("EnableNego2Authentication", Cell::Bool(false))
        .with("InitialDomain", Cell::Bool(false))
        .with("AdminDisplayName", Cell::Empty)
        .with("ExchangeVersion", Cell::text("0.20 (15.0.0.0)"))
        .with("Name", Cell::text(&d.name))
        .with("DistinguishedName", Cell::text(dn(ctx, &d.name)))
        .with("Identity", Cell::text(&d.name))
        .with("Guid", Cell::text(&d.guid))
        .with("ObjectCategory", Cell::text(format!("{}/Configuration/Schema/ms-Exch-Accepted-Domain", ctx.env.default_domain())))
        .with("ObjectClass", Cell::multi(["top", "msExchAcceptedDomain"]))
        .with("WhenChanged", time(d.changed, false))
        .with("WhenCreated", time(d.created, false))
        .with("WhenChangedUTC", time(d.changed, true))
        .with("WhenCreatedUTC", time(d.created, true))
        .with("OrganizationId", Cell::Empty)
        .with("Id", Cell::text(&d.name))
        .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"))
}

/// `AcceptedDomainIdParameter`: the name (wildcards allowed) or the GUID.
fn matching(all: &[AcceptedDomain], ident: &str) -> Vec<usize> {
    if ident.contains(['*', '?']) {
        return (0..all.len()).filter(|&i| name_matches(ident, &all[i].name)).collect();
    }
    (0..all.len()).filter(|&i| all[i].name.eq_ignore_ascii_case(ident) || all[i].guid.eq_ignore_ascii_case(ident)).collect()
}

/// The one object an identity names: "not found" or "matches multiple entries" (`GetDataObject`).
fn find(ctx: &Ctx<'_>, all: &[AcceptedDomain], ident: &str) -> Result<usize, Error> {
    match matching(all, ident).as_slice() {
        [] => Err(not_found(ctx, ident)),
        [i] => Ok(*i),
        _ => Err(Error::new(format!("The operation couldn't be performed because '{ident}' matches multiple entries."))),
    }
}

/// `AcceptedDomain.ValidateWrite`: the rules of the `*` domain.
fn validate_star(d: &AcceptedDomain) -> Result<(), Error> {
    if d.is_star() {
        if d.domain_type == "Authoritative" {
            return Err(Error::new("The * domain cannot be marked as Authoritative."));
        }
        if d.default {
            return Err(Error::new("The * domain cannot be the default accepted domain."));
        }
    }
    Ok(())
}

/// `AcceptedDomainUtility.ValidateMatchSubDomains`.
fn validate_match_sub_domains(match_sub: bool, domain_type: &str) -> Result<(), Error> {
    if match_sub && domain_type != "InternalRelay" {
        return Err(Error::new("MatchSubDomains can only be enabled on an InternalRelay domain."));
    }
    Ok(())
}

const OPEN_RELAY: &str = "Configuring '*' as an accepted domain creates an open relay that isn't recommended.";

pub(crate) async fn get_accepted_domain(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let all = ad::load_all(ctx.store, &ctx.env.domains).await?;
    let found: Vec<&AcceptedDomain> = match b.str("Identity") {
        Some(i) => {
            let m = matching(&all, i);
            if m.is_empty() {
                return Err(not_found(ctx, i));
            }
            m.into_iter().map(|k| &all[k]).collect()
        }
        None => all.iter().collect(),
    };
    Ok(Out::table(found.into_iter().map(|d| object(ctx, d)).collect(), TABLE))
}

pub(crate) async fn new_accepted_domain(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let name = b.str("Name").unwrap_or_default().to_owned();
    let raw = b.str("DomainName").unwrap_or_default();
    // `SmtpDomainWithSubdomains` transformation.
    let domain = crate::transport::remotedomain::parse_domain_name(raw).map_err(|e| {
        Error::new(format!("Cannot process argument transformation on parameter 'DomainName'. Cannot convert value \"{raw}\" to type \"Microsoft.Exchange.Data.SmtpDomainWithSubdomains\". Error: \"{e}\""))
    })?;
    // `SmtpDomainWithSubdomains` keeps the case the administrator typed.
    let domain = if domain == raw.to_ascii_lowercase() { raw.to_owned() } else { domain };
    let domain_type = b.str("DomainType").unwrap_or("Authoritative").to_owned();
    let mut stored = ad::edit(ctx.store, &ctx.env.domains).await?;
    let mut all = stored.domains.clone();
    let mut d = AcceptedDomain::new(&name, &domain, &domain_type);
    d.email_only = b.bool("EmailOnly").unwrap_or(false);
    d.outbound_only = b.bool("OutboundOnly").unwrap_or(false);
    d.match_sub_domains = b.bool("MatchSubDomains").unwrap_or(false);
    // `NewAcceptedDomain.InternalValidate`: data object validation, then the duplicate/conflict check, the `*` warning, `MatchSubDomains`.
    validate_star(&d)?;
    if all.iter().any(|o| ad::conflicts(&o.domain_name, &d.domain_name)) {
        return Err(Error::new(format!("The accepted domain {} already exists.", d.bare())));
    }
    if d.is_star() {
        ctx.warn(OPEN_RELAY);
    }
    validate_match_sub_domains(d.match_sub_domains, &d.domain_type)?;
    // `InternalProcessRecord`: the first domain of the organization is the default.
    d.default = all.is_empty();
    if all.iter().any(|o| o.name.eq_ignore_ascii_case(&name)) {
        return Err(exists(ctx, &name));
    }
    all.push(d);
    stored.domains.clone_from(&all);
    ad::save(ctx.store, &stored).await?;
    let last = all.last().map(|d| object(ctx, d)).into_iter().collect();
    Ok(Out::table(last, TABLE))
}

pub(crate) async fn set_accepted_domain(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut stored = ad::edit(ctx.store, &ctx.env.domains).await?;
    let mut all = stored.domains.clone();
    let pos = find(ctx, &all, &ident)?;
    let old = all[pos].clone();
    let mut d = old.clone();
    let mut changed = false;
    let mut set = |field: &mut bool, v: Option<bool>| {
        if let Some(v) = v
            && *field != v
        {
            *field = v;
            changed = true;
        }
    };
    set(&mut d.address_book_enabled, b.bool("AddressBookEnabled"));
    set(&mut d.outbound_only, b.bool("OutboundOnly"));
    set(&mut d.pending_completion, b.bool("PendingCompletion"));
    set(&mut d.pending_removal, b.bool("PendingRemoval"));
    if let Some(t) = b.str("DomainType")
        && t != d.domain_type
    {
        d.domain_type = t.to_owned();
        changed = true;
    }
    if let Some(n) = b.str("Name")
        && n != d.name
    {
        d.name = n.to_owned();
        changed = true;
    }
    // `SetAcceptedDomain.InternalValidate`.
    if old.pending_removal && !b.has("PendingRemoval") {
        return Err(Error::new(format!("The accepted domain {} is pending removal. You can't modify settings for this accepted domain.", old.domain_name)));
    }
    validate_star(&d)?;
    if d.pending_removal && !old.pending_removal && d.default {
        return Err(Error::new("The default accepted domain can't be removed."));
    }
    if d.is_star() {
        ctx.warn(OPEN_RELAY);
    }
    let match_modified = b.bool("MatchSubDomains");
    if d.domain_type != old.domain_type || match_modified.is_some() {
        validate_match_sub_domains(match_modified.unwrap_or(d.match_sub_domains), &d.domain_type)?;
    }
    // `InternalProcessRecord`: `MakeDefault` moves the default flag, then `MatchSubDomains`, then the save (name conflicts).
    if b.bool("MakeDefault") == Some(true) && !d.default {
        d.default = true;
        changed = true;
        for (i, o) in all.iter_mut().enumerate() {
            if i != pos {
                o.default = false;
            }
        }
        validate_star(&d)?;
    }
    if let Some(m) = match_modified
        && m != d.match_sub_domains
    {
        d.match_sub_domains = m;
        changed = true;
    }
    if d.name != old.name && all.iter().enumerate().any(|(i, o)| i != pos && o.name.eq_ignore_ascii_case(&d.name)) {
        return Err(exists(ctx, &d.name));
    }
    if !changed {
        // `Task.WriteWarning(Strings.WarningNoChangesWereMade)` of the set tasks.
        ctx.warn(format!("The command completed successfully but no settings of '{}' have been modified.", old.name));
        return Ok(Out::none());
    }
    d.changed = chrono::Utc::now().timestamp();
    all[pos] = d;
    stored.domains = all;
    ad::save(ctx.store, &stored).await?;
    Ok(Out::none())
}

pub(crate) async fn remove_accepted_domain(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut stored = ad::edit(ctx.store, &ctx.env.domains).await?;
    let mut all = stored.domains.clone();
    let pos = find(ctx, &all, &ident)?;
    // `RemoveAcceptedDomain.CheckDomainForRemoval`.
    if all[pos].default {
        return Err(Error::new("The default accepted domain can't be removed."));
    }
    let gone = all.remove(pos);
    if ctx.env.domains.iter().any(|c| c.eq_ignore_ascii_case(&gone.domain_name)) {
        stored.removed.push(gone.domain_name.to_ascii_lowercase());
    }
    stored.domains = all;
    ad::save(ctx.store, &stored).await?;
    Ok(Out::none())
}
