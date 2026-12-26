//! The mobile device mailbox policies (`Get-/New-/Set-/Remove-MobileDeviceMailboxPolicy`) and their assignment to
//! mailboxes (`Set-CASMailbox -ActiveSyncMailboxPolicy`). The cmdlets write them; `ex-eas` reads the effective
//! policy of the mailbox on every request, builds the `eas-provisioningdoc` from it and compares its hash with the
//! one the device was provisioned with.
//!
//!
//! Storage: the list of policies is one JSON document in the directory settings (`dir_meta`); the assignment is the
//! policy's GUID in the ActiveSync settings of the mailbox (`activesync::UserSettings::mobile_policy`). A policy
//! that was removed is no assignment any more (the back link of the directory disappears with the object).

use ex_store::{Loaded, Shape};
use ex_store::Store;
use serde::{Deserialize, Serialize};

const LIST_KEY: &str = "mobilepolicy.list";

/// The identity of the policy `Default`.
pub const DEFAULT_NAME: &str = "Default";
/// A stable GUID for the `Default` policy this server creates.
const DEFAULT_GUID: &str = "dc495226-006e-4e0d-ad58-73c874920042";

/// An enumeration of the policy: the name and the number the device is told (`ProvisionCommandPhaseOne`
/// casts the enumeration to `int`).
pub type Enum = &'static [(&'static str, i32)];

pub const BLUETOOTH: Enum = &[("Disable", 0), ("HandsfreeOnly", 1), ("Allow", 2)];
pub const CALENDAR_AGE: Enum = &[
    ("All", 0),
    ("TwoWeeks", 4),
    ("OneMonth", 5),
    ("ThreeMonths", 6),
    ("SixMonths", 7),
];
pub const EMAIL_AGE: Enum = &[
    ("All", 0),
    ("OneDay", 1),
    ("ThreeDays", 2),
    ("OneWeek", 3),
    ("TwoWeeks", 4),
    ("OneMonth", 5),
];
pub const SIGNED_SMIME: Enum = &[("SHA1", 0), ("MD5", 1)];
pub const ENCRYPTION_SMIME: Enum = &[
    ("TripleDES", 0),
    ("DES", 1),
    ("RC2128bit", 2),
    ("RC264bit", 3),
    ("RC240bit", 4),
];
pub const SMIME_NEGOTIATION: Enum = &[
    ("BlockNegotiation", 0),
    ("OnlyStrongAlgorithmNegotiation", 1),
    ("AllowAnyAlgorithmNegotiation", 2),
];
pub const OTA_UPDATE_MODE: Enum = &[
    ("MajorVersionUpdates", 1),
    ("MinorVersionUpdates", 2),
    ("BetaVersionUpdates", 3),
];

/// The name of a value of an enumeration of the policy.
pub fn enum_name(e: Enum, v: i32) -> &'static str {
    e.iter().find(|(_, n)| *n == v).map_or("", |(s, _)| *s)
}

/// The value of an enumeration of the policy, by name (any case).
pub fn enum_value(e: Enum, name: &str) -> Option<i32> {
    e.iter()
        .find(|(s, _)| s.eq_ignore_ascii_case(name.trim()))
        .map(|(_, n)| *n)
}

/// One `MobileMailboxPolicy`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    pub name: String,
    pub guid: String,
    /// RFC 3339.
    pub created: String,
    pub changed: String,
    pub admin_display_name: String,
    // MobileFlags
    pub is_default: bool,
    pub allow_non_provisionable_devices: bool,
    pub alphanumeric_password_required: bool,
    pub attachments_enabled: bool,
    /// `RequireStorageCardEncryption` and its alias `DeviceEncryptionEnabled`.
    pub require_storage_card_encryption: bool,
    pub password_enabled: bool,
    pub password_recovery_enabled: bool,
    pub allow_simple_password: bool,
    pub wss_access_enabled: bool,
    pub unc_access_enabled: bool,
    pub allow_apple_push_notifications: bool,
    pub allow_microsoft_push_notifications: bool,
    pub allow_google_push_notifications: bool,
    // MobileAdditionalFlags
    pub allow_storage_card: bool,
    pub allow_camera: bool,
    pub require_device_encryption: bool,
    pub allow_unsigned_applications: bool,
    pub allow_unsigned_installation_packages: bool,
    pub allow_wifi: bool,
    pub allow_text_messaging: bool,
    pub allow_popimap_email: bool,
    pub allow_irda: bool,
    pub require_manual_sync_when_roaming: bool,
    pub allow_desktop_sync: bool,
    pub allow_html_email: bool,
    pub require_signed_smime_messages: bool,
    pub require_encrypted_smime_messages: bool,
    pub allow_smime_soft_certs: bool,
    pub allow_browser: bool,
    pub allow_consumer_email: bool,
    pub allow_remote_desktop: bool,
    pub allow_internet_sharing: bool,
    pub allow_external_device_management: bool,
    pub allow_mobile_ota_update: bool,
    pub irm_enabled: bool,
    // Values. `None` is `Unlimited` (or unset).
    pub device_policy_refresh_interval_secs: Option<u64>,
    pub max_attachment_size_bytes: Option<u64>,
    pub min_password_length: Option<i32>,
    pub max_inactivity_time_lock_secs: Option<u64>,
    pub max_password_failed_attempts: Option<i32>,
    pub password_expiration_secs: Option<u64>,
    pub password_history: i32,
    pub min_password_complex_characters: i32,
    pub max_email_body_truncation_size: Option<i32>,
    pub max_email_html_body_truncation_size: Option<i32>,
    pub allow_bluetooth: i32,
    pub max_calendar_age_filter: i32,
    pub max_email_age_filter: i32,
    pub require_signed_smime_algorithm: i32,
    pub require_encryption_smime_algorithm: i32,
    pub allow_smime_encryption_algorithm_negotiation: i32,
    pub mobile_ota_update_mode: i32,
    pub unapproved_in_rom_application_list: Vec<String>,
    /// `ApprovedApplication.AppString`: `<sha1>:<name>[:<cab>]`.
    pub approved_application_list: Vec<String>,
}

impl Default for Policy {
    /// The schema defaults of `MobileMailboxPolicySchema` (a policy made by `New-MobileDeviceMailboxPolicy`).
    fn default() -> Policy {
        Policy {
            name: String::new(),
            guid: String::new(),
            created: String::new(),
            changed: String::new(),
            admin_display_name: String::new(),
            is_default: false,
            allow_non_provisionable_devices: false,
            alphanumeric_password_required: false,
            attachments_enabled: true,
            require_storage_card_encryption: false,
            password_enabled: false,
            password_recovery_enabled: false,
            allow_simple_password: true,
            wss_access_enabled: true,
            unc_access_enabled: true,
            allow_apple_push_notifications: true,
            allow_microsoft_push_notifications: true,
            allow_google_push_notifications: true,
            allow_storage_card: true,
            allow_camera: true,
            require_device_encryption: false,
            allow_unsigned_applications: true,
            allow_unsigned_installation_packages: true,
            allow_wifi: true,
            allow_text_messaging: true,
            allow_popimap_email: true,
            allow_irda: true,
            require_manual_sync_when_roaming: false,
            allow_desktop_sync: true,
            allow_html_email: true,
            require_signed_smime_messages: false,
            require_encrypted_smime_messages: false,
            allow_smime_soft_certs: true,
            allow_browser: true,
            allow_consumer_email: true,
            allow_remote_desktop: true,
            allow_internet_sharing: true,
            allow_external_device_management: false,
            allow_mobile_ota_update: true,
            irm_enabled: true,
            device_policy_refresh_interval_secs: None,
            max_attachment_size_bytes: None,
            min_password_length: None,
            max_inactivity_time_lock_secs: None,
            max_password_failed_attempts: None,
            password_expiration_secs: None,
            password_history: 0,
            min_password_complex_characters: 1,
            max_email_body_truncation_size: None,
            max_email_html_body_truncation_size: None,
            allow_bluetooth: 2,
            max_calendar_age_filter: 0,
            max_email_age_filter: 0,
            require_signed_smime_algorithm: 0,
            require_encryption_smime_algorithm: 0,
            allow_smime_encryption_algorithm_negotiation: 2,
            mobile_ota_update_mode: 2,
            unapproved_in_rom_application_list: Vec::new(),
            approved_application_list: Vec::new(),
        }
    }
}

impl Policy {
    /// A new policy with the schema defaults.
    pub fn new(name: &str, guid: String, now: &str) -> Policy {
        Policy {
            name: name.to_owned(),
            guid,
            created: now.to_owned(),
            changed: now.to_owned(),
            ..Policy::default()
        }
    }

    /// The `Default` policy of a fresh organization: the schema defaults, `IsDefault` and
    /// `AllowNonProvisionableDevices` (the values the lab's setup gives it).
    pub fn seed_default(now: &str) -> Policy {
        Policy {
            is_default: true,
            allow_non_provisionable_devices: true,
            ..Policy::new(DEFAULT_NAME, DEFAULT_GUID.to_owned(), now)
        }
    }

    /// The password settings go back to their defaults.
    pub fn reset_password_settings(&mut self) {
        let d = Policy::default();
        self.allow_simple_password = d.allow_simple_password;
        self.alphanumeric_password_required = d.alphanumeric_password_required;
        self.min_password_complex_characters = d.min_password_complex_characters;
        self.min_password_length = d.min_password_length;
        self.max_password_failed_attempts = d.max_password_failed_attempts;
        self.max_inactivity_time_lock_secs = d.max_inactivity_time_lock_secs;
        self.password_recovery_enabled = d.password_recovery_enabled;
        self.password_expiration_secs = d.password_expiration_secs;
        self.password_history = d.password_history;
        self.require_device_encryption = d.require_device_encryption;
        self.require_storage_card_encryption = d.require_storage_card_encryption;
    }
}

/// The identity of a policy as the cmdlets and `Get-CASMailbox` show it.
pub fn matches(p: &Policy, ident: &str) -> bool {
    let i = ident.trim();
    p.name.eq_ignore_ascii_case(i) || p.guid.eq_ignore_ascii_case(i.trim_matches(['{', '}']))
}

/// The policy that is the default one (the first with `IsDefault`).
pub fn default_policy(all: &[Policy]) -> Option<&Policy> {
    all.iter().find(|p| p.is_default)
}

/// All policies, oldest first. The first call creates `Default`.
pub async fn load(store: &Store) -> Result<Vec<Policy>, ex_store::Error> {
    if let Some(t) = store.dir_meta(LIST_KEY).await?
        && let Ok(v) = serde_json::from_str::<Vec<Policy>>(&t)
    {
        return Ok(v);
    }
    let seed = vec![Policy::seed_default(&chrono::Utc::now().to_rfc3339())];
    let mut all = Vec::new();
    store
        .update_dir_meta(LIST_KEY, |current| {
            let stored = current.and_then(|t| serde_json::from_str::<Vec<Policy>>(&t).ok());
            let new = stored.is_none();
            all = stored.unwrap_or(seed);
            Ok(if new { Some(Some(serde_json::to_string(&all)?)) } else { None })
        })
        .await?;
    Ok(all)
}

/// The policies, to be changed and given to [`save`].
pub async fn edit(store: &Store) -> Result<Loaded<Vec<Policy>>, ex_store::Error> {
    Ok(Loaded::read(load(store).await?))
}

/// Writes the changes to the list (an empty list stays empty: `Default` is not made again).
pub async fn save(store: &Store, all: &Loaded<Vec<Policy>>) -> Result<(), ex_store::Error> {
    let shape = Shape::Objects { id: "guid", name: Some("name"), item: &Shape::Record(&[]) };
    let check = |_: Option<&Vec<Policy>>, merged: &mut Vec<Policy>| {
        crate::single_default(merged, all.iter().find(|p| p.is_default).map(|p| p.guid.as_str()), |p| &p.guid, |p| &mut p.is_default);
        Ok(())
    };
    store.save_dir_meta_checked(LIST_KEY, all, shape, None, check).await.map(drop)
}

/// The policy assigned to the mailbox (`ActiveSyncMailboxPolicy` of the user), if there is one.
pub async fn assigned(
    store: &Store,
    account_id: i64,
) -> Result<Option<Policy>, ex_store::Error> {
    let u = crate::activesync::load_user(store, account_id).await?;
    let Some(g) = u.mobile_policy else {
        return Ok(None);
    };
    Ok(load(store).await?.into_iter().find(|p| p.guid == g))
}

/// The policy the mailbox's devices get: the assigned one, else the default one, else none.
pub async fn effective(
    store: &Store,
    account_id: i64,
) -> Result<Option<Policy>, ex_store::Error> {
    let all = load(store).await?;
    let u = crate::activesync::load_user(store, account_id).await?;
    if let Some(g) = u.mobile_policy
        && let Some(p) = all.iter().find(|p| p.guid == g)
    {
        return Ok(Some(p.clone()));
    }
    Ok(default_policy(&all).cloned())
}

/// Assigns the policy to the mailbox, or removes the assignment (`None`).
pub async fn assign(
    store: &Store,
    account_id: i64,
    policy: Option<&Policy>,
) -> Result<(), ex_store::Error> {
    let mut u = crate::activesync::edit_user(store, account_id).await?;
    u.mobile_policy = policy.map(|p| p.guid.clone());
    crate::activesync::save_user(store, account_id, &u).await
}

/// How many mailboxes the policy is assigned to is not known without a scan; the caller passes the accounts.
pub async fn is_assigned_to_any(
    store: &Store,
    accounts: &[i64],
    policy: &Policy,
) -> Result<bool, ex_store::Error> {
    for a in accounts {
        let u = crate::activesync::load_user(store, *a).await?;
        if u.mobile_policy.as_deref() == Some(policy.guid.as_str()) {
            return Ok(true);
        }
    }
    Ok(false)
}
