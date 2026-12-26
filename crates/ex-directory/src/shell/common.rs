//! Helpers the cmdlets share: attributes, multi-valued parameters, filters, recipient objects.

use super::args::{Bound, Multi, Val};
use super::fmt::{Cell, Obj};
use super::lookup::{self, Many, Miss, Scope};
use super::specs::{CUSTOM, EXTENSION};
use super::{Ctx, Error};
use crate::opath::{self, Expr};
use crate::props::{ATTR_PROPS, RecipientSchema};
use crate::snapshot::{Facts, Snapshot, Target};
use ex_store::AttrOwner;
use ex_store::{Source, Trustee, attrs};

/// `ResultSize`: the default of `Get-Mailbox` and friends is 1000.
pub(crate) fn result_size(b: &Bound, default: usize) -> Option<usize> {
    match b.int("ResultSize") {
        Some(-1) => None,
        Some(n) => Some(n as usize),
        None => Some(default),
    }
}

/// Cuts the list to the result size and warns like Exchange does.
pub(crate) fn limit<T>(ctx: &mut Ctx<'_>, mut v: Vec<T>, size: Option<usize>) -> Vec<T> {
    if let Some(n) = size
        && v.len() > n
    {
        v.truncate(n);
        ctx.warn("There are more results available than are currently displayed. To view them, increase the value for the ResultSize parameter.");
    }
    v
}

/// Parses a `-Filter` / `-RecipientFilter` argument.
// The filter parameters convert the text with QueryParser; a failure is reported as a binding error.
pub(crate) fn parse_filter(param: &str, query: &str) -> Result<Option<Expr>, Error> {
    parse_filter_in(param, query, &RecipientSchema)
}

/// [`parse_filter`] with the filterable properties of a cmdlet.
pub(crate) fn parse_filter_in(param: &str, query: &str, schema: &dyn opath::Schema) -> Result<Option<Expr>, Error> {
    opath::parse(query, schema).map_err(|e| {
        Error::new(format!(
            "Cannot bind parameter '{param}' to the target. Exception setting \"{param}\": \"{}\"",
            e.message
        ))
    })
}

/// Sets (or with `None` clears) an attribute of a recipient.
pub(crate) async fn set_attr(
    ctx: &Ctx<'_>,
    t: Target,
    name: &str,
    value: Option<&str>,
) -> Result<(), Error> {
    let s = ctx.store;
    // A string property set to the empty text is cleared (`Set-User -City ''` leaves the attribute unset).
    let value = value.filter(|v| !v.is_empty());
    match (t, value) {
        (Target::Account(id), Some(v)) => s.set_attr(id, name, v, Source::Local).await?,
        (Target::Account(id), None) => {
            s.unset_attr(id, name).await?;
        }
        (Target::Group(id), Some(v)) => s.set_group_attr(id, name, v).await?,
        (Target::Group(id), None) => {
            s.unset_group_attr(id, name).await?;
        }
        (Target::Contact(id), Some(v)) => s.set_contact_attr(id, name, v).await?,
        (Target::Contact(id), None) => {
            s.unset_contact_attr(id, name).await?;
        }
        (Target::PublicFolder(_), _) => {}
    }
    Ok(())
}

/// Stores a multivalued attribute: as a whole where the parameter gave it (`replaced`), else what led from `base` to
/// `new` is applied to the values stored now, so another administrator's `@{Add=..}` stays.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn set_attr_list(ctx: &Ctx<'_>, t: Target, name: &str, base: Option<&str>, new: Option<&str>, separator: Option<char>, replaced: bool, most: Option<(usize, &str)>) -> Result<(), Error> {
    let owner = match t {
        Target::Account(id) => AttrOwner::Account(id),
        Target::Group(id) => AttrOwner::Group(id),
        Target::Contact(id) => AttrOwner::Contact(id),
        Target::PublicFolder(_) => return Ok(()),
    };
    if replaced {
        return set_attr(ctx, t, name, new).await;
    }
    Ok(ctx.store.change_attr_list(owner, name, base.unwrap_or_default(), new.unwrap_or_default(), separator, most).await?)
}

/// Applies the person and custom attribute parameters that were given (`Department`, `CustomAttribute3`, ...).
pub(crate) async fn apply_attr_params(
    ctx: &Ctx<'_>,
    t: Target,
    b: &Bound,
    skip: &[&str],
) -> Result<(), Error> {
    let names = ATTR_PROPS
        .iter()
        .map(|(p, a)| ((*p).to_owned(), (*a).to_owned()))
        .chain(
            CUSTOM
                .iter()
                .zip(1u8..)
                .map(|(p, n)| ((*p).to_owned(), attrs::custom_attribute(n))),
        );
    for (param, attr) in names {
        if skip.iter().any(|s| s.eq_ignore_ascii_case(&param))
            || matches!(
                param.as_str(),
                "Manager" | "ResourceCapacity" | "ResourceCustom"
            )
        {
            continue;
        }
        match b.get(&param) {
            Some(Val::Str(s)) => set_attr(ctx, t, &attr, Some(s)).await?,
            Some(Val::Int(n)) => set_attr(ctx, t, &attr, Some(&n.to_string())).await?,
            Some(Val::Null) => set_attr(ctx, t, &attr, None).await?,
            _ => {}
        }
    }
    for (param, n) in EXTENSION.iter().zip(1u8..) {
        if let Some(m) = b.multi(param) {
            let stored = ctx.snapshot().await?.facts(t).and_then(|f| f.attrs.get(&attrs::extension_custom_attribute(n)).cloned());
            let current: Vec<String> = stored.as_deref().map(|v| v.split('\n').map(str::to_owned).collect()).unwrap_or_default();
            let v = apply_multi(current, m);
            let attr = attrs::extension_custom_attribute(n);
            set_attr_list(ctx, t, &attr, stored.as_deref(), (!v.is_empty()).then(|| v.join("\n")).as_deref(), Some('\n'), is_replaced(b, param), None).await?;
        }
    }
    Ok(())
}

/// Whether `-P a,b` or `-P $null` gave the property as a whole (`MultiValuedPropertyBase.WasCleared`), not `@{Add=..;Remove=..}`.
pub(crate) fn is_replaced(b: &Bound, param: &str) -> bool {
    b.is_null(param) || b.multi(param).is_some_and(|m| m.replace.is_some())
}

/// Tells the save of `loaded` which multivalued properties (`(parameter, JSON pointer)`) were given as a whole.
pub(crate) fn mark_replaced<T>(b: &Bound, loaded: &mut ex_store::Loaded<T>, properties: &[(&str, String)]) {
    for (param, pointer) in properties {
        if is_replaced(b, param) {
            loaded.replaced(pointer);
        }
    }
}

/// The new value of a multi-valued property after `-P a,b`, `-P $null` or `-P @{Add=..;Remove=..}`.
pub(crate) fn apply_multi(current: Vec<String>, m: &Multi) -> Vec<String> {
    let mut v = m.replace.clone().unwrap_or(current);
    for r in &m.remove {
        v.retain(|x| !x.eq_ignore_ascii_case(r));
    }
    for a in &m.add {
        if !v.iter().any(|x| x.eq_ignore_ascii_case(a)) {
            v.push(a.clone());
        }
    }
    v
}

/// The new list of recipients of a multi-valued recipient property.
pub(crate) fn apply_targets(
    snap: &Snapshot,
    ctx: &Ctx<'_>,
    current: Vec<Target>,
    m: &Multi,
    scope: Scope,
) -> Result<Vec<Target>, Error> {
    let find =
        |i: &String| lookup::find_one(ctx, snap, i, scope, Miss::Recipient, Many::Recipients);
    let mut v = match &m.replace {
        Some(r) => r.iter().map(find).collect::<Result<Vec<_>, _>>()?,
        None => current,
    };
    for r in &m.remove {
        let t = find(r)?;
        v.retain(|x| *x != t);
    }
    for a in &m.add {
        let t = find(a)?;
        if !v.contains(&t) {
            v.push(t);
        }
    }
    Ok(v)
}

pub(crate) fn trustees_of(ts: &[Target]) -> Vec<Trustee> {
    ts.iter().filter_map(|t| lookup::trustee_of(*t)).collect()
}

/// [`trustees_of`] for the owner list.
pub(crate) fn owner_trustees_of(ts: &[Target]) -> Vec<Trustee> {
    ts.iter().filter_map(|t| lookup::owner_trustee_of(*t)).collect()
}

/// [`target_of`] for the owner list.
pub(crate) fn owner_target_of(t: Trustee) -> Option<Target> {
    match t {
        Trustee::Contact(id) => Some(Target::Contact(id)),
        t => target_of(t),
    }
}

pub(crate) fn target_of(t: Trustee) -> Option<Target> {
    match t {
        Trustee::Account(id) => Some(Target::Account(id)),
        Trustee::Group(id) => Some(Target::Group(id)),
        _ => None,
    }
}

/// Checks an SMTP address like Exchange's `SmtpAddress` parser.
pub(crate) fn check_smtp(a: &str) -> Result<String, Error> {
    let t = a
        .trim()
        .strip_prefix("SMTP:")
        .or_else(|| a.trim().strip_prefix("smtp:"))
        .unwrap_or(a.trim());
    let ok = t.split_once('@').is_some_and(|(l, d)| {
        !l.is_empty() && d.contains('.') && !d.starts_with('.') && !d.ends_with('.')
    }) && !t.chars().any(|c| c.is_whitespace());
    if ok {
        Ok(t.to_owned())
    } else {
        Err(Error::new(format!(
            "The address '{t}' is invalid: \"{t}\" isn't a valid SMTP address. The domain name can't contain spaces and it has to have a prefix and a suffix, such as example.com."
        )))
    }
}

/// An alias made of a name: spaces and characters an alias cannot hold are removed.
pub(crate) fn alias_of(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-/=?^_`{|}~.".contains(*c))
        .collect()
}

/// `alias@domain`, with a number appended when the address is taken (2, 3, ...), like the e-mail address policy.
pub(crate) fn default_address(ctx: &Ctx<'_>, snap: &Snapshot, alias: &str) -> String {
    let domain = ctx.env.default_domain();
    // Addresses are kept in lower case: the store compares them case-sensitively.
    let alias = alias.to_lowercase();
    let mut candidate = format!("{alias}@{domain}");
    let mut n = 2;
    while snap.resolve(&candidate).is_some() {
        candidate = format!("{alias}{n}@{domain}");
        n += 1;
    }
    candidate
}

fn cell_attr(f: &Facts, name: &str) -> Cell {
    Cell::opt(f.attrs.get(name).map(String::as_str))
}

/// The properties every recipient has (the object of `Get-Recipient`).
pub(crate) fn recipient_obj(ctx: &Ctx<'_>, snap: &Snapshot, t: Target) -> Option<Obj> {
    let f = snap.facts(t)?;
    let (rt, display_type) = (
        crate::recipient_type::recipient_type_of(f.details),
        crate::recipient_type::display_type(f.details),
    );
    let primary = f.primary.clone().or_else(|| f.external.clone());
    let mut o = Obj::new()
        .with("Name", Cell::text(&f.name))
        .with("DisplayName", Cell::text(&f.display_name))
        .with("Alias", Cell::text(&f.alias))
        .with("PrimarySmtpAddress", Cell::opt(f.primary.as_deref()))
        .with("WindowsEmailAddress", Cell::opt(f.primary.as_deref()))
        .with(
            "EmailAddresses",
            Cell::multi(
                f.addresses
                    .iter()
                    .enumerate()
                    .map(|(i, a)| format!("{}:{a}", if i == 0 { "SMTP" } else { "smtp" }))
                    .chain(
                        crate::snapshot::x500_of(&f.attrs)
                            .into_iter()
                            .map(|x| format!("x500:{x}")),
                    ),
            ),
        )
        .with("HiddenFromAddressListsEnabled", Cell::Bool(f.hidden))
        .with("RecipientType", Cell::text(rt))
        .with("RecipientTypeDetails", Cell::text(f.details))
        .with("RecipientDisplayType", Cell::text(display_type.0));
    if f.external.is_some() {
        o = o.with(
            "ExternalEmailAddress",
            Cell::text(format!("SMTP:{}", primary.unwrap_or_default())),
        );
    }
    for (prop, attr) in ATTR_PROPS
        .iter()
        .filter(|(p, _)| !matches!(*p, "Manager" | "ResourceCapacity" | "ResourceCustom"))
    {
        o = o.with(prop, cell_attr(&f, attr));
    }
    o = o.with("Manager", manager_cell(ctx, snap, &f));
    for (name, n) in CUSTOM.iter().zip(1u8..) {
        o = o.with(name, cell_attr(&f, &attrs::custom_attribute(n)));
    }
    for (name, n) in EXTENSION.iter().zip(1u8..) {
        let vals: Vec<&str> = f
            .attrs
            .get(&attrs::extension_custom_attribute(n))
            .map(|v| v.split('\n').collect())
            .unwrap_or_default();
        o = o.with(name, Cell::multi(vals));
    }
    for (name, cell) in super::moderation::cells(ctx, snap, t) {
        o = o.with(name, cell);
    }
    o = o
        .with("Guid", Cell::text(snap.object_guid(t).to_string()))
        .with("DistinguishedName", Cell::opt(snap.distinguished_name(t).as_deref()))
        .with("OrganizationalUnit", Cell::text(snap.organizational_unit(t)))
        .with(
            "EmailAddressPolicyEnabled",
            Cell::Bool(Snapshot::email_address_policy_enabled(&f)),
        );
    let version = match f.details {
        "MailUser" | "MailUniversalDistributionGroup" | "MailUniversalSecurityGroup" | "MailNonUniversalGroup" => Some("0.10 (14.0.100.0)"),
        "DynamicDistributionGroup" => None,
        _ => Some("0.20 (15.0.0.0)"),
    };
    if let Some(v) = version {
        o = o.with("ExchangeVersion", Cell::text(v));
    }
    if f.details.ends_with("Mailbox") {
        o = o.with("SharingPolicy", Cell::text("Default Sharing Policy"));
    }
    o = o.with("Identity", Cell::text(ctx.env.identity(&f.name)));
    Some(o)
}

/// The mailbox-storage properties `Get-Recipient` (a `ReducedRecipient`) and `Get-Mailbox` show: `ExchangeGuid`,
/// `Database`, `UMEnabled`. Every recipient has them; the ones without a mailbox hold the schema default.
pub(crate) fn storage_props(o: Obj, snap: &Snapshot, t: Target) -> Obj {
    o.with("ExchangeGuid", Cell::text(snap.exchange_guid(t).to_string()))
        .with("Database", Cell::opt(snap.database(t)))
        .with("UMEnabled", Cell::Bool(false))
}

/// The archive properties `Get-Recipient` shows (`Get-Mailbox` has its own, with the quotas, in `archive::mailbox_props`).
pub(crate) fn archive_props(o: Obj, snap: &Snapshot, t: Target) -> Obj {
    let g = snap.archive_guid(t);
    let has = !g.is_nil();
    o.with("ArchiveGuid", Cell::text(g.to_string()))
        .with("ArchiveDatabase", if has { Cell::opt(snap.database(t)) } else { Cell::Empty })
        .with("ArchiveState", Cell::text(if has { "Local" } else { "None" }))
        .with("ArchiveStatus", Cell::text("None"))
        .with("ArchiveRelease", Cell::Empty)
}

fn manager_cell(ctx: &Ctx<'_>, snap: &Snapshot, f: &Facts) -> Cell {
    let Some(m) = f.attrs.get(attrs::MANAGER) else {
        return Cell::Empty;
    };
    match snap.resolve(m) {
        Some(crate::Recipient::Mailbox(a)) => Cell::text(ctx.env.identity(a.name())),
        Some(crate::Recipient::Contact { display_name, .. }) => {
            Cell::text(ctx.env.identity(&display_name))
        }
        _ => Cell::text(m),
    }
}

/// Sets `Manager` (a user or contact) on a recipient.
pub(crate) async fn set_manager(
    ctx: &Ctx<'_>,
    snap: &Snapshot,
    t: Target,
    ident: Option<&str>,
) -> Result<(), Error> {
    match ident {
        None => set_attr(ctx, t, attrs::MANAGER, None).await,
        Some(i) => {
            let m = lookup::find_one(
                ctx,
                snap,
                i,
                Scope::UserOrContact,
                Miss::UserOrContact,
                Many::Entries,
            )?;
            let f = snap
                .facts(m)
                .ok_or_else(|| lookup::miss_error(ctx, i, Miss::UserOrContact))?;
            let addr = f.primary.or(f.external).unwrap_or_default();
            set_attr(ctx, t, attrs::MANAGER, Some(&addr)).await
        }
    }
}
