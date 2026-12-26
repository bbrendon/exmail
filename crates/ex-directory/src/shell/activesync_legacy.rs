//! The old `ActiveSync` names Exchange still has beside the `MobileDevice` ones: `Get-ActiveSyncDevice`,
//! `Get-ActiveSyncDeviceStatistics`, `Clear-ActiveSyncDevice`, `Remove-ActiveSyncDevice` and the four
//! `*-ActiveSyncMailboxPolicy` cmdlets. The control panel asks for them in its role expressions
//! (`ecp/PhoneVoice/Web.config`), so a user without them loses pages.
//!
//! The device ones work on ActiveSync partnerships only, which are the only
//! ones exmail has. Output compared with the lab Exchange SE (`| fl *`).

use super::args::{Bound, Kind, Param, p};
use super::fmt::{Cell, Obj};
use super::{Ctx, Error, Out, mobile, mobilepolicy};

/// The policy parameters whose names differ: (`ActiveSync` cmdlet, `MobileDevice` cmdlet).
// The properties of `NewActiveSyncMailboxPolicy` against those of `NewMobilePolicy` (the same stored settings)
const RENAMED: [(&str, &str); 10] = [
    ("DevicePasswordEnabled", "PasswordEnabled"),
    ("AlphanumericDevicePasswordRequired", "AlphanumericPasswordRequired"),
    ("AllowSimpleDevicePassword", "AllowSimplePassword"),
    ("MinDevicePasswordLength", "MinPasswordLength"),
    ("MaxInactivityTimeDeviceLock", "MaxInactivityTimeLock"),
    ("MaxDevicePasswordFailedAttempts", "MaxPasswordFailedAttempts"),
    ("DevicePasswordExpiration", "PasswordExpiration"),
    ("DevicePasswordHistory", "PasswordHistory"),
    ("MinDevicePasswordComplexCharacters", "MinPasswordComplexCharacters"),
    ("IsDefaultPolicy", "IsDefault"),
];

/// `Get-ActiveSyncMailboxPolicy | fl *` of the lab: (property, the property of the `MobileDevice` object).
const POLICY_VIEW: &[(&str, &str)] = &[
    ("AlphanumericDevicePasswordRequired", "AlphanumericPasswordRequired"),
    ("DevicePasswordEnabled", "PasswordEnabled"),
    ("AllowSimpleDevicePassword", "AllowSimplePassword"),
    ("MinDevicePasswordLength", "MinPasswordLength"),
    ("IsDefaultPolicy", "IsDefault"),
    ("MaxInactivityTimeDeviceLock", "MaxInactivityTimeLock"),
    ("MaxDevicePasswordFailedAttempts", "MaxPasswordFailedAttempts"),
    ("DevicePasswordExpiration", "PasswordExpiration"),
    ("DevicePasswordHistory", "PasswordHistory"),
    ("MinDevicePasswordComplexCharacters", "MinPasswordComplexCharacters"),
    ("AllowNonProvisionableDevices", "AllowNonProvisionableDevices"),
    ("AttachmentsEnabled", "AttachmentsEnabled"),
    ("DeviceEncryptionEnabled", "DeviceEncryptionEnabled"),
    ("RequireStorageCardEncryption", "RequireStorageCardEncryption"),
    ("PasswordRecoveryEnabled", "PasswordRecoveryEnabled"),
    ("DevicePolicyRefreshInterval", "DevicePolicyRefreshInterval"),
    ("MaxAttachmentSize", "MaxAttachmentSize"),
    ("WSSAccessEnabled", "WSSAccessEnabled"),
    ("UNCAccessEnabled", "UNCAccessEnabled"),
    ("IsDefault", "IsDefault"),
    ("AllowApplePushNotifications", "AllowApplePushNotifications"),
    ("AllowStorageCard", "AllowStorageCard"),
    ("AllowCamera", "AllowCamera"),
    ("RequireDeviceEncryption", "RequireDeviceEncryption"),
    ("AllowUnsignedApplications", "AllowUnsignedApplications"),
    ("AllowUnsignedInstallationPackages", "AllowUnsignedInstallationPackages"),
    ("AllowWiFi", "AllowWiFi"),
    ("AllowTextMessaging", "AllowTextMessaging"),
    ("AllowPOPIMAPEmail", "AllowPOPIMAPEmail"),
    ("AllowIrDA", "AllowIrDA"),
    ("RequireManualSyncWhenRoaming", "RequireManualSyncWhenRoaming"),
    ("AllowDesktopSync", "AllowDesktopSync"),
    ("AllowHTMLEmail", "AllowHTMLEmail"),
    ("RequireSignedSMIMEMessages", "RequireSignedSMIMEMessages"),
    ("RequireEncryptedSMIMEMessages", "RequireEncryptedSMIMEMessages"),
    ("AllowSMIMESoftCerts", "AllowSMIMESoftCerts"),
    ("AllowBrowser", "AllowBrowser"),
    ("AllowConsumerEmail", "AllowConsumerEmail"),
    ("AllowRemoteDesktop", "AllowRemoteDesktop"),
    ("AllowInternetSharing", "AllowInternetSharing"),
    ("AllowBluetooth", "AllowBluetooth"),
    ("MaxCalendarAgeFilter", "MaxCalendarAgeFilter"),
    ("MaxEmailAgeFilter", "MaxEmailAgeFilter"),
    ("RequireSignedSMIMEAlgorithm", "RequireSignedSMIMEAlgorithm"),
    ("RequireEncryptionSMIMEAlgorithm", "RequireEncryptionSMIMEAlgorithm"),
    ("AllowSMIMEEncryptionAlgorithmNegotiation", "AllowSMIMEEncryptionAlgorithmNegotiation"),
    ("MaxEmailBodyTruncationSize", "MaxEmailBodyTruncationSize"),
    ("MaxEmailHTMLBodyTruncationSize", "MaxEmailHTMLBodyTruncationSize"),
    ("UnapprovedInROMApplicationList", "UnapprovedInROMApplicationList"),
    ("ApprovedApplicationList", "ApprovedApplicationList"),
    ("AllowExternalDeviceManagement", "AllowExternalDeviceManagement"),
    ("MobileOTAUpdateMode", "MobileOTAUpdateMode"),
    ("AllowMobileOTAUpdate", "AllowMobileOTAUpdate"),
    ("IrmEnabled", "IrmEnabled"),
    ("AdminDisplayName", "AdminDisplayName"),
    ("ExchangeVersion", "ExchangeVersion"),
    ("Name", "Name"),
    ("DistinguishedName", "DistinguishedName"),
    ("Identity", "Identity"),
    ("Guid", "Guid"),
    ("ObjectCategory", "ObjectCategory"),
    ("ObjectClass", "ObjectClass"),
    ("WhenChanged", "WhenChanged"),
    ("WhenCreated", "WhenCreated"),
    ("WhenChangedUTC", "WhenChangedUTC"),
    ("WhenCreatedUTC", "WhenCreatedUTC"),
    ("OrganizationId", "OrganizationId"),
    ("Id", "Id"),
    ("OriginatingServer", "OriginatingServer"),
    ("IsValid", "IsValid"),
    ("ObjectState", "ObjectState"),
];

fn deprecated(ctx: &mut Ctx<'_>, old: &str, new: &str) {
    ctx.warn(format!(
        "The {old} cmdlet will be removed in a future version of Exchange. Use the {new} cmdlet instead. If you have any scripts that use the {old} cmdlet, update them to use the {new} cmdlet.  For more information, see http://go.microsoft.com/fwlink/p/?LinkId=254711."
    ));
}

/// Registers the parameters (those the lab's `Get-Command` shows).
pub(super) fn specs(
    add: &mut dyn FnMut(&'static str, Vec<Param>, &'static [&'static str], &'static [&'static str]),
) {
    add(
        "Get-ActiveSyncDevice",
        vec![
            p("Identity", Kind::Str).sets(&["Identity"]),
            p("Mailbox", Kind::Str).sets(&["Mailbox"]).mandatory(&["Mailbox"]),
            p("OrganizationalUnit", Kind::Str),
            p("ResultSize", Kind::Unlimited),
            p("SortBy", Kind::Str),
            p("Filter", Kind::Str),
            p("Monitoring", Kind::Switch),
        ],
        &["Identity", "Mailbox"],
        &["Identity"],
    );
    add(
        "Get-ActiveSyncDeviceStatistics",
        vec![
            p("Identity", Kind::Str).sets(&["Identity"]).mandatory(&["Identity"]),
            p("Mailbox", Kind::Str).sets(&["Mailbox"]).mandatory(&["Mailbox"]),
            p("GetMailboxLog", Kind::Switch),
            p("NotificationEmailAddresses", Kind::List),
            p("ShowRecoveryPassword", Kind::Switch),
        ],
        &["Identity", "Mailbox"],
        &["Identity"],
    );
    add(
        "Clear-ActiveSyncDevice",
        vec![
            p("Identity", Kind::Str).req(),
            p("NotificationEmailAddresses", Kind::List),
            p("Cancel", Kind::Switch),
        ],
        &[],
        &["Identity"],
    );
    add("Remove-ActiveSyncDevice", vec![p("Identity", Kind::Str).req()], &[], &["Identity"]);
    add("Get-ActiveSyncMailboxPolicy", vec![p("Identity", Kind::Str)], &[], &["Identity"]);
    let renamed = || {
        let mut v = mobilepolicy::policy_params();
        for x in &mut v {
            if let Some((old, _)) = RENAMED.iter().find(|(_, new)| *new == x.name) {
                x.name = old;
            }
        }
        // both names of the default flag exist on the ActiveSync cmdlets
        v.push(p("IsDefault", Kind::Bool));
        v
    };
    let mut new = renamed();
    new.push(p("Name", Kind::Str).req());
    add("New-ActiveSyncMailboxPolicy", new, &[], &[]);
    let mut set = renamed();
    set.push(p("Identity", Kind::Str).req());
    set.push(p("Name", Kind::Str));
    add("Set-ActiveSyncMailboxPolicy", set, &[], &["Identity"]);
    add(
        "Remove-ActiveSyncMailboxPolicy",
        vec![p("Identity", Kind::Str).req(), p("Force", Kind::Switch)],
        &[],
        &["Identity"],
    );
}

/// `ActiveSyncDevice` / `ActiveSyncDeviceConfiguration`: the version is `DeviceActiveSyncVersion`, first in the lab's list,
/// and there is no `ClientVersion`.
fn device_object(o: Obj) -> Obj {
    let version = o.get("ClientVersion").cloned().unwrap_or(Cell::Empty);
    let mut out = Obj::new().with("DeviceActiveSyncVersion", version);
    out.props.extend(o.props.into_iter().filter(|(n, _)| *n != "ClientVersion"));
    out
}

pub(crate) async fn get_device(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let mut out = mobile::get_mobile_device(ctx, b).await?;
    for _ in &out.objs {
        deprecated(ctx, "Get-ActiveSyncDevice", "Get-MobileDevice");
    }
    out.objs = out.objs.into_iter().map(device_object).collect();
    Ok(out)
}

pub(crate) async fn get_statistics(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    deprecated(ctx, "Get-ActiveSyncDeviceStatistics", "Get-MobileDeviceStatistics");
    let mut out = mobile::get_mobile_device_statistics(ctx, b).await?;
    out.objs = out.objs.into_iter().map(device_object).collect();
    Ok(out)
}

pub(crate) async fn clear_device(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    deprecated(ctx, "Clear-ActiveSyncDevice", "Clear-MobileDevice");
    mobile::clear_mobile_device(ctx, b).await
}

pub(crate) async fn remove_device(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    deprecated(ctx, "Remove-ActiveSyncDevice", "Remove-MobileDevice");
    mobile::remove_mobile_device(ctx, b).await
}

fn policy_view(mut out: Out) -> Out {
    out.objs = out
        .objs
        .into_iter()
        .map(|o| {
            let mut v = Obj::new();
            for (name, from) in POLICY_VIEW {
                if let Some(c) = o.get(from) {
                    v.props.push((name, c.clone()));
                }
            }
            v
        })
        .collect();
    out
}

fn as_mobile(mut b: Bound) -> Bound {
    for (old, new) in RENAMED {
        b.rename(old, new);
    }
    b
}

pub(crate) async fn get_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    deprecated(ctx, "Get-ActiveSyncMailboxPolicy", "Get-MobileDeviceMailboxPolicy");
    Ok(policy_view(mobilepolicy::get(ctx, b).await?))
}

pub(crate) async fn new_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    deprecated(ctx, "New-ActiveSyncMailboxPolicy", "New-MobileDeviceMailboxPolicy");
    Ok(policy_view(mobilepolicy::new(ctx, as_mobile(b)).await?))
}

pub(crate) async fn set_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    deprecated(ctx, "Set-ActiveSyncMailboxPolicy", "Set-MobileDeviceMailboxPolicy");
    mobilepolicy::set(ctx, as_mobile(b)).await
}

pub(crate) async fn remove_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    deprecated(ctx, "Remove-ActiveSyncMailboxPolicy", "Remove-MobileMailboxPolicy");
    mobilepolicy::remove(ctx, b).await
}
