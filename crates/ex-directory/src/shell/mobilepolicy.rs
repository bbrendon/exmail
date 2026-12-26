//! `Get-`, `New-`, `Set-` and `Remove-MobileDeviceMailboxPolicy`: the policies `ex-eas` hands to the devices
//! (see [`crate::mobilepolicy`]), and the `ActiveSyncMailboxPolicy` of `Set-CASMailbox` / `New-Mailbox`.
//!
//! Output and error texts compared with the lab Exchange SE (`Get-MobileDeviceMailboxPolicy | fl`).

use super::args::{Bound, EnumDef, Kind, Param, p};
use super::fmt::{Cell, Obj};
use super::quota::{fmt_timespan, parse_quota, parse_timespan};
use super::{Ctx, Error, Out};
use crate::mobilepolicy::{self as mp, Policy};
use ex_store::format_size;
use std::hash::{Hash, Hasher};
use std::time::Duration;

macro_rules! enum_def {
    ($name:ident, $ty:literal, $tab:expr) => {
        pub static $name: EnumDef = EnumDef {
            ty: concat!("Microsoft.Exchange.Data.Directory.SystemConfiguration.", $ty),
            names: &$tab,
        };
    };
}
enum_def!(
    BLUETOOTH_DEF,
    "BluetoothType",
    ["Disable", "HandsfreeOnly", "Allow"]
);
enum_def!(
    CALENDAR_AGE_DEF,
    "CalendarAgeFilterType",
    ["All", "TwoWeeks", "OneMonth", "ThreeMonths", "SixMonths"]
);
enum_def!(
    EMAIL_AGE_DEF,
    "EmailAgeFilterType",
    ["All", "OneDay", "ThreeDays", "OneWeek", "TwoWeeks", "OneMonth"]
);
enum_def!(SIGNED_SMIME_DEF, "SignedSMIMEAlgorithmType", ["SHA1", "MD5"]);
enum_def!(
    ENCRYPTION_SMIME_DEF,
    "EncryptionSMIMEAlgorithmType",
    ["TripleDES", "DES", "RC2128bit", "RC264bit", "RC240bit"]
);
enum_def!(
    SMIME_NEGOTIATION_DEF,
    "SMIMEEncryptionAlgorithmNegotiationType",
    [
        "BlockNegotiation",
        "OnlyStrongAlgorithmNegotiation",
        "AllowAnyAlgorithmNegotiation"
    ]
);
enum_def!(
    OTA_MODE_DEF,
    "MobileOTAUpdateModeType",
    ["MajorVersionUpdates", "MinorVersionUpdates", "BetaVersionUpdates"]
);

/// The boolean parameters and the property of the policy each one is.
type BoolAccess = (&'static str, fn(&mut Policy) -> &mut bool);
const BOOLS: &[BoolAccess] = &[
    ("AllowNonProvisionableDevices", |p| {
        &mut p.allow_non_provisionable_devices
    }),
    ("AlphanumericPasswordRequired", |p| {
        &mut p.alphanumeric_password_required
    }),
    ("AttachmentsEnabled", |p| &mut p.attachments_enabled),
    ("DeviceEncryptionEnabled", |p| {
        &mut p.require_storage_card_encryption
    }),
    ("RequireStorageCardEncryption", |p| {
        &mut p.require_storage_card_encryption
    }),
    ("PasswordEnabled", |p| &mut p.password_enabled),
    ("PasswordRecoveryEnabled", |p| &mut p.password_recovery_enabled),
    ("AllowSimplePassword", |p| &mut p.allow_simple_password),
    ("WSSAccessEnabled", |p| &mut p.wss_access_enabled),
    ("UNCAccessEnabled", |p| &mut p.unc_access_enabled),
    ("IsDefault", |p| &mut p.is_default),
    ("AllowApplePushNotifications", |p| {
        &mut p.allow_apple_push_notifications
    }),
    ("AllowMicrosoftPushNotifications", |p| {
        &mut p.allow_microsoft_push_notifications
    }),
    ("AllowGooglePushNotifications", |p| {
        &mut p.allow_google_push_notifications
    }),
    ("AllowStorageCard", |p| &mut p.allow_storage_card),
    ("AllowCamera", |p| &mut p.allow_camera),
    ("RequireDeviceEncryption", |p| &mut p.require_device_encryption),
    ("AllowUnsignedApplications", |p| {
        &mut p.allow_unsigned_applications
    }),
    ("AllowUnsignedInstallationPackages", |p| {
        &mut p.allow_unsigned_installation_packages
    }),
    ("AllowWiFi", |p| &mut p.allow_wifi),
    ("AllowTextMessaging", |p| &mut p.allow_text_messaging),
    ("AllowPOPIMAPEmail", |p| &mut p.allow_popimap_email),
    ("AllowIrDA", |p| &mut p.allow_irda),
    ("RequireManualSyncWhenRoaming", |p| {
        &mut p.require_manual_sync_when_roaming
    }),
    ("AllowDesktopSync", |p| &mut p.allow_desktop_sync),
    ("AllowHTMLEmail", |p| &mut p.allow_html_email),
    ("RequireSignedSMIMEMessages", |p| {
        &mut p.require_signed_smime_messages
    }),
    ("RequireEncryptedSMIMEMessages", |p| {
        &mut p.require_encrypted_smime_messages
    }),
    ("AllowSMIMESoftCerts", |p| &mut p.allow_smime_soft_certs),
    ("AllowBrowser", |p| &mut p.allow_browser),
    ("AllowConsumerEmail", |p| &mut p.allow_consumer_email),
    ("AllowRemoteDesktop", |p| &mut p.allow_remote_desktop),
    ("AllowInternetSharing", |p| &mut p.allow_internet_sharing),
    ("AllowExternalDeviceManagement", |p| {
        &mut p.allow_external_device_management
    }),
    ("AllowMobileOTAUpdate", |p| &mut p.allow_mobile_ota_update),
    ("IrmEnabled", |p| &mut p.irm_enabled),
];

type EnumAccess = (
    &'static str,
    &'static EnumDef,
    mp::Enum,
    fn(&mut Policy) -> &mut i32,
);
const ENUMS: &[EnumAccess] = &[
    ("AllowBluetooth", &BLUETOOTH_DEF, mp::BLUETOOTH, |p| {
        &mut p.allow_bluetooth
    }),
    (
        "MaxCalendarAgeFilter",
        &CALENDAR_AGE_DEF,
        mp::CALENDAR_AGE,
        |p| &mut p.max_calendar_age_filter,
    ),
    ("MaxEmailAgeFilter", &EMAIL_AGE_DEF, mp::EMAIL_AGE, |p| {
        &mut p.max_email_age_filter
    }),
    (
        "RequireSignedSMIMEAlgorithm",
        &SIGNED_SMIME_DEF,
        mp::SIGNED_SMIME,
        |p| &mut p.require_signed_smime_algorithm,
    ),
    (
        "RequireEncryptionSMIMEAlgorithm",
        &ENCRYPTION_SMIME_DEF,
        mp::ENCRYPTION_SMIME,
        |p| &mut p.require_encryption_smime_algorithm,
    ),
    (
        "AllowSMIMEEncryptionAlgorithmNegotiation",
        &SMIME_NEGOTIATION_DEF,
        mp::SMIME_NEGOTIATION,
        |p| &mut p.allow_smime_encryption_algorithm_negotiation,
    ),
    (
        "MobileOTAUpdateMode",
        &OTA_MODE_DEF,
        mp::OTA_UPDATE_MODE,
        |p| &mut p.mobile_ota_update_mode,
    ),
];

/// The parameters `New-` and `Set-MobileDeviceMailboxPolicy` take (besides `Name` and `Identity`).
pub(super) fn policy_params() -> Vec<Param> {
    // The real cmdlets have no parameters for the push notification switches and `MobileOTAUpdateMode` (lab:
    // `(Get-Command New-MobileDeviceMailboxPolicy).Parameters`), although the properties exist.
    const NOT_PARAMETERS: [&str; 4] = [
        "AllowApplePushNotifications",
        "AllowMicrosoftPushNotifications",
        "AllowGooglePushNotifications",
        "MobileOTAUpdateMode",
    ];
    let mut v: Vec<Param> = BOOLS
        .iter()
        .filter(|(n, _)| !NOT_PARAMETERS.contains(n))
        .map(|(n, _)| p(n, Kind::Bool))
        .collect();
    v.extend(
        ENUMS
            .iter()
            .filter(|(n, ..)| !NOT_PARAMETERS.contains(n))
            .map(|(n, d, _, _)| p(n, Kind::Enum(d))),
    );
    for n in [
        "DevicePolicyRefreshInterval",
        "MaxAttachmentSize",
        "MaxInactivityTimeLock",
        "MaxPasswordFailedAttempts",
        "PasswordExpiration",
        "MaxEmailBodyTruncationSize",
        "MaxEmailHTMLBodyTruncationSize",
    ] {
        v.push(p(n, Kind::Str));
    }
    for n in [
        "MinPasswordLength",
        "PasswordHistory",
        "MinPasswordComplexCharacters",
    ] {
        v.push(p(n, Kind::Int));
    }
    v.push(p("UnapprovedInROMApplicationList", Kind::Multi));
    v.push(p("ApprovedApplicationList", Kind::Multi));
    v
}

/// Registers the four cmdlets in the table of `specs.rs`.
pub(super) fn specs(
    add: &mut dyn FnMut(
        &'static str,
        Vec<Param>,
        &'static [&'static str],
        &'static [&'static str],
    ),
) {
    add(
        "Get-MobileDeviceMailboxPolicy",
        vec![p("Identity", Kind::Str)],
        &[],
        &["Identity"],
    );
    let mut new = policy_params();
    new.push(p("Name", Kind::Str).req());
    add("New-MobileDeviceMailboxPolicy", new, &[], &[]);
    let mut set = policy_params();
    set.push(p("Identity", Kind::Str).req());
    set.push(p("Name", Kind::Str));
    add("Set-MobileDeviceMailboxPolicy", set, &[], &["Identity"]);
    add(
        "Remove-MobileDeviceMailboxPolicy",
        vec![p("Identity", Kind::Str).req(), p("Force", Kind::Switch)],
        &[],
        &["Identity"],
    );
}

fn store_err(e: ex_store::Error) -> Error {
    Error::new(format!(
        "The mobile device mailbox policies can't be read or written: {e}"
    ))
}

fn dn_escape(name: &str) -> String {
    let mut o = String::new();
    for (i, c) in name.chars().enumerate() {
        if matches!(c, ',' | '+' | '"' | '\\' | '<' | '>' | ';' | '=') || (i == 0 && c == '#') {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

fn policy_dn(ctx: &Ctx<'_>, name: &str) -> String {
    let dc: Vec<String> = ctx
        .env
        .default_domain()
        .split('.')
        .map(|l| format!("DC={l}"))
        .collect();
    format!(
        "CN={},CN=Mobile Mailbox Policies,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}",
        dn_escape(name),
        dc.join(",")
    )
}

fn not_found(ctx: &Ctx<'_>, ident: &str) -> Error {
    Error::new(format!(
        "The operation couldn't be performed because object '{ident}' couldn't be found on '{}'.",
        ctx.env.hostname
    ))
}

fn when(s: &str, utc: bool) -> Cell {
    match chrono::DateTime::parse_from_rfc3339(s) {
        Ok(d) => {
            let f = "%-m/%-d/%Y %-I:%M:%S %p";
            if utc {
                Cell::text(d.with_timezone(&chrono::Utc).format(f).to_string())
            } else {
                Cell::text(d.with_timezone(&chrono::Local).format(f).to_string())
            }
        }
        Err(_) => Cell::Empty,
    }
}

fn unlimited_span(v: Option<u64>) -> Cell {
    match v {
        None => Cell::text("Unlimited"),
        Some(s) => Cell::text(fmt_timespan(Duration::from_secs(s))),
    }
}

fn unlimited_int(v: Option<i32>) -> Cell {
    match v {
        None => Cell::text("Unlimited"),
        Some(n) => Cell::Int(i64::from(n)),
    }
}

/// The object `Get-MobileDeviceMailboxPolicy` returns, with the property order of the lab's `| fl`.
pub(crate) fn policy_object(ctx: &Ctx<'_>, p: &Policy) -> Obj {
    let e = |t: mp::Enum, v: i32| Cell::text(mp::enum_name(t, v));
    Obj::new()
        .with(
            "AllowNonProvisionableDevices",
            Cell::Bool(p.allow_non_provisionable_devices),
        )
        .with(
            "AlphanumericPasswordRequired",
            Cell::Bool(p.alphanumeric_password_required),
        )
        .with("AttachmentsEnabled", Cell::Bool(p.attachments_enabled))
        .with(
            "DeviceEncryptionEnabled",
            Cell::Bool(p.require_storage_card_encryption),
        )
        .with(
            "RequireStorageCardEncryption",
            Cell::Bool(p.require_storage_card_encryption),
        )
        .with("PasswordEnabled", Cell::Bool(p.password_enabled))
        .with(
            "PasswordRecoveryEnabled",
            Cell::Bool(p.password_recovery_enabled),
        )
        .with(
            "DevicePolicyRefreshInterval",
            unlimited_span(p.device_policy_refresh_interval_secs),
        )
        .with("AllowSimplePassword", Cell::Bool(p.allow_simple_password))
        .with(
            "MaxAttachmentSize",
            match p.max_attachment_size_bytes {
                None => Cell::text("Unlimited"),
                Some(n) => Cell::text(format_size(n)),
            },
        )
        .with("WSSAccessEnabled", Cell::Bool(p.wss_access_enabled))
        .with("UNCAccessEnabled", Cell::Bool(p.unc_access_enabled))
        .with(
            "MinPasswordLength",
            p.min_password_length
                .map_or(Cell::Empty, |n| Cell::Int(i64::from(n))),
        )
        .with(
            "MaxInactivityTimeLock",
            unlimited_span(p.max_inactivity_time_lock_secs),
        )
        .with(
            "MaxPasswordFailedAttempts",
            unlimited_int(p.max_password_failed_attempts),
        )
        .with(
            "PasswordExpiration",
            unlimited_span(p.password_expiration_secs),
        )
        .with("PasswordHistory", Cell::Int(i64::from(p.password_history)))
        .with("IsDefault", Cell::Bool(p.is_default))
        .with(
            "AllowApplePushNotifications",
            Cell::Bool(p.allow_apple_push_notifications),
        )
        .with(
            "AllowMicrosoftPushNotifications",
            Cell::Bool(p.allow_microsoft_push_notifications),
        )
        .with(
            "AllowGooglePushNotifications",
            Cell::Bool(p.allow_google_push_notifications),
        )
        .with("AllowStorageCard", Cell::Bool(p.allow_storage_card))
        .with("AllowCamera", Cell::Bool(p.allow_camera))
        .with(
            "RequireDeviceEncryption",
            Cell::Bool(p.require_device_encryption),
        )
        .with(
            "AllowUnsignedApplications",
            Cell::Bool(p.allow_unsigned_applications),
        )
        .with(
            "AllowUnsignedInstallationPackages",
            Cell::Bool(p.allow_unsigned_installation_packages),
        )
        .with("AllowWiFi", Cell::Bool(p.allow_wifi))
        .with("AllowTextMessaging", Cell::Bool(p.allow_text_messaging))
        .with("AllowPOPIMAPEmail", Cell::Bool(p.allow_popimap_email))
        .with("AllowIrDA", Cell::Bool(p.allow_irda))
        .with(
            "RequireManualSyncWhenRoaming",
            Cell::Bool(p.require_manual_sync_when_roaming),
        )
        .with("AllowDesktopSync", Cell::Bool(p.allow_desktop_sync))
        .with("AllowHTMLEmail", Cell::Bool(p.allow_html_email))
        .with(
            "RequireSignedSMIMEMessages",
            Cell::Bool(p.require_signed_smime_messages),
        )
        .with(
            "RequireEncryptedSMIMEMessages",
            Cell::Bool(p.require_encrypted_smime_messages),
        )
        .with("AllowSMIMESoftCerts", Cell::Bool(p.allow_smime_soft_certs))
        .with("AllowBrowser", Cell::Bool(p.allow_browser))
        .with("AllowConsumerEmail", Cell::Bool(p.allow_consumer_email))
        .with("AllowRemoteDesktop", Cell::Bool(p.allow_remote_desktop))
        .with("AllowInternetSharing", Cell::Bool(p.allow_internet_sharing))
        .with("AllowBluetooth", e(mp::BLUETOOTH, p.allow_bluetooth))
        .with(
            "MaxCalendarAgeFilter",
            e(mp::CALENDAR_AGE, p.max_calendar_age_filter),
        )
        .with(
            "MaxEmailAgeFilter",
            e(mp::EMAIL_AGE, p.max_email_age_filter),
        )
        .with(
            "RequireSignedSMIMEAlgorithm",
            e(mp::SIGNED_SMIME, p.require_signed_smime_algorithm),
        )
        .with(
            "RequireEncryptionSMIMEAlgorithm",
            e(mp::ENCRYPTION_SMIME, p.require_encryption_smime_algorithm),
        )
        .with(
            "AllowSMIMEEncryptionAlgorithmNegotiation",
            e(
                mp::SMIME_NEGOTIATION,
                p.allow_smime_encryption_algorithm_negotiation,
            ),
        )
        .with(
            "MinPasswordComplexCharacters",
            Cell::Int(i64::from(p.min_password_complex_characters)),
        )
        .with(
            "MaxEmailBodyTruncationSize",
            unlimited_int(p.max_email_body_truncation_size),
        )
        .with(
            "MaxEmailHTMLBodyTruncationSize",
            unlimited_int(p.max_email_html_body_truncation_size),
        )
        .with(
            "UnapprovedInROMApplicationList",
            Cell::multi(p.unapproved_in_rom_application_list.iter().cloned()),
        )
        .with(
            "ApprovedApplicationList",
            Cell::multi(p.approved_application_list.iter().cloned()),
        )
        .with(
            "AllowExternalDeviceManagement",
            Cell::Bool(p.allow_external_device_management),
        )
        .with(
            "MobileOTAUpdateMode",
            e(mp::OTA_UPDATE_MODE, p.mobile_ota_update_mode),
        )
        .with("AllowMobileOTAUpdate", Cell::Bool(p.allow_mobile_ota_update))
        .with("IrmEnabled", Cell::Bool(p.irm_enabled))
        .with("AdminDisplayName", Cell::text(p.admin_display_name.clone()))
        .with("ExchangeVersion", Cell::text("0.1 (8.0.535.0)"))
        .with("Name", Cell::text(p.name.clone()))
        .with("DistinguishedName", Cell::text(policy_dn(ctx, &p.name)))
        .with("Identity", Cell::text(p.name.clone()))
        .with("Guid", Cell::text(p.guid.clone()))
        .with(
            "ObjectCategory",
            Cell::text(format!(
                "{}/Configuration/Schema/ms-Exch-Mobile-Mailbox-Policy",
                ctx.env.default_domain()
            )),
        )
        .with(
            "ObjectClass",
            Cell::multi(["top", "msExchRecipientTemplate", "msExchMobileMailboxPolicy"]),
        )
        .with("WhenChanged", when(&p.changed, false))
        .with("WhenCreated", when(&p.created, false))
        .with("WhenChangedUTC", when(&p.changed, true))
        .with("WhenCreatedUTC", when(&p.created, true))
        .with("OrganizationId", Cell::Empty)
        .with("Id", Cell::text(p.name.clone()))
        .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"))
}

/// A GUID that is not the same twice (no RNG in this crate: a hash of the name, the clock and a counter).
fn new_guid(seed: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let h = |salt: u64| {
        let mut s = std::collections::hash_map::DefaultHasher::new();
        (salt, seed, now, n, std::process::id()).hash(&mut s);
        s.finish()
    };
    let (a, c) = (h(1), h(2));
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        (a >> 32) as u32,
        (a >> 16) as u16,
        a as u16 & 0x0fff,
        (c >> 48) as u16 & 0x3fff | 0x8000,
        c & 0xffff_ffff_ffff
    )
}

// ---------------------------------------------------------------------------------------------------------------
// Binding the values (the constraints of MobileMailboxPolicySchema; the texts of the lab)

fn setting_error(param: &str, detail: String) -> Error {
    Error::new(format!(
        "Cannot bind parameter '{param}' to the target. Exception setting \"{param}\": \"{detail}\""
    ))
}

fn range_int(param: &str, v: i64, lo: i64, hi: i64) -> Result<i32, Error> {
    if v < lo || v > hi {
        return Err(setting_error(
            param,
            format!("The property, ({v}), is out of range. The valid range is from {lo} to {hi}."),
        ));
    }
    Ok(v as i32)
}

/// `Unlimited<int>` with a range.
fn unlimited_int_param(param: &str, text: &str, lo: i64, hi: i64) -> Result<Option<i32>, Error> {
    let t = text.trim();
    if t.eq_ignore_ascii_case("unlimited") {
        return Ok(None);
    }
    let v: i64 = t.parse().map_err(|_| {
        Error::new(format!(
            "Cannot process argument transformation on parameter '{param}'. Cannot convert value \"{text}\" to type \"Microsoft.Exchange.Data.Unlimited`1[System.Int32]\". Error: \"Input string was not in a correct format.\""
        ))
    })?;
    range_int(param, v, lo, hi).map(Some)
}

/// `Unlimited<EnhancedTimeSpan>` with a range.
fn unlimited_span_param(
    param: &str,
    text: &str,
    lo: Duration,
    hi: Duration,
) -> Result<Option<u64>, Error> {
    let t = text.trim();
    if t.eq_ignore_ascii_case("unlimited") {
        return Ok(None);
    }
    let d = parse_timespan(param, t)?;
    if d < lo || d > hi {
        return Err(setting_error(
            param,
            format!(
                "The property, ({}), is out of range. The valid range is from {} to {}.",
                fmt_timespan(d),
                fmt_timespan(lo),
                fmt_timespan(hi)
            ),
        ));
    }
    Ok(Some(d.as_secs()))
}

/// `Unlimited<ByteQuantifiedSize>`, 0 KB to 2097151 KB.
fn attachment_size_param(param: &str, text: &str) -> Result<Option<u64>, Error> {
    const MAX: u64 = 2_097_151 * 1024;
    let l = parse_quota(param, text.trim())?;
    match l.0 {
        None => Ok(None),
        Some(n) if n > MAX => Err(setting_error(
            param,
            format!(
                "The property, ({}), is out of range. The valid range is from 0 B (0 bytes) to {}.",
                format_size(n),
                format_size(MAX)
            ),
        )),
        Some(n) => Ok(Some(n)),
    }
}

/// `ApprovedApplication.Parse` for the `<sha1>:<name>[:<cab>]` form (the file forms need a path on the server).
fn approved_application(s: &str) -> Result<(), Error> {
    let bad = || {
        Error::new(format!(
            "Cannot process argument transformation on parameter 'ApprovedApplicationList'. Cannot convert value \"{s}\" to type \"Microsoft.Exchange.Data.Directory.SystemConfiguration.ApprovedApplicationCollection\". Error: \"Failed to convert {s} from System.String to Microsoft.Exchange.Data.Directory.SystemConfiguration.ApprovedApplication. Error: {s}\""
        ))
    };
    let b = s.as_bytes();
    if b.len() > 40 && b[40] == b':' {
        let parts: Vec<&str> = s.split(':').collect();
        if parts.len() < 2 || parts[0].len() != 40 || !parts[0].bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err(bad());
        }
        return Ok(());
    }
    Err(bad())
}

/// `ValidateLength` of `DefaultMobileMailboxPolicyUtility`.
fn validate_length(list: &[String], max_list: usize, max_member: usize) -> bool {
    let mut left = max_list as i64;
    for s in list {
        let n = s.chars().count();
        if max_member < n {
            return false;
        }
        left -= n as i64;
        if left < 0 {
            return false;
        }
    }
    true
}

fn check_name(name: &str) -> Result<(), Error> {
    if name.is_empty() {
        return Err(Error::new(
            "Cannot bind argument to parameter 'Name' because it is an empty string.",
        ));
    }
    let n = name.chars().count();
    if n > 64 {
        return Err(setting_error(
            "Name",
            format!(
                "The length of the property is too long. The maximum length is 64 and the length of the value provided is {n}."
            ),
        ));
    }
    Ok(())
}

/// Applies the parameters that were given to the policy.
fn apply(p: &mut Policy, b: &Bound) -> Result<(), Error> {
    for (name, get) in BOOLS {
        if let Some(v) = b.bool(name) {
            *get(p) = v;
        }
    }
    for (name, _, tab, get) in ENUMS {
        if let Some(v) = b.str(name).and_then(|t| mp::enum_value(tab, t)) {
            *get(p) = v;
        }
    }
    let day = Duration::from_secs(86_400);
    if let Some(t) = b.str("DevicePolicyRefreshInterval") {
        p.device_policy_refresh_interval_secs = unlimited_span_param(
            "DevicePolicyRefreshInterval",
            t,
            Duration::ZERO,
            Duration::from_secs(2_147_483_647),
        )?;
    }
    if let Some(t) = b.str("MaxAttachmentSize") {
        p.max_attachment_size_bytes = attachment_size_param("MaxAttachmentSize", t)?;
    }
    if let Some(t) = b.str("MaxInactivityTimeLock") {
        p.max_inactivity_time_lock_secs = unlimited_span_param(
            "MaxInactivityTimeLock",
            t,
            Duration::from_secs(60),
            Duration::from_secs(3600),
        )?;
    }
    if let Some(t) = b.str("MaxPasswordFailedAttempts") {
        p.max_password_failed_attempts =
            unlimited_int_param("MaxPasswordFailedAttempts", t, 4, 16)?;
    }
    if let Some(t) = b.str("PasswordExpiration") {
        p.password_expiration_secs = unlimited_span_param("PasswordExpiration", t, day, day * 730)?;
    }
    if let Some(t) = b.str("MaxEmailBodyTruncationSize") {
        p.max_email_body_truncation_size =
            unlimited_int_param("MaxEmailBodyTruncationSize", t, 0, i64::from(i32::MAX))?;
    }
    if let Some(t) = b.str("MaxEmailHTMLBodyTruncationSize") {
        p.max_email_html_body_truncation_size = unlimited_int_param(
            "MaxEmailHTMLBodyTruncationSize",
            t,
            0,
            i64::from(i32::MAX),
        )?;
    }
    if b.is_null("MinPasswordLength") {
        p.min_password_length = None;
    } else if let Some(v) = b.int("MinPasswordLength") {
        p.min_password_length = Some(range_int("MinPasswordLength", v, 1, 16)?);
    }
    if let Some(v) = b.int("PasswordHistory") {
        p.password_history = range_int("PasswordHistory", v, 0, 50)?;
    }
    if let Some(v) = b.int("MinPasswordComplexCharacters") {
        p.min_password_complex_characters = range_int("MinPasswordComplexCharacters", v, 1, 4)?;
    }
    if let Some(m) = b.multi("UnapprovedInROMApplicationList") {
        p.unapproved_in_rom_application_list = super::common::apply_multi(
            std::mem::take(&mut p.unapproved_in_rom_application_list),
            m,
        );
    }
    if let Some(m) = b.multi("ApprovedApplicationList") {
        for a in m.replace.iter().flatten().chain(&m.add) {
            approved_application(a)?;
        }
        p.approved_application_list =
            super::common::apply_multi(std::mem::take(&mut p.approved_application_list), m);
    }
    Ok(())
}

fn validate_lists(p: &Policy) -> Result<(), Error> {
    for (list, max_list, name) in [
        (
            &p.unapproved_in_rom_application_list,
            5120usize,
            "UnapprovedInROMApplicationList",
        ),
        (
            &p.approved_application_list,
            7168,
            "ApprovedApplicationList",
        ),
    ] {
        if !validate_length(list, max_list, 2048) {
            return Err(Error::new(format!(
                "Changes to the Exchange Mobile Device mailbox policy couldn't be saved because the application list is either larger than {max_list} or the individual file name that you want to add is larger than 2048. Remove items from the application list before updating this Exchange Mobile Device mailbox policy."
            ))
            .with_param(name));
        }
    }
    Ok(())
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// The policies `ident` names: a name or GUID, `*` as the wildcard.
fn select<'a>(all: &'a [Policy], ident: &str) -> Vec<&'a Policy> {
    let i = ident.trim();
    if i.contains('*') {
        return all.iter().filter(|p| wild(i, &p.name)).collect();
    }
    all.iter().filter(|p| mp::matches(p, i)).collect()
}

fn wild(pattern: &str, text: &str) -> bool {
    fn go(p: &[char], t: &[char]) -> bool {
        match p.split_first() {
            None => t.is_empty(),
            Some(('*', rest)) => (0..=t.len()).any(|i| go(rest, &t[i..])),
            Some((c, rest)) => t.first() == Some(c) && go(rest, &t[1..]),
        }
    }
    let pat: Vec<char> = pattern.to_lowercase().chars().collect();
    let txt: Vec<char> = text.to_lowercase().chars().collect();
    go(&pat, &txt)
}

fn position_of(all: &[Policy], ctx: &Ctx<'_>, ident: &str) -> Result<usize, Error> {
    select(all, ident)
        .first()
        .and_then(|p| all.iter().position(|o| o.guid == p.guid))
        .ok_or_else(|| not_found(ctx, ident))
}

pub(crate) async fn get(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let all = mp::load(ctx.store).await.map_err(store_err)?;
    let picked: Vec<&Policy> = match b.str("Identity") {
        Some(i) => {
            let v = select(&all, i);
            if v.is_empty() && !i.contains('*') {
                return Err(not_found(ctx, i));
            }
            v
        }
        None => all.iter().collect(),
    };
    Ok(Out::list(
        picked.into_iter().map(|p| policy_object(ctx, p)).collect(),
    ))
}

pub(crate) async fn new(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let name = b.str("Name").unwrap_or_default().to_owned();
    check_name(&name)?;
    let mut all = mp::edit(ctx.store).await.map_err(store_err)?;
    let mut policy = Policy::new(&name, new_guid(&name), &now());
    apply(&mut policy, &b)?;
    validate_lists(&policy)?;
    if all.iter().any(|p| p.name.eq_ignore_ascii_case(&name)) {
        return Err(Error::new(format!(
            "Active Directory operation failed on {}. The object '{}' already exists.",
            ctx.env.hostname,
            policy_dn(ctx, &name)
        )));
    }
    // The other default policies lose the flag
    // (DefaultMailboxPolicyUtility.ClearDefaultPolicies).
    if policy.is_default {
        for o in all.iter_mut() {
            o.is_default = false;
        }
    }
    let obj = policy_object(ctx, &policy);
    all.push(policy);
    mp::save(ctx.store, &all).await.map_err(store_err)?;
    Ok(Out::list(vec![obj]))
}

pub(crate) async fn set(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = mp::edit(ctx.store).await.map_err(store_err)?;
    let at = position_of(&all, ctx, &ident)?;
    let mut policy = all[at].clone();
    if let Some(n) = b.str("Name") {
        check_name(n)?;
        if !n.eq_ignore_ascii_case(&policy.name)
            && all.iter().any(|p| p.name.eq_ignore_ascii_case(n))
        {
            return Err(Error::new(format!(
                "Active Directory operation failed on {}. The object '{}' already exists.",
                ctx.env.hostname,
                policy_dn(ctx, n)
            )));
        }
        n.clone_into(&mut policy.name);
    }
    apply(&mut policy, &b)?;
    validate_lists(&policy)?;
    const OTHER_PASSWORD_PARAMS: [&str; 12] = [
        "AllowSimplePassword",
        "AlphanumericPasswordRequired",
        "MinPasswordComplexCharacters",
        "MinPasswordLength",
        "MaxPasswordFailedAttempts",
        "MaxInactivityTimeLock",
        "PasswordRecoveryEnabled",
        "PasswordExpiration",
        "PasswordHistory",
        "RequireDeviceEncryption",
        "RequireStorageCardEncryption",
        "DeviceEncryptionEnabled",
    ];
    if !policy.password_enabled
        && b.has("PasswordEnabled")
        && OTHER_PASSWORD_PARAMS.iter().all(|n| !b.has(n))
    {
        policy.reset_password_settings();
    }
    // Making this policy the default one
    // clears the flag of the others (ClearDefaultPolicies).
    if policy.is_default && !all[at].is_default {
        for o in all.iter_mut() {
            o.is_default = false;
        }
    }
    policy.changed = now();
    all[at] = policy;
    super::common::mark_replaced(&b, &mut all, &[("UnapprovedInROMApplicationList", format!("/{at}/unapproved_in_rom_application_list")), ("ApprovedApplicationList", format!("/{at}/approved_application_list"))]);
    mp::save(ctx.store, &all).await.map_err(store_err)?;
    Ok(Out::none())
}

pub(crate) async fn remove(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = mp::edit(ctx.store).await.map_err(store_err)?;
    let at = position_of(&all, ctx, &ident)?;
    // The mailboxes that had it fall back to the default policy: their assignment points at a policy
    // that is gone ([`crate::mobilepolicy::effective`]).
    all.remove(at);
    mp::save(ctx.store, &all).await.map_err(store_err)?;
    Ok(Out::none())
}

/// `Set-CASMailbox -ActiveSyncMailboxPolicy` / `New-Mailbox -ActiveSyncMailboxPolicy`: the policy to assign
/// (`Some(None)`: `$null`, the mailbox gets the default policy again; `None`: the parameter was not given).
pub(crate) async fn resolve_assignment(
    ctx: &Ctx<'_>,
    b: &Bound,
) -> Result<Option<Option<Policy>>, Error> {
    if !b.has("ActiveSyncMailboxPolicy") {
        return Ok(None);
    }
    if b.is_null("ActiveSyncMailboxPolicy") {
        return Ok(Some(None));
    }
    let ident = b.str("ActiveSyncMailboxPolicy").unwrap_or_default();
    let all = mp::load(ctx.store).await.map_err(store_err)?;
    let hits = select(&all, ident);
    match hits.as_slice() {
        [one] => Ok(Some(Some((*one).clone()))),
        [] => Err(Error::new(format!(
            "Exchange Mobile Device mailbox policy \"{ident}\" wasn't found. Make sure you've typed the policy name correctly."
        ))),
        _ => Err(Error::new(format!(
            "There are multiple Mobile Device mailbox policies that match the identity \"{ident}\". Please specify a unique value."
        ))),
    }
}

/// What `Get-CASMailbox` shows: the identity of the policy and `ActiveSyncMailboxPolicyIsDefaulted` (true while
/// nothing is assigned).
pub(crate) async fn cas_view(ctx: &Ctx<'_>, account_id: i64) -> Result<(Cell, bool), Error> {
    let all = mp::load(ctx.store).await.map_err(store_err)?;
    let u = crate::activesync::load_user(ctx.store, account_id)
        .await
        .map_err(store_err)?;
    if let Some(g) = u.mobile_policy
        && let Some(p) = all.iter().find(|p| p.guid == g)
    {
        return Ok((Cell::text(p.name.clone()), false));
    }
    Ok((
        mp::default_policy(&all).map_or(Cell::Empty, |p| Cell::text(p.name.clone())),
        true,
    ))
}
