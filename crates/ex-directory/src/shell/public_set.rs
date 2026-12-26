//! `Set-PublicFolder` (the folder's limits and read state) and `Set-MailPublicFolder`.
//!
//! `-Name`, `-Path`, `-MailEnabled` and
//! `-EformsLocaleId` are not offered.

use super::args::Bound;
use super::common::{apply_multi, check_smtp};
use super::public::Tree;
use super::quota::{fmt_timespan, parse_timespan};
use super::{Ctx, Error, Out, lookup};
use ex_store::pflimits::{self, PfLimits};
use ex_store::quota::DAY;
use ex_store::{Limit, format_size};
use std::time::Duration;

/// The largest `EnhancedTimeSpan` a limit takes, in days.
const MAX_DAYS: u64 = 24855;

fn bind_refused(param: &str, text: &str) -> Error {
    Error::new(format!("Cannot bind parameter '{param}' to the target. Exception setting \"{param}\": \"{text}\""))
}

/// `AgeLimit` / `RetainDeletedItemsFor` in seconds: `RangedNullableValueConstraint` (`min`..24855 days), then
/// `NullableEnhancedTimeSpanUnitConstraint` (whole days). Texts as the lab answers.
fn days_param(param: &str, text: &str, min: u64) -> Result<i32, Error> {
    let t = text.trim();
    let (negative, magnitude) = t.strip_prefix('-').map_or((false, t), |r| (true, r));
    // More than the longest limit no longer fits `parse_timespan`: the day count alone decides that it is out of range.
    let days = magnitude.split_once('.').map_or(magnitude, |(d, _)| d).parse::<u64>().ok().filter(|d| *d > MAX_DAYS && *d < 10_000_000);
    let d = match days {
        Some(days) => {
            let rest = magnitude.split_once('.').map_or(Ok(Duration::ZERO), |(_, r)| parse_timespan(param, r))?;
            Duration::from_secs(days * DAY) + rest
        }
        None => parse_timespan(param, magnitude)?,
    };
    if (negative && !d.is_zero()) || d < Duration::from_secs(min * DAY) || d > Duration::from_secs(MAX_DAYS * DAY) {
        let low = if min == 0 { "00:00:00".to_owned() } else { fmt_timespan(Duration::from_secs(min * DAY)) };
        let value = format!("{}{}", if negative { "-" } else { "" }, fmt_timespan(d));
        return Err(bind_refused(param, &format!("The property, ({value}), is out of range. The valid range is from {low} to {}.", fmt_timespan(Duration::from_secs(MAX_DAYS * DAY)))));
    }
    if d.as_secs() % DAY != 0 {
        return Err(bind_refused(param, &format!("The property value must be an integer multiple of the unit '1.00:00:00'. The current value is '{}'.", fmt_timespan(d))));
    }
    // 24855 days fit in the 32 bits of the store property.
    Ok(i32::try_from(d.as_secs()).unwrap_or(i32::MAX))
}

/// A quota in KB (-1 unlimited) within `min_kb..=max_kb`: `RangedNullableUnlimitedConstraint<ByteQuantifiedSize>`.
fn size_param(param: &str, text: &str, min_kb: u64, max_kb: u64) -> Result<i32, Error> {
    let l = Limit::parse(text).map_err(|_| {
        Error::new(format!(
            "Cannot process argument transformation on parameter '{param}'. Cannot convert value \"{text}\" to type \"Microsoft.Exchange.Data.Unlimited`1[Microsoft.Exchange.Data.ByteQuantifiedSize]\". Error: \"The string '{text}' isn't correctly formatted. It can contain a number with an optional unit specifier or the long ByteQuantifiedSize format. Examples include \"12345\", \"104 MB\", and \"1 KB\". Using the short format limits the string to 15 digits. However, the long format supports strings up to the maximum ByteQuantifiedSize value.\""
        ))
    })?;
    let Some(bytes) = l.0 else { return Ok(-1) };
    if bytes < min_kb * 1024 || bytes > max_kb * 1024 {
        return Err(bind_refused(param, &format!("The property, ({}), is out of range. The valid range is from {} to {}.", format_size(bytes), format_size(min_kb * 1024), format_size(max_kb * 1024))));
    }
    Ok(i32::try_from(bytes / 1024).unwrap_or(i32::MAX))
}

/// `Database.ValidateAscendingQuotas` for `IssueWarningQuota` and `ProhibitPostQuota` (unset and unlimited pass).
fn ascending(before: &PfLimits, after: &PfLimits) -> Result<(), Error> {
    let size = |kb: Option<i32>| kb.filter(|k| *k >= 0).map(|k| k as u64 * 1024);
    let (Some(warn), Some(post)) = (size(after.issue_warning_kb), size(after.prohibit_post_kb)) else {
        return Ok(());
    };
    if warn <= post {
        return Ok(());
    }
    let (w, p) = (format_size(warn), format_size(post));
    Err(Error::new(if before.issue_warning_kb != after.issue_warning_kb {
        format!("The value of property 'IssueWarningQuota' must be less than or equal to that of property 'ProhibitPostQuota'. IssueWarningQuota: '{w}', ProhibitPostQuota: '{p}'.")
    } else {
        format!("The value of property 'ProhibitPostQuota' must be greater than or equal to that of property 'IssueWarningQuota'. ProhibitPostQuota: '{p}', IssueWarningQuota: '{w}'.")
    }))
}

pub(crate) async fn set_public_folder(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    // The parameters bind before the task looks for the folder.
    let mut changes: Vec<(u32, Option<i32>)> = Vec::new();
    for (name, tag, min) in [("AgeLimit", pflimits::AGE_LIMIT, 1), ("RetainDeletedItemsFor", pflimits::RETENTION, 0)] {
        if b.is_null(name) {
            changes.push((tag, None));
        } else if let Some(v) = b.str(name) {
            changes.push((tag, Some(days_param(name, v, min)?)));
        }
    }
    for (name, tag, min, max) in [
        ("ProhibitPostQuota", pflimits::PROHIBIT_POST, 1, 2_147_483_647),
        ("IssueWarningQuota", pflimits::ISSUE_WARNING, 0, 2_147_483_647),
        ("MaxItemSize", pflimits::MAX_ITEM, 0, 2_097_151),
    ] {
        if b.is_null(name) {
            changes.push((tag, None));
        } else if let Some(v) = b.str(name) {
            changes.push((tag, Some(size_param(name, v, min, max)?)));
        }
    }
    if let Some(on) = b.bool("PerUserReadStateEnabled") {
        changes.push((pflimits::DISABLE_PER_USER_READ, Some(i32::from(!on))));
    }

    let tree = Tree::load(ctx).await?;
    let f = tree.find(b.str("Identity").unwrap_or_default())?;
    if f.id == tree.root.id {
        return Err(Error::new("Modification of the root folder '\\' is not allowed."));
    }
    let before = ctx.store.pf_limits(f.id).await?;
    let mut after = before;
    for &(tag, v) in &changes {
        match tag {
            pflimits::ISSUE_WARNING => after.issue_warning_kb = v,
            pflimits::PROHIBIT_POST => after.prohibit_post_kb = v,
            _ => {}
        }
    }
    ascending(&before, &after)?;
    let set: Vec<(u32, i32)> = changes.iter().filter_map(|&(t, v)| v.map(|v| (t, v))).collect();
    let delete: Vec<u32> = changes.iter().filter(|(_, v)| v.is_none()).map(|&(t, _)| t).collect();
    if !changes.is_empty() {
        // Each value is a property of its own, so writers of different values do not overwrite each other.
        ctx.store.set_pf_limits(f.id, &set, &delete).await?;
    }
    Ok(Out::none())
}

/// `Set-MailPublicFolder -EmailAddresses`: `SMTP:` marks the primary address, `smtp:` the others.
pub(crate) async fn set_mail_public_folder(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let tree = Tree::load(ctx).await?;
    let ident = b.str("Identity").unwrap_or_default();
    let f = tree.find(ident)?;
    let known = ctx.store.public_folder_addresses(f.id).await?;
    if known.is_empty() {
        return Err(Error::new(format!("The operation couldn't be performed because object '{ident}' couldn't be found.")));
    }
    let display = b.has("DisplayName").then(|| b.str("DisplayName").unwrap_or_default().to_owned());
    if let Some(d) = &display {
        let length = d.encode_utf16().count();
        let why = if length == 0 {
            Some("Property is too short: The minimum length is 1; the specified length is 0.".to_owned())
        } else if length > 256 {
            Some(format!("The length of the property is too long. The maximum length is 256 and the length of the value provided is {length}."))
        } else if d.trim() != d {
            Some(format!("The property \"DisplayName\" with value \"{d}\" is invalid. The value can't contain leading or trailing whitespace."))
        } else {
            None
        };
        if let Some(why) = why {
            return Err(Error::new(format!("Cannot bind parameter 'DisplayName' to the target. Exception setting \"DisplayName\": \"{why}\"")).with_param("DisplayName"));
        }
    }
    let Some(m) = b.multi("EmailAddresses") else {
        if let Some(d) = &display {
            ctx.store.set_public_folder_display_name(f.id, Some(d)).await?;
        }
        return Ok(Out::none());
    };
    let current = known.iter().enumerate().map(|(i, a)| format!("{}:{a}", if i == 0 { "SMTP" } else { "smtp" })).collect();
    let snap = ctx.snapshot().await?;
    let mut want: Vec<(bool, String)> = Vec::new();
    for w in apply_multi(current, m) {
        let address = check_smtp(&w)?;
        if !known.iter().any(|k| k.eq_ignore_ascii_case(&address)) && snap.resolve(&address).is_some() {
            return Err(lookup::address_taken_error(ctx, &snap, &address));
        }
        want.push((w.starts_with("SMTP:"), address));
    }
    // A mail-enabled folder keeps a primary address: without one in the list, the first, or the one it has.
    let primary = want.iter().find(|(p, _)| *p).or(want.first()).map_or_else(|| known[0].clone(), |(_, a)| a.clone());
    let others: Vec<String> = want.into_iter().map(|(_, a)| a).collect();
    // With `@{..}` an address another administrator added meanwhile stays.
    match ctx.store.set_public_folder_addresses(f.id, &primary, &others, &known).await {
        Err(ex_store::Error::Conflict(a)) => return Err(lookup::address_taken_error(ctx, &snap, &a)),
        other => other?,
    }
    if let Some(d) = &display {
        ctx.store.set_public_folder_display_name(f.id, Some(d)).await?;
    }
    Ok(Out::none())
}
