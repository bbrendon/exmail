//! `Get-RemoteDomain`, `New-RemoteDomain`, `Set-RemoteDomain`, `Remove-RemoteDomain`.
//!

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::{Ctx, Error, Out};
use crate::transport::remotedomain::{self, RemoteDomain};

/// `exchange.format.ps1xml` table of `DomainContentConfig` (lab `Get-RemoteDomain | ft`).
const TABLE: &[&str] = &["Name", "DomainName", "AllowedOOFType"];

fn not_found(ctx: &Ctx<'_>, ident: &str) -> Error {
    Error::new(format!("The operation couldn't be performed because object '{ident}' couldn't be found on '{}'.", ctx.env.hostname))
}

/// The DN in "already exists" errors (`DomainContentConfig.ParentPath`: `CN=Internet Message Formats,CN=Global Settings`).
fn dn(ctx: &Ctx<'_>, name: &str) -> String {
    let dc: Vec<String> = ctx.env.default_domain().split('.').map(|l| format!("DC={l}")).collect();
    format!("CN={name},CN=Internet Message Formats,CN=Global Settings,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}", dc.join(","))
}

fn exists(ctx: &Ctx<'_>, name: &str) -> Error {
    Error::new(format!("Active Directory operation failed on {}. The object '{}' already exists.", ctx.env.hostname, dn(ctx, name)))
}

/// `ADIdParameter` on the object name: `*` and `?` wildcards, case-insensitive.
pub(crate) fn name_matches(pattern: &str, name: &str) -> bool {
    fn go(p: &[char], n: &[char]) -> bool {
        match p.first() {
            None => n.is_empty(),
            Some('*') => (0..=n.len()).any(|i| go(&p[1..], &n[i..])),
            Some('?') => !n.is_empty() && go(&p[1..], &n[1..]),
            Some(c) => n.first().is_some_and(|x| x.eq_ignore_ascii_case(c)) && go(&p[1..], &n[1..]),
        }
    }
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    go(&p, &n)
}

fn find(ctx: &Ctx<'_>, all: &[RemoteDomain], ident: &str) -> Result<usize, Error> {
    // `RemoteDomainIdParameter` (an `ADIdParameter`): the name or the GUID.
    all.iter().position(|d| d.name.eq_ignore_ascii_case(ident) || d.guid.eq_ignore_ascii_case(ident)).ok_or_else(|| not_found(ctx, ident))
}

/// A `DateTime?` the way the shell prints it (`12/7/2026 5:00:00 AM`), local or UTC.
pub(crate) fn time(secs: i64, utc: bool) -> Cell {
    const F: &str = "%-m/%-d/%Y %-I:%M:%S %p";
    match chrono::DateTime::from_timestamp(secs, 0) {
        Some(t) if utc => Cell::text(t.format(F).to_string()),
        Some(t) => Cell::text(t.with_timezone(&chrono::Local).format(F).to_string()),
        None => Cell::Empty,
    }
}

fn object(ctx: &Ctx<'_>, d: &RemoteDomain) -> Obj {
    let unlimited = |n: Option<u32>| n.map_or(Cell::text("Unlimited"), |n| Cell::Int(i64::from(n)));
    Obj::new()
        .with("DomainName", Cell::text(&d.domain_name))
        .with("IsInternal", Cell::Bool(d.is_internal()))
        .with("TargetDeliveryDomain", Cell::Bool(d.target_delivery_domain))
        .with("ByteEncoderTypeFor7BitCharsets", Cell::text(&d.byte_encoder_type_for_7bit_charsets))
        .with("CharacterSet", Cell::text(&d.character_set))
        .with("NonMimeCharacterSet", Cell::text(&d.non_mime_character_set))
        .with("AllowedOOFType", Cell::text(d.allowed_oof_type()))
        .with("AutoReplyEnabled", Cell::Bool(d.auto_reply_enabled))
        .with("AutoForwardEnabled", Cell::Bool(d.auto_forward_enabled))
        .with("DeliveryReportEnabled", Cell::Bool(d.delivery_report_enabled))
        .with("NDREnabled", Cell::Bool(d.ndr_enabled))
        .with("MeetingForwardNotificationEnabled", Cell::Bool(d.meeting_forward_notification_enabled))
        .with("ContentType", Cell::text(&d.content_type))
        .with("DisplaySenderName", Cell::Bool(d.display_sender_name))
        .with("PreferredInternetCodePageForShiftJis", Cell::text(&d.preferred_internet_code_page_for_shift_jis))
        .with("RequiredCharsetCoverage", d.required_charset_coverage.map_or(Cell::Empty, |n| Cell::Int(i64::from(n))))
        .with("TNEFEnabled", d.tnef_enabled.map_or(Cell::Empty, Cell::Bool))
        .with("LineWrapSize", unlimited(d.line_wrap_size))
        .with("TrustedMailOutboundEnabled", Cell::Bool(d.trusted_mail_outbound_enabled))
        .with("TrustedMailInboundEnabled", Cell::Bool(d.trusted_mail_inbound_enabled))
        .with("UseSimpleDisplayName", Cell::Bool(d.use_simple_display_name))
        .with("NDRDiagnosticInfoEnabled", Cell::Bool(d.ndr_diagnostic_info_enabled))
        .with("MessageCountThreshold", Cell::Int(i64::from(d.message_count_threshold)))
        // The `ADConfigurationObject` tail in the order of the lab's `Get-AcceptedDomain | fl`
        // (analysis/live/config-server.txt); `DomainContentConfigSchema` is `Exchange2007` (0.1 (8.0.535.0)).
        .with("AdminDisplayName", Cell::Empty)
        .with("ExchangeVersion", Cell::text("0.1 (8.0.535.0)"))
        .with("Name", Cell::text(&d.name))
        .with("DistinguishedName", Cell::text(dn(ctx, &d.name)))
        .with("Identity", Cell::text(&d.name))
        .with("Guid", Cell::text(&d.guid))
        .with("ObjectCategory", Cell::text(format!("{}/Configuration/Schema/ms-Exch-Domain-Content-Config", ctx.env.default_domain())))
        .with("ObjectClass", Cell::multi(["top", "msExchDomainContentConfig"]))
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

fn out_of_range(param: &str, v: i64, range: &str) -> Error {
    Error::new(format!("Cannot bind parameter '{param}' to the target. Exception setting \"{param}\": \"The property, ({v}), is out of range. The valid range is from {range}.\""))
}

/// `DomainContentConfig.CharacterSetSetter` / `NonMimeCharacterSetSetter`: a name of the list, kept in lower case.
fn charset(b: &Bound, param: &str) -> Result<Option<String>, Error> {
    match b.str(param) {
        None if b.has(param) => Ok(Some(String::new())),
        None => Ok(None),
        Some(v) if remotedomain::valid_charset(v) => Ok(Some(v.to_ascii_lowercase())),
        Some(v) => Err(Error::new(remotedomain::invalid_charset_text(v))),
    }
}

/// Applies the settings both cmdlets share (the `DomainContentConfig` properties), validated like the schema does.
fn apply(d: &mut RemoteDomain, b: &Bound) -> Result<(), Error> {
    if let Some(v) = charset(b, "CharacterSet")? {
        d.character_set = v;
    }
    if let Some(v) = charset(b, "NonMimeCharacterSet")? {
        d.non_mime_character_set = v;
    }
    if let Some(v) = b.str("AllowedOOFType") {
        d.set_allowed_oof_type(v);
    }
    // `IsInternal` after `AllowedOOFType`: both live in the same flags, the explicit one wins.
    if let Some(v) = b.bool("IsInternal") {
        d.set_is_internal(v);
    }
    for (param, field) in [
        ("AutoReplyEnabled", &mut d.auto_reply_enabled),
        ("AutoForwardEnabled", &mut d.auto_forward_enabled),
        ("DeliveryReportEnabled", &mut d.delivery_report_enabled),
        ("NDREnabled", &mut d.ndr_enabled),
        ("MeetingForwardNotificationEnabled", &mut d.meeting_forward_notification_enabled),
        ("DisplaySenderName", &mut d.display_sender_name),
        ("TrustedMailOutboundEnabled", &mut d.trusted_mail_outbound_enabled),
        ("TrustedMailInboundEnabled", &mut d.trusted_mail_inbound_enabled),
        ("UseSimpleDisplayName", &mut d.use_simple_display_name),
        ("NDRDiagnosticInfoEnabled", &mut d.ndr_diagnostic_info_enabled),
    ] {
        if let Some(v) = b.bool(param) {
            *field = v;
        }
    }
    if let Some(v) = b.str("ContentType") {
        d.content_type = v.to_owned();
    }
    if let Some(v) = b.str("ByteEncoderTypeFor7BitCharsets") {
        d.byte_encoder_type_for_7bit_charsets = v.to_owned();
    }
    if let Some(v) = b.str("PreferredInternetCodePageForShiftJis") {
        d.preferred_internet_code_page_for_shift_jis = v.to_owned();
    }
    if b.has("TNEFEnabled") {
        d.tnef_enabled = b.bool("TNEFEnabled");
    }
    // `RequiredCharsetCoverage`: `RangedValueConstraint<int>(0, 100)`, `$null` clears it.
    if b.is_null("RequiredCharsetCoverage") {
        d.required_charset_coverage = None;
    } else if let Some(n) = b.int("RequiredCharsetCoverage") {
        if !(0..=100).contains(&n) {
            return Err(out_of_range("RequiredCharsetCoverage", n, "0 to 100"));
        }
        d.required_charset_coverage = Some(n as u32);
    }
    // `LineWrapSize`: `RangedUnlimitedConstraint<int>(1, 132)`.
    match b.int("LineWrapSize") {
        Some(-1) => d.line_wrap_size = None,
        Some(n) if (1..=132).contains(&n) => d.line_wrap_size = Some(n as u32),
        Some(n) => return Err(out_of_range("LineWrapSize", n, "1 to 132 or unlimited")),
        None => {}
    }
    // `MessageCountThreshold`: `RangedValueConstraint<int>(0, int.MaxValue)`.
    if let Some(n) = b.int("MessageCountThreshold") {
        if !(0..=i64::from(i32::MAX)).contains(&n) {
            return Err(out_of_range("MessageCountThreshold", n, "0 to 2147483647"));
        }
        d.message_count_threshold = n as u32;
    }
    Ok(())
}

/// `NewRemoteDomain.ValidateNoDuplicates`: another domain with the same name, with or without `*.`.
fn no_duplicates(all: &[RemoteDomain], d: &RemoteDomain, skip: Option<usize>) -> Result<(), Error> {
    let bare = d.domain_name.strip_prefix("*.").unwrap_or(&d.domain_name);
    let star = format!("*.{bare}");
    if all.iter().enumerate().any(|(i, o)| Some(i) != skip && (o.domain_name == bare || o.domain_name == star)) {
        return Err(Error::new(format!("The remote domain {bare} already exists.")));
    }
    Ok(())
}

pub(crate) async fn get_remote_domain(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let all = remotedomain::load_all(ctx.store).await?;
    let found: Vec<&RemoteDomain> = match b.str("Identity") {
        Some(i) if i.contains(['*', '?']) => all.iter().filter(|d| name_matches(i, &d.name)).collect(),
        Some(i) => vec![&all[find(ctx, &all, i)?]],
        None => all.iter().collect(),
    };
    Ok(Out::table(found.into_iter().map(|d| object(ctx, d)).collect(), TABLE))
}

pub(crate) async fn new_remote_domain(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let name = b.str("Name").unwrap_or_default().to_owned();
    let raw = b.str("DomainName").unwrap_or_default();
    let domain = remotedomain::parse_domain_name(raw).map_err(|e| {
        Error::new(format!("Cannot process argument transformation on parameter 'DomainName'. Cannot convert value \"{raw}\" to type \"Microsoft.Exchange.Data.SmtpDomainWithSubdomains\". Error: \"{e}\""))
    })?;
    let mut all = remotedomain::edit_all(ctx.store).await?;
    // `NewRemoteDomain.InternalValidate`: at most 200 domains (`LimitRemoteDomains`), then the duplicate check.
    if all.len() >= remotedomain::MAX_REMOTE_DOMAINS {
        return Err(Error::new(format!(
            "The Remote Domain can't be created because the maximum number of Remote Domains already exists. The maximum number is {}.",
            remotedomain::MAX_REMOTE_DOMAINS
        )));
    }
    let d = RemoteDomain::new(&name, &domain);
    no_duplicates(&all, &d, None)?;
    if all.iter().any(|o| o.name.eq_ignore_ascii_case(&name)) {
        return Err(exists(ctx, &name));
    }
    all.push(d);
    remotedomain::save_all(ctx.store, &all).await?;
    Ok(Out::table(vec![object(ctx, all.last().unwrap_or(&RemoteDomain::default()))], TABLE))
}

pub(crate) async fn set_remote_domain(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = remotedomain::edit_all(ctx.store).await?;
    let pos = find(ctx, &all, &ident)?;
    let mut d = all[pos].clone();
    apply(&mut d, &b)?;
    if let Some(n) = b.str("Name") {
        if n != d.name && all.iter().enumerate().any(|(i, o)| i != pos && o.name.eq_ignore_ascii_case(n)) {
            return Err(exists(ctx, n));
        }
        d.name = n.to_owned();
    }
    // `SetRemoteDomain.InternalValidate`: the duplicate check, then TargetDeliveryDomain on a wildcard domain.
    no_duplicates(&all, &d, Some(pos))?;
    let target = b.bool("TargetDeliveryDomain");
    if target == Some(true) && (d.includes_subdomains() || d.is_star()) {
        return Err(Error::new(format!("TargetDeliveryDomain can't be set to $true for the remote domain {}, because it has a wildcard character.", d.domain_name)));
    }
    // `InternalProcessRecord`: only one domain is the target delivery domain.
    if let Some(t) = target {
        if t && !d.target_delivery_domain {
            for o in all.iter_mut() {
                o.target_delivery_domain = false;
            }
        }
        d.target_delivery_domain = t;
    }
    d.changed = chrono::Utc::now().timestamp();
    all[pos] = d;
    remotedomain::save_all(ctx.store, &all).await?;
    Ok(Out::none())
}

pub(crate) async fn remove_remote_domain(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = remotedomain::edit_all(ctx.store).await?;
    let pos = find(ctx, &all, &ident)?;
    // `RemoveRemoteDomain.InternalProcessRecord`.
    if all[pos].is_star() {
        return Err(Error::new("The default remote domain can't be removed."));
    }
    all.remove(pos);
    remotedomain::save_all(ctx.store, &all).await?;
    Ok(Out::none())
}
