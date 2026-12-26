//! The code behind of the retention services (`RetentionPolicyTag.xaml`, `RetentionPolicy.xaml`).
//!
//! The enum texts
//! (`LocalizedDescriptionAttribute.FromEnum`) are the `DirectoryStrings` of `Microsoft.Exchange.Data.Directory.dll`.

use super::{Engine, Fault};
use crate::ddi::value::V;
use ex_directory::shell::Value;

/// `ElcFolderType` by its value (`Calendar` is 1).
const ELC: &[&str] = &[
    "Calendar", "Contacts", "DeletedItems", "Drafts", "Inbox", "JunkEmail", "Journal", "Notes", "Outbox", "SentItems", "Tasks", "All", "ManagedCustomFolder", "RssSubscriptions", "SyncIssues",
    "ConversationHistory", "Personal", "RecoverableItems", "NonIpmRoot", "LegacyArchiveJournals", "Clutter", "Archive",
];

/// The `DirectoryStrings` key of the `LocDescription` of an `ElcFolderType` name.
pub(crate) fn elc_key(name: &str) -> Option<&'static str> {
    Some(match name.to_ascii_lowercase().as_str() {
        "calendar" => "Calendar",
        "contacts" => "Contacts",
        "deleteditems" => "DeletedItems",
        "drafts" => "Drafts",
        "inbox" => "Inbox",
        "junkemail" => "JunkEmail",
        "journal" => "Journal",
        "notes" => "Notes",
        "outbox" => "Outbox",
        "sentitems" => "SentItems",
        "tasks" => "Tasks",
        "all" => "All",
        "managedcustomfolder" => "Organizational",
        "rsssubscriptions" => "RssSubscriptions",
        "syncissues" => "SyncIssues",
        "conversationhistory" => "ConversationHistory",
        "personal" => "PersonalFolder",
        "recoverableitems" => "DumpsterFolder",
        "nonipmroot" => "NonIpmRoot",
        "legacyarchivejournals" => "LegacyArchiveJournals",
        "clutter" => "Clutter",
        "archive" => "Archive",
        _ => return None,
    })
}

/// The `DirectoryStrings` key of the `LocDescription` of a `RetentionActionType` name.
fn action_key(name: &str) -> Option<&'static str> {
    Some(match name.to_ascii_lowercase().as_str() {
        "movetodeleteditems" => "MoveToDeletedItems",
        "movetofolder" => "MoveToFolder",
        "deleteandallowrecovery" => "SoftDelete",
        "permanentlydelete" => "PermanentlyDelete",
        "markaspastretentionlimit" => "Tag",
        "movetoarchive" => "MoveToArchive",
        _ => return None,
    })
}

/// The name of an enum cell: the name, or the number of its position.
fn enum_name(v: &V, names: &[&'static str], first: i64) -> String {
    let t = v.to_text();
    match t.trim().parse::<i64>() {
        Ok(n) => names.get((n - first).max(0) as usize).map_or(t, |s| (*s).to_owned()),
        Err(_) => t.trim().to_owned(),
    }
}

/// `Days` of an `EnhancedTimeSpan` (`365.00:00:00`).
fn days(v: &V) -> Option<i64> {
    let t = v.to_text();
    let t = t.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("unlimited") {
        return None;
    }
    match t.split_once('.') {
        Some((d, rest)) if rest.contains(':') => d.trim_start_matches('-').parse().ok(),
        _ => Some(0),
    }
}

fn is_null(v: &V) -> bool {
    matches!(v, V::Null) || matches!(v, V::Str(s) if s.is_empty())
}

impl Engine<'_> {
    fn ret_string(&self, key: &str) -> Result<String, Fault> {
        self.host.string(key).ok_or_else(|| Fault::Exception { ty: "System.Resources.MissingManifestResourceException", message: format!("the string 'Strings.{key}' is not in the string table"), cause: None })
    }

    fn dir_string(&self, key: &str) -> Result<String, Fault> {
        self.host.directory_string(key).ok_or_else(|| Fault::Exception { ty: "System.Resources.MissingManifestResourceException", message: format!("the string 'DirectoryStrings.{key}' is not in the string table"), cause: None })
    }

    /// `RetentionUtils.GetLocalizedType`.
    fn ret_localized_type(&self, v: &V) -> Result<String, Fault> {
        let name = enum_name(v, ELC, 1);
        match name.to_ascii_lowercase().as_str() {
            "all" => self.ret_string("RetentionTagTypeAll"),
            "personal" => self.ret_string("RetentionTagTypePersonal"),
            n => match elc_key(n) {
                Some(k) => self.dir_string(k),
                None => Ok(String::new()),
            },
        }
    }

    /// `RetentionUtils.GetLocalizedRetentionActionType`.
    fn ret_action_type(&self, v: &V) -> Result<String, Fault> {
        let archive = enum_name(v, ACTIONS, 1).eq_ignore_ascii_case("MoveToArchive");
        self.ret_string(if archive { "RetentionActionTypeArchive" } else { "RetentionActionTypeDelete" })
    }

    /// `GetRetentionPeriodDays`.
    fn ret_period_days(&self, age: Option<i64>, enabled: bool) -> Result<String, Fault> {
        match age {
            Some(d) if enabled => Ok(self.ret_string(if d > 1 { "RPTDays" } else { "RPTDay" })?.replace("{0}", &d.to_string())),
            _ => self.ret_string("Unlimited"),
        }
    }

    /// `GetRetentionDays`.
    fn ret_days(age: Option<i64>, enabled: bool) -> i64 {
        match age {
            Some(d) if enabled => d,
            _ => i64::from(i32::MAX),
        }
    }

    fn ret_row_age(row: &crate::ddi::value::Row) -> Option<i64> {
        let v = row.get("AgeLimitForRetention");
        if is_null(&v) { None } else { days(&v) }
    }

    pub(super) fn run_retention_hook(&mut self, name: &str) -> Option<Result<(), Fault>> {
        let tag = self.svc.class == "RetentionPolicyTagPropertiesHelper";
        Some(match (tag, name.to_ascii_lowercase().as_str()) {
            (true, "getlistpostaction" | "getlistforpickerpostaction") => self.tag_get_list_post_action(),
            (true, "getforsdopostaction") => self.tag_get_for_sdo_post_action(),
            (true, "getobjectpostaction") => self.tag_get_object_post_action(),
            (true, "setobjectpreaction") => {
                // `RetentionEnabled` false: no age limit.
                if let Some(r) = self.rows.first_mut()
                    && r.get("RetentionEnabled").as_bool() == Some(false)
                {
                    r.set("AgeLimitForRetention", V::Null);
                }
                Ok(())
            }
            (false, "getlistpostaction") => {
                self.rows.retain(|r| !r.get("Name").to_text().eq_ignore_ascii_case("ArbitrationMailbox"));
                Ok(())
            }
            (false, "getforsdopostaction") => {
                let Some(r) = self.rows.first() else { return Some(Ok(())) };
                let n = match r.get("RetentionPolicyTagLinks") {
                    V::List(l) => l.len(),
                    v if is_null(&v) => 0,
                    _ => 1,
                };
                let label = self.ret_string(if n > 0 { "ViewRetentionPolicyTagLinksLabel" } else { "ViewRetentionPolicyEmptyTagLinks" });
                label.map(|l| self.rows[0].set("RetentionPolicyTagLinkLabel", V::Str(l)))
            }
            // `WebServiceDropDownForRetention`: "no policy" first, the arbitration policy left out.
            (false, "webservicedropdownforretention") => self.ret_string("NoRetentionPolicy").map(|none| {
                self.rows.retain(|r| !r.get("Text").to_text().eq_ignore_ascii_case("ArbitrationMailbox"));
                let mut first = crate::ddi::value::Row::default();
                first.set("Text", V::Str(none));
                first.set("Value", V::Str(String::new()));
                self.rows.insert(0, first);
            }),
            _ => return None,
        })
    }

    /// `GetListPostAction` / `GetListForPickerPostAction`: the folder-bound tags (`ManagedCustomFolder`, `RecoverableItems`) are not listed.
    fn tag_get_list_post_action(&mut self) -> Result<(), Fault> {
        let mut keep = Vec::new();
        for mut r in std::mem::take(&mut self.rows) {
            let t = enum_name(&r.get("Type"), ELC, 1);
            if t.eq_ignore_ascii_case("ManagedCustomFolder") || t.eq_ignore_ascii_case("RecoverableItems") {
                continue;
            }
            let (age, enabled) = (Self::ret_row_age(&r), r.get("RetentionEnabled").as_bool().unwrap_or(false));
            r.set("FolderType", V::Str(self.ret_localized_type(&r.get("Type"))?));
            r.set("RetentionDays", V::Int(Self::ret_days(age, enabled)));
            r.set("RetentionPeriodDays", V::Str(self.ret_period_days(age, enabled)?));
            r.set("RetentionPolicyActionType", V::Str(self.ret_action_type(&r.get("RetentionAction"))?));
            keep.push(r);
        }
        self.rows = keep;
        Ok(())
    }

    fn tag_get_for_sdo_post_action(&mut self) -> Result<(), Fault> {
        let Some(r) = self.rows.first() else { return Ok(()) };
        let (age, enabled) = (Self::ret_row_age(r), r.get("RetentionEnabled").as_bool().unwrap_or(false));
        let folder = self.ret_localized_type(&r.get("Type"))?;
        let detail = if age.is_some() && enabled { self.ret_period_days(age, enabled)? } else { self.ret_string("RPTNone")? };
        let action = self.ret_action_description(enabled, &r.get("RetentionAction"))?;
        let r = &mut self.rows[0];
        r.set("FolderType", V::Str(folder));
        r.set("RetentionPeriodDetail", V::Str(detail));
        r.set("RetentionActionDescription", V::Str(action));
        Ok(())
    }

    /// `GetLocalizedRetentionAction`.
    fn ret_action_description(&self, enabled: bool, action: &V) -> Result<String, Fault> {
        let name = enum_name(action, ACTIONS, 1);
        let archive = name.eq_ignore_ascii_case("MoveToArchive");
        if !enabled {
            return self.ret_string(if archive { "RetentionActionNeverMove" } else { "RetentionActionNeverDelete" });
        }
        if name.eq_ignore_ascii_case("DeleteAndAllowRecovery") {
            return self.ret_string("RetentionActionDeleteAndAllowRecovery");
        }
        match action_key(&name) {
            Some(k) => self.dir_string(k),
            None => Ok(String::new()),
        }
    }

    /// `GetObjectPostAction`: `TypeGroup` (`GetLocalizedType`), the age in whole days, the list columns.
    fn tag_get_object_post_action(&mut self) -> Result<(), Fault> {
        let Some(r) = self.rows.first() else { return Ok(()) };
        let (age, enabled) = (Self::ret_row_age(r), r.get("RetentionEnabled").as_bool().unwrap_or(false));
        let t = enum_name(&r.get("Type"), ELC, 1);
        let group = self.ret_string(match t.to_ascii_lowercase().as_str() {
            "all" => "RetentionTagNewAll",
            "personal" => "RetentionTagNewPersonal",
            _ => "RetentionTagNewSystemFolder",
        })?;
        let folder = self.ret_localized_type(&r.get("Type"))?;
        let period = self.ret_period_days(age, enabled)?;
        let action = self.ret_action_type(&r.get("RetentionAction"))?;
        let r = &mut self.rows[0];
        r.set("TypeGroup", V::Str(group));
        r.set("AgeLimitForRetention", age.map_or(V::Null, |d| V::Str(d.to_string())));
        r.set("FolderType", V::Str(folder));
        r.set("RetentionDays", V::Int(Self::ret_days(age, enabled)));
        r.set("RetentionPeriodDays", V::Str(period));
        r.set("RetentionPolicyActionType", V::Str(action));
        Ok(())
    }

    /// `{Resolver RetentionPolicyTag}` (`RetentionPolicyTagObjectResolver.ResolveObjects`): each link becomes a `RetentionPolicyTagResolverRow`,
    /// ordered by name; a tag the directory does not know is dropped.
    pub(super) async fn resolve_retention_tags(&self, v: V) -> Result<V, Fault> {
        let ids = match v {
            V::Null => return Ok(V::Null),
            V::List(l) => l,
            V::Str(s) if s.is_empty() => return Ok(V::Null),
            other => vec![other],
        };
        if ids.len() > 1000 {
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
            let Ok(out) = self.host.run("Get-RetentionPolicyTag", vec![("Identity".to_owned(), Value::Str(raw))]).await else { continue };
            let Some(o) = out.objects.first() else { continue };
            let get = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, t)| t.clone()).unwrap_or(V::Null);
            let (name, guid) = (get("Name").to_text(), get("Guid").to_text());
            let enabled = get("RetentionEnabled").as_bool().unwrap_or(false);
            let age = { let a = get("AgeLimitForRetention"); if is_null(&a) { None } else { days(&a) } };
            rows.push((
                name.clone(),
                V::Obj(vec![
                    ("__type".into(), V::Str("RetentionPolicyTagResolverRow:ECP".into())),
                    ("Identity".into(), V::Id { raw: if guid.is_empty() { name.clone() } else { guid }, display: name.clone() }),
                    ("DisplayName".into(), V::Str(name.clone())),
                    ("Name".into(), V::Str(name)),
                    ("RetentionDays".into(), V::Int(Self::ret_days(age, enabled))),
                    ("RetentionPeriodDays".into(), V::Str(self.ret_period_days(age, enabled)?)),
                    ("RetentionPolicyActionType".into(), V::Str(self.ret_action_type(&get("RetentionAction"))?)),
                    ("Type".into(), V::Str(self.ret_localized_type(&get("Type"))?)),
                ]),
            ));
        }
        rows.sort_by(|a, b| crate::ddi::expr::culture_cmp(&a.0, &b.0));
        Ok(V::List(rows.into_iter().map(|(_, r)| r).collect()))
    }
}

/// `RetentionActionType` names by value (`MoveToDeletedItems` is 1).
pub(super) const ACTIONS: &[&str] = &["MoveToDeletedItems", "MoveToFolder", "DeleteAndAllowRecovery", "PermanentlyDelete", "MarkAsPastRetentionLimit", "MoveToArchive"];
