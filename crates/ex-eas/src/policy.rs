//! The mobile device mailbox policy of a mailbox as the devices see it: the `eas-provisioningdoc`, the hash that
//! tells a device its policy changed, and the policy check every command passes.
//!

use crate::db::{Dev, DeviceRow};
use crate::{Fail, random_nonzero};
use axum::http::StatusCode;
use base64::Engine;
use ex_directory::mobilepolicy::{self, Policy};
use ex_wbxml::{Element, Tag, tags::provision as p};

/// `StatusCode` values of the policy errors.
pub(crate) const DEVICE_NOT_FULLY_PROVISIONABLE: u16 = 139;
pub(crate) const LEGACY_DEVICE_ON_STRICT_POLICY: u16 = 141;
pub(crate) const DEVICE_NOT_PROVISIONED: u16 = 142;
pub(crate) const POLICY_REFRESH: u16 = 143;
pub(crate) const INVALID_POLICY_KEY: u16 = 144;
pub(crate) const EXTERNALLY_MANAGED_DEVICES_NOT_ALLOWED: u16 = 145;

fn s449() -> StatusCode {
    StatusCode::from_u16(449).unwrap_or(StatusCode::BAD_REQUEST)
}

/// The value of one attribute of the document.
#[derive(Debug, Clone, PartialEq)]
enum V {
    Null,
    B(bool),
    I(i64),
    /// A list of child elements (the application lists).
    L(Vec<(Tag, String)>),
}

struct Doc {
    doc: Element,
    device_version: u16,
    allow_non_provisionable: bool,
}

impl Doc {
    /// A device older than the attribute is compatible with a policy that holds
    /// the default of the attribute (or `AllowNonProvisionableDevices`); a newer one gets the element.
    fn attr(&mut self, tag: Tag, value: V, policy_version: u16, ignore: Option<V>) -> bool {
        if self.device_version < policy_version {
            return value == V::Null
                || ignore.as_ref().is_some_and(|i| *i == value)
                || self.allow_non_provisionable;
        }
        let e = match value {
            V::Null => Element::new(tag),
            V::B(b) => Element::text(tag, i32::from(b)),
            V::I(n) => Element::text(tag, n),
            V::L(items) => {
                let mut e = Element::new(tag);
                for (t, v) in items {
                    e.push(Element::text(t, v));
                }
                e
            }
        };
        self.doc.push(e);
        true
    }
}

fn opt<T: Into<i64>>(v: Option<T>) -> V {
    v.map_or(V::Null, |n| V::I(n.into()))
}

/// The document for a device of `version` and whether the device can take the policy.
pub(crate) fn build_doc(pol: &Policy, version: u16) -> (Element, bool) {
    let mut d = Doc {
        doc: Element::new(p::EAS_PROVISIONINGDOC),
        device_version: version,
        allow_non_provisionable: pol.allow_non_provisionable_devices,
    };
    let (t, f) = (Some(V::B(true)), Some(V::B(false)));
    let b = V::B;
    // BuildEAS25And120Provisions
    let mut ok = true;
    ok &= d.attr(p::DEVICE_PASSWORD_ENABLED, b(pol.password_enabled), 20, t.clone());
    ok &= d.attr(p::ALPHANUMERIC_DEVICE_PASSWORD_REQUIRED, b(pol.alphanumeric_password_required), 20, f.clone());
    ok &= d.attr(p::PASSWORD_RECOVERY_ENABLED, b(pol.password_recovery_enabled), 20, f.clone());
    ok &= d.attr(p::REQUIRE_STORAGE_CARD_ENCRYPTION, b(pol.require_storage_card_encryption), 20, f.clone());
    ok &= d.attr(p::ATTACHMENTS_ENABLED, b(pol.attachments_enabled), 20, t.clone());
    ok &= d.attr(p::MIN_DEVICE_PASSWORD_LENGTH, opt(pol.min_password_length), 20, Some(V::I(0)));
    ok &= d.attr(p::MAX_INACTIVITY_TIME_DEVICE_LOCK, opt(pol.max_inactivity_time_lock_secs.map(|s| s as i64)), 20, None);
    ok &= d.attr(p::MAX_DEVICE_PASSWORD_FAILED_ATTEMPTS, opt(pol.max_password_failed_attempts), 20, None);
    ok &= d.attr(p::MAX_ATTACHMENT_SIZE, opt(pol.max_attachment_size_bytes.map(|s| s as i64)), 20, None);
    ok &= d.attr(p::ALLOW_SIMPLE_DEVICE_PASSWORD, b(pol.allow_simple_password), 20, t.clone());
    ok &= d.attr(p::DEVICE_PASSWORD_EXPIRATION, opt(pol.password_expiration_secs.map(|s| (s / 86_400) as i64)), 20, None);
    ok &= d.attr(p::DEVICE_PASSWORD_HISTORY, V::I(i64::from(pol.password_history)), 20, Some(V::I(0)));
    // `policyIsCompatibleWithDevice && BuildEAS121Provisions(...)`: the second part is not built for an incompatible device.
    if !ok {
        return (d.doc, false);
    }
    // BuildEAS121Provisions
    let i = |n: i64| Some(V::I(n));
    ok &= d.attr(p::ALLOW_STORAGE_CARD, b(pol.allow_storage_card), 121, t.clone());
    ok &= d.attr(p::ALLOW_CAMERA, b(pol.allow_camera), 121, t.clone());
    ok &= d.attr(p::REQUIRE_DEVICE_ENCRYPTION, b(pol.require_device_encryption), 121, f.clone());
    ok &= d.attr(p::ALLOW_UNSIGNED_APPLICATIONS, b(pol.allow_unsigned_applications), 121, t.clone());
    ok &= d.attr(p::ALLOW_UNSIGNED_INSTALLATION_PACKAGES, b(pol.allow_unsigned_installation_packages), 121, t.clone());
    let complex = d.attr(
        p::MIN_DEVICE_PASSWORD_COMPLEX_CHARACTERS,
        V::I(i64::from(pol.min_password_complex_characters)),
        121,
        i(1),
    );
    ok &= complex || !pol.alphanumeric_password_required;
    ok &= d.attr(p::ALLOW_WI_FI, b(pol.allow_wifi), 121, t.clone());
    ok &= d.attr(p::ALLOW_TEXT_MESSAGING, b(pol.allow_text_messaging), 121, t.clone());
    ok &= d.attr(p::ALLOW_POPIMAP_EMAIL, b(pol.allow_popimap_email), 121, t.clone());
    ok &= d.attr(p::ALLOW_BLUETOOTH, V::I(i64::from(pol.allow_bluetooth)), 121, i(2));
    ok &= d.attr(p::ALLOW_IR_DA, b(pol.allow_irda), 121, t.clone());
    ok &= d.attr(p::REQUIRE_MANUAL_SYNC_WHEN_ROAMING, b(pol.require_manual_sync_when_roaming), 121, f.clone());
    ok &= d.attr(p::ALLOW_DESKTOP_SYNC, b(pol.allow_desktop_sync), 121, t.clone());
    ok &= d.attr(p::MAX_CALENDAR_AGE_FILTER, V::I(i64::from(pol.max_calendar_age_filter)), 121, i(0));
    ok &= d.attr(p::ALLOW_HTML_EMAIL, b(pol.allow_html_email), 121, t.clone());
    ok &= d.attr(p::MAX_EMAIL_AGE_FILTER, V::I(i64::from(pol.max_email_age_filter)), 121, i(0));
    ok &= match pol.max_email_body_truncation_size {
        None => d.attr(p::MAX_EMAIL_BODY_TRUNCATION_SIZE, V::I(-1), 121, i(-1)),
        Some(n) => d.attr(p::MAX_EMAIL_BODY_TRUNCATION_SIZE, V::I(i64::from(n)), 121, None),
    };
    ok &= match pol.max_email_html_body_truncation_size {
        None => d.attr(p::MAX_EMAIL_HTML_BODY_TRUNCATION_SIZE, V::I(-1), 121, i(-1)),
        Some(n) => d.attr(p::MAX_EMAIL_HTML_BODY_TRUNCATION_SIZE, V::I(i64::from(n)), 121, None),
    };
    ok &= d.attr(p::REQUIRE_SIGNED_SMIME_MESSAGES, b(pol.require_signed_smime_messages), 121, f.clone());
    ok &= d.attr(p::REQUIRE_ENCRYPTED_SMIME_MESSAGES, b(pol.require_encrypted_smime_messages), 121, f.clone());
    // The two algorithms do not take part in the compatibility.
    d.attr(p::REQUIRE_SIGNED_SMIME_ALGORITHM, V::I(i64::from(pol.require_signed_smime_algorithm)), 121, f.clone());
    d.attr(p::REQUIRE_ENCRYPTION_SMIME_ALGORITHM, V::I(i64::from(pol.require_encryption_smime_algorithm)), 121, f.clone());
    ok &= d.attr(p::ALLOW_SMIME_ENCRYPTION_ALGORITHM_NEGOTIATION, V::I(i64::from(pol.allow_smime_encryption_algorithm_negotiation)), 121, i(2));
    ok &= d.attr(p::ALLOW_SMIME_SOFT_CERTS, b(pol.allow_smime_soft_certs), 121, t.clone());
    ok &= d.attr(p::ALLOW_BROWSER, b(pol.allow_browser), 121, t.clone());
    ok &= d.attr(p::ALLOW_CONSUMER_EMAIL, b(pol.allow_consumer_email), 121, t.clone());
    ok &= d.attr(p::ALLOW_REMOTE_DESKTOP, b(pol.allow_remote_desktop), 121, t.clone());
    ok &= d.attr(p::ALLOW_INTERNET_SHARING, b(pol.allow_internet_sharing), 121, t.clone());
    let unapproved: Vec<(Tag, String)> = pol
        .unapproved_in_rom_application_list
        .iter()
        .map(|a| (p::APPLICATION_NAME, a.clone()))
        .collect();
    ok &= d.attr(p::UNAPPROVED_IN_ROM_APPLICATION_LIST, V::L(unapproved), 121, Some(V::L(Vec::new())));
    let approved: Vec<(Tag, String)> = pol
        .approved_application_list
        .iter()
        .map(|a| {
            let hex = a.split(':').next().unwrap_or_default();
            let bytes: Vec<u8> = (0..hex.len() / 2)
                .filter_map(|n| u8::from_str_radix(hex.get(n * 2..n * 2 + 2)?, 16).ok())
                .collect();
            (
                p::HASH,
                base64::engine::general_purpose::STANDARD.encode(bytes),
            )
        })
        .collect();
    ok &= d.attr(p::APPROVED_APPLICATION_LIST, V::L(approved), 121, Some(V::L(Vec::new())));
    (d.doc, ok)
}

/// A hash of the document that does not change between builds.
fn hash_text(s: &str) -> i64 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    i64::from(h)
}

/// The hash and the compatibility of a policy for the version bucket of the device (below 12.1, or 12.1 and up).
pub(crate) fn hash_and_compat(pol: &Policy, version: u16) -> (i64, bool) {
    let bucket = if version >= 121 { 121 } else { 20 };
    let (doc, ok) = build_doc(pol, bucket);
    let text = format!(
        "{}{}",
        doc.to_xml(),
        if pol.allow_non_provisionable_devices { "True" } else { "False" }
    );
    (hash_text(&text), ok)
}

fn new_key(row: &DeviceRow) -> i64 {
    loop {
        let k = i64::from(random_nonzero());
        if k != row.policy_key_waiting && k != row.policy_key_needed {
            return k;
        }
    }
}

/// The policy of the mailbox: the assigned one, else the default one (`None`: there is none).
pub(crate) async fn effective(state: &ex_http::AppState, account_id: i64) -> Result<Option<Policy>, Fail> {
    Ok(mobilepolicy::effective(&state.store, account_id).await?)
}

/// Makes the device's keys follow the policy; returns whether the device can take the policy.
/// The caller holds the device lock.
pub(crate) async fn detect_change(dev: &Dev, row: &mut DeviceRow, policy: Option<&Policy>, version: u16) -> Result<bool, Fail> {
    let Some(pol) = policy else {
        if row.last_policy_hash.is_some() {
            row.policy_key_needed = 0;
            row.policy_key_waiting = new_key(row);
            row.last_policy_hash = None;
            row.policy_applied = None;
            dev.save_policy_state(row).await?;
        }
        return Ok(true);
    };
    let (hash, compat) = hash_and_compat(pol, version);
    if row.last_policy_hash == Some(hash) {
        return Ok(compat);
    }
    if row.last_policy_hash.is_none() && row.policy_key_needed != 0 {
        // A device provisioned before the policies were stored: it holds the document of the policy it has now.
        row.last_policy_hash = Some(hash);
        row.policy_applied = Some(pol.name.clone());
        dev.save_policy_state(row).await?;
        return Ok(compat);
    }
    row.policy_key_needed = new_key(row);
    row.policy_key_waiting = new_key(row);
    row.last_policy_hash = Some(hash);
    row.policy_applied = Some(pol.name.clone());
    dev.save_policy_state(row).await?;
    Ok(compat)
}

/// The policy check of a command that needs one. `Ok` when the request may go on.
pub(crate) async fn check(
    state: &ex_http::AppState,
    db: &crate::db::EasDb,
    dev: &Dev,
    account_id: i64,
    version: u16,
    key: Option<u32>,
) -> Result<(), Fail> {
    let pol = effective(state, account_id).await?;
    let (allow_non, encrypt, refresh) = pol.as_ref().map_or((false, false, None), |p| {
        (
            p.allow_non_provisionable_devices,
            p.require_storage_card_encryption,
            p.device_policy_refresh_interval_secs,
        )
    });
    let _g = db.lock(account_id, &dev.device_id).await;
    let mut row = dev.device().await?;
    let compatible = detect_change(dev, &mut row, pol.as_ref(), version).await?;
    // A refusal that is not a refresh or an invalid key blocks the device (reason Policy).
    let refuse = |http: StatusCode, eas: u16| Fail::new(http, eas);
    let block = |f: Fail| async move {
        let v = ex_directory::activesync::Verdict {
            state: ex_directory::activesync::AccessState::Blocked,
            reason: ex_directory::activesync::AccessReason::Policy,
            rule: None,
        };
        let _ = dev.stamp_access(&v).await;
        f
    };
    if !compatible {
        return Err(block(refuse(StatusCode::FORBIDDEN, DEVICE_NOT_FULLY_PROVISIONABLE)).await);
    }
    if row.policy_key_needed == 0 && key.is_none_or(|k| k == 0) {
        return Ok(());
    }
    let Some(key) = key else {
        if allow_non {
            return Ok(());
        }
        return Err(block(refuse(StatusCode::FORBIDDEN, LEGACY_DEVICE_ON_STRICT_POLICY)).await);
    };
    if encrypt && version < 120 && !allow_non {
        return Err(block(refuse(StatusCode::FORBIDDEN, DEVICE_NOT_FULLY_PROVISIONABLE)).await);
    }
    let Some(last) = row.last_policy_time.as_deref().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()) else {
        return Err(block(refuse(s449(), DEVICE_NOT_PROVISIONED)).await);
    };
    if let Some(secs) = refresh
        && (chrono::Utc::now() - last.with_timezone(&chrono::Utc)).num_seconds() > secs as i64
    {
        return Err(refuse(s449(), POLICY_REFRESH));
    }
    if i64::from(key) != row.policy_key_needed {
        return Err(refuse(s449(), INVALID_POLICY_KEY));
    }
    Ok(())
}
