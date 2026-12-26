//! `/ecp/PersonalSettings/AccountInfo.svc` (the Account page of the user options) and `/ecp/PersonalSettings/Accounts.svc` (its base
//! class, the administrator's `Accounts` service): `GetObject` answers an `Account`, the mailbox, user, statistics and CAS mailbox of the
//! logged-on user put together.
//!
//! The identity of the request names the object only for a user whose roles reach the organization: the cmdlets run in the caller's
//! runspace, so another user's identity is refused for the `Self` scope (`invoke_as`).
//! Not ported: rooms (`Get-CalendarProcessing`: `AutomaticBooking`, `ResourceDelegates`), supervision lists (`Get-SupervisionListEntry`)
//! and the administrator methods of `Accounts` (`GetList`, `SetObject`, `NewObject`, `RemoveObjects`): they are refused like a role failure.

use super::{Results, Row, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::usage::{Limit, parse_limit, size_text};
use crate::ddi::workflow::{Fault, Host, Obj};
use ex_directory::shell::Value;

pub const INFO: &str = "/ecp/personalsettings/accountinfo.svc";
pub const ACCOUNTS: &str = "/ecp/personalsettings/accounts.svc";

const GET_ORG: &str = "Get-User?Identity@R:Organization+Get-Mailbox?Identity@R:Organization";
const GET_SELF: &str = "Get-User?Identity@R:Self+Get-Mailbox?Identity@R:Self";
const STATS_ORG: &str = "MultiTenant+Mailbox+Get-MailboxStatistics?Identity@R:Organization";
const STATS_SELF: &str = "Mailbox+Get-MailboxStatistics?Identity@R:Self";
const CAS_ORG: &str = "Get-CasMailbox?Identity@R:Organization";
const CAS_SELF: &str = "Get-CasMailbox?Identity@R:Self";
/// The most resolved recipients of one member (`RecipientObjectResolver.ResolveObjects` of a user's direct reports).
pub(super) const MAX_RESOLVED: usize = 500;

pub fn is_path(path: &str) -> bool {
    path == INFO || path == ACCOUNTS
}

pub async fn call(host: &LiveHost, path: &str, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    const KNOWN: [&str; 7] = ["GetObject", "GetList", "GetObjectForList", "SetObject", "GetObjectForNew", "NewObject", "RemoveObjects"];
    let Some(m) = KNOWN.into_iter().find(|n| n.eq_ignore_ascii_case(method)) else { return Ok(None) };
    if m != "GetObject" {
        // the administrator's methods: the roles refuse an end user; for an administrator the page is not ported
        return Err(Fault::denied());
    }
    let args = parse_args(m, body)?;
    // `PrincipalPermission`: either role
    if !host.is_in_role(GET_ORG) && !host.is_in_role(GET_SELF) {
        return Err(Fault::denied());
    }
    get_object(host, path == INFO, &args).await.map(Some)
}

fn field(o: &Obj, n: &str) -> V {
    o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone()).unwrap_or(V::Null)
}

fn text(o: &Obj, n: &str) -> String {
    field(o, n).to_text()
}

fn s(v: impl Into<String>) -> V {
    V::Str(v.into())
}

fn int_of(v: &V) -> Option<i64> {
    match v {
        V::Int(n) => Some(*n),
        V::Str(t) => t.trim().parse().ok(),
        _ => None,
    }
}

/// `CountryInfo` of a `Get-User` answer: the ISO name and the display name (the cmdlet shows one of them).
fn country(v: &str) -> (String, String) {
    let t = v.trim();
    crate::webforms::countries::COUNTRIES
        .iter()
        .find(|(code, display, _)| code.eq_ignore_ascii_case(t) || display.eq_ignore_ascii_case(t))
        .map_or_else(|| (t.to_owned(), t.to_owned()), |(code, display, _)| ((*code).to_owned(), (*display).to_owned()))
}

/// `string.Format(table text, args)` for `{0}`.
fn format1(t: &str, a: &str) -> String {
    t.replace("{0}", a)
}

/// `Uri.EscapeDataString`.
fn escape_data(v: &str) -> String {
    let mut o = String::with_capacity(v.len());
    for b in v.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

/// `HttpUtility.UrlEncode`.
fn url_encode(v: &str) -> String {
    let mut o = String::with_capacity(v.len());
    for b in v.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'*' | b'(' | b')' => o.push(b as char),
            b' ' => o.push('+'),
            _ => o.push_str(&format!("%{b:02x}")),
        }
    }
    o
}

/// `CanaryExtensions.AppendDownloadCanary` (`EcpDownloadRequestGuard.AppendCanaryQuery`): nothing without a canary or when the url has one.
fn with_canary(host: &LiveHost, url: String) -> String {
    let c = host.canary();
    if c.is_empty() || url.to_ascii_lowercase().contains("msexchecpcanary=") {
        return url;
    }
    format!("{url}{}msExchEcpCanary={}", if url.contains('?') { '&' } else { '?' }, escape_data(c))
}

/// `Icons.FromEnum(RecipientTypeDetails)` (the sprite id) and `Icons.GenerateIconAltText` (the text key) of the recipient types a user can see.
fn icon(rtd: &str) -> (&'static str, &'static str) {
    match rtd {
        "UserMailbox" => ("Mailbox16", "MailboxAltText"),
        "LinkedMailbox" => ("Linked16", "LinkedAltText"),
        "SharedMailbox" => ("Linked16", "SharedAltText"),
        "LegacyMailbox" => ("Legacy16", "LegacyAltText"),
        "RoomMailbox" => ("Room16", "RoomAltText"),
        "EquipmentMailbox" => ("Equipment16", "EquipmentAltText"),
        "MailUser" => ("MailUser", ""),
        "MailUniversalDistributionGroup" | "MailUniversalSecurityGroup" | "MailNonUniversalGroup" | "DynamicDistributionGroup" => ("DistributionGroup16", ""),
        _ => ("", ""),
    }
}

fn sprite(rtd: &str) -> V {
    match crate::webforms::sprites::css_class(icon(rtd).0) {
        Some(c) => s(c),
        None => V::Null,
    }
}

/// `RecipientObjectResolverRow` (`BaseRow.Identity`, `DisplayName`, `IconAltText`, `PrimarySmtpAddress`, `RecipientTypeDetailsString`, `SpriteId`).
fn resolver_row(host: &LiveHost, o: &Obj) -> (String, V) {
    let name = text(o, "Name");
    let display = match text(o, "DisplayName") {
        d if d.is_empty() => name.clone(),
        d => d,
    };
    let guid = match text(o, "Guid") {
        g if g.is_empty() => text(o, "Identity"),
        g => g,
    };
    let rtd = text(o, "RecipientTypeDetails");
    let alt = icon(&rtd).1;
    let row = V::Obj(vec![
        ("__type".into(), s("RecipientObjectResolverRow:ECP")),
        ("Identity".into(), V::Id { raw: guid, display: name }),
        ("DisplayName".into(), s(display.clone())),
        ("IconAltText".into(), s(if alt.is_empty() { String::new() } else { host.text_in("Strings", alt).unwrap_or_default() })),
        ("PrimarySmtpAddress".into(), s(text(o, "PrimarySmtpAddress"))),
        ("RecipientTypeDetailsString".into(), s(rtd.clone())),
        ("SpriteId".into(), sprite(&rtd).clone()),
    ]);
    (display, row)
}

/// `RecipientObjectResolver.ResolveObjects`: rows ordered by display name; ids the directory does not know are dropped.
pub(super) async fn resolve(host: &LiveHost, ids: &[String]) -> Vec<V> {
    let mut rows = Vec::new();
    for id in ids.iter().take(MAX_RESOLVED) {
        if let Some(o) = host.resolve_recipient(id).await {
            rows.push(resolver_row(host, &o));
        }
    }
    rows.sort_by(|a, b| crate::ddi::expr::culture_cmp(&a.0, &b.0));
    rows.into_iter().map(|(_, r)| r).collect()
}

fn list_of(v: &V) -> Option<Vec<String>> {
    match v {
        V::List(l) => Some(l.iter().map(V::to_text).collect()),
        V::Null => None,
        V::Str(t) if t.is_empty() => None,
        other => Some(vec![other.to_text()]),
    }
}

/// The quota of `Account`: the database's when the mailbox uses the defaults, else the mailbox's.
struct Quotas {
    warning: Limit,
    actual: Limit,
}

fn quotas(mbx: &Obj, stats: &Obj) -> Quotas {
    let db = field(mbx, "UseDatabaseQuotaDefaults").as_bool().unwrap_or(false);
    let (warning, send, send_receive) = if db {
        (field(stats, "DatabaseIssueWarningQuota"), field(stats, "DatabaseProhibitSendQuota"), field(stats, "DatabaseProhibitSendReceiveQuota"))
    } else {
        (field(mbx, "IssueWarningQuota"), field(mbx, "ProhibitSendQuota"), field(mbx, "ProhibitSendReceiveQuota"))
    };
    let send = parse_limit(&send);
    Quotas { warning: parse_limit(&warning), actual: if send == Limit::Unlimited { parse_limit(&send_receive) } else { send } }
}

/// `Unlimited<ByteQuantifiedSize>.ToAppropriateUnitFormatString` (`{0:0.##}`).
fn limit_text(host: &LiveHost, l: Limit) -> String {
    match l {
        Limit::Unlimited => host.text_in("OwaOptionStrings", "Unlimited").unwrap_or_else(|| "Unlimited".to_owned()),
        Limit::Bytes(b) => size_text(b, 2, |k, v| format1(&host.text_in("OwaOptionStrings", k).unwrap_or_else(|| "{0}".to_owned()), v)),
    }
}

/// `Account.MailboxUsage` with `IsProfilePage`: percentage, state, usage text and the quota text.
fn mailbox_usage(host: &LiveHost, mbx: &Obj, stats: Option<&Obj>) -> V {
    let (pct, state, usage, extra) = match stats {
        // `Mailbox == null || Statistics == null`
        None => (0, 0, V::Null, host.text_in("OwaOptionStrings", "MailboxUsageUnavailable").unwrap_or_default()),
        Some(st) => {
            let q = quotas(mbx, st);
            let size = parse_limit(&field(st, "TotalItemSize"));
            let bytes = if let Limit::Bytes(b) = size { b } else { 0 };
            let pct = if bytes == 0 {
                0
            } else if q.actual == Limit::Unlimited {
                3
            } else if let Limit::Bytes(a) = q.actual {
                if a == 0 { 0 } else { (bytes as f64 / a as f64 * 100.0) as i64 }
            } else {
                0
            };
            // `StatisticsBarState`: Normal 0, Warning 1, Exceeded 2
            let status = field(st, "StorageLimitStatus").to_text();
            let state = if !status.is_empty() {
                let has = |n: &str| status.split(',').any(|p| p.trim().eq_ignore_ascii_case(n));
                if has("ProhibitSend") || has("MailboxDisabled") {
                    2
                } else if status.trim().eq_ignore_ascii_case("IssueWarning") {
                    1
                } else {
                    0
                }
            } else if matches!(q.actual, Limit::Bytes(a) if bytes > a) {
                2
            } else if matches!(q.warning, Limit::Bytes(w) if bytes > w) {
                1
            } else {
                0
            };
            let usage = format1(&host.text_in("OwaOptionStrings", "MailboxUsageLegacyText").unwrap_or_default(), &limit_text(host, size));
            let extra = if q.actual == Limit::Unlimited {
                host.text_in("OwaOptionStrings", "MailboxUsageUnlimitedText").unwrap_or_default()
            } else {
                let key = if state == 2 { "MailboxUsageExceededText" } else { "MailboxUsageWarningText" };
                format1(&host.text_in("OwaOptionStrings", key).unwrap_or_default(), &limit_text(host, q.actual))
            };
            (pct, state, V::Str(usage), extra)
        }
    };
    V::Obj(vec![
        ("__type".into(), s("StatisticsBarData:ECP")),
        ("AdditionalInfoText".into(), s(extra)),
        ("UsagePercentage".into(), V::Int(pct)),
        ("UsageState".into(), V::Int(state)),
        ("UsageText".into(), usage),
    ])
}

/// `EASMailboxFeatureInfo` (the visible ones: `MailboxFeatureInfo.Visible`).
fn phone_features(host: &LiveHost, cas: Option<&Obj>, guid: &str) -> Vec<V> {
    let Some(cas) = cas else { return Vec::new() };
    let enabled = field(cas, "ActiveSyncEnabled").as_bool().unwrap_or(false);
    let status = host.text_in("ClientStrings", if enabled { "EnabledDisplayText" } else { "DisabledDisplayText" }).unwrap_or_default();
    let can_change = host.is_in_role("Set-CasMailbox?Identity&ActiveSyncEnabled@W:Organization");
    // the CAS mailbox is the user object: its id is the mailbox's
    let guid = guid.to_owned();
    let edit = format!("/ecp/UsersGroups/EditMobileMailbox.aspx?id={}&DataTransferMode=Isolation", url_encode(&guid));
    // `IsReadOnly`: not changeable and not (enabled with an edit page); a read-only feature is hidden
    if !can_change && !enabled {
        return Vec::new();
    }
    let name = match text(cas, "Name") {
        n if n.is_empty() => text(cas, "Alias"),
        n => n,
    };
    vec![V::Obj(vec![
        ("__type".into(), s("EASMailboxFeatureInfo:ECP")),
        ("Identity".into(), V::Id { raw: guid, display: name }),
        ("CanChangeStatus".into(), V::Bool(can_change)),
        ("EditCommandUrl".into(), s(edit)),
        ("EnableCommandUrl".into(), V::Null),
        ("EnableWizardDialogHeight".into(), V::Null),
        ("EnableWizardDialogWidth".into(), V::Null),
        ("IconAltText".into(), V::Null),
        ("Name".into(), s(host.text_in("Strings", "EASMailboxFeatureName").unwrap_or_default())),
        ("PropertiesDialogHeight".into(), V::Int(460)),
        ("PropertiesDialogWidth".into(), V::Int(700)),
        ("SpriteId".into(), V::Null),
        ("Status".into(), s(status)),
        ("UseModalDialogForEdit".into(), V::Bool(false)),
        ("UseModalDialogForEnable".into(), V::Bool(false)),
    ])]
}

async fn get_object(host: &LiveHost, profile: bool, args: &super::Args) -> Result<String, Fault> {
    // `identity != null`; the executing user's identity otherwise (`Identity.FromExecutingUserId`)
    let given = args.get("identity").filter(|v| !v.is_null());
    let raw = match given {
        Some(i) => i.get("RawIdentity").and_then(|v| v.as_str()).unwrap_or_default().to_owned(),
        None => host.executing_user().0,
    };
    let id_param = || vec![("Identity".to_owned(), Value::Str(raw.clone()))];
    let mut r = Results::new("Account");
    let Some(mbx) = r.run(host, "Get-Mailbox", id_param()).await.and_then(|v| v.into_iter().next()) else { return Ok(r.json()) };
    let mut user: Option<Obj> = None;
    let mut stats: Option<Obj> = None;
    if let Some(u) = r.run(host, "Get-User", id_param()).await.and_then(|v| v.into_iter().next()) {
        user = Some(u);
        // the statistics are read without merging their cmdlet or their errors
        if host.is_in_role(STATS_ORG) || (profile && host.is_in_role(STATS_SELF)) {
            stats = Host::run(host, "Get-MailboxStatistics", id_param()).await.ok().and_then(|o| o.objects.into_iter().next());
        }
    }
    let mut cas: Option<Obj> = None;
    if host.is_in_role(CAS_ORG) || (given.is_none() && host.is_in_role(CAS_SELF)) {
        cas = r.run(host, "Get-CasMailbox", id_param()).await.and_then(|v| v.into_iter().next());
    }

    let display = match text(&mbx, "DisplayName") {
        d if d.is_empty() => text(&mbx, "Name"),
        d => d,
    };
    let rtd = text(&mbx, "RecipientTypeDetails");
    let is_room = matches!(rtd.as_str(), "RoomMailbox" | "TeamMailbox");
    let primary = text(&mbx, "PrimarySmtpAddress");
    // `Account` constructor: a room shows its address, other mailboxes the logon name (the Windows Live ID is a data center word)
    let (user_name_label, email, user_name, domain);
    if is_room {
        user_name_label = host.text_in("OwaOptionStrings", "RoomEmailAddressLabel").unwrap_or_default();
        email = primary.clone();
        user_name = V::Null;
        domain = V::Null;
    } else {
        user_name_label = host.text_in("OwaOptionStrings", "UserLogonNameLabel").unwrap_or_default();
        let upn = text(&mbx, "UserPrincipalName");
        email = upn.clone();
        match upn.find('@').filter(|i| *i > 0) {
            Some(i) => {
                user_name = s(&upn[..i]);
                domain = s(&upn[i + 1..]);
            }
            None => {
                user_name = V::Null;
                domain = V::Null;
            }
        }
    }
    let photo = |preview: bool| with_canary(host, format!("~/Download.aspx?Identity={primary}&handlerClass=UserPhotoDownloadHandler&preview={preview}"));

    // `OrgPerson`: the person's members are empty strings without a `Get-User` answer
    let u = user.clone().unwrap_or_default();
    let ustr = |n: &str| s(text(&u, n));
    let (country_name, country_display) = country(&text(&u, "CountryOrRegion"));
    // the secondary SMTP addresses, ordered
    let mut secondary: Vec<String> = list_of(&field(&mbx, "EmailAddresses"))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|a| a.strip_prefix("smtp:").map(str::to_owned))
        .collect();
    secondary.sort_by(|a, b| crate::ddi::expr::culture_cmp(a, b));
    let manager = match user.as_ref().map(|u| text(u, "Manager")).filter(|m| !m.is_empty()) {
        Some(m) => resolve(host, &[m]).await.into_iter().next().unwrap_or(V::Null),
        None => V::Null,
    };
    let reports = match user.as_ref().and_then(|u| list_of(&field(u, "DirectReports"))) {
        Some(ids) => V::List(resolve(host, &ids).await),
        None => V::Null,
    };
    let policy_id = |guid: Option<String>, name: String| guid.map_or(V::Null, |g| V::Id { raw: g, display: name });
    let role_policy = match text(&mbx, "RoleAssignmentPolicy") {
        n if n.is_empty() => V::Null,
        n => policy_id(host.role_assignment_policy_guid(&n).await, n),
    };
    let retention = match text(&mbx, "RetentionPolicy") {
        n if n.is_empty() => V::Null,
        n => policy_id(host.retention_policy_guid(&n).await, n),
    };
    let rtd_text = ExprHost::enum_text(host, &rtd);
    let caption = |key: &str| format1(&host.text_in("Strings", key).unwrap_or_default(), &display);
    let guid = text(&mbx, "Guid");
    let mut m: Vec<(String, V)> = vec![
        ("DisplayName".into(), s(display.clone())),
        ("LocRecipientTypeDetails".into(), s(rtd_text)),
        ("PrimarySmtpAddress".into(), s(primary.clone())),
        ("RecipientTypeDetails".into(), s(rtd.clone())),
        ("SpriteId".into(), sprite(&rtd)),
        // `MailboxRecipientRow(MailEnabledRecipient)`: the flags of the data center are not set
        ("IsKeepWindowsLiveIdAllowed".into(), V::Bool(host.is_in_role("Remove-Mailbox?KeepWindowsLiveId@W:Organization"))),
        ("IsResetPasswordAllowed".into(), V::Bool(false)),
        ("IsRoom".into(), V::Bool(is_room)),
        ("IsUserFederated".into(), V::Bool(false)),
        ("IsUserManaged".into(), V::Bool(false)),
        ("MailboxType".into(), V::Null),
        ("Type".into(), V::Null),
        ("ChangePhotoCaption".into(), s(caption("ChangePhotoCaption"))),
        ("City".into(), ustr("City")),
        ("Company".into(), ustr("Company")),
        ("CountryOrRegion".into(), s(country_name)),
        ("CountryOrRegionDisplayName".into(), if user.is_some() { s(country_display) } else { V::Null }),
        ("Department".into(), ustr("Department")),
        ("DirectReports".into(), reports),
        ("EmailAddress".into(), s(email)),
        ("EmailAddresses".into(), V::List(secondary.into_iter().map(V::Str).collect())),
        ("Fax".into(), ustr("Fax")),
        ("FirstName".into(), ustr("FirstName")),
        ("HomePhone".into(), ustr("HomePhone")),
        ("Initials".into(), ustr("Initials")),
        ("LastName".into(), ustr("LastName")),
        ("MailTip".into(), s(text(&mbx, "MailTip"))),
        ("Manager".into(), manager),
        ("MobilePhone".into(), ustr("MobilePhone")),
        ("Notes".into(), ustr("Notes")),
        ("Office".into(), ustr("Office")),
        ("Phone".into(), ustr("Phone")),
        ("PostalCode".into(), ustr("PostalCode")),
        ("PrimaryEmailAddress".into(), s(primary.clone())),
        ("ProfileCaption".into(), s(caption("ProfileCaption"))),
        ("StateOrProvince".into(), ustr("StateOrProvince")),
        ("StreetAddress".into(), ustr("StreetAddress")),
        ("Title".into(), ustr("Title")),
        // `Account`
        ("AllowedSenders".into(), V::Null),
        ("AutomaticBooking".into(), V::Null),
        ("BlockedSenders".into(), V::Null),
        ("Domain".into(), domain),
        ("MailboxPlan".into(), V::Null),
        ("MailboxUsage".into(), if profile { mailbox_usage(host, &mbx, stats.as_ref()) } else { V::Null }),
        ("PhoneAndVoiceFeatures".into(), V::List(phone_features(host, cas.as_ref(), &guid))),
        ("ResourceDelegates".into(), V::Null),
        ("RetentionPolicy".into(), retention),
        ("RoleAssignmentPolicy".into(), role_policy),
    ];
    if let Some(c) = int_of(&field(&mbx, "ResourceCapacity")) {
        m.push(("ResourceCapacity".into(), V::Int(c)));
    }
    m.extend([
        ("UserName".into(), user_name),
        ("UserNameLabel".into(), s(user_name_label)),
        ("UserPhotoPreviewUrl".into(), s(photo(true))),
        ("UserPhotoUrl".into(), s(photo(false))),
    ]);
    let row: Row = ("Account:ECP".to_owned(), V::Id { raw: guid, display }, m);
    r.output.push(row);
    Ok(r.json())
}
