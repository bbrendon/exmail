//! Per-mailbox migration state (SQLite): folder mapping with sync states, source item id -> target item id,
//! and items that could not be copied. Makes passes incremental, idempotent and resumable.

use sqlx::{
    Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRow {
    pub src_id: String,
    pub tgt_id: i64,
    pub path: String,
    pub class: String,
    pub parent_src: Option<String>,
    /// `SyncFolderItems` state ("" before the first pass).
    pub sync_state: String,
    pub role: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ItemRow {
    pub src_id: String,
    pub folder_src: String,
    pub tgt_id: i64,
    pub change_key: String,
    pub kind: String,
    /// Revision of the conversion that wrote the target item (0: written before revisions were recorded, or not versioned).
    pub conv_rev: i64,
    /// `modseq` of the target item right after this tool wrote it (0: not recorded). The item has not been changed on
    /// the target since while its `modseq` is still this value.
    pub tgt_modseq: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub src_id: String,
    pub folder_src: String,
    pub subject: String,
    pub reason: String,
    pub attempts: i64,
}

/// An imported inbox rule: the source `RuleId`, the target rule id and the fingerprint of what was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleMap {
    pub src_id: String,
    pub tgt_id: i64,
    pub fingerprint: String,
}

/// A copied associated message (folder view, configuration message ...): source item id, the source folder it is in, the
/// target item and the fingerprint of what was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaiMap {
    pub src_id: String,
    pub folder_src: String,
    pub tgt_id: i64,
    pub fingerprint: String,
}

#[derive(Clone)]
pub struct State {
    pool: SqlitePool,
}

type R<T> = Result<T, sqlx::Error>;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS folder (
    src_id TEXT PRIMARY KEY, tgt_id INTEGER NOT NULL, path TEXT NOT NULL, class TEXT NOT NULL,
    parent_src TEXT, sync_state TEXT NOT NULL DEFAULT '', role TEXT);
CREATE TABLE IF NOT EXISTS item (
    src_id TEXT PRIMARY KEY, folder_src TEXT NOT NULL, tgt_id INTEGER NOT NULL, change_key TEXT NOT NULL DEFAULT '', kind TEXT NOT NULL DEFAULT '',
    conv_rev INTEGER NOT NULL DEFAULT 0, tgt_modseq INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS item_folder ON item (folder_src);
CREATE TABLE IF NOT EXISTS problem (
    src_id TEXT PRIMARY KEY, folder_src TEXT NOT NULL, subject TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 1);
CREATE TABLE IF NOT EXISTS rule (
    src_id TEXT PRIMARY KEY, tgt_id INTEGER NOT NULL, fingerprint TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS fai (
    src_id TEXT PRIMARY KEY, folder_src TEXT NOT NULL, tgt_id INTEGER NOT NULL, fingerprint TEXT NOT NULL);
";

impl State {
    /// Opens (creating) the state database; `None` gives a throw-away in-memory one (dry runs).
    pub async fn open(path: Option<&Path>) -> R<Self> {
        let pool = match path {
            Some(p) => {
                let opts = SqliteConnectOptions::new()
                    .filename(p)
                    .create_if_missing(true)
                    .journal_mode(SqliteJournalMode::Wal)
                    .synchronous(SqliteSynchronous::Normal)
                    .busy_timeout(std::time::Duration::from_secs(30));
                SqlitePoolOptions::new().max_connections(2).connect_with(opts).await?
            }
            None => {
                // An in-memory database lives only as long as its one connection: the pool must never close it
                // (sqlx's default idle timeout of 10 min and max lifetime of 30 min would hand a long dry run a new,
                // empty database: "no such table").
                let opts = SqliteConnectOptions::new().in_memory(true);
                SqlitePoolOptions::new()
                    .max_connections(1)
                    .min_connections(1)
                    .idle_timeout(None)
                    .max_lifetime(None)
                    .connect_with(opts)
                    .await?
            }
        };
        sqlx::raw_sql(SCHEMA).execute(&pool).await?;
        // A state database of an older version has an `item` table without the revision columns.
        let have: Vec<String> = sqlx::query("SELECT name FROM pragma_table_info('item')").fetch_all(&pool).await?.iter().map(|r| r.get(0)).collect();
        for (col, sql) in [
            ("conv_rev", "ALTER TABLE item ADD COLUMN conv_rev INTEGER NOT NULL DEFAULT 0"),
            ("tgt_modseq", "ALTER TABLE item ADD COLUMN tgt_modseq INTEGER NOT NULL DEFAULT 0"),
        ] {
            if !have.iter().any(|h| h == col) {
                sqlx::raw_sql(sql).execute(&pool).await?;
            }
        }
        Ok(Self { pool })
    }

    /// Closes the database (checkpoints the WAL), so the file can be renamed.
    pub async fn close(&self) {
        self.pool.close().await;
    }

    pub async fn meta(&self, key: &str) -> R<Option<String>> {
        Ok(sqlx::query("SELECT value FROM meta WHERE key = ?").bind(key).fetch_optional(&self.pool).await?.map(|r| r.get(0)))
    }

    pub async fn set_meta(&self, key: &str, value: &str) -> R<()> {
        sqlx::query("INSERT INTO meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value").bind(key).bind(value).execute(&self.pool).await?;
        Ok(())
    }

    // ------------------------------------------------------------------ folders

    fn folder_row(r: &sqlx::sqlite::SqliteRow) -> FolderRow {
        FolderRow {
            src_id: r.get("src_id"),
            tgt_id: r.get("tgt_id"),
            path: r.get("path"),
            class: r.get("class"),
            parent_src: r.get("parent_src"),
            sync_state: r.get("sync_state"),
            role: r.get("role"),
        }
    }

    pub async fn folder(&self, src_id: &str) -> R<Option<FolderRow>> {
        Ok(sqlx::query("SELECT * FROM folder WHERE src_id = ?").bind(src_id).fetch_optional(&self.pool).await?.as_ref().map(Self::folder_row))
    }

    pub async fn folders(&self) -> R<Vec<FolderRow>> {
        Ok(sqlx::query("SELECT * FROM folder ORDER BY path").fetch_all(&self.pool).await?.iter().map(Self::folder_row).collect())
    }

    /// Adds or updates the mapping of a folder; the sync state of an existing row is kept.
    pub async fn put_folder(&self, f: &FolderRow) -> R<()> {
        sqlx::query(
            "INSERT INTO folder (src_id, tgt_id, path, class, parent_src, sync_state, role) VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(src_id) DO UPDATE SET tgt_id = excluded.tgt_id, path = excluded.path, class = excluded.class, parent_src = excluded.parent_src, role = excluded.role",
        )
        .bind(&f.src_id)
        .bind(f.tgt_id)
        .bind(&f.path)
        .bind(&f.class)
        .bind(&f.parent_src)
        .bind(&f.sync_state)
        .bind(&f.role)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_folder_state(&self, src_id: &str, state: &str) -> R<()> {
        sqlx::query("UPDATE folder SET sync_state = ? WHERE src_id = ?").bind(state).bind(src_id).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn delete_folder(&self, src_id: &str) -> R<()> {
        sqlx::query("DELETE FROM item WHERE folder_src = ?").bind(src_id).execute(&self.pool).await?;
        sqlx::query("DELETE FROM problem WHERE folder_src = ?").bind(src_id).execute(&self.pool).await?;
        sqlx::query("DELETE FROM folder WHERE src_id = ?").bind(src_id).execute(&self.pool).await?;
        Ok(())
    }

    // ------------------------------------------------------------------ items

    fn item_row(r: &sqlx::sqlite::SqliteRow) -> ItemRow {
        ItemRow {
            src_id: r.get("src_id"),
            folder_src: r.get("folder_src"),
            tgt_id: r.get("tgt_id"),
            change_key: r.get("change_key"),
            kind: r.get("kind"),
            conv_rev: r.get("conv_rev"),
            tgt_modseq: r.get("tgt_modseq"),
        }
    }

    pub async fn item(&self, src_id: &str) -> R<Option<ItemRow>> {
        Ok(sqlx::query("SELECT * FROM item WHERE src_id = ?").bind(src_id).fetch_optional(&self.pool).await?.as_ref().map(Self::item_row))
    }

    pub async fn put_item(&self, i: &ItemRow) -> R<()> {
        sqlx::query(
            "INSERT INTO item (src_id, folder_src, tgt_id, change_key, kind, conv_rev, tgt_modseq) VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(src_id) DO UPDATE SET folder_src = excluded.folder_src, tgt_id = excluded.tgt_id, change_key = excluded.change_key, kind = excluded.kind, \
             conv_rev = excluded.conv_rev, tgt_modseq = excluded.tgt_modseq",
        )
        .bind(&i.src_id)
        .bind(&i.folder_src)
        .bind(i.tgt_id)
        .bind(&i.change_key)
        .bind(&i.kind)
        .bind(i.conv_rev)
        .bind(i.tgt_modseq)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Items of `kind` in a folder whose target item was written by a conversion older than `rev`.
    pub async fn items_below_rev(&self, folder_src: &str, kind: &str, rev: i64) -> R<Vec<ItemRow>> {
        Ok(sqlx::query("SELECT * FROM item WHERE folder_src = ? AND kind = ? AND tgt_id > 0 AND conv_rev < ? ORDER BY src_id")
            .bind(folder_src)
            .bind(kind)
            .bind(rev)
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(Self::item_row)
            .collect())
    }

    /// Distribution lists of a folder that were only exported (an older version), not written as items.
    pub async fn unwritten_distlists(&self, folder_src: &str) -> R<Vec<ItemRow>> {
        Ok(sqlx::query("SELECT * FROM item WHERE folder_src = ? AND kind = 'distlist' AND tgt_id = 0 ORDER BY src_id").bind(folder_src).fetch_all(&self.pool).await?.iter().map(Self::item_row).collect())
    }

    pub async fn delete_item(&self, src_id: &str) -> R<()> {
        sqlx::query("DELETE FROM item WHERE src_id = ?").bind(src_id).execute(&self.pool).await?;
        Ok(())
    }

    /// Whether some source item is already mapped to this target item.
    pub async fn has_target(&self, tgt_id: i64) -> R<bool> {
        Ok(sqlx::query("SELECT 1 FROM item WHERE tgt_id = ? LIMIT 1").bind(tgt_id).fetch_optional(&self.pool).await?.is_some())
    }

    /// Items tracked without a target item (distribution lists).
    pub async fn count_unmapped(&self, folder_src: &str) -> R<i64> {
        Ok(sqlx::query("SELECT COUNT(*) FROM item WHERE folder_src = ? AND tgt_id = 0").bind(folder_src).fetch_one(&self.pool).await?.get(0))
    }

    pub async fn count_items(&self, folder_src: &str) -> R<i64> {
        Ok(sqlx::query("SELECT COUNT(*) FROM item WHERE folder_src = ?").bind(folder_src).fetch_one(&self.pool).await?.get(0))
    }

    pub async fn sample_items(&self, folder_src: &str, n: i64) -> R<Vec<ItemRow>> {
        Ok(sqlx::query("SELECT * FROM item WHERE folder_src = ? ORDER BY RANDOM() LIMIT ?").bind(folder_src).bind(n).fetch_all(&self.pool).await?.iter().map(Self::item_row).collect())
    }

    // ------------------------------------------------------------------ associated messages

    pub async fn fai_maps(&self) -> R<Vec<FaiMap>> {
        Ok(sqlx::query("SELECT * FROM fai ORDER BY src_id")
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|r| FaiMap { src_id: r.get("src_id"), folder_src: r.get("folder_src"), tgt_id: r.get("tgt_id"), fingerprint: r.get("fingerprint") })
            .collect())
    }

    pub async fn put_fai_map(&self, m: &FaiMap) -> R<()> {
        sqlx::query(
            "INSERT INTO fai (src_id, folder_src, tgt_id, fingerprint) VALUES (?, ?, ?, ?) ON CONFLICT(src_id) DO UPDATE SET folder_src = excluded.folder_src, tgt_id = excluded.tgt_id, fingerprint = excluded.fingerprint",
        )
        .bind(&m.src_id)
        .bind(&m.folder_src)
        .bind(m.tgt_id)
        .bind(&m.fingerprint)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn delete_fai_map(&self, src_id: &str) -> R<()> {
        sqlx::query("DELETE FROM fai WHERE src_id = ?").bind(src_id).execute(&self.pool).await?;
        Ok(())
    }

    // ------------------------------------------------------------------ inbox rules

    pub async fn rule_maps(&self) -> R<Vec<RuleMap>> {
        Ok(sqlx::query("SELECT * FROM rule ORDER BY src_id")
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|r| RuleMap { src_id: r.get("src_id"), tgt_id: r.get("tgt_id"), fingerprint: r.get("fingerprint") })
            .collect())
    }

    pub async fn put_rule_map(&self, m: &RuleMap) -> R<()> {
        sqlx::query("INSERT INTO rule (src_id, tgt_id, fingerprint) VALUES (?, ?, ?) ON CONFLICT(src_id) DO UPDATE SET tgt_id = excluded.tgt_id, fingerprint = excluded.fingerprint")
            .bind(&m.src_id)
            .bind(m.tgt_id)
            .bind(&m.fingerprint)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_rule_map(&self, src_id: &str) -> R<()> {
        sqlx::query("DELETE FROM rule WHERE src_id = ?").bind(src_id).execute(&self.pool).await?;
        Ok(())
    }

    // ------------------------------------------------------------------ problems

    pub async fn put_problem(&self, p: &Problem) -> R<()> {
        sqlx::query(
            "INSERT INTO problem (src_id, folder_src, subject, reason, attempts) VALUES (?, ?, ?, ?, 1) \
             ON CONFLICT(src_id) DO UPDATE SET reason = excluded.reason, subject = excluded.subject, attempts = attempts + 1",
        )
        .bind(&p.src_id)
        .bind(&p.folder_src)
        .bind(&p.subject)
        .bind(&p.reason)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn delete_problem(&self, src_id: &str) -> R<()> {
        sqlx::query("DELETE FROM problem WHERE src_id = ?").bind(src_id).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn problems(&self, folder_src: Option<&str>) -> R<Vec<Problem>> {
        let rows = match folder_src {
            Some(f) => sqlx::query("SELECT * FROM problem WHERE folder_src = ? ORDER BY src_id").bind(f).fetch_all(&self.pool).await?,
            None => sqlx::query("SELECT * FROM problem ORDER BY folder_src, src_id").fetch_all(&self.pool).await?,
        };
        Ok(rows
            .iter()
            .map(|r| Problem { src_id: r.get("src_id"), folder_src: r.get("folder_src"), subject: r.get("subject"), reason: r.get("reason"), attempts: r.get("attempts") })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn round_trip_in_a_file_and_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        for path in [Some(dir.path().join("s.db")), None] {
            let st = State::open(path.as_deref()).await.unwrap();
            assert_eq!(st.meta("a").await.unwrap(), None);
            st.set_meta("a", "1").await.unwrap();
            st.set_meta("a", "2").await.unwrap();
            assert_eq!(st.meta("a").await.unwrap().as_deref(), Some("2"));
            let f = FolderRow { src_id: "F".into(), tgt_id: 5, path: "Inbox".into(), class: "IPF.Note".into(), parent_src: None, sync_state: String::new(), role: Some("inbox".into()) };
            st.put_folder(&f).await.unwrap();
            st.set_folder_state("F", "S").await.unwrap();
            // Re-putting the mapping keeps the sync state.
            st.put_folder(&FolderRow { path: "Posteingang".into(), ..f.clone() }).await.unwrap();
            let got = st.folder("F").await.unwrap().unwrap();
            assert_eq!((got.sync_state.as_str(), got.path.as_str()), ("S", "Posteingang"));
            let i = ItemRow { src_id: "I".into(), folder_src: "F".into(), tgt_id: 9, change_key: "k".into(), kind: "mail".into(), ..Default::default() };
            st.put_item(&i).await.unwrap();
            st.put_item(&ItemRow { change_key: "k2".into(), ..i.clone() }).await.unwrap();
            assert_eq!(st.item("I").await.unwrap().unwrap().change_key, "k2");
            assert_eq!(st.count_items("F").await.unwrap(), 1);
            assert_eq!(st.sample_items("F", 5).await.unwrap().len(), 1);
            st.put_problem(&Problem { src_id: "P".into(), folder_src: "F".into(), subject: "s".into(), reason: "r".into(), attempts: 0 }).await.unwrap();
            st.put_problem(&Problem { src_id: "P".into(), folder_src: "F".into(), subject: "s".into(), reason: "r2".into(), attempts: 0 }).await.unwrap();
            assert_eq!(st.problems(Some("F")).await.unwrap()[0].attempts, 2);
            st.delete_problem("P").await.unwrap();
            st.delete_folder("F").await.unwrap();
            assert!(st.folder("F").await.unwrap().is_none() && st.item("I").await.unwrap().is_none());
        }
    }
}
