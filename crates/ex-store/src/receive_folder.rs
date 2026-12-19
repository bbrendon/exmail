//! The receive-folder table of a mailbox: which folder a message of a class is delivered to (MAPI RopSetReceiveFolder,
//! RopGetReceiveFolder, RopGetReceiveFolderTable).
//!
//! The class is stored upper-cased (`ToUpperInvariant`), a lookup picks the longest stored
//! class that is a prefix of the asked one at a `.` boundary (`ReceiveFolderMessageClassMatch`; the empty class matches
//! everything with length 0), and a new mailbox gets "" / "IPM" / "REPORT.IPM" -> Inbox and "IPC" -> root
//! (`MapiMailbox.CreateSystemFolders`).

use chrono::{DateTime, Utc};
use sqlx::{Sqlite, Transaction};

use crate::error::{Error, Result};
use crate::store::Store;

/// One row of the table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiveFolderEntry {
    /// The stored (upper-case) message class prefix; empty for the catch-all row.
    pub message_class: String,
    /// The folder row id.
    pub folder_id: i64,
    /// `LastModificationTime`.
    pub modified: DateTime<Utc>,
}

fn class_match(stored: &str, asked: &str) -> i64 {
    if stored.is_empty() {
        return 0;
    }
    let (s, a) = (stored.as_bytes(), asked.as_bytes());
    if a.len() >= s.len()
        && a[..s.len()].eq_ignore_ascii_case(s)
        && (a.len() == s.len() || a[s.len()] == b'.')
    {
        s.len() as i64
    } else {
        -1
    }
}

/// Creates the default rows of an account that has none (a mailbox made before the table existed, or a new one): "", "IPM"
/// and "REPORT.IPM" -> Inbox, "IPC" -> the root folder. Called from `ensure_special_folders_tx`.
pub(crate) async fn seed_defaults_tx(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: i64,
) -> Result<()> {
    let have: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM receive_folder WHERE account_id = ?")
        .bind(account_id)
        .fetch_one(&mut **tx)
        .await?;
    if have > 0 {
        return Ok(());
    }
    let now = Utc::now().timestamp_millis();
    for (class, role) in [
        ("", "inbox"),
        ("IPM", "inbox"),
        ("REPORT.IPM", "inbox"),
        ("IPC", "root"),
    ] {
        sqlx::query(
            "INSERT OR IGNORE INTO receive_folder (account_id, message_class, folder_id, modified) \
             SELECT ?, ?, id, ? FROM folder WHERE account_id = ? AND role = ? AND deleted = 0",
        )
        .bind(account_id)
        .bind(class)
        .bind(now)
        .bind(account_id)
        .bind(role)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

impl Store {
    /// Every row of the mailbox's receive-folder table in primary-key (binary class) order, which is the order
    /// RopGetReceiveFolderTable lists. Rows whose folder no longer exists are left out.
    pub async fn receive_folders(&self, account_id: i64) -> Result<Vec<ReceiveFolderEntry>> {
        let rows: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT r.message_class, r.folder_id, r.modified FROM receive_folder r JOIN folder f ON f.id = r.folder_id \
             WHERE r.account_id = ? AND f.deleted = 0 ORDER BY r.message_class",
        )
        .bind(account_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(message_class, folder_id, ms)| ReceiveFolderEntry {
                message_class,
                folder_id,
                modified: DateTime::from_timestamp_millis(ms).unwrap_or_default(),
            })
            .collect())
    }

    /// The receive folder of a message class: the longest stored class that prefixes it (case-insensitive, at a `.`
    /// boundary); `None` when nothing matches.
    pub async fn receive_folder(
        &self,
        account_id: i64,
        message_class: &str,
    ) -> Result<Option<ReceiveFolderEntry>> {
        let mut best: Option<(i64, ReceiveFolderEntry)> = None;
        for e in self.receive_folders(account_id).await? {
            let m = class_match(&e.message_class, message_class);
            if m >= 0 && best.as_ref().is_none_or(|(b, _)| m > *b) {
                best = Some((m, e));
            }
        }
        Ok(best.map(|(_, e)| e))
    }

    /// Sets (`Some(folder)`) or removes (`None`, a zero folder id) the receive folder of a class. The callers have validated the class.
    pub async fn set_receive_folder(
        &self,
        account_id: i64,
        message_class: &str,
        folder_id: Option<i64>,
    ) -> Result<()> {
        let class = message_class.to_ascii_uppercase();
        let mut tx = self.begin_write().await?;
        let current: Option<i64> = sqlx::query_scalar(
            "SELECT folder_id FROM receive_folder WHERE account_id = ? AND message_class = ?",
        )
        .bind(account_id)
        .bind(&class)
        .fetch_optional(&mut *tx)
        .await?;
        match (folder_id, current) {
            (Some(f), Some(c)) if f == c => return Ok(()),
            (None, Some(_)) => {
                sqlx::query(
                    "DELETE FROM receive_folder WHERE account_id = ? AND message_class = ?",
                )
                .bind(account_id)
                .bind(&class)
                .execute(&mut *tx)
                .await?;
            }
            (None, None) => return Ok(()),
            (Some(f), _) => {
                let exists: Option<i64> = sqlx::query_scalar(
                    "SELECT id FROM folder WHERE id = ? AND account_id = ? AND deleted = 0",
                )
                .bind(f)
                .bind(account_id)
                .fetch_optional(&mut *tx)
                .await?;
                if exists.is_none() {
                    return Err(Error::NotFound);
                }
                sqlx::query(
                    "INSERT INTO receive_folder (account_id, message_class, folder_id, modified) VALUES (?, ?, ?, ?) \
                     ON CONFLICT (account_id, message_class) DO UPDATE SET folder_id = excluded.folder_id, modified = excluded.modified",
                )
                .bind(account_id)
                .bind(&class)
                .bind(f)
                .bind(Utc::now().timestamp_millis())
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Whether any class delivers to the folder.
    pub async fn is_receive_folder(&self, account_id: i64, folder_id: i64) -> Result<bool> {
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM receive_folder WHERE account_id = ? AND folder_id = ?",
        )
        .bind(account_id)
        .bind(folder_id)
        .fetch_one(self.pool())
        .await?;
        Ok(n > 0)
    }
}
