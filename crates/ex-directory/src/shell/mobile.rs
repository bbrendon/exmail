//! `Get-MobileDevice`, `Get-MobileDeviceStatistics`, `Clear-MobileDevice` and `Remove-MobileDevice`: the ActiveSync
//! partnerships of a mailbox. The device state lives in the ActiveSync crate's database, which this crate cannot reach
//! (`ex-eas` sits above it), so the server hands the shell a [`MobileDevices`] in [`super::Env`].

use super::args::Bound;
use super::common::{limit, result_size};
use super::fmt::{Cell, Obj};
use super::lookup::{self, Scope};
use super::{Ctx, Env, Error, Out};
use crate::opath::{self, Expr, Kind, Schema, Subject, Val};
use crate::snapshot::{Snapshot, Target};
use chrono::{DateTime, Local, Utc};
use ex_store::Store;
use std::future::Future;
use std::pin::Pin;

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One ActiveSync partnership as the device store knows it (`DeviceInfo` of the original).
#[derive(Debug, Clone, Default)]
pub struct MobileDeviceInfo {
    pub device_id: String,
    pub device_type: String,
    /// Stable id of the partnership (the object GUID of the original).
    pub guid: String,
    pub user_agent: Option<String>,
    pub model: Option<String>,
    pub imei: Option<String>,
    pub friendly_name: Option<String>,
    pub os: Option<String>,
    pub os_language: Option<String>,
    pub phone_number: Option<String>,
    pub mobile_operator: Option<String>,
    pub outbound_sms: bool,
    pub first_sync: Option<DateTime<Utc>>,
    pub last_policy_update: Option<DateTime<Utc>>,
    pub last_sync_attempt: Option<DateTime<Utc>>,
    pub last_sync_success: Option<DateTime<Utc>>,
    pub wipe_sent: Option<DateTime<Utc>>,
    pub wipe_request: Option<DateTime<Utc>>,
    pub wipe_ack: Option<DateTime<Utc>>,
    pub account_only_wipe_sent: Option<DateTime<Utc>>,
    pub account_only_wipe_request: Option<DateTime<Utc>>,
    pub account_only_wipe_ack: Option<DateTime<Utc>>,
    pub wipe_requestor: Option<String>,
    pub account_only_wipe_requestor: Option<String>,
    pub last_ping_heartbeat: Option<i64>,
    /// `DeviceActiveSyncVersion`, e.g. `14.1`.
    pub client_version: Option<String>,
    pub remote_wipe_supported: bool,
    /// `DevicePolicyApplicationStatus` by name (`NotApplied`, `AppliedInFull`, ...).
    pub policy_application_status: String,
    /// `DevicePolicyApplied`: name of the mobile device mailbox policy the device was last handed (empty: none yet).
    pub policy_applied: Option<String>,
    pub folders_synced: i64,
    /// `DeviceAccessState` / `DeviceAccessStateReason` / `DeviceAccessControlRule` as the last request stamped them
    /// (empty: none yet); [`resolve_access`] turns them into what the cmdlets show.
    pub access_state: String,
    pub access_state_reason: String,
    pub access_control_rule: Option<String>,
    /// The device sent its device information (`GlobalInfo.DeviceInformationReceived`).
    pub device_information_received: bool,
}

/// What `Get-MobileDeviceStatistics -GetMailboxLog` found when it sent the logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogMailed {
    /// None of the devices has a mailbox log (`MobileDeviceLogNoLogsExist`).
    NoLogs,
    /// There are logs but nothing was sent (no addresses: `MobileDeviceLogEMailFailure`).
    NotSent,
    Sent,
}

impl MobileDeviceInfo {
    /// The `Name` of the partnership object: `<DeviceType>§<DeviceId>`.
    pub fn name(&self) -> String {
        format!("{}\u{a7}{}", self.device_type, self.device_id)
    }
}

/// What `start_wipe` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WipeStart {
    Started,
    NoDevice,
    /// The other kind of wipe is pending (`ConflictOperationException`).
    Conflict,
}

/// What `cancel_wipe` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WipeCancel {
    Canceled,
    /// The wipe was already sent to the device or acknowledged by it.
    TooLate,
    NoDevice,
}

/// The device state the shell reads and changes.
pub trait MobileDevices: Send + Sync {
    /// Every partnership of the account, or of all accounts, oldest first.
    fn list(
        &self,
        account_id: Option<i64>,
    ) -> BoxFut<'_, Result<Vec<(i64, MobileDeviceInfo)>, String>>;
    fn start_wipe(
        &self,
        account_id: i64,
        device_id: String,
        account_only: bool,
        requestor: Option<String>,
        addresses: Vec<String>,
    ) -> BoxFut<'_, Result<WipeStart, String>>;
    fn cancel_wipe(
        &self,
        account_id: i64,
        device_id: String,
    ) -> BoxFut<'_, Result<WipeCancel, String>>;
    fn remove(&self, account_id: i64, device_id: String) -> BoxFut<'_, Result<bool, String>>;
    /// The mailbox log of a device as text; `None` when it has none.
    fn mailbox_log(
        &self,
        account_id: i64,
        device_id: String,
    ) -> BoxFut<'_, Result<Option<String>, String>>;
    /// Mails the logs of the devices (as `EASMailboxLog_<user>_<type>_<id>.txt` attachments) to the addresses.
    fn send_mailbox_log(
        &self,
        account_id: i64,
        user_name: String,
        device_ids: Vec<String>,
        addresses: Vec<String>,
    ) -> BoxFut<'_, Result<LogMailed, String>>;
}

fn backend<'a>(ctx: &'a Ctx<'_>) -> Result<&'a dyn MobileDevices, Error> {
    ctx.env
        .devices
        .as_deref()
        .ok_or_else(|| Error::new("The ActiveSync device store is not available in this process."))
}

fn store_err(e: String) -> Error {
    Error::new(e)
}

// ---------------------------------------------------------------------------------------------- identities

/// What an `-Identity` of a mobile device names.
struct DeviceRef {
    /// The mailbox part, when the identity has one.
    mailbox: Option<String>,
    /// `<DeviceType>§<DeviceId>` (the `Name`), when the identity ends in one.
    name: Option<String>,
    /// The identity as typed.
    raw: String,
}

const SEGMENT: &str = "ExchangeActiveSyncDevices";

// A canonical name (`domain/Users/mailbox/ExchangeActiveSyncDevices/<Type>§<Id>`),
// `mailbox\ExchangeActiveSyncDevices\<Type>§<Id>`, a bare name or the object GUID.
fn parse_ref(ident: &str) -> DeviceRef {
    let raw = ident.to_owned();
    let lower = ident.to_ascii_lowercase();
    let (mailbox, leaf) = match lower.find(&SEGMENT.to_ascii_lowercase()) {
        Some(at) if at > 0 => {
            let prefix = ident[..at].trim_end_matches(['/', '\\']);
            let mb = prefix.rsplit(['/', '\\']).next().unwrap_or(prefix);
            let rest = ident[at + SEGMENT.len()..].trim_start_matches(['/', '\\']);
            ((!mb.is_empty()).then(|| mb.to_owned()), rest.to_owned())
        }
        _ => match ident.rsplit_once('\\') {
            // `mailbox\Type§Id`
            Some((mb, leaf)) if !leaf.is_empty() && leaf.contains('\u{a7}') => {
                ((!mb.is_empty()).then(|| mb.to_owned()), leaf.to_owned())
            }
            _ => (None, ident.to_owned()),
        },
    };
    let parts: Vec<&str> = leaf.splitn(3, '\u{a7}').collect();
    let name = match parts.as_slice() {
        [t, i] => Some(format!("{t}\u{a7}{i}")),
        // `<Protocol>§<Type>§<Id>`: only the EAS devices (no protocol) are kept here
        [_, _, _] => Some(String::new()),
        _ => None,
    };
    DeviceRef { mailbox, name, raw }
}

fn is_guid(s: &str) -> bool {
    let s = s.trim().trim_matches(['{', '}']);
    s.len() == 36
        && s.split('-').map(str::len).eq([8, 4, 4, 4, 12])
        && s.chars().all(|c| c == '-' || c.is_ascii_hexdigit())
}

fn not_found(ident: &str) -> Error {
    Error::new(format!("The mobile device {ident} cannot be found."))
}

fn matches_ref(r: &DeviceRef, info: &MobileDeviceInfo, canonical: &str) -> bool {
    if r.raw.eq_ignore_ascii_case(canonical) {
        return true;
    }
    if is_guid(&r.raw)
        && r.raw
            .trim()
            .trim_matches(['{', '}'])
            .eq_ignore_ascii_case(&info.guid)
    {
        return true;
    }
    r.name
        .as_deref()
        .is_some_and(|n| n.eq_ignore_ascii_case(&info.name()))
}

fn mailbox_by_name(ctx: &Ctx<'_>, snap: &Snapshot, m: &str) -> Result<i64, Error> {
    match lookup::find_all(ctx, snap, m, Scope::Mailbox).as_slice() {
        [] => Err(Error::new(format!("Couldn't find '{m}' as a recipient."))),
        [Target::Account(id)] => Ok(*id),
        [_] => Err(Error::new(format!(
            "'{m}' does not represent a valid recipient."
        ))),
        _ => Err(Error::new(format!(
            "'{m}' doesn't represent a unique recipient."
        ))),
    }
}

/// The mailbox account a device `-Identity` belongs to (`None`: no such device).
/// The recipient scope of a mobile device is the scope of the mailbox it hangs under (`MobileDevice.Id.Parent`).
pub(super) async fn device_owner(ctx: &Ctx<'_>, snap: &Snapshot, ident: &str) -> Option<i64> {
    find_device(ctx, snap, ident).await.ok().map(|(id, _)| id)
}

/// The partnership an `-Identity` names, with its mailbox.
async fn find_device(
    ctx: &Ctx<'_>,
    snap: &Snapshot,
    ident: &str,
) -> Result<(i64, MobileDeviceInfo), Error> {
    let r = parse_ref(ident);
    let scope = match &r.mailbox {
        Some(m) => Some(mailbox_by_name(ctx, snap, m).map_err(|_| not_found(ident))?),
        None => None,
    };
    let all = backend(ctx)?.list(scope).await.map_err(store_err)?;
    let hits: Vec<(i64, MobileDeviceInfo)> = all
        .into_iter()
        .filter(|(id, d)| matches_ref(&r, d, &canonical(ctx, snap, *id, d)))
        .collect();
    match hits.len() {
        0 => Err(not_found(ident)),
        1 => hits.into_iter().next().ok_or_else(|| not_found(ident)),
        _ => Err(Error::new(format!(
            "The mobile device {ident} is not unique. Specify the mailbox, for example \"mailbox\\{SEGMENT}\\Type\u{a7}Id\"."
        ))),
    }
}

fn mailbox_identity(ctx: &Ctx<'_>, snap: &Snapshot, id: i64) -> String {
    lookup::identity_of(ctx, snap, Target::Account(id))
}

/// `domain/Users/mailbox/ExchangeActiveSyncDevices/<Type>§<Id>`
fn canonical(ctx: &Ctx<'_>, snap: &Snapshot, account: i64, d: &MobileDeviceInfo) -> String {
    format!(
        "{}/{SEGMENT}/{}",
        mailbox_identity(ctx, snap, account),
        d.name()
    )
}

// ---------------------------------------------------------------------------------------------- output

fn time(t: Option<DateTime<Utc>>, local: bool) -> Cell {
    const F: &str = "%-m/%-d/%Y %-I:%M:%S %p";
    match t {
        Some(t) if local => Cell::text(t.with_timezone(&Local).format(F).to_string()),
        Some(t) => Cell::text(t.format(F).to_string()),
        None => Cell::Empty,
    }
}

fn opt(s: &Option<String>) -> Cell {
    Cell::opt(s.as_deref())
}

// Everything but the last four characters.
fn obfuscate(s: &str) -> String {
    let c: Vec<char> = s.trim().chars().collect();
    let keep = c.len().saturating_sub(4);
    c.iter()
        .enumerate()
        .map(|(i, ch)| if i < keep { '*' } else { *ch })
        .collect()
}

fn mobile_device_obj(ctx: &Ctx<'_>, snap: &Snapshot, account: i64, d: &MobileDeviceInfo) -> Obj {
    let name = d.name();
    let identity = canonical(ctx, snap, account, d);
    let user = mailbox_identity(ctx, snap, account);
    let acct = snap
        .account(account)
        .map(|a| a.name().to_owned())
        .unwrap_or_default();
    let domain = ctx.env.default_domain();
    let dc: Vec<String> = domain.split('.').map(|l| format!("DC={l}")).collect();
    // The property order of `Get-MobileDevice | Format-List *` on the lab Exchange SE.
    Obj::new()
        .with("FriendlyName", opt(&d.friendly_name))
        .with("DeviceId", Cell::text(d.device_id.clone()))
        .with("DeviceImei", opt(&d.imei))
        .with("DeviceMobileOperator", opt(&d.mobile_operator))
        .with("DeviceOS", opt(&d.os))
        .with("DeviceOSLanguage", opt(&d.os_language))
        .with("DeviceTelephoneNumber", opt(&d.phone_number))
        .with("DeviceType", Cell::text(d.device_type.clone()))
        .with("DeviceUserAgent", opt(&d.user_agent))
        .with("DeviceModel", opt(&d.model))
        .with("FirstSyncTime", time(d.first_sync, false))
        .with("UserDisplayName", Cell::text(user))
        .with("DeviceAccessState", Cell::text(d.access_state.clone()))
        .with(
            "DeviceAccessStateReason",
            Cell::text(d.access_state_reason.clone()),
        )
        .with("DeviceAccessControlRule", opt(&d.access_control_rule))
        .with("ClientVersion", opt(&d.client_version))
        .with("ClientType", Cell::text("EAS"))
        .with("IsManaged", Cell::Bool(false))
        .with("IsCompliant", Cell::Bool(false))
        .with("IsDisabled", Cell::Bool(false))
        .with("AdminDisplayName", Cell::Empty)
        .with("ExchangeVersion", Cell::text("0.10 (14.0.100.0)"))
        .with("Name", Cell::text(name.clone()))
        .with(
            "DistinguishedName",
            Cell::text(format!(
                "CN={name},CN={SEGMENT},CN={acct},CN=Users,{}",
                dc.join(",")
            )),
        )
        .with("Identity", Cell::text(identity.clone()))
        .with("Guid", Cell::text(d.guid.clone()))
        .with(
            "ObjectCategory",
            Cell::text(format!(
                "{domain}/Configuration/Schema/ms-Exch-Active-Sync-Device"
            )),
        )
        .with(
            "ObjectClass",
            Cell::multi(["top", "msExchActiveSyncDevice"]),
        )
        .with("WhenChanged", time(d.first_sync, true))
        .with("WhenCreated", time(d.first_sync, true))
        .with("WhenChangedUTC", time(d.first_sync, false))
        .with("WhenCreatedUTC", time(d.first_sync, false))
        .with("OrganizationId", Cell::Empty)
        .with("Id", Cell::text(identity))
        .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"))
}

/// `MobileDeviceConfiguration.Status`.
fn wipe_status(d: &MobileDeviceInfo) -> &'static str {
    if d.wipe_ack.is_some() {
        "DeviceWipeSucceeded"
    } else if d.account_only_wipe_ack.is_some() {
        "AccountOnlyDeviceWipeSucceeded"
    } else if d.wipe_request.is_some() || d.wipe_sent.is_some() {
        if d.remote_wipe_supported {
            "DeviceWipePending"
        } else {
            "DeviceBlocked"
        }
    } else if d.account_only_wipe_request.is_some() || d.account_only_wipe_sent.is_some() {
        if d.remote_wipe_supported {
            "AccountOnlyDeviceWipePending"
        } else {
            "DeviceBlocked"
        }
    } else {
        "DeviceOk"
    }
}

fn status_note(status: &str) -> &'static str {
    match status {
        "DeviceWipePending" => {
            "You'll receive an email message that lets you know when the remote device wipe is complete."
        }
        "DeviceWipeSucceeded" => {
            "To sync with the server, you need to remove this partnership from the list after the wipe completes successfully. For security reasons, your device will continue wiping data if you try to synchronize again."
        }
        _ => "",
    }
}

fn statistics_obj(
    ctx: &Ctx<'_>,
    snap: &Snapshot,
    account: i64,
    d: &MobileDeviceInfo,
    show_recovery_password: bool,
    log: Option<&str>,
) -> Obj {
    let status = wipe_status(d);
    // The property order of `Get-MobileDeviceStatistics | Format-List *` on the lab Exchange SE.
    Obj::new()
        .with("FirstSyncTime", time(d.first_sync, false))
        .with("LastPolicyUpdateTime", time(d.last_policy_update, false))
        .with("LastSyncAttemptTime", time(d.last_sync_attempt, false))
        .with("LastSuccessSync", time(d.last_sync_success, false))
        .with("DeviceType", Cell::text(d.device_type.clone()))
        .with("DeviceID", Cell::text(d.device_id.clone()))
        .with(
            "DeviceUserAgent",
            Cell::text(d.user_agent.clone().unwrap_or_default()),
        )
        .with("DeviceWipeSentTime", time(d.wipe_sent, false))
        .with("DeviceWipeRequestTime", time(d.wipe_request, false))
        .with("DeviceWipeAckTime", time(d.wipe_ack, false))
        .with(
            "AccountOnlyDeviceWipeSentTime",
            time(d.account_only_wipe_sent, false),
        )
        .with(
            "AccountOnlyDeviceWipeRequestTime",
            time(d.account_only_wipe_request, false),
        )
        .with(
            "AccountOnlyDeviceWipeAckTime",
            time(d.account_only_wipe_ack, false),
        )
        .with(
            "LastPingHeartbeat",
            d.last_ping_heartbeat.map_or(Cell::Empty, Cell::Int),
        )
        // The password is masked unless -ShowRecoveryPassword (the device has none here).
        .with(
            "RecoveryPassword",
            if show_recovery_password {
                Cell::Empty
            } else {
                Cell::text("********")
            },
        )
        .with("DeviceModel", opt(&d.model))
        .with("DeviceImei", opt(&d.imei))
        .with("DeviceFriendlyName", opt(&d.friendly_name))
        .with("DeviceOS", opt(&d.os))
        .with("DeviceOSLanguage", opt(&d.os_language))
        .with(
            "DevicePhoneNumber",
            d.phone_number
                .as_deref()
                .map_or(Cell::Empty, |p| Cell::text(obfuscate(p))),
        )
        .with(
            "MailboxLogReport",
            log.map_or(Cell::Empty, |l| Cell::text(l.to_owned())),
        )
        .with("DeviceEnableOutboundSMS", Cell::Bool(d.outbound_sms))
        .with("DeviceMobileOperator", opt(&d.mobile_operator))
        .with("Identity", Cell::text(canonical(ctx, snap, account, d)))
        .with("Guid", Cell::text(d.guid.clone()))
        .with("IsRemoteWipeSupported", Cell::Bool(d.remote_wipe_supported))
        .with("Status", Cell::text(status))
        .with("StatusNote", Cell::text(status_note(status)))
        .with("DeviceAccessState", Cell::text(d.access_state.clone()))
        .with(
            "DeviceAccessStateReason",
            Cell::text(d.access_state_reason.clone()),
        )
        .with("DeviceAccessControlRule", opt(&d.access_control_rule))
        .with("DevicePolicyApplied", opt(&d.policy_applied))
        .with(
            "DevicePolicyApplicationStatus",
            Cell::text(d.policy_application_status.clone()),
        )
        .with("LastDeviceWipeRequestor", opt(&d.wipe_requestor))
        .with(
            "LastAccountOnlyDeviceWipeRequestor",
            opt(&d.account_only_wipe_requestor),
        )
        .with("ClientVersion", opt(&d.client_version))
        .with("NumberOfFoldersSynced", Cell::Int(d.folders_synced))
        .with("SyncStateUpgradeTime", Cell::Empty)
        .with("ClientType", Cell::text("EAS"))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"))
}

/// The organization settings the access state is worked out with.
struct Access {
    org: crate::activesync::OrgSettings,
    rules: Vec<crate::activesync::Rule>,
}

impl Access {
    async fn load(ctx: &Ctx<'_>) -> Result<Access, Error> {
        let st = |e: ex_store::Error| Error::new(e.to_string());
        Ok(Access {
            org: crate::activesync::load_org(ctx.store).await.map_err(st)?,
            rules: crate::activesync::load_rules(ctx.store).await.map_err(st)?,
        })
    }

    /// Fills `access_*` the way the two getters do: the state the device was stamped with stays when it is
    /// `DeviceDiscovery`, `Individual` or `Policy`; anything else is worked out again from the rules and the default level.
    fn resolve(&self, d: &mut MobileDeviceInfo) {
        use crate::activesync::{AccessReason, AccessState, DeviceFacts, evaluate_rules};
        let (state, reason) = (
            AccessState::parse(&d.access_state),
            AccessReason::parse(&d.access_state_reason),
        );
        let keep = state == AccessState::DeviceDiscovery
            || matches!(reason, AccessReason::Individual | AccessReason::Policy);
        if !keep || d.access_state.is_empty() {
            let facts = DeviceFacts {
                device_id: &d.device_id,
                device_type: &d.device_type,
                model: d.model.as_deref().unwrap_or(&d.device_type),
                os: d.os.as_deref(),
                user_agent: d.user_agent.as_deref(),
            };
            let v = evaluate_rules(&self.org, &self.rules, &facts);
            d.access_state = v.state.name().to_owned();
            d.access_state_reason = v.reason.name().to_owned();
            d.access_control_rule = v.rule;
        }
    }
}

/// The mailbox of the administrator running the command, whose address the logs and wipe records name.
/// Exchange knows it from the logged-on user (`TryGetExecutingUserId`); the command line has none, so the account is
/// named in `EXMAIL_SHELL_USER` (an address or alias of a mailbox).
fn executing_user(ctx: &Ctx<'_>, snap: &Snapshot) -> Option<String> {
    snap.account(executing_user_id(ctx, snap)?).map(|m| m.address.clone())
}

pub(super) fn executing_user_id(ctx: &Ctx<'_>, snap: &Snapshot) -> Option<i64> {
    let who = std::env::var("EXMAIL_SHELL_USER")
        .ok()
        .filter(|v| !v.trim().is_empty())?;
    match lookup::find_all(ctx, snap, who.trim(), Scope::Mailbox).as_slice() {
        [Target::Account(id)] => Some(*id),
        _ => None,
    }
}

const DEVICE_VIEW: &[&str] = &[
    "Name",
    "DeviceType",
    "DeviceId",
    "DeviceUserAgent",
    "DeviceModel",
    "FirstSyncTime",
    "UserDisplayName",
];

// ---------------------------------------------------------------------------------------------- filter

/// The filterable properties of a mobile device.
struct DeviceSchema;
const FILTER_PROPS: &[&str] = &[
    "FriendlyName",
    "DeviceId",
    "DeviceImei",
    "DeviceMobileOperator",
    "DeviceOS",
    "DeviceOSLanguage",
    "DeviceTelephoneNumber",
    "DeviceType",
    "DeviceUserAgent",
    "DeviceModel",
    "UserDisplayName",
    "DeviceAccessState",
    "DeviceAccessStateReason",
    "ClientVersion",
    "ClientType",
    "Name",
];
impl Schema for DeviceSchema {
    fn lookup(&self, name: &str) -> Option<(&'static str, Kind)> {
        let name = name.trim();
        FILTER_PROPS
            .iter()
            .find(|p| p.eq_ignore_ascii_case(name))
            .map(|p| (*p, Kind::Text))
    }
}
struct DeviceSubject<'a>(&'a Obj);
impl Subject for DeviceSubject<'_> {
    fn values(&self, prop: &str) -> Vec<Val> {
        match self.0.get(prop) {
            Some(Cell::Empty) | None => Vec::new(),
            Some(c) => vec![Val::text(c.render())],
        }
    }
}

fn device_filter(query: &str) -> Result<Option<Expr>, Error> {
    opath::parse(query, &DeviceSchema).map_err(|e| {
        Error::new(format!(
            "Cannot bind parameter 'Filter' to the target. Exception setting \"Filter\": \"{}\"",
            e.message
        ))
    })
}

/// Every partnership of the organization.
pub(crate) async fn all_devices(ctx: &Ctx<'_>) -> Result<Vec<(i64, MobileDeviceInfo)>, Error> {
    backend(ctx)?.list(None).await.map_err(store_err)
}

// ---------------------------------------------------------------------------------------------- cmdlets

/// The client-type switches: with none given every client type is listed; the only one kept here is ActiveSync.
fn eas_wanted(b: &Bound) -> bool {
    let any = ["ActiveSync", "OWAforDevices", "UniversalOutlook", "RestApi"]
        .iter()
        .any(|n| b.has(n));
    !any || b.switch("ActiveSync")
}

pub(crate) async fn get_mobile_device(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let filter = match b.str("Filter") {
        Some(q) => device_filter(q)?,
        None => None,
    };
    let mut found: Vec<(i64, MobileDeviceInfo)> = if let Some(ident) = b.str("Identity") {
        vec![find_device(ctx, &snap, ident).await?]
    } else if let Some(m) = b.str("Mailbox") {
        let id = mailbox_by_name(ctx, &snap, m)?;
        backend(ctx)?.list(Some(id)).await.map_err(store_err)?
    } else {
        backend(ctx)?.list(None).await.map_err(store_err)?
    };
    if !eas_wanted(&b) || b.switch("Monitoring") {
        found.clear();
    }
    let access = Access::load(ctx).await?;
    for (_, d) in &mut found {
        access.resolve(d);
    }
    let mut objs: Vec<(Obj, String)> = found
        .iter()
        .map(|(a, d)| (mobile_device_obj(ctx, &snap, *a, d), d.name()))
        .collect();
    if let Some(f) = &filter {
        objs.retain(|(o, _)| f.matches(&DeviceSubject(o)));
    }
    let mut objs: Vec<Obj> = objs.into_iter().map(|(o, _)| o).collect();
    if let Some(sort) = b.str("SortBy") {
        sort_objs(&mut objs, sort)?;
    }
    let objs = limit(ctx, objs, result_size(&b, 1000));
    Ok(Out::table(objs, DEVICE_VIEW))
}

fn sort_objs(objs: &mut [Obj], spec: &str) -> Result<(), Error> {
    let (prop, desc) = match spec.rsplit_once(':') {
        Some((p, d)) if d.eq_ignore_ascii_case("descending") => (p, true),
        Some((p, d)) if d.eq_ignore_ascii_case("ascending") => (p, false),
        _ => (spec, false),
    };
    let Some(canon) = FILTER_PROPS
        .iter()
        .find(|p| p.eq_ignore_ascii_case(prop.trim()) && **p != "Name" && **p != "ClientType")
    else {
        return Err(Error::new(format!(
            "The property \"{prop}\" can't be used to sort the results."
        )));
    };
    let key = |o: &Obj| {
        o.get(canon)
            .map(Cell::render)
            .unwrap_or_default()
            .to_lowercase()
    };
    objs.sort_by(|a, b| {
        if desc {
            key(b).cmp(&key(a))
        } else {
            key(a).cmp(&key(b))
        }
    });
    Ok(())
}

/// One `Get-MobileDeviceStatistics` result as the OWA `GetMobileDeviceStatistics` command reads it.
#[derive(Debug, Clone)]
pub struct MobileDeviceStats {
    /// The partnership with the access state worked out and the phone number masked.
    pub info: MobileDeviceInfo,
    /// The canonical identity (`domain/Users/mailbox/ExchangeActiveSyncDevices/<Type>\u{a7}<Id>`).
    pub identity: String,
    pub status: &'static str,
    pub status_note: &'static str,
}

/// The ActiveSync partnerships of one mailbox, as `Get-MobileDeviceStatistics -Mailbox` returns them.
pub async fn mobile_device_statistics(
    store: &Store,
    env: &Env,
    account_id: i64,
) -> Result<Vec<MobileDeviceStats>, Error> {
    let ctx = Ctx {
        store,
        env,
        warnings: Vec::new(),
        caller: None,
    };
    let snap = ctx.snapshot().await?;
    let mut found = backend(&ctx)?
        .list(Some(account_id))
        .await
        .map_err(store_err)?;
    let access = Access::load(&ctx).await?;
    let mut out = Vec::new();
    for (a, d) in &mut found {
        access.resolve(d);
        let identity = canonical(&ctx, &snap, *a, d);
        let status = wipe_status(d);
        let mut info = d.clone();
        info.phone_number = info.phone_number.as_deref().map(obfuscate);
        out.push(MobileDeviceStats {
            info,
            identity,
            status,
            status_note: status_note(status),
        });
    }
    Ok(out)
}

pub(crate) async fn get_mobile_device_statistics(
    ctx: &mut Ctx<'_>,
    b: Bound,
) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let mut found: Vec<(i64, MobileDeviceInfo)> = if let Some(ident) = b.str("Identity") {
        vec![find_device(ctx, &snap, ident).await?]
    } else {
        let id = mailbox_by_name(ctx, &snap, b.str("Mailbox").unwrap_or_default())?;
        backend(ctx)?.list(Some(id)).await.map_err(store_err)?
    };
    let access = Access::load(ctx).await?;
    for (_, d) in &mut found {
        access.resolve(d);
    }
    let get_log = b.switch("GetMailboxLog");
    // The addresses the log is mailed to: the executing
    // user, then the ones given (what does not resolve is a warning)
    let mut addresses: Vec<String> = Vec::new();
    if get_log {
        addresses.extend(executing_user(ctx, &snap));
        let given = validate_addresses(ctx, &snap, &b.list("NotificationEmailAddresses"));
        addresses.extend(given);
    }
    let show = b.switch("ShowRecoveryPassword");
    let wanted = eas_wanted(&b);
    let mut reports: Vec<Option<String>> = Vec::new();
    if get_log {
        for (a, d) in &found {
            reports.push(
                backend(ctx)?
                    .mailbox_log(*a, d.device_id.clone())
                    .await
                    .map_err(store_err)?,
            );
        }
    }
    let objs: Vec<Obj> = if wanted {
        found
            .iter()
            .enumerate()
            .map(|(i, (a, d))| {
                statistics_obj(
                    ctx,
                    &snap,
                    *a,
                    d,
                    show,
                    reports.get(i).and_then(|r| r.as_deref()),
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    // Without -GetMailboxLog a given `-GetMailboxLog:$false`
    // only warns; with it the logs are mailed, and no logs or no mail is an error.
    if !get_log {
        if b.has("GetMailboxLog") {
            ctx.warn("The Exchange ActiveSync mailbox log won't be retrieved.");
        }
    } else if wanted && !found.is_empty() {
        let mut by_account: Vec<(i64, Vec<String>)> = Vec::new();
        for (a, d) in &found {
            match by_account.iter_mut().find(|(x, _)| x == a) {
                Some((_, v)) => v.push(d.device_id.clone()),
                None => by_account.push((*a, vec![d.device_id.clone()])),
            }
        }
        let mut outcome = LogMailed::NoLogs;
        for (a, ids) in by_account {
            let user = snap
                .account(a)
                .map(|m| m.address.split('@').next().unwrap_or_default().to_owned())
                .unwrap_or_default();
            match backend(ctx)?
                .send_mailbox_log(a, user, ids, addresses.clone())
                .await
                .map_err(|e| {
                    Error::new(format!(
                        "The Exchange ActiveSync mailbox log couldn't be processed: {e}"
                    ))
                })? {
                LogMailed::Sent => outcome = LogMailed::Sent,
                LogMailed::NotSent if outcome == LogMailed::NoLogs => outcome = LogMailed::NotSent,
                _ => {}
            }
        }
        match outcome {
            LogMailed::Sent => {}
            LogMailed::NotSent => {
                return Err(Error::new(
                    "The Exchange ActiveSync Mailbox Log failed to send email.",
                ));
            }
            LogMailed::NoLogs => {
                return Err(Error::new(
                    "Logs couldn't be retrieved for your mobile device. Make sure your mobile device is synchronizing with Exchange before you start logging again and try to retrieve the logs. If the problem continues, contact your email admin.",
                ));
            }
        }
    }
    Ok(Out::list(objs))
}

/// Resolves `-NotificationEmailAddresses`; what does not resolve is a warning.
fn validate_addresses(ctx: &mut Ctx<'_>, snap: &Snapshot, given: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for a in given {
        let found = match snap.resolve(a.trim()) {
            Some(crate::Recipient::Mailbox(m)) => Some(m.address.clone()),
            Some(_) => None,
            None if !a.contains('@') => {
                match lookup::find_all(ctx, snap, a, Scope::Mailbox).as_slice() {
                    [Target::Account(id)] => snap.account(*id).map(|m| m.address.clone()),
                    _ => None,
                }
            }
            None => None,
        };
        match found {
            Some(addr) => out.push(addr),
            None => ctx.warn(format!("'{a}' isn't a valid SMTP address or alias.")),
        }
    }
    out
}

fn version_number(v: &Option<String>) -> f64 {
    v.as_deref()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .unwrap_or(0.0)
}

pub(crate) async fn clear_mobile_device(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let (account, d) = find_device(ctx, &snap, &ident).await?;
    let addresses = validate_addresses(ctx, &snap, &b.list("NotificationEmailAddresses"));
    let be = backend(ctx)?;
    if b.switch("Cancel") {
        match be
            .cancel_wipe(account, d.device_id.clone())
            .await
            .map_err(store_err)?
        {
            WipeCancel::Canceled => {}
            WipeCancel::TooLate => {
                ctx.warn(format!("The wipe can't be canceled on the device: {ident}"))
            }
            WipeCancel::NoDevice => {
                return Err(Error::new(format!("Mobile phone '{ident}' doesn't exist.")));
            }
        }
        return Ok(Out::none());
    }
    let account_only = b.switch("AccountOnly");
    if account_only && version_number(&d.client_version) < 16.1 {
        return Err(Error::new(format!(
            "EAS Version 16.1 or greator is required and the EAS version of client is {}",
            d.client_version.clone().unwrap_or_default()
        )));
    }
    // The executing user's primary SMTP address, `null` without a mailbox
    let requestor = executing_user(ctx, &snap);
    let be = backend(ctx)?;
    match be
        .start_wipe(
            account,
            d.device_id.clone(),
            account_only,
            requestor,
            addresses,
        )
        .await
        .map_err(store_err)?
    {
        WipeStart::Started => Ok(Out::none()),
        WipeStart::NoDevice => Err(Error::new(format!("Mobile phone '{ident}' doesn't exist."))),
        WipeStart::Conflict => {
            let (a, o) = if account_only {
                ("AccountOnly Wipe", "Regular Remote Wipe")
            } else {
                ("Regular Remote Wipe", "AccountOnly remote Wipe")
            };
            Err(Error::new(format!(
                "{a} is not allowed when {o} is pending."
            )))
        }
    }
}

pub(crate) async fn remove_mobile_device(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let (account, d) = match find_device(ctx, &snap, &ident).await {
        Ok(x) => x,
        // An identity that names a mailbox (a canonical name) is reported as an object that
        // wasn't found; the object lookup error is kept for the other forms.
        Err(e)
            if e.0.starts_with("The mobile device ")
                && ident.contains('/')
                && ident.contains(SEGMENT) =>
        {
            return Err(Error::new(format!(
                "{ident} wasn't found. Please make sure you've typed it correctly."
            )));
        }
        Err(e) => return Err(e),
    };
    if !backend(ctx)?
        .remove(account, d.device_id)
        .await
        .map_err(store_err)?
    {
        return Err(Error::new(format!(
            "{ident} wasn't found. Please make sure you've typed it correctly."
        )));
    }
    Ok(Out::none())
}
