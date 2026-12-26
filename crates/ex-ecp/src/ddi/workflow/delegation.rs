//! The delegation code-behind of `MailboxService.xaml`: `FilterEntSendAsPermission`, `FilterFullAccessPermission`,
//! `SetADPermissionPreAction`, `SetMailboxPermissionPreAction` and the `SidToRecipient` resolver.
//!
//!
//! exmail has no security identifiers: a permission entry names its user as `DOMAIN\alias` and every identity parameter takes the
//! object's GUID. Where Exchange converts a GUID to a SID, this converts it to the recipient's GUID text (the recipient must exist,
//! otherwise it is dropped as in `ConvertGuidsToSid`); where Exchange compares SIDs, this compares those GUIDs.

use super::{Engine, Fault, Obj};
use crate::ddi::value::V;
use ex_directory::shell::Value;

/// A permission entry the Get cmdlets returned.
fn field<'o>(o: &'o Obj, name: &str) -> Option<&'o V> {
    o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)
}

fn names(o: &Obj, name: &str) -> Vec<String> {
    match field(o, name) {
        Some(V::List(l)) => l.iter().map(V::to_text).collect(),
        Some(V::Null) | None => Vec::new(),
        Some(v) => v.to_text().split(',').map(|s| s.trim().to_owned()).collect(),
    }
}

fn flag(o: &Obj, name: &str) -> bool {
    field(o, name).and_then(V::as_bool).unwrap_or(false)
}

/// `IsFullAccessPermission`: one of the rights is `FullAccess` (bit 1 of `MailboxRights`).
fn is_full_access(o: &Obj) -> bool {
    names(o, "AccessRights").iter().any(|r| r.eq_ignore_ascii_case("FullAccess"))
}

/// `IsSendAsPermission`: the extended rights name `send-as`.
fn is_send_as(o: &Obj) -> bool {
    names(o, "ExtendedRights").iter().any(|r| r.eq_ignore_ascii_case("send-as"))
}

/// `GetPermissionsHelper`: the users of the allowed entries of the kind asked, once each; a user whose deny entry of the kind comes
/// before the allow is left out. `linked_master` is the master account of a linked mailbox (not listed).
fn permission_users(entries: &[Obj], expected: fn(&Obj) -> bool, linked_master: Option<&str>) -> Vec<String> {
    let (mut allowed, mut denied, mut users): (Vec<String>, Vec<String>, Vec<String>) = (Vec::new(), Vec::new(), Vec::new());
    for e in entries {
        let user = field(e, "User").map(V::to_text).unwrap_or_default();
        let key = user.to_ascii_lowercase();
        if denied.contains(&key) || allowed.contains(&key) || !expected(e) {
            continue;
        }
        if flag(e, "Deny") {
            denied.push(key);
            continue;
        }
        allowed.push(key);
        if linked_master.is_none_or(|m| m != user) {
            users.push(user);
        }
    }
    users
}

/// `Guid.TryParse` of the plain `8-4-4-4-12` form (braces and parentheses are not what the client sends).
fn is_guid(t: &str) -> bool {
    let parts: Vec<&str> = t.split('-').collect();
    parts.len() == 5 && [8, 4, 4, 4, 12].iter().zip(&parts).all(|(n, p)| p.len() == *n && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// `NT AUTHORITY\SELF`: `IsWellKnown(WellKnownSidType.SelfSid)`, never listed by the resolver.
fn is_self(user: &str) -> bool {
    user.eq_ignore_ascii_case("NT AUTHORITY\\SELF")
}

impl Engine<'_> {
    fn permission_entries(&self, object: &str) -> Vec<Obj> {
        self.objects.get(object).and_then(|d| d.list.clone()).unwrap_or_default()
    }

    /// The master account of a linked mailbox (`Mailbox.IsLinked`/`LinkedMasterAccount`).
    fn linked_master(&self) -> Option<String> {
        let m = self.objects.get("Mailbox").and_then(|d| d.value.as_ref())?;
        let linked = field(m, "RecipientTypeDetails").is_some_and(|v| super::hooks::rtd_number(v) == 2);
        linked.then(|| field(m, "LinkedMasterAccount").map(V::to_text).unwrap_or_default()).filter(|s| !s.is_empty())
    }

    /// `FilterEntSendAsPermission`: `SendAsPermissions` are the resolved rows of the users that hold Send As.
    pub(super) async fn filter_ent_send_as_permission(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(super::hooks::no_row());
        }
        let users = permission_users(&self.permission_entries("ADPermissions"), is_send_as, self.linked_master().as_deref());
        let rows = self.resolve_principals(V::List(users.into_iter().map(V::Str).collect())).await?;
        self.rows[0].set("SendAsPermissions", rows);
        Ok(())
    }

    /// `FilterFullAccessPermission`: `FullAccessPermissions` are the principals; the `SidToRecipient` converter resolves them on output.
    pub(super) fn filter_full_access_permission(&mut self) -> Result<(), Fault> {
        if self.rows.is_empty() {
            return Err(super::hooks::no_row());
        }
        let users = permission_users(&self.permission_entries("MailboxPermissions"), is_full_access, self.linked_master().as_deref());
        self.rows[0].set("FullAccessPermissions", V::List(users.into_iter().map(V::Str).collect()));
        Ok(())
    }

    /// `RecipientObjectResolver.ResolveSecurityPrincipalId` (`SidToRecipient`): each principal becomes an `AcePermissionRecipientRow`; the
    /// well-known `SELF` and the principals the directory does not know are dropped.
    pub(super) async fn resolve_principals(&self, v: V) -> Result<V, Fault> {
        let (items, single) = match v {
            V::Null => return Ok(V::Null),
            V::List(l) => (l, false),
            other => (vec![other], true),
        };
        if items.len() > 1000 {
            return Err(Fault::Exception { ty: "System.InvalidOperationException", message: "Too many objects to resolve.".into(), cause: None });
        }
        let mut rows = Vec::new();
        for it in items {
            let user = it.to_text();
            if user.is_empty() || is_self(&user) {
                continue;
            }
            let Some((guid, display)) = self.recipient_guid(&user).await else { continue };
            rows.push(V::Obj(vec![
                ("__type".into(), V::Str("AcePermissionRecipientRow:ECP".into())),
                ("Identity".into(), V::Id { raw: guid, display: display.clone() }),
                ("DisplayName".into(), V::Str(display)),
            ]));
        }
        if single {
            return Ok(rows.into_iter().next().unwrap_or(V::Null));
        }
        Ok(V::List(rows))
    }

    /// The GUID and the name (`DisplayName`, else `Name`) of the recipient an identity names.
    pub(super) async fn recipient_guid(&self, ident: &str) -> Option<(String, String)> {
        let out = self.host.run("Get-Recipient", vec![("Identity".to_owned(), Value::Str(ident.to_owned()))]).await.ok()?;
        let o = out.objects.first()?;
        let guid = field(o, "Guid").map(V::to_text).filter(|g| !g.is_empty())?;
        let name = field(o, "DisplayName").map(V::to_text).filter(|n| !n.is_empty()).or_else(|| field(o, "Name").map(V::to_text)).unwrap_or_default();
        Some((guid.to_ascii_lowercase(), name))
    }

    /// `RecipientObjectResolver.ConvertGuidsToSid`: every id must be a GUID (`FaultException`), the recipient it names must exist.
    async fn guids_to_principals(&self, ids: &V) -> Result<Vec<String>, Fault> {
        let raws: Vec<String> = match ids {
            V::List(l) => l.iter().map(V::to_text).collect(),
            V::Null => Vec::new(),
            other => vec![other.to_text()],
        };
        if raws.len() > 1000 {
            return Err(Fault::Exception { ty: "System.InvalidOperationException", message: "Too many objects to resolve.".into(), cause: None });
        }
        for r in &raws {
            if !is_guid(r.trim()) {
                return Err(Fault::Fault("Guid 00000000-0000-0000-0000-000000000000 is invalid".into()));
            }
        }
        let mut out = Vec::new();
        for r in raws {
            if let Some((guid, _)) = self.recipient_guid(r.trim()).await {
                out.push(guid);
            }
        }
        Ok(out)
    }

    /// `SetADPermissionPreAction`: the Send As lists of the client become principals.
    pub(super) async fn set_ad_permission_pre_action(&mut self) -> Result<(), Fault> {
        for col in ["SendAsPermissionsAdded", "SendAsPermissionsRemoved"] {
            let v = self.input.get(col);
            let list = V::List(self.guids_to_principals(&v).await?.into_iter().map(V::Str).collect());
            self.input.set(col, list.clone());
            if let Some(r) = self.rows.first_mut() {
                r.set(col, list);
            }
        }
        Ok(())
    }

    /// `SetMailboxPermissionPreAction` with `SetPermissionsHelper`: the principals to add and remove, and which of them already hold an
    /// explicit deny (added) or an explicit or inherited allow (removed) of Full Access.
    pub(super) async fn set_mailbox_permission_pre_action(&mut self) -> Result<(), Fault> {
        let add = self.input.get("FullAccessPermissionsAdded");
        let remove = self.input.get("FullAccessPermissionsRemoved");
        let to_add = self.guids_to_principals(&add).await?;
        let to_remove = self.guids_to_principals(&remove).await?;
        let mut explicit_deny: Vec<(String, V)> = to_add.iter().map(|s| (s.clone(), V::Bool(false))).collect();
        let mut explicit_allow: Vec<(String, V)> = to_remove.iter().map(|s| (s.clone(), V::Bool(false))).collect();
        let mut inherited_allow = explicit_allow.clone();
        for e in self.permission_entries("MailboxPermissions") {
            let user = field(&e, "User").map(V::to_text).unwrap_or_default();
            if is_self(&user) {
                continue;
            }
            let Some((guid, _)) = self.recipient_guid(&user).await else { continue };
            let (deny, inherited) = (flag(&e, "Deny"), flag(&e, "IsInherited"));
            let set = |m: &mut Vec<(String, V)>| {
                if let Some(c) = m.iter_mut().find(|(k, _)| *k == guid) {
                    c.1 = V::Bool(true);
                }
            };
            if explicit_deny.iter().any(|(k, _)| *k == guid) {
                if deny && !inherited && is_full_access(&e) {
                    set(&mut explicit_deny);
                }
            } else if to_remove.contains(&guid) && is_full_access(&e) && !deny {
                if inherited {
                    set(&mut inherited_allow);
                } else {
                    set(&mut explicit_allow);
                }
            }
        }
        let list = |v: Vec<String>| V::List(v.into_iter().map(V::Str).collect());
        let cols = [
            ("FullAccessPermissionsAdded", list(to_add)),
            ("FullAccessPermissionsRemoved", list(to_remove)),
            ("hasExplicitDenyForAdded", V::Obj(explicit_deny)),
            ("hasExplicitAllowForRemoved", V::Obj(explicit_allow)),
            ("hasInheritedAllowForRemoved", V::Obj(inherited_allow)),
        ];
        for (c, v) in cols {
            self.input.set(c, v.clone());
            if let Some(r) = self.rows.first_mut() {
                r.set(c, v);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ace(user: &str, deny: bool, rights: &[&str], ext: &[&str]) -> Obj {
        let l = |a: &[&str]| V::List(a.iter().map(|s| V::Str((*s).to_owned())).collect());
        vec![("User".into(), V::Str(user.into())), ("Deny".into(), V::Bool(deny)), ("AccessRights".into(), l(rights)), ("ExtendedRights".into(), l(ext))]
    }

    #[test]
    fn a_user_is_listed_once_and_a_deny_wins() {
        let entries = vec![
            ace("D\\a", false, &["FullAccess"], &[]),
            ace("D\\a", false, &["FullAccess"], &[]),
            ace("D\\b", true, &["FullAccess"], &[]),
            ace("D\\b", false, &["FullAccess"], &[]),
            ace("D\\c", false, &["ReadPermission"], &[]),
            ace("D\\d", false, &["FullAccess", "ReadPermission"], &[]),
        ];
        assert_eq!(permission_users(&entries, is_full_access, None), ["D\\a", "D\\d"]);
        // The master account of a linked mailbox is not a delegate.
        assert_eq!(permission_users(&entries, is_full_access, Some("D\\a")), ["D\\d"]);
        let sa = vec![ace("D\\a", false, &[], &["Send-As"]), ace("D\\b", false, &[], &["Receive-As"]), ace("D\\c", false, &[], &["send-as"])];
        assert_eq!(permission_users(&sa, is_send_as, None), ["D\\a", "D\\c"]);
    }
}
