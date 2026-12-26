//! The mailbox usage and mailbox features code-behind of `MailboxService.xaml`: `MailboxUsageGetObjectPostAction`,
//! `MailboxFeaturePostAction` (`GetMailboxPostAction`, `GetArchiveStatisticsPostAction`, `GetMaxSendReceiveSize`,
//! `GetAcceptRejectSendersOrMembers`, the litigation hold and recipient limit texts).
//!
//! The cmdlets of exmail answer sizes as the text
//! PowerShell prints (`2 GB (2,147,483,648 bytes)`, `Unlimited`), so the values are read back from that text.

use super::{Engine, Fault, Obj};
use crate::ddi::value::V;

/// `Unlimited<ByteQuantifiedSize>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Limit {
    Unlimited,
    Bytes(u64),
}

/// `Unlimited<ByteQuantifiedSize>.Parse` of the text a cmdlet prints (`Unlimited`, `2 GB (2,147,483,648 bytes)`, `100MB`, a byte count).
/// A missing value is unlimited (the property of the object is a struct, never DBNull).
pub(crate) fn parse_limit(v: &V) -> Limit {
    let t = v.to_text();
    let t = t.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("unlimited") {
        return Limit::Unlimited;
    }
    if let Some(i) = t.find('(') {
        let digits: String = t[i + 1..].chars().take_while(|c| *c != ' ' && *c != ')').filter(char::is_ascii_digit).collect();
        if let Ok(n) = digits.parse() {
            return Limit::Bytes(n);
        }
    }
    let split = t.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ',')).unwrap_or(t.len());
    let num: f64 = t[..split].replace(',', "").parse().unwrap_or(0.0);
    let unit = match t[split..].trim().to_ascii_uppercase().as_str() {
        "KB" => 1u64 << 10,
        "MB" => 1 << 20,
        "GB" => 1 << 30,
        "TB" => 1 << 40,
        _ => 1,
    };
    Limit::Bytes((num * unit as f64) as u64)
}

/// `MailboxPropertiesHelper.UnlimitedByteQuantifiedSizeToString`.
fn limit_text(l: Limit) -> String {
    match l {
        Limit::Unlimited => "unlimited".into(),
        Limit::Bytes(b) => b.to_string(),
    }
}

/// `ByteQuantifiedSize.ToAppropriateUnitFormatString(valueFormat)` with the formats the callers use (`{0:0}` or `{0:0.##}`), invariant culture.
pub(crate) fn size_text(bytes: u64, decimals: u32, unit: impl Fn(&str, &str) -> String) -> String {
    const UNITS: [(u64, &str); 4] = [(1 << 40, "MailboxUsageUnitTB"), (1 << 30, "MailboxUsageUnitGB"), (1 << 20, "MailboxUsageUnitMB"), (1 << 10, "MailboxUsageUnitKB")];
    for (div, key) in UNITS {
        // `ToTB() != 0`: the whole number of units.
        if bytes / div != 0 {
            // Half away from zero on the value at the format's precision (the custom format rounds the digits of the double).
            let scale = 10u128.pow(decimals);
            let scaled = (u128::from(bytes) * scale + u128::from(div) / 2) / u128::from(div);
            let (int, frac) = (scaled / scale, scaled % scale);
            let mut s = int.to_string();
            if decimals > 0 && frac != 0 {
                let f = format!("{frac:0width$}", width = decimals as usize);
                s.push('.');
                s.push_str(f.trim_end_matches('0'));
            }
            return unit(key, &s);
        }
    }
    unit("MailboxUsageUnitB", &bytes.to_string())
}

/// `StatisticsBarState`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Bar {
    Normal = 0,
    Warning = 1,
    Exceeded = 2,
}

fn field<'o>(o: &'o Obj, name: &str) -> Option<&'o V> {
    o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)
}

/// The `Days` of a time span (`14.00:00:00`, `00:30:00`).
fn timespan_days(v: &V) -> i64 {
    let t = v.to_text();
    let t = t.trim();
    match t.split_once('.') {
        Some((d, rest)) if rest.contains(':') => d.trim_start_matches('-').parse().unwrap_or(0),
        _ => 0,
    }
}

/// `StatisticsBarData` as the control panel serializes it (members in alphabetical order, the data contract default).
fn bar_data(percentage: u32, state: Bar, text: String) -> V {
    V::Obj(vec![
        ("__type".into(), V::Str("StatisticsBarData:ECP".into())),
        ("AdditionalInfoText".into(), V::Null),
        ("UsagePercentage".into(), V::Int(i64::from(percentage))),
        ("UsageState".into(), V::Int(state as i64)),
        ("UsageText".into(), V::Str(text)),
    ])
}

/// The data objects `MailboxUsage` is built from (`MailboxPropertiesHelper.MailboxUsage`).
struct Usage<'a> {
    mailbox: &'a Obj,
    database: Option<&'a Obj>,
    mailbox_stats: Option<&'a Obj>,
    archive_stats: Option<&'a Obj>,
}

impl Usage<'_> {
    fn use_database_quota_defaults(&self) -> bool {
        // `!Util.IsDataCenter`: on premises.
        field(self.mailbox, "UseDatabaseQuotaDefaults").and_then(V::as_bool).unwrap_or(false) && self.database.is_some()
    }

    fn use_database_retention_defaults(&self) -> bool {
        field(self.mailbox, "UseDatabaseRetentionDefaults").and_then(V::as_bool).unwrap_or(false) && self.database.is_some()
    }

    fn quota(&self, name: &str) -> Limit {
        let src = match (self.use_database_quota_defaults(), self.database) {
            (true, Some(d)) => d,
            _ => self.mailbox,
        };
        parse_limit(field(src, name).unwrap_or(&V::Null))
    }

    fn retain_deleted_items_for(&self) -> i64 {
        match (self.use_database_retention_defaults(), self.database) {
            (true, Some(d)) => timespan_days(field(d, "DeletedItemRetention").unwrap_or(&V::Null)),
            _ => timespan_days(field(self.mailbox, "RetainDeletedItemsFor").unwrap_or(&V::Null)),
        }
    }

    fn retain_deleted_items_until_backup(&self) -> bool {
        // exmail has no backup: neither the database nor the mailbox object carries the flag.
        let src = match (self.use_database_retention_defaults(), self.database) {
            (true, Some(d)) => d,
            _ => self.mailbox,
        };
        field(src, "RetainDeletedItemsUntilBackup").and_then(V::as_bool).unwrap_or(false)
    }
}

fn total_item_size(stats: &Obj) -> Limit {
    parse_limit(field(stats, "TotalItemSize").unwrap_or(&V::Null))
}

/// `MailboxUsage.CalculateUsagePercentage`.
fn usage_percentage(stats: Option<&Obj>, quota: Limit) -> u32 {
    let Some(stats) = stats else { return 0 };
    let size = total_item_size(stats);
    match (quota, size) {
        (Limit::Unlimited, Limit::Unlimited) => 100,
        (Limit::Unlimited, Limit::Bytes(b)) => {
            if b != 0 {
                3
            } else {
                0
            }
        }
        (Limit::Bytes(q), Limit::Bytes(b)) => {
            if q == 0 {
                0
            } else {
                (b as f64 / q as f64 * 100.0) as u32
            }
        }
        // An unlimited size under a quota is not a value `ByteQuantifiedSize` has.
        (Limit::Bytes(_), Limit::Unlimited) => 0,
    }
}

/// `MailboxUsage.CalculateUsageState`.
fn usage_state(stats: Option<&Obj>, quota: Limit, warning: Limit) -> Bar {
    let Some(stats) = stats else { return Bar::Normal };
    let status = field(stats, "StorageLimitStatus").map(V::to_text).filter(|s| !s.is_empty());
    if let Some(s) = status {
        // `StorageLimitStatus`: ProhibitSend (4) and MailboxDisabled (16) exceed, IssueWarning (2) warns.
        let has = |n: &str| s.split(',').any(|p| p.trim().eq_ignore_ascii_case(n));
        if has("ProhibitSend") || has("MailboxDisabled") {
            return Bar::Exceeded;
        }
        if has("IssueWarning") {
            return Bar::Warning;
        }
        return Bar::Normal;
    }
    let Limit::Bytes(size) = total_item_size(stats) else { return Bar::Normal };
    if let Limit::Bytes(q) = quota
        && size > q
    {
        return Bar::Exceeded;
    }
    if let Limit::Bytes(w) = warning
        && size > w
    {
        return Bar::Warning;
    }
    Bar::Normal
}

impl Engine<'_> {
    fn text(&self, key: &str, fallback: &str) -> String {
        self.host.string(key).unwrap_or_else(|| fallback.to_owned())
    }

    fn unit_text(&self, key: &str, v: &str) -> String {
        let fallback = match key {
            "MailboxUsageUnitTB" => "{0} TB",
            "MailboxUsageUnitGB" => "{0} GB",
            "MailboxUsageUnitMB" => "{0} MB",
            "MailboxUsageUnitKB" => "{0} KB",
            _ => "{0} B",
        };
        self.text(key, fallback).replace("{0}", v)
    }

    /// `Unlimited<ByteQuantifiedSize>.ToAppropriateUnitFormatString()` (`{0:0.##}`).
    fn limit_to_text(&self, l: Limit) -> String {
        match l {
            Limit::Unlimited => self.text("Unlimited", "Unlimited"),
            Limit::Bytes(b) => size_text(b, 2, |k, v| self.unit_text(k, v)),
        }
    }

    /// `MailboxUsage.BuildUsageText`.
    fn usage_text(&self, stats: Option<&Obj>, quota: Limit) -> String {
        let fmt = if quota == Limit::Unlimited { self.text("MailboxUsageWithUnlimitedText", "{0} used. The quota is unlimited.") } else { self.text("MailboxUsageText", "{0} used, {1}% of {2}.") };
        let used = match stats {
            None => self.limit_to_text(Limit::Bytes(0)),
            Some(s) => self.limit_to_text(total_item_size(s)),
        };
        fmt.replace("{0}", &used).replace("{1}", &usage_percentage(stats, quota).to_string()).replace("{2}", &self.limit_to_text(quota))
    }

    fn data(&self, name: &str) -> Option<Obj> {
        self.objects.get(name).and_then(|d| d.value.clone())
    }

    /// `MailboxPropertiesHelper.MailboxUsageGetObjectPostAction`.
    pub(super) fn mailbox_usage_post_action(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(super::hooks::no_row());
        }
        let Some(mbx) = self.data("Mailbox") else { return Ok(()) };
        let (db, stats, archive) = (self.data("MailboxDatabase"), self.data("MailboxStatistics"), self.data("ArchiveStatistics"));
        let u = Usage { mailbox: &mbx, database: db.as_ref(), mailbox_stats: stats.as_ref(), archive_stats: archive.as_ref() };
        let send = u.quota("ProhibitSendQuota");
        let warn = u.quota("IssueWarningQuota");
        let bar = bar_data(usage_percentage(u.mailbox_stats, send), usage_state(u.mailbox_stats, send, warn), self.usage_text(u.mailbox_stats, send));
        // Unlimited only when the mailbox's own prohibit send quota is unlimited and the database defaults do not apply.
        let own_unlimited = parse_limit(field(&mbx, "ProhibitSendQuota").unwrap_or(&V::Null)) == Limit::Unlimited;
        let usage_unlimited = !(u.use_database_quota_defaults() || !own_unlimited);
        let row = &mut self.rows[0];
        row.set("MailboxUsage", bar);
        row.set("IsMailboxUsageUnlimited", V::Bool(usage_unlimited));
        row.set("IssueWarningQuota", V::Str(limit_text(warn)));
        row.set("ProhibitSendQuota", V::Str(limit_text(send)));
        row.set("ProhibitSendReceiveQuota", V::Str(limit_text(u.quota("ProhibitSendReceiveQuota"))));
        row.set("RetainDeletedItemsFor", V::Str(u.retain_deleted_items_for().to_string()));
        row.set("RetainDeletedItemsUntilBackup", V::Bool(u.retain_deleted_items_until_backup()));
        Ok(())
    }

    /// `MailboxPropertiesHelper.MailboxFeaturePostAction`.
    pub(super) fn mailbox_feature_post_action(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(super::hooks::no_row());
        }
        if let Some(mbx) = self.data("Mailbox") {
            self.get_mailbox_post_action(&mbx);
            self.get_archive_statistics_post_action(&mbx);
        }
        // `val["RawIdentity"] = ((ADObjectId)val["Identity"]).ToString()`.
        let raw = match self.rows[0].get("Identity") {
            V::Id { raw, .. } => V::Str(raw),
            other => other,
        };
        self.rows[0].set("RawIdentity", raw);
        self.get_max_send_receive_size();
        self.get_accept_reject_senders_or_members();
        // `Unlimited<EnhancedTimeSpan>` / `Unlimited<int>` to text.
        let dur = match self.rows[0].get("LitigationHoldDuration") {
            V::Null => "unlimited".to_owned(),
            v if v.to_text().eq_ignore_ascii_case("unlimited") => "unlimited".to_owned(),
            v => timespan_days(&v).to_string(),
        };
        self.rows[0].set("LitigationHoldDuration", V::Str(dur));
        let lim = match self.rows[0].get("RecipientLimits") {
            V::Null => "unlimited".to_owned(),
            v if v.to_text().eq_ignore_ascii_case("unlimited") => "unlimited".to_owned(),
            v => v.to_text(),
        };
        self.rows[0].set("RecipientLimits", V::Str(lim));
        Ok(())
    }

    /// `GetMailboxPostAction`: what an archive makes of the mailbox.
    pub(super) fn get_mailbox_post_action(&mut self, mbx: &Obj) {
        let rtd = super::hooks::rtd_number(field(mbx, "RecipientTypeDetails").unwrap_or(&V::Null));
        let is_user_mailbox = field(mbx, "RecipientType").is_some_and(|v| v.to_text().eq_ignore_ascii_case("UserMailbox"));
        // `ExchangeVersion >= Exchange2010`: every object exmail serves is a 15.x object. Legacy mailboxes (8) cannot have an archive;
        // the remote mailbox kinds can.
        let can_have = (is_user_mailbox && rtd != 8) || matches!(rtd, 2_147_483_648 | 8_589_934_592 | 17_179_869_184 | 34_359_738_368);
        // `ArchiveState`: None 0, Local 1, HostedProvisioned 2, HostedPending 3, OnPremises 4.
        let state = match field(mbx, "ArchiveState").map(V::to_text).unwrap_or_default().trim().to_ascii_lowercase().as_str() {
            "local" => 1,
            "hostedprovisioned" => 2,
            "hostedpending" => 3,
            "onpremises" => 4,
            _ => 0,
        };
        let row = &mut self.rows[0];
        for (col, v) in [("MailboxCanHaveArchive", can_have), ("EnableArchive", state > 0), ("HasArchive", state > 0), ("RemoteArchive", state == 2 || state == 3)] {
            // `TrySetColumnValue`: only a column the table has.
            row.set(col, V::Bool(v));
        }
    }

    /// `GetArchiveStatisticsPostAction` as the `PostAction` of an `If` (`EditArchiveMailbox.xaml`).
    pub(super) fn archive_statistics_hook(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(super::hooks::no_row());
        }
        if let Some(mbx) = self.data("Mailbox") {
            self.get_archive_statistics_post_action(&mbx);
        }
        Ok(())
    }

    /// `GetArchiveStatisticsPostAction`: the archive's bar and the mailbox quota text.
    fn get_archive_statistics_post_action(&mut self, mbx: &Obj) {
        let (db, archive) = (self.data("MailboxDatabase"), self.data("ArchiveStatistics"));
        let u = Usage { mailbox: mbx, database: db.as_ref(), mailbox_stats: None, archive_stats: archive.as_ref() };
        let quota = parse_limit(field(mbx, "ArchiveQuota").unwrap_or(&V::Null));
        let warn = parse_limit(field(mbx, "ArchiveWarningQuota").unwrap_or(&V::Null));
        let bar = bar_data(usage_percentage(u.archive_stats, quota), usage_state(u.archive_stats, quota, warn), self.usage_text(u.archive_stats, quota));
        self.rows[0].set("ArchiveUsage", bar);
        self.rows[0].set("MailboxQuota", V::Str(limit_text(u.quota("ProhibitSendQuota"))));
    }

    /// `GetMaxSendReceiveSize`: unlimited is null, a size is its kilobytes.
    pub(super) fn get_max_send_receive_size(&mut self) {
        for col in ["MaxSendSize", "MaxReceiveSize"] {
            let v = self.rows[0].get(col);
            if v == V::Null {
                continue;
            }
            let out = match parse_limit(&v) {
                Limit::Unlimited => V::Null,
                Limit::Bytes(b) => V::Str((b / 1024).to_string()),
            };
            self.rows[0].set(col, out);
        }
    }

    /// `GetAcceptRejectSendersOrMembers`: an empty list is null.
    pub(super) fn get_accept_reject_senders_or_members(&mut self) {
        for col in ["AcceptMessagesOnlyFromSendersOrMembers", "RejectMessagesFromSendersOrMembers"] {
            if matches!(self.rows[0].get(col), V::List(l) if l.is_empty()) {
                self.rows[0].set(col, V::Null);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_read_back_from_the_printed_text() {
        let s = |t: &str| V::Str(t.to_owned());
        assert_eq!(parse_limit(&s("2 GB (2,147,483,648 bytes)")), Limit::Bytes(2_147_483_648));
        assert_eq!(parse_limit(&s("Unlimited")), Limit::Unlimited);
        assert_eq!(parse_limit(&V::Null), Limit::Unlimited);
        assert_eq!(parse_limit(&s("100MB")), Limit::Bytes(100 << 20));
        assert_eq!(parse_limit(&s("1.5 KB")), Limit::Bytes(1536));
        assert_eq!(parse_limit(&s("0 B (0 bytes)")), Limit::Bytes(0));
    }

    #[test]
    fn byte_sizes_use_the_largest_whole_unit_and_two_decimals() {
        let u = |k: &str, v: &str| format!("{v} {}", k.trim_start_matches("MailboxUsageUnit"));
        assert_eq!(size_text(0, 2, u), "0 B");
        assert_eq!(size_text(1023, 2, u), "1023 B");
        assert_eq!(size_text(1024, 2, u), "1 KB");
        assert_eq!(size_text(1152, 2, u), "1.13 KB");
        assert_eq!(size_text(2_147_483_648, 2, u), "2 GB");
        assert_eq!(size_text(2_469_396_480, 2, u), "2.3 GB");
        assert_eq!(size_text(2_039_480_320, 2, u), "1.9 GB");
        assert_eq!(size_text(107_374_182_400, 2, u), "100 GB");
        assert_eq!(size_text(1 << 40, 2, u), "1 TB");
        assert_eq!(size_text(1536, 0, u), "2 KB");
    }

    #[test]
    fn the_bar_follows_the_quota_and_the_storage_limit_status() {
        let stats = |size: &str, status: Option<&str>| -> Obj {
            let mut o: Obj = vec![("TotalItemSize".into(), V::Str(size.into()))];
            if let Some(s) = status {
                o.push(("StorageLimitStatus".into(), V::Str(s.into())));
            }
            o
        };
        let (q, w) = (Limit::Bytes(1000), Limit::Bytes(800));
        assert_eq!(usage_percentage(None, q), 0);
        assert_eq!(usage_percentage(Some(&stats("500 B (500 bytes)", None)), q), 50);
        assert_eq!(usage_percentage(Some(&stats("1 B (1 bytes)", None)), Limit::Unlimited), 3);
        assert_eq!(usage_percentage(Some(&stats("0 B (0 bytes)", None)), Limit::Unlimited), 0);
        assert!(usage_state(Some(&stats("900 B (900 bytes)", None)), q, w) == Bar::Warning);
        assert!(usage_state(Some(&stats("1001 B (1001 bytes)", None)), q, w) == Bar::Exceeded);
        assert!(usage_state(Some(&stats("1 B (1 bytes)", Some("ProhibitSend"))), q, w) == Bar::Exceeded);
        assert!(usage_state(Some(&stats("999 B (999 bytes)", Some("IssueWarning"))), q, w) == Bar::Warning);
        assert!(usage_state(Some(&stats("999 B (999 bytes)", Some("BelowLimit"))), q, w) == Bar::Normal);
        assert!(usage_state(None, q, w) == Bar::Normal);
    }
}
