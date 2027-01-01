//! `New-DkimSigningConfig`, `Get-DkimSigningConfig`, `Set-DkimSigningConfig`, `Rotate-DkimSigningConfig`: the DKIM keys that
//! sign outgoing mail.
//!
//! These cmdlets belong to Exchange Online; Exchange Server has none and no DKIM. Names, parameters and properties follow
//! their documentation. It does not publish the error texts, so the texts here are our own. The cloud has the administrator
//! publish two CNAME records that lead to TXT records of Microsoft; here they publish the TXT records themselves.

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::remotedomain::time;
use super::{BoxFut, Ctx, Error, Out};
use ex_store::dkim::{Canonicalization, DkimSet, PrivateKey, PublicKey, Selector, SigningConfig};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// What the cmdlets need of the DKIM code and the resolver. Both live in the SMTP crate, which this crate cannot reach
/// (`ex-smtp` sits above it), so the server hands them in with [`super::Env`].
pub trait DkimKeys: Send + Sync {
    /// A new RSA key of 2048 bits and the value of its TXT record.
    fn generate(&self) -> BoxFut<'_, Result<(PrivateKey, String), String>>;

    /// Whether `key` is a private key that can sign, and the one that the TXT record `value` belongs to.
    fn usable(&self, key: &PrivateKey, value: &str) -> bool;

    /// Whether DNS has the record `name` with the key that `value` names, and no other. `Err` says what is wrong, in text
    /// that can be shown on a terminal whatever the DNS answer was.
    fn published<'a>(&'a self, name: &'a str, value: &'a str) -> BoxFut<'a, Result<(), String>>;
}

const TABLE: &[&str] = &["Domain", "Enabled", "Status"];
/// The only size of a key. The cloud also has 1024, its default.
const KEY_BITS: u16 = 2048;
/// How long the old key signs after `Rotate-DkimSigningConfig`, as in the cloud: resolvers have forgotten an older answer for
/// the record of the new key by then.
const ROTATION_SECONDS: i64 = 96 * 3600;
/// How long a cmdlet waits for DNS, however many records it asks for.
const DNS_WAIT: Duration = Duration::from_secs(5);

fn dn(ctx: &Ctx<'_>, name: &str) -> String {
    let dc: Vec<String> = ctx.env.default_domain().split('.').map(|l| format!("DC={l}")).collect();
    format!("CN={name},CN=Dkim Signing Config,CN=Transport Settings,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}", dc.join(","))
}

/// A point in time in a message. The cmdlets show their dates in UTC, like the cloud.
fn utc(secs: i64) -> String {
    match time(secs, true) {
        Cell::Text(t) => t,
        _ => String::new(),
    }
}

/// The record to publish, one part per line so that it can be copied.
fn record_lines(c: &SigningConfig, s: Selector) -> String {
    format!("Name: {}\nType: TXT\nValue: {}", c.record_name(s), c.key(s).map_or("", |k| &k.record))
}

fn object(ctx: &Ctx<'_>, c: &SigningConfig, status: &str) -> Obj {
    let (one, two) = (c.selector1.as_ref(), c.selector2.as_ref());
    let record = |k: Option<&PublicKey>| Cell::opt(k.map(|k| k.record.as_str()));
    let size = |k: Option<&PublicKey>| k.map_or(Cell::Empty, |k| Cell::Int(i64::from(k.bits)));
    let (before, after) = c.rotation.as_ref().map_or((c.active, c.active), |r| (r.from, r.to));
    Obj::new()
        .with("Domain", Cell::text(&c.domain))
        .with("AdminDisplayName", Cell::text(&c.admin_display_name))
        .with("Selector1KeySize", size(one))
        // The names of records in the cloud's own zone: here the administrator publishes the keys themselves.
        .with("Selector1CNAME", Cell::Empty)
        .with("Selector1PublicKey", record(one))
        .with("Selector2KeySize", size(two))
        .with("Selector2CNAME", Cell::Empty)
        .with("Selector2PublicKey", record(two))
        .with("Enabled", Cell::Bool(c.enabled))
        .with("HeaderCanonicalization", Cell::text(c.header_canonicalization.name()))
        .with("BodyCanonicalization", Cell::text(c.body_canonicalization.name()))
        .with("Algorithm", Cell::text("RsaSHA256"))
        .with("Status", Cell::text(status))
        .with("KeyCreationTime", [one, two].into_iter().flatten().map(|k| k.created).max().map_or(Cell::Empty, |t| time(t, true)))
        .with("RotateOnDate", c.rotation.as_ref().map_or(Cell::Empty, |r| time(r.on, true)))
        .with("SelectorBeforeRotateOnDate", Cell::text(before.name()))
        .with("SelectorAfterRotateOnDate", Cell::text(after.name()))
        .with("Name", Cell::text(&c.domain))
        .with("DistinguishedName", Cell::text(dn(ctx, &c.domain)))
        .with("Identity", Cell::text(&c.domain))
        .with("Guid", Cell::text(&c.guid))
        .with("WhenChanged", time(c.changed, false))
        .with("WhenCreated", time(c.created, false))
        .with("WhenChangedUTC", time(c.changed, true))
        .with("WhenCreatedUTC", time(c.created, true))
        .with("OrganizationId", Cell::Empty)
        .with("Id", Cell::text(&c.domain))
        .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"))
}

/// The configuration with this name, distinguished name or GUID.
fn named<'s>(ctx: &Ctx<'_>, set: &'s DkimSet, ident: &str) -> Option<&'s SigningConfig> {
    set.configs.iter().find(|c| c.domain.eq_ignore_ascii_case(ident) || c.guid.eq_ignore_ascii_case(ident) || dn(ctx, &c.domain).eq_ignore_ascii_case(ident))
}

fn find(ctx: &Ctx<'_>, set: &DkimSet, ident: &str) -> Result<SigningConfig, Error> {
    named(ctx, set, ident).cloned().ok_or_else(|| Error::new(format!("The operation couldn't be performed because object '{}' couldn't be found on '{}'.", visible(ident), ctx.env.hostname)))
}

/// Characters that a terminal acts on or that change the order of the text around them: with them a value could fake lines of
/// output.
fn unprintable(c: char) -> bool {
    c.is_control() || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Text of a caller in our own messages.
fn visible(text: &str) -> String {
    text.chars().map(|c| if unprintable(c) { c.escape_default().to_string() } else { c.to_string() }).collect()
}

/// The `AdminDisplayName` given, which every later listing shows.
fn display_name(b: &Bound) -> Result<String, Error> {
    let name = b.str("AdminDisplayName").unwrap_or_default();
    if name.contains(unprintable) {
        return Err(Error::new("The AdminDisplayName can't contain control characters, such as line breaks or those that change the direction of text.").with_param("AdminDisplayName"));
    }
    Ok(name.to_owned())
}

fn keys(ctx: &Ctx<'_>) -> Result<Arc<dyn DkimKeys>, Error> {
    ctx.env.dkim.clone().ok_or_else(|| Error::new("DKIM signing isn't available here."))
}

/// The stored configurations. A private key that cannot sign for its record counts as damaged.
async fn load(ctx: &Ctx<'_>, keys: &dyn DkimKeys) -> Result<DkimSet, Error> {
    let mut set = (*ctx.store.load_dkim().await?).clone();
    set.check(None, |k, v| keys.usable(k, v));
    Ok(set)
}

/// What is wrong with a private key that [`DkimSet::private_key`] does not give.
fn fault(set: &DkimSet, c: &SigningConfig, s: Selector) -> &'static str {
    if set.is_damaged(c, s) { "damaged" } else { "missing" }
}

/// A change that leaves damaged private keys as they are should not look as if all were well.
fn warn_damaged(ctx: &mut Ctx<'_>, set: &DkimSet) {
    let damaged = set.damaged();
    if !damaged.is_empty() {
        ctx.warn(format!("Stored DKIM private keys are damaged and count as missing: {}. This command doesn't change them. Restore them from a backup, or make new ones with Rotate-DkimSigningConfig -Force.", damaged.join(", ")));
    }
}

/// When nobody can read the record of the private keys, an administrator has to decide first: a backup, or new keys for all
/// domains. Until then only the repair goes on, and what turns signing off.
fn readable(set: &DkimSet) -> Result<(), Error> {
    if !set.unreadable() {
        return Ok(());
    }
    Err(Error::new("The stored DKIM private keys are damaged as a whole, so the DKIM signing configurations can't be changed. Restore the store from a backup, or run Rotate-DkimSigningConfig -Force for each domain to make new keys. Set-DkimSigningConfig -Enabled $false works all the same."))
}

fn key_size(b: &Bound) -> Result<(), Error> {
    match b.int("KeySize") {
        None => Ok(()),
        Some(n) if n == i64::from(KEY_BITS) => Ok(()),
        Some(1024) => Err(Error::new("A key of 1024 bits can't be used: RFC 8301 asks signers for at least 2048 bits, and this server's cryptographic library doesn't sign with less. Leave out KeySize, or use 2048.").with_param("KeySize")),
        Some(n) => Err(Error::new(format!("The key size {n} isn't supported. Leave out KeySize, or use 2048.")).with_param("KeySize")),
    }
}

/// A signature speaks for exactly one domain, so that one must be ours by name or as a sub-domain. What only the `*` domain
/// accepts is relayed for others.
fn must_be_accepted(ctx: &Ctx<'_>, set: &ex_store::accepted_domains::DomainSet, domain: &str) -> Result<(), Error> {
    if set.best_match(domain).is_some_and(|d| !d.is_star()) {
        return Ok(());
    }
    Err(Error::new(format!("The domain {domain} isn't an accepted domain on '{}'. Only mail from an accepted domain is signed.", ctx.env.hostname)))
}

async fn accepted(ctx: &Ctx<'_>) -> Result<ex_store::accepted_domains::DomainSet, Error> {
    let all = crate::transport::accepteddomain::load_all(ctx.store, &ctx.env.domains).await?;
    Ok(ex_store::accepted_domains::DomainSet::new(all, String::new()))
}

fn canonicalization(b: &Bound, param: &str) -> Option<Canonicalization> {
    b.str(param).map(|v| if v.eq_ignore_ascii_case("Simple") { Canonicalization::Simple } else { Canonicalization::Relaxed })
}

async fn published(keys: &dyn DkimKeys, name: &str, record: &str) -> Result<(), String> {
    tokio::time::timeout(DNS_WAIT, keys.published(name, record)).await.unwrap_or_else(|_| Err("the DNS server did not answer in time".into()))
}

async fn generate(keys: &dyn DkimKeys) -> Result<(PublicKey, PrivateKey), Error> {
    let (private, record) = keys.generate().await.map_err(Error::new)?;
    Ok((PublicKey { record, bits: KEY_BITS, created: chrono::Utc::now().timestamp() }, private))
}

pub(crate) async fn new_config(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let keys = keys(ctx)?;
    let raw = b.str("DomainName").unwrap_or_default();
    let domain = raw.strip_suffix('.').unwrap_or(raw).to_ascii_lowercase();
    if !ex_core::config::is_dns_name(&domain) || !domain.contains('.') {
        return Err(Error::new(format!("\"{}\" isn't a domain name. Give one domain without wildcards; an internationalized one in its xn-- form.", visible(raw))).with_param("DomainName"));
    }
    let admin_display_name = display_name(&b)?;
    key_size(&b)?;
    must_be_accepted(ctx, &accepted(ctx).await?, &domain)?;
    let exists = || Error::new(format!("A DKIM signing configuration for {domain} already exists."));
    let set = load(ctx, &*keys).await?;
    if named(ctx, &set, &domain).is_some() {
        return Err(exists());
    }
    readable(&set)?;
    let (public, private) = generate(&*keys).await?;
    let mut c = SigningConfig::new(&domain, public);
    c.admin_display_name = admin_display_name;
    c.header_canonicalization = canonicalization(&b, "HeaderCanonicalization").unwrap_or_default();
    c.body_canonicalization = canonicalization(&b, "BodyCanonicalization").unwrap_or_default();
    ctx.store.update_dkim(|s| s.add(c.clone(), private)).await.map_err(|e| if matches!(e, ex_store::Error::Conflict(_)) { exists() } else { e.into() })?;
    warn_damaged(ctx, &set);
    // Nobody can have published a key that was made just now, so there is nothing to ask DNS.
    let asked = if b.bool("Enabled") == Some(true) { "The configuration was created with Enabled False, because the record of its new key can't be in DNS yet. " } else { "" };
    ctx.warn(format!("{asked}Mail from {domain} isn't signed yet. Publish this DNS record, then run Set-DkimSigningConfig -Identity {domain} -Enabled $true\n{}", record_lines(&c, c.active)));
    Ok(Out::table(vec![object(ctx, &c, "CnameMissing")], TABLE))
}

pub(crate) async fn get_config(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let keys = keys(ctx)?;
    let set = load(ctx, &*keys).await?;
    // Documented for the cloud: an identity that does not exist gives all objects, as if there were none.
    let found: Vec<&SigningConfig> = match b.str("Identity").and_then(|i| named(ctx, &set, i)) {
        Some(c) => vec![c],
        None => set.configs.iter().collect(),
    };
    // All records at once, so that a DNS that does not answer costs the time of one.
    let mut asked = tokio::task::JoinSet::new();
    for (i, c) in found.iter().enumerate() {
        for s in std::iter::once(c.active).chain(c.pending().map(|r| r.to)) {
            let Some(k) = c.key(s) else { continue };
            let (keys, name, record, next) = (keys.clone(), c.record_name(s), k.record.clone(), s != c.active);
            asked.spawn(async move { ((i, next), published(&*keys, &name, &record).await) });
        }
    }
    let mut answers = HashMap::new();
    while let Some(a) = asked.join_next().await {
        answers.extend(a.ok());
    }
    let mut answer = |i: usize, next: bool| answers.remove(&(i, next)).unwrap_or_else(|| Err("the record could not be checked".into()));
    let now = chrono::Utc::now().timestamp();
    let mut objs = Vec::new();
    for (i, c) in found.into_iter().enumerate() {
        let status = if c.key(c.active).is_none() || set.private_key(c, c.active).is_none() {
            let fault = fault(&set, c, c.active);
            // The one exception: a server that had read the key before it was damaged.
            let unless = if c.enabled && fault == "damaged" { ", unless the running server still has the key in memory; then that ends when it stops" } else { "" };
            ctx.warn(format!("The key of {} for {domain} is {fault} in the store; the mail from this domain isn't signed{unless}. Rotate-DkimSigningConfig -Identity {domain} -Force makes a new one.", c.active.name(), domain = c.domain));
            "NoDKIMKeys"
        } else if let Err(e) = answer(i, false) {
            ctx.warn(format!("The DNS record {} isn't right: {e}.", c.record_name(c.active)));
            "CnameMissing"
        } else {
            "Valid"
        };
        if let Some(r) = c.pending()
            && set.private_key(c, r.to).is_none()
        {
            ctx.warn(format!("The next key of {domain}, of {}, is {} in the store, so it can't take over. Rotate-DkimSigningConfig -Identity {domain} -Force makes another one.", r.to.name(), fault(&set, c, r.to), domain = c.domain));
        } else if let Some(r) = c.pending()
            && let Err(e) = answer(i, true)
        {
            let when = if r.on <= now {
                format!("{} was to take over on {} (UTC), and {} goes on signing until the record is found", r.to.name(), utc(r.on), r.from.name())
            } else {
                format!("{} takes over on {} (UTC) if the record is found", r.to.name(), utc(r.on))
            };
            ctx.warn(format!("The DNS record of the next key, {}, isn't right: {e}. {when}.", c.record_name(r.to)));
        }
        // After a theft signing waits for the new key, and nothing turns it on again by itself.
        if let Some(r) = c.rotation.as_ref().filter(|_| !c.enabled && c.pending().is_none()) {
            ctx.warn(format!("{} has taken over for {domain}, but signing is turned off and the mail from this domain isn't signed. Set-DkimSigningConfig -Identity {domain} -Enabled $true turns it on.", r.to.name(), domain = c.domain));
        }
        objs.push(object(ctx, c, status));
    }
    Ok(Out::table(objs, TABLE))
}

pub(crate) async fn set_config(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let keys = keys(ctx)?;
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let admin_display_name = display_name(&b)?;
    loop {
        let set = load(ctx, &*keys).await?;
        let c = find(ctx, &set, &ident)?;
        // After a theft signing must stop, whatever else is wrong. This writes the settings alone.
        if b.bool("Enabled") != Some(false) {
            readable(&set)?;
        }
        let confirmed = if b.bool("Enabled") == Some(true) {
            must_be_accepted(ctx, &accepted(ctx).await?, &c.domain)?;
            let key = c.key(c.active).filter(|_| set.private_key(&c, c.active).is_some()).ok_or_else(|| Error::new(format!("DKIM signing for {} can't be enabled: the key of {} is {} in the store. Rotate-DkimSigningConfig -Force makes a new one.", c.domain, c.active.name(), fault(&set, &c, c.active))))?;
            // A revoked record of a stolen key must stay revoked.
            let wait = match c.pending() {
                Some(r) => format!("{} takes over on {} (UTC), or later when its record is found. Enable signing after that.", r.to.name(), utc(r.on)),
                None => "Rotate-DkimSigningConfig -Force makes a new key.".to_owned(),
            };
            let wait = format!("\nIf that record was revoked, don't publish it again: {wait}");
            published(&*keys, &c.record_name(c.active), &key.record)
                .await
                .map_err(|e| Error::new(format!("DKIM signing for {} can't be enabled, because its DNS record isn't right: {e}. Publish this record and try again; a new record can take a while to be seen everywhere.\n{}{wait}", c.domain, record_lines(&c, c.active))))?;
            Some(key.record.clone())
        } else {
            None
        };
        // `None`: another key signs by now than the one DNS confirmed, or that one was damaged meanwhile, so the question has to be asked again.
        let changed = ctx
            .store
            .update_dkim(|s| {
                s.check(Some(&c.guid), |k, v| keys.usable(k, v));
                let gone = s.private_key(&c, c.active).is_none();
                let c = s.configs.iter_mut().find(|o| o.guid == c.guid).ok_or(ex_store::Error::NotFound)?;
                if confirmed.as_ref().is_some_and(|r| gone || c.key(c.active).is_none_or(|k| k.record != *r)) {
                    return Ok(None);
                }
                let before = c.clone();
                if let Some(v) = b.bool("Enabled") {
                    c.enabled = v;
                }
                if b.has("AdminDisplayName") {
                    c.admin_display_name = admin_display_name.clone();
                }
                if let Some(v) = canonicalization(&b, "HeaderCanonicalization") {
                    c.header_canonicalization = v;
                }
                if let Some(v) = canonicalization(&b, "BodyCanonicalization") {
                    c.body_canonicalization = v;
                }
                let changed = *c != before;
                if changed {
                    c.changed = chrono::Utc::now().timestamp();
                }
                Ok(Some(changed))
            })
            .await?;
        match changed {
            Some(true) => {
                warn_damaged(ctx, &set);
                return Ok(Out::none());
            }
            Some(false) => {
                ctx.warn(format!("The command completed successfully but no settings of '{}' have been modified.", c.domain));
                return Ok(Out::none());
            }
            None => {}
        }
    }
}

/// Which key `Rotate-DkimSigningConfig` makes.
#[derive(Clone, Copy, PartialEq)]
enum Change {
    /// The first step of a rotation: a key for the selector that does not sign.
    Next,
    /// Another one for the selector that waits.
    Waiting,
    /// Another one for the selector that should sign, whose private key is missing or damaged.
    Lost,
}

/// What a new key is for now, or why none may be made. `-Force` is ours, the cloud has nothing like it: without it a waiting
/// key that was stolen, or that can never take over, would block every further change, and a disabled configuration could not get
/// a new key.
fn change(set: &DkimSet, c: &SigningConfig, force: bool) -> Result<Change, String> {
    let no = |why: String| Err(format!("The DKIM keys of {} can't be rotated, because {why}", c.domain));
    if set.private_key(c, c.active).is_none() {
        return if force { Ok(Change::Lost) } else { no(format!("the key of {} is {} in the store. With -Force the command makes another one for this selector and turns signing off until its record is published.", c.active.name(), fault(set, c, c.active))) };
    }
    if let Some(r) = c.pending() {
        return if force {
            Ok(Change::Waiting)
        } else {
            no(format!("a rotation is under way: {to} takes over from {} on {} (UTC), or later when its DNS record is found. With -Force the command makes another key for {to}, and the four days start again.", r.from.name(), utc(r.on), to = r.to.name()))
        };
    }
    // With -Force also while signing is off: after a theft the administrator has turned it off and revoked the record, and must
    // not have to publish the stolen key again for this.
    if !c.enabled && !force { no("signing isn't enabled for the domain. With -Force the command makes the next key all the same.".into()) } else { Ok(Change::Next) }
}

pub(crate) async fn rotate_config(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let keys = keys(ctx)?;
    key_size(&b)?;
    let force = b.switch("Force");
    let set = load(ctx, &*keys).await?;
    let c = find(ctx, &set, b.str("Identity").unwrap_or_default())?;
    change(&set, &c, force).map_err(Error::new)?;
    let (public, private) = generate(&*keys).await?;
    let on = public.created + ROTATION_SECONDS;
    // Asked again under the lock: another cmdlet may have been faster. The key it made must not be replaced by -Force either,
    // since its administrator was just told to publish it.
    let (what, now) = ctx
        .store
        .update_dkim(|s| {
            s.check(Some(&c.guid), |k, v| keys.usable(k, v));
            let now = s.configs.iter().find(|o| o.guid == c.guid).ok_or(ex_store::Error::NotFound)?;
            let what = change(s, now, force).map_err(ex_store::Error::Refused)?;
            if (now.active, &now.rotation, &now.selector1, &now.selector2) != (c.active, &c.rotation, &c.selector1, &c.selector2) {
                return Err(ex_store::Error::Refused(format!("The DKIM keys of {} were changed by another command at the same time. Look at them with Get-DkimSigningConfig, and run the command again if it is still needed.", c.domain)));
            }
            match what {
                Change::Next => s.begin_rotation(&c.guid, public, private, on),
                Change::Waiting => s.replace_pending(&c.guid, public, private, on),
                Change::Lost => s.replace_active(&c.guid, public, private),
            };
            s.configs.iter().find(|o| o.guid == c.guid).cloned().map(|now| (what, now)).ok_or(ex_store::Error::NotFound)
        })
        .await?;
    if set.unreadable() {
        let others: Vec<&str> = set.configs.iter().filter(|o| o.guid != c.guid).map(|o| o.domain.as_str()).collect();
        if !others.is_empty() {
            ctx.warn(format!("The stored private keys were damaged as a whole and are replaced by a new record with this key alone. Run the same command for the other domains too: {}.", others.join(", ")));
        }
    } else if let Ok(now) = load(ctx, &*keys).await {
        // Without the one this command has just replaced. The change is made, so an error here must not hide its record.
        warn_damaged(ctx, &now);
    }
    if what == Change::Lost {
        if let Some(r) = c.pending() {
            ctx.warn(format!("The key that waited, of {}, is dropped. If its DNS record {} is published, remove it or revoke it with the value v=DKIM1; p=", r.to.name(), c.record_name(r.to)));
        }
        ctx.warn(format!(
            "The key of {} was {} in the store, so there is a new one, and mail from {domain} isn't signed until it is published. Replace the DNS record by this one, then run Set-DkimSigningConfig -Identity {domain} -Enabled $true\n{}",
            now.active.name(),
            fault(&set, &c, c.active),
            record_lines(&now, now.active),
            domain = now.domain,
        ));
        return Ok(Out::none());
    }
    let (from, to) = (c.active, c.active.other());
    let publish = if c.key(to).is_some() { format!("Replace the DNS record of {} by this one", to.name()) } else { "Publish this DNS record".into() };
    // Disabled after a theft: then the record of the old key has to go, not to stay.
    let meanwhile = if now.enabled { format!("; until then {} goes on signing, and its record must stay", from.name()) } else { format!("; signing is turned off for the domain. Once {} has taken over, run Set-DkimSigningConfig -Identity {} -Enabled $true", to.name(), now.domain) };
    ctx.warn(format!(
        "{publish}. {to} takes over from {from} on {} (UTC), or later when the record is found{meanwhile}.\n{}",
        utc(on),
        record_lines(&now, to),
        to = to.name(),
        from = from.name(),
    ));
    Ok(Out::none())
}
