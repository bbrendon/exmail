//! Mailbox, user, recipient, mail contact and mail user cmdlets.

use super::args::Bound;
use super::common::*;
use super::fmt::{Cell, Obj};
use super::lookup::{self, Many, Miss, Scope};
use super::{Ctx, Error, Out};
use crate::snapshot::{Snapshot, Target};
use ex_store::{AccountKind, Trustee, attrs, mailbox_rights};

const MAILBOX_VIEW: &[&str] = &["Name", "Alias", "ServerName", "ProhibitSendQuota"];
const NAME_TYPE: &[&str] = &["Name", "RecipientType"];
const CONTACT_VIEW: &[&str] = &["Name", "Alias", "RecipientType"];

pub(crate) const MESSAGE_COPY_SENT_AS: &str = crate::MESSAGE_COPY_FOR_SENT_AS;
pub(crate) const MESSAGE_COPY_ON_BEHALF: &str = crate::MESSAGE_COPY_FOR_SEND_ON_BEHALF;

fn flag(f: &crate::snapshot::Facts, name: &str) -> bool {
    f.attrs.get(name).is_some_and(|v| v == "true")
}

/// The object `Get-Mailbox` shows.
fn mailbox_obj(
    ctx: &Ctx<'_>,
    snap: &Snapshot,
    id: i64,
    db: &ex_store::DatabaseDefaults,
) -> Option<Obj> {
    let a = snap.account(id)?;
    let f = snap.facts(Target::Account(id))?;
    let mut o = recipient_obj(ctx, snap, Target::Account(id))?;
    let server = ctx
        .env
        .hostname
        .split('.')
        .next()
        .unwrap_or(&ctx.env.hostname)
        .to_owned();
    let behalf: Vec<String> = snap
        .grants
        .get(&id)
        .into_iter()
        .flatten()
        .filter(|g| g.rights & mailbox_rights::SEND_ON_BEHALF != 0)
        .filter_map(|g| target_of(g.trustee))
        .map(|t| lookup::identity_of(ctx, snap, t))
        .collect();
    o = o
        .with("ServerName", Cell::text(server))
        .with(
            "UserPrincipalName",
            Cell::opt(
                f.attrs
                    .get("user_principal_name")
                    .map(String::as_str)
                    .or(Some(a.address.as_str())),
            ),
        )
        .with("GrantSendOnBehalfTo", Cell::multi(behalf))
        .with("IsResource", Cell::Bool(a.kind.is_resource()))
        .with("IsShared", Cell::Bool(a.kind == AccountKind::Shared))
        .with(
            "MessageCopyForSentAsEnabled",
            Cell::Bool(flag(&f, MESSAGE_COPY_SENT_AS)),
        )
        .with(
            "MessageCopyForSendOnBehalfEnabled",
            Cell::Bool(flag(&f, MESSAGE_COPY_ON_BEHALF)),
        )
        .with(
            "ForwardingAddress",
            Cell::opt(
                f.attrs
                    .get(super::selfservice::FORWARDING_ADDRESS)
                    .and_then(|v| crate::TargetRef::parse(v))
                    .map(|r| lookup::identity_of(ctx, snap, r.0))
                    .filter(|s| !s.is_empty())
                    .as_deref(),
            ),
        )
        .with(
            "ForwardingSmtpAddress",
            Cell::opt(
                f.attrs
                    .get(super::selfservice::FORWARDING_SMTP_ADDRESS)
                    .map(|a| format!("smtp:{a}"))
                    .as_deref(),
            ),
        )
        .with(
            "DeliverToMailboxAndForward",
            Cell::Bool(flag(&f, super::selfservice::DELIVER_TO_MAILBOX_AND_FORWARD)),
        )
        .with(
            "ExternalOofOptions",
            Cell::text(if a.allow_external_oofs() { "External" } else { "InternalOnly" }),
        );
    let quotas = ex_store::MailboxQuotas::from_attrs(|n| f.attrs.get(n).map(String::as_str));
    o = super::quota::mailbox_props(o, &quotas, db);
    o = o.with("RetentionPolicy", Cell::opt(f.attrs.get(crate::retention::POLICY_NAME_ATTR).map(String::as_str)));
    if a.kind.is_resource() {
        let custom: Vec<&str> = f
            .attrs
            .get(attrs::RESOURCE_CUSTOM)
            .map(|v| v.split('\n').collect())
            .unwrap_or_default();
        o = o
            .with(
                "ResourceCapacity",
                f.attrs
                    .get(attrs::CAPACITY)
                    .and_then(|v| v.parse().ok())
                    .map_or(Cell::Empty, Cell::Int),
            )
            .with("ResourceCustom", Cell::multi(custom));
    }
    Some(o)
}

/// `Name` (the RDN) and `DisplayName` are separate attributes: before a DisplayName change, an object that has no
/// stored Name keeps its current one, so the change cannot rename it.
async fn pin_name(ctx: &Ctx<'_>, snap: &Snapshot, t: Target) -> Result<(), Error> {
    if let Some(f) = snap.facts(t)
        && !f.attrs.contains_key(attrs::NAME)
    {
        let name = f.name.clone();
        set_attr(ctx, t, attrs::NAME, Some(&name)).await?;
    }
    Ok(())
}

/// `New-Mailbox -PublicFolder`: the public folder mailbox that holds the public folder hierarchy. exmail serves
/// one hierarchy mailbox (the root public folder mailbox, `IsRootPublicFolderMailbox`), so a second one is refused.
async fn new_public_folder_mailbox(ctx: &mut Ctx<'_>, b: &Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let name = b.str("Name").unwrap_or_default().to_owned();
    if let Some(id) = ctx.store.public_account_id().await?
        && ctx.store.account(id).await?.primary_address != ex_store::PUBLIC_ACCOUNT_ADDRESS
    {
        return Err(Error::new(
            "The public folder mailbox already exists. Only one public folder mailbox is supported.",
        ));
    }
    if lookup::name_taken(&snap, &name, None) {
        return Err(lookup::exists_error(ctx, &name));
    }
    let alias = b.str("Alias").map(str::to_owned).unwrap_or_else(|| alias_of(&name));
    let address = match b.str("PrimarySmtpAddress") {
        Some(a) => {
            let a = check_smtp(a)?;
            if snap.resolve(&a).is_some() {
                return Err(lookup::address_taken_error(ctx, &snap, &a));
            }
            a
        }
        None => default_address(ctx, &snap, &alias),
    };
    // The pseudo-account may exist already (a MAPI public folder logon creates it): adopt it.
    let acc = ctx.store.public_account().await?;
    ctx.store.set_primary_address(acc.id, &address).await?;
    ctx.store.set_display_name(acc.id, b.str("DisplayName").unwrap_or(&name)).await?;
    // The root of the hierarchy (IPM_SUBTREE) gives Default the Author role and Anonymous none.
    let root = ctx.store.public_root().await?;
    let acl = ctx.store.folder_acl(root.id).await?;
    for (t, r) in [
        (ex_store::Trustee::Default, ex_store::folder_rights::ROLE_AUTHOR),
        (ex_store::Trustee::Anonymous, ex_store::folder_rights::ROLE_NONE),
    ] {
        if !acl.iter().any(|a| a.trustee == t) {
            ctx.store.set_folder_ace(root.id, t, r).await?;
        }
    }
    Ok(Out::table(vec![pf_mailbox_obj(ctx, &ctx.store.account(acc.id).await?)], MAILBOX_VIEW))
}

/// The public folder mailbox is not part of the directory snapshot (it is not a recipient of the address lists), so its object is
/// built from the account.
fn pf_mailbox_obj(ctx: &Ctx<'_>, a: &ex_store::Account) -> Obj {
    let server = ctx.env.hostname.split('.').next().unwrap_or(&ctx.env.hostname).to_owned();
    Obj::new()
        .with("Name", Cell::text(&a.display_name))
        .with("DisplayName", Cell::text(&a.display_name))
        .with("Alias", Cell::text(a.primary_address.split('@').next().unwrap_or_default()))
        .with("PrimarySmtpAddress", Cell::text(&a.primary_address))
        .with("EmailAddresses", Cell::multi([format!("SMTP:{}", a.primary_address)]))
        .with("HiddenFromAddressListsEnabled", Cell::Bool(true))
        .with("RecipientType", Cell::text("UserMailbox"))
        .with("RecipientTypeDetails", Cell::text("PublicFolderMailbox"))
        .with("IsRootPublicFolderMailbox", Cell::Bool(true))
        .with("ServerName", Cell::text(server))
        .with("ProhibitSendQuota", Cell::text("Unlimited"))
}

pub(crate) async fn new_mailbox(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    if b.set == "PublicFolder" {
        return new_public_folder_mailbox(ctx, &b).await;
    }
    let snap = ctx.snapshot().await?;
    let name = b.str("Name").unwrap_or_default().to_owned();
    if lookup::name_taken(&snap, &name, None) {
        return Err(lookup::exists_error(ctx, &name));
    }
    let alias = b
        .str("Alias")
        .map(str::to_owned)
        .unwrap_or_else(|| alias_of(&name));
    let address = match b.str("PrimarySmtpAddress") {
        Some(a) => {
            let a = check_smtp(a)?;
            if snap.resolve(&a).is_some() {
                return Err(lookup::address_taken_error(ctx, &snap, &a));
            }
            a
        }
        None => default_address(ctx, &snap, &alias),
    };
    let display = b.str("DisplayName").unwrap_or(&name).to_owned();
    let password = b.str("Password").unwrap_or_default();
    let (kind, hash) = match b.set {
        "Shared" => (AccountKind::Shared, None),
        "Room" => (AccountKind::Room, None),
        "Equipment" => (AccountKind::Equipment, None),
        _ => (AccountKind::User, Some((ctx.env.hash_password)(password))),
    };
    let acc = ctx
        .store
        .create_account_kind(&address, &display, kind, hash.as_deref())
        .await?;
    if hash.is_some() {
        ctx.store
            .set_nt_hash(acc.id, &(ctx.env.nt_hash)(password))
            .await?;
    }
    let t = Target::Account(acc.id);
    set_attr(ctx, t, attrs::NAME, Some(&name)).await?;
    set_attr(ctx, t, attrs::ALIAS, Some(&alias)).await?;
    if let Some(u) = b.str("UserPrincipalName") {
        set_attr(ctx, t, "user_principal_name", Some(u)).await?;
    }
    if let Some(n) = b.int("ResourceCapacity") {
        set_attr(ctx, t, attrs::CAPACITY, Some(&n.to_string())).await?;
    }
    for (param, attr) in [
        ("FirstName", attrs::FIRST_NAME),
        ("LastName", attrs::LAST_NAME),
        ("Initials", attrs::INITIALS),
        ("Office", attrs::OFFICE),
        ("Phone", attrs::PHONE),
    ] {
        if let Some(v) = b.str(param) {
            set_attr(ctx, t, attr, Some(v)).await?;
        }
    }
    let snap = ctx.snapshot().await?;
    Ok(Out::table(
        mailbox_obj(ctx, &snap, acc.id, &ctx.store.database_defaults().await?)
            .into_iter()
            .collect(),
        MAILBOX_VIEW,
    ))
}

fn one_mailbox(ctx: &Ctx<'_>, snap: &Snapshot, b: &Bound) -> Result<i64, Error> {
    let ident = b.str("Identity").unwrap_or_default();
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

pub(crate) async fn set_mailbox(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = one_mailbox(ctx, &snap, &b)?;
    let a = snap
        .account(id)
        .ok_or_else(|| Error::new("mailbox vanished"))?
        .clone();
    let t = Target::Account(id);
    let forwarding_address = if b.is_null("ForwardingAddress") {
        Some(None)
    } else if let Some(ident) = b.str("ForwardingAddress") {
        let target = lookup::find_one(ctx, &snap, ident, Scope::Recipient, Miss::Recipient, Many::Recipients)?;
        Some(Some(crate::TargetRef(target).to_string()))
    } else {
        None
    };
    if let Some(name) = b.str("Name") {
        if lookup::name_taken(&snap, name, Some(t)) {
            return Err(lookup::exists_error(ctx, name));
        }
        set_attr(ctx, t, attrs::NAME, Some(name)).await?;
    }
    if let Some(alias) = b.str("Alias") {
        set_attr(ctx, t, attrs::ALIAS, Some(alias)).await?;
    }
    if let Some(d) = b.str("DisplayName") {
        pin_name(ctx, &snap, t).await?;
        ctx.store.set_display_name(id, d).await?;
    }
    let primary = b.str("PrimarySmtpAddress").or(b.str("WindowsEmailAddress"));
    if let Some(p) = primary {
        let p = check_smtp(p)?;
        if let Some(other) = snap.resolve(&p)
            && !matches!(&other, crate::Recipient::Mailbox(x) if x.id == id)
        {
            return Err(lookup::address_taken_error(ctx, &snap, &p));
        }
        ctx.store.set_primary_address(id, &p).await?;
    }
    if let Some(m) = b.multi("EmailAddresses") {
        // `SMTP:` marks the primary address, `smtp:` the others; only SMTP addresses are kept.
        let mut current: Vec<String> = vec![format!("SMTP:{}", a.address)];
        current.extend(a.aliases.iter().map(|x| format!("smtp:{x}")));
        let wanted = apply_multi(current, m);
        let mut want: Vec<(bool, String)> = Vec::new();
        for w in &wanted {
            let primary = w.starts_with("SMTP:");
            let addr = check_smtp(w)?;
            if let Some(other) = snap.resolve(&addr)
                && !matches!(&other, crate::Recipient::Mailbox(x) if x.id == id)
            {
                return Err(lookup::address_taken_error(ctx, &snap, &addr));
            }
            want.push((primary, addr));
        }
        let new_primary = want
            .iter()
            .find(|(p, _)| *p)
            .map(|(_, x)| x.clone())
            .or_else(|| want.first().map(|(_, x)| x.clone()))
            .unwrap_or(a.address.clone());
        if !new_primary.eq_ignore_ascii_case(&a.address) {
            ctx.store.set_primary_address(id, &new_primary).await?;
        }
        let now = ctx.store.addresses(id).await?;
        for existing in now {
            if !want.iter().any(|(_, x)| x.eq_ignore_ascii_case(&existing)) {
                ctx.store.remove_address(id, &existing).await?;
            }
        }
        for (_, addr) in &want {
            if !addr.eq_ignore_ascii_case(&new_primary)
                && !ctx
                    .store
                    .addresses(id)
                    .await?
                    .iter()
                    .any(|x| x.eq_ignore_ascii_case(addr))
            {
                ctx.store.add_address(id, addr).await?;
            }
        }
    }
    if let Some(h) = b.bool("HiddenFromAddressListsEnabled") {
        ctx.store.set_account_hidden(id, h).await?;
    }
    if let Some(m) = b.multi("GrantSendOnBehalfTo") {
        let current: Vec<Target> = snap
            .grants
            .get(&id)
            .into_iter()
            .flatten()
            .filter(|g| g.rights & mailbox_rights::SEND_ON_BEHALF != 0)
            .filter_map(|g| target_of(g.trustee))
            .collect();
        let wanted = apply_targets(&snap, ctx, current.clone(), m, Scope::Sender)?;
        for t in current.iter().filter(|c| !wanted.contains(c)) {
            if let Some(tr) = lookup::trustee_of(*t) {
                ctx.store
                    .revoke_mailbox_rights(id, tr, mailbox_rights::SEND_ON_BEHALF)
                    .await?;
            }
        }
        for t in wanted.iter().filter(|w| !current.contains(w)) {
            if let Some(tr) = lookup::trustee_of(*t) {
                if tr == Trustee::Account(id) {
                    continue;
                }
                ctx.store
                    .grant_mailbox_rights(id, tr, mailbox_rights::SEND_ON_BEHALF, None)
                    .await?;
            }
        }
    }
    for (param, key) in [
        ("MessageCopyForSentAsEnabled", MESSAGE_COPY_SENT_AS),
        ("MessageCopyForSendOnBehalfEnabled", MESSAGE_COPY_ON_BEHALF),
    ] {
        if let Some(v) = b.bool(param) {
            set_attr(ctx, t, key, Some(if v { "true" } else { "false" })).await?;
        }
    }
    let forwarding = if b.is_null("ForwardingSmtpAddress") {
        Some(None)
    } else {
        b.str("ForwardingSmtpAddress").map(Some)
    };
    if let Some(v) = &forwarding_address {
        set_attr(ctx, t, super::selfservice::FORWARDING_ADDRESS, v.as_deref()).await?;
    }
    if forwarding.is_some() || b.has("DeliverToMailboxAndForward") {
        super::selfservice::set_forwarding(
            ctx.store,
            ctx.env,
            id,
            forwarding,
            b.bool("DeliverToMailboxAndForward"),
        )
        .await?;
    }
    if let Some(v) = b.str("ExternalOofOptions") {
        set_attr(ctx, t, super::selfservice::EXTERNAL_OOF_OPTIONS, Some(v)).await?;
    }
    if let Some(n) = b.int("ResourceCapacity") {
        set_attr(ctx, t, attrs::CAPACITY, Some(&n.to_string())).await?;
    }
    if let Some(m) = b.multi("ResourceCustom") {
        let current: Vec<String> = a
            .attrs
            .get(attrs::RESOURCE_CUSTOM)
            .map(|v| v.split('\n').map(str::to_owned).collect())
            .unwrap_or_default();
        let v = apply_multi(current, m);
        set_attr(
            ctx,
            t,
            attrs::RESOURCE_CUSTOM,
            (!v.is_empty()).then(|| v.join("\n")).as_deref(),
        )
        .await?;
    }
    if let Some(ty) = b.str("Type") {
        let kind = match ty {
            "Room" => AccountKind::Room,
            "Equipment" => AccountKind::Equipment,
            "Shared" => AccountKind::Shared,
            _ => AccountKind::User,
        };
        if kind == AccountKind::User && a.passwordless && b.str("Password").is_none() {
            return Err(Error::new(
                "Converting to a regular mailbox needs a password: use -Password.",
            ));
        }
        ctx.store.set_account_kind(id, kind).await?;
    }
    if let Some(u) = b.str("UserPrincipalName") {
        set_attr(ctx, t, "user_principal_name", Some(u)).await?;
    }
    if let Some(p) = b.str("Password") {
        ctx.store
            .set_password_hashes(id, &(ctx.env.hash_password)(p), &(ctx.env.nt_hash)(p))
            .await?;
    }
    super::quota::apply_set_mailbox(ctx, id, &b).await?;
    super::retention::apply_set_mailbox(ctx, id, &b).await?;
    apply_attr_params(ctx, t, &b, &[]).await?;
    Ok(Out::none())
}

pub(crate) async fn get_mailbox(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    if b.switch("PublicFolder") {
        let objs = match ctx.store.public_account_id().await? {
            Some(id) => vec![pf_mailbox_obj(ctx, &ctx.store.account(id).await?)],
            None => Vec::new(),
        };
        return Ok(Out::table(objs, MAILBOX_VIEW));
    }
    let mut ts: Vec<Target> = if let Some(ident) = b.str("Identity") {
        vec![Target::Account(one_mailbox(ctx, &snap, &b).map_err(
            |e| {
                if e.0.contains("multiple") {
                    e
                } else {
                    lookup::miss_error(ctx, ident, Miss::Object)
                }
            },
        )?)]
    } else {
        select(ctx, &snap, &b, Scope::Mailbox, "Filter")?
    };
    let details = b.list("RecipientTypeDetails");
    if !details.is_empty() {
        ts.retain(|t| {
            snap.facts(*t)
                .is_some_and(|f| details.iter().any(|d| d == f.details))
        });
    }
    let size = result_size(&b, 1000);
    let ts = limit(ctx, ts, size);
    let db = ctx.store.database_defaults().await?;
    let objs = ts
        .iter()
        .filter_map(|t| {
            if let Target::Account(id) = t {
                mailbox_obj(ctx, &snap, *id, &db)
            } else {
                None
            }
        })
        .collect();
    Ok(Out::table(objs, MAILBOX_VIEW))
}

/// The recipients in scope that match `-Filter`, `-Anr` and `-OrganizationalUnit`, sorted by name.
pub(crate) fn select(
    ctx: &Ctx<'_>,
    snap: &Snapshot,
    b: &Bound,
    scope: Scope,
    filter_param: &str,
) -> Result<Vec<Target>, Error> {
    let expr = match b.str(filter_param) {
        Some(q) => parse_filter(filter_param, q)?,
        None => None,
    };
    let _ = ctx;
    let mut ts: Vec<Target> = snap
        .filter_recipients(expr.as_ref())
        .into_iter()
        .filter(|t| {
            snap.facts(*t)
                .is_some_and(|f| lookup::in_scope(snap, *t, &f, scope))
        })
        .collect();
    if let Some(anr) = b.str("Anr") {
        let a = anr.to_lowercase();
        ts.retain(|t| {
            snap.facts(*t).is_some_and(|f| {
                [&f.name, &f.display_name, &f.alias]
                    .iter()
                    .any(|s| s.to_lowercase().starts_with(&a))
                    || f.addresses
                        .iter()
                        .chain(f.external.iter())
                        .any(|x| x.to_lowercase().starts_with(&a))
                    || f.attrs
                        .get(attrs::FIRST_NAME)
                        .is_some_and(|v| v.to_lowercase().starts_with(&a))
                    || f.attrs
                        .get(attrs::LAST_NAME)
                        .is_some_and(|v| v.to_lowercase().starts_with(&a))
            })
        });
    }
    ts.sort_by_key(|t| {
        snap.facts(*t)
            .map(|f| f.name.to_lowercase())
            .unwrap_or_default()
    });
    Ok(ts)
}

pub(crate) async fn remove_mailbox(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = one_mailbox(ctx, &snap, &b)?;
    ctx.store.delete_account(id).await?;
    Ok(Out::none())
}

// ------------------------------------------------------------------------------------------ users

fn user_obj(ctx: &Ctx<'_>, snap: &Snapshot, t: Target) -> Option<Obj> {
    let mut o = recipient_obj(ctx, snap, t)?;
    // Get-User: RecipientType is `UserMailbox`, `MailUser`, ... and the user has no mail-only properties.
    o.props
        .retain(|(n, _)| !matches!(*n, "HiddenFromAddressListsEnabled"));
    Some(o)
}

pub(crate) async fn get_user(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let mut ts: Vec<Target> = if let Some(ident) = b.str("Identity") {
        vec![lookup::find_one(
            ctx,
            &snap,
            ident,
            Scope::User,
            Miss::Object,
            Many::Entries,
        )?]
    } else {
        select(ctx, &snap, &b, Scope::User, "Filter")?
    };
    let details = b.list("RecipientTypeDetails");
    if !details.is_empty() {
        ts.retain(|t| {
            snap.facts(*t)
                .is_some_and(|f| details.iter().any(|d| d == f.details))
        });
    }
    let size = result_size(&b, 1000);
    let ts = limit(ctx, ts, size);
    let mut objs = Vec::new();
    for t in &ts {
        let Some(o) = user_obj(ctx, &snap, *t) else {
            continue;
        };
        let policy = match t {
            Target::Account(id) => ctx.store.user_auth_policy(*id).await?,
            _ => None,
        };
        objs.push(o.with("AuthenticationPolicy", Cell::opt(policy.as_deref())));
    }
    Ok(Out::table(objs, NAME_TYPE))
}

pub(crate) async fn set_user(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let ident = b.str("Identity").unwrap_or_default();
    let t = lookup::find_one(ctx, &snap, ident, Scope::User, Miss::Object, Many::Entries)?;
    apply_person(ctx, &snap, t, &b).await?;
    Ok(Out::none())
}

/// `Set-User` / `Set-Contact`: name, display name, manager, notes, the person attributes.
async fn apply_person(ctx: &Ctx<'_>, snap: &Snapshot, t: Target, b: &Bound) -> Result<(), Error> {
    if let Some(name) = b.str("Name") {
        if lookup::name_taken(snap, name, Some(t)) {
            return Err(lookup::exists_error(ctx, name));
        }
        set_attr(ctx, t, attrs::NAME, Some(name)).await?;
    }
    if let Some(d) = b.str("DisplayName") {
        pin_name(ctx, snap, t).await?;
        match t {
            Target::Account(id) => ctx.store.set_display_name(id, d).await?,
            Target::Contact(id) => {
                ctx.store.update_contact(id, None, Some(d), None).await?;
            }
            _ => {}
        }
    }
    if b.has("Manager") {
        set_manager(ctx, snap, t, b.str("Manager")).await?;
    }
    if let (Some(p), Target::Account(id)) = (b.str("WindowsEmailAddress"), t) {
        let p = check_smtp(p)?;
        ctx.store.set_primary_address(id, &p).await?;
    }
    if let (Target::Account(id), true) = (t, b.has("AuthenticationPolicy")) {
        if b.is_null("AuthenticationPolicy") {
            ctx.store.set_user_auth_policy(id, None).await?;
        } else if let Some(v) = b.str("AuthenticationPolicy") {
            let name = super::oauth::find_policy(ctx, v).await?;
            ctx.store.set_user_auth_policy(id, Some(&name)).await?;
        }
    }
    if let (Some(u), Target::Account(_)) = (b.str("UserPrincipalName"), t) {
        set_attr(ctx, t, "user_principal_name", Some(u)).await?;
    }
    apply_attr_params(ctx, t, b, &["Name", "DisplayName"]).await
}

pub(crate) async fn get_recipient(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let mut ts: Vec<Target> = if let Some(ident) = b.str("Identity") {
        vec![lookup::find_one(
            ctx,
            &snap,
            ident,
            Scope::Recipient,
            Miss::Object,
            Many::Recipients,
        )?]
    } else {
        // With both given, the preview filter wins (observed on Exchange SE).
        let (param, query) = match (b.str("RecipientPreviewFilter"), b.str("Filter")) {
            (Some(q), _) => ("RecipientPreviewFilter", Some(q)),
            (None, q) => ("Filter", q),
        };
        let expr = match query {
            Some(q) => parse_filter(param, q)?,
            None => None,
        };
        let mut v = select_filtered(&snap, &b, expr.as_ref());
        v.retain(|t| {
            snap.facts(*t)
                .is_some_and(|f| lookup::in_scope(&snap, *t, &f, Scope::Recipient))
        });
        v
    };
    let types = b.list("RecipientType");
    if !types.is_empty() {
        ts.retain(|t| {
            snap.facts(*t).is_some_and(|f| {
                types
                    .iter()
                    .any(|ty| ty == crate::recipient_type::recipient_type_of(f.details))
            })
        });
    }
    let details = b.list("RecipientTypeDetails");
    if !details.is_empty() {
        ts.retain(|t| {
            snap.facts(*t)
                .is_some_and(|f| details.iter().any(|d| d == f.details))
        });
    }
    let size = result_size(&b, 1000);
    let ts = limit(ctx, ts, size);
    Ok(Out::table(
        ts.iter()
            .filter_map(|t| recipient_obj(ctx, &snap, *t))
            .collect(),
        NAME_TYPE,
    ))
}

fn select_filtered(snap: &Snapshot, b: &Bound, expr: Option<&crate::Expr>) -> Vec<Target> {
    let mut ts = snap.filter_recipients(expr);
    if let Some(anr) = b.str("Anr") {
        let a = anr.to_lowercase();
        ts.retain(|t| {
            snap.facts(*t).is_some_and(|f| {
                [&f.name, &f.display_name, &f.alias]
                    .iter()
                    .any(|s| s.to_lowercase().starts_with(&a))
                    || f.addresses.iter().any(|x| x.to_lowercase().starts_with(&a))
            })
        });
    }
    ts.sort_by_key(|t| {
        snap.facts(*t)
            .map(|f| f.name.to_lowercase())
            .unwrap_or_default()
    });
    ts
}

// ------------------------------------------------------------------------------------------ contacts

fn contact_obj(ctx: &Ctx<'_>, snap: &Snapshot, t: Target) -> Option<Obj> {
    recipient_obj(ctx, snap, t)
}

pub(crate) async fn new_contact(
    ctx: &mut Ctx<'_>,
    b: Bound,
    mail_user: bool,
) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let name = b.str("Name").unwrap_or_default().to_owned();
    if lookup::name_taken(&snap, &name, None) {
        return Err(lookup::exists_error(ctx, &name));
    }
    let external = check_smtp(b.str("ExternalEmailAddress").unwrap_or_default())?;
    if snap.resolve(&external).is_some() {
        return Err(lookup::address_taken_error(ctx, &snap, &external));
    }
    let display = b.str("DisplayName").unwrap_or(&name).to_owned();
    let c = ctx
        .store
        .create_contact_kind(&external, &display, mail_user)
        .await?;
    let t = Target::Contact(c.id);
    let alias = b
        .str("Alias")
        .map(str::to_owned)
        .unwrap_or_else(|| alias_of(&name));
    set_attr(ctx, t, attrs::NAME, Some(&name)).await?;
    set_attr(ctx, t, attrs::ALIAS, Some(&alias)).await?;
    for (param, attr) in [
        ("FirstName", attrs::FIRST_NAME),
        ("LastName", attrs::LAST_NAME),
        ("Initials", attrs::INITIALS),
    ] {
        if let Some(v) = b.str(param) {
            set_attr(ctx, t, attr, Some(v)).await?;
        }
    }
    let snap = ctx.snapshot().await?;
    Ok(Out::table(
        contact_obj(ctx, &snap, t).into_iter().collect(),
        CONTACT_VIEW,
    ))
}

fn scope_of(mail_user: bool) -> Scope {
    if mail_user {
        Scope::MailUser
    } else {
        Scope::Contact
    }
}

pub(crate) async fn set_contact(
    ctx: &mut Ctx<'_>,
    b: Bound,
    mail_user: bool,
) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let t = lookup::find_one(
        ctx,
        &snap,
        b.str("Identity").unwrap_or_default(),
        scope_of(mail_user),
        Miss::Object,
        Many::Entries,
    )?;
    let Target::Contact(id) = t else {
        return Ok(Out::none());
    };
    if let Some(name) = b.str("Name") {
        if lookup::name_taken(&snap, name, Some(t)) {
            return Err(lookup::exists_error(ctx, name));
        }
        set_attr(ctx, t, attrs::NAME, Some(name)).await?;
    }
    if let Some(alias) = b.str("Alias") {
        set_attr(ctx, t, attrs::ALIAS, Some(alias)).await?;
    }
    let external = match b.str("ExternalEmailAddress") {
        Some(e) => {
            let e = check_smtp(e)?;
            if let Some(other) = snap.resolve(&e)
                && !matches!(&other, crate::Recipient::Contact { id: cid, .. } if *cid == id)
            {
                return Err(lookup::address_taken_error(ctx, &snap, &e));
            }
            Some(e)
        }
        None => None,
    };
    if b.has("DisplayName") {
        pin_name(ctx, &snap, t).await?;
    }
    ctx.store
        .update_contact(
            id,
            external.as_deref(),
            b.str("DisplayName"),
            b.bool("HiddenFromAddressListsEnabled"),
        )
        .await?;
    apply_attr_params(ctx, t, &b, &[]).await?;
    Ok(Out::none())
}

pub(crate) async fn get_contact(
    ctx: &mut Ctx<'_>,
    b: Bound,
    mail_user: bool,
) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let ts = if let Some(ident) = b.str("Identity") {
        vec![lookup::find_one(
            ctx,
            &snap,
            ident,
            scope_of(mail_user),
            Miss::Object,
            Many::Entries,
        )?]
    } else {
        select(ctx, &snap, &b, scope_of(mail_user), "Filter")?
    };
    let size = result_size(&b, 1000);
    let ts = limit(ctx, ts, size);
    Ok(Out::table(
        ts.iter()
            .filter_map(|t| contact_obj(ctx, &snap, *t))
            .collect(),
        CONTACT_VIEW,
    ))
}

pub(crate) async fn remove_contact(
    ctx: &mut Ctx<'_>,
    b: Bound,
    mail_user: bool,
) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let t = lookup::find_one(
        ctx,
        &snap,
        b.str("Identity").unwrap_or_default(),
        scope_of(mail_user),
        Miss::Object,
        Many::Entries,
    )?;
    if let Target::Contact(id) = t {
        ctx.store.delete_contact(id).await?;
    }
    Ok(Out::none())
}
