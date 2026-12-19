//! Provision (two-phase policy handshake with a permissive policy) and Settings.
//!
//! Exchange ships a default mobile mailbox policy (`AllowNonProvisionableDevices` is true), so a device that
//! never provisions is served; one that sends `X-MS-PolicyKey` must have completed the handshake below
//! (see the policy check in `lib.rs`). The policy handed out requires nothing.

use crate::{Ctx, Fail, Reply, Res, db::DeviceInfo, random_nonzero, status_only, take_root};
use ex_pim::{Audience, Oof, OofState};
use ex_wbxml::{
    Element,
    tags::{provision as p, settings as s},
};

const POLICY_TYPE: &str = "MS-EAS-Provisioning-WBXML";

/// `eas-provisioningdoc` with the values of Exchange's default policy and nothing enforced
/// (analysis/11 5.3). Checked against the lab's `Get-MobileDeviceMailboxPolicy` (every Allow*/Require* flag,
/// AttachmentsEnabled, history, truncation and S/MIME defaults agree). Live capture: the unlimited
/// values (MinDevicePasswordLength, MaxDevicePasswordFailedAttempts, ...) are empty elements.
fn provisioning_doc(version: u16) -> Element {
    let flag = |t, v: i32| Element::text(t, v);
    let unlimited = Element::new;
    let mut d = Element::new(p::EAS_PROVISIONINGDOC)
        .with(flag(p::DEVICE_PASSWORD_ENABLED, 0))
        .with(flag(p::ALPHANUMERIC_DEVICE_PASSWORD_REQUIRED, 0))
        .with(flag(p::PASSWORD_RECOVERY_ENABLED, 0))
        .with(flag(p::REQUIRE_STORAGE_CARD_ENCRYPTION, 0))
        .with(flag(p::ATTACHMENTS_ENABLED, 1))
        .with(unlimited(p::MIN_DEVICE_PASSWORD_LENGTH))
        .with(unlimited(p::MAX_INACTIVITY_TIME_DEVICE_LOCK))
        .with(unlimited(p::MAX_DEVICE_PASSWORD_FAILED_ATTEMPTS))
        .with(unlimited(p::MAX_ATTACHMENT_SIZE))
        .with(flag(p::ALLOW_SIMPLE_DEVICE_PASSWORD, 1))
        .with(unlimited(p::DEVICE_PASSWORD_EXPIRATION))
        .with(flag(p::DEVICE_PASSWORD_HISTORY, 0));
    if version >= 121 {
        for (t, v) in [
            (p::ALLOW_STORAGE_CARD, 1),
            (p::ALLOW_CAMERA, 1),
            (p::REQUIRE_DEVICE_ENCRYPTION, 0),
            (p::ALLOW_UNSIGNED_APPLICATIONS, 1),
            (p::ALLOW_UNSIGNED_INSTALLATION_PACKAGES, 1),
            (p::MIN_DEVICE_PASSWORD_COMPLEX_CHARACTERS, 1),
            (p::ALLOW_WI_FI, 1),
            (p::ALLOW_TEXT_MESSAGING, 1),
            (p::ALLOW_POPIMAP_EMAIL, 1),
            (p::ALLOW_BLUETOOTH, 2),
            (p::ALLOW_IR_DA, 1),
            (p::REQUIRE_MANUAL_SYNC_WHEN_ROAMING, 0),
            (p::ALLOW_DESKTOP_SYNC, 1),
        ] {
            d.push(flag(t, v));
        }
        // Live: the default policy sends 0 (all) for the age filters, an empty element for the numeric limits.
        d.push(flag(p::MAX_CALENDAR_AGE_FILTER, 0));
        d.push(flag(p::ALLOW_HTML_EMAIL, 1));
        d.push(flag(p::MAX_EMAIL_AGE_FILTER, 0));
        d.push(flag(p::MAX_EMAIL_BODY_TRUNCATION_SIZE, -1));
        d.push(flag(p::MAX_EMAIL_HTML_BODY_TRUNCATION_SIZE, -1));
        for (t, v) in [
            (p::REQUIRE_SIGNED_SMIME_MESSAGES, 0),
            (p::REQUIRE_ENCRYPTED_SMIME_MESSAGES, 0),
            (p::REQUIRE_SIGNED_SMIME_ALGORITHM, 0),
            (p::REQUIRE_ENCRYPTION_SMIME_ALGORITHM, 0),
            (p::ALLOW_SMIME_ENCRYPTION_ALGORITHM_NEGOTIATION, 2),
            (p::ALLOW_SMIME_SOFT_CERTS, 1),
            (p::ALLOW_BROWSER, 1),
            (p::ALLOW_CONSUMER_EMAIL, 1),
            (p::ALLOW_REMOTE_DESKTOP, 1),
            (p::ALLOW_INTERNET_SHARING, 1),
        ] {
            d.push(flag(t, v));
        }
        // Both lists, empty for the default policy.
        d.push(Element::new(p::UNAPPROVED_IN_ROM_APPLICATION_LIST));
        d.push(Element::new(p::APPROVED_APPLICATION_LIST));
    }
    d
}

fn device_info_from(set: &Element) -> DeviceInfo {
    let t = |tag| set.text_of(tag).map(str::to_owned);
    DeviceInfo {
        model: t(s::MODEL),
        imei: t(s::IMEI),
        friendly_name: t(s::FRIENDLY_NAME),
        os: t(s::OS),
        os_language: t(s::OS_LANGUAGE),
        phone_number: t(s::PHONE_NUMBER),
        user_agent: t(s::USER_AGENT),
        mobile_operator: t(s::MOBILE_OPERATOR),
        outbound_sms: set.int_of(s::ENABLE_OUTBOUND_SMS).map(|v| v != 0),
    }
}

/// `PolicyStatusCode` of the Provision response.
const POLICY_SUCCESS: i64 = 1;
const POLICY_NO_POLICY: i64 = 2;
const POLICY_UNKNOWN_TYPE: i64 = 3;
const POLICY_KEY_MISMATCH: i64 = 5;

fn valid_policy_type(t: &str) -> bool {
    t.eq_ignore_ascii_case("MS-WAP-Provisioning-XML") || t.eq_ignore_ascii_case(POLICY_TYPE)
}

pub async fn provision(ctx: &Ctx, body: Option<Element>) -> Res {
    let root = match take_root(body, p::PROVISION, || status_only(p::PROVISION, p::STATUS, 2)) {
        Ok(r) => r,
        Err(res) => return res,
    };
    let protocol_error = || Ok(status_only(p::PROVISION, p::STATUS, 2));
    // The request schema of 12.x has no DeviceInformation inside Provision; Policies holds one Policy, which needs a type.
    if (ctx.version < 141 && root.has(s::DEVICE_INFORMATION)) || root.find(p::POLICIES).is_some_and(|ps| ps.find_all(p::POLICY).count() > 1 || ps.find(p::POLICY).is_none_or(|pol| !pol.has(p::POLICY_TYPE))) {
        return protocol_error();
    }
    let _guard = ctx.db.lock(ctx.aid(), &ctx.dev.device_id).await;
    // The first time a device meets the (never changing) default policy
    // it is given the key it must acknowledge and the key it will hold afterwards.
    let mut dev = ctx.dev.device().await?;
    if dev.policy_key_needed == 0 {
        let (waiting, needed) = (i64::from(random_nonzero()), i64::from(random_nonzero()));
        ctx.dev.set_policy_keys(waiting, needed).await?;
        dev.policy_key_waiting = waiting;
        dev.policy_key_needed = needed;
    }

    let policy = root.find(p::POLICIES).and_then(|ps| ps.find(p::POLICY));
    let phase_two = policy.is_some_and(|pol| pol.has(p::POLICY_KEY) || pol.has(p::STATUS))
        || root.find(p::REMOTE_WIPE).is_some_and(|w| w.has(p::STATUS))
        || root.find(p::ACCOUNT_ONLY_REMOTE_WIPE).is_some_and(|w| w.has(p::STATUS));
    let mut out = Element::new(p::PROVISION);

    if phase_two {
        let wipe = ctx.dev.wipe_state().await?;
        let (rw, ao) = (root.find(p::REMOTE_WIPE), root.find(p::ACCOUNT_ONLY_REMOTE_WIPE));
        // An acknowledgement of a wipe that was not requested, or both kinds in one request, is a protocol error
        // (RemoteWipeWasNotRequested, BothTypesOfRemoteWipeAreShowedInRequest).
        if (rw.is_some() && (!wipe.wipe_required() || ao.is_some())) || (rw.is_none() && ao.is_some() && !wipe.account_only_required()) {
            return protocol_error();
        }
        // The wipe status the device reports: `None` not present, `Some(1)` success, anything else a failure.
        let wipe_status = |w: Option<&Element>| w.and_then(|w| w.text_of(p::STATUS)).map(|t| t.trim().parse::<u32>().ok().filter(|n| (1..=2).contains(n)).unwrap_or(3));
        let (rw_status, ao_status) = (wipe_status(rw), wipe_status(ao));
        // A policy acknowledgement while a wipe is pending: the wipe is handed out again, the policy is not processed.
        if wipe.wipe_required() && rw_status.is_none() {
            return Ok(wipe_response(false));
        }
        if wipe.account_only_required() && ao_status.is_none() {
            // The original returns before it processes anything: an empty Provision.
            return Ok(Reply::Xml(out));
        }
        for (account_only, present, status) in [(false, rw.is_some(), rw_status), (true, rw.is_none() && ao.is_some(), ao_status)] {
            if !present {
                continue;
            }
            if status != Some(1) {
                return Ok(wipe_response(account_only));
            }
            if ctx.dev.ack_wipe(account_only).await? {
                send_wipe_confirmation(ctx, wipe.addresses()).await;
            }
            if policy.is_none() {
                out.push(Element::text(p::STATUS, 1));
                return Ok(Reply::Xml(out));
            }
        }
        ctx.dev.set_provision_supported().await?;
        let Some(policy) = policy else { return protocol_error() };
        let ptype = policy.text_of(p::POLICY_TYPE).unwrap_or_default();
        let key = policy.text_of(p::POLICY_KEY).and_then(|k| k.trim().parse::<u32>().ok());
        let client_status = policy.text_of(p::STATUS).map(|t| t.trim().parse::<u32>().ok().filter(|n| (1..=4).contains(n)).unwrap_or(5));
        let (Some(key), Some(client_status), false) = (key, client_status, ptype.is_empty()) else {
            return protocol_error();
        };
        let mut pol = Element::new(p::POLICY).with(Element::text(p::POLICY_TYPE, ptype));
        if !valid_policy_type(ptype) {
            pol.push(Element::text(p::STATUS, POLICY_UNKNOWN_TYPE));
        } else {
            if client_status > 4 || (client_status == 4 && ctx.version < 121) {
                return protocol_error();
            }
            if i64::from(key) == dev.policy_key_waiting {
                ctx.dev.set_policy_on_device(dev.policy_key_needed).await?;
                ctx.dev.set_last_policy_time().await?;
                ctx.dev.set_policy_status(match client_status {
                    1 => 2,
                    2 => 3,
                    4 => 4,
                    _ => 1,
                })
                .await?;
                pol.push(Element::text(p::STATUS, POLICY_SUCCESS));
                pol.push(Element::text(p::POLICY_KEY, dev.policy_key_needed));
            } else {
                pol.push(Element::text(p::STATUS, POLICY_KEY_MISMATCH));
            }
        }
        out.push(Element::text(p::STATUS, 1));
        out.push(Element::new(p::POLICIES).with(pol));
        return Ok(Reply::Xml(out));
    }

    // Phase one.
    let ptype = policy.and_then(|pol| pol.text_of(p::POLICY_TYPE));
    if let Some(di) = root.find(s::DEVICE_INFORMATION) {
        let Some(set) = di.find(s::SET) else { return protocol_error() };
        ctx.dev.set_device_info(&device_info_from(set)).await?;
        out.push(Element::new(s::DEVICE_INFORMATION).with(Element::text(s::STATUS, 1)));
    } else if ptype.is_some() && ctx.version >= 141 {
        // DeviceInformationRequired: even when the device's information is already stored.
        return Ok(status_only(p::PROVISION, p::STATUS, 165));
    }
    // ProcessPolicy: the device speaks Provision (GlobalInfo.ProvisionSupported).
    ctx.dev.set_provision_supported().await?;
    let Some(ptype) = ptype else {
        out.push(Element::text(p::STATUS, 1));
        append_wipe_if_needed(ctx, &mut out).await?;
        return Ok(Reply::Xml(out));
    };
    if ptype.eq_ignore_ascii_case("MS-WAP-Provisioning-XML") || ptype.is_empty() {
        // The WAP format is only for 2.5 devices.
        out.push(Element::text(p::STATUS, 2));
        append_wipe_if_needed(ctx, &mut out).await?;
        return Ok(Reply::Xml(out));
    }
    out.push(Element::text(p::STATUS, 1));
    let mut pol = Element::new(p::POLICY).with(Element::text(p::POLICY_TYPE, ptype));
    if !ptype.eq_ignore_ascii_case(POLICY_TYPE) {
        pol.push(Element::text(p::STATUS, POLICY_UNKNOWN_TYPE));
    } else {
        // `PolicyKeyNeeded` is always set here, so the device gets the full policy and the key to acknowledge.
        pol.push(Element::text(p::STATUS, POLICY_SUCCESS));
        pol.push(Element::text(p::POLICY_KEY, dev.policy_key_waiting));
        pol.push(Element::new(p::DATA).with(provisioning_doc(ctx.version)));
    }
    let _ = POLICY_NO_POLICY;
    out.push(Element::new(p::POLICIES).with(pol));
    append_wipe_if_needed(ctx, &mut out).await?;
    Ok(Reply::Xml(out))
}

/// `<Status>2</Status>` and the wipe element: the answer to a device that did not acknowledge a pending wipe properly.
fn wipe_response(account_only: bool) -> Reply {
    Reply::Xml(
        Element::new(p::PROVISION)
            .with(Element::text(p::STATUS, 2))
            .with(Element::new(if account_only { p::ACCOUNT_ONLY_REMOTE_WIPE } else { p::REMOTE_WIPE })),
    )
}

/// Hands out a pending remote wipe at the end of the Provision answer, and notes when it was sent.
async fn append_wipe_if_needed(ctx: &Ctx, out: &mut Element) -> Result<(), Fail> {
    let wipe = ctx.dev.wipe_state().await?;
    if wipe.wipe_required() {
        ctx.dev.mark_wipe_sent(false).await?;
        out.push(Element::new(p::REMOTE_WIPE));
    } else if wipe.account_only_required() {
        ctx.dev.mark_wipe_sent(true).await?;
        out.push(Element::new(p::ACCOUNT_ONLY_REMOTE_WIPE));
    }
    Ok(())
}

/// The mail the owner (and the addresses given to `Clear-MobileDevice`) gets when the device confirms the wipe.
async fn send_wipe_confirmation(ctx: &Ctx, addresses: Option<Vec<String>>) {
    let html = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let when = chrono::Local::now().format("%-m/%-d/%Y %-I:%M:%S %p").to_string();
    let first = match &addresses {
        Some(_) => format!("The remote device wipe initiated on {when} is complete."),
        None => format!("The remote device wipe you initiated from the Mobile Devices Options tab on {when} is complete."),
    };
    let body = format!(
        "<html><style>body{{font-family:Tahoma;background-color:rgb(255,255,255);color:#000000;font-size:x-small;width:600px}}p{{margin:0in}}\
         h1{{font-family:Arial;color:#000066;margin:0in;font-size:medium;font-weight:bold}}</style><body><h1>{}</h1><br><br><p>{}<br><br>{}<br>{}<br><br>\
         <font color=\"red\">{}</font><br><br>{}<br><br></p></body></html>",
        html("The remote device wipe completed successfully."),
        html(&first),
        html(&format!("Device type: {}", ctx.query.device_type)),
        html(&format!("Device ID: {}", ctx.dev.device_id)),
        html("Note: To sync with the server, you must remove this partnership from the list of mobile devices in Outlook Web App."),
        html("Otherwise, for security purposes, your mobile device will continue wiping data if you try to sync again."),
    );
    let mut to = format!("To: {}\r\n", ctx.account.primary_address);
    let bcc: Vec<String> = addresses.unwrap_or_default().into_iter().filter(|a| !a.eq_ignore_ascii_case(&ctx.account.primary_address)).collect();
    if !bcc.is_empty() {
        to.push_str(&format!("Bcc: {}\r\n", bcc.join(", ")));
    }
    let mime = format!(
        "From: {}\r\n{to}Subject: Remote Device Wipe Confirmation\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{body}\r\n",
        ctx.account.primary_address
    );
    if let Err(e) = ex_smtp::submit(&ctx.state, &ctx.account, mime.as_bytes(), &[]).await {
        tracing::warn!(error = %e, "the remote wipe confirmation message was not sent");
    }
}

// ---------------------------------------------------------------------- Settings

fn oof_time(t: chrono::DateTime<chrono::Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%S.000Z").to_string()
}

// The stored messages are HTML; `BodyType` HTML sends them as they are, TEXT converts them
// (InternalHtmlToText). StartTime / EndTime are sent whenever the setting has a duration, whatever the state. `Enabled` of
// the internal message is 1 when there is a message; the external ones follow the audience (Known: not None, Unknown: All)
// and carry no message (only `Enabled` 0) when the external message is empty.
fn oof_get(oof: &Oof, html: bool) -> Element {
    let mut get = Element::new(s::GET).with(Element::text(s::OOF_STATE, oof.state.eas()));
    if let (Some(start), Some(end)) = (oof.start, oof.end) {
        get.push(Element::text(s::START_TIME, oof_time(start)));
        get.push(Element::text(s::END_TIME, oof_time(end)));
    }
    let msg = |tag, enabled: bool, text: &str| {
        let mut m = Element::new(s::OOF_MESSAGE).with(Element::new(tag));
        if text.is_empty() {
            return m.with(Element::text(s::ENABLED, 0));
        }
        m.push(Element::text(s::ENABLED, i32::from(enabled)));
        m.push(Element::text(s::REPLY_MESSAGE, if html { text.to_owned() } else { crate::htmlconv::html_to_text(text) }));
        m.with(Element::text(s::BODY_TYPE, if html { "HTML" } else { "TEXT" }))
    };
    get.push(msg(s::APPLIES_TO_INTERNAL, true, &oof.internal_reply));
    get.push(msg(s::APPLIES_TO_EXTERNAL_KNOWN, oof.external_audience != Audience::None, &oof.external_reply));
    get.push(msg(s::APPLIES_TO_EXTERNAL_UNKNOWN, oof.external_audience == Audience::All, &oof.external_reply));
    get
}

/// Whether the Settings request is valid against the request schema (`settings-request.xsd`, v16.1); the lab answers
/// Settings Status 2 for a request that is not, without executing any of it.
fn settings_request_valid(root: &Element, version: u16) -> bool {
    let empty = |e: &Element| e.children.is_empty() && e.as_str().is_none_or(str::is_empty);
    let only = |e: &Element, tag| e.children.len() == 1 && e.children[0].tag == tag;
    let non_empty = |e: &Element| e.children.is_empty() && e.as_str().is_some_and(|t| !t.is_empty());
    let mut seen = Vec::new();
    for r in &root.children {
        if seen.contains(&r.tag) {
            return false;
        }
        seen.push(r.tag);
        let ok = match r.tag {
            t if t == s::RIGHTS_MANAGEMENT_INFORMATION || t == s::USER_INFORMATION => only(r, s::GET) && empty(&r.children[0]),
            t if t == s::DEVICE_PASSWORD => only(r, s::SET) && only(&r.children[0], s::PASSWORD),
            t if t == s::DEVICE_INFORMATION => {
                const PARTS: [ex_wbxml::Tag; 9] = [s::MODEL, s::IMEI, s::FRIENDLY_NAME, s::OS, s::OS_LANGUAGE, s::PHONE_NUMBER, s::USER_AGENT, s::ENABLE_OUTBOUND_SMS, s::MOBILE_OPERATOR];
                only(r, s::SET)
                    && r.children[0].children.iter().enumerate().all(|(i, c)| {
                        let text = c.as_str().unwrap_or("");
                        PARTS.contains(&c.tag)
                            && !r.children[0].children[..i].iter().any(|o| o.tag == c.tag)
                            && c.children.is_empty()
                            && if c.tag == s::ENABLE_OUTBOUND_SMS { text.trim().parse::<i64>().is_ok_and(|n| (0..=1).contains(&n)) } else { text.chars().count() <= 1024 }
                    })
            }
            t if t == s::TIME_ZONE_OFFSETS => {
                // The setting exists in the 16.1 schema only.
                version >= 161
                    && only(r, s::GET)
                    && r.children[0].children.len() == 2
                    && [s::START_TIME, s::END_TIME].iter().all(|tag| r.children[0].children.iter().filter(|c| c.tag == *tag && c.as_str().is_some_and(|t| t.chars().count() == 24)).count() == 1)
            }
            t if t == s::OOF => {
                if r.children.len() != 1 {
                    return false;
                }
                let x = &r.children[0];
                if x.tag == s::GET {
                    only(x, s::BODY_TYPE) && non_empty(&x.children[0])
                } else if x.tag == s::SET {
                    // OofState, StartTime, EndTime, then up to three OofMessage, in this order.
                    let mut stage = -1;
                    let mut messages = 0;
                    x.children.iter().all(|c| {
                        let (at, ok) = match c.tag {
                            t if t == s::OOF_STATE => (0, non_empty(c)),
                            t if t == s::START_TIME => (1, non_empty(c)),
                            t if t == s::END_TIME => (2, non_empty(c)),
                            t if t == s::OOF_MESSAGE => {
                                messages += 1;
                                let mut seen = Vec::new();
                                let parts = c.children.iter().all(|k| {
                                    let fresh = !seen.contains(&k.tag);
                                    seen.push(k.tag);
                                    fresh
                                        && match k.tag {
                                            t if t == s::APPLIES_TO_INTERNAL || t == s::APPLIES_TO_EXTERNAL_KNOWN || t == s::APPLIES_TO_EXTERNAL_UNKNOWN => empty(k),
                                            t if t == s::ENABLED || t == s::BODY_TYPE => non_empty(k),
                                            t => t == s::REPLY_MESSAGE,
                                        }
                                });
                                (3, parts && messages <= 3)
                            }
                            _ => return false,
                        };
                        let in_order = if at == 3 { at >= stage } else { at > stage };
                        stage = at;
                        ok && in_order
                    })
                } else {
                    false
                }
            }
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    true
}

// A scheduled setting whose end has passed is Disabled, and every
// setting that is not scheduled gets the window "this hour until the same hour tomorrow" (what Get reports, and what a Set
// without times saves back).
async fn oof_load(ctx: &Ctx) -> Result<Oof, Fail> {
    use chrono::{Duration, DurationRound};
    let mut oof = Oof::load(ctx.store(), ctx.aid()).await?;
    let now = chrono::Utc::now();
    if oof.state == OofState::Scheduled && oof.end.is_some_and(|e| e < now) {
        oof.state = OofState::Disabled;
    }
    if oof.state != OofState::Scheduled {
        let hour = now.duration_trunc(Duration::hours(1)).unwrap_or(now);
        oof.start = Some(hour);
        oof.end = Some(hour + Duration::days(1));
    }
    Ok(oof)
}

/// `InternalTextToHtml`: the stand-alone TextToHtml converter. Against the body converter (`htmlconv::text_to_html`, the
/// message body path) the lab's output has no Content-Type meta, bare LF line ends and links without `target`.
fn oof_text_to_html(text: &str) -> String {
    crate::htmlconv::text_to_html(text)
        .replacen("<meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">\r\n", "", 1)
        .replace("\r\n", "\n")
        .replace(" target=\"_BLANK\"", "")
}

/// `DecodeDateTime`: exactly `yyyy-MM-ddTHH:mm:ss.fffZ`.
fn oof_decode_time(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::TimeZone;
    let b = s.as_bytes();
    let shape = b.len() == 24 && b"0123-56-89T12:45:78.012Z".iter().zip(b).all(|(p, c)| if p.is_ascii_digit() { c.is_ascii_digit() } else { p == c });
    if !shape {
        return None;
    }
    chrono::NaiveDateTime::parse_from_str(&s[..23], "%Y-%m-%dT%H:%M:%S%.3f").ok().map(|n| chrono::Utc.from_utc_datetime(&n))
}

// Settings/Oof/Status values are `SettingsBase.ErrorCode` (2 ProtocolError, 5 InvalidArguments,
// 6 ConflictingArguments). The request is walked in order and stops at the first error, nothing is saved then. `f3`
// (internal seen), `f4` / `f6` (known / unknown seen), `f5` / `f7` (known / unknown enabled) are the original's flags.
async fn oof_set(ctx: &Ctx, set: &Element) -> Result<i32, Fail> {
    const PROTOCOL_ERROR: i32 = 2;
    const INVALID_ARGUMENTS: i32 = 5;
    const CONFLICTING_ARGUMENTS: i32 = 6;
    let mut oof = oof_load(ctx).await?;
    let (mut internal, mut external) = (Some(oof.internal_reply.clone()), Some(oof.external_reply.clone()));
    let (mut start_seen, mut end_seen) = (false, false);
    let (mut f3, mut f4, mut f5, mut f6, mut f7) = (false, false, false, false, false);
    let mut status = 1;
    for node in &set.children {
        if status != 1 {
            break;
        }
        let text = node.as_str().unwrap_or("");
        match node.tag {
            t if t == s::OOF_STATE => match text {
                "0" => oof.state = OofState::Disabled,
                "1" => oof.state = OofState::Enabled,
                "2" => oof.state = OofState::Scheduled,
                _ => status = PROTOCOL_ERROR,
            },
            t if t == s::START_TIME || t == s::END_TIME => {
                let when = oof_decode_time(text);
                let now = chrono::Utc::now();
                // `new Duration(UtcNow, UtcNow)` when the setting had none; an undecodable time is InvalidArguments.
                let (mut a, mut b) = (oof.start.unwrap_or(now), oof.end.unwrap_or(now));
                match (when, t == s::START_TIME) {
                    (Some(w), true) => a = w,
                    (Some(w), false) => b = w,
                    (None, _) => status = INVALID_ARGUMENTS,
                }
                oof.start = Some(a);
                oof.end = Some(b);
                if t == s::START_TIME {
                    start_seen = true;
                } else {
                    end_seen = true;
                }
            }
            t if t == s::OOF_MESSAGE => {
                let (mut applies_internal, mut known, mut unknown, mut enabled) = (false, false, false, false);
                let (mut reply, mut body_type): (Option<String>, Option<String>) = (None, None);
                for k in &node.children {
                    if status != 1 {
                        break;
                    }
                    let kt = k.as_str().unwrap_or("");
                    match k.tag {
                        t if t == s::APPLIES_TO_INTERNAL => {
                            if f3 {
                                status = CONFLICTING_ARGUMENTS;
                            } else {
                                f3 = true;
                                applies_internal = true;
                            }
                        }
                        t if t == s::APPLIES_TO_EXTERNAL_KNOWN => {
                            if f4 {
                                status = CONFLICTING_ARGUMENTS;
                            } else {
                                known = true;
                            }
                        }
                        t if t == s::APPLIES_TO_EXTERNAL_UNKNOWN => {
                            if f6 {
                                status = CONFLICTING_ARGUMENTS;
                            } else {
                                unknown = true;
                            }
                        }
                        t if t == s::ENABLED => {
                            if kt == "1" {
                                enabled = true;
                            }
                        }
                        t if t == s::REPLY_MESSAGE => reply = Some(kt.to_owned()),
                        t if t == s::BODY_TYPE => body_type = Some(kt.to_owned()),
                        _ => status = PROTOCOL_ERROR,
                    }
                }
                if status != 1 {
                    continue;
                }
                if let Some(text) = reply.as_mut() {
                    let Some(bt) = body_type.as_deref() else {
                        status = PROTOCOL_ERROR;
                        continue;
                    };
                    if bt.eq_ignore_ascii_case("TEXT") {
                        // InternalTextToHtml (TextToHtml converter, UTF-8).
                        *text = oof_text_to_html(text);
                    } else if !bt.eq_ignore_ascii_case("HTML") {
                        status = INVALID_ARGUMENTS;
                        continue;
                    }
                }
                let msg = reply;
                if applies_internal {
                    internal = if enabled { msg.clone() } else { Some(String::new()) };
                }
                if known && unknown {
                    if f4 || f6 {
                        status = CONFLICTING_ARGUMENTS;
                    } else if enabled {
                        external = msg.clone();
                        oof.external_audience = Audience::All;
                        (f5, f7, f4, f6) = (true, true, true, true);
                    } else {
                        external = Some(String::new());
                        oof.external_audience = Audience::None;
                        (f4, f6) = (true, true);
                    }
                } else if known {
                    if enabled {
                        if f6 {
                            if msg != external {
                                status = CONFLICTING_ARGUMENTS;
                                continue;
                            }
                            oof.external_audience = Audience::All;
                        } else {
                            external = msg.clone();
                            oof.external_audience = Audience::Known;
                        }
                        f5 = true;
                        f4 = true;
                    } else if f6 && f7 {
                        status = CONFLICTING_ARGUMENTS;
                    } else {
                        oof.external_audience = Audience::None;
                        f4 = true;
                    }
                } else if unknown {
                    if enabled {
                        if f4 {
                            if msg != external {
                                status = CONFLICTING_ARGUMENTS;
                                continue;
                            }
                        } else {
                            external = msg.clone();
                        }
                        oof.external_audience = Audience::All;
                        f7 = true;
                        f6 = true;
                    } else {
                        oof.external_audience = if f4 && f5 { Audience::Known } else { Audience::None };
                        f6 = true;
                    }
                }
            }
            _ => status = PROTOCOL_ERROR,
        }
    }
    if status == 1 && (start_seen ^ end_seen) {
        status = PROTOCOL_ERROR;
    }
    if status == 1 && oof.state == OofState::Scheduled {
        let ok = matches!((oof.start, oof.end), (Some(a), Some(b)) if b > a && b > chrono::Utc::now());
        if !ok {
            status = CONFLICTING_ARGUMENTS;
        }
    }
    if status == 1 {
        // ReplyBody.Message keeps at most MaxMessageLength (128000) characters.
        let cap = |m: Option<String>| m.map(|m| m.chars().take(128_000).collect::<String>()).unwrap_or_default();
        oof.internal_reply = cap(internal);
        oof.external_reply = cap(external);
        if let Ok(snap) = ex_http::directory(&ctx.state).snapshot().await {
            oof.apply_policy(snap.account(ctx.aid()).is_none_or(|a| a.allow_external_oofs()));
        }
        oof.save(ctx.store(), ctx.aid()).await?;
    }
    Ok(status)
}

pub async fn settings(ctx: &Ctx, body: Option<Element>) -> Res {
    let root = match take_root(body, s::SETTINGS, || status_only(s::SETTINGS, s::STATUS, 2)) {
        Ok(r) => r,
        Err(res) => return res,
    };
    // The request schema; a request that breaks it fails as a whole.
    if !settings_request_valid(&root, ctx.version) {
        return Ok(status_only(s::SETTINGS, s::STATUS, 2));
    }
    if root.children.iter().any(|r| r.tag == s::RULES) {
        return Ok(status_only(s::SETTINGS, s::STATUS, 2));
    }
    let mut out = Element::new(s::SETTINGS).with(Element::text(s::STATUS, 1));
    for req in &root.children {
        match req.tag {
            t if t == s::TIME_ZONE_OFFSETS => {
                let r = time_zone_offsets(req);
                if r.has(s::STATUS) {
                    out.push(r);
                }
            }
            t if t == s::OOF => {
                let mut r = Element::new(s::OOF);
                if let Some(get) = req.find(s::GET) {
                    // The body type is `html` or `text` (any case), else ProtocolError.
                    let kind = get.text_of(s::BODY_TYPE).unwrap_or("");
                    if kind.eq_ignore_ascii_case("html") || kind.eq_ignore_ascii_case("text") {
                        let oof = oof_load(ctx).await?;
                        r.push(Element::text(s::STATUS, 1));
                        r.push(oof_get(&oof, kind.eq_ignore_ascii_case("html")));
                    } else {
                        r.push(Element::text(s::STATUS, 2));
                    }
                } else if let Some(set) = req.find(s::SET) {
                    let status = oof_set(ctx, set).await?;
                    r.push(Element::text(s::STATUS, status));
                } else {
                    r.push(Element::text(s::STATUS, 2));
                }
                out.push(r);
            }
            t if t == s::DEVICE_INFORMATION => {
                let mut r = Element::new(s::DEVICE_INFORMATION);
                match req.find(s::SET) {
                    Some(set) => {
                        ctx.dev.set_device_info(&device_info_from(set)).await?;
                        r.push(Element::text(s::STATUS, 1));
                    }
                    None => r.push(Element::text(s::STATUS, 2)),
                }
                out.push(r);
            }
            t if t == s::USER_INFORMATION => {
                let mut r = Element::new(s::USER_INFORMATION);
                if req.has(s::GET) {
                    // Every SMTP address of the
                    // mailbox becomes `SmtpAddress`; from 14.1 the primary one is `PrimarySmtpAddress` instead
                    // and the list sits inside Accounts/Account.
                    let primary = ctx.account.primary_address.clone();
                    let mut smtp: Vec<String> = ctx.store().addresses(ctx.aid()).await?;
                    smtp.retain(|a| !a.eq_ignore_ascii_case(&primary));
                    let mut emails = Element::new(s::EMAIL_ADDRESSES);
                    if ctx.version >= 141 {
                        emails.push(Element::text(s::PRIMARY_SMTP_ADDRESS, &primary));
                    } else {
                        emails.push(Element::text(s::SMTP_ADDRESS, &primary));
                    }
                    for a in &smtp {
                        emails.push(Element::text(s::SMTP_ADDRESS, a));
                    }
                    let mut get = Element::new(s::GET);
                    if ctx.version >= 141 {
                        get.push(Element::new(s::ACCOUNTS).with(Element::new(s::ACCOUNT).with(emails)));
                    } else {
                        get.push(emails);
                    }
                    r.push(Element::text(s::STATUS, 1));
                    r.push(get);
                } else {
                    r.push(Element::text(s::STATUS, 2));
                }
                out.push(r);
            }
            t if t == s::DEVICE_PASSWORD => {
                // Recovery passwords are only accepted when the
                // policy enables password recovery (the default policy does not): a non-empty one is
                // DeniedByPolicy (7), longer than 255 characters InvalidArguments (5).
                let status = match req.find(s::SET) {
                    Some(set) if set.children.len() != 1 => 2,
                    Some(set) => {
                        let len = set.children.first().and_then(|c| c.as_str()).map_or(0, |t| t.chars().count());
                        if len > 255 {
                            5
                        } else if len > 0 {
                            7
                        } else {
                            1
                        }
                    }
                    None => 1,
                };
                out.push(Element::new(s::DEVICE_PASSWORD).with(Element::text(s::STATUS, status)));
            }
            t if t == s::RIGHTS_MANAGEMENT_INFORMATION => {
                let mut r = Element::new(s::RIGHTS_MANAGEMENT_INFORMATION);
                if req.has(s::GET) {
                    r.push(Element::text(s::STATUS, 168));
                    r.push(Element::new(s::GET).with(Element::new(ex_wbxml::tags::rightsmanagement::RIGHTS_MANAGEMENT_TEMPLATES)));
                } else {
                    r.push(Element::text(s::STATUS, 1));
                }
                out.push(r);
            }
            _ => {}
        }
    }
    Ok(Reply::Xml(out))
}

/// The time zones `TimeZoneOffsets` lists, in the order of the lab server's zone table (`TimeZoneOffsets.BuildCache`
/// walks the Windows zone list, which is not alphabetical: by UTC offset of the zone's display name, then name).
const LAB_ZONE_ORDER: [&str; 140] = [
    "Dateline Standard Time", "Samoa Standard Time", "UTC-11", "Aleutian Standard Time", "Hawaiian Standard Time",
    "Marquesas Standard Time", "Alaskan Standard Time", "UTC-09", "Yukon Standard Time", "Pacific Standard Time (Mexico)",
    "UTC-08", "Pacific Standard Time", "US Mountain Standard Time", "Mountain Standard Time (Mexico)", "Mountain Standard Time",
    "Eastern Standard Time (Mexico)", "Central America Standard Time", "Central Standard Time", "Easter Island Standard Time",
    "Central Standard Time (Mexico)", "Canada Central Standard Time", "SA Pacific Standard Time", "Eastern Standard Time",
    "Haiti Standard Time", "Cuba Standard Time", "US Eastern Standard Time", "Turks And Caicos Standard Time",
    "Venezuela Standard Time", "Magallanes Standard Time", "Paraguay Standard Time", "Atlantic Standard Time",
    "Central Brazilian Standard Time", "SA Western Standard Time", "Pacific SA Standard Time", "Newfoundland Standard Time",
    "Tocantins Standard Time", "E. South America Standard Time", "SA Eastern Standard Time", "Argentina Standard Time",
    "Greenland Standard Time", "Montevideo Standard Time", "Saint Pierre Standard Time", "Bahia Standard Time", "UTC-02",
    "Mid-Atlantic Standard Time", "Azores Standard Time", "Cape Verde Standard Time", "UTC", "GMT Standard Time",
    "Greenwich Standard Time", "Morocco Standard Time", "W. Europe Standard Time", "Central Europe Standard Time",
    "Romance Standard Time", "Central European Standard Time", "W. Central Africa Standard Time", "Libya Standard Time",
    "Namibia Standard Time", "GTB Standard Time", "Middle East Standard Time", "Egypt Standard Time", "E. Europe Standard Time",
    "Syria Standard Time", "West Bank Standard Time", "South Africa Standard Time", "FLE Standard Time", "Israel Standard Time",
    "South Sudan Standard Time", "Kaliningrad Standard Time", "Sudan Standard Time", "Jordan Standard Time",
    "Turkey Standard Time", "Belarus Standard Time", "Arabic Standard Time", "Arab Standard Time", "Russian Standard Time",
    "E. Africa Standard Time", "Astrakhan Standard Time", "Russia Time Zone 3", "Saratov Standard Time",
    "Volgograd Standard Time", "Iran Standard Time", "Arabian Standard Time", "Azerbaijan Standard Time",
    "Mauritius Standard Time", "Georgian Standard Time", "Caucasus Standard Time", "Afghanistan Standard Time",
    "West Asia Standard Time", "Qyzylorda Standard Time", "Ekaterinburg Standard Time", "Pakistan Standard Time",
    "India Standard Time", "Sri Lanka Standard Time", "Nepal Standard Time", "Central Asia Standard Time",
    "Bangladesh Standard Time", "Omsk Standard Time", "Altai Standard Time", "N. Central Asia Standard Time",
    "Tomsk Standard Time", "Myanmar Standard Time", "SE Asia Standard Time", "W. Mongolia Standard Time",
    "North Asia Standard Time", "China Standard Time", "North Asia East Standard Time", "Singapore Standard Time",
    "W. Australia Standard Time", "Taipei Standard Time", "Ulaanbaatar Standard Time", "Transbaikal Standard Time",
    "North Korea Standard Time", "Aus Central W. Standard Time", "Tokyo Standard Time", "Korea Standard Time",
    "Yakutsk Standard Time", "Cen. Australia Standard Time", "AUS Central Standard Time", "E. Australia Standard Time",
    "AUS Eastern Standard Time", "West Pacific Standard Time", "Tasmania Standard Time", "Vladivostok Standard Time",
    "Bougainville Standard Time", "Magadan Standard Time", "Sakhalin Standard Time", "Lord Howe Standard Time",
    "Russia Time Zone 10", "Norfolk Standard Time", "Central Pacific Standard Time", "Russia Time Zone 11",
    "New Zealand Standard Time", "UTC+12", "Fiji Standard Time", "Kamchatka Standard Time", "Chatham Islands Standard Time",
    "UTC+13", "Tonga Standard Time", "Line Islands Standard Time",
];

/// `TimeZoneOffsets`/`Get`: the UTC offset ranges of every time zone between `StartTime` and `EndTime`.
// Status 180 / 181 for a
// missing or malformed StartTime / EndTime (exactly `yyyy-MM-ddTHH:mm:ss.fffZ`), 182 for an end before the start or a
// range over 100 years. Per zone: a range at Jan 1 of the start year, then one per change of the UTC offset up to
// Jan 1 of the year after the end year; `Offset` is the whole minutes east of UTC.
fn time_zone_offsets(req: &Element) -> Element {
    use chrono::{Datelike, NaiveDate, NaiveDateTime, TimeZone, Utc};
    let Some(get) = req.children.first().filter(|c| c.tag == s::GET) else { return Element::new(s::TIME_ZONE_OFFSETS) };
    let parse = |tag| {
        let raw = get.text_of(tag)?;
        let ok = raw.len() == 24 && raw.is_char_boundary(23) && raw.ends_with('Z');
        ok.then(|| NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S%.3fZ").ok()).flatten()
    };
    let fmt = |t: chrono::DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    let reply = |status: i64, body: Option<Element>| {
        let mut r = Element::new(s::TIME_ZONE_OFFSETS).with(Element::text(s::STATUS, status));
        if let Some(b) = body {
            r.push(b);
        }
        r
    };
    let Some(start) = parse(s::START_TIME) else { return reply(180, None) };
    let Some(end) = parse(s::END_TIME) else { return reply(181, None) };
    let limit = start.checked_add_months(chrono::Months::new(1200));
    if end < start || limit.is_none_or(|l| l < end) {
        return reply(182, None);
    }
    let (Some(from), Some(to)) = (NaiveDate::from_ymd_opt(start.year(), 1, 1), NaiveDate::from_ymd_opt(end.year() + 1, 1, 1)) else {
        return reply(182, None);
    };
    let at = |d: NaiveDate| Utc.from_utc_datetime(&d.and_hms_opt(0, 0, 0).unwrap_or_default());
    let (from, to) = (at(from), at(to));
    let mut zones = Element::new(s::TIME_ZONE_OFFSETS);
    for name in LAB_ZONE_ORDER {
        let range = |t: chrono::DateTime<Utc>, offset: i32| {
            Element::new(s::TIME_ZONE_RANGE).with(Element::text(s::UTC_TIME, fmt(t))).with(Element::text(s::OFFSET, offset))
        };
        let mut ranges = Element::new(s::TIME_ZONE_RANGES);
        if let Some(zone) = ex_cal::tz::registry::RegistryZone::find(name) {
            let bias = |t: chrono::DateTime<Utc>| zone.offset_minutes_at(t);
            let mut at = from;
            loop {
                let num = bias(at);
                ranges.push(range(at, num));
                let (mut lo, mut hi) = (chrono::Duration::zero(), chrono::Duration::zero());
                while at + lo < to {
                    if bias(at + hi) != num {
                        break;
                    }
                    lo = hi;
                    hi += chrono::Duration::days(7);
                }
                if at + lo >= to {
                    break;
                }
                while hi - lo > chrono::Duration::milliseconds(1) {
                    let mid = lo + chrono::Duration::milliseconds((hi - lo).num_milliseconds() / 2);
                    if bias(at + mid) == num {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                at += hi;
            }
        } else {
            // Not a Windows registry zone: the IANA rules.
            let Some(zone) = ex_cal::Zone::resolve(name) else { continue };
            ranges.push(range(from, zone.offset_at(from) / 60));
            for t in zone.transitions(from, to) {
                if t.offset_before != t.offset_after {
                    ranges.push(range(t.at, t.offset_after / 60));
                }
            }
        }
        zones.push(Element::new(s::TIME_ZONE_OFFSET).with(Element::text(s::TIME_ZONE_ID, name)).with(ranges));
    }
    reply(1, Some(Element::new(s::GET).with(zones)))
}
