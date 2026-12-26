//! Inbox rules: the per-folder rule table of MS-OXORULE. The condition and the actions are the client's wire forms
//! (`RestrictionData`, `RuleActions`); `ex-rules` parses them, this module only keeps them.

use crate::error::{Error, Result};
use crate::store::{Store, next_modseq};

/// One rule of a folder.
#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct RuleRow {
    /// PidTagRuleId; 0 for a rule that is not stored yet.
    pub id: i64,
    pub folder_id: i64,
    pub sequence: i32,
    /// PidTagRuleState (`RuleStateFlags`).
    pub state: i32,
    pub user_flags: i32,
    pub level: i32,
    pub provider: String,
    pub name: String,
    pub provider_data: Vec<u8>,
    /// PidTagRuleCondition (a restriction); `None` when the rule has none.
    pub condition: Option<Vec<u8>>,
    /// PidTagRuleActions.
    pub actions: Option<Vec<u8>>,
}

impl Store {
    /// The rules of a folder, in evaluation order (ascending sequence, ties by id).
    pub async fn rules(&self, account_id: i64, folder_id: i64) -> Result<Vec<RuleRow>> {
        Ok(sqlx::query_as("SELECT id, folder_id, sequence, state, user_flags, level, provider, name, provider_data, condition, actions FROM rule WHERE account_id = ? AND folder_id = ? ORDER BY sequence, id")
            .bind(account_id)
            .bind(folder_id)
            .fetch_all(self.pool())
            .await?)
    }

    /// Folders of the mailbox that have at least one rule (PidTagHasRules).
    pub async fn folders_with_rules(&self, account_id: i64) -> Result<Vec<i64>> {
        Ok(
            sqlx::query_scalar("SELECT DISTINCT folder_id FROM rule WHERE account_id = ?")
                .bind(account_id)
                .fetch_all(self.pool())
                .await?,
        )
    }

    /// Applies a RopModifyRules request in one transaction. `replace` first drops every rule of the folder; a row of
    /// `upserts` with `id == 0` is added, otherwise it replaces the stored rule (`Error::NotFound` if there is none);
    /// `removes` lists rule ids to delete (`Error::NotFound` for an unknown one). Returns the ids of the upserted rows.
    pub async fn apply_rules(
        &self,
        account_id: i64,
        folder_id: i64,
        replace: bool,
        upserts: &[RuleRow],
        removes: &[i64],
    ) -> Result<Vec<i64>> {
        self.folder(account_id, folder_id).await?;
        let mut tx = self.begin_write().await?;
        if replace {
            sqlx::query("DELETE FROM rule WHERE account_id = ? AND folder_id = ?")
                .bind(account_id)
                .bind(folder_id)
                .execute(&mut *tx)
                .await?;
        }
        let mut ids = Vec::with_capacity(upserts.len());
        for r in upserts {
            if r.id == 0 {
                let id: i64 = sqlx::query_scalar(
                    "INSERT INTO rule (account_id, folder_id, sequence, state, user_flags, level, provider, name, provider_data, condition, actions) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
                )
                .bind(account_id)
                .bind(folder_id)
                .bind(r.sequence)
                .bind(r.state)
                .bind(r.user_flags)
                .bind(r.level)
                .bind(&r.provider)
                .bind(&r.name)
                .bind(&r.provider_data)
                .bind(r.condition.as_deref())
                .bind(r.actions.as_deref())
                .fetch_one(&mut *tx)
                .await?;
                ids.push(id);
            } else {
                let n = sqlx::query(
                    "UPDATE rule SET sequence = ?, state = ?, user_flags = ?, level = ?, provider = ?, name = ?, provider_data = ?, condition = ?, actions = ? \
                     WHERE account_id = ? AND folder_id = ? AND id = ?",
                )
                .bind(r.sequence)
                .bind(r.state)
                .bind(r.user_flags)
                .bind(r.level)
                .bind(&r.provider)
                .bind(&r.name)
                .bind(&r.provider_data)
                .bind(r.condition.as_deref())
                .bind(r.actions.as_deref())
                .bind(account_id)
                .bind(folder_id)
                .bind(r.id)
                .execute(&mut *tx)
                .await?
                .rows_affected();
                if n == 0 {
                    return Err(Error::NotFound);
                }
                ids.push(r.id);
            }
        }
        for id in removes {
            let n =
                sqlx::query("DELETE FROM rule WHERE account_id = ? AND folder_id = ? AND id = ?")
                    .bind(account_id)
                    .bind(folder_id)
                    .bind(id)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
            if n == 0 {
                return Err(Error::NotFound);
            }
        }
        let modseq = next_modseq(&mut tx, account_id).await?;
        tx.commit().await?;
        self.notify(account_id, Some(folder_id), modseq);
        Ok(ids)
    }

    /// Sets the state of one rule (delivery marks a failing rule in error and disables it).
    pub async fn set_rule_state(
        &self,
        account_id: i64,
        folder_id: i64,
        rule_id: i64,
        state: i32,
    ) -> Result<()> {
        sqlx::query("UPDATE rule SET state = ? WHERE account_id = ? AND folder_id = ? AND id = ?")
            .bind(state)
            .bind(account_id)
            .bind(folder_id)
            .bind(rule_id)
            .execute(self.writer())
            .await?;
        Ok(())
    }
}
