//! The organization's MailTips settings: `Set-OrganizationConfig -MailTipsAllTipsEnabled / -MailTipsExternalRecipientsTipsEnabled /
//! -MailTipsGroupMetricsEnabled / -MailTipsLargeAudienceThreshold / -MailTipsMailboxSourcedTipsEnabled`.
//!
//! Exchange keeps them as bits of `msExchMailTipsSettings` (`OrganizationSchema.MailTipsSettings`: the threshold in bits 0-9, then
//! external recipients, mailbox sourced, group metrics and all tips at bits 11-14). Here they are one directory setting.

use crate::{Result, Store};

pub(crate) const KEY: &str = "org.mailtips";

/// The largest `MailTipsLargeAudienceThreshold` (`RangedValueConstraint<long>(0, 1000)`).
pub const MAX_LARGE_AUDIENCE_THRESHOLD: u32 = 1000;

/// `PerTenantOrganizationConfiguration.Entry` (MailTips part).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailTipsOrg {
    pub all_tips_enabled: bool,
    pub external_recipients_tips_enabled: bool,
    pub group_metrics_enabled: bool,
    pub large_audience_threshold: u32,
    pub mailbox_sourced_tips_enabled: bool,
}

impl Default for MailTipsOrg {
    /// The lab's defaults (2026-12-24): all tips, group metrics and mailbox sourced tips on, external recipient tips off, threshold 25.
    fn default() -> Self {
        Self { all_tips_enabled: true, external_recipients_tips_enabled: false, group_metrics_enabled: true, large_audience_threshold: 25, mailbox_sourced_tips_enabled: true }
    }
}

impl MailTipsOrg {
    pub(crate) fn encode(&self) -> String {
        format!(
            "{},{},{},{},{}",
            u8::from(self.all_tips_enabled),
            u8::from(self.external_recipients_tips_enabled),
            u8::from(self.group_metrics_enabled),
            self.large_audience_threshold,
            u8::from(self.mailbox_sourced_tips_enabled)
        )
    }

    pub(crate) fn decode(s: &str) -> Option<Self> {
        let v: Vec<&str> = s.split(',').collect();
        if v.len() != 5 {
            return None;
        }
        let b = |i: usize| v[i] == "1";
        let t: u32 = v[3].parse().ok()?;
        Some(Self { all_tips_enabled: b(0), external_recipients_tips_enabled: b(1), group_metrics_enabled: b(2), large_audience_threshold: t.min(MAX_LARGE_AUDIENCE_THRESHOLD), mailbox_sourced_tips_enabled: b(4) })
    }
}

impl Store {
    /// The organization's MailTips settings (the defaults until `Set-OrganizationConfig` changes one).
    pub async fn mailtips_org(&self) -> Result<MailTipsOrg> {
        Ok(self.dir_meta(KEY).await?.and_then(|s| MailTipsOrg::decode(&s)).unwrap_or_default())
    }

    pub async fn set_mailtips_org(&self, c: &MailTipsOrg) -> Result<()> {
        self.set_dir_meta(KEY, Some(&c.encode())).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_bad_text_is_the_default() {
        let c = MailTipsOrg { all_tips_enabled: false, external_recipients_tips_enabled: true, group_metrics_enabled: false, large_audience_threshold: 1000, mailbox_sourced_tips_enabled: false };
        assert_eq!(MailTipsOrg::decode(&c.encode()), Some(c));
        assert_eq!(MailTipsOrg::decode("x"), None);
        assert_eq!(MailTipsOrg::default().large_audience_threshold, 25);
    }
}
