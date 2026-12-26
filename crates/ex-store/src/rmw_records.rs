//! The writes of [`crate::rmw`] for settings that are not one JSON value: several `dir_meta` keys, table rows and
//! attribute lists. Each applies only what the writer changed, inside one write transaction.

use serde_json::{Map, Value};

use crate::directory::{attr_value_limit, valid_attr_name};
use crate::quota::{DatabaseDefaults, db_keys};
use crate::{
    AdfsConfig, AuthPolicyRec, AuthServerRec, BookingPolicy, Error, GroupList, Loaded, MailTipsOrg, OAuthOrgRec, OwaVdirAuth, Result,
    Shape, Source, Store, Trustee,
};

/// Whose attribute table [`Store::change_attr_list`] writes.
#[derive(Debug, Clone, Copy)]
pub enum AttrOwner {
    Account(i64),
    Group(i64),
    Contact(i64),
}

/// `current` with the values removed and added that lead from `base` to `new`.
fn merged_list<T: PartialEq + Clone>(base: &[T], current: &[T], new: &[T]) -> Vec<T> {
    let mut out: Vec<T> = current.iter().filter(|x| !base.contains(x) || new.contains(x)).cloned().collect();
    for x in new.iter().filter(|x| !base.contains(x)) {
        if !out.contains(x) {
            out.push(x.clone());
        }
    }
    out
}

impl Store {
    /// Stores a per-mailbox JSON object that was read as `before` and changed to `after`, applying the changes to what is
    /// stored now. `replaced` names the lists the client gave as a whole.
    pub async fn save_config_object(
        &self,
        account_id: i64,
        key: &str,
        before: Map<String, Value>,
        after: Map<String, Value>,
        shape: Shape,
        replaced: &[&str],
    ) -> Result<()> {
        self.save_config_object_limited(account_id, key, before, after, shape, replaced, &[]).await
    }

    /// [`Store::save_config_object`] where `limits` (`(property, most entries, refusal)`) bound lists: the writer checked
    /// its own list, but what another one added meanwhile counts too.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_config_object_limited(
        &self,
        account_id: i64,
        key: &str,
        before: Map<String, Value>,
        after: Map<String, Value>,
        shape: Shape,
        replaced: &[&str],
        limits: &[(&str, usize, &str)],
    ) -> Result<()> {
        let mut loaded = Loaded::new(Value::Object(after), &Value::Object(Map::new()));
        loaded.read_as(Value::Object(before));
        for property in replaced {
            loaded.replaced(&format!("/{property}"));
        }
        self.update_config(account_id, key, |current| {
            let len = |v: Option<&Value>, k: &str| v.and_then(|v| v.get(k)).and_then(Value::as_array).map_or(0, Vec::len);
            let empty = Value::Object(Map::new());
            let merged = loaded.merged_with(current.clone().filter(Value::is_object).unwrap_or(empty), shape)?;
            for (property, most, refusal) in limits {
                let count = len(Some(&merged), property);
                if count > *most && count > len(current.as_ref(), property) {
                    return Err(Error::Refused((*refusal).to_owned()));
                }
            }
            Ok(Some(Some(merged)))
        })
        .await
    }

    /// The junk e-mail lists (`JunkEmailCollection`): the changes of one writer, within the most entries a list holds.
    pub async fn save_junk_config(&self, account_id: i64, key: &str, before: Map<String, Value>, after: Map<String, Value>, replaced: &[&str]) -> Result<()> {
        const LIMITS: [(&str, usize, &str); 3] = [
            ("BlockedSendersAndDomains", 65535, "The list of Blocked Senders is too long."),
            ("TrustedSendersAndDomains", 1024, "The list of Safe Senders is too long."),
            ("TrustedRecipientsAndDomains", 1024, "The list of Safe Recipients is too long."),
        ];
        self.save_config_object_limited(account_id, key, before, after, Shape::Record(&[]), replaced, &LIMITS).await
    }

    /// [`Store::set_group_list`] for a writer that read `base` and wants `new` (`@{Add=..;Remove=..}`): the difference
    /// is applied to the list stored now, row by row in one transaction.
    pub async fn change_group_list(&self, group_id: i64, list: GroupList, base: &[Trustee], new: &[Trustee]) -> Result<()> {
        self.group(group_id).await?;
        let mut added = Vec::new();
        for t in new.iter().filter(|t| !base.contains(t)) {
            added.push(self.checked_list_trustee(*t).await?);
        }
        let mut removed = Vec::new();
        for t in base.iter().filter(|t| !new.contains(t)) {
            removed.push(t.columns());
        }
        let mut tx = self.begin_write().await?;
        for (kind, id) in removed {
            sqlx::query("DELETE FROM dir_group_sender WHERE group_id = ? AND list = ? AND trustee_kind = ? AND trustee_id = ?")
                .bind(group_id)
                .bind(list.as_str())
                .bind(kind)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        for (kind, id) in added {
            sqlx::query("INSERT INTO dir_group_sender (group_id, list, trustee_kind, trustee_id) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING")
                .bind(group_id)
                .bind(list.as_str())
                .bind(kind)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        self.dir_touched().await;
        Ok(())
    }

    /// Changes a multivalued attribute kept as one text (joined with `separator`, or a JSON array of strings without
    /// one): what led from `base` to `new` is applied to the values stored now.
    pub async fn change_attr_list(&self, owner: AttrOwner, name: &str, base: &str, new: &str, separator: Option<char>, most: Option<(usize, &str)>) -> Result<()> {
        let split = |s: &str| match separator {
            Some(c) => s.split(c).filter(|v| !v.is_empty()).map(str::to_owned).collect::<Vec<_>>(),
            None => serde_json::from_str(s).unwrap_or_default(),
        };
        let (table, column, id) = match owner {
            AttrOwner::Account(id) => ("account_attr", "account_id", id),
            AttrOwner::Group(id) => ("dir_group_attr", "group_id", id),
            AttrOwner::Contact(id) => ("dir_contact_attr", "contact_id", id),
        };
        let mut tx = self.begin_write().await?;
        let current: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT value FROM {table} WHERE {column} = ? AND name = ?")))
            .bind(id)
            .bind(name)
            .fetch_optional(&mut *tx)
            .await?;
        let values = merged_list(&split(base), &split(current.as_deref().unwrap_or_default()), &split(new));
        if let Some((most, refusal)) = most
            && values.len() > most
            && values.len() > split(current.as_deref().unwrap_or_default()).len()
        {
            return Err(Error::Refused(refusal.to_owned()));
        }
        let text = match separator {
            _ if values.is_empty() => String::new(),
            Some(c) => values.join(&c.to_string()),
            None => serde_json::to_string(&values)?,
        };
        if text.is_empty() {
            sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table} WHERE {column} = ? AND name = ?")))
                .bind(id)
                .bind(name)
                .execute(&mut *tx)
                .await?;
        } else {
            if !valid_attr_name(name) || text.len() > attr_value_limit(name) {
                return Err(Error::Invalid(format!("invalid attribute {name}")));
            }
            let source = match owner {
                AttrOwner::Account(_) => (", source", ", ?", ", source = excluded.source"),
                _ => ("", "", ""),
            };
            let sql = format!(
                "INSERT INTO {table} ({column}, name, value{}) VALUES (?, ?, ?{}) ON CONFLICT ({column}, name) DO UPDATE SET value = excluded.value{}",
                source.0, source.1, source.2
            );
            let mut query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(id).bind(name).bind(&text);
            if matches!(owner, AttrOwner::Account(_)) {
                query = query.bind(Source::Local.as_str());
            }
            query.execute(&mut *tx).await?;
        }
        tx.commit().await?;
        self.dir_touched().await;
        Ok(())
    }
}

impl Store {
    /// Writes the database defaults that differ from `before`.
    pub async fn change_database_defaults(&self, before: &DatabaseDefaults, after: &DatabaseDefaults) -> Result<()> {
        let limits = [
            (db_keys::ISSUE_WARNING, before.issue_warning, after.issue_warning),
            (db_keys::PROHIBIT_SEND, before.prohibit_send, after.prohibit_send),
            (db_keys::PROHIBIT_SEND_RECEIVE, before.prohibit_send_receive, after.prohibit_send_receive),
            (db_keys::RECOVERABLE_ITEMS, before.recoverable_items, after.recoverable_items),
            (db_keys::RECOVERABLE_ITEMS_WARNING, before.recoverable_items_warning, after.recoverable_items_warning),
        ];
        for (key, old, new) in limits {
            if old != new {
                self.set_dir_meta(key, Some(&new.to_attr())).await?;
            }
        }
        for (key, old, new) in [
            (db_keys::DELETED_ITEM_RETENTION, before.deleted_item_retention, after.deleted_item_retention),
            (db_keys::MAILBOX_RETENTION, before.mailbox_retention, after.mailbox_retention),
        ] {
            if old != new {
                self.set_dir_meta(key, Some(&new.as_secs().to_string())).await?;
            }
        }
        Ok(())
    }

    /// Writes the MailTips settings that differ from `before`.
    pub async fn change_mailtips_org(&self, before: &MailTipsOrg, after: &MailTipsOrg) -> Result<()> {
        self.update_dir_meta(crate::mailtips::KEY, |current| {
            let mut c = current.as_deref().and_then(MailTipsOrg::decode).unwrap_or_default();
            macro_rules! changed {
                ($($f:ident),*) => { $( if before.$f != after.$f { c.$f = after.$f; } )* };
            }
            changed!(all_tips_enabled, external_recipients_tips_enabled, group_metrics_enabled, large_audience_threshold, mailbox_sourced_tips_enabled);
            Ok(Some(Some(c.encode())))
        })
        .await
    }

    /// Writes the authentication flags of the OWA virtual directory that differ from `before`.
    pub async fn change_owa_vdir_auth(&self, before: &OwaVdirAuth, after: &OwaVdirAuth) -> Result<()> {
        for (name, old, new) in [
            ("adfs", before.adfs, after.adfs),
            ("forms", before.forms, after.forms),
            ("basic", before.basic, after.basic),
            ("windows", before.windows, after.windows),
            ("oauth", before.oauth, after.oauth),
        ] {
            if old != new {
                self.set_dir_meta(&format!("{}{name}", crate::adfs::VDIR), new.map(|b| if b { "True" } else { "False" })).await?;
            }
        }
        Ok(())
    }

    /// Writes the AD FS settings that differ from `before`. The two lists are multivalued: `replaced_*` says the
    /// parameter gave the whole list.
    pub async fn change_adfs_config(&self, before: &AdfsConfig, after: &AdfsConfig, replaced_audiences: bool, replaced_thumbprints: bool) -> Result<()> {
        if before.issuer != after.issuer {
            self.set_dir_meta(crate::adfs::ISSUER, after.issuer.as_deref()).await?;
        }
        if before.encrypt_thumbprint != after.encrypt_thumbprint {
            self.set_dir_meta(crate::adfs::ENCRYPT_THUMBPRINT, after.encrypt_thumbprint.as_deref()).await?;
        }
        for (key, old, new, replaced) in [
            (crate::adfs::AUDIENCES, &before.audience_uris, &after.audience_uris, replaced_audiences),
            (crate::adfs::SIGN_THUMBPRINTS, &before.sign_thumbprints, &after.sign_thumbprints, replaced_thumbprints),
        ] {
            if old == new && !replaced {
                continue;
            }
            self.update_dir_meta(key, |current| {
                let stored: Vec<String> = current.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
                let list = if replaced { new.clone() } else { merged_list(old, &stored, new) };
                Ok(Some((!list.is_empty()).then(|| serde_json::to_string(&list)).transpose()?))
            })
            .await?;
        }
        Ok(())
    }

    /// The booking policy `loaded` was read as, with its changes applied to what is stored now.
    pub async fn save_booking_policy(&self, account_id: i64, loaded: &Loaded<BookingPolicy>) -> Result<()> {
        self.account(account_id).await?;
        let mut tx = self.begin_write().await?;
        let current: Option<String> = sqlx::query_scalar("SELECT policy FROM booking_policy WHERE account_id = ?")
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await?;
        let policy = match current {
            Some(json) => loaded.merged_with(serde_json::from_str(&json)?, Shape::Record(&[]))?,
            None => (**loaded).clone(),
        };
        policy.validate()?;
        sqlx::query("INSERT INTO booking_policy (account_id, policy) VALUES (?, ?) ON CONFLICT (account_id) DO UPDATE SET policy = excluded.policy")
            .bind(account_id)
            .bind(serde_json::to_string(&policy)?)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.dir_touched().await;
        Ok(())
    }

    /// The Auth Servers, to be changed and given to [`Store::save_auth_servers`].
    pub async fn edit_auth_servers(&self) -> Result<Loaded<Vec<AuthServerRec>>> {
        Ok(Loaded::read(self.auth_servers().await?))
    }

    pub async fn save_auth_servers(&self, all: &Loaded<Vec<AuthServerRec>>) -> Result<()> {
        self.save_dir_meta(crate::oauth::AUTH_SERVERS, all, NAMED, Some(&Vec::new())).await?;
        self.bump_oauth_revision().await
    }

    /// The authentication policies, to be changed and given to [`Store::save_auth_policies`].
    pub async fn edit_auth_policies(&self) -> Result<Loaded<Vec<AuthPolicyRec>>> {
        Ok(Loaded::read(self.auth_policies().await?))
    }

    pub async fn save_auth_policies(&self, all: &Loaded<Vec<AuthPolicyRec>>) -> Result<()> {
        self.save_dir_meta(crate::oauth::AUTH_POLICIES, all, NAMED, Some(&Vec::new())).await?;
        self.bump_oauth_revision().await
    }

    /// The organization's OAuth settings, to be changed and given to [`Store::save_oauth_org`].
    pub async fn edit_oauth_org(&self) -> Result<Loaded<OAuthOrgRec>> {
        Ok(Loaded::read(self.oauth_org().await?))
    }

    pub async fn save_oauth_org(&self, org: &Loaded<OAuthOrgRec>) -> Result<()> {
        self.save_dir_meta(crate::oauth::ORG, org, Shape::Record(&[]), Some(&OAuthOrgRec::default())).await?;
        self.bump_oauth_revision().await
    }
}

const NAMED: Shape = Shape::Objects { id: "name", name: Some("name"), item: &Shape::Record(&[]) };
