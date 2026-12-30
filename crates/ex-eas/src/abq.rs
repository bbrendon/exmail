//! The quarantine and block notification mail of ActiveSync device access control (ABQ).
//!
//! The texts are the resource
//! strings of the operator's own `Microsoft.Exchange.AirSync.Common` files (`[ecp] client_dir/../../Bin`), read at run time;
//! without them nothing is sent. The throttle is the state change itself: the mail goes out when the device's stored access
//! state differs from the one this request computed.
//!
//! Differences: exmail has no "Microsoft Exchange Recipient", so the mails come from the mailbox owner (the branch of the
//! original without an exchange recipient); the culture is en-US (exmail has no mailbox culture here); the user mail is
//! stored in the Inbox without the delivery agents, as `MessageItem.Save` does.

use crate::db::Dev;
use ex_core::managed_resources::airsync_string;
use ex_directory::activesync::{AccessReason, AccessState, OrgSettings, Verdict};
use ex_http::AppState;
use ex_store::{Account, FolderRole};
use sqlx::Row;
use std::path::Path;

const CULTURE: &str = "en-US";

const STYLE: &str = "<style>\r\n        body\r\n        {\r\n            font-family: Tahoma;\r\n            background-color: rgb(255,255,255);\r\n            color: #000000; font-size:x-small;\r\n            width: 600px;\r\n        }\r\n        p\r\n        {\r\n            margin-left:0px ;\r\n            margin-bottom:8px\r\n        }\r\n        table\r\n        {\r\n            font-family: Tahoma;\r\n            background-color: rgb(255,255,255);\r\n            color: #000000;\r\n            font-size:x-small;\r\n            border:0px ;\r\n            text-align:left;\r\n            margin-left:20px\r\n        }\r\n        </style>";

/// Everything the mails show about the device.
struct Facts {
    device_id: String,
    device_type: String,
    model: String,
    os: String,
    user_agent: String,
    imei: String,
    phone: Option<String>,
    eas_version: String,
    policy_applied: Option<String>,
    policy_status: String,
    rule: Option<String>,
}

/// `Command.ShouldSendABQNotificationMail`: the state changed, it is Quarantined or Blocked, and the reason is neither
/// `Policy` nor one of the auto-block reasons (`>= UserAgentsChanges`; exmail has none of those).
pub(crate) fn should_send(previous: Option<&str>, v: &Verdict) -> bool {
    if v.reason == AccessReason::Policy {
        return false;
    }
    if previous.is_some_and(|p| p.eq_ignore_ascii_case(v.state.name())) {
        return false;
    }
    matches!(v.state, AccessState::Quarantined | AccessState::Blocked)
}

/// `AntiXssEncoder.HtmlEncode(input, useNamedEntities: false)`: letters, digits, space and `,.-_` stay, other ASCII is numeric.
fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_alphanumeric() || matches!(c, ' ' | ',' | '.' | '-' | '_') {
            out.push(c);
        } else {
            out.push_str(&format!("&#{};", c as u32));
        }
    }
    out
}

/// `DeviceInfo.ObfuscatePhoneNumber`: all but the last four characters become `*`.
fn obfuscate(n: &str) -> String {
    let t: Vec<char> = n.trim().chars().collect();
    let keep = t.len().saturating_sub(4);
    t.iter().enumerate().map(|(i, c)| if i < keep { '*' } else { *c }).collect()
}

fn local_now() -> String {
    chrono::Local::now().format("%-m/%-d/%Y %-I:%M:%S %p").to_string()
}

struct Texts<'a> {
    dir: &'a Path,
}

impl Texts<'_> {
    fn s(&self, key: &str, args: &[&str]) -> Option<String> {
        airsync_string(self.dir, CULTURE, "Strings", key, args)
    }
    fn e(&self, key: &str, args: &[&str]) -> Option<String> {
        airsync_string(self.dir, CULTURE, "EASServerStrings", key, args)
    }
}

/// `ConstructUserMailDeviceInformationTable` (the device discovery variant is not reachable: only Quarantined and Blocked send).
fn user_table(t: &Texts, f: &Facts, v: &Verdict) -> Option<String> {
    let mut out = String::from("<table>");
    let row = |out: &mut String, key: &str, val: &str| -> Option<()> {
        out.push_str(&format!("<tr><td>{}</td><td>{}</td></tr>", enc(&t.s(key, &[])?), enc(val)));
        Some(())
    };
    row(&mut out, "ABQMailBodyDeviceModel", &f.model)?;
    row(&mut out, "ABQMailBodyDeviceType", &f.device_type)?;
    row(&mut out, "ABQMailBodyDeviceID", &f.device_id)?;
    row(&mut out, "ABQMailBodyDeviceOS", &f.os)?;
    row(&mut out, "ABQMailBodyDeviceUserAgent", &f.user_agent)?;
    row(&mut out, "ABQMailBodyDeviceIMEI", &f.imei)?;
    row(&mut out, "ABQMailBodyEASVersion", &f.eas_version)?;
    row(&mut out, "ABQMailBodyDeviceAccessState", v.state.name())?;
    row(&mut out, "ABQMailBodyDeviceAccessStateReason", v.reason.name())?;
    out.push_str("</table>");
    Some(out)
}

/// `ConstructUserNotificationMailContent`: `(subject, html body)`. As the original, a non-REST context uses the `REST*` strings.
fn user_mail(t: &Texts, f: &Facts, v: &Verdict, org: &OrgSettings, owner: &str) -> Option<(String, String)> {
    let mut body = format!("<html>{STYLE}<body>");
    if !org.user_mail_insert.is_empty() {
        body.push_str(&format!("<p>{}</p>", org.user_mail_insert));
    }
    let (subject, para) = match v.state {
        AccessState::Blocked => (t.s("RESTAccessBlockedMailSubject", &[])?, t.s("RESTAccessBlockedMailBody1", &[])?),
        AccessState::Quarantined => (t.s("RESTQuarantinedMailSubject", &[])?, t.s("RESTQuarantinedMailBody1", &[])?),
        _ => return None,
    };
    body.push_str(&format!("<p>{}</p>", enc(&para)));
    body.push_str(&format!("<p>{}{}</p>", enc(&t.s("ABQMailBodyDeviceInformation", &[])?), user_table(t, f, v)?));
    body.push_str(&format!("<p>{}</p>", enc(&t.s("ABQMailBodySentAt", &[&local_now(), owner])?)));
    body.push_str("</body></html>");
    Some((subject, body))
}

/// `ConstructAdminNotificationMail`: `(subject, html body)`.
fn admin_mail(t: &Texts, f: &Facts, v: &Verdict, org: &OrgSettings, account: &Account, ecp_url: Option<&str>) -> Option<(String, String)> {
    let alias = account.primary_address.split('@').next().unwrap_or("");
    let subject = t.e("AdminMailSubject", &[&account.display_name, alias])?;
    let mut body = format!("<html>{STYLE}<body>");
    body.push_str(&format!("<p>{}</p>", enc(&t.e("AdminMailBody1", &[])?)));
    match ecp_url {
        None => body.push_str(&format!("<p>{}</p>", enc(&t.e("AdminMailBody2", &[])?))),
        Some(u) => {
            let link = format!("<a href=\"{u}\">{u}</a>");
            body.push_str(&format!("<p>{}</p>", enc(&t.e("AdminMailBody4", &[])?).replace("{0}", &link)));
        }
    }
    body.push_str("<p>");
    body.push_str(&enc(&t.e("AdminMailDeviceInformation", &[])?));
    body.push_str("<table>");
    let phone = f.phone.as_deref().map(obfuscate).unwrap_or_default();
    let rows: [(&str, String); 14] = [
        ("AdminMailUser", account.primary_address.clone()),
        ("AdminMailBodyDeviceModel", f.model.clone()),
        ("AdminMailBodyDeviceType", f.device_type.clone()),
        ("AdminMailBodyDeviceID", f.device_id.clone()),
        ("AdminMailBodyDeviceOS", f.os.clone()),
        ("AdminMailBodyDeviceUserAgent", f.user_agent.clone()),
        ("AdminMailDevicePhoneNumber", phone),
        ("AdminMailBodyDeviceIMEI", f.imei.clone()),
        ("AdminMailBodyEASVersion", f.eas_version.clone()),
        ("AdminMailDevicePolicyApplied", f.policy_applied.clone().unwrap_or_default()),
        ("AdminMailDevicePolicyStatus", f.policy_status.clone()),
        ("AdminMailBodyDeviceAccessState", v.state.name().to_owned()),
        ("AdminMailBodyDeviceAccessStateReason", v.reason.name().to_owned()),
        ("AdminMailDeviceAccessControlRule", f.rule.clone().unwrap_or_default()),
    ];
    for (key, val) in rows {
        body.push_str(&format!("<tr><td>{}</td><td>{}</td></tr>", enc(&t.e(key, &[])?), enc(&val)));
    }
    body.push_str("</table></p>");
    // the original joins the recipients with a trailing comma
    let recipients: String = org.admin_mail_recipients.iter().map(|r| format!("{r},")).collect();
    body.push_str(&format!("<p>{}</p>", enc(&t.e("AdminMailBodySentAt", &[&local_now(), &recipients])?)));
    body.push_str("</body></html>");
    Some((subject, body))
}

fn encoded_subject(s: &str) -> String {
    use base64::Engine;
    if s.is_ascii() && !s.contains(['\r', '\n']) {
        return s.to_owned();
    }
    format!("=?utf-8?B?{}?=", base64::engine::general_purpose::STANDARD.encode(s))
}

/// A message with an HTML body; `to` is the header value.
fn mime(from: &str, to: &str, subject: &str, html: &str) -> String {
    use base64::Engine;
    let id: u128 = (u128::from(rand::random::<u64>()) << 64) | u128::from(rand::random::<u64>());
    let host = from.split('@').nth(1).unwrap_or("localhost");
    let b64 = base64::engine::general_purpose::STANDARD.encode(html);
    let wrapped: Vec<&str> = b64.as_bytes().chunks(76).map(|c| std::str::from_utf8(c).unwrap_or("")).collect();
    format!(
        "From: {from}\r\nTo: {to}\r\nSubject: {}\r\nDate: {}\r\nMessage-ID: <{id:032x}@{host}>\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n",
        encoded_subject(subject),
        chrono::Utc::now().to_rfc2822(),
        wrapped.join("\r\n")
    )
}

/// Sends the mails when `Command.ShouldSendABQNotificationMail` says so. Failures are logged, never shown to the device.
pub(crate) async fn notify(state: &AppState, account: &Account, dev: &Dev, previous: Option<&str>, v: &Verdict, request: (&str, Option<&str>, u16)) {
    let (device_type, user_agent, version) = request;
    if !should_send(previous, v) {
        return;
    }
    let Some(client_dir) = state.config.ecp.client_dir.as_deref() else {
        tracing::warn!("no quarantine notification mail: [ecp] client_dir is not set, so the resource texts of Exchange are not available");
        return;
    };
    let Ok(org) = ex_directory::activesync::load_org(&state.store).await else { return };
    let row = sqlx::query("SELECT model, os, user_agent, imei, phone_number, policy_status, policy_applied FROM device WHERE account_id = ? AND device_id = ?")
        .bind(dev.account_id)
        .bind(&dev.device_id)
        .fetch_optional(dev.pool())
        .await
        .ok()
        .flatten();
    let get = |c: &str| row.as_ref().and_then(|r| r.try_get::<Option<String>, _>(c).ok().flatten());
    const STATUS: [&str; 5] = ["Unknown", "NotApplied", "AppliedInFull", "PartiallyApplied", "ExternallyManaged"];
    let status = row.as_ref().and_then(|r| r.try_get::<i64, _>("policy_status").ok()).and_then(|n| usize::try_from(n).ok()).unwrap_or(1).min(4);
    let facts = Facts {
        device_id: dev.device_id.clone(),
        device_type: device_type.to_owned(),
        // Command.CompleteDeviceAccessProcessing: a device without a model is known by its type
        model: get("model").filter(|m| !m.is_empty()).unwrap_or_else(|| device_type.to_owned()),
        os: get("os").unwrap_or_default(),
        user_agent: user_agent.map(str::to_owned).or_else(|| get("user_agent")).unwrap_or_default(),
        imei: get("imei").unwrap_or_default(),
        phone: get("phone_number"),
        eas_version: format!("{}.{}", version / 10, version % 10),
        policy_applied: get("policy_applied"),
        policy_status: STATUS[status].to_owned(),
        rule: v.rule.clone(),
    };
    let t = Texts { dir: client_dir };
    let owner = account.primary_address.as_str();
    // the mailbox's own copy, into the Inbox, unread (the original saves it without sending)
    let Some((subject, html)) = user_mail(&t, &facts, v, &org, owner) else {
        tracing::warn!("no quarantine notification mail: the AirSync resource texts of the operator's install are missing");
        return;
    };
    let raw = mime(owner, owner, &subject, &html);
    let stored = async {
        let inbox = state.store.folder_by_role(account.id, FolderRole::Inbox).await?;
        state.store.append_message(account.id, inbox.id, raw.as_bytes(), ex_store::Flags::default(), &[], None).await
    }
    .await;
    match stored {
        Ok(item) => {
            if let Err(e) = dev.set_abq_item(item.id).await {
                tracing::warn!(error = %e, "the quarantine notification mail could not be recorded");
            }
        }
        Err(e) => tracing::warn!(error = %e, "the quarantine notification mail could not be stored"),
    }
    if v.state != AccessState::Quarantined {
        return;
    }
    let g = ex_core::ids::mailbox_guid(&account.primary_address);
    // (`GetEcpUrl`: the external URL of the control panel directory only; no link without one)
    let ecp = state.store.vdir_urls().await.unwrap_or_default().url("ecp", ex_store::VdirSide::External, &state.config.hostname);
    let url = ecp.map(|e| format!("{}/UsersGroups/EditMobileMailbox.aspx?id={g}&dtm=Isolation", e.trim_end_matches('/')));
    let Some((subject, html)) = admin_mail(&t, &facts, v, &org, account, url.as_deref()) else {
        tracing::warn!("no quarantine notification mail for the administrators: the AirSync resource texts are missing");
        return;
    };
    // the recipients that are valid addresses (`SmtpAddress.IsValidAddress`, `Participant.TryParse`)
    let to: Vec<String> = org.admin_mail_recipients.iter().filter(|a| valid_address(a)).cloned().collect();
    if to.is_empty() {
        tracing::warn!("ABQMail: no valid AdminMailRecipients to send the admin mail to");
        return;
    }
    let raw = mime(owner, &to.join(", "), &subject, &html);
    if let Err(e) = ex_smtp::submit(state, account, raw.as_bytes(), &[]).await {
        tracing::warn!(error = %e, "the quarantine notification mail for the administrators was not sent");
    }
}

fn valid_address(a: &str) -> bool {
    let a = a.trim();
    match a.split_once('@') {
        Some((l, d)) => !l.is_empty() && d.contains('.') && !a.contains(char::is_whitespace) && a.matches('@').count() == 1,
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(state: AccessState, reason: AccessReason) -> Verdict {
        Verdict { state, reason, rule: None }
    }

    #[test]
    fn the_mail_goes_out_on_a_change_into_quarantine_or_block_only() {
        assert!(should_send(None, &v(AccessState::Quarantined, AccessReason::Global)));
        assert!(should_send(Some("Allowed"), &v(AccessState::Blocked, AccessReason::Individual)));
        assert!(!should_send(Some("Quarantined"), &v(AccessState::Quarantined, AccessReason::Global)));
        assert!(!should_send(Some("Allowed"), &v(AccessState::Blocked, AccessReason::Policy)));
        assert!(!should_send(Some("Blocked"), &v(AccessState::Allowed, AccessReason::Global)));
        assert!(!should_send(None, &v(AccessState::DeviceDiscovery, AccessReason::Global)));
    }

    #[test]
    fn phone_numbers_and_html_are_made_safe() {
        assert_eq!(obfuscate("+1 555 123 4567"), "***********4567");
        assert_eq!(obfuscate("12"), "12");
        assert_eq!(enc("a<b> & 'c'"), "a&#60;b&#62; &#38; &#39;c&#39;");
    }
}
