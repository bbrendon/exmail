//! The code-behind of the DDI files (`PreAction` / `PostAction` methods, `{Invoke Class.Member}` outputs) and the output converters
//! (`{Resolver ..}`, `{WellKnownConverter ..}`, `{TargetType ..}`) of the Mailboxes workflows.
//!
//! A method the table does not hold keeps its activity `Unsupported` (the request answers a fault, nothing runs): the XAML names
//! the method, the code is not read from the operator's files.

use super::{Engine, Fault, Obj, Outcome, Report};
use crate::ddi::xaml::ErrorBehavior;
use crate::ddi::value::V;
use ex_directory::shell::Value;

/// `RecipientTypeDetails` flag values.
pub(super) fn rtd_number(v: &V) -> i64 {
    match v {
        V::Int(i) => *i,
        V::Null => 0,
        other => {
            let t = other.to_text();
            if let Ok(n) = t.trim().parse::<i64>() {
                return n;
            }
            match t.trim().to_ascii_lowercase().as_str() {
                "usermailbox" => 1,
                "linkedmailbox" => 2,
                "sharedmailbox" => 4,
                "legacymailbox" => 8,
                "roommailbox" => 16,
                "equipmentmailbox" => 32,
                "mailcontact" => 64,
                "mailuser" => 128,
                "mailuniversaldistributiongroup" => 256,
                "mailnonuniversalgroup" => 512,
                "mailuniversalsecuritygroup" => 1024,
                "dynamicdistributiongroup" => 2048,
                "publicfolder" => 4096,
                "remoteusermailbox" => 2_147_483_648,
                "remoteroommailbox" => 8_589_934_592,
                "remoteequipmentmailbox" => 17_179_869_184,
                "remotesharedmailbox" => 34_359_738_368,
                "teammailbox" => 137_438_953_472,
                "linkedroommailbox" => 2_199_023_255_552,
                _ => 0,
            }
        }
    }
}

/// `Guid.Empty` or nothing.
fn guid_is_empty(v: &V) -> bool {
    let t = v.to_text();
    let t = t.trim();
    t.is_empty() || t.chars().all(|c| c == '0' || c == '-')
}

const PRE: &[&str] = &["SetObjectPreAction", "SetMsgSizeRestrictionPreAction", "SetRecipientFilterPreAction", "SetMailboxPermissionPreAction", "AddToAllowList", "AddToBlockList", "NewObjectPreAction"];
const POST: &[&str] = &[
    "GetCasAndMbxServersPostAction",
    "GetServersWithVersionPostAction",
    "GetDisconnectedMailboxListPostAction",
    "GetObjectPostAction",
    "GetDefaultPolicyPostAction",
    "GetListPostAction",
    "GetRecipientPostAction",
    "GetEmailAddresses",
    "GetEmailAddressesAndSetUpnSuffix",
    "GetMailboxUpnSuffixPostAction",
    "GetCountryOrRegion",
    "GetSuggestionPostAction",
    "GetRemoteDomains",
    "MailboxUsageGetObjectPostAction",
    "MailboxFeaturePostAction",
    "GetMailboxPostAction",
    "GetRecipientMailboxType",
    "FetchHoldNames",
    "FilterEntSendAsPermission",
    "FilterFullAccessPermission",
    "SetMailboxPermissionPreAction",
    "GetListRawResultAction",
];

/// A `PreAction` / `PostAction` method this module runs.
pub fn known(name: &str) -> bool {
    // A method resolves on the service's `Class` only. The classes ported on their own have their own table.
    if let Some(table) = class_table(&super::super::xaml::current_class()) {
        return table.iter().any(|n| n.eq_ignore_ascii_case(name));
    }
    PRE.iter().chain(POST).any(|n| n.eq_ignore_ascii_case(name))
}

/// The methods of a code-behind class that exmail runs, for a service whose `Class` is ported on its own (`workflow/groups.rs`).
fn class_table(class: &str) -> Option<&'static [&'static str]> {
    match class {
        // `DistributionGroupHelper` forwards `FilterEntSendAsPermission` / `FilterCloudSendAsPermission` to `MailboxPropertiesHelper`.
        "DistributionGroupHelper" => Some(&["GetSDOPostAction", "GetRecipientPostAction", "GetObjectForNewPostAction", "NewObjectPostAction", "FilterEntSendAsPermission", "FilterCloudSendAsPermission", "GetDDGObjectPostAction", "DynamicDistributionGroupPostAction"]),
        "MailUser" => Some(super::mailuser::METHODS),
        "PublicFoldersService" | "ecp:PublicFoldersService" => Some(super::publicfolder::METHODS),
        "PublicFolderPermissionService" => Some(&["GetPublicFolderClientPermissionEntryPostAction", "GetPublicFolderListPostAction"]),
        "RetentionPolicyTagPropertiesHelper" => Some(&["GetListPostAction", "GetForSDOPostAction", "GetObjectPostAction", "SetObjectPreAction", "GetListForPickerPostAction"]),
        "RetentionPolicyPropertiesHelper" => Some(&["GetListPostAction", "GetForSDOPostAction", "WebServiceDropDownForRetention"]),
        "ServerPickerService" => Some(super::connectors::SERVER_PICKER_METHODS),
        "ServersService" => Some(super::database::SERVERS_METHODS),
        "DatabasePropertiesHelper" => Some(super::database::DATABASE_METHODS),
        "OrganizationalUnitPickerService" => Some(&["GetListPostAction"]),
        "MailboxDatabasePicker" => Some(&["GetMailboxDatabasePostAction"]),
        "VirtualDirectoryService" => Some(super::database::VDIR_METHODS),
        "MailContactCodeBehind" => Some(super::contact::METHODS),
        "OwnerPickerCodeBehinde" => Some(&["GetSecurityGroupFilterPostAction"]),
        // Ported so far: the read side (`GetObjectPostAction`) and the permission filters, which forward to `MailboxPropertiesHelper`.
        "ResourceMailbox" => Some(&["GetSDOPostAction", "SetObjectPreAction", "SetObjectPostAction", "TargetAllMDBsPostAction", "GetListPostAction", "GetObjectPostAction", "GetSuggestionPostAction", "FilterCloudSendAsPermission", "FilterEntSendAsPermission", "FilterFullAccessPermission"]),
        _ => None,
    }
}

/// A `PreAction` of a `Sequence`.
pub fn known_sequence_hook(name: &str) -> bool {
    // `If PreAction="NewObjectPreAction"` of MailUserService.xaml (`Activity.DoPreRun` runs for every activity kind).
    name.eq_ignore_ascii_case("SetADPermissionPreAction") || name.eq_ignore_ascii_case("NewObjectPreAction") || name.eq_ignore_ascii_case("TargetAllMDBsPostAction") || name.eq_ignore_ascii_case("GetArchiveStatisticsPostAction")
}

/// `{Invoke MailboxPropertiesHelper.<Static>}` of a workflow `Output` (on premises values: `EacEnvironment.IsDataCenter` is false).
/// `None` when the text is not an `Invoke` we know.
pub fn static_string(text: &str) -> Option<String> {
    let t = text.trim();
    let inner = t.strip_prefix('{')?.strip_suffix('}')?.trim();
    let member = inner.strip_prefix("Invoke")?.trim();
    Some(
        match member {
            // MailboxPropertiesHelper static constructor, `IsDataCenter` false.
            "MailboxPropertiesHelper.GetListWorkflowOutput" => "DisplayName,PrimarySmtpAddress,Identity,MailboxType,RecipientTypeDetails,IsLinkedMailbox,IsRemoteMailbox,IsSharedMailbox",
            "MailboxPropertiesHelper.NewObjectWorkflowOutputForLinkedMailbox" => {
                "DisplayName,MailboxType,PrimarySmtpAddress,Identity,RecipientTypeDetails,Name,FirstName,LastName,EmailAddressesTxt,ExchangeVersion,RecipientType,Alias,OrganizationalUnit,DatabaseTxt,ArchiveStateTxt,SharingPolicy,ActiveSyncMailboxPolicyTxt,WhenChanged,EmailAddressPolicyEnabled,IsLinkedMailbox"
            }
            "MailboxPropertiesHelper.NewSetObjectWorkflowOutput" => include_str!("newset_output.txt").trim(),
            "MailUser.NewObjectWorkflowOutput" => "Identity,RecipientTypeDetails,DisplayName,LocRecipientTypeDetails,PrimarySmtpAddress,ExternalEmailAddress,Alias,City,Company,CountryOrRegion,Department,EmailAddressesTxt,FirstName,LastName,Office,Phone,PostalCode,RecipientType,StateOrProvince,Title,WhenChanged,EmailAddressPolicyEnabled,HiddenFromAddressListsEnabled,Name,OrganizationalUnit,CustomAttribute1,CustomAttribute2,CustomAttribute3,CustomAttribute4,CustomAttribute5,CustomAttribute6,CustomAttribute7,CustomAttribute8,CustomAttribute9,CustomAttribute10,CustomAttribute11,CustomAttribute12,CustomAttribute13,CustomAttribute14,CustomAttribute15",
            "MailContactCodeBehind.NewObjectWorkflowOutput" => "Identity,RecipientTypeDetails,DisplayName,LocRecipientTypeDetails,PrimarySmtpAddress,ExternalEmailAddress,Alias,City,Company,CountryOrRegion,Department,EmailAddressesTxt,FirstName,LastName,Office,Phone,PostalCode,RecipientType,StateOrProvince,Title,WhenChanged,EmailAddressPolicyEnabled,HiddenFromAddressListsEnabled,Name,OrganizationalUnit",
            "ResourceMailbox.NewObjectWorkflowOutput" => "Identity,RecipientTypeDetails,IsRoom,DisplayNameForList,MailboxType,PrimarySmtpAddress,Alias,City,Company,CountryOrRegion,Database,Department,EmailAddressesTxt,EmailAddressPolicyEnabled,ExchangeVersion,HiddenFromAddressListsEnabled,Name,Office,OrganizationalUnit,Phone,PostalCode,RecipientType,StateOrProvince,WhenChanged,CustomAttribute1,CustomAttribute2,CustomAttribute3,CustomAttribute4,CustomAttribute5,CustomAttribute6,CustomAttribute7,CustomAttribute8,CustomAttribute9,CustomAttribute10,CustomAttribute11,CustomAttribute12,CustomAttribute13,CustomAttribute14,CustomAttribute15",
            "DistributionGroupHelper.NewObjectWorkflowOutput" => "DisplayName,PrimarySmtpAddress,RecipientTypeDetails,Identity,GroupType,Name,EmailAddressesTxt,Alias,OrganizationalUnit,WhenChanged,EmailAddressPolicyEnabled,HiddenFromAddressListsEnabled,Status",
            _ => return None,
        }
        .to_owned(),
    )
}

/// The converters of the Mailboxes workflows the engine runs.
pub fn converter_known(c: &str) -> bool {
    matches!(c.trim(), "Resolver Recipient" | "Resolver SidToRecipient" | "Resolver Server" | "Resolver RetentionPolicyTag" | "WellKnownConverter ToString" | "WellKnownConverter PasswordInput" | "TargetType ecp:EnumObject" | "TargetType ecp:EmailAddressList" | "TargetType ecp:DatabaseCopyStatus, ConvertMode=PerItemInEnumerable" | "TargetType ecp:Identity, ConvertMode=PerItemInEnumerable" | "ToStringArray Property=DisplayName")
        || super::connectors::convert_entries(c, V::Null, &|_| None).is_some()
}

/// `DatabaseCopyStatus(DatabaseCopyStatusEntry)`: the data contract of one copy. The `Can*` flags follow the status; the only
/// status this server reports is `Mounted`, for which all of them are false.
fn database_copy_status(o: &Obj) -> V {
    let field = |k: &str| o.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone()).unwrap_or(V::Null);
    let status = field("Status").to_text();
    let is = |of: &[&str]| V::Bool(of.contains(&status.as_str()));
    let length = match field("CopyQueueLength") {
        V::Null => "0".to_owned(),
        v => v.to_text(),
    };
    V::Obj(vec![
        ("__type".into(), V::Str("DatabaseCopyStatus:ECP".into())),
        ("CanActivate".into(), is(&["Healthy", "DisconnectedAndHealthy", "DisconnectedAndResynchronizing", "Initializing", "Resynchronizing"])),
        ("CanRemove".into(), is(&["Failed", "Seeding", "Suspended", "Healthy", "Initializing", "Resynchronizing", "DisconnectedAndHealthy", "FailedAndSuspended", "DisconnectedAndResynchronizing", "NonExchangeReplication", "SeedingSource", "Misconfigured"])),
        ("CanResume".into(), is(&["Suspended", "FailedAndSuspended"])),
        ("CanSuspend".into(), is(&["Failed", "Seeding", "Healthy", "Initializing", "Resynchronizing", "DisconnectedAndHealthy", "DisconnectedAndResynchronizing"])),
        ("CanUpdate".into(), is(&["Suspended", "FailedAndSuspended"])),
        ("ContentIndexStateString".into(), field("ContentIndexState")),
        ("CopyQueueLength".into(), V::Str(length)),
        ("IsActive".into(), field("ActiveCopy")),
        ("Name".into(), field("Name")),
        ("RawIdentity".into(), field("Guid")),
        ("StatusString".into(), field("Status")),
        ("SuspendComment".into(), field("SuspendComment")),
    ])
}

impl Engine<'_> {
    /// `PreAction`/`PostAction` of a cmdlet activity.
    pub(super) async fn run_hook(&mut self, name: &str) -> Result<(), Fault> {
        if let Some(r) = self.run_mobile_hook(name) {
            return r;
        }
        if let Some(r) = self.run_class_hook(name).await {
            return r;
        }
        match name.to_ascii_lowercase().as_str() {
            "getcasandmbxserverspostaction" => self.cas_and_mbx_servers(),
            // `DatabasePropertiesHelper.FilterRowsByAdminDisplayVersion` with `Server.CurrentExchangeMajorVersion`.
            "getserverswithversionpostaction" => self.rows.retain(|r| {
                let version = crate::ddi::server_fns::server_version(&r.get("AdminDisplayVersion")).ok();
                matches!(&version, Some(V::Obj(o)) if o.iter().any(|(n, v)| n == "Major" && matches!(v, V::Int(15))))
            }),
            // Only the rows of disconnected mailboxes stay, and of those not a move's (`SoftDeleted`).
            "getdisconnectedmailboxlistpostaction" => {
                self.rows.retain(|r| matches!(r.get("DisconnectReason"), V::Null) || r.get("DisconnectReason").to_text().eq_ignore_ascii_case("Disabled"));
                // The store's `MailboxId` goes to the client as `MailboxIdentity` (lab).
                for r in &mut self.rows {
                    let guid = r.get("IdentityString").to_text();
                    r.set("Identity", V::Obj([("__type", "MailboxIdentity:ECP"), ("DisplayName", &guid), ("RawIdentity", &guid)].map(|(k, v)| (k.to_owned(), V::Str(v.to_owned()))).into()));
                }
            }
            "getlistpostaction" => {
                for i in 0..self.rows.len() {
                    self.fill_type_columns(i);
                    self.mailbox_type(i);
                }
            }
            "getrecipientpostaction" => {
                if self.rows.is_empty() {
                    return Err(no_row());
                }
                self.fill_type_columns(0);
                self.mailbox_type(0);
            }
            "getemailaddresses" | "getemailaddressesandsetupnsuffix" => {
                if self.rows.is_empty() {
                    return Err(no_row());
                }
                self.email_addresses();
                if name.eq_ignore_ascii_case("GetEmailAddressesAndSetUpnSuffix") {
                    set_upn_suffix(UpnClass::Mailbox, upn_suffix_of(&self.rows[0]));
                }
            }
            "getmailboxupnsuffixpostaction" => self.append_current_upn_suffix(UpnClass::Mailbox),
            "getcountryorregion" => {
                if self.rows.is_empty() {
                    return Err(no_row());
                }
                let c = self.objects.get("User").and_then(|d| d.value.as_ref()).and_then(|o| o.iter().find(|(k, _)| k == "CountryOrRegion")).map(|(_, v)| v.to_text());
                if let Some(c) = c.filter(|c| !c.is_empty()) {
                    self.rows[0].set("CountryOrRegion", V::Str(c));
                }
            }
            "getsuggestionpostaction" => {
                // `FilterNoSmtpEmailAddresses`.
                for r in &mut self.rows {
                    if let V::List(l) = r.get("EmailAddresses") {
                        let keep: Vec<V> = l.into_iter().filter(|a| a.to_text().split_once(':').is_some_and(|(p, _)| p.eq_ignore_ascii_case("smtp"))).collect();
                        r.set("EmailAddresses", V::List(keep));
                    }
                }
            }
            // The domains of the remote domain objects that match
            // `.*\.mail\..*` (hybrid `contoso.mail.onmicrosoft.com` style routing domains), without the star domain, unique ignoring case.
            "getremotedomains" => {
                if self.rows.is_empty() {
                    return Err(no_row());
                }
                let mut domains: Vec<String> = Vec::new();
                for o in self.hook_objects.iter().take(10_000) {
                    let d = o.iter().find(|(k, _)| k == "DomainName").map(|(_, v)| v.to_text()).unwrap_or_default();
                    if d != "*" && !d.starts_with("*.") && d.contains(".mail.") && !domains.iter().any(|x| x.eq_ignore_ascii_case(&d)) {
                        domains.push(d);
                    }
                }
                self.rows[0].set("RemoteDomains", V::List(domains.into_iter().map(V::Str).collect()));
            }
            // `FFO` only: the on-premises server leaves the input alone.
            "setrecipientfilterpreaction" => {}
            "setobjectpreaction" => self.set_object_pre_action()?,
            "getarchivestatisticspostaction" => self.archive_statistics_hook()?,
            "setmsgsizerestrictionpreaction" => self.set_max_send_receive_size()?,
            "mailboxusagegetobjectpostaction" => self.mailbox_usage_post_action()?,
            "mailboxfeaturepostaction" => self.mailbox_feature_post_action()?,
            "getmailboxpostaction" => {
                if self.rows.is_empty() {
                    return Err(no_row());
                }
                if let Some(mbx) = self.objects.get("Mailbox").and_then(|d| d.value.clone()) {
                    self.get_mailbox_post_action(&mbx);
                }
            }
            "getrecipientmailboxtype" => {
                if self.rows.is_empty() {
                    return Err(no_row());
                }
                self.mailbox_type(0);
            }
            "fetchholdnames" => self.fetch_hold_names(),
            "filterentsendaspermission" => self.filter_ent_send_as_permission().await?,
            "filterfullaccesspermission" => self.filter_full_access_permission()?,
            "setmailboxpermissionpreaction" => self.set_mailbox_permission_pre_action().await?,
            "setadpermissionpreaction" => self.set_ad_permission_pre_action().await?,
            "addtoallowlist" => self.add_device_to_list("ActiveSyncAllowedDeviceIDs")?,
            "addtoblocklist" => self.add_device_to_list("ActiveSyncBlockedDeviceIDs")?,
            other => return Err(Fault::unsupported(&format!("code-behind {other}"))),
        }
        Ok(())
    }

    /// `MailboxPropertiesHelper.FillTypeColumns`.
    fn fill_type_columns(&mut self, i: usize) {
        let n = rtd_number(&self.rows[i].get("RecipientTypeDetails"));
        self.rows[i].set("IsRemoteMailbox", V::Bool(matches!(n, 17_179_869_184 | 8_589_934_592 | 2_147_483_648 | 34_359_738_368)));
        self.rows[i].set("IsSharedMailbox", V::Bool(n == 4));
        self.rows[i].set("IsLinkedMailbox", V::Bool(n == 2));
    }

    /// `TranslateMailboxTypeForListview` (not federated: `AuthenticationType` is a data center column).
    pub(super) fn mailbox_type(&mut self, i: usize) {
        let n = rtd_number(&self.rows[i].get("RecipientTypeDetails"));
        let key = match n {
            1 => "UserMailboxText",
            2 => "LinkedMailboxText",
            4 => "SharedMailboxText",
            8 => "LegacyMailboxText",
            16 => "RoomMailboxText",
            32 => "EquipmentMailboxText",
            2_147_483_648 => "RemoteUserMailboxText",
            8_589_934_592 => "RemoteRoomMailboxText",
            17_179_869_184 => "RemoteEquipmentMailboxText",
            34_359_738_368 => "RemoteSharedMailboxText",
            137_438_953_472 => "TeamMailboxText",
            2_199_023_255_552 => "LinkedRoomMailboxText",
            _ => "",
        };
        let mut text = if key.is_empty() { String::new() } else { self.host.string(key).unwrap_or_default() };
        if !guid_is_empty(&self.rows[i].get("ArchiveGuid"))
            && let Some(f) = self.host.string("ArchiveText")
        {
            text = f.replace("{0}", &text);
        }
        self.rows[i].set("MailboxType", V::Str(text));
    }

    /// `MailboxPropertiesHelper.FetchHoldNames`: the names of the mailbox searches whose `InPlaceHoldIdentity` is one of the mailbox's
    /// `InPlaceHolds` (the objects of the `Get-MailboxSearch` call, `hook_objects`).
    fn fetch_hold_names(&mut self) {
        if self.rows.is_empty() {
            return;
        }
        let holds: Vec<String> = match self.rows[0].get("InPlaceHolds") {
            V::List(l) => l.iter().map(V::to_text).collect(),
            V::Null => Vec::new(),
            v => vec![v.to_text()].into_iter().filter(|t| !t.is_empty()).collect(),
        };
        let mut by_id: Vec<(String, String)> = Vec::new();
        if !holds.is_empty() {
            for o in self.hook_objects.iter().take(10_000) {
                let get = |k: &str| o.iter().find(|(n, _)| n == k).map(|(_, v)| v.to_text()).unwrap_or_default();
                let (id, name) = (get("InPlaceHoldIdentity"), get("Name"));
                if !id.is_empty() && !by_id.iter().any(|(i, _)| *i == id) {
                    by_id.push((id, name));
                }
            }
        }
        let names: Vec<V> = holds.iter().filter_map(|h| by_id.iter().find(|(i, _)| i == h).map(|(_, n)| V::Str(n.clone()))).collect();
        self.rows[0].set("InPlaceHoldNames", V::List(names));
    }

    /// `GetEmailAddresses`: `EmailAddresses` from `SimpleEmailAddresses` (`EmailAddressList.FromProxyAddressCollection`), `IsInactiveMailbox`,
    /// `MailboxCanSetABP` (`UpdateCanSetABP`: not a legacy mailbox of Exchange 2010 or later).
    pub(super) fn email_addresses(&mut self) {
        let mbx = self.objects.get("Mailbox").and_then(|d| d.value.clone());
        if let Some(o) = &mbx
            && let Some((_, v)) = o.iter().find(|(k, _)| k == "IsInactiveMailbox")
        {
            self.rows[0].set("IsInactiveMailbox", v.clone());
        }
        if let V::List(l) = self.rows[0].get("SimpleEmailAddresses") {
            let items = email_address_items(&l);
            self.rows[0].set("EmailAddresses", V::List(items));
        }
        if let Some(o) = &mbx {
            let n = o.iter().find(|(k, _)| k == "RecipientTypeDetails").map(|(_, v)| rtd_number(v)).unwrap_or(0);
            self.rows[0].set("MailboxCanSetABP", V::Bool(n != 8));
        }
    }

    pub(super) fn set_max_send_receive_size(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(Fault::Exception { ty: "System.IndexOutOfRangeException", message: "There is no row at position 0.".into(), cause: None });
        }
        for col in ["MaxSendSize", "MaxReceiveSize"] {
            let mut val = V::Str("Unlimited".to_owned());
            let v = self.rows[0].get(col);
            if v != V::Null {
                let t = v.to_text();
                if !t.trim().eq_ignore_ascii_case("unlimited") {
                    let n: u64 = t.trim().parse().map_err(|_| Fault::Exception { ty: "System.FormatException", message: format!("The value '{t}' of '{col}' is not valid."), cause: None })?;
                    val = V::Str(format!("{n}KB"));
                }
                if !self.modified.iter().any(|x| x.eq_ignore_ascii_case(col)) {
                    self.modified.push(col.to_owned());
                }
            }
            self.input.set(col, val.clone());
            self.rows[0].set(col, val);
        }
        Ok(())
    }

    /// `SetObjectPreAction`: the text the client sends becomes the typed value the cmdlet parameter takes, and the converted
    /// columns count as modified.
    fn set_object_pre_action(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(no_row());
        }
        let unlimited = || V::Str("Unlimited".to_owned());
        let add = |m: &mut Vec<String>, c: &str| {
            if !m.iter().any(|x| x.eq_ignore_ascii_case(c)) {
                m.push(c.to_owned());
            }
        };
        let bad = |col: &str, t: &str| Fault::Exception { ty: "System.FormatException", message: format!("The value '{t}' of '{col}' is not valid."), cause: None };
        let cell = |e: &Engine, c: &str| e.rows[0].get(c);
        // LitigationHoldDuration
        let mut dur = unlimited();
        let v = cell(self, "LitigationHoldDuration");
        if v != V::Null {
            let t = v.to_text();
            if t != "unlimited" && !t.trim().is_empty() {
                let days: i64 = t.trim().parse().map_err(|_| bad("LitigationHoldDuration", &t))?;
                dur = V::Str(format!("{days}.00:00:00"));
                add(&mut self.modified, "LitigationHoldDuration");
            }
        }
        self.input.set("LitigationHoldDuration", dur.clone());
        self.rows[0].set("LitigationHoldDuration", dur);
        // RecipientLimits
        let mut lim = unlimited();
        let v = cell(self, "RecipientLimits");
        if v != V::Null {
            let t = v.to_text();
            if t != "unlimited" {
                let n: i64 = t.trim().parse().map_err(|_| bad("RecipientLimits", &t))?;
                lim = V::Int(n);
                add(&mut self.modified, "RecipientLimits");
            }
        }
        self.input.set("RecipientLimits", lim.clone());
        self.rows[0].set("RecipientLimits", lim);
        self.set_max_send_receive_size()?;
        // SetRetentionPolicy: an empty text clears the policy.
        if let V::Str(s) = cell(self, "RetentionPolicy")
            && s.is_empty()
        {
            self.input.set("RetentionPolicy", V::Null);
            self.rows[0].set("RetentionPolicy", V::Null);
        }
        // SaveQuotaProperty.
        for col in ["IssueWarningQuota", "ProhibitSendQuota", "ProhibitSendReceiveQuota"] {
            let v = cell(self, col);
            if v != V::Null {
                let t = v.to_text();
                let val = if t.trim().eq_ignore_ascii_case("unlimited") { unlimited() } else { V::Str(t.trim().to_owned()) };
                self.input.set(col, val.clone());
                self.rows[0].set(col, val);
                add(&mut self.modified, col);
            }
        }
        let v = cell(self, "RetainDeletedItemsFor");
        if v != V::Null {
            let t = v.to_text();
            let days: i64 = t.trim().parse().map_err(|_| bad("RetainDeletedItemsFor", &t))?;
            let val = V::Str(format!("{days}.00:00:00"));
            self.input.set("RetainDeletedItemsFor", val.clone());
            self.rows[0].set("RetainDeletedItemsFor", val);
            add(&mut self.modified, "RetainDeletedItemsFor");
        }
        Ok(())
    }

    /// `DDIResolver.Convert` and the other output converters of a variable, for the cell about to be sent to the client.
    pub(super) async fn convert_output(&self, conv: &str, v: V) -> Result<V, Fault> {
        match conv.trim() {
            "Resolver Recipient" => self.resolve_recipients(v).await,
            "Resolver SidToRecipient" => self.resolve_principals(v).await,
            "Resolver Server" => self.resolve_servers(v).await,
            "Resolver RetentionPolicyTag" => self.resolve_retention_tags(v).await,
            "WellKnownConverter ToString" => Ok(match v {
                V::Null => V::Str(String::new()),
                V::List(l) => V::Str(l.iter().map(V::to_text).collect::<Vec<_>>().join(",")),
                other => V::Str(other.to_text()),
            }),
            "TargetType ecp:EnumObject" => Ok(match v {
                V::Null => V::Null,
                other => {
                    let value = other.to_text();
                    V::Obj(vec![
                        ("__type".into(), V::Str("EnumObject:ECP".into())),
                        ("Description".into(), V::Str(self.host.enum_text(&value))),
                        ("Value".into(), V::Str(value)),
                    ])
                }
            }),
            "TargetType ecp:EmailAddressList" => Ok(match v {
                V::Null => V::List(Vec::new()),
                V::List(l) => V::List(email_address_items(&l)),
                other => V::List(email_address_items(&[other])),
            }),
            "TargetType ecp:Identity, ConvertMode=PerItemInEnumerable" => Ok(match v {
                V::Null => V::Null,
                V::List(l) => V::List(l.into_iter().map(|i| match i {
                    id @ V::Id { .. } => id,
                    v => V::Id { raw: v.to_text(), display: v.to_text() },
                }).collect()),
                other => other,
            }),
            // `UMLanguages` of `Servers.xaml`: filled by `Get-UMService` only, which there is none of; null stays null.
            "ToStringArray Property=DisplayName" if v == V::Null => Ok(V::Null),
            "TargetType ecp:DatabaseCopyStatus, ConvertMode=PerItemInEnumerable" => Ok(match v {
                V::Null => V::Null,
                V::List(l) => V::List(l.iter().map(|c| if let V::Obj(o) = c { database_copy_status(o) } else { c.clone() }).collect()),
                other => other,
            }),
            "TargetType ecp:MobileDeviceInfo,ConvertMode=PerItemInEnumerable" => Ok(match v {
                V::Null => V::Null,
                V::List(l) => {
                    let na = self.host.string("NotAvailable").unwrap_or_else(|| "Not Available".to_owned());
                    V::List(l.iter().map(|d| if let V::Obj(o) = d { mobile_device_info(o, &|t| self.host.enum_text(t), &na) } else { d.clone() }).collect())
                }
                other => other,
            }),
            other => match super::connectors::convert_entries(other, v, &|n| self.host.string(n)) {
                Some(v) => Ok(v),
                None => Err(Fault::unsupported(&format!("converter {other}"))),
            },
        }
    }

    /// `RecipientObjectResolver.ResolveObjects`: each id becomes a `RecipientObjectResolverRow`, ordered by display name; the ids the
    /// directory does not know are dropped.
    pub(super) async fn resolve_recipients_public(&self, v: V) -> Result<V, Fault> {
        self.resolve_recipients(v).await
    }

    async fn resolve_recipients(&self, v: V) -> Result<V, Fault> {
        let (ids, single) = match v {
            V::Null => return Ok(V::Null),
            V::List(l) => (l, false),
            V::Id { raw, display } => (vec![V::Id { raw, display }], true),
            V::Str(s) if s.is_empty() => return Ok(V::Null),
            other => (vec![other], true),
        };
        if ids.len() > MAX_RESOLVED {
            return Err(Fault::Exception { ty: "System.InvalidOperationException", message: "Too many objects to resolve.".into(), cause: None });
        }
        let mut rows: Vec<(String, V)> = Vec::new();
        for id in ids {
            let raw = match &id {
                V::Id { raw, .. } => raw.clone(),
                other => other.to_text(),
            };
            if raw.is_empty() {
                continue;
            }
            let Ok(out) = self.host.run("Get-Recipient", vec![("Identity".to_owned(), Value::Str(raw.clone()))]).await else { continue };
            let Some(o) = out.objects.first() else { continue };
            rows.push(recipient_row(o));
        }
        rows.sort_by(|a, b| crate::ddi::expr::culture_cmp(&a.0, &b.0));
        let rows: Vec<V> = rows.into_iter().map(|(_, r)| r).collect();
        if single {
            return Ok(rows.into_iter().next().unwrap_or(V::Null));
        }
        Ok(V::List(rows))
    }
}

/// Each address becomes an `EmailAddressItem` (members in the data contract's order).
pub(super) fn email_address_items(l: &[V]) -> Vec<V> {
    l.iter()
        .map(|a| {
            let t = a.to_text();
            let (prefix, addr) = t.split_once(':').unwrap_or(("SMTP", t.as_str()));
            V::Obj(vec![
                ("__type".into(), V::Str("EmailAddressItem:ECP".into())),
                ("AddressString".into(), V::Str(addr.to_owned())),
                ("Identity".into(), V::Str(format!("{prefix}:{addr}"))),
                ("Prefix".into(), V::Str(prefix.to_owned())),
            ])
        })
        .collect()
}

/// `MobileDeviceInfo(MobileDeviceConfiguration)`: members in the data contract's alphabetical order. `enum_text` is
/// `LocalizedDescriptionAttribute.FromEnum`, `not_available` is `Strings.NotAvailable`.
fn mobile_device_info(o: &Obj, enum_text: &dyn Fn(&str) -> String, not_available: &str) -> V {
    let get = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone()).unwrap_or(V::Null);
    // `(int)Status == 0`: `DeviceStatus.DeviceOk`.
    let status = get("Status").to_text();
    let ok = status.is_empty() || status.eq_ignore_ascii_case("DeviceOk");
    let phone = get("DevicePhoneNumber").to_text();
    let phone = if phone.is_empty() { not_available.to_owned() } else { format!("<span dir=\"ltr\">{}</span>", html_encode(&phone)) };
    let guid = get("Guid").to_text();
    let ident = get("Identity").to_text();
    let id = V::Id { raw: if guid.is_empty() { ident.clone() } else { guid }, display: ident.rsplit('/').next().unwrap_or_default().to_owned() };
    // `double.TryParse(ClientVersion, NumberStyles.Float, InvariantCulture)`: 0 when it is not a number.
    let version = match get("ClientVersion").to_text().trim().parse::<f64>() {
        Ok(f) if f.fract() == 0.0 => V::Int(f as i64),
        Ok(f) => V::Str(f.to_string()),
        Err(_) => V::Int(0),
    };
    V::Obj(vec![
        ("__type".into(), V::Str("MobileDeviceInfo:ECP".into())),
        ("ClientType".into(), V::Str(get("ClientType").to_text())),
        ("ClientVersion".into(), version),
        ("DeviceAccessState".into(), V::Str(enum_text(&if ok { get("DeviceAccessState").to_text() } else { status }))),
        ("DeviceModel".into(), get("DeviceModel")),
        ("DevicePhoneNumber_LtrSpan".into(), V::Str(phone)),
        ("DeviceStatusIsOK".into(), V::Bool(ok)),
        ("DeviceType".into(), get("DeviceType")),
        ("Identity".into(), id),
        ("IsRemoteWipeSupported".into(), V::Bool(get("IsRemoteWipeSupported").as_bool().unwrap_or(false))),
        ("PendingCommand".into(), V::Null),
    ])
}

/// `HttpUtility.HtmlEncode`.
fn html_encode(t: &str) -> String {
    t.chars()
        .map(|c| match c {
            '<' => "&lt;".to_owned(),
            '>' => "&gt;".to_owned(),
            '&' => "&amp;".to_owned(),
            '"' => "&quot;".to_owned(),
            '\'' => "&#39;".to_owned(),
            c => c.to_string(),
        })
        .collect()
}

/// The most recipients a resolver converts for one cell.
const MAX_RESOLVED: usize = 1000;

pub(super) fn no_row() -> Fault {
    Fault::Exception { ty: "System.IndexOutOfRangeException", message: "There is no row at position 0.".into(), cause: None }
}

/// `RecipientObjectResolverRow` as `DataContractJsonSerializer` writes it: `Identity` (`BaseRow`), `DisplayName`, then its own members.
fn recipient_row(o: &Obj) -> (String, V) {
    let get = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone()).unwrap_or(V::Null);
    let name = get("Name").to_text();
    let display = match get("DisplayName").to_text() {
        d if d.is_empty() => name.clone(),
        d => d,
    };
    let guid = match get("Guid").to_text() {
        g if g.is_empty() => get("Identity").to_text(),
        g => g,
    };
    let rtd = get("RecipientTypeDetails");
    let n = rtd_number(&rtd);
    let sprite = match n {
        1 => "Mailbox16",
        2 | 4 => "Linked16",
        8 => "Legacy16",
        16 => "Room16",
        32 => "Equipment16",
        128 => "MailUser",
        256 | 512 | 1024 => "DistributionGroup16",
        _ => "",
    };
    let alt = match n {
        1 => "MailboxAltText",
        4 => "SharedAltText",
        2 => "LinkedAltText",
        8 => "LegacyAltText",
        16 => "RoomAltText",
        32 => "EquipmentAltText",
        _ => "",
    };
    let _ = alt;
    let row = V::Obj(vec![
        ("__type".into(), V::Str("RecipientObjectResolverRow:ECP".into())),
        ("Identity".into(), V::Id { raw: guid, display: name }),
        ("DisplayName".into(), V::Str(display.clone())),
        ("IconAltText".into(), V::Str(String::new())),
        ("PrimarySmtpAddress".into(), V::Str(get("PrimarySmtpAddress").to_text())),
        ("RecipientTypeDetailsString".into(), V::Str(rtd.to_text())),
        ("SpriteId".into(), V::Str(crate::webforms::sprites::css_class(sprite).unwrap_or_default())),
    ]);
    (display, row)
}

impl Engine<'_> {
    /// `BackLinkResolver.Run`: `IsToExecuteCmdlet` needs the identity to be a directory object id; the filter names the object's
    /// identity; the identities of the answers go to the output variable. A server that cannot filter on the link property
    /// (exmail's recipient filter has no `Members`) leaves the list empty and says so as a warning.
    pub(super) async fn run_back_link(&mut self, command: &str, link: &str, output: &str, identity_variable: &str, eb: ErrorBehavior) -> Result<Option<Outcome>, Fault> {
        if self.rows.len() != 1 {
            return Err(Fault::Exception { ty: "System.InvalidOperationException", message: "Operation is not valid due to the current state of the object.".into(), cause: None });
        }
        let V::Id { raw, .. } = self.rows[0].get(identity_variable) else { return Ok(None) };
        let filter = format!("{link} -eq '{}'", raw.replace('\'', "''"));
        if !self.host.is_in_role(&format!("{command}?Filter")) {
            return Err(Fault::denied());
        }
        let mut report = Report { cmdlets: vec![command.to_owned()], ..Default::default() };
        let mut error = false;
        match self.host.run(command, vec![("Filter".to_owned(), Value::Str(filter))]).await {
            Ok(out) => {
                let ids: Vec<V> = out
                    .objects
                    .iter()
                    .filter_map(|o| o.iter().find(|(k, _)| k.eq_ignore_ascii_case("Identity")).map(|(_, v)| v.clone()))
                    .map(|v| V::Id { raw: v.to_text(), display: String::new() })
                    .collect();
                self.rows[0].set(output, V::List(ids));
            }
            Err(f) => {
                report.errors.push(super::error_record(&f, command));
                error = true;
            }
        }
        match eb {
            ErrorBehavior::SilentlyContinue => report.errors.clear(),
            ErrorBehavior::ErrorAsWarning if !report.errors.is_empty() => {
                let msgs: Vec<String> = report.errors.drain(..).map(|e| e.message).collect();
                report.warnings.extend(msgs);
            }
            _ => {}
        }
        Ok(Some(Outcome { error, reports: vec![report] }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mobile_device_row_has_the_data_contract_members_in_order() {
        let dev: Obj = vec![
            ("Identity".into(), V::str("example.test/Users/Bob/ExchangeActiveSyncDevices/iPhone-ABC")),
            ("Guid".into(), V::str("11111111-2222-3333-4444-555555555555")),
            ("DeviceType".into(), V::str("iPhone")),
            ("DeviceModel".into(), V::str("iPhone14")),
            ("DevicePhoneNumber".into(), V::str("<1>")),
            ("Status".into(), V::str("DeviceOk")),
            ("DeviceAccessState".into(), V::str("Allowed")),
            ("ClientVersion".into(), V::str("16.1")),
            ("ClientType".into(), V::str("EAS")),
            ("IsRemoteWipeSupported".into(), V::Bool(true)),
        ];
        let mut j = String::new();
        crate::ddi::value::write_json(&mut j, &mobile_device_info(&dev, &|t| format!("<{t}>"), "n/a"));
        assert_eq!(
            j,
            "{\"__type\":\"MobileDeviceInfo:ECP\",\"ClientType\":\"EAS\",\"ClientVersion\":\"16.1\",\"DeviceAccessState\":\"<Allowed>\",\"DeviceModel\":\"iPhone14\",\"DevicePhoneNumber_LtrSpan\":\"<span dir=\\\"ltr\\\">&lt;1&gt;<\\/span>\",\"DeviceStatusIsOK\":true,\"DeviceType\":\"iPhone\",\"Identity\":{\"__type\":\"Identity:ECP\",\"DisplayName\":\"iPhone-ABC\",\"RawIdentity\":\"11111111-2222-3333-4444-555555555555\"},\"IsRemoteWipeSupported\":true,\"PendingCommand\":null}"
        );
        // A wiped device shows its status instead of the access state; no phone number is "Not Available".
        let wiped: Obj = vec![("Status".into(), V::str("DeviceWipePending")), ("DeviceAccessState".into(), V::str("Allowed"))];
        let V::Obj(o) = mobile_device_info(&wiped, &|t| t.to_owned(), "n/a") else { panic!() };
        assert_eq!(o.iter().find(|(k, _)| k == "DeviceAccessState").unwrap().1, V::str("DeviceWipePending"));
        assert_eq!(o.iter().find(|(k, _)| k == "DevicePhoneNumber_LtrSpan").unwrap().1, V::str("n/a"));
        assert_eq!(o.iter().find(|(k, _)| k == "DeviceStatusIsOK").unwrap().1, V::Bool(false));
    }

    #[test]
    fn recipient_type_details_by_name_and_number() {
        assert_eq!(rtd_number(&V::Str("UserMailbox".into())), 1);
        assert_eq!(rtd_number(&V::Str("sharedmailbox".into())), 4);
        assert_eq!(rtd_number(&V::Int(2_147_483_648)), 2_147_483_648);
        assert_eq!(rtd_number(&V::Str("NoSuchType".into())), 0);
        assert_eq!(rtd_number(&V::Null), 0);
    }

    #[test]
    fn archive_guid_empty_forms() {
        assert!(guid_is_empty(&V::Null));
        assert!(guid_is_empty(&V::Str("00000000-0000-0000-0000-000000000000".into())));
        assert!(!guid_is_empty(&V::Str("d920935c-6ba0-4dad-b144-cbbf6cabd8e2".into())));
    }

    #[test]
    fn invoke_outputs_and_known_hooks() {
        assert!(static_string("{Invoke MailboxPropertiesHelper.GetListWorkflowOutput}").unwrap().starts_with("DisplayName,PrimarySmtpAddress,Identity,MailboxType"));
        assert!(static_string("{Invoke MailboxPropertiesHelper.NewSetObjectWorkflowOutput}").unwrap().contains("ActiveSyncMailboxPolicyTxt"));
        assert_eq!(static_string("{Invoke Other.Thing}"), None);
        assert_eq!(static_string("Identity,Name"), None);
        assert!(known("GetListPostAction") && known("setobjectpreaction"));
        assert!(known("FilterFullAccessPermission") && known("MailboxUsageGetObjectPostAction") && !known("FilterCloudSendAsPermission") && !known("DeleteEverything"));
        assert!(converter_known("Resolver Recipient") && converter_known("Resolver SidToRecipient") && converter_known("Resolver Server"));
    }

    #[test]
    fn a_recipient_row_has_the_resolver_members_in_order() {
        let o: Obj = vec![
            ("Name".into(), V::Str("grp".into())),
            ("DisplayName".into(), V::Str("A Group".into())),
            ("Guid".into(), V::Str("11111111-2222-3333-4444-555555555555".into())),
            ("PrimarySmtpAddress".into(), V::Str("grp@example.test".into())),
            ("RecipientTypeDetails".into(), V::Str("MailUniversalDistributionGroup".into())),
        ];
        let (display, V::Obj(row)) = recipient_row(&o) else { panic!() };
        assert_eq!(display, "A Group");
        let names: Vec<&str> = row.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["__type", "Identity", "DisplayName", "IconAltText", "PrimarySmtpAddress", "RecipientTypeDetailsString", "SpriteId"]);
    }
}

/// The three `currUpnSuffix` static fields of the code-behind classes (`MailboxPropertiesHelper`, `MailUser`, `RemoteMailboxPropertiesHelper`):
/// each class remembers the suffix of the last object it read, process wide, and its `Get...UpnSuffixPostAction` adds it to the list.
#[derive(Clone, Copy)]
pub(super) enum UpnClass {
    Mailbox,
    MailUser,
}

static CURRENT_UPN_SUFFIX: std::sync::Mutex<[Option<String>; 2]> = std::sync::Mutex::new([None, None]);

pub(super) fn set_upn_suffix(class: UpnClass, suffix: Option<String>) {
    if let Ok(mut g) = CURRENT_UPN_SUFFIX.lock() {
        g[class as usize] = suffix;
    }
}

/// What follows the last `@` of `UserPrincipalName` (null when nothing follows it).
pub(super) fn upn_suffix_of(row: &crate::ddi::value::Row) -> Option<String> {
    let v = row.get("UserPrincipalName");
    if v.is_empty_value() {
        return None;
    }
    let text = v.to_text();
    let at = text.rfind('@')?;
    (at + 1 < text.len()).then(|| text[at + 1..].to_owned())
}

impl Engine<'_> {
    /// The suffix of the object being edited is the first row of the
    /// suffix list unless the list has it already.
    pub(super) fn append_current_upn_suffix(&mut self, class: UpnClass) {
        let Some(cur) = CURRENT_UPN_SUFFIX.lock().ok().and_then(|g| g[class as usize].clone()) else { return };
        if self.rows.iter().any(|r| r.get("UPNDomainName").to_text() == cur) {
            return;
        }
        let mut row = self.new_row();
        row.set("UPNDomainName", V::Str(cur));
        self.rows.insert(0, row);
    }
}
