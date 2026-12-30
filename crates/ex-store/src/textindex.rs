//! Full-text candidate index.
//!
//! A protocol layer matches search text against what it extracts from an item (subject, sender, recipients, body text,
//! attachment names). Reading and parsing every message of a folder to do so is slow. This index answers "which items
//! can possibly match" from an FTS5 table, and the protocol layer's own matcher still decides, over those candidates
//! only. The results are therefore the ones of the plain scan, only found faster.
//!
//! The rules that keep it exact:
//! * The index holds a *superset* of what the matcher can find: the distinct words of the text the layer extracts
//!   (the layer supplies the extraction, [`IndexText`], so there is no second copy of that logic here). A word of the
//!   matcher is a maximal run of `char::is_alphanumeric` of the lowercased text, as in [`tokens`].
//! * A query term is only turned into a constraint when the index can express it without ever excluding a real match
//!   ([`IndexTerm`]); anything else is left to the matcher.
//! * An item without a current index row is *pending* and is always a candidate. Triggers (migration 0017) drop the row
//!   when the text of an item changes, writers index in the same transaction, and a background task indexes the rest
//!   in batches. When too much of a scope is pending the caller is told to scan instead.
//! * Every query joins `item` and filters on `account_id`, so a mailbox never sees another mailbox's rows.

use crate::{Result, Store};
use chrono::{DateTime, Utc};
use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Duration;

/// Version of the word splitting done here; part of the version stored with the index.
const TOKENIZER_VERSION: i64 = 1;
/// Longest word kept in the index, in bytes. Longer words are cut at a character boundary and so are query terms; a
/// cut query term is a prefix, which still finds every word it would have found whole.
const MAX_WORD_BYTES: usize = 64;
/// Most terms put into one index query. Terms beyond are left to the matcher (fewer constraints, more candidates).
pub const MAX_TERMS: usize = 16;
/// A scope with more than this share of pending items is scanned instead (the union with the pending items would
/// not be much smaller than the scope).
const MAX_PENDING_PERCENT: i64 = 25;
/// Items indexed per transaction by the background task.
const BATCH: i64 = 100;
/// The index hits in some folders of a mailbox. CROSS JOIN and the `+`: ask the text index first, then look at its hits. The planner
/// cannot estimate a MATCH and otherwise walks every item of the mailbox and asks the index about each (seconds instead of
/// milliseconds per folder with 100,000 items).
const HITS: &str = "SELECT i.id FROM item_fts f CROSS JOIN item i ON i.id = f.rowid \
    WHERE item_fts MATCH ?1 AND +i.account_id = ?2 AND +i.folder_id IN (SELECT value FROM json_each(?3))";

/// Supplied by the protocol layer: the lowercased text a search matches against for an item with this summary and,
/// when it has one, this raw message. It must be the text the layer's matcher looks at (or a superset of it).
pub type IndexText = fn(subject: &str, from: &str, to: &str, raw: Option<&[u8]>) -> String;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Provider {
    text: IndexText,
}

/// Splits lowercased text into the words the matcher sees: maximal runs of alphanumeric characters.
pub fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
}

fn cut(word: &str) -> &str {
    if word.len() <= MAX_WORD_BYTES {
        return word;
    }
    let mut end = MAX_WORD_BYTES;
    while !word.is_char_boundary(end) {
        end -= 1;
    }
    &word[..end]
}

/// The index text of a lowercased text: its distinct words, cut to [`MAX_WORD_BYTES`], separated by blanks.
pub fn tokens(text_lower: &str) -> String {
    let mut seen = HashSet::new();
    let mut out = String::new();
    for w in words(text_lower) {
        let w = cut(w);
        if seen.insert(w) {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(w);
        }
    }
    out
}

/// One constraint of an index query: some word of the item equals `word`, or starts with it when `prefix`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IndexTerm {
    word: String,
    prefix: bool,
}

impl IndexTerm {
    /// A word that must be a whole word of the text (`prefix` false) or the start of one. `None` when `word` is not a
    /// single alphanumeric run (the caller must not constrain on it) or contains a letter whose lowercase form depends
    /// on its neighbours (final sigma: `str::to_lowercase` of a whole text and of a part can differ there).
    pub fn new(word: &str, prefix: bool) -> Option<Self> {
        let mut it = words(word);
        let w = it.next()?;
        if it.next().is_some() || w.len() != word.len() || w.contains(['σ', 'ς', 'Σ']) {
            return None;
        }
        let cut_word = cut(w);
        // A cut word can only be a prefix of what the index holds.
        Some(Self {
            word: cut_word.to_owned(),
            prefix: prefix || cut_word.len() != w.len(),
        })
    }

    /// The FTS5 query for a set of terms (all must match). Every word is an FTS5 string, so nothing a client sent can
    /// be read as FTS5 syntax: the words are alphanumeric runs, `"` is doubled anyway.
    fn match_expr(terms: &[IndexTerm]) -> String {
        terms
            .iter()
            .take(MAX_TERMS)
            .map(|t| {
                format!(
                    "\"{}\"{}",
                    t.word.replace('"', "\"\""),
                    if t.prefix { "*" } else { "" }
                )
            })
            .collect::<Vec<_>>()
            .join(" AND ")
    }
}

/// How far the index of one item set is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IndexProgress {
    pub items: i64,
    pub pending: i64,
}

impl Store {
    /// Turns the full-text index on: `text` extracts what a search matches against (see [`IndexText`]), `version`
    /// identifies that extraction. When the stored index was built with another version it is emptied (every item is
    /// pending again and is indexed in the background); queries stay exact meanwhile.
    pub async fn enable_text_index(&self, version: u32, text: IndexText) -> Result<()> {
        let version = TOKENIZER_VERSION * 1_000_000 + i64::from(version);
        let mut tx = self.begin_write().await?;
        let have: Option<i64> =
            sqlx::query_scalar("SELECT version FROM item_fts_meta WHERE id = 1")
                .fetch_optional(&mut *tx)
                .await?;
        if have != Some(version) {
            sqlx::query("INSERT INTO item_fts(item_fts) VALUES ('delete-all')")
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM item_fts_done")
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO item_fts_meta (id, version) VALUES (1, ?) ON CONFLICT(id) DO UPDATE SET version = excluded.version").bind(version).execute(&mut *tx).await?;
            tracing::info!(old = ?have, new = version, "full-text index reset: it is rebuilt in the background");
        }
        tx.commit().await?;
        let _ = self.text_index.set(Provider { text });
        Ok(())
    }

    /// The index text of an item being written, or `None` while the index is off (the item stays pending).
    pub(crate) fn index_text(
        &self,
        subject: &str,
        from: &str,
        to: &str,
        raw: Option<&[u8]>,
    ) -> Option<String> {
        let p = self.text_index.get()?;
        Some(tokens(&(p.text)(subject, from, to, raw)))
    }

    /// Stores the index row of an item in the transaction that writes the item.
    pub(crate) async fn index_put(
        tx: &mut sqlx::SqliteConnection,
        item_id: i64,
        tokens: &str,
    ) -> Result<()> {
        sqlx::query("DELETE FROM item_fts WHERE rowid = ?")
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO item_fts (rowid, body) VALUES (?, ?)")
            .bind(item_id)
            .bind(tokens)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT OR REPLACE INTO item_fts_done (item_id) VALUES (?)")
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
        Ok(())
    }

    /// Items of the folders (a mailbox's own) and how many of them are pending.
    pub async fn text_index_progress(
        &self,
        account_id: i64,
        folder_ids: &[i64],
    ) -> Result<IndexProgress> {
        // `+`: by the index on the folder, not over the whole mailbox.
        let (items, pending): (i64, Option<i64>) = sqlx::query_as(
            "SELECT COUNT(*), SUM(d.item_id IS NULL) FROM item i LEFT JOIN item_fts_done d ON d.item_id = i.id \
             WHERE +i.account_id = ?1 AND i.folder_id IN (SELECT value FROM json_each(?2))",
        )
        .bind(account_id)
        .bind(serde_json::to_string(folder_ids).unwrap_or_default())
        .fetch_one(self.pool())
        .await?;
        Ok(IndexProgress {
            items,
            pending: pending.unwrap_or(0),
        })
    }

    /// The ids of the items in `folder_ids` of the mailbox whose text can match all `terms`: the index hits plus the
    /// pending items. `None` means "scan": the index is off, there is nothing to constrain on, or too much of the scope is
    /// pending. Every id returned belongs to the mailbox and one of the folders.
    pub async fn search_candidates(
        &self,
        account_id: i64,
        folder_ids: &[i64],
        terms: &[IndexTerm],
    ) -> Result<Option<HashSet<i64>>> {
        if self.text_index.get().is_none() || terms.is_empty() || folder_ids.is_empty() {
            return Ok(None);
        }
        let progress = self.text_index_progress(account_id, folder_ids).await?;
        if progress.pending * 100 > progress.items * MAX_PENDING_PERCENT {
            return Ok(None);
        }
        let scope = serde_json::to_string(folder_ids).unwrap_or_default();
        let expr = IndexTerm::match_expr(terms);
        let hits: Vec<i64> = sqlx::query_scalar(HITS)
        .bind(&expr)
        .bind(account_id)
        .bind(&scope)
        .fetch_all(self.pool())
        .await?;
        let mut out: HashSet<i64> = hits.into_iter().collect();
        if progress.pending > 0 {
            let pending: Vec<i64> = sqlx::query_scalar(
                "SELECT i.id FROM item i LEFT JOIN item_fts_done d ON d.item_id = i.id \
                 WHERE +i.account_id = ?1 AND i.folder_id IN (SELECT value FROM json_each(?2)) AND d.item_id IS NULL",
            )
            .bind(account_id)
            .bind(&scope)
            .fetch_all(self.pool())
            .await?;
            out.extend(pending);
        }
        Ok(Some(out))
    }

    /// Delivery time and id of every item of the folders (no FAI), newest first. Read from an index alone
    /// (`item_folder_received`), so it is cheap for a large mailbox; a search then reads the rows it needs.
    pub async fn received_order(&self, account_id: i64, folder_ids: &[i64]) -> Result<Vec<(DateTime<Utc>, i64)>> {
        let scope = serde_json::to_string(folder_ids).unwrap_or_default();
        let mut out: Vec<(DateTime<Utc>, i64)> = sqlx::query_as(
            "SELECT i.received_at, i.id FROM json_each(?2) f CROSS JOIN item i INDEXED BY item_folder_received \
             WHERE i.account_id = ?1 AND i.folder_id = f.value AND (i.flags & 64) = 0",
        )
        .bind(account_id)
        .bind(&scope)
        .fetch_all(self.pool())
        .await?;
        out.sort_unstable_by(|a, b| b.cmp(a));
        Ok(out)
    }

    /// The items of the folders a search has to look at besides [`Store::search_candidates`], because the index does not hold
    /// what may match: the ones whose categories contain one of `words` (lowercase), and the ones that are no message (their
    /// text is in the properties).
    pub async fn search_beside_index(
        &self,
        account_id: i64,
        folder_ids: &[i64],
        words: &[String],
    ) -> Result<Vec<i64>> {
        let scope = serde_json::to_string(folder_ids).unwrap_or_default();
        let mut out: Vec<i64> = sqlx::query_scalar(
            "SELECT i.id FROM json_each(?2) f CROSS JOIN item i \
             WHERE i.account_id = ?1 AND i.folder_id = f.value AND (i.flags & 64) = 0 AND i.blob IS NULL",
        )
        .bind(account_id)
        .bind(&scope)
        .fetch_all(self.pool())
        .await?;
        if words.is_empty() {
            return Ok(out);
        }
        // Named, because the planner takes another index that needs every row read: this one covers the query.
        let tagged: Vec<(i64, String)> = sqlx::query_as(
            "SELECT i.id, i.keywords FROM json_each(?2) f CROSS JOIN item i INDEXED BY item_imap_list \
             WHERE i.account_id = ?1 AND i.folder_id = f.value AND (i.flags & 64) = 0 AND i.blob IS NOT NULL AND i.keywords <> '[]'",
        )
        .bind(account_id)
        .bind(&scope)
        .fetch_all(self.pool())
        .await?;
        out.extend(tagged.into_iter().filter(|(_, k)| {
            let k = k.to_lowercase();
            words.iter().any(|w| k.contains(w.as_str()))
        }).map(|(id, _)| id));
        Ok(out)
    }

    /// Indexes up to `limit` pending items with an id above `after`; returns how many were looked at and the last id
    /// (`None` at the end). An item that changed while its text was extracted is left pending.
    pub async fn index_pending(&self, after: i64, limit: i64) -> Result<(usize, Option<i64>)> {
        let Some(p) = self.text_index.get().copied() else {
            return Ok((0, None));
        };
        let rows: Vec<(i64, String, String, String, Option<String>)> = sqlx::query_as(
            "SELECT i.id, i.subject, i.from_addr, i.to_addrs, i.blob FROM item i \
             WHERE i.id > ? AND NOT EXISTS (SELECT 1 FROM item_fts_done d WHERE d.item_id = i.id) ORDER BY i.id LIMIT ?",
        )
        .bind(after)
        .bind(limit)
        .fetch_all(self.pool())
        .await?;
        let Some(last) = rows.last().map(|r| r.0) else {
            return Ok((0, None));
        };
        let mut ready = Vec::with_capacity(rows.len());
        for (id, subject, from, to, blob) in &rows {
            let raw = match blob {
                Some(h) => match self.blobs().get(h).await {
                    Ok(r) => Some(r),
                    // Unreadable content cannot be indexed: the item stays pending (and so a candidate).
                    Err(_) => {
                        ready.push((*id, None));
                        continue;
                    }
                },
                None => None,
            };
            ready.push((
                *id,
                Some(tokens(&(p.text)(subject, from, to, raw.as_deref()))),
            ));
        }
        let mut tx = self.begin_write().await?;
        for ((id, text), (_, subject, from, to, blob)) in ready.iter().zip(&rows) {
            let Some(text) = text else { continue };
            let same: Option<i64> = sqlx::query_scalar(
                "SELECT 1 FROM item WHERE id = ?1 AND subject = ?2 AND from_addr = ?3 AND to_addrs = ?4 AND blob IS ?5",
            )
            .bind(id)
            .bind(subject)
            .bind(from)
            .bind(to)
            .bind(blob)
            .fetch_optional(&mut *tx)
            .await?;
            if same.is_some() {
                Self::index_put(&mut tx, *id, text).await?;
            }
        }
        tx.commit().await?;
        Ok((rows.len(), Some(last)))
    }

    /// Indexes the pending items in the background until the store is closed: in batches, resumable (the pending set is
    /// the table itself), logging progress. Idle until [`Store::enable_text_index`] was called.
    pub(crate) fn spawn_indexer(&self) {
        let store = self.clone();
        tokio::spawn(async move {
            let (mut after, mut done, mut batches) = (0i64, 0usize, 0u32);
            loop {
                if store.pool().is_closed() {
                    return;
                }
                if store.text_index.get().is_none() {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }
                match store.index_pending(after, BATCH).await {
                    Ok((_, None)) => {
                        if done > 0 {
                            tracing::info!(items = done, "full-text index is up to date");
                        }
                        (after, done, batches) = (0, 0, 0);
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                    Ok((n, Some(last))) => {
                        after = last;
                        done += n;
                        batches += 1;
                        if batches % 100 == 1 {
                            let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item i WHERE NOT EXISTS (SELECT 1 FROM item_fts_done d WHERE d.item_id = i.id)").fetch_one(store.pool()).await.unwrap_or(0);
                            tracing::info!(
                                indexed = done,
                                left,
                                "full-text index: indexing existing items"
                            );
                        }
                        // Leave the writer lock to the protocols between batches.
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "full-text indexing failed; retrying");
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                }
            }
        });
    }
}

/// Process-wide cell type for the provider (a field of `Store`).
pub(crate) type ProviderCell = std::sync::Arc<OnceLock<Provider>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fts5_is_compiled_in() {
        // The migration creates an FTS5 table, so opening a store proves it; check the pieces the index relies on.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
            sqlx::query("CREATE VIRTUAL TABLE t USING fts5(body, content = '', contentless_delete = 1, tokenize = 'ascii', prefix = '2 3')").execute(&pool).await.unwrap();
            sqlx::query("INSERT INTO t (rowid, body) VALUES (1, 'foo bär ünï 日本語 abc1'), (2, 'other')").execute(&pool).await.unwrap();
            let hit = |q: &'static str| {
                let pool = pool.clone();
                async move { sqlx::query_scalar::<_, i64>("SELECT rowid FROM t WHERE t MATCH ?").bind(q).fetch_all(&pool).await.unwrap() }
            };
            assert_eq!(hit("\"fo\"*").await, vec![1]);
            assert_eq!(hit("\"bär\"").await, vec![1]);
            assert_eq!(hit("\"b\"*").await, vec![1], "a non-ASCII word is one token");
            assert_eq!(hit("\"ünï\" AND \"日本\"*").await, vec![1]);
            assert!(hit("\"ba\"").await.is_empty());
            assert!(hit("\"o\"").await.is_empty());
            sqlx::query("DELETE FROM t WHERE rowid = 1").execute(&pool).await.unwrap();
            assert!(hit("\"fo\"*").await.is_empty());
        });
    }

    /// The text index is the outer loop of the search, never the items of the mailbox.
    #[tokio::test]
    async fn a_search_asks_the_text_index_first() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {HITS}"))).bind("\"a\"*").bind(1i64).bind("[1]").fetch_all(store.pool()).await.unwrap();
        let plan: Vec<&str> = plan.iter().map(|r| r.3.as_str()).collect();
        assert!(plan[0].starts_with("SCAN f VIRTUAL TABLE"), "{plan:?}");
        assert!(plan[1].starts_with("SEARCH i USING INTEGER PRIMARY KEY"), "{plan:?}");
    }

    #[test]
    fn terms_are_single_alphanumeric_runs() {
        assert_eq!(IndexTerm::new("abc", true).unwrap().word, "abc");
        assert!(IndexTerm::new("a b", true).is_none());
        assert!(IndexTerm::new("a\"b", true).is_none());
        assert!(IndexTerm::new("near(", true).is_none());
        assert!(IndexTerm::new("", true).is_none());
        assert!(
            IndexTerm::new("οδος", true).is_none(),
            "sigma is context sensitive"
        );
        let long = "x".repeat(200);
        let t = IndexTerm::new(&long, false).unwrap();
        assert!(
            t.prefix && t.word.len() == MAX_WORD_BYTES,
            "a cut word is a prefix"
        );
        assert_eq!(
            IndexTerm::match_expr(&[
                IndexTerm::new("ab", true).unwrap(),
                IndexTerm::new("cd", false).unwrap()
            ]),
            "\"ab\"* AND \"cd\""
        );
    }

    #[test]
    fn tokens_are_distinct_alphanumeric_runs() {
        assert_eq!(
            tokens("hello, world! hello wörld-x 42"),
            "hello world wörld x 42"
        );
        assert_eq!(tokens(""), "");
    }
}
