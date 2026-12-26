//! `Get-TransportConfig`, `Set-TransportConfig`.
//!
//! The properties modelled are the ones the transport of this server uses or an administrator commonly sets; the
//! rest of the container (journaling, shadow redundancy, transport rule limits, ...) is not.

use super::args::Bound;
use super::common::apply_multi;
use super::fmt::{Cell, Obj};
use super::quota::{fmt_timespan, parse_quota, parse_timespan};
use super::{Ctx, Error, Out};
use crate::transport::config::{self, TransportConfig};
use crate::transport::receive::parse_range;
use ex_store::{Limit, format_size};
use std::time::Duration;

/// The default view of `Get-TransportConfig`: a `ListControl` of `exchange.format.ps1xml`
/// (`Microsoft.Exchange.Data.Directory.SystemConfiguration.TransportConfigContainer`), in that order. Only the
/// properties exmail has are shown (`Format-List` skips what an object lacks).
const VIEW: &[&str] = &[
    "AddressBookPolicyRoutingEnabled",
    "AnonymousSenderToRecipientRatePerHour",
    "ClearCategories",
    "ConvertDisclaimerWrapperToEml",
    "DsnConversionMode",
    "JournalArchivingEnabled",
    "ExternalDelayDsnEnabled",
    "ExternalDsnDefaultLanguage",
    "ExternalDsnLanguageDetectionEnabled",
    "ExternalDsnMaxMessageAttachSize",
    "ExternalDsnReportingAuthority",
    "ExternalDsnSendHtml",
    "ExternalPostmasterAddress",
    "GenerateCopyOfDSNFor",
    "HygieneSuite",
    "InternalDelayDsnEnabled",
    "InternalDsnDefaultLanguage",
    "InternalDsnLanguageDetectionEnabled",
    "InternalDsnMaxMessageAttachSize",
    "InternalDsnReportingAuthority",
    "InternalDsnSendHtml",
    "InternalSMTPServers",
    "JournalingReportNdrTo",
    "LegacyJournalingMigrationEnabled",
    "LegacyArchiveJournalingEnabled",
    "LegacyArchiveLiveJournalingEnabled",
    "RedirectUnprovisionedUserMessagesForLegacyArchiveJournaling",
    "RedirectDLMessagesForLegacyArchiveJournaling",
    "MaxDumpsterSizePerDatabase",
    "MaxDumpsterTime",
    "MaxReceiveSize",
    "MaxRecipientEnvelopeLimit",
    "MaxRetriesForLocalSiteShadow",
    "MaxRetriesForRemoteSiteShadow",
    "MaxSendSize",
    "MigrationEnabled",
    "OpenDomainRoutingEnabled",
    "RejectMessageOnShadowFailure",
    "Rfc2231EncodingEnabled",
    "SafetyNetHoldTime",
    "ShadowHeartbeatFrequency",
    "ShadowMessageAutoDiscardInterval",
    "ShadowMessagePreferenceSetting",
    "ShadowRedundancyEnabled",
    "ShadowResubmitTimeSpan",
    "SupervisionTags",
    "TLSReceiveDomainSecureList",
    "TLSSendDomainSecureList",
    "VerifySecureSubmitEnabled",
    "VoicemailJournalingEnabled",
    "HeaderPromotionModeSetting",
    "Xexch50Enabled",
];

/// `Unlimited<ByteQuantifiedSize>` with `RangedUnlimitedConstraint(0 KB, 2097151 KB)`.
pub(super) fn size(param: &str, text: &str) -> Result<Option<u64>, Error> {
    let l = parse_quota(param, text)?;
    const MAX: u64 = 2_097_151 * 1024;
    match l.0 {
        Some(n) if n > MAX => Err(Error::new(format!(
            "Cannot bind parameter '{param}' to the target. Exception setting \"{param}\": \"The property, ({}), is out of range. The valid range is from 0 B (0 bytes) to {} or unlimited.\"",
            format_size(n),
            format_size(MAX)
        ))),
        other => Ok(other),
    }
}

fn object(c: &TransportConfig) -> Obj {
    Obj::new()
        .with("Identity", Cell::text("Transport Settings"))
        .with("Name", Cell::text("Transport Settings"))
        .with(
            "MaxSendSize",
            Cell::text(Limit(c.max_send_size).to_string()),
        )
        .with(
            "MaxReceiveSize",
            Cell::text(Limit(c.max_receive_size).to_string()),
        )
        .with(
            "MaxRecipientEnvelopeLimit",
            c.max_recipient_envelope_limit
                .map_or(Cell::text("Unlimited"), |n| Cell::Int(i64::from(n))),
        )
        .with(
            "InternalSMTPServers",
            Cell::multi(c.internal_smtp_servers.iter().cloned()),
        )
        .with(
            "Rfc2231EncodingEnabled",
            Cell::Bool(c.rfc2231_encoding_enabled),
        )
        .with(
            "ExternalPostmasterAddress",
            Cell::opt(c.external_postmaster_address.as_deref()),
        )
        .with(
            "MaxDumpsterTime",
            Cell::text(fmt_timespan(Duration::from_secs(c.max_dumpster_time))),
        )
        .with(
            "OpenDomainRoutingEnabled",
            Cell::Bool(c.open_domain_routing_enabled),
        )
        .with(
            "JournalingReportNdrTo",
            Cell::text(c.journaling_report_ndr_to.as_deref().unwrap_or("<>")),
        )
}

/// `-Identity` of the singleton: `Transport Settings`.
fn check_identity(ctx: &Ctx<'_>, b: &Bound) -> Result<(), Error> {
    match b.str("Identity") {
        Some(i) if !i.eq_ignore_ascii_case("Transport Settings") => Err(Error::new(format!(
            "The operation couldn't be performed because object '{i}' couldn't be found on '{}'.",
            ctx.env.hostname
        ))),
        _ => Ok(()),
    }
}

pub(crate) async fn get_transport_config(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    check_identity(ctx, &b)?;
    let c = config::load(ctx.store).await?;
    Ok(Out::list_of(vec![object(&c)], VIEW))
}

pub(crate) async fn set_transport_config(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    check_identity(ctx, &b)?;
    let mut c = config::edit(ctx.store).await?;
    if let Some(v) = b.str("MaxReceiveSize") {
        c.max_receive_size = size("MaxReceiveSize", v)?;
    }
    if let Some(v) = b.str("MaxSendSize") {
        c.max_send_size = size("MaxSendSize", v)?;
    }
    if let Some(n) = b.int("MaxRecipientEnvelopeLimit") {
        c.max_recipient_envelope_limit = if n == -1 {
            None
        } else if (0..=i64::from(i32::MAX)).contains(&n) {
            Some(n as u32)
        } else {
            return Err(Error::new(format!(
                "Cannot bind parameter 'MaxRecipientEnvelopeLimit' to the target. Exception setting \"MaxRecipientEnvelopeLimit\": \"The property, ({n}), is out of range. The valid range is from 0 to 2147483647 or unlimited.\""
            )));
        };
    }
    if let Some(m) = b.multi("InternalSMTPServers") {
        let conv = |items: &[String]| -> Result<Vec<String>, Error> {
            items
                .iter()
                .map(|i| {
                    parse_range(i).map(|r| r.3).map_err(|e| {
                        Error::new(format!("Cannot process argument transformation on parameter 'InternalSMTPServers'. Cannot convert value \"{i}\" to type \"Microsoft.Exchange.Data.IPRange\". Error: \"{e}\""))
                    })
                })
                .collect()
        };
        let m = super::args::Multi {
            replace: m.replace.as_deref().map(conv).transpose()?,
            add: conv(&m.add)?,
            remove: conv(&m.remove)?,
        };
        c.internal_smtp_servers = apply_multi(c.internal_smtp_servers.clone(), &m);
    }
    if let Some(v) = b.bool("Rfc2231EncodingEnabled") {
        c.rfc2231_encoding_enabled = v;
    }
    if let Some(v) = b.bool("OpenDomainRoutingEnabled") {
        c.open_domain_routing_enabled = v;
    }
    if b.is_null("ExternalPostmasterAddress") {
        c.external_postmaster_address = None;
    } else if let Some(v) = b.str("ExternalPostmasterAddress") {
        // `SetTransportConfig.InternalValidate`: `InvalidPostMasterAddressException` for an invalid or the null address.
        let ok = v != "<>"
            && v.split_once('@').is_some_and(|(l, d)| {
                !l.is_empty() && d.contains('.') && !v.chars().any(char::is_whitespace)
            });
        if !ok {
            return Err(Error::new("The postmaster address is invalid."));
        }
        c.external_postmaster_address = Some(v.to_owned());
    }
    if let Some(v) = b.str("JournalingReportNdrTo") {
        let v = v.trim();
        if v == "<>" {
            c.journaling_report_ndr_to = None;
        } else {
            let ok = v.split_once('@').is_some_and(|(l, d)| !l.is_empty() && d.contains('.') && !d.contains('@') && !v.contains(char::is_whitespace) && v.len() <= 320);
            if !ok {
                return Err(Error::new(format!(
                    "Cannot process argument transformation on parameter 'JournalingReportNdrTo'. Cannot convert value \"{v}\" to type \"Microsoft.Exchange.Data.SmtpAddress\". Error: \"The email address \"{v}\" isn't correct. Please use this format: user name, the @ sign, followed by the domain name. For example, tonysmith@contoso.com or tony.smith@contoso.com.\""
                )));
            }
            let snap = ctx.snapshot().await?;
            let contact = matches!(snap.resolve(v), Some(crate::Recipient::Contact { .. }));
            if !contact {
                ctx.warn("Any mail sent to the address used for undeliverable journal reports won't be journaled and won't honor transport and mailbox rules settings. It's recommended that you create a dedicated mailbox for undeliverable journal reports.");
            }
            c.journaling_report_ndr_to = Some(v.to_owned());
        }
    }
    if let Some(v) = b.str("MaxDumpsterTime") {
        let d = parse_timespan("MaxDumpsterTime", v)?;
        c.max_dumpster_time = d.as_secs();
    }
    super::common::mark_replaced(&b, &mut c, &[("InternalSMTPServers", "/internal_smtp_servers".into())]);
    config::save_changes(ctx.store, &c).await?;
    Ok(Out::none())
}
