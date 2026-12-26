//! `Get-ActiveSyncOrganizationSettings`, `Set-ActiveSyncOrganizationSettings` and `New-`, `Get-`, `Set-`,
//! `Remove-ActiveSyncDeviceAccessRule`: the device access rules and default access level `ex-eas` evaluates on every
//! request (see [`crate::activesync`]).
//!
//! The device filtering parameters of `Set-ActiveSyncOrganizationSettings` are not modelled.

use super::args::Bound;
use super::common::apply_multi;
use super::fmt::{Cell, Obj};
use super::{Ctx, Error, Out};
use crate::activesync::{self, AccessLevel, Characteristic, Rule};
use std::hash::{Hash, Hasher};

/// The default table of `Get-ActiveSyncDeviceAccessRule` (not lab-verified).
const RULE_VIEW: &[&str] = &["Name", "QueryString", "Characteristic", "AccessLevel"];

fn store_err(e: ex_store::Error) -> Error {
    Error::new(format!(
        "The ActiveSync device access settings can't be read or written: {e}"
    ))
}

fn config_dn(ctx: &Ctx<'_>, leaf: &str) -> String {
    let dc: Vec<String> = ctx
        .env
        .default_domain()
        .split('.')
        .map(|l| format!("DC={l}"))
        .collect();
    format!(
        "{leaf}CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}",
        dc.join(",")
    )
}

fn domain_canonical(ctx: &Ctx<'_>) -> String {
    format!("{}/Configuration", ctx.env.default_domain())
}

fn org_object(ctx: &Ctx<'_>, o: &activesync::OrgSettings) -> Obj {
    Obj::new()
        .with(
            "DefaultAccessLevel",
            Cell::text(o.default_access_level.name()),
        )
        .with("UserMailInsert", Cell::text(o.user_mail_insert.clone()))
        .with(
            "AllowAccessForUnSupportedPlatform",
            Cell::Bool(o.allow_access_for_unsupported_platform),
        )
        .with(
            "AllowRMSSupportForUnenlightenedApps",
            Cell::Bool(o.allow_rms_support_for_unenlightened_apps),
        )
        .with(
            "AdminMailRecipients",
            Cell::multi(o.admin_mail_recipients.iter().cloned()),
        )
        .with(
            "OtaNotificationMailInsert",
            Cell::text(o.ota_notification_mail_insert.clone()),
        )
        .with("DeviceFiltering", Cell::Empty)
        .with("Name", Cell::text("Mobile Mailbox Settings"))
        .with("IsIntuneManaged", Cell::Bool(false))
        .with("HasAzurePremiumSubscription", Cell::Bool(false))
        .with("OtherWellKnownObjects", Cell::multi(Vec::<String>::new()))
        .with("AdminDisplayName", Cell::Empty)
        .with("ExchangeVersion", Cell::text("0.10 (14.0.100.0)"))
        .with(
            "DistinguishedName",
            Cell::text(config_dn(ctx, "CN=Mobile Mailbox Settings,")),
        )
        .with("Identity", Cell::text("Mobile Mailbox Settings"))
        .with("Guid", Cell::text(o.guid.clone()))
        .with(
            "ObjectCategory",
            Cell::text(format!(
                "{}/Schema/ms-Exch-Mobile-Mailbox-Settings",
                domain_canonical(ctx)
            )),
        )
        .with(
            "ObjectClass",
            Cell::multi(["top", "msExchMobileMailboxSettings"]),
        )
        .with("OrganizationId", Cell::Empty)
        .with("Id", Cell::text("Mobile Mailbox Settings"))
        .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"))
}

pub(crate) async fn get_org_settings(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    if let Some(i) = b.str("Identity")
        && !i.eq_ignore_ascii_case("Mobile Mailbox Settings")
    {
        return Err(not_found(ctx, i));
    }
    let o = activesync::load_org(ctx.store).await.map_err(store_err)?;
    Ok(Out::list(vec![org_object(ctx, &o)]))
}

pub(crate) async fn set_org_settings(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    if let Some(i) = b.str("Identity")
        && !i.eq_ignore_ascii_case("Mobile Mailbox Settings")
    {
        return Err(not_found(ctx, i));
    }
    let mut o = activesync::edit_org(ctx.store).await.map_err(store_err)?;
    if let Some(l) = b.str("DefaultAccessLevel").and_then(AccessLevel::parse) {
        o.default_access_level = l;
    }
    if let Some(v) = b.str("UserMailInsert") {
        o.user_mail_insert = v.to_owned();
    }
    if let Some(v) = b.bool("AllowAccessForUnSupportedPlatform") {
        o.allow_access_for_unsupported_platform = v;
    }
    if let Some(v) = b.bool("AllowRMSSupportForUnenlightenedApps") {
        o.allow_rms_support_for_unenlightened_apps = v;
    }
    if let Some(v) = b.str("OtaNotificationMailInsert") {
        o.ota_notification_mail_insert = v.to_owned();
    }
    if let Some(m) = b.multi("AdminMailRecipients") {
        for a in m.replace.iter().flatten().chain(&m.add) {
            if !a.contains('@') || a.starts_with('@') || a.ends_with('@') || a.contains(' ') {
                return Err(Error::new(format!(
                    "Cannot process argument transformation on parameter 'AdminMailRecipients'. Cannot convert value \"{a}\" to type \"Microsoft.Exchange.Data.SmtpAddress\". Error: \"{a} isn't a valid SMTP address.\""
                )));
            }
        }
        o.admin_mail_recipients = apply_multi(std::mem::take(&mut o.admin_mail_recipients), m);
    }
    super::common::mark_replaced(&b, &mut o, &[("AdminMailRecipients", "/admin_mail_recipients".into())]);
    activesync::save_org(ctx.store, &o)
        .await
        .map_err(store_err)?;
    Ok(Out::none())
}

fn not_found(ctx: &Ctx<'_>, ident: &str) -> Error {
    Error::new(format!(
        "The operation couldn't be performed because object '{ident}' couldn't be found on '{}'.",
        ctx.env.hostname
    ))
}

fn rule_object(ctx: &Ctx<'_>, r: &Rule) -> Obj {
    let when = chrono::DateTime::parse_from_rfc3339(&r.created).ok();
    let local = |d: Option<chrono::DateTime<chrono::FixedOffset>>, utc: bool| match d {
        Some(d) if utc => Cell::text(
            d.with_timezone(&chrono::Utc)
                .format("%-m/%-d/%Y %-I:%M:%S %p")
                .to_string(),
        ),
        Some(d) => Cell::text(
            d.with_timezone(&chrono::Local)
                .format("%-m/%-d/%Y %-I:%M:%S %p")
                .to_string(),
        ),
        None => Cell::Empty,
    };
    Obj::new()
        .with("QueryString", Cell::text(r.query_string.clone()))
        .with("Characteristic", Cell::text(r.characteristic.name()))
        .with("AccessLevel", Cell::text(r.access_level.name()))
        .with("Name", Cell::text(r.name.clone()))
        .with("AdminDisplayName", Cell::Empty)
        .with("ExchangeVersion", Cell::text("0.10 (14.0.100.0)"))
        .with(
            "DistinguishedName",
            Cell::text(config_dn(
                ctx,
                &format!("CN={},CN=Mobile Mailbox Settings,", r.name),
            )),
        )
        .with("Identity", Cell::text(r.name.clone()))
        .with("Guid", Cell::text(r.guid.clone()))
        .with(
            "ObjectCategory",
            Cell::text(format!(
                "{}/Schema/ms-Exch-Device-Access-Rule",
                domain_canonical(ctx)
            )),
        )
        .with(
            "ObjectClass",
            Cell::multi(["top", "msExchDeviceAccessRule"]),
        )
        .with("WhenChanged", local(when, false))
        .with("WhenCreated", local(when, false))
        .with("WhenChangedUTC", local(when, true))
        .with("WhenCreatedUTC", local(when, true))
        .with("OrganizationId", Cell::Empty)
        .with("Id", Cell::text(r.name.clone()))
        .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"))
}

/// A GUID that is not the same twice (no RNG in this crate: a hash of the name, the clock and a counter).
fn new_guid(seed: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let h = |salt: u64| {
        let mut s = std::collections::hash_map::DefaultHasher::new();
        (salt, seed, now, n, std::process::id()).hash(&mut s);
        s.finish()
    };
    let (a, c) = (h(1), h(2));
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        (a >> 32) as u32,
        (a >> 16) as u16,
        a as u16 & 0x0fff,
        (c >> 48) as u16 & 0x3fff | 0x8000,
        c & 0xffff_ffff_ffff
    )
}

/// `<QueryString> (<Characteristic>)`, shortened to 64 characters with a hash.
fn rule_name(query: &str, c: Characteristic) -> String {
    let text = format!("{query} ({})", c.name());
    if text.chars().count() <= 64 {
        return text;
    }
    let mut s = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut s);
    let tail = format!("{} ({})", s.finish() as i32, c.name());
    let keep = 64usize.saturating_sub(tail.chars().count());
    format!("{}{tail}", text.chars().take(keep).collect::<String>())
}

fn find_rule<'a>(rules: &'a [Rule], ident: &str) -> Option<&'a Rule> {
    let ident = ident.trim();
    rules.iter().find(|r| {
        r.name.eq_ignore_ascii_case(ident)
            || r.guid.eq_ignore_ascii_case(ident.trim_matches(['{', '}']))
    })
}

pub(crate) async fn new_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let level = b
        .str("AccessLevel")
        .and_then(AccessLevel::parse)
        .unwrap_or_default();
    let characteristic = b
        .str("Characteristic")
        .and_then(Characteristic::parse)
        .unwrap_or(Characteristic::DeviceType);
    let query = b.str("QueryString").unwrap_or_default().to_owned();
    let name = rule_name(&query, characteristic);
    let mut rules = activesync::edit_rules(ctx.store).await.map_err(store_err)?;
    if rules.iter().any(|r| r.name.eq_ignore_ascii_case(&name)) {
        return Err(Error::new(format!(
            "Active Directory operation failed on {}. The object '{}' already exists.",
            ctx.env.hostname,
            config_dn(ctx, &format!("CN={name},CN=Mobile Mailbox Settings,"))
        )));
    }
    let rule = Rule {
        guid: new_guid(&name),
        name,
        characteristic,
        query_string: query,
        access_level: level,
        created: chrono::Utc::now().to_rfc3339(),
    };
    let obj = rule_object(ctx, &rule);
    rules.push(rule);
    activesync::save_rules(ctx.store, &rules)
        .await
        .map_err(store_err)?;
    Ok(Out::table(vec![obj], RULE_VIEW))
}

pub(crate) async fn get_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let rules = activesync::load_rules(ctx.store).await.map_err(store_err)?;
    let picked: Vec<&Rule> = if let Some(i) = b.str("Identity") {
        vec![find_rule(&rules, i).ok_or_else(|| not_found(ctx, i))?]
    } else {
        rules.iter().collect()
    };
    let objs: Vec<Obj> = picked.into_iter().map(|r| rule_object(ctx, r)).collect();
    Ok(Out::table(objs, RULE_VIEW))
}

pub(crate) async fn set_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut rules = activesync::edit_rules(ctx.store).await.map_err(store_err)?;
    let at = rules
        .iter()
        .position(|r| find_rule(std::slice::from_ref(r), &ident).is_some())
        .ok_or_else(|| not_found(ctx, &ident))?;
    if let Some(l) = b.str("AccessLevel").and_then(AccessLevel::parse) {
        rules[at].access_level = l;
    }
    activesync::save_rules(ctx.store, &rules)
        .await
        .map_err(store_err)?;
    Ok(Out::none())
}

pub(crate) async fn remove_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut rules = activesync::edit_rules(ctx.store).await.map_err(store_err)?;
    let at = rules
        .iter()
        .position(|r| find_rule(std::slice::from_ref(r), &ident).is_some())
        .ok_or_else(|| not_found(ctx, &ident))?;
    rules.remove(at);
    activesync::save_rules(ctx.store, &rules)
        .await
        .map_err(store_err)?;
    Ok(Out::none())
}
