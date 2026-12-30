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
    let mut o = super::mailtip::with_cells(snap, Target::Account(id), recipient_obj(ctx, snap, Target::Account(id))?);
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
    o = storage_props(o, snap, Target::Account(id)).with("IsInactiveMailbox", Cell::Bool(false));
    let quotas = ex_store::MailboxQuotas::from_attrs(|n| f.attrs.get(n).map(String::as_str));
    o = super::quota::mailbox_props(o, &quotas, db);
    o = o.with("RetentionPolicy", Cell::opt(f.attrs.get(crate::retention::POLICY_NAME_ATTR).map(String::as_str)));
    // The properties of `MailboxSchema`/`ADRecipientSchema` exmail keeps no value for show their schema defaults: the
    // `LitigationHoldDuration` `Unlimited` and the default
    // policies every mailbox gets when it is created. Read by the ECP mailbox features page (`MailboxService` `MailboxFeatures`).
    let limits = crate::mailboxlimits::MailboxLimits::from_attrs(&f.attrs);
    o = o
        .with("MaxSendSize", Cell::text(ex_store::Limit(limits.max_send).to_string()))
        .with("MaxReceiveSize", Cell::text(ex_store::Limit(limits.max_receive).to_string()))
        .with("RecipientLimits", Cell::text(limits.recipients.map_or_else(|| "Unlimited".to_owned(), |n| n.to_string())))
        .with("LitigationHoldDate", hold_date(f.attrs.get(ex_store::quota::attrs::LITIGATION_HOLD_DATE)))
        .with("LitigationHoldDuration", Cell::text("Unlimited"))
        .with("LitigationHoldOwner", Cell::opt(f.attrs.get(ex_store::quota::attrs::LITIGATION_HOLD_OWNER).map(String::as_str)))
        .with("RetentionUrl", Cell::opt(f.attrs.get(super::quota::RETENTION_URL_ATTR).map(String::as_str)))
        .with("RetentionComment", Cell::opt(f.attrs.get(super::quota::RETENTION_COMMENT_ATTR).map(String::as_str)))
        .with("RetentionHoldEnabled", Cell::Bool(f.attrs.get(crate::retention::HOLD_ATTR).is_some_and(|v| v == "true")))
        .with("StartDateForRetentionHold", hold_date(f.attrs.get(crate::retention::HOLD_START_ATTR)))
        .with("EndDateForRetentionHold", hold_date(f.attrs.get(crate::retention::HOLD_END_ATTR)))
        .with("SharingPolicy", Cell::text("Default Sharing Policy"))
        .with("RoleAssignmentPolicy", Cell::text(crate::rbac_model::DEFAULT_POLICY))
        .with("AddressBookPolicy", Cell::Empty)
;
    o = super::restrictions::props(ctx, snap, id, o);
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
    let snap = ctx.snapshot().await?;
    Ok(Out::table(vec![pf_mailbox_obj(ctx, &snap, &ctx.store.account(acc.id).await?)], MAILBOX_VIEW))
}

/// The public folder mailbox is not part of the directory snapshot (it is not a recipient of the address lists), so its object is
/// built from the account.
fn pf_mailbox_obj(ctx: &Ctx<'_>, snap: &Snapshot, a: &ex_store::Account) -> Obj {
    let server = ctx.env.hostname.split('.').next().unwrap_or(&ctx.env.hostname).to_owned();
    Obj::new()
        .with("Identity", Cell::text(ctx.env.identity(&a.display_name)))
        .with("Guid", Cell::text(snap.object_guid(Target::Account(a.id)).to_string()))
        .with("OrganizationalUnit", Cell::text(format!("{}/Users", ctx.env.default_domain())))
        .with("Database", Cell::text(snap.database_name()))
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
    // exmail keeps no password expiry: `$false` is what the
    // parameter's absence means, `$true` cannot be honoured.
    if b.bool("ResetPasswordOnNextLogon") == Some(true) {
        return Err(Error::new("The parameter ResetPasswordOnNextLogon is not supported by this server.").with_param("ResetPasswordOnNextLogon"));
    }
    super::ou::check(ctx, &b)?;
    super::archive::check_database(ctx, &b, "Database").await?;
    super::archive::check_database(ctx, &b, "ArchiveDatabase").await?;
    let mobile_policy = super::mobilepolicy::resolve_assignment(ctx, &b).await?;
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
    if let Some(Some(pol)) = &mobile_policy {
        crate::mobilepolicy::assign(ctx.store, acc.id, Some(pol)).await?;
    }
    let t = Target::Account(acc.id);
    if b.switch("Archive") {
        super::archive::new_mailbox_archive(ctx, acc.id, if display.is_empty() { &name } else { &display }).await?;
    }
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

/// The public folder mailbox `-PublicFolder` names (exmail has one, the hierarchy mailbox).
async fn pf_mailbox(ctx: &mut Ctx<'_>, b: &Bound) -> Result<ex_store::Account, Error> {
    let ident = b.str("Identity").unwrap_or_default();
    if let Some(id) = ctx.store.public_account_id().await? {
        let a = ctx.store.account(id).await?;
        let alias = a.primary_address.split('@').next().unwrap_or_default();
        let leaf = ident.rsplit(['/', '\\']).next().unwrap_or(ident);
        let guid = ctx.snapshot().await?.object_guid(Target::Account(id)).to_string();
        if [a.display_name.as_str(), a.primary_address.as_str(), alias, &guid].iter().any(|x| x.eq_ignore_ascii_case(ident) || x.eq_ignore_ascii_case(leaf)) {
            return Ok(a);
        }
    }
    Err(lookup::miss_error(ctx, ident, Miss::Object))
}

fn limit_values(b: &Bound) -> Result<Vec<(&'static str, Option<String>)>, Error> {
    use crate::mailboxlimits::{MAX_RECEIVE, MAX_SEND, RECIPIENTS};
    let mut out = Vec::new();
    for (param, key) in [("MaxSendSize", MAX_SEND), ("MaxReceiveSize", MAX_RECEIVE)] {
        if let Some(v) = b.str(param) {
            out.push((key, super::transportconfig::size(param, v)?.map(|n| n.to_string())));
        } else if b.is_null(param) {
            out.push((key, None));
        }
    }
    if let Some(n) = b.int("RecipientLimits") {
        if n > i64::from(i32::MAX) {
            return Err(Error::new(format!(
                "Cannot bind parameter 'RecipientLimits' to the target. Exception setting \"RecipientLimits\": \"The property, ({n}), is out of range. The valid range is from 0 to 2147483647 or unlimited.\""
            )));
        }
        out.push((RECIPIENTS, (n >= 0).then(|| n.to_string())));
    }
    Ok(out)
}

pub(crate) async fn set_mailbox(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    // exmail has no address book policies: `$null` / empty is what there is, a name is not found (lab text).
    if let Some(p) = b.str("AddressBookPolicy").filter(|p| !p.is_empty()) {
        return Err(Error::new(format!("Exchange address book policy \"{p}\" was not found. Make sure you have typed the policy name correctly.")).with_param("AddressBookPolicy"));
    }
    if b.switch("PublicFolder") {
        let a = pf_mailbox(ctx, &b).await?;
        if let Some(d) = b.str("DisplayName").or(b.str("Name")) {
            ctx.store.set_display_name(a.id, d).await?;
        }
        return Ok(Out::none());
    }
    let snap = ctx.snapshot().await?;
    let id = one_mailbox(ctx, &snap, &b)?;
    let a = snap
        .account(id)
        .ok_or_else(|| Error::new("mailbox vanished"))?
        .clone();
    let t = Target::Account(id);
    let restrictions = super::restrictions::resolve(ctx, &snap, id, &b)?;
    // Before anything is saved: a value out of range refuses the whole command.
    let limits = limit_values(&b)?;
    let old = b.str("OldPassword").filter(|p| !p.is_empty());
    let new = b.str("NewPassword").filter(|p| !p.is_empty());
    if new.is_some() && b.str("Password").is_some_and(|p| !p.is_empty()) {
        return Err(Error::new("The \"NewPassword\" and \"Password\" parameters can't be specified at the same time."));
    }
    if old.is_some() != new.is_some() {
        return Err(Error::new("In order to change a password both the OldPassword and NewPassword parameters are required."));
    }
    if let (Some(old), Some(new)) = (old, new) {
        crate::password::change(ctx.store, id, old, new).await.map_err(Error::new)?;
    }
    super::mailtip::apply(ctx, &snap, t, &b).await?;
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
            // With `@{..}` an address another administrator added meanwhile stays.
            let known = super::common::is_replaced(&b, "EmailAddresses") || std::iter::once(&a.address).chain(&a.aliases).any(|x| x.eq_ignore_ascii_case(&existing));
            if known && !want.iter().any(|(_, x)| x.eq_ignore_ascii_case(&existing)) {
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
    restrictions.save(ctx, t).await?;
    for (key, value) in limits {
        set_attr(ctx, t, key, value.as_deref()).await?;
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
        let stored = a.attrs.get(attrs::RESOURCE_CUSTOM).map(String::as_str);
        set_attr_list(ctx, t, attrs::RESOURCE_CUSTOM, stored, (!v.is_empty()).then(|| v.join("\n")).as_deref(), Some('\n'), super::common::is_replaced(&b, "ResourceCustom"), None).await?;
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
    super::archive::apply_set_mailbox(ctx, id, &b).await?;
    super::retention::apply_set_mailbox(ctx, id, &b).await?;
    super::moderation::apply(ctx, &snap, t, &b).await?;
    apply_attr_params(ctx, t, &b, &[]).await?;
    Ok(Out::none())
}

/// The stored hold date in the server's time zone. A hold enabled before exmail kept the date has none, and stays empty.
fn hold_date(stored: Option<&String>) -> Cell {
    stored.and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map_or(Cell::Empty, |d| {
        Cell::text(d.with_timezone(&chrono::Local).format("%-m/%-d/%Y %-I:%M:%S %p").to_string())
    })
}

pub(crate) async fn get_mailbox(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    if b.switch("PublicFolder") {
        let objs = match ctx.store.public_account_id().await? {
            Some(id) => vec![pf_mailbox_obj(ctx, &snap, &ctx.store.account(id).await?)],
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
    filter_found(&snap, &b, Scope::Mailbox, &mut ts)?;
    let details = b.list("RecipientTypeDetails");
    if !details.is_empty() {
        ts.retain(|t| {
            snap.facts(*t)
                .is_some_and(|f| details.iter().any(|d| d == f.details))
        });
    }
    identity_hit(ctx, &b, &ts)?;
    let size = result_size(&b, 1000);
    let ts = limit(ctx, ts, size);
    let db = ctx.store.database_defaults().await?;
    let db_name = ctx.store.dir_meta(ex_store::quota::db_keys::NAME).await?.unwrap_or_else(|| "Mailbox Database".to_owned());
    let mut objs = Vec::new();
    for t in &ts {
        if let Target::Account(id) = t
            && let Some(o) = mailbox_obj(ctx, &snap, *id, &db)
        {
            let link = ctx.store.archive_of(*id).await?;
            let o = match snap.facts(*t) {
                Some(f) => super::archive::mailbox_props(o, &f, link.as_ref(), &db_name),
                None => o,
            };
            objs.push(o);
        }
    }
    Ok(Out::table(objs, MAILBOX_VIEW))
}

/// The recipients in scope that match `-Filter`, `-Anr` and `-OrganizationalUnit`, sorted by name.
/// `-Filter`, `-RecipientTypeDetails` and the like also narrow what `-Identity` finds, and nothing left is an error.
// GetObjectWithIdentityTaskBase.InternalProcessRecord (`ManagementObjectNotFoundException` when nothing is written).
pub(crate) fn filter_found(snap: &Snapshot, b: &Bound, scope: Scope, ts: &mut Vec<Target>) -> Result<(), Error> {
    let expr = match b.str("Filter") {
        Some(q) if scope == Scope::Mailbox => parse_filter_in("Filter", q, &crate::props::MailboxSchema)?,
        Some(q) => parse_filter("Filter", q)?,
        None => None,
    };
    if let (Some(_), Some(e)) = (b.str("Identity"), &expr) {
        let hits = snap.filter_recipients(Some(e));
        ts.retain(|t| hits.contains(t));
    }
    Ok(())
}

pub(crate) fn identity_hit(ctx: &Ctx<'_>, b: &Bound, ts: &[Target]) -> Result<(), Error> {
    match b.str("Identity") {
        Some(i) if ts.is_empty() => Err(lookup::miss_error(ctx, i, Miss::Object)),
        _ => Ok(()),
    }
}

pub(crate) fn select(
    ctx: &Ctx<'_>,
    snap: &Snapshot,
    b: &Bound,
    scope: Scope,
    filter_param: &str,
) -> Result<Vec<Target>, Error> {
    let expr = match b.str(filter_param) {
        Some(q) if scope == Scope::Mailbox => parse_filter_in(filter_param, q, &crate::props::MailboxSchema)?,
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
    if b.set == "StoreMailboxIdentity" {
        return super::disconnected::remove_by_store_identity(ctx, &b).await;
    }
    if b.switch("PublicFolder") {
        let a = pf_mailbox(ctx, &b).await?;
        let root = ctx.store.public_root().await?;
        let folders = ctx.store.folders(a.id).await?;
        if folders.iter().any(|f| f.parent_id == Some(root.id) && f.role().is_none()) {
            // `-Force` skips the check in Exchange, which keeps the removed mailbox for its retention time. exmail cannot keep
            // it, so it does not take the switch then: refused like a parameter the role does not give.
            if b.switch("Force") {
                return Err(Error::new("A parameter cannot be found that matches parameter name 'Force'."));
            }
            return Err(Error::new("The public folder mailbox contains folders. Please remove them before removing the mailbox. You can find resident folders in a mailbox by using Get-PublicFolder command."));
        }
        ctx.store.delete_public_account().await?;
        return Ok(Out::none());
    }
    let snap = ctx.snapshot().await?;
    let id = one_mailbox(ctx, &snap, &b)?;
    block_litigation_hold(ctx, &snap, &b, id, "remove").await?;
    super::disconnected::remove(ctx, id, b.bool("Permanent") == Some(true)).await
}

/// Refuses to remove or disable a mailbox on litigation hold without `-IgnoreLegalHold`.
pub(crate) async fn block_litigation_hold(ctx: &Ctx<'_>, snap: &Snapshot, b: &Bound, id: i64, verb: &str) -> Result<(), Error> {
    if !b.switch("IgnoreLegalHold") && ctx.store.hold(id).await?.litigation {
        let name = lookup::identity_of(ctx, snap, Target::Account(id));
        return Err(Error::new(format!("Exchange can't {verb} the mailbox \"{name}\" because it is on litigation hold.")));
    }
    Ok(())
}

// ------------------------------------------------------------------------------------------ users

fn user_obj(ctx: &Ctx<'_>, snap: &Snapshot, t: Target) -> Option<Obj> {
    let mut o = recipient_obj(ctx, snap, t)?;
    // Get-User: RecipientType is `UserMailbox`, `MailUser`, ... and the user has no mail-only properties.
    o.props
        .retain(|(n, _)| !matches!(*n, "HiddenFromAddressListsEnabled" | "EmailAddressPolicyEnabled"));
    let reports: Vec<String> = snap
        .direct_reports(t)
        .into_iter()
        .map(|r| lookup::identity_of(ctx, snap, r))
        .collect();
    let o = with_upn(snap, t, o.with("DirectReports", Cell::multi(reports)));
    Some(o.with("ResetPasswordOnNextLogon", Cell::Bool(false)))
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
    filter_found(&snap, &b, Scope::User, &mut ts)?;
    let details = b.list("RecipientTypeDetails");
    if !details.is_empty() {
        ts.retain(|t| {
            snap.facts(*t)
                .is_some_and(|f| details.iter().any(|d| d == f.details))
        });
    }
    identity_hit(ctx, &b, &ts)?;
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
    filter_found(&snap, &b, Scope::Recipient, &mut ts)?;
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
    identity_hit(ctx, &b, &ts)?;
    let size = result_size(&b, 1000);
    let ts = limit(ctx, ts, size);
    let props = b.list("Properties");
    let blank_name = b.str("Identity").is_none() && !props.is_empty() && !props.iter().flat_map(|p| p.split(',')).any(|p| p.trim().eq_ignore_ascii_case("Name"));
    Ok(Out::table(
        ts.iter()
            .filter_map(|t| recipient_obj(ctx, &snap, *t).map(|o| (*t, o)))
            .map(|(t, o)| archive_props(storage_props(o, &snap, t), &snap, t))
            .map(|mut o| {
                if blank_name {
                    for (n, c) in &mut o.props {
                        if n.eq_ignore_ascii_case("Name") {
                            *c = Cell::Text(String::new());
                        }
                    }
                }
                o
            })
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
    // A mail contact or mail user accepts mail from anyone: `RequireSenderAuthenticationEnabled` is false.
    recipient_obj(ctx, snap, t).map(|o| with_upn(snap, t, o.with("RequireSenderAuthenticationEnabled", Cell::Bool(false))))
}

fn with_upn(snap: &Snapshot, t: Target, o: Obj) -> Obj {
    match snap.facts(t) {
        Some(f) if f.details == "MailUser" => o.with("UserPrincipalName", Cell::opt(f.attrs.get("user_principal_name").map(String::as_str))),
        _ => o,
    }
}

pub(crate) async fn new_contact(
    ctx: &mut Ctx<'_>,
    b: Bound,
    mail_user: bool,
) -> Result<Out, Error> {
    // exmail's mail user
    // is a directory entry without a sign-in: the password is required (as in Exchange) and not kept.
    super::ou::check(ctx, &b)?;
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
    if mail_user {
        let upn = match b.str("UserPrincipalName") {
            Some(u) => check_smtp(u)?,
            None => {
                let domain = ctx.env.default_domain().to_owned();
                let local = alias_of(&name).to_lowercase();
                let mut cand = format!("{local}@{domain}");
                let mut n = 1;
                let taken = |c: &str| {
                    snap.filter_recipients(None).into_iter().filter_map(|t| snap.facts(t)).any(|f| f.attrs.get("user_principal_name").is_some_and(|u| u.eq_ignore_ascii_case(c)))
                };
                while snap.resolve(&cand).is_some() || taken(&cand) {
                    n += 1;
                    cand = format!("{local}{n}@{domain}");
                }
                cand
            }
        };
        set_attr(ctx, t, "user_principal_name", Some(&upn)).await?;
    }
    let alias = b
        .str("Alias")
        .map(str::to_owned)
        .unwrap_or_else(|| alias_of(&name));
    set_attr(ctx, t, attrs::NAME, Some(&name)).await?;
    set_attr(ctx, t, attrs::ALIAS, Some(&alias)).await?;
    // A recipient without an explicit primary address follows the default address policy.
    if b.str("PrimarySmtpAddress").is_none() {
        set_attr(ctx, t, crate::objprops::POLICIES_INCLUDED, Some("{26491cfc-9e50-4857-861b-0cb8df22b5d7}")).await?;
    }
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
        contact_obj(ctx, &snap, t).map(|o| super::mailtip::with_cells(&snap, t, o)).into_iter().collect(),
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
    super::mailtip::apply(ctx, &snap, t, &b).await?;
    if let Some(name) = b.str("Name") {
        if lookup::name_taken(&snap, name, Some(t)) {
            return Err(lookup::exists_error(ctx, name));
        }
        set_attr(ctx, t, attrs::NAME, Some(name)).await?;
    }
    if let Some(alias) = b.str("Alias") {
        set_attr(ctx, t, attrs::ALIAS, Some(alias)).await?;
    }
    // exmail's contact
    // has its external address only: the primary SMTP entry becomes the external address and secondary SMTP addresses are refused.
    let from_list = match b.multi("EmailAddresses") {
        Some(m) => {
            let now = snap.facts(t).and_then(|f| f.external.clone()).map(|e| format!("SMTP:{e}")).into_iter().collect();
            let wanted = apply_multi(now, m);
            if wanted.iter().filter(|w| w.starts_with("SMTP:")).count() > 1 || wanted.iter().any(|w| w.starts_with("smtp:")) {
                return Err(Error::new("Secondary SMTP addresses of a mail contact or mail user are not supported by this server.").with_param("EmailAddresses"));
            }
            wanted.iter().find(|w| w.starts_with("SMTP:")).map(|w| w[5..].to_owned())
        }
        None => None,
    };
    let external = match b.str("ExternalEmailAddress").map(str::to_owned).or(from_list) {
        Some(e) => {
            let e = check_smtp(&e)?;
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

/// `Get-Contact`: the contacts of the organization.
/// exmail has mail contacts only. A mailbox or mail user is not a contact (lab: "couldn't be found").
pub(crate) async fn get_plain_contact(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let mut ts = if let Some(ident) = b.str("Identity") {
        vec![lookup::find_one(ctx, &snap, ident, Scope::Contact, Miss::Object, Many::Entries)?]
    } else {
        select(ctx, &snap, &b, Scope::Contact, "Filter")?
    };
    filter_found(&snap, &b, Scope::Contact, &mut ts)?;
    identity_hit(ctx, &b, &ts)?;
    let size = result_size(&b, 1000);
    let ts = limit(ctx, ts, size);
    let direct = |t: Target| Cell::multi(snap.direct_reports(t).into_iter().map(|r| lookup::identity_of(ctx, &snap, r)).collect::<Vec<_>>());
    Ok(Out::table(ts.iter().filter_map(|t| contact_obj(ctx, &snap, *t).map(|o| o.with("DirectReports", direct(*t)))).collect(), &["Name"]))
}

/// `Set-Contact`: the person attributes of a contact.
pub(crate) async fn set_plain_contact(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let ident = b.str("Identity").unwrap_or_default();
    let t = lookup::find_one(ctx, &snap, ident, Scope::Contact, Miss::Object, Many::Entries)?;
    apply_person(ctx, &snap, t, &b).await?;
    Ok(Out::none())
}

pub(crate) async fn get_contact(
    ctx: &mut Ctx<'_>,
    b: Bound,
    mail_user: bool,
) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let mut ts = if let Some(ident) = b.str("Identity") {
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
    filter_found(&snap, &b, scope_of(mail_user), &mut ts)?;
    identity_hit(ctx, &b, &ts)?;
    let size = result_size(&b, 1000);
    let ts = limit(ctx, ts, size);
    Ok(Out::table(
        ts.iter()
            .filter_map(|t| contact_obj(ctx, &snap, *t).map(|o| super::mailtip::with_cells(&snap, *t, o)))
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
