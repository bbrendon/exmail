//! Quota and retention parameters of `Set-Mailbox`, `Get-MailboxStatistics`, `Get-MailboxFolderStatistics`,
//! `Get-MailboxDatabase` and `Set-MailboxDatabase`.
//!

use super::args::Bound;
use super::common::{limit, result_size, set_attr};
use super::fmt::{Cell, Obj};
use super::lookup::{self, Many, Miss, Scope};
use super::{Ctx, Error, Out};
use crate::snapshot::Target;
use ex_store::quota::{CALENDAR_LOGGING_QUOTA, DAY, attrs as qa};
use ex_store::{
    DatabaseDefaults, DumpsterFolder, Limit, MailboxQuotas, StorageLimitStatus, format_size,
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

/// Applies the quota and retention parameters of `Set-Mailbox` that were given.
pub(crate) async fn apply_set_mailbox(ctx: &mut Ctx<'_>, id: i64, b: &Bound) -> Result<(), Error> {
    const NAMES: [&str; 5] = [
        "IssueWarningQuota",
        "ProhibitSendQuota",
        "ProhibitSendReceiveQuota",
        "RecoverableItemsQuota",
        "RecoverableItemsWarningQuota",
    ];
    let given = |n: &str| b.str(n).is_some();
    let any = NAMES.iter().any(|n| given(n))
        || b.bool("UseDatabaseQuotaDefaults").is_some()
        || b.bool("UseDatabaseRetentionDefaults").is_some()
        || b.str("RetainDeletedItemsFor").is_some()
        || b.bool("SingleItemRecoveryEnabled").is_some()
        || b.bool("LitigationHoldEnabled").is_some();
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
    if let Some(v) = b.bool("LitigationHoldEnabled") {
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
    Ok(())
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
/// of the mailbox table row. Nothing in the decompiled store writes that property (no producer of 1/BelowLimit
/// or 8/NoChecking), and every consumer treats "no value" as normal (`MailboxPropertiesHelper` derives the bar state from
/// the quota itself, `GetAccountInformationCommand` sends `NullStorageLimitStatus`). The lab (15.2.2562.57) prints
/// nothing for a mailbox below every limit, also with unlimited limits, so `BelowLimit` is not shown. What the lab prints
/// above a limit is not recorded in `analysis/`; the names come from `Microsoft.Exchange.Data.Mapi.StorageLimitStatus`.
fn limit_status_cell(s: StorageLimitStatus) -> Cell {
    if s == StorageLimitStatus::BelowLimit {
        Cell::Empty
    } else {
        Cell::text(s.as_str())
    }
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
        super::mailbox::select(ctx, snap, b, Scope::Mailbox, "Filter")?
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

pub(crate) async fn get_mailbox_statistics(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let ids = mailbox_ids(ctx, &snap, &b)?;
    let ids = limit(ctx, ids, result_size(&b, 1000));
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
        let status = ctx.store.storage_limit_status(id).await?;
        let size = |n: u64| Cell::text(format_size(n));
        objs.push(
            Obj::new()
                .with("DeletedItemCount", Cell::Int(u.deleted_items as i64))
                .with("ItemCount", Cell::Int(u.items as i64))
                .with("TotalDeletedItemSize", size(u.deleted_size))
                .with("TotalItemSize", size(u.size))
                .with("DisplayName", Cell::text(&a.display_name))
                .with("MailboxType", Cell::text("Private"))
                .with("StorageLimitStatus", limit_status_cell(status))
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

fn db_name(db: Option<String>) -> String {
    db.unwrap_or_else(|| "Mailbox Database".to_owned())
}

pub(crate) async fn get_mailbox_database(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let name = db_name(ctx.store.dir_meta(ex_store::quota::db_keys::NAME).await?);
    if let Some(i) = b.str("Identity")
        && !i.eq_ignore_ascii_case(&name)
    {
        return Err(Error::new(format!(
            "The operation couldn't be performed because object '{i}' couldn't be found on '{}'.",
            ctx.env.hostname
        )));
    }
    let d = ctx.store.database_defaults().await?;
    let server = ctx
        .env
        .hostname
        .split('.')
        .next()
        .unwrap_or(&ctx.env.hostname)
        .to_uppercase();
    let o = Obj::new()
        .with("Name", Cell::text(&name))
        .with("Server", Cell::text(server))
        .with("Recovery", Cell::Bool(false))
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
    Ok(Out::table(vec![o], DB_VIEW))
}

pub(crate) async fn set_mailbox_database(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let name = db_name(ctx.store.dir_meta(ex_store::quota::db_keys::NAME).await?);
    let i = b.str("Identity").unwrap_or_default();
    if !i.eq_ignore_ascii_case(&name) {
        return Err(Error::new(format!(
            "The operation couldn't be performed because object '{i}' couldn't be found on '{}'.",
            ctx.env.hostname
        )));
    }
    let mut d = ctx.store.database_defaults().await?;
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
    ctx.store.set_database_defaults(&d).await?;
    Ok(Out::none())
}
