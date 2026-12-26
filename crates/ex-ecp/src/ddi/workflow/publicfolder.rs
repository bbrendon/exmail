//! Code behind of `PublicFoldersService.xaml` (`Class PublicFoldersService`).

use super::{Engine, Fault};
use crate::ddi::value::V;

/// The methods of `PublicFoldersService` that exmail runs.
pub(super) const METHODS: &[&str] = &["GetListPreAction", "SetObjectPreAction", "GetObjectPostAction", "MailFlowSettingsPostAction", "GetEmailAddresses", "FilterEntSendAsPermission", "FilterCloudSendAsPermission"];

static CURRENT_PATH: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// `PublicFoldersService.CurrentPath`.
pub(crate) fn current_path() -> String {
    CURRENT_PATH.lock().ok().and_then(|g| g.clone()).unwrap_or_else(|| "\\".to_owned())
}

impl Engine<'_> {
    /// A search text is the folder path to list (a leading `\` is added), the path
    /// is remembered for the New dialog (`CurrentPath`).
    pub(super) fn public_folders_get_list_pre_action(&mut self) -> Result<(), Fault> {
        let mut path = "\\".to_owned();
        let search = self.input.get("SearchText");
        if !search.is_empty_value() && !search.to_text().trim().is_empty() {
            let t = search.to_text();
            path = if t.starts_with('\\') { t } else { format!("\\{t}") };
            self.input.set("Identity", V::Str(path.clone()));
            if !self.modified.iter().any(|m| m.eq_ignore_ascii_case("Identity")) {
                self.modified.push("Identity".to_owned());
            }
        }
        if let Ok(mut g) = CURRENT_PATH.lock() {
            *g = Some(path);
        }
        Ok(())
    }
}

/// The bytes of a size as the cmdlets print it (`1 KB (1,024 bytes)`).
fn bytes_of(v: &V) -> Option<u64> {
    let t = v.to_text();
    let digits: String = t.get(t.find('(')? + 1..)?.chars().take_while(|c| *c != ' ' && *c != ')').filter(char::is_ascii_digit).collect();
    digits.parse().ok()
}

impl Engine<'_> {
    /// The quota texts (`unlimited` for a folder without a limit), the days of the
    /// retention and age limit (5 when the folder has none), the "inherit" flags, and the sizes of the statistics in MB.
    pub(super) fn public_folders_get_object_post_action(&mut self) -> Result<(), Fault> {
        let prop = |e: &Engine, obj: &str, n: &str| e.objects.get(obj).and_then(|d| d.value.as_ref()).map(|o| o.iter().find(|(k, _)| k == n).map_or(V::Null, |(_, v)| v.clone()));
        let folder = self.objects.get("PublicFolder").and_then(|d| d.value.clone());
        let stats = self.objects.get("PublicFolderStatistics").and_then(|d| d.value.clone());
        if self.rows.len() != 1 {
            return Ok(());
        }
        if folder.is_some() {
            let q = |e: &Engine, n: &str| match prop(e, "PublicFolder", n) {
                Some(v) if !v.is_empty_value() => super::super::helpers::unlimited_size_to_bytes_string(&v),
                _ => "unlimited".to_owned(),
            };
            let (warn, prohibit, max) = (q(self, "IssueWarningQuota"), q(self, "ProhibitPostQuota"), q(self, "MaxItemSize"));
            let no_warn = prop(self, "PublicFolder", "IssueWarningQuota").is_none_or(|v| v.is_empty_value());
            let unlimited_all = no_warn || (warn == "unlimited" && prohibit == "unlimited" && max == "unlimited");
            self.rows[0].set("IsStorageQuotasSet", V::Bool(unlimited_all));
            self.rows[0].set("IssueWarningQuota", V::Str(warn));
            self.rows[0].set("ProhibitPostQuota", V::Str(prohibit));
            self.rows[0].set("MaxItemSize", V::Str(max));
            // `EnhancedTimeSpan.Days`: the cmdlet writes the span as `d.hh:mm:ss`.
            let days = |e: &Engine, n: &str| prop(e, "PublicFolder", n).filter(|v| !v.is_empty_value()).map(|v| v.to_text().split(['.', ':']).next().unwrap_or("5").to_owned());
            let (retain, age) = (days(self, "RetainDeletedItemsFor"), days(self, "AgeLimit"));
            self.rows[0].set("IsRetainDeletedItemsForSet", V::Bool(retain.is_none()));
            self.rows[0].set("RetainDeletedItemsFor", V::Str(retain.unwrap_or_else(|| "5".to_owned())));
            self.rows[0].set("IsAgeLimitSet", V::Bool(age.is_none()));
            self.rows[0].set("AgeLimit", V::Str(age.unwrap_or_else(|| "5".to_owned())));
        }
        if stats.is_some() {
            let mb = |e: &Engine, n: &str| prop(e, "PublicFolderStatistics", n).and_then(|v| bytes_of(&v)).unwrap_or(0) >> 20;
            let (total, assoc, deleted) = (mb(self, "TotalItemSize"), mb(self, "TotalAssociatedItemSize"), mb(self, "TotalDeletedItemSize"));
            self.rows[0].set("TotalItemSize", V::Str(total.to_string()));
            self.rows[0].set("TotalAssociatedItemSize", V::Str(assoc.to_string()));
            self.rows[0].set("TotalDeletedItemSize", V::Str(deleted.to_string()));
        }
        Ok(())
    }
}

impl Engine<'_> {
    pub(super) fn public_folders_mail_flow_post_action(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(Fault::Exception { ty: "System.IndexOutOfRangeException", message: "There is no row at position 0.".into(), cause: None });
        }
        self.get_max_send_receive_size();
        self.get_accept_reject_senders_or_members();
        Ok(())
    }
}

impl Engine<'_> {
    /// The client's quota texts (`IsStorageQuotasSet` makes them `unlimited`,
    /// `MailboxPropertiesHelper.SaveQuotaProperty`), the retention and age limit days (`IsRetainDeletedItemsForSet` /
    /// `IsAgeLimitSet` clear them), then `SetMaxSendReceiveSize`.
    pub(super) fn public_folders_set_object_pre_action(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(Fault::Exception { ty: "System.IndexOutOfRangeException", message: "There is no row at position 0.".into(), cause: None });
        }
        let sent = |e: &Engine, c: &str| e.input.get(c) != V::Null;
        let is_true = |e: &Engine, c: &str| e.input.get(c).as_bool() == Some(true);
        const QUOTAS: [&str; 3] = ["IssueWarningQuota", "ProhibitPostQuota", "MaxItemSize"];
        if QUOTAS.iter().any(|c| sent(self, c)) || sent(self, "IsStorageQuotasSet") {
            let all_unlimited = is_true(self, "IsStorageQuotasSet");
            for col in QUOTAS {
                if all_unlimited {
                    self.rows[0].set(col, V::Str("unlimited".into()));
                }
                let v = self.rows[0].get(col);
                if v != V::Null {
                    let t = v.to_text();
                    let value = if t.trim().eq_ignore_ascii_case("unlimited") { "Unlimited".to_owned() } else { t.trim().to_owned() };
                    self.input.set(col, V::Str(value.clone()));
                    self.rows[0].set(col, V::Str(value));
                    self.mark_modified(col);
                }
            }
        }
        for (col, flag) in [("RetainDeletedItemsFor", "IsRetainDeletedItemsForSet"), ("AgeLimit", "IsAgeLimitSet")] {
            if !sent(self, col) && !sent(self, flag) {
                continue;
            }
            let value = if is_true(self, flag) {
                V::Null
            } else {
                // `EnhancedTimeSpan.Parse`: a bare number is days.
                match self.rows[0].get(col) {
                    V::Null => return Err(Fault::Exception { ty: "System.InvalidCastException", message: "Object cannot be cast from DBNull to other types.".into(), cause: None }),
                    v => {
                        let t = v.to_text();
                        V::Str(t.trim().parse::<u32>().map_or(t.clone(), |d| format!("{d}.00:00:00")))
                    }
                }
            };
            self.input.set(col, value.clone());
            self.rows[0].set(col, value);
            self.mark_modified(col);
            self.mark_modified(flag);
        }
        self.set_max_send_receive_size()
    }

    fn mark_modified(&mut self, col: &str) {
        if !self.modified.iter().any(|m| m.eq_ignore_ascii_case(col)) {
            self.modified.push(col.to_owned());
        }
    }
}

/// The bits of `PublicFolderPermission` (`Microsoft.Exchange.Data`), in the order `Enum.GetValues` lists them.
const PERMISSION_FLAGS: [u32; 11] = [0, 1, 2, 8, 0x10, 0x20, 0x40, 0x80, 0x100, 0x200, 0x400];
/// `MailboxFolderPermissionRole`.
const PERMISSION_ROLES: [u32; 10] = [2043, 1275, 1147, 1179, 1051, 1043, 1025, 1026, 2048, 6144];

fn access_rights(bits: u32) -> Vec<V> {
    let numbers: Vec<u32> = if PERMISSION_ROLES.contains(&bits) {
        PERMISSION_FLAGS.into_iter().filter(|f| bits & f == *f).collect()
    } else if bits == 0 {
        vec![0]
    } else {
        PERMISSION_FLAGS.into_iter().filter(|f| bits & f != 0).collect()
    };
    numbers.into_iter().map(|n| V::Str(n.to_string())).collect()
}

impl Engine<'_> {
    /// The entries of the recipients
    /// (`Default` and `Anonymous`, `MailboxFolderUserType` 0 and 1, are left out).
    pub(super) async fn public_folder_permission_entries(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(super::hooks::no_row());
        }
        let entries = self.objects.get("MailboxFolderPermissions").and_then(|d| d.list.clone()).unwrap_or_default();
        let mut list = Vec::new();
        for e in entries.iter().take(1000) {
            let field = |k: &str| e.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone()).unwrap_or(V::Null);
            let user = field("User").to_text();
            if user.eq_ignore_ascii_case("Default") || user.eq_ignore_ascii_case("Anonymous") {
                continue;
            }
            let names: Vec<String> = match field("AccessRights") {
                V::List(l) => l.iter().map(V::to_text).collect(),
                v => vec![v.to_text()],
            };
            let bits = ex_directory::shell::folder_rights_bits(&names).unwrap_or(0);
            // a user the directory does not know keeps its text and has no SID
            let (guid, display) = match self.recipient_guid(&user).await {
                Some(found) => found,
                None => (user.clone(), user.clone()),
            };
            let sid = self.host.recipient_sid(&guid).await.unwrap_or_else(|| "Unknown".to_owned());
            list.push(V::Obj(vec![
                ("__type".into(), V::Str("PublicFolderPermissionInfo:ECP".into())),
                ("AccessRights".into(), V::List(access_rights(bits))),
                ("Sid".into(), V::Str(sid)),
                ("User".into(), V::Id { raw: guid, display }),
            ]));
        }
        self.rows[0].set("FolderPermissions", V::List(list));
        Ok(())
    }

    /// The folders the permissions are written to.
    pub(super) fn public_folder_permission_targets(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(super::hooks::no_row());
        }
        let folders = self.objects.get("PublicFolderList").and_then(|d| d.list.clone()).unwrap_or_default();
        self.rows[0].set("TargetPublicFolders", V::List(folders.into_iter().map(V::Obj).collect()));
        Ok(())
    }
}
