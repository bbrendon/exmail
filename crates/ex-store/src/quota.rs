//! Mailbox quotas: the limits (per mailbox or the database defaults), the usage the store counts, the
//! storage limit status and the check every delivery, submission and delete makes.
//!
//! The limits are directory attributes (`ADMailboxRecipientSchema`); the database defaults are
//! properties of the mailbox database object (`Get-MailboxDatabase`).

use crate::{Error, Result, Store};
use std::fmt;

/// One limit: a number of bytes or "unlimited".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Limit(pub Option<u64>);

impl Limit {
    pub const UNLIMITED: Limit = Limit(None);
    pub const fn bytes(n: u64) -> Limit {
        Limit(Some(n))
    }
    pub fn is_unlimited(self) -> bool {
        self.0.is_none()
    }
    /// Parses what Exchange accepts for a quota: `unlimited`, `1.5GB`, `100 MB`, `2147483648`,
    /// `1.899 GB (2,039,480,320 bytes)`. A bare number is bytes.
    pub fn parse(s: &str) -> std::result::Result<Limit, String> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("unlimited") {
            return Ok(Limit::UNLIMITED);
        }
        let bad = || {
            format!(
                "Cannot convert value \"{s}\" to a size: use a number of bytes, or a number followed by B, KB, MB, GB or TB, or \"unlimited\"."
            )
        };
        // Split the number from the unit.
        let (num, rest) = match s.find(|c: char| c.is_ascii_alphabetic() || c == ' ') {
            Some(i) => (&s[..i], s[i..].trim_start()),
            None => (s, ""),
        };
        if num.is_empty() || num.len() > 15 {
            return Err(bad());
        }
        let (unit, tail) = if rest.is_empty() {
            ("B", "")
        } else {
            let end = rest.find(' ').unwrap_or(rest.len());
            (&rest[..end], rest[end..].trim())
        };
        let mult: f64 = match unit.to_ascii_uppercase().as_str() {
            "B" => 1.0,
            "KB" => 1024.0,
            "MB" => 1048576.0,
            "GB" => 1073741824.0,
            "TB" => 1099511627776.0,
            _ => return Err(bad()),
        };
        // `(N bytes)` carries the exact byte count.
        if !tail.is_empty() {
            let inner = tail
                .strip_prefix('(')
                .and_then(|t| t.strip_suffix(" bytes)"))
                .ok_or_else(bad)?;
            let n: u64 = inner.replace(',', "").parse().map_err(|_| bad())?;
            return Ok(Limit::bytes(n));
        }
        let v: f64 = num.replace(',', "").parse().map_err(|_| bad())?;
        if !v.is_finite() || v < 0.0 || v * mult >= 18446744073709551615.0 {
            return Err(bad());
        }
        Ok(Limit::bytes((v * mult) as u64))
    }

    /// The attribute value: `unlimited` or the byte count.
    pub fn to_attr(self) -> String {
        self.0
            .map_or_else(|| "unlimited".to_owned(), |n| n.to_string())
    }
    pub fn from_attr(v: &str) -> Option<Limit> {
        if v.eq_ignore_ascii_case("unlimited") {
            Some(Limit::UNLIMITED)
        } else {
            v.parse().ok().map(Limit::bytes)
        }
    }
}

/// Exchange's text of a size: `1.845 MB (1,935,106 bytes)` (four significant digits, the largest unit that is
/// at least one).
pub fn format_size(bytes: u64) -> String {
    let (div, unit) = if bytes >> 40 != 0 {
        (1099511627776.0, "TB")
    } else if bytes >> 30 != 0 {
        (1073741824.0, "GB")
    } else if bytes >> 20 != 0 {
        (1048576.0, "MB")
    } else if bytes >> 10 != 0 {
        (1024.0, "KB")
    } else {
        (1.0, "B")
    };
    format!("{} {unit} ({} bytes)", g4(bytes as f64 / div), group(bytes))
}

impl fmt::Display for Limit {
    /// `Unlimited` or the size text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            None => f.write_str("Unlimited"),
            Some(n) => f.write_str(&format_size(n)),
        }
    }
}

fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// .NET `G4`: four significant digits, no trailing zeros, no exponent for the sizes used here.
fn g4(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let digits_before = if v >= 1.0 {
        v.log10().floor() as i32 + 1
    } else {
        1
    };
    let decimals = (4 - digits_before).max(0) as usize;
    let s = format!("{v:.decimals$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        s
    }
}

/// Which limit was hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaKind {
    /// `ProhibitSendQuota`: the owner may not send (`MapiExceptionQuotaExceeded`).
    ProhibitSend,
    /// `ProhibitSendReceiveQuota`: nothing may be added (`MapiExceptionShutoffQuotaExceeded`).
    ProhibitSendReceive,
    /// `RecoverableItemsQuota` (`QuotaType.DumpsterShutoff`).
    RecoverableItems,
    /// A public folder's `ProhibitPostQuota` (`MapiExceptionQuotaExceeded`).
    PublicFolder,
    /// A public folder's `MaxItemSize` (`MapiExceptionMaxSubmissionExceeded`).
    PublicFolderItemSize,
}

impl fmt::Display for QuotaKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ProhibitSend => "the mailbox is over its ProhibitSendQuota",
            Self::ProhibitSendReceive => "the mailbox is over its ProhibitSendReceiveQuota",
            Self::RecoverableItems => {
                "the Recoverable Items folder is over its RecoverableItemsQuota"
            }
            Self::PublicFolder => "the public folder is over its ProhibitPostQuota",
            Self::PublicFolderItemSize => "the item is larger than the public folder's MaxItemSize",
        })
    }
}

/// The result of `Quota.Check` against the three limits (names and codes of `Microsoft.Exchange.Data.Mapi.StorageLimitStatus`). It is
/// what the quota messages and the enforcement use. It is NOT what `Get-MailboxStatistics` shows: the store never sets the mailbox
/// table property `StorageLimitInformation` (0x66A4), so `MailboxStatistics.StorageLimitStatus` is always empty (see
/// `ex_directory::shell::quota`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageLimitStatus {
    BelowLimit,
    IssueWarning,
    ProhibitSend,
    NoChecking,
    MailboxDisabled,
}

impl StorageLimitStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BelowLimit => "BelowLimit",
            Self::IssueWarning => "IssueWarning",
            Self::ProhibitSend => "ProhibitSend",
            Self::NoChecking => "NoChecking",
            Self::MailboxDisabled => "MailboxDisabled",
        }
    }
    /// The `PidTagStorageLimitInformation` value.
    pub fn code(self) -> i32 {
        match self {
            Self::BelowLimit => 1,
            Self::IssueWarning => 2,
            Self::ProhibitSend => 4,
            Self::NoChecking => 8,
            Self::MailboxDisabled => 16,
        }
    }
}

/// The quota attributes of an account (`account_attr`).
pub mod attrs {
    pub const USE_DATABASE_QUOTA_DEFAULTS: &str = "quota.use_database_defaults";
    pub const ISSUE_WARNING: &str = "quota.issue_warning";
    pub const PROHIBIT_SEND: &str = "quota.prohibit_send";
    pub const PROHIBIT_SEND_RECEIVE: &str = "quota.prohibit_send_receive";
    pub const RECOVERABLE_ITEMS: &str = "quota.recoverable_items";
    pub const RECOVERABLE_ITEMS_WARNING: &str = "quota.recoverable_items_warning";
    pub const USE_DATABASE_RETENTION_DEFAULTS: &str = "retention.use_database_defaults";
    /// `RetainDeletedItemsFor`, in seconds.
    pub const RETAIN_DELETED_ITEMS_FOR: &str = "retention.deleted_items_seconds";
    pub const SINGLE_ITEM_RECOVERY: &str = "retention.single_item_recovery";
    /// `LitigationHoldEnabled` without a duration (an absolute hold): expired Recoverable Items are kept in Purges.
    pub const LITIGATION_HOLD: &str = "retention.litigation_hold";
    /// `msExchLitigationHoldDate` (RFC 3339, UTC) and `msExchLitigationHoldOwner`.
    pub const LITIGATION_HOLD_DATE: &str = "retention.litigation_hold_date";
    pub const LITIGATION_HOLD_OWNER: &str = "retention.litigation_hold_owner";
}

/// `dir_meta` keys of the database defaults (`Set-MailboxDatabase`).
pub mod db_keys {
    pub const ISSUE_WARNING: &str = "db.issue_warning_quota";
    pub const PROHIBIT_SEND: &str = "db.prohibit_send_quota";
    pub const PROHIBIT_SEND_RECEIVE: &str = "db.prohibit_send_receive_quota";
    pub const RECOVERABLE_ITEMS: &str = "db.recoverable_items_quota";
    pub const RECOVERABLE_ITEMS_WARNING: &str = "db.recoverable_items_warning_quota";
    /// `DeletedItemRetention`, in seconds.
    pub const DELETED_ITEM_RETENTION: &str = "db.deleted_item_retention_seconds";
    pub const MAILBOX_RETENTION: &str = "db.mailbox_retention_seconds";
    pub const NAME: &str = "db.name";
}

/// The quota limits of a mailbox database. Defaults are what a new Exchange SE database ships with
/// (live: `Get-MailboxDatabase` on 15.2.2562.57).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatabaseDefaults {
    pub issue_warning: Limit,
    pub prohibit_send: Limit,
    pub prohibit_send_receive: Limit,
    pub recoverable_items: Limit,
    pub recoverable_items_warning: Limit,
    /// `DeletedItemRetention`.
    pub deleted_item_retention: std::time::Duration,
    /// `MailboxRetention`.
    pub mailbox_retention: std::time::Duration,
}

pub const DAY: u64 = 86_400;

impl Default for DatabaseDefaults {
    fn default() -> Self {
        Self {
            issue_warning: Limit::bytes(2_039_480_320),
            prohibit_send: Limit::bytes(2_147_483_648),
            prohibit_send_receive: Limit::bytes(2_469_396_480),
            recoverable_items: Limit::bytes(32_212_254_720),
            recoverable_items_warning: Limit::bytes(21_474_836_480),
            deleted_item_retention: std::time::Duration::from_secs(14 * DAY),
            mailbox_retention: std::time::Duration::from_secs(30 * DAY),
        }
    }
}

pub const CALENDAR_LOGGING_QUOTA: u64 = 6_442_450_944;

/// The quota settings of a mailbox as `Get-Mailbox` shows them (the mailbox's own values, which only apply
/// while `use_database_defaults` is false).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailboxQuotas {
    pub use_database_defaults: bool,
    pub issue_warning: Limit,
    pub prohibit_send: Limit,
    pub prohibit_send_receive: Limit,
    pub recoverable_items: Limit,
    pub recoverable_items_warning: Limit,
    pub use_database_retention_defaults: bool,
    pub retain_deleted_items_for: std::time::Duration,
    pub single_item_recovery: bool,
    pub litigation_hold: bool,
}

/// The limits in force: the mailbox's own values or the database defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveQuotas {
    pub issue_warning: Limit,
    pub prohibit_send: Limit,
    pub prohibit_send_receive: Limit,
    pub recoverable_items: Limit,
    pub recoverable_items_warning: Limit,
}

/// What the store counts for a mailbox.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// `TotalItemSize`: sizes of everything outside Recoverable Items.
    pub size: u64,
    /// `ItemCount`.
    pub items: u64,
    /// `TotalDeletedItemSize`: Recoverable Items.
    pub deleted_size: u64,
    /// `DeletedItemCount`.
    pub deleted_items: u64,
}

impl EffectiveQuotas {
    /// A container is over a limit when its size is greater than the limit.
    pub fn status(&self, size: u64) -> StorageLimitStatus {
        let over = |l: Limit| l.0.is_some_and(|n| size > n);
        if over(self.prohibit_send_receive) {
            StorageLimitStatus::MailboxDisabled
        } else if over(self.prohibit_send) {
            StorageLimitStatus::ProhibitSend
        } else if over(self.issue_warning) {
            StorageLimitStatus::IssueWarning
        } else {
            StorageLimitStatus::BelowLimit
        }
    }
}

impl MailboxQuotas {
    /// Reads the settings from the account attributes (`get` looks one up by name).
    pub fn from_attrs<'a>(get: impl Fn(&str) -> Option<&'a str>) -> MailboxQuotas {
        let flag = |n: &str, default: bool| get(n).map_or(default, |v| v == "true");
        let limit = |n: &str, default: Limit| get(n).and_then(Limit::from_attr).unwrap_or(default);
        let d = DatabaseDefaults::default();
        MailboxQuotas {
            use_database_defaults: flag(attrs::USE_DATABASE_QUOTA_DEFAULTS, true),
            issue_warning: limit(attrs::ISSUE_WARNING, Limit::UNLIMITED),
            prohibit_send: limit(attrs::PROHIBIT_SEND, Limit::UNLIMITED),
            prohibit_send_receive: limit(attrs::PROHIBIT_SEND_RECEIVE, Limit::UNLIMITED),
            recoverable_items: limit(attrs::RECOVERABLE_ITEMS, d.recoverable_items),
            recoverable_items_warning: limit(
                attrs::RECOVERABLE_ITEMS_WARNING,
                d.recoverable_items_warning,
            ),
            use_database_retention_defaults: flag(attrs::USE_DATABASE_RETENTION_DEFAULTS, true),
            retain_deleted_items_for: get(attrs::RETAIN_DELETED_ITEMS_FOR)
                .and_then(|v| v.parse().ok())
                .map(std::time::Duration::from_secs)
                .unwrap_or(d.deleted_item_retention),
            single_item_recovery: flag(attrs::SINGLE_ITEM_RECOVERY, false),
            litigation_hold: flag(attrs::LITIGATION_HOLD, false),
        }
    }
}

impl Store {
    /// The database defaults (`Get-MailboxDatabase`).
    pub async fn database_defaults(&self) -> Result<DatabaseDefaults> {
        let d = DatabaseDefaults::default();
        let limit = |key: &'static str, fallback: Limit| async move {
            Ok::<_, Error>(
                self.dir_meta(key)
                    .await?
                    .and_then(|v| Limit::from_attr(&v))
                    .unwrap_or(fallback),
            )
        };
        let secs = |key: &'static str, fallback: std::time::Duration| async move {
            Ok::<_, Error>(
                self.dir_meta(key)
                    .await?
                    .and_then(|v| v.parse::<u64>().ok())
                    .map(std::time::Duration::from_secs)
                    .unwrap_or(fallback),
            )
        };
        Ok(DatabaseDefaults {
            issue_warning: limit(db_keys::ISSUE_WARNING, d.issue_warning).await?,
            prohibit_send: limit(db_keys::PROHIBIT_SEND, d.prohibit_send).await?,
            prohibit_send_receive: limit(db_keys::PROHIBIT_SEND_RECEIVE, d.prohibit_send_receive)
                .await?,
            recoverable_items: limit(db_keys::RECOVERABLE_ITEMS, d.recoverable_items).await?,
            recoverable_items_warning: limit(
                db_keys::RECOVERABLE_ITEMS_WARNING,
                d.recoverable_items_warning,
            )
            .await?,
            deleted_item_retention: secs(db_keys::DELETED_ITEM_RETENTION, d.deleted_item_retention)
                .await?,
            mailbox_retention: secs(db_keys::MAILBOX_RETENTION, d.mailbox_retention).await?,
        })
    }

    /// Replaces the database defaults.
    pub async fn set_database_defaults(&self, d: &DatabaseDefaults) -> Result<()> {
        for (key, l) in [
            (db_keys::ISSUE_WARNING, d.issue_warning),
            (db_keys::PROHIBIT_SEND, d.prohibit_send),
            (db_keys::PROHIBIT_SEND_RECEIVE, d.prohibit_send_receive),
            (db_keys::RECOVERABLE_ITEMS, d.recoverable_items),
            (
                db_keys::RECOVERABLE_ITEMS_WARNING,
                d.recoverable_items_warning,
            ),
        ] {
            self.set_dir_meta(key, Some(&l.to_attr())).await?;
        }
        self.set_dir_meta(
            db_keys::DELETED_ITEM_RETENTION,
            Some(&d.deleted_item_retention.as_secs().to_string()),
        )
        .await?;
        self.set_dir_meta(
            db_keys::MAILBOX_RETENTION,
            Some(&d.mailbox_retention.as_secs().to_string()),
        )
        .await?;
        Ok(())
    }

    /// The quota settings of a mailbox. Unset limits read as `Unlimited` (what `Get-Mailbox` shows for a
    /// mailbox that uses the database defaults), the Recoverable Items limits as the Exchange defaults.
    pub async fn mailbox_quotas(&self, account_id: i64) -> Result<MailboxQuotas> {
        let a = self.attrs(account_id).await?;
        Ok(MailboxQuotas::from_attrs(|n| {
            a.iter().find(|x| x.name == n).map(|x| x.value.as_str())
        }))
    }

    /// The limits that apply to a mailbox right now.
    pub async fn effective_quotas(&self, account_id: i64) -> Result<EffectiveQuotas> {
        if let Some(link) = self.archive_owner(account_id).await? {
            let a = self.attrs(link.primary_id).await?;
            let get = |n: &str| a.iter().find(|x| x.name == n).map(|x| x.value.as_str());
            let m = MailboxQuotas::from_attrs(get);
            let lim = |n: &str, d: u64| get(n).and_then(Limit::from_attr).unwrap_or(Limit::bytes(d));
            let archive = lim(crate::ARCHIVE_QUOTA_ATTR, crate::archive::DEFAULT_ARCHIVE_QUOTA);
            return Ok(EffectiveQuotas {
                issue_warning: lim(crate::ARCHIVE_WARNING_QUOTA_ATTR, crate::archive::DEFAULT_ARCHIVE_WARNING_QUOTA),
                prohibit_send: archive,
                prohibit_send_receive: archive,
                recoverable_items: m.recoverable_items,
                recoverable_items_warning: m.recoverable_items_warning,
            });
        }
        let m = self.mailbox_quotas(account_id).await?;
        // The Recoverable Items limits are always the mailbox's own (`QuotaInfo` takes them from the
        // recipient in both styles; a new mailbox has the database values copied in).
        if m.use_database_defaults {
            let d = self.database_defaults().await?;
            Ok(EffectiveQuotas {
                issue_warning: d.issue_warning,
                prohibit_send: d.prohibit_send,
                prohibit_send_receive: d.prohibit_send_receive,
                recoverable_items: m.recoverable_items,
                recoverable_items_warning: m.recoverable_items_warning,
            })
        } else {
            Ok(EffectiveQuotas {
                issue_warning: m.issue_warning,
                prohibit_send: m.prohibit_send,
                prohibit_send_receive: m.prohibit_send_receive,
                recoverable_items: m.recoverable_items,
                recoverable_items_warning: m.recoverable_items_warning,
            })
        }
    }

    /// `RetainDeletedItemsFor` in force: the mailbox's value, or the database's `DeletedItemRetention`.
    pub async fn deleted_item_retention(&self, account_id: i64) -> Result<std::time::Duration> {
        let owner = self.archive_owner(account_id).await?.map_or(account_id, |l| l.primary_id);
        let m = self.mailbox_quotas(owner).await?;
        if m.use_database_retention_defaults {
            Ok(self.database_defaults().await?.deleted_item_retention)
        } else {
            Ok(m.retain_deleted_items_for)
        }
    }

    /// Sizes and counts of a mailbox (`Get-MailboxStatistics`).
    pub async fn usage(&self, account_id: i64) -> Result<Usage> {
        let row: Option<(i64, i64, i64, i64)> = sqlx::query_as("SELECT size, items, deleted_size, deleted_items FROM account_usage WHERE account_id = ?")
            .bind(account_id)
            .fetch_optional(self.pool())
            .await?;
        let (s, i, ds, di) = row.ok_or(Error::NotFound)?;
        Ok(Usage {
            size: s.max(0) as u64,
            items: i.max(0) as u64,
            deleted_size: ds.max(0) as u64,
            deleted_items: di.max(0) as u64,
        })
    }

    /// The storage limit status of a mailbox. `None` for accounts that are not checked (the public folder
    /// account).
    pub async fn storage_limit_status(&self, account_id: i64) -> Result<StorageLimitStatus> {
        let q = self.effective_quotas(account_id).await?;
        Ok(q.status(self.usage(account_id).await?.size))
    }

    /// May a client write a message into the mailbox (create, save, APPEND, upload)? `Err(QuotaExceeded(
    /// ProhibitSendReceive))` when the mailbox is over its ProhibitSendReceiveQuota.
    pub async fn check_storage_shutoff(&self, account_id: i64) -> Result<()> {
        self.check_deliver_quota(account_id, DeliveryKind::Normal)
            .await
    }

    /// Compatibility wrapper of [`Store::check_storage_shutoff`]; the incoming size never counted. Only
    /// `ex-ews/src/send.rs` and the store tests still call it.
    pub async fn check_receive_quota(&self, account_id: i64, _incoming: u64) -> Result<()> {
        self.check_storage_shutoff(account_id).await
    }

    /// The check of a transport delivery.
    pub async fn check_deliver_quota(&self, account_id: i64, kind: DeliveryKind) -> Result<()> {
        if kind == DeliveryKind::Quota {
            return Ok(());
        }
        let q = self.effective_quotas(account_id).await?;
        if let Some(limit) = q.prohibit_send_receive.0
            && over_quota(
                self.usage(account_id).await?.size,
                limit,
                kind == DeliveryKind::Report,
            )
        {
            return Err(Error::QuotaExceeded(QuotaKind::ProhibitSendReceive));
        }
        Ok(())
    }

    /// May the owner send?
    pub async fn check_send_quota(&self, account_id: i64) -> Result<()> {
        let q = self.effective_quotas(account_id).await?;
        let size = self.usage(account_id).await?.size;
        if q.prohibit_send.0.is_some_and(|n| size > n) {
            return Err(Error::QuotaExceeded(QuotaKind::ProhibitSend));
        }
        if q.prohibit_send_receive.0.is_some_and(|n| size > n) {
            return Err(Error::QuotaExceeded(QuotaKind::ProhibitSendReceive));
        }
        Ok(())
    }
}

/// How the transport opens the mailbox for a delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryKind {
    /// `OpenForNormalMessageDelivery`.
    Normal,
    /// `OpenForSpecialMessageDelivery`: a DSN (class `REPORT.*.DR` or `.NDR`) from inside the organisation.
    Report,
    /// `OpenForQuotaMessageDelivery`: `IPM.Note.StorageQuotaWarning*` from inside the organisation; not checked.
    Quota,
}

/// A container is over a limit when `size > limit`; for a report delivery the limit is
/// first raised by 10%, or by 50 MB when 10% is less than that.
pub fn over_quota(size: u64, limit: u64, for_report_delivery: bool) -> bool {
    let limit = if for_report_delivery {
        let raised = limit.saturating_mul(110) / 100;
        if raised - limit < 52_428_800 {
            limit.saturating_add(52_428_800)
        } else {
            raised
        }
    } else {
        limit
    };
    size > limit
}

/// Which warning message a mailbox gets, if any: the highest limit it is over.
pub fn report_for(status: StorageLimitStatus) -> Option<QuotaMessageClass> {
    match status {
        StorageLimitStatus::MailboxDisabled => Some(QuotaMessageClass::SendReceive),
        StorageLimitStatus::ProhibitSend => Some(QuotaMessageClass::Send),
        StorageLimitStatus::IssueWarning => Some(QuotaMessageClass::Warning),
        _ => None,
    }
}

/// The three message classes of the quota messages (`IPM.Note.StorageQuotaWarning[.Send|.SendReceive]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaMessageClass {
    Warning,
    Send,
    SendReceive,
}

impl QuotaMessageClass {
    pub fn item_class(self) -> &'static str {
        match self {
            Self::Warning => "IPM.Note.StorageQuotaWarning.Warning",
            Self::Send => "IPM.Note.StorageQuotaWarning.Send",
            Self::SendReceive => "IPM.Note.StorageQuotaWarning.SendReceive",
        }
    }
    /// The `X-MS-Exchange-Organization-StorageQuota` header value.
    pub fn header(self) -> &'static str {
        match self {
            Self::Warning => "Warning",
            Self::Send => "Send",
            Self::SendReceive => "SendReceive",
        }
    }
}

/// The quota message Exchange sends (`DsnGenerator.CreateStoreQuotaMessageBody`, texts of
/// `SystemMessages`): the raw MIME, From the postmaster of the organisation. `current` and `max` are bytes;
/// the messages show whole megabytes (`>> 10` on KB values: `GetCurrentSizeText`).
pub fn quota_message(
    class: QuotaMessageClass,
    to: &str,
    postmaster: &str,
    current: u64,
    max: Limit,
    date: &str,
    message_id: &str,
) -> String {
    // Texts: Exchange `SystemMessages` (QuotaWarning*/QuotaSend*/QuotaSendReceive*, QuotaCurrentSize, QuotaMaxSize, SizeInMB).
    let (subject, top, details) = match (class, max.0) {
        (QuotaMessageClass::Warning, Some(_)) => (
            "Your mailbox is almost full.".to_owned(),
            "Your mailbox is almost full.".to_owned(),
            "Please reduce your mailbox size. Delete any items you don't need from your mailbox and empty your Deleted Items folder.",
        ),
        (QuotaMessageClass::Warning, None) => (
            "Your mailbox is becoming too large".to_owned(),
            format!(
                "Your mailbox is becoming too large. The current size is {} MB.",
                current >> 20
            ),
            "Please reduce your mailbox size by deleting items you don't need from your mailbox and emptying your Deleted Items folder.",
        ),
        (QuotaMessageClass::Send, _) => (
            "Your mailbox is full.".to_owned(),
            "Your mailbox is full.".to_owned(),
            "Your mailbox can no longer send messages. Please reduce your mailbox size. Delete any items you don't need from your mailbox and empty your Deleted Items folder. ",
        ),
        (QuotaMessageClass::SendReceive, _) => (
            "Your mailbox is full".to_owned(),
            "Your mailbox is full.".to_owned(),
            "Your mailbox can no longer send or receive messages. Please reduce your mailbox size. Delete any items you don't need from your mailbox and empty your Deleted Items folder.",
        ),
    };
    let cur_mb = format!("{} MB", current >> 20);
    let mut text = format!("{top}\r\n\r\n");
    if let Some(m) = max.0 {
        text.push_str(&format!(
            "{cur_mb} Current size\r\n{} MB Maximum size\r\n",
            m >> 20
        ));
    }
    text.push_str(details);
    text.push_str("\r\n\r\n");
    let mut html = format!(
        "<html>\r\n<Head></head><body><font color=\"#000066\" size=\"3\" face=\"Arial\"><b>{top}</b></font><br><br>\r\n<font color=\"#000000\" size=\"2\" face=\"Tahoma\">"
    );
    if let Some(m) = max.0 {
        let pct = if m == 0 {
            1.0
        } else {
            (current as f64 / m as f64) as f32
        }
        .max(0.1);
        let filled = ((200.0 * pct) as i32).min(200);
        let colour = if class == QuotaMessageClass::Warning {
            "#FFCC00"
        } else {
            "#FF0000"
        };
        html.push_str(&format!(
            "<table cellspacing=0;><tr><td style=\"background-color:{colour};width:{filled};border-left-style:solid;border-top-style:solid;border-bottom-style:solid;border-color:black;border-width:1\">{cur_mb}</td><td style=\"background-color:#ffffff;width:{};border-right-style:solid;border-top-style:solid;border-bottom-style:solid;border-color:black;border-width:1\">&nbsp</td><td><b>{} MB</b></td></tr><tr><td style=\"width:{filled}\"><font color=\"#ffffff\" size=\"0\">Current size</font></td><td style=\"width:{}\">&nbsp</td><td><font color=\"#ffffff\" size=\"0\">Maximum size</font></td></tr></table>",
            200 - filled,
            m >> 20,
            200 - filled
        ));
    }
    html.push_str(&format!("<br>{details}</font>\r\n</body>\r\n</html>"));
    let boundary = format!(
        "_000_{}_",
        message_id.replace(|c: char| !c.is_ascii_alphanumeric(), "")
    );
    format!(
        "MIME-Version: 1.0\r\nFrom: {postmaster}\r\nTo: {to}\r\nDate: {date}\r\nContent-Type: multipart/alternative; differences=Content-Type; boundary=\"{boundary}\"\r\nContent-Language: en-US\r\nMessage-ID: <{message_id}>\r\nImportance: high\r\nX-MS-Exchange-Organization-SCL: -1\r\nX-MS-Exchange-Organization-StorageQuota: {}\r\nSubject: {subject}\r\n\r\n--{boundary}\r\nContent-Type: text/plain; charset=\"us-ascii\"\r\nContent-Transfer-Encoding: 7bit\r\n\r\n{text}\r\n--{boundary}\r\nContent-Type: text/html; charset=\"us-ascii\"\r\nContent-Transfer-Encoding: 7bit\r\n\r\n{html}\r\n--{boundary}--\r\n",
        class.header()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_prints_sizes_like_exchange() {
        assert_eq!(Limit::parse("1.5GB"), Ok(Limit::bytes(1_610_612_736)));
        assert_eq!(Limit::parse("100 MB"), Ok(Limit::bytes(104_857_600)));
        assert_eq!(Limit::parse("Unlimited"), Ok(Limit::UNLIMITED));
        assert_eq!(Limit::parse("2147483648"), Ok(Limit::bytes(2_147_483_648)));
        assert_eq!(
            Limit::parse("1.899 GB (2,039,480,320 bytes)"),
            Ok(Limit::bytes(2_039_480_320))
        );
        assert!(Limit::parse("12 parsecs").is_err());
        assert!(Limit::parse("").is_err());
        assert_eq!(format_size(2_039_480_320), "1.899 GB (2,039,480,320 bytes)");
        assert_eq!(format_size(2_147_483_648), "2 GB (2,147,483,648 bytes)");
        assert_eq!(format_size(1_935_106), "1.845 MB (1,935,106 bytes)");
        assert_eq!(format_size(24_026_884), "22.91 MB (24,026,884 bytes)");
        assert_eq!(format_size(17_579_276), "16.76 MB (17,579,276 bytes)");
        assert_eq!(format_size(0), "0 B (0 bytes)");
        assert_eq!(Limit::UNLIMITED.to_string(), "Unlimited");
    }

    #[test]
    fn status_picks_the_highest_limit_exceeded() {
        let q = EffectiveQuotas {
            issue_warning: Limit::bytes(10),
            prohibit_send: Limit::bytes(20),
            prohibit_send_receive: Limit::bytes(30),
            recoverable_items: Limit::UNLIMITED,
            recoverable_items_warning: Limit::UNLIMITED,
        };
        assert_eq!(q.status(10), StorageLimitStatus::BelowLimit);
        assert_eq!(q.status(11), StorageLimitStatus::IssueWarning);
        assert_eq!(q.status(21), StorageLimitStatus::ProhibitSend);
        assert_eq!(q.status(31), StorageLimitStatus::MailboxDisabled);
    }

    fn q(w: Limit, s: Limit, r: Limit) -> EffectiveQuotas {
        EffectiveQuotas {
            issue_warning: w,
            prohibit_send: s,
            prohibit_send_receive: r,
            recoverable_items: Limit::UNLIMITED,
            recoverable_items_warning: Limit::UNLIMITED,
        }
    }

    #[test]
    fn status_boundaries_and_unlimited_limits() {
        let (b, u) = (Limit::bytes, Limit::UNLIMITED);
        let all = q(b(10), b(20), b(30));
        assert_eq!(all.status(0), StorageLimitStatus::BelowLimit);
        assert_eq!(
            [all.status(10), all.status(20), all.status(30)],
            [
                StorageLimitStatus::BelowLimit,
                StorageLimitStatus::IssueWarning,
                StorageLimitStatus::ProhibitSend
            ]
        );
        assert_eq!(q(u, u, u).status(u64::MAX), StorageLimitStatus::BelowLimit);
        assert_eq!(q(b(10), u, u).status(11), StorageLimitStatus::IssueWarning);
        assert_eq!(q(u, b(20), u).status(21), StorageLimitStatus::ProhibitSend);
        assert_eq!(
            q(u, u, b(30)).status(31),
            StorageLimitStatus::MailboxDisabled
        );
        assert_eq!(
            q(b(10), u, b(30)).status(25),
            StorageLimitStatus::IssueWarning
        );
        assert_eq!(b(0).0, Some(0));
        assert_eq!(
            q(b(0), b(0), b(0)).status(1),
            StorageLimitStatus::MailboxDisabled
        );
        assert_eq!(
            q(b(0), b(0), b(0)).status(0),
            StorageLimitStatus::BelowLimit
        );
    }

    #[test]
    fn status_codes_are_the_exchange_enum_values() {
        use StorageLimitStatus::*;
        assert_eq!(
            [
                BelowLimit,
                IssueWarning,
                ProhibitSend,
                NoChecking,
                MailboxDisabled
            ]
            .map(|s| s.code()),
            [1, 2, 4, 8, 16]
        );
    }
}
