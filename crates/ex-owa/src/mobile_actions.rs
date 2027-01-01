//! Options → Mobile devices: `RemoveMobileDevice` and `ClearMobileDevice`.
//!
//! Exchange runs both as `SingleCmdletCommandBase` commands (`Services.Wcf.RemoveMobileDeviceCommand`,
//! `ClearMobileDeviceCommand`): `Remove-MobileDevice -Identity` and `Clear-MobileDevice -Identity [-Cancel] [-AccountOnly]` run
//! with the logged-on mailbox as the RBAC scope, and a cmdlet failure is an `OptionsResponseBase` with `ErrorCode`
//! `CmdletError` and the cmdlet's message. The cmdlets are the shell's (`ex-directory` `shell/mobile.rs`), over the device
//! state of `ex-eas`; this module only scopes the device list to the caller's mailbox (a user manages his own partnerships)
//! and gives the wipe the requestor the cmdlet records.

use crate::{
    Req,
    actions::Answer,
    options::{failure, success},
};
use ex_directory::shell::{BoxFut, Env, LogMailed, MobileDeviceInfo, MobileDevices, WipeCancel, WipeStart};
use ex_store::Account;
use serde_json::{Value, json};
use std::sync::Arc;

const VERSION: &str = "V2017_08_18";
const SERIALIZATION: &str = "OwaSerializationException";

/// The devices of one mailbox: the shell's device state restricted to the caller (`MailboxIdentityPrincipal`).
struct OwnDevices {
    inner: ex_eas::EasDevices,
    account_id: i64,
    /// The `wipeRequestorSMTP` of `ClearMobileDevice.InternalProcessRecord`: the executing user's primary SMTP address.
    requestor: String,
}

impl MobileDevices for OwnDevices {
    fn list(&self, account_id: Option<i64>) -> BoxFut<'_, Result<Vec<(i64, MobileDeviceInfo)>, String>> {
        Box::pin(async move {
            match account_id {
                Some(a) if a != self.account_id => Ok(Vec::new()),
                _ => self.inner.list(Some(self.account_id)).await,
            }
        })
    }

    fn start_wipe(&self, account_id: i64, device_id: String, account_only: bool, requestor: Option<String>, addresses: Vec<String>) -> BoxFut<'_, Result<WipeStart, String>> {
        Box::pin(async move {
            if account_id != self.account_id {
                return Ok(WipeStart::NoDevice);
            }
            let requestor = requestor.or_else(|| Some(self.requestor.clone()));
            self.inner.start_wipe(account_id, device_id, account_only, requestor, addresses).await
        })
    }

    fn cancel_wipe(&self, account_id: i64, device_id: String) -> BoxFut<'_, Result<WipeCancel, String>> {
        Box::pin(async move {
            if account_id != self.account_id {
                return Ok(WipeCancel::NoDevice);
            }
            self.inner.cancel_wipe(account_id, device_id).await
        })
    }

    fn remove(&self, account_id: i64, device_id: String) -> BoxFut<'_, Result<bool, String>> {
        Box::pin(async move {
            if account_id != self.account_id {
                return Ok(false);
            }
            self.inner.remove(account_id, device_id).await
        })
    }

    fn mailbox_log(&self, account_id: i64, device_id: String) -> BoxFut<'_, Result<Option<String>, String>> {
        Box::pin(async move {
            if account_id != self.account_id {
                return Ok(None);
            }
            self.inner.mailbox_log(account_id, device_id).await
        })
    }

    fn send_mailbox_log(&self, account_id: i64, user_name: String, device_ids: Vec<String>, addresses: Vec<String>) -> BoxFut<'_, Result<LogMailed, String>> {
        Box::pin(async move {
            if account_id != self.account_id {
                return Err("The mobile device can't be found.".to_owned());
            }
            self.inner.send_mailbox_log(account_id, user_name, device_ids, addresses).await
        })
    }
}

/// The shell environment of the caller: the device state scoped to the mailbox.
fn env_for(r: &Req, acct: &Account) -> Env {
    let config = &r.state.config;
    Env {
        hostname: config.hostname.clone(),
        domains: config.domains.clone(),
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: config.data_dir.clone(),
        devices: Some(Arc::new(OwnDevices { inner: ex_eas::EasDevices::new(config.data_dir.clone()), account_id: acct.id, requestor: acct.primary_address.clone() })),
        inbox_rules: None,
        dkim: None,
        certificates: None,
    }
}

/// Runs a shell cmdlet as the caller (the identity goes in the `-Identity:value` form, so a value that starts with `-` stays a value); the error is the text of the cmdlet's failure.
async fn run_cmdlet(r: &Req, acct: &Account, args: Vec<String>) -> Result<(), String> {
    let env = env_for(r, acct);
    // `shell::run` writes to `&mut dyn Write`, which keeps its future from being `Send`: it runs on a blocking thread.
    let (store, handle) = (r.state.store.clone(), tokio::runtime::Handle::current());
    tokio::task::spawn_blocking(move || {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        handle.block_on(ex_directory::shell::run(&store, &env, &args, &mut out, &mut err)).map_err(|e| e.0)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// `ExDateTimeConverter.ToSoapHeaderTimeZoneRelatedXsdDateTime` (UTC here); `None` is left out (`EmitDefaultValue = false`).
fn stamp(t: Option<chrono::DateTime<chrono::Utc>>) -> Option<String> {
    t.map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

fn ident(raw: &str) -> Value {
    json!({"DisplayName": raw, "RawIdentity": raw})
}

/// `GetMobileDeviceStatisticsCommand`: `Get-MobileDeviceStatistics -Mailbox <caller>` with the `ActiveSync` / `GetMailboxLog` /
/// `ShowRecoveryPassword` options, one `MobileDeviceStatistics` per partnership. The `Identity` of each is the one
/// `RemoveMobileDevice` / `ClearMobileDevice` take back.
pub(crate) async fn get_mobile_device_statistics(r: &Req, acct: &Account, req: &Value) -> Answer {
    let options = req.get("Options").filter(|o| o.is_object());
    let flag = |n: &str| options.and_then(|o| o.get(n)).and_then(Value::as_bool);
    // GetMobileDeviceStatisticsBase.eas_wanted: with no client-type switch every type is listed, else ActiveSync must be on.
    let types = ["ActiveSync", "OWAforDevices", "UniversalOutlook", "RestApi"];
    let wanted = !types.iter().any(|t| flag(t).is_some()) || flag("ActiveSync") == Some(true);
    let show_password = flag("ShowRecoveryPassword") == Some(true);
    let stats = if wanted {
        match ex_directory::shell::mobile_device_statistics(&r.state.store, &env_for(r, acct), acct.id).await {
            Ok(v) => v,
            Err(e) => return answer(Err(e.0)),
        }
    } else {
        Vec::new()
    };
    let policy_name = ex_directory::mobilepolicy::effective(&r.state.store, acct.id).await.ok().flatten().map_or_else(|| "Default".to_owned(), |p| p.name);
    let devices: Vec<Value> = stats
        .iter()
        .map(|s| {
            let d = &s.info;
            let mut m = serde_json::Map::new();
            let mut put = |k: &str, v: Value| {
                m.insert(k.to_owned(), v);
            };
            for (k, t) in [("FirstSyncTime", d.first_sync), ("LastPolicyUpdateTime", d.last_policy_update), ("LastSyncAttemptTime", d.last_sync_attempt), ("LastSuccessSync", d.last_sync_success), ("DeviceWipeSentTime", d.wipe_sent), ("DeviceWipeRequestTime", d.wipe_request), ("DeviceWipeAckTime", d.wipe_ack)] {
                if let Some(t) = stamp(t) {
                    put(k, json!(t));
                }
            }
            put("DeviceType", json!(d.device_type));
            put("DeviceId", json!(d.device_id));
            put("DeviceUserAgent", json!(d.user_agent));
            put("DeviceModel", json!(d.model));
            put("DeviceImei", json!(d.imei));
            put("DeviceFriendlyName", json!(d.friendly_name));
            put("DeviceOS", json!(d.os));
            put("DeviceOSLanguage", json!(d.os_language));
            put("DevicePhoneNumber", json!(d.phone_number));
            put("DeviceMobileOperator", json!(d.mobile_operator));
            put("ClientVersion", json!(d.client_version));
            if !d.access_state.is_empty() {
                put("DeviceAccessState", json!(d.access_state));
            }
            if !d.access_state_reason.is_empty() {
                put("DeviceAccessStateReason", json!(d.access_state_reason));
            }
            put("DeviceAccessControlRule", d.access_control_rule.as_deref().map_or(Value::Null, ident));
            put("ClientType", json!("EAS"));
            put("LastPingHeartBeat", json!(d.last_ping_heartbeat));
            // The recovery password is masked unless ShowRecoveryPassword (a device here has none).
            put("RecoveryPassword", if show_password { Value::Null } else { json!("********") });
            put("Identity", ident(&s.identity));
            put("IsRemoteWipeSupported", json!(d.remote_wipe_supported));
            put("Status", json!(s.status));
            put("StatusNote", json!(s.status_note));
            put("DevicePolicyApplied", ident(&policy_name));
            put("NumberOfFoldersSynced", json!(d.folders_synced));
            put("DevicePolicyApplicationStatus", json!(d.policy_application_status));
            Value::Object(m)
        })
        .collect();
    Answer::Json(success(VERSION, json!({"MobileDeviceStatisticsCollection": {"MobileDevices": devices}})))
}

/// The `Identity` member (`Services.Wcf.Types.Identity`, `RawIdentity` required); `None` when it is not there.
fn identity(v: &Value) -> Option<&str> {
    v.get("RawIdentity").and_then(Value::as_str)
}

fn missing(action: &str) -> Answer {
    Answer::FaultOwned(SERIALIZATION, format!("Cannot deserialize object of type {action}Request"))
}

fn answer(res: Result<(), String>) -> Answer {
    Answer::Json(match res {
        Ok(()) => success(VERSION, json!({})),
        // `OptionsActionError.CmdletError`
        Err(m) => failure(VERSION, 2, &m, false),
    })
}

/// `RemoveMobileDeviceCommand`: `Remove-MobileDevice -Identity <identity>`.
pub(crate) async fn remove_mobile_device(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(ident) = req.get("Identity").and_then(identity) else { return missing("RemoveMobileDevice") };
    answer(run_cmdlet(r, acct, vec!["Remove-MobileDevice".into(), format!("-Identity:{ident}")]).await)
}

/// `ClearMobileDeviceCommand`: `Clear-MobileDevice -Identity <identity>` with `-Cancel` / `-AccountOnly` when the options say so.
pub(crate) async fn clear_mobile_device(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(options) = req.get("Options").filter(|o| o.is_object()) else { return missing("ClearMobileDevice") };
    let Some(ident) = options.get("Identity").and_then(identity) else { return missing("ClearMobileDevice") };
    let mut args = vec!["Clear-MobileDevice".to_owned(), format!("-Identity:{ident}")];
    for switch in ["Cancel", "AccountOnly"] {
        if options.get(switch).and_then(Value::as_bool) == Some(true) {
            args.push(format!("-{switch}"));
        }
    }
    answer(run_cmdlet(r, acct, args).await)
}
