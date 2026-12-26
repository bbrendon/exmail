//! Code behind of the group, contact and resource schemas (`DistributionGroupHelper`, `MailboxPropertiesHelper` variants for
//! `ResourceMailboxService`/`SharedMailboxService`/`MailUserService`). Dispatched by the service's `Class` (`Service.class`):
//! `PostAction="GetRecipientPostAction"` is a different method on each helper class.

use super::super::value::V;
use super::{Engine, Fault, Obj};
use ex_directory::shell::Value;

impl Engine<'_> {
    /// Hooks of a service whose `Class` has its own methods; `None` when the class is not one of them (the common hooks then apply).
    pub(super) async fn run_class_hook(&mut self, name: &str) -> Option<Result<(), Fault>> {
        if self.svc.class == "MobileDeviceMailboxPolicyService" {
            return self.run_mobile_policy_hook(name);
        }
        if self.svc.class == "ServersService" {
            return self.run_server_hook(name);
        }
        if self.svc.class == "DatabasePropertiesHelper" {
            return self.run_database_hook(name);
        }
        if self.svc.class == "VirtualDirectoryService" {
            return self.run_vdir_hook(name);
        }
        if self.svc.class == "ServerPickerService" {
            return self.server_picker_hook(name);
        }
        if matches!(self.svc.class.as_str(), "RetentionPolicyTagPropertiesHelper" | "RetentionPolicyPropertiesHelper") {
            return self.run_retention_hook(name);
        }
        match (self.svc.class.as_str(), name.to_ascii_lowercase().as_str()) {
            ("OrganizationalUnitPickerService", "getlistpostaction") => Some(self.organizational_unit_tree().await),
            ("MailboxDatabasePicker", "getmailboxdatabasepostaction") => Some(self.database_picker_post_action()),
            ("PasswordSettingHelper", "getobjectpostaction") => Some(self.password_get_object_post_action()),
            ("PublicFolderPermissionService", "getpublicfolderclientpermissionentrypostaction") => Some(self.public_folder_permission_entries().await),
            ("PublicFolderPermissionService", "getpublicfolderlistpostaction") => Some(self.public_folder_permission_targets()),
            ("MailUser", "getobjectpostaction") => Some(self.mail_user_get_object_post_action()),
            ("PublicFoldersService" | "ecp:PublicFoldersService", "getlistpreaction") => Some(self.public_folders_get_list_pre_action()),
            ("PublicFoldersService" | "ecp:PublicFoldersService", "setobjectpreaction") => Some(self.public_folders_set_object_pre_action()),
            ("PublicFoldersService" | "ecp:PublicFoldersService", "mailflowsettingspostaction") => Some(self.public_folders_mail_flow_post_action()),
            ("PublicFoldersService" | "ecp:PublicFoldersService", "getobjectpostaction") => Some(self.public_folders_get_object_post_action()),
            ("MailUser", "getmailuserupnsuffixpostaction") => {
                self.append_current_upn_suffix(super::hooks::UpnClass::MailUser);
                Some(Ok(()))
            }
            ("MailUser", "newobjectpreaction") => Some(self.mail_user_new_object_pre_action()),
            // `MailUser.SetObjectPreAction` is `MailboxPropertiesHelper.SetMaxSendReceiveSize`, `GetSuggestionPostAction` is
            // `FilterNoSmtpEmailAddresses`, `SetRecipientFilterPreAction` does something for Forefront only: the common ones.
            ("MailUser", "setrecipientfilterpreaction" | "setobjectpreaction" | "getsuggestionpostaction") => None,
            ("MailContactCodeBehind", "updateemailaddresses") => Some(self.mail_contact_update_email_addresses()),
            ("ResourceMailbox", "getsdopostaction") => Some(self.resource_get_sdo_post_action().await),
            ("ResourceMailbox", "setobjectpreaction") => Some(self.resource_set_object_pre_action()),
            ("ResourceMailbox", "targetallmdbspostaction") => Some(self.resource_target_all_mdbs_post_action()),
            // The errors of the `Set-CalendarProcessing` become warnings in `run_cmdlet`; with none there is nothing to do.
            ("ResourceMailbox", "setobjectpostaction") => Some(Ok(())),
            ("ResourceMailbox", "getobjectpostaction") => Some(self.resource_get_object_post_action()),
            ("OwnerPickerCodeBehinde", "getsecuritygroupfilterpostaction") => Some(self.owner_picker_security_group_post_action()),
            ("DistributionGroupHelper", "getsdopostaction") => Some(self.group_get_sdo_post_action().await),
            ("DistributionGroupHelper", "getrecipientpostaction") => Some(self.group_get_recipient_post_action()),
            ("DistributionGroupHelper", "getobjectfornewpostaction") => Some(self.group_get_object_for_new_post_action()),
            ("DistributionGroupHelper", "getddgobjectpostaction") => Some(self.ddg_get_object_post_action()),
            ("DistributionGroupHelper", "dynamicdistributiongrouppostaction") => Some(self.ddg_new_post_action()),
            ("DistributionGroupHelper", "newobjectpostaction") => Some(self.group_new_object_post_action()),
            ("ResourceMailbox", "getlistpostaction") => Some(self.resource_get_list_post_action()),
            _ => None,
        }
    }

    /// A group that is not soft deleted
    /// (`WhenSoftDeleted` is `DBNull`: exmail has no soft-deleted groups) is `Strings.ActiveText`.
    fn group_get_recipient_post_action(&mut self) -> Result<(), Fault> {
        let active = self.host.string("ActiveText").unwrap_or_else(|| "Active".to_owned());
        for r in &mut self.rows {
            if r.get("WhenSoftDeleted").is_empty_value() {
                r.set("Status", V::Str(active.clone()));
            } else {
                return Err(Fault::unsupported("soft-deleted groups"));
            }
        }
        Ok(())
    }
}

impl Engine<'_> {
    async fn group_get_sdo_post_action(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(Fault::Exception { ty: "System.IndexOutOfRangeException", message: "There is no row at position 0.".into(), cause: None });
        }
        for (from, to) in [("ManagedBy", "DisplayedManagedBy"), ("ModeratedBy", "DisplayedModeratedBy")] {
            if from == "ModeratedBy" && !self.columns.iter().any(|c| c.eq_ignore_ascii_case(from)) {
                continue;
            }
            let ids = match self.rows[0].get(from) {
                V::List(l) => l,
                V::Null => Vec::new(),
                one => vec![one],
            };
            let more = ids.len() > 3;
            let rows = self.resolve_recipients_public(V::List(ids.into_iter().take(3).collect())).await?;
            let mut names: Vec<V> = match rows {
                V::List(l) => l.into_iter().map(|r| match r {
                    V::Obj(o) => o.iter().find(|(k, _)| k == "DisplayName").map(|(_, v)| v.clone()).unwrap_or(V::Null),
                    other => other,
                }).collect(),
                _ => Vec::new(),
            };
            if more {
                names.push(V::Str(self.host.string("EllipsisText").unwrap_or_else(|| "...".to_owned())));
            }
            self.rows[0].set(to, V::List(names));
        }
        Ok(())
    }
}

impl Engine<'_> {
    fn resource_get_list_post_action(&mut self) -> Result<(), Fault> {
        for i in 0..self.rows.len() {
            let n = super::hooks::rtd_number(&self.rows[i].get("RecipientTypeDetails"));
            self.rows[i].set("IsRoom", V::Bool(n == 16 || n == 2_199_023_255_552));
            self.mailbox_type(i);
        }
        Ok(())
    }
}

impl Engine<'_> {
    /// A caller with the `Mailbox` role is the default owner.
    fn group_get_object_for_new_post_action(&mut self) -> Result<(), Fault> {
        if let Some(r) = self.rows.first_mut()
            && self.host.is_in_role("Mailbox")
        {
            let (raw, display) = self.host.executing_user();
            r.set("ManagedBy", V::List(vec![V::Id { raw, display }]));
        }
        Ok(())
    }

    /// The naming-policy information
    /// (`Strings.GroupNameWithNamingPolciy`, shown when the created display name differs from `Name`) cannot arise: exmail has no
    /// group naming policy, the display name is the name.
    fn group_new_object_post_action(&mut self) -> Result<(), Fault> {
        let active = self.host.string("ActiveText").unwrap_or_else(|| "Active".to_owned());
        if let Some(r) = self.rows.first_mut() {
            r.set("Status", V::Str(active));
        }
        Ok(())
    }
}

impl Engine<'_> {
    /// The country name and address list of the mailbox helper, then the booking
    /// mode of the room: `AutomateProcessing` is AutoAccept (2) and `AllBookInPolicy` / `AllRequestInPolicy` pick automatic or manual
    /// booking, anything else is customized; the additional response text is shown only when it is switched on.
    fn resource_get_object_post_action(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(Fault::Exception { ty: "System.IndexOutOfRangeException", message: "There is no row at position 0.".into(), cause: None });
        }
        let c = self.objects.get("User").and_then(|d| d.value.as_ref()).and_then(|o| o.iter().find(|(k, _)| k == "CountryOrRegion")).map(|(_, v)| v.to_text());
        if let Some(c) = c.filter(|c| !c.is_empty()) {
            self.rows[0].set("CountryOrRegion", V::Str(c));
        }
        self.email_addresses();
        let cal = self.objects.get("CalendarConfiguration").and_then(|d| d.value.clone());
        if let Some(o) = cal {
            let get = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone()).unwrap_or(V::Null);
            let flag = |n: &str| matches!(get(n), V::Bool(true)) || get(n).to_text().eq_ignore_ascii_case("true");
            let auto_accept = get("AutomateProcessing").to_text().eq_ignore_ascii_case("AutoAccept");
            let manual = auto_accept && !flag("AllBookInPolicy") && flag("AllRequestInPolicy");
            let auto = auto_accept && flag("AllBookInPolicy") && !flag("AllRequestInPolicy");
            self.rows[0].set("AutomateProcessingManual", V::Bool(manual));
            self.rows[0].set("AutomateProcessingAuto", V::Bool(auto));
            self.rows[0].set("AutomateProcessingCustomized", V::Bool(!manual && !auto));
            let extra = if flag("AddAdditionalResponse") { get("AdditionalResponse").to_text() } else { String::new() };
            self.rows[0].set("AdditionalResponse", V::Str(extra));
        }
        Ok(())
    }
}

impl Engine<'_> {
    /// A row without a display name shows its name.
    pub(super) fn owner_picker_security_group_post_action(&mut self) -> Result<(), Fault> {
        for r in &mut self.rows {
            if r.get("DisplayName").is_empty_value() {
                let n = r.get("Name");
                r.set("DisplayName", n);
            }
        }
        Ok(())
    }
}

impl Engine<'_> {
    /// The tree of the units, under a `root` node, as the one row of the list.
    async fn organizational_unit_tree(&mut self) -> Result<(), Fault> {
        // The canonical names (`ADObjectId.ToString` of each row's `Identity`, which the rows here hold as name and GUID)
        let Ok(out) = self.host.run("Get-OrganizationalUnit", vec![("IncludeContainers".to_owned(), Value::Bool(true))]).await else { return Err(Fault::denied()) };
        let all: Vec<Obj> = out.objects;
        let field = |o: &Obj, n: &str| o.iter().find(|(k, _)| k == n).map(|(_, v)| v.to_text()).unwrap_or_default();
        let mut units: Vec<(String, String)> = all.iter().map(|o| (field(o, "CanonicalName"), field(o, "Guid"))).collect();
        units.sort_by_key(|u| u.0.to_lowercase());
        let mut nodes: Vec<(String, String, Option<usize>)> = Vec::new();
        for (canonical, guid) in units {
            let parent = match last_split(&canonical).map(|i| &canonical[..i]) {
                Some(p) => match nodes.iter().position(|n| n.0 == p) {
                    Some(i) => Some(i),
                    None => continue,
                },
                None => None,
            };
            nodes.push((canonical, guid, parent));
        }
        fn children(nodes: &[(String, String, Option<usize>)], of: Option<usize>) -> V {
            V::List(
                nodes
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| n.2 == of)
                    .map(|(i, n)| {
                        let name = last_split(&n.0).map_or(n.0.as_str(), |s| &n.0[s + 1..]);
                        V::Obj(vec![
                            ("__type".into(), V::Str("OrganizationalUnitPickerService.OUElement:ECP".into())),
                            ("CanNewSubNode".into(), V::Bool(false)),
                            ("ID".into(), V::Str(n.1.clone())),
                            ("Name".into(), V::Str(name.to_owned())),
                            ("Children".into(), children(nodes, Some(i))),
                        ])
                    })
                    .collect(),
            )
        }
        let tree = children(&nodes, None);
        let Some(first) = self.rows.first().cloned() else { return Ok(()) };
        let mut row = first;
        row.set("ID", V::Str("root".into()));
        row.set("Name", V::Str("root".into()));
        row.set("CanNewSubNode", V::Bool(false));
        row.set("Children", tree);
        self.rows = vec![row];
        Ok(())
    }
}

fn last_split(canonical: &str) -> Option<usize> {
    let mut found = None;
    let mut chars = canonical.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '/' => found = Some(i),
            _ => {}
        }
    }
    found
}
