//! Quota and retention parameters of `Set-Mailbox`, `Get-MailboxStatistics`, `Get-MailboxFolderStatistics`,
//! `Get-MailboxDatabase` and `Set-MailboxDatabase`.
//!

use super::args::Bound;
use super::common::{limit, result_size, set_attr};
use super::fmt::{Cell, Obj};
use super::lookup::{self, Many, Miss, Scope};
use super::{Ctx, Error, Out};
use crate::opath::{Kind, Schema, Subject, Val};
use crate::snapshot::Target;
use ex_store::quota::{CALENDAR_LOGGING_QUOTA, DAY, attrs as qa};
use ex_store::{
    DatabaseDefaults, DumpsterFolder, Limit, MailboxQuotas, format_size,
};
use std::time::Duration;

/// A quota parameter: `unlimited` or a size in 0..2 TB. Binding to `Unlimited<ByteQuantifiedSize>` with
/// `RangedUnlimitedConstraint(0 KB, 2147483647 KB)`.
pub(crate) fn parse_quota(param: &str, text: &str) -> Result<Limit, Error> {
    let l = Limit::parse(text).map_err(|_| {
        Error::new(format!(
            "Cannot process argument transformation on parameter '{param}'. Cannot convert value \"{text}\" to type \"Microsoft.Exchange.Data.Unlimited`1[Microsoft.Exchange.Data.ByteQuantifiedSize]\". Error: \"The string '{text}' isn't correctly formatted. It can contain a number with an optional unit specifier or the long ByteQuantifiedSize format. Examples include \"12345\", \"104 MB\", and \"1 KB\". Using the short format limits the string to 15 digits. However, the long format supports strings up to the maximum ByteQuantifiedSize value.\""
        ))
    })?;
    const MAX: u64 = 2_199_023_254_528;
    if let Some(n) = l.0
        && n > MAX
    {
        return Err(Error::new(format!(
            "Cannot bind parameter '{param}' to the target. Exception setting \"{param}\": \"The property, ({}), is out of range. The valid range is from 0 B (0 bytes) to 2 TB (2,199,023,254,528 bytes).\"",
            format_size(n)
        )));
    }
    Ok(l)
}

/// `EnhancedTimeSpan`: `d`, `d.hh:mm:ss`, `hh:mm:ss` (with an optional fraction).
pub(crate) fn parse_timespan(param: &str, text: &str) -> Result<Duration, Error> {
    let bad = || {
        Error::new(format!(
            "Cannot process argument transformation on parameter '{param}'. Cannot convert value \"{text}\" to type \"Microsoft.Exchange.Data.EnhancedTimeSpan\". Error: \"String was not recognized as a valid TimeSpan.\""
        ))
    };
    let t = text.trim();
    let (days, rest) = match t.split_once('.') {
        Some((d, r))
            if r.contains(':') && d.chars().all(|c| c.is_ascii_digit()) && !d.is_empty() =>
        {
            (d.parse::<u64>().map_err(|_| bad())?, r)
        }
        _ if t.chars().all(|c| c.is_ascii_digit()) && !t.is_empty() => {
            return Ok(Duration::from_secs(
                t.parse::<u64>().map_err(|_| bad())?.saturating_mul(DAY),
            ));
        }
        _ => (0, t),
    };
    let mut secs = days.saturating_mul(DAY) as f64;
    let parts: Vec<&str> = rest.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return Err(bad());
    }
    let mult = [3600.0, 60.0, 1.0];
    for (p, m) in parts.iter().zip(mult) {
        secs += p.parse::<f64>().map_err(|_| bad())? * m;
    }
    let d = Duration::from_secs_f64(secs);
    if d.subsec_nanos() != 0 {
        return Err(Error::new(format!(
            "Cannot bind parameter '{param}' to the target. Exception setting \"{param}\": \"The property value must be an integer multiple of the unit '00:00:01'. The current value is '{}'.\"",
            fmt_precise(d)
        )));
    }
    if d.as_secs() > 2_147_483_647 {
        return Err(bad());
    }
    Ok(d)
}

fn fmt_precise(d: Duration) -> String {
    let s = d.as_secs();
    format!(
        "{:02}:{:02}:{:02}.{:07}",
        s / 3600,
        s / 60 % 60,
        s % 60,
        d.subsec_nanos() / 100
    )
}

/// `14.00:00:00`
pub(crate) fn fmt_timespan(d: Duration) -> String {
    let s = d.as_secs();
    let (days, rest) = (s / DAY, s % DAY);
    let hms = format!("{:02}:{:02}:{:02}", rest / 3600, rest / 60 % 60, rest % 60);
    if days > 0 {
        format!("{days}.{hms}")
    } else {
        hms
    }
}

/// `Unlimited<ByteQuantifiedSize>` as shown by `Get-Mailbox`.
fn limit_cell(l: Limit) -> Cell {
    Cell::text(l.to_string())
}

pub(crate) use crate::retention::{COMMENT_ATTR as RETENTION_COMMENT_ATTR, URL_ATTR as RETENTION_URL_ATTR};
use crate::retention::{HOLD_ATTR, HOLD_END_ATTR, HOLD_START_ATTR};

/// Applies the quota and retention parameters of `Set-Mailbox` that were given.
pub(crate) async fn apply_set_mailbox(ctx: &mut Ctx<'_>, id: i64, b: &Bound) -> Result<(), Error> {
    const NAMES: [&str; 5] = [
        "IssueWarningQuota",
        "ProhibitSendQuota",
        "ProhibitSendReceiveQuota",
        "RecoverableItemsQuota",
        "RecoverableItemsWarningQuota",
    ];
    // A duration would let items leave the hold; exmail does not age holds, so it is refused.
    if b.str("LitigationHoldDuration").is_some_and(|d| !d.eq_ignore_ascii_case("unlimited")) {
        return Err(Error::new("The litigation hold wasn't changed: this server doesn't age holds, so LitigationHoldDuration can only be Unlimited (leave the duration empty)."));
    }
    let hold = b.bool("LitigationHoldEnabled");
    let hold_date = match b.str("LitigationHoldDate").map(str::trim).filter(|v| !v.is_empty()) {
        Some(text) => Some(Some(parse_hold_date("LitigationHoldDate", text)?)),
        None => b.has("LitigationHoldDate").then_some(None),
    };
    let hold_owner = b.str("LitigationHoldOwner");
    if hold_owner.is_some_and(|o| o.encode_utf16().count() > 1024) {
        return Err(Error::new("Cannot bind parameter 'LitigationHoldOwner' to the target. The length of the property is too long. The maximum length is 1024."));
    }
    let notes = [("RetentionComment", RETENTION_COMMENT_ATTR, 1024), ("RetentionUrl", RETENTION_URL_ATTR, 2048)];
    for (name, _, max) in notes {
        let length = b.str(name).map_or(0, |v| v.encode_utf16().count());
        if length > max {
            return Err(Error::new(format!(
                "Cannot bind parameter '{name}' to the target. Exception setting \"{name}\": \"The length of the property is too long. The maximum length is {max} and the length of the value provided is {length}.\""
            )));
        }
    }
    const DATES: [(&str, &str); 2] = [("StartDateForRetentionHold", HOLD_START_ATTR), ("EndDateForRetentionHold", HOLD_END_ATTR)];
    let held = b.bool("RetentionHoldEnabled");
    if held.is_some() || DATES.iter().any(|d| b.has(d.0)) {
        let attrs = ctx.store.attrs(id).await?;
        let stored = |n: &str| attrs.iter().find(|a| a.name == n).map(|a| a.value.clone());
        let mut dates = [None, None];
        for (slot, (name, attr)) in dates.iter_mut().zip(DATES) {
            *slot = match b.str(name).map(str::trim).filter(|v| !v.is_empty()) {
                Some(text) => Some(parse_hold_date(name, text)?),
                None if b.has(name) => None,
                None => stored(attr),
            };
        }
        let enabled = held.unwrap_or_else(|| stored(HOLD_ATTR).as_deref() == Some("true"));
        if !enabled && dates.iter().any(Option::is_some) {
            return Err(Error::new("Retention hold must be enabled in order to set hold start or end dates."));
        }
        let instant = |d: &str| chrono::DateTime::parse_from_rfc3339(d).ok();
        if let [Some(start), Some(end)] = &dates
            && instant(start) >= instant(end)
        {
            let shown = |d: &str| instant(d).map(|d| d.with_timezone(&chrono::Local).format("%-m/%-d/%Y %-I:%M:%S %p").to_string()).unwrap_or_default();
            return Err(Error::new(format!(
                "The managed folder retention hold start date \"{}\" must be before the end date \"{}\".",
                shown(start),
                shown(end)
            )));
        }
        set_attr(ctx, Target::Account(id), HOLD_ATTR, Some(if enabled { "true" } else { "false" })).await?;
        for (value, (_, attr)) in dates.iter().zip(DATES) {
            set_attr(ctx, Target::Account(id), attr, value.as_deref()).await?;
        }
    }
    for (name, attr, _) in notes {
        if b.has(name) {
            set_attr(ctx, Target::Account(id), attr, b.str(name)).await?;
        }
    }
    let given = |n: &str| b.str(n).is_some();
    let any = NAMES.iter().any(|n| given(n))
        || b.bool("UseDatabaseQuotaDefaults").is_some()
        || b.bool("UseDatabaseRetentionDefaults").is_some()
        || b.str("RetainDeletedItemsFor").is_some()
        || b.bool("SingleItemRecoveryEnabled").is_some()
        || hold.is_some()
        || hold_date.is_some()
        || b.has("LitigationHoldOwner");
    if !any {
        return Ok(());
    }
    let cur = ctx.store.mailbox_quotas(id).await?;
    let mut q = cur;
    if let Some(v) = b.bool("UseDatabaseQuotaDefaults") {
        q.use_database_defaults = v;
    }
    for (name, slot) in [
        ("IssueWarningQuota", &mut q.issue_warning),
        ("ProhibitSendQuota", &mut q.prohibit_send),
        ("ProhibitSendReceiveQuota", &mut q.prohibit_send_receive),
        ("RecoverableItemsQuota", &mut q.recoverable_items),
        (
            "RecoverableItemsWarningQuota",
            &mut q.recoverable_items_warning,
        ),
    ] {
        if let Some(t) = b.str(name) {
            *slot = parse_quota(name, t)?;
        }
    }
    if let Some(v) = b.bool("UseDatabaseRetentionDefaults") {
        q.use_database_retention_defaults = v;
    }
    if let Some(t) = b.str("RetainDeletedItemsFor") {
        q.retain_deleted_items_for = parse_timespan("RetainDeletedItemsFor", t)?;
    }
    if let Some(v) = b.bool("SingleItemRecoveryEnabled") {
        q.single_item_recovery = v;
    }
    if let Some(v) = hold {
        q.litigation_hold = v;
    }
    if !q.use_database_defaults {
        let errors = ascending_errors(&q, &cur, b);
        if !errors.is_empty() {
            return Err(Error::new(errors.join("\n")));
        }
    }
    if q.use_database_defaults
        && [
            "IssueWarningQuota",
            "ProhibitSendQuota",
            "ProhibitSendReceiveQuota",
        ]
        .iter()
        .any(|n| given(n))
    {
        ctx.warn(
            "Please update UseDatabaseQuotaDefaults to false in order for mailbox quotas to apply.",
        );
    }
    let t = Target::Account(id);
    let flag = |v: bool| Some(if v { "true" } else { "false" });
    set_attr(
        ctx,
        t,
        qa::USE_DATABASE_QUOTA_DEFAULTS,
        flag(q.use_database_defaults),
    )
    .await?;
    for (attr, l) in [
        (qa::ISSUE_WARNING, q.issue_warning),
        (qa::PROHIBIT_SEND, q.prohibit_send),
        (qa::PROHIBIT_SEND_RECEIVE, q.prohibit_send_receive),
        (qa::RECOVERABLE_ITEMS, q.recoverable_items),
        (qa::RECOVERABLE_ITEMS_WARNING, q.recoverable_items_warning),
    ] {
        set_attr(ctx, t, attr, Some(&l.to_attr())).await?;
    }
    set_attr(
        ctx,
        t,
        qa::USE_DATABASE_RETENTION_DEFAULTS,
        flag(q.use_database_retention_defaults),
    )
    .await?;
    set_attr(
        ctx,
        t,
        qa::RETAIN_DELETED_ITEMS_FOR,
        Some(&q.retain_deleted_items_for.as_secs().to_string()),
    )
    .await?;
    set_attr(
        ctx,
        t,
        qa::SINGLE_ITEM_RECOVERY,
        flag(q.single_item_recovery),
    )
    .await?;
    set_attr(ctx, t, qa::LITIGATION_HOLD, flag(q.litigation_hold)).await?;
    // Turning the hold on stamps the date (again when it was
    // already on); turning it off clears the note, the URL, the date and the owner, whether or not it was on.
    match hold {
        Some(true) => set_attr(ctx, t, qa::LITIGATION_HOLD_DATE, Some(&chrono::Utc::now().to_rfc3339())).await?,
        Some(false) => {
            for (name, attr) in [("RetentionComment", RETENTION_COMMENT_ATTR), ("RetentionUrl", RETENTION_URL_ATTR)] {
                if !b.has(name) {
                    set_attr(ctx, t, attr, None).await?;
                }
            }
            set_attr(ctx, t, qa::LITIGATION_HOLD_DATE, None).await?;
            set_attr(ctx, t, qa::LITIGATION_HOLD_OWNER, None).await?;
        }
        None => {}
    }
    // A date given with the switch wins over the stamp.
    if let Some(date) = &hold_date {
        set_attr(ctx, t, qa::LITIGATION_HOLD_DATE, date.as_deref()).await?;
    }
    if b.has("LitigationHoldOwner") {
        set_attr(ctx, t, qa::LITIGATION_HOLD_OWNER, hold_owner.filter(|o| !o.is_empty())).await?;
    }
    if hold.is_some() && hold != Some(cur.litigation_hold) {
        ctx.warn("The hold setting may take up to 60 minutes to take effect.");
    }
    // Who turns the hold on is its owner (the user principal name), even over a
    // given -LitigationHoldOwner. Without a runspace user (here: the command line with no `EXMAIL_SHELL_USER`) none is set.
    if hold == Some(true)
        && !cur.litigation_hold
        && let Some(owner) = hold_owner_of_caller(ctx).await?
    {
        set_attr(ctx, t, qa::LITIGATION_HOLD_OWNER, Some(&owner)).await?;
    }
    Ok(())
}

async fn hold_owner_of_caller(ctx: &Ctx<'_>) -> Result<Option<String>, Error> {
    let snap = ctx.snapshot().await?;
    let id = match ctx.caller {
        Some(c) => c.account,
        None => match super::mobile::executing_user_id(ctx, &snap) {
            Some(id) => id,
            None => return Ok(None),
        },
    };
    let upn = snap.facts(Target::Account(id)).and_then(|f| f.attrs.get("user_principal_name").cloned()).filter(|u| !u.is_empty());
    Ok(upn.or_else(|| snap.account(id).map(|a| a.address.clone())))
}

/// A `-LitigationHoldDate` value, as stored.
fn parse_hold_date(name: &str, text: &str) -> Result<String, Error> {
    use chrono::TimeZone as _;
    chrono::DateTime::parse_from_rfc3339(text)
        .map(|d| d.with_timezone(&chrono::Utc))
        .ok()
        .or_else(|| {
            let naive = super::inboxrule::naive_date_time(text)?;
            chrono::Local.from_local_datetime(&naive).earliest().map(|d| d.with_timezone(&chrono::Utc))
        })
        .map(|d| d.to_rfc3339())
        .ok_or_else(|| {
            Error::new(format!(
                "Cannot process argument transformation on parameter '{name}'. Cannot convert value \"{text}\" to type \"System.DateTime\". Error: \"{}\"",
                super::args::date_reason(text)
            ))
        })
}

/// `Database.ValidateAscendingQuotas` over the three groups of `ADMailboxRecipient.ValidateWrite`.
fn ascending_errors(q: &MailboxQuotas, cur: &MailboxQuotas, b: &Bound) -> Vec<String> {
    struct P {
        name: &'static str,
        v: Limit,
        changed: bool,
    }
    let ch = |n: &str, new: Limit, old: Limit| b.str(n).is_some() && new != old;
    let p = |name: &'static str, v: Limit, old: Limit| P {
        name,
        v,
        changed: ch(name, v, old),
    };
    let groups: Vec<Vec<P>> = vec![
        vec![
            p("IssueWarningQuota", q.issue_warning, cur.issue_warning),
            p("ProhibitSendQuota", q.prohibit_send, cur.prohibit_send),
            p(
                "ProhibitSendReceiveQuota",
                q.prohibit_send_receive,
                cur.prohibit_send_receive,
            ),
        ],
        vec![
            p(
                "RecoverableItemsWarningQuota",
                q.recoverable_items_warning,
                cur.recoverable_items_warning,
            ),
            p(
                "RecoverableItemsQuota",
                q.recoverable_items,
                cur.recoverable_items,
            ),
        ],
        // CalendarLoggingQuota (6 GB by default) may not exceed RecoverableItemsQuota.
        vec![
            P {
                name: "CalendarLoggingQuota",
                v: Limit::bytes(CALENDAR_LOGGING_QUOTA),
                changed: false,
            },
            p(
                "RecoverableItemsQuota",
                q.recoverable_items,
                cur.recoverable_items,
            ),
        ],
    ];
    let mut errors = Vec::new();
    for g in groups {
        let mut prev: Option<&P> = None;
        for cur in &g {
            let Some(n) = cur.v.0 else { continue };
            if let Some(pv) = prev
                && pv.v.0.is_some_and(|x| x > n)
            {
                let (a, b2) = (pv.v.to_string(), cur.v.to_string());
                errors.push(if pv.changed {
                    format!("The value of property '{}' must be less than or equal to that of property '{}'. {}: '{a}', {}: '{b2}'.", pv.name, cur.name, pv.name, cur.name)
                } else {
                    format!("The value of property '{}' must be greater than or equal to that of property '{}'. {}: '{b2}', {}: '{a}'.", cur.name, pv.name, cur.name, pv.name)
                });
            }
            prev = Some(cur);
        }
    }
    errors
}

/// The quota and retention properties `Get-Mailbox` shows.
pub(crate) fn mailbox_props(o: Obj, q: &MailboxQuotas, d: &DatabaseDefaults) -> Obj {
    let retention = if q.use_database_retention_defaults {
        d.deleted_item_retention
    } else {
        q.retain_deleted_items_for
    };
    o.with(
        "UseDatabaseQuotaDefaults",
        Cell::Bool(q.use_database_defaults),
    )
    .with("IssueWarningQuota", limit_cell(q.issue_warning))
    .with("ProhibitSendQuota", limit_cell(q.prohibit_send))
    .with(
        "ProhibitSendReceiveQuota",
        limit_cell(q.prohibit_send_receive),
    )
    .with("RecoverableItemsQuota", limit_cell(q.recoverable_items))
    .with(
        "RecoverableItemsWarningQuota",
        limit_cell(q.recoverable_items_warning),
    )
    .with(
        "CalendarLoggingQuota",
        limit_cell(Limit::bytes(CALENDAR_LOGGING_QUOTA)),
    )
    .with(
        "UseDatabaseRetentionDefaults",
        Cell::Bool(q.use_database_retention_defaults),
    )
    .with("RetainDeletedItemsFor", Cell::text(fmt_timespan(retention)))
    .with(
        "SingleItemRecoveryEnabled",
        Cell::Bool(q.single_item_recovery),
    )
    .with("LitigationHoldEnabled", Cell::Bool(q.litigation_hold))
}

const STATS_VIEW: &[&str] = &[
    "DisplayName",
    "ItemCount",
    "StorageLimitStatus",
    "LastLogonTime",
];

/// `MailboxStatistics.StorageLimitStatus` is a `StorageLimitStatus?` read from `PidTagStorageLimitInformation` (0x66A4)
/// of the mailbox table row.
/// Nothing in the decompiled store (`Microsoft.Exchange.Server.Storage.*`) ever sets that property: `PropTag.Mailbox.StorageLimitInformation`
/// and its `WellKnownProperties` entries are the only references, so the column is never written and the value is always
/// null. The lab (15.2.2562.57) prints it empty for a mailbox below and above every limit. The consumers fall back on the
/// sizes and quotas (`MailboxPropertiesHelper.CalculateUsageState`, `Account.CalculateUsageState`, `GetAccountInformationCommand`
/// sends `NullStorageLimitStatus`). The quota check itself is `Quota.Check` (`Store::storage_limit_status`), not this column.
fn limit_status_cell() -> Cell {
    Cell::Empty
}

/// `MailboxStatistics.LastLogonTime` / `LastLogoffTime`: a `DateTime?` in the server's local time, shown as the lab does
/// (`12/22/2026 10:10:20 AM`); empty before the first logon.
pub(crate) fn time_cell(t: Option<chrono::DateTime<chrono::Utc>>) -> Cell {
    t.map_or(Cell::Empty, |t| Cell::text(t.with_timezone(&chrono::Local).format("%-m/%-d/%Y %-I:%M:%S %p").to_string()))
}

fn mailbox_ids(
    ctx: &Ctx<'_>,
    snap: &crate::snapshot::Snapshot,
    b: &Bound,
) -> Result<Vec<i64>, Error> {
    let ts = if let Some(ident) = b.str("Identity") {
        vec![lookup::find_one(
            ctx,
            snap,
            ident,
            Scope::Mailbox,
            Miss::Object,
            Many::Entries,
        )?]
    } else {
        // `-Filter` is of the statistics rows, not of the recipients.
        snap.filter_recipients(None).into_iter().filter(|t| snap.facts(*t).is_some_and(|f| lookup::in_scope(snap, *t, &f, Scope::Mailbox))).collect()
    };
    Ok(ts
        .into_iter()
        .filter_map(|t| {
            if let Target::Account(id) = t {
                Some(id)
            } else {
                None
            }
        })
        .collect())
}

/// The filterable properties of `Get-MailboxStatistics` kept here.
struct StatisticsSchema;
const STATISTICS_FILTER_PROPS: &[&str] = &["DisconnectDate", "DisconnectReason", "DisplayName", "MailboxGuid"];
impl Schema for StatisticsSchema {
    fn lookup(&self, name: &str) -> Option<(&'static str, Kind)> {
        STATISTICS_FILTER_PROPS.iter().find(|p| p.eq_ignore_ascii_case(name.trim())).map(|p| (*p, Kind::Text))
    }
}
struct StatisticsRow<'a>(&'a Obj);
impl Subject for StatisticsRow<'_> {
    fn values(&self, prop: &str) -> Vec<Val> {
        match self.0.get(prop) {
            Some(Cell::Empty) | None => Vec::new(),
            Some(c) => vec![Val::text(c.render())],
        }
    }
}

pub(crate) async fn get_mailbox_statistics(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let one = b.str("StoreMailboxIdentity");
    if one.is_some() && (b.str("Identity").is_some() || b.str("Database").is_none()) {
        return Err(Error::new("Parameter set cannot be resolved using the specified named parameters."));
    }
    super::archive::check_database(ctx, &b, "Database").await?;
    let one = match one {
        Some(g) => Some(uuid::Uuid::parse_str(g.trim()).map_err(|_| Error::new("The Guid format of StoreMailboxIdentity is invalid."))?),
        None => None,
    };
    // The control panel's `DisconnectDate -ne `$null` comes with its PowerShell escape, which the lab's cmdlet takes.
    let filter = match b.str("Filter") {
        Some(f) => super::common::parse_filter_in("Filter", &f.replace("`$", "$"), &StatisticsSchema)?,
        None => None,
    };
    let of_database = b.str("Database").is_some() || (b.str("Server").is_some() && b.str("Identity").is_none());
    let disconnected = if of_database { ctx.store.disconnected_mailboxes().await? } else { Vec::new() };
    let mut ids = match mailbox_ids(ctx, &snap, &b) {
        Ok(ids) => ids,
        Err(e) => {
            let typed = b.str("Identity").unwrap_or_default();
            let gone = ctx.store.disconnected_mailboxes().await?.iter().any(|m| {
                m.display_name.eq_ignore_ascii_case(typed) || m.address.eq_ignore_ascii_case(typed) || m.guid.to_string().eq_ignore_ascii_case(typed)
            });
            return Err(if gone { Error::new(format!("The specified mailbox \"{typed}\" doesn't exist.")) } else { e });
        }
    };
    if let Some(g) = one {
        // A disconnected mailbox of this GUID is the one meant (a new mailbox at its address has the same here).
        let gone = disconnected.iter().any(|m| m.guid == g);
        ids.retain(|id| !gone && snap.account(*id).is_some_and(|a| ex_core::ids::mailbox_guid(&a.address) == g));
        if ids.is_empty() && !gone {
            let db = db_name(ctx.store.dir_meta(ex_store::quota::db_keys::NAME).await?);
            return Err(Error::new(format!("Mailbox \"{g}\" doesn't exist on database \"{db}\".")));
        }
    }
    let ids = limit(ctx, ids, result_size(&b, 1000));
    if b.switch("Archive") {
        let server = ctx.env.hostname.split('.').next().unwrap_or(&ctx.env.hostname).to_uppercase();
        let db = db_name(ctx.store.dir_meta(ex_store::quota::db_keys::NAME).await?);
        return super::archive::archive_statistics(ctx, &snap, ids, STATS_VIEW, &server, &db).await;
    }
    let server = ctx
        .env
        .hostname
        .split('.')
        .next()
        .unwrap_or(&ctx.env.hostname)
        .to_uppercase();
    // Database*Quota values from the mailbox database of each row.
    let db = db_name(ctx.store.dir_meta(ex_store::quota::db_keys::NAME).await?);
    let defaults = ctx.store.database_defaults().await?;
    let mut objs = Vec::new();
    for id in ids {
        let Some(a) = snap.account(id) else { continue };
        let u = ctx.store.usage(id).await?;
        let act = ctx.store.mailbox_activity(id).await?;
        // With an Identity and no row it warns
        // `WarningMailboxNeverBeenLoggedOn` and returns nothing; without, the mailbox is just not listed.
        if act.last_logon.is_none() && act.last_logoff.is_none() && u.items == 0 && u.deleted_items == 0 {
            // The first name is `Identity.ToString()`: what was typed (lab: `ZZecp12a`).
            if let Some(typed) = b.str("Identity") {
                ctx.warn(format!(
                    "The user hasn't logged on to mailbox '{typed}' ('{}'), so there is no data to return. After the user logs on, this warning will no longer appear.",
                    ex_core::ids::mailbox_guid(&a.address),
                ));
            }
            continue;
        }
        let size = |n: u64| Cell::text(format_size(n));
        objs.push(
            Obj::new()
                .with("DeletedItemCount", Cell::Int(u.deleted_items as i64))
                .with("ItemCount", Cell::Int(u.items as i64))
                .with("TotalDeletedItemSize", size(u.deleted_size))
                .with("TotalItemSize", size(u.size))
                .with("DisplayName", Cell::text(&a.display_name))
                .with("LastLogoffTime", time_cell(act.last_logoff))
                .with("LastLogonTime", time_cell(act.last_logon))
                .with("MailboxGuid", Cell::text(ex_core::ids::mailbox_guid(&a.address).to_string()))
                .with("MailboxType", Cell::text("Private"))
                .with("DisconnectDate", Cell::Empty)
                .with("DisconnectReason", Cell::Empty)
                .with("IsArchiveMailbox", Cell::Bool(false))
                .with("StorageLimitStatus", limit_status_cell())
                .with("ServerName", Cell::text(&server))
                .with("DatabaseName", Cell::text(&db))
                .with("Database", Cell::text(&db))
                .with(
                    "DatabaseIssueWarningQuota",
                    limit_cell(defaults.issue_warning),
                )
                .with(
                    "DatabaseProhibitSendQuota",
                    limit_cell(defaults.prohibit_send),
                )
                .with(
                    "DatabaseProhibitSendReceiveQuota",
                    limit_cell(defaults.prohibit_send_receive),
                )
                .with("IsQuarantined", Cell::Bool(false)),
        );
    }
    for m in disconnected.into_iter().filter(|m| one.is_none_or(|g| g == m.guid)) {
        let u = ctx.store.usage(m.id).await?;
        let act = ctx.store.mailbox_activity(m.id).await?;
        if act.last_logon.is_none() && act.last_logoff.is_none() && u.items == 0 && u.deleted_items == 0 {
            continue;
        }
        let size = |n: u64| Cell::text(format_size(n));
        objs.push(
            Obj::new()
                .with("DeletedItemCount", Cell::Int(u.deleted_items as i64))
                .with("ItemCount", Cell::Int(u.items as i64))
                .with("TotalDeletedItemSize", size(u.deleted_size))
                .with("TotalItemSize", size(u.size))
                .with("DisplayName", Cell::text(&m.display_name))
                .with("LastLogoffTime", time_cell(act.last_logoff))
                .with("LastLogonTime", time_cell(act.last_logon))
                .with("MailboxGuid", Cell::text(m.guid.to_string()))
                .with("Identity", Cell::text(m.guid.to_string()))
                .with("MapiIdentity", Cell::text(m.guid.to_string()))
                .with("LegacyDN", Cell::text(ex_core::ids::legacy_dn(&m.address)))
                .with("MailboxType", Cell::text("Private"))
                .with("DisconnectDate", time_cell(Some(m.disconnected_at)))
                // Lab: `Disabled` for a removed mailbox too.
                .with("DisconnectReason", Cell::text("Disabled"))
                .with("IsArchiveMailbox", Cell::Bool(m.kind == "archive"))
                .with("StorageLimitStatus", limit_status_cell())
                .with("ServerName", Cell::text(&server))
                .with("DatabaseName", Cell::text(&db))
                .with("Database", Cell::text(&db))
                .with("IsQuarantined", Cell::Bool(false)),
        );
    }
    if let Some(f) = &filter {
        objs.retain(|o| f.matches(&StatisticsRow(o)));
    }
    Ok(Out::table(objs, STATS_VIEW))
}

const FOLDER_STATS_VIEW: &[&str] = &[
    "Name",
    "FolderPath",
    "ItemsInFolder",
    "FolderSize",
    "FolderType",
];

/// `Get-MailboxFolderStatistics`: the Recoverable Items tree (`-FolderScope RecoverableItems`), or every
/// folder of the mailbox.
pub(crate) async fn get_mailbox_folder_statistics(
    ctx: &mut Ctx<'_>,
    b: Bound,
) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let ident = b.str("Identity").unwrap_or_default();
    let Target::Account(id) = lookup::find_one(
        ctx,
        &snap,
        ident,
        Scope::Mailbox,
        Miss::Object,
        Many::Entries,
    )?
    else {
        return Err(lookup::miss_error(ctx, ident, Miss::Object));
    };
    let scope = b.str("FolderScope").unwrap_or("All").to_owned();
    let mailbox = snap
        .account(id)
        .map(|a| a.display_name.clone())
        .unwrap_or_default();
    let alias = snap
        .facts(Target::Account(id))
        .map(|f| f.alias.clone())
        .unwrap_or_default();
    let all = ctx.store.folders_all(id).await?;
    let mut objs = Vec::new();
    let mut add = |name: &str, path: String, kind: &str, count: i64, size: i64| {
        objs.push(
            Obj::new()
                .with("Name", Cell::text(name))
                .with("FolderPath", Cell::text(path))
                .with("FolderType", Cell::text(kind))
                .with("ItemsInFolder", Cell::Int(count))
                .with("FolderSize", Cell::text(format_size(size.max(0) as u64)))
                .with("Identity", Cell::text(format!("{alias}\\{name}")))
                .with("ContentFolder", Cell::Bool(true)),
        );
    };
    let _ = &mailbox;
    if scope.eq_ignore_ascii_case("RecoverableItems") {
        for which in DumpsterFolder::ALL {
            let f = ctx.store.dumpster_folder(id, which).await?;
            let c = ctx.store.folder_counts(id, f.id).await?;
            let (path, kind) = match which {
                DumpsterFolder::Root => ("/Recoverable Items", "RecoverableItemsRoot"),
                DumpsterFolder::Deletions => ("/Deletions", "RecoverableItemsDeletions"),
                DumpsterFolder::Purges => ("/Purges", "RecoverableItemsPurges"),
                DumpsterFolder::Versions => ("/Versions", "RecoverableItemsVersions"),
            };
            add(&f.display_name, path.to_owned(), kind, c.total, c.size);
        }
    } else {
        for f in all.iter().filter(|f| f.special.is_none() && !f.hidden) {
            let c = ctx.store.folder_counts(id, f.id).await?;
            let kind = f.role().map_or("User Created", |r| r.as_str());
            let path = folder_path(&all, f.id);
            add(&f.display_name, path, kind, c.total, c.size);
        }
    }
    Ok(Out::table(objs, FOLDER_STATS_VIEW))
}

fn folder_path(all: &[ex_store::Folder], id: i64) -> String {
    let mut parts = Vec::new();
    let mut cur = all.iter().find(|f| f.id == id);
    while let Some(f) = cur {
        if f.role() == Some(ex_store::FolderRole::MsgFolderRoot)
            || f.role() == Some(ex_store::FolderRole::Root)
        {
            break;
        }
        parts.push(f.display_name.clone());
        cur = f.parent_id.and_then(|p| all.iter().find(|x| x.id == p));
    }
    parts.reverse();
    format!("/{}", parts.join("/"))
}

const DB_VIEW: &[&str] = &["Name", "Server", "Recovery"];

pub(crate) fn db_name(db: Option<String>) -> String {
    db.unwrap_or_else(|| "Mailbox Database".to_owned())
}

pub(crate) async fn database_name(ctx: &Ctx<'_>) -> Result<String, Error> {
    Ok(db_name(ctx.store.dir_meta(ex_store::quota::db_keys::NAME).await?))
}

/// The database's object GUID: the one OWA reports as `MdbGuid`.
fn database_guid(ctx: &Ctx<'_>) -> String {
    ex_core::ids::deployment_id(&ctx.env.hostname).to_string()
}

/// `DatabaseIdParameter` for the one database: its name (with wildcards) or object GUID.
pub(crate) fn matches_database(ctx: &Ctx<'_>, name: &str, identity: &str) -> bool {
    super::rbac::name_matches(identity, name) || identity.eq_ignore_ascii_case(&database_guid(ctx))
}

pub(crate) async fn get_mailbox_database(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let name = database_name(ctx).await?;
    let server = crate::transport::receive::machine_name(&ctx.env.hostname);
    if let Some(s) = b.str("Server").map(str::trim)
        && !super::server::matches_server(ctx, s)
    {
        return Err(Error::new(format!("The operation couldn't be performed because object '{s}' couldn't be found on '{}'.", ctx.env.hostname)));
    }
    if let Some(i) = b.str("Identity").map(str::trim)
        && !matches_database(ctx, &name, i)
    {
        if i.contains(['*', '?']) {
            return Ok(Out::table(Vec::new(), DB_VIEW));
        }
        return Err(Error::new(format!(
            "The operation couldn't be performed because object '{i}' couldn't be found on '{}'.",
            ctx.env.hostname
        )));
    }
    let status = b.switch("Status");
    let dir = std::path::absolute(ctx.store.dir()).unwrap_or_else(|_| ctx.store.dir().to_path_buf());
    let d = ctx.store.database_defaults().await?;
    let o = Obj::new()
        .with("Name", Cell::text(&name))
        .with("Server", Cell::text(&server))
        .with("Servers", Cell::multi([server.clone()]))
        .with("MasterServerOrAvailabilityGroup", Cell::text(&server))
        .with("MasterType", Cell::text("Server"))
        .with("Recovery", Cell::Bool(false))
        // the store's own files: the database and its write-ahead log
        .with("EdbFilePath", Cell::text(dir.join("store.db").display().to_string()))
        .with("LogFolderPath", Cell::text(dir.display().to_string()))
        .with("AdminDisplayVersion", Cell::text(super::servers::ADMIN_DISPLAY_VERSION))
        .with("Mounted", if status { Cell::Bool(true) } else { Cell::Empty })
        .with("MountedOnServer", if status { Cell::text(&ctx.env.hostname) } else { Cell::Empty })
        .with("LastFullBackup", Cell::Empty)
        .with("LastIncrementalBackup", Cell::Empty)
        .with("WhenChanged", Cell::Empty)
        // The schema defaults of `DatabaseSchema` for a new database
        .with("BackgroundDatabaseMaintenance", Cell::Bool(true))
        .with("MountAtStartup", Cell::Bool(true))
        .with("AllowFileRestore", Cell::Bool(false))
        .with("CircularLoggingEnabled", Cell::Bool(false))
        .with("RetainDeletedItemsUntilBackup", Cell::Bool(false))
        .with("OfflineAddressBook", Cell::Empty)
        .with("MaintenanceSchedule", Cell::multi(["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"].map(|d| format!("{d}.1:00 AM-{d}.5:00 AM"))))
        .with("Guid", Cell::text(database_guid(ctx)))
        .with("Identity", Cell::text(&name))
        .with("IssueWarningQuota", limit_cell(d.issue_warning))
        .with("ProhibitSendQuota", limit_cell(d.prohibit_send))
        .with(
            "ProhibitSendReceiveQuota",
            limit_cell(d.prohibit_send_receive),
        )
        .with("RecoverableItemsQuota", limit_cell(d.recoverable_items))
        .with(
            "RecoverableItemsWarningQuota",
            limit_cell(d.recoverable_items_warning),
        )
        .with(
            "DeletedItemRetention",
            Cell::text(fmt_timespan(d.deleted_item_retention)),
        )
        .with(
            "MailboxRetention",
            Cell::text(fmt_timespan(d.mailbox_retention)),
        )
        .with(
            "QuotaNotificationSchedule",
            Cell::multi(
                ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]
                    .map(|d| format!("{d}.1:00 AM-{d}.1:15 AM")),
            ),
        );
    let journal = match crate::transport::journal::db_recipient(ctx.store).await? {
        Some(addr) => {
            let snap = ctx.snapshot().await?;
            match snap.resolve(&addr) {
                Some(crate::Recipient::Mailbox(a)) => Cell::text(ctx.env.identity(a.name())),
                _ => Cell::text(addr),
            }
        }
        None => Cell::Empty,
    };
    let o = o.with("JournalRecipient", journal);
    Ok(Out::table(vec![o], DB_VIEW))
}

pub(crate) async fn set_mailbox_database(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let name = db_name(ctx.store.dir_meta(ex_store::quota::db_keys::NAME).await?);
    let i = b.str("Identity").unwrap_or_default();
    if !i.eq_ignore_ascii_case(&name) && !i.eq_ignore_ascii_case(&database_guid(ctx)) {
        return Err(Error::new(format!(
            "The operation couldn't be performed because object '{i}' couldn't be found on '{}'.",
            ctx.env.hostname
        )));
    }
    if b.is_null("JournalRecipient") {
        crate::transport::journal::set_db_recipient(ctx.store, None).await?;
    } else if let Some(r) = b.str("JournalRecipient") {
        let snap = ctx.snapshot().await?;
        let t = super::lookup::find_one(ctx, &snap, r, super::lookup::Scope::Recipient, super::lookup::Miss::Recipient, super::lookup::Many::Recipients)?;
        let primary = snap.facts(t).and_then(|f| f.primary).ok_or_else(|| Error::new("The specified recipient doesn't have a valid primary SMTP address."))?;
        crate::transport::journal::set_db_recipient(ctx.store, Some(&primary)).await?;
    }
    let mut d = ctx.store.database_defaults().await?;
    let before = d;
    for (param, slot) in [
        ("IssueWarningQuota", &mut d.issue_warning),
        ("ProhibitSendQuota", &mut d.prohibit_send),
        ("ProhibitSendReceiveQuota", &mut d.prohibit_send_receive),
        ("RecoverableItemsQuota", &mut d.recoverable_items),
        (
            "RecoverableItemsWarningQuota",
            &mut d.recoverable_items_warning,
        ),
    ] {
        if let Some(t) = b.str(param) {
            *slot = parse_quota(param, t)?;
        }
    }
    if let Some(t) = b.str("DeletedItemRetention") {
        d.deleted_item_retention = parse_timespan("DeletedItemRetention", t)?;
    }
    if let Some(t) = b.str("MailboxRetention") {
        d.mailbox_retention = parse_timespan("MailboxRetention", t)?;
    }
    let mut errors = Vec::new();
    let ordered = [
        ("IssueWarningQuota", d.issue_warning),
        ("ProhibitSendQuota", d.prohibit_send),
        ("ProhibitSendReceiveQuota", d.prohibit_send_receive),
    ];
    let mut prev: Option<(&str, Limit)> = None;
    for (n, l) in ordered {
        if l.is_unlimited() {
            continue;
        }
        if let Some((pn, pl)) = prev
            && pl.0 > l.0
        {
            errors.push(format!("The value of property '{pn}' must be less than or equal to that of property '{n}'. {pn}: '{pl}', {n}: '{l}'."));
        }
        prev = Some((n, l));
    }
    if let (Some(w), Some(q)) = (d.recoverable_items_warning.0, d.recoverable_items.0)
        && w > q
    {
        errors.push(format!(
            "The value of property 'RecoverableItemsWarningQuota' must be less than or equal to that of property 'RecoverableItemsQuota'. RecoverableItemsWarningQuota: '{}', RecoverableItemsQuota: '{}'.",
            d.recoverable_items_warning, d.recoverable_items
        ));
    }
    if !errors.is_empty() {
        return Err(Error::new(errors.join("\n")));
    }
    ctx.store.change_database_defaults(&before, &d).await?;
    Ok(Out::none())
}
