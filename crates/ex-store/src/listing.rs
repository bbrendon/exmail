//! Bounded listings of a folder: one page in an order an index serves, and the changes after a modseq limited to what
//! one response can carry. The unbounded `Store::items` stays for callers that genuinely need every row.

use crate::store::count_rows;
use crate::{Changes, Error, Flags, Item, Result, Store, Tombstone};
use chrono::{DateTime, Utc};

/// Where a paginated change listing ([`Store::changes_after`]) resumes: the change number and row id of the last
/// row the caller processed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangeCursor {
    pub modseq: i64,
    /// The item id for changed rows, the tombstone's item id for removals.
    pub id: i64,
}

impl ChangeCursor {
    /// The baseline position of a listing from `since`: rows with a change number of `since` or below are not
    /// listed (the whole group, as `Store::changes` does).
    pub fn before(since: i64) -> Self {
        Self {
            modseq: since,
            id: i64::MAX,
        }
    }
}

/// One page of [`Store::changes_after`].
#[derive(Debug, Clone, Default)]
pub struct ChangesPage {
    pub changed: Vec<Item>,
    pub removed: Vec<Tombstone>,
    /// The mailbox modseq at the snapshot.
    pub modseq: i64,
}

/// See [`Store::imap_counts`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImapCounts {
    pub messages: i64,
    pub unseen: i64,
    pub recent: i64,
    pub max_uid: i64,
}

/// One message of a folder as IMAP `SELECT` and POP list it (see [`Store::imap_index`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImapRow {
    pub id: i64,
    pub uid: i64,
    pub flags: Flags,
    pub size: i64,
    pub received_at: DateTime<Utc>,
    pub keywords: Vec<String>,
    /// The item carries `ImapInternalDate` (it was appended over IMAP): `INTERNALDATE` is shown in UTC.
    pub internal_date: bool,
}

type ImapTuple = (i64, i64, i64, i64, DateTime<Utc>, String, Option<i64>);
/// The same row as the JSON `imap_index` folds it into (delivery time still text).
type ImapJson = (i64, i64, i64, i64, String, String, Option<i64>);

impl From<ImapTuple> for ImapRow {
    fn from((id, uid, flags, size, received_at, keywords, internal): ImapTuple) -> Self {
        // `[]` is nearly every message: no JSON parser for it.
        let keywords = if keywords == "[]" {
            Vec::new()
        } else {
            serde_json::from_str(&keywords).unwrap_or_default()
        };
        ImapRow {
            id,
            uid,
            flags: Flags(flags),
            size,
            received_at,
            keywords,
            internal_date: internal == Some(1),
        }
    }
}

/// The rows `imap_index` folded into JSON; `None` if anything in them is not as the store writes it.
fn parse_imap_index(text: &str) -> Option<Vec<ImapRow>> {
    let rows: Vec<ImapJson> = serde_json::from_str(text).ok()?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, uid, flags, size, received, keywords, internal) in rows {
        let received_at = DateTime::parse_from_rfc3339(&received)
            .ok()?
            .with_timezone(&Utc);
        let keywords = if keywords == "[]" {
            Vec::new()
        } else {
            serde_json::from_str(&keywords).ok()?
        };
        out.push(ImapRow {
            id,
            uid,
            flags: Flags(flags),
            size,
            received_at,
            keywords,
            internal_date: internal == Some(1),
        });
    }
    Some(out)
}

/// One item without MIME (an appointment, contact, task or note) as IMAP `SELECT` lists it, from the covering
/// index `item_imap_other_list` (see [`Store::imap_other_index`]). The rendered message's size is computed from
/// these fields when the client selects the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImapOtherRow {
    pub id: i64,
    pub uid: i64,
    pub flags: Flags,
    pub size: i64,
    pub received_at: DateTime<Utc>,
    pub keywords: Vec<String>,
    pub internal_date: bool,
    pub item_class: String,
    pub subject: String,
    pub from_addr: String,
    pub sent_at: Option<DateTime<Utc>>,
}

type ImapOtherJson = (
    i64,
    i64,
    i64,
    i64,
    String,
    String,
    Option<i64>,
    String,
    String,
    String,
    Option<String>,
);
type ImapOtherTuple = (
    i64,
    i64,
    i64,
    i64,
    DateTime<Utc>,
    String,
    Option<i64>,
    String,
    String,
    String,
    Option<DateTime<Utc>>,
);

fn imap_other_row(
    (
        id,
        uid,
        flags,
        size,
        received_at,
        keywords,
        internal,
        item_class,
        subject,
        from_addr,
        sent_at,
    ): ImapOtherJson,
) -> Option<ImapOtherRow> {
    let received_at = DateTime::parse_from_rfc3339(&received_at)
        .ok()?
        .with_timezone(&Utc);
    let sent_at = match sent_at {
        Some(s) => Some(DateTime::parse_from_rfc3339(&s).ok()?.with_timezone(&Utc)),
        None => None,
    };
    let keywords = if keywords == "[]" {
        Vec::new()
    } else {
        serde_json::from_str(&keywords).ok()?
    };
    Some(ImapOtherRow {
        id,
        uid,
        flags: Flags(flags),
        size,
        received_at,
        keywords,
        internal_date: internal == Some(1),
        item_class,
        subject,
        from_addr,
        sent_at,
    })
}

/// The condition that makes an item without MIME one that IMAP lists (an appointment, contact, distribution list,
/// task or note: Exchange renders them as messages). Spelled out here, with `imap_counts`, once.
macro_rules! imap_rendered_class {
    () => {
        "lower(item_class) IN ('ipm.appointment', 'ipm.contact', 'ipm.distlist', 'ipm.task', 'ipm.stickynote') \
         OR lower(item_class) LIKE 'ipm.appointment.%' OR lower(item_class) LIKE 'ipm.contact.%' OR lower(item_class) LIKE 'ipm.distlist.%' \
         OR lower(item_class) LIKE 'ipm.task.%' OR lower(item_class) LIKE 'ipm.stickynote.%'"
    };
}

impl Store {
    /// The messages with MIME of a folder, by UID, as IMAP needs them to `SELECT`: identity, flags, size, delivery
    /// time and keywords, from the covering index `item_imap_list` alone (no item row is read, no `Item` built).
    /// Items without MIME (see [`Store::imap_other_items`]) are not in it.
    pub async fn imap_index(&self, account_id: i64, folder_id: i64) -> Result<Vec<ImapRow>> {
        // The database folds the rows into one JSON text and this parses it once: reading 46,000 rows one by one through
        // sqlx costs about 4 us each (219 ms), the same rows as one text 60 ms. A text that does not parse (a delivery
        // time in a format the fast reader does not know) falls back to the row-by-row read, which gives the same list.
        // The size is the stored message size (`PidTagMessageSize`, see `msgsize`), not the MIME length.
        let (text,): (String,) = sqlx::query_as(concat!(
            "SELECT COALESCE(json_group_array(json_array(id, uid, flags, ", crate::msgsize::size_sql!(), ", received_at, keywords, json_extract(props, '$.imapInternalDate'))), '[]') \
             FROM (SELECT * FROM item INDEXED BY item_imap_list WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 AND blob IS NOT NULL ORDER BY uid)"
        ))
        .bind(account_id)
        .bind(folder_id)
        .fetch_one(self.pool())
        .await?;
        if let Some(rows) = parse_imap_index(&text) {
            return Ok(rows);
        }
        let rows: Vec<ImapTuple> = sqlx::query_as(concat!(
            "SELECT id, uid, flags, ", crate::msgsize::size_sql!(), ", received_at, keywords, json_extract(props, '$.imapInternalDate') FROM item \
             WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 AND blob IS NOT NULL ORDER BY uid"
        ))
        .bind(account_id)
        .bind(folder_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows.into_iter().map(ImapRow::from).collect())
    }

    /// The items without MIME that IMAP lists (appointments, contacts, tasks, notes), whole, by UID.
    pub async fn imap_other_items(&self, account_id: i64, folder_id: i64) -> Result<Vec<Item>> {
        let items: Vec<Item> = sqlx::query_as(concat!(
            "SELECT ", item_columns!(), " FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 AND blob IS NULL AND (", imap_rendered_class!(), ") ORDER BY uid"
        ))
        .bind(account_id)
        .bind(folder_id)
        .fetch_all(self.pool())
        .await?;
        count_rows(items.len());
        Ok(items)
    }

    /// The appointments, contacts, tasks and other no-MIME items IMAP `SELECT` lists, without the notes: only the
    /// fields its rendered message needs, read from the covering index `item_imap_other_list` alone (no item row is
    /// built). A note's message depends on its body, so notes come whole from [`Store::imap_other_notes`].
    pub async fn imap_other_index(
        &self,
        account_id: i64,
        folder_id: i64,
    ) -> Result<Vec<ImapOtherRow>> {
        // As `imap_index`: one JSON text instead of one sqlx row per item.
        let (text,): (String,) = sqlx::query_as(concat!(
            "SELECT COALESCE(json_group_array(json_array(id, uid, flags, size, received_at, keywords, \
             json_extract(props, '$.imapInternalDate'), item_class, subject, from_addr, sent_at)), '[]') FROM (SELECT * FROM item \
             INDEXED BY item_imap_other_list WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 AND blob IS NULL \
             AND (", imap_rendered_class!(), ") AND lower(item_class) NOT LIKE 'ipm.stickynote%' ORDER BY uid)"
        ))
        .bind(account_id)
        .bind(folder_id)
        .fetch_one(self.pool())
        .await?;
        let rows: Option<Vec<ImapOtherJson>> = serde_json::from_str(&text).ok();
        if let Some(rows) = rows {
            let mut out = Vec::with_capacity(rows.len());
            let mut ok = true;
            for r in rows {
                match imap_other_row(r) {
                    Some(row) => out.push(row),
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                return Ok(out);
            }
        }
        // A delivery/sent time in a format the fast reader does not know: read the same rows one by one.
        let rows: Vec<ImapOtherTuple> = sqlx::query_as(concat!(
            "SELECT id, uid, flags, size, received_at, keywords, json_extract(props, '$.imapInternalDate'), item_class, subject, from_addr, sent_at \
             FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 AND blob IS NULL \
             AND (", imap_rendered_class!(), ") AND lower(item_class) NOT LIKE 'ipm.stickynote%' ORDER BY uid"
        ))
        .bind(account_id)
        .bind(folder_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(
                |(
                    id,
                    uid,
                    flags,
                    size,
                    received_at,
                    keywords,
                    internal,
                    item_class,
                    subject,
                    from_addr,
                    sent_at,
                )| {
                    let received = received_at.to_rfc3339();
                    let sent = sent_at.map(|t| t.to_rfc3339());
                    imap_other_row((
                        id, uid, flags, size, received, keywords, internal, item_class, subject,
                        from_addr, sent,
                    ))
                },
            )
            .collect())
    }

    /// The notes (IPM.StickyNote) of a folder, whole: their rendered message carries the note's body, which is
    /// not in the covering index of [`Store::imap_other_index`].
    pub async fn imap_other_notes(&self, account_id: i64, folder_id: i64) -> Result<Vec<Item>> {
        let items: Vec<Item> = sqlx::query_as(concat!(
            "SELECT ", item_columns!(), " FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 AND blob IS NULL \
             AND (", imap_rendered_class!(), ") AND lower(item_class) LIKE 'ipm.stickynote%' ORDER BY uid"
        ))
        .bind(account_id)
        .bind(folder_id)
        .fetch_all(self.pool())
        .await?;
        count_rows(items.len());
        Ok(items)
    }

    /// The items with these ids (of any folder of the account), by id; an id that is gone is left out.
    pub async fn items_by_ids(
        &self,
        account_id: i64,
        ids: &[i64],
    ) -> Result<std::collections::HashMap<i64, Item>> {
        if ids.is_empty() {
            return Ok(Default::default());
        }
        let rows: Vec<Item> = sqlx::query_as(concat!(
            "SELECT ",
            item_columns!(),
            " FROM item WHERE +account_id = ? AND id IN (SELECT value FROM json_each(?))"
        ))
        .bind(account_id)
        .bind(serde_json::to_string(ids)?)
        .fetch_all(self.pool())
        .await?;
        count_rows(rows.len());
        Ok(rows.into_iter().map(|i| (i.id, i)).collect())
    }

    /// What IMAP `STATUS` needs of a folder, counted by the database: the messages an IMAP client sees (those with MIME and
    /// the appointment, contact, task and note items rendered on the fly), the unseen ones, those with a UID above
    /// `after_uid` (`RECENT`) and the highest UID.
    pub async fn imap_counts(
        &self,
        account_id: i64,
        folder_id: i64,
        after_uid: i64,
    ) -> Result<ImapCounts> {
        // Messages with MIME: from the index `item_imap_mail` alone.
        let (messages, unseen, recent, max_uid): (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT COUNT(*), COALESCE(SUM((flags & 1) = 0), 0), COALESCE(SUM(uid > ?3), 0), COALESCE(MAX(uid), 0) FROM item \
             WHERE account_id = ?1 AND folder_id = ?2 AND (flags & 64) = 0 AND blob IS NOT NULL",
        )
        .bind(account_id)
        .bind(folder_id)
        .bind(after_uid)
        .fetch_one(self.pool())
        .await?;
        // Items without MIME that IMAP lists (`item_imap_other` finds them).
        let (m2, u2, r2, x2): (i64, i64, i64, i64) = sqlx::query_as(concat!(
            "SELECT COUNT(*), COALESCE(SUM((flags & 1) = 0), 0), COALESCE(SUM(uid > ?3), 0), COALESCE(MAX(uid), 0) FROM item \
             WHERE account_id = ?1 AND folder_id = ?2 AND (flags & 64) = 0 AND blob IS NULL AND (", imap_rendered_class!(), ")"
        ))
        .bind(account_id)
        .bind(folder_id)
        .bind(after_uid)
        .fetch_one(self.pool())
        .await?;
        Ok(ImapCounts {
            messages: messages + m2,
            unseen: unseen + u2,
            recent: recent + r2,
            max_uid: max_uid.max(x2),
        })
    }

    /// A page of the listed (not hidden/associated) items of a folder ordered by delivery time. `desc` is the order of
    /// `received_at`; `id_desc` the order of items delivered at the same instant. `limit` is the caller's bound.
    pub async fn items_page_by_received(
        &self,
        account_id: i64,
        folder_id: i64,
        desc: bool,
        id_desc: bool,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<Item>> {
        let (offset, limit) = (offset.max(0), limit.max(0));
        // The ids come from the index alone (skipping `offset` entries costs no row reads), then the rows of the page.
        let q = match (desc, id_desc) {
            (true, true) => {
                "SELECT id FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 ORDER BY received_at DESC, id DESC LIMIT ? OFFSET ?"
            }
            (true, false) => {
                "SELECT id FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 ORDER BY received_at DESC, id ASC LIMIT ? OFFSET ?"
            }
            (false, true) => {
                "SELECT id FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 ORDER BY received_at ASC, id DESC LIMIT ? OFFSET ?"
            }
            (false, false) => {
                "SELECT id FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 ORDER BY received_at ASC, id ASC LIMIT ? OFFSET ?"
            }
        };
        let ids: Vec<i64> = sqlx::query_scalar(q)
            .bind(account_id)
            .bind(folder_id)
            .bind(limit)
            .bind(offset)
            .fetch_all(self.pool())
            .await?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        // `+account_id`: the id list is the selective part; without the `+` the planner scans every row of the mailbox.
        let rows: Vec<Item> = sqlx::query_as(concat!(
            "SELECT ",
            item_columns!(),
            " FROM item WHERE +account_id = ? AND id IN (SELECT value FROM json_each(?))"
        ))
        .bind(account_id)
        .bind(serde_json::to_string(&ids)?)
        .fetch_all(self.pool())
        .await?;
        let mut by_id: std::collections::HashMap<i64, Item> =
            rows.into_iter().map(|i| (i.id, i)).collect();
        // An item that moved away between the two statements is left out.
        let items: Vec<Item> = ids.iter().filter_map(|id| by_id.remove(id)).collect();
        count_rows(items.len());
        Ok(items)
    }

    /// The ids of the listed (not hidden/associated) items of a folder in the order of [`Store::items_page_by_received`],
    /// from the index `item_folder_received` alone: no item row is read. `desc` is the order of `received_at` and of
    /// the id among items delivered at the same instant.
    pub async fn listed_ids_by_received(
        &self,
        account_id: i64,
        folder_id: i64,
        desc: bool,
    ) -> Result<Vec<i64>> {
        // One JSON array instead of one row per id: sqlx hands a row over a channel at a time, which costs more than the
        // index scan itself for tens of thousands of ids.
        let q = if desc {
            "SELECT json_group_array(id) FROM (SELECT id FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 ORDER BY received_at DESC, id DESC)"
        } else {
            "SELECT json_group_array(id) FROM (SELECT id FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 ORDER BY received_at ASC, id ASC)"
        };
        let json: String = sqlx::query_scalar(q)
            .bind(account_id)
            .bind(folder_id)
            .fetch_one(self.pool())
            .await?;
        Ok(serde_json::from_str(&json)?)
    }

    /// Where the listed items with these ids stand in the folder's list of [`Store::listed_ids_by_received`] (the number of
    /// listed items before each one, in the order `desc` names), by id. An id that is not a listed item of the folder is
    /// left out. One statement; the count is an index range, so an item near the top of the list is cheap.
    pub async fn listed_ranks_by_received(
        &self,
        account_id: i64,
        folder_id: i64,
        desc: bool,
        ids: &[i64],
    ) -> Result<std::collections::HashMap<i64, i64>> {
        if ids.is_empty() {
            return Ok(Default::default());
        }
        let q = if desc {
            "SELECT i.id, (SELECT COUNT(*) FROM item o WHERE o.account_id = ?1 AND o.folder_id = ?2 AND (o.flags & 64) = 0 AND (o.received_at, o.id) > (i.received_at, i.id)) \
             FROM json_each(?3) j CROSS JOIN item i ON i.id = j.value WHERE i.account_id = ?1 AND i.folder_id = ?2 AND (i.flags & 64) = 0"
        } else {
            "SELECT i.id, (SELECT COUNT(*) FROM item o WHERE o.account_id = ?1 AND o.folder_id = ?2 AND (o.flags & 64) = 0 AND (o.received_at, o.id) < (i.received_at, i.id)) \
             FROM json_each(?3) j CROSS JOIN item i ON i.id = j.value WHERE i.account_id = ?1 AND i.folder_id = ?2 AND (i.flags & 64) = 0"
        };
        let rows: Vec<(i64, i64)> = sqlx::query_as(q)
            .bind(account_id)
            .bind(folder_id)
            .bind(serde_json::to_string(ids)?)
            .fetch_all(self.pool())
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// The listed items of a folder with these ids, by id. An id that is not (or no longer) a listed item of the folder
    /// is left out. At most one statement per call: `ids` is the caller's bound.
    pub async fn listed_items_by_ids(
        &self,
        account_id: i64,
        folder_id: i64,
        ids: &[i64],
    ) -> Result<std::collections::HashMap<i64, Item>> {
        if ids.is_empty() {
            return Ok(Default::default());
        }
        // The ids drive the statement (CROSS JOIN keeps the order of the tables): with `id IN (...)` the planner walked the
        // folder's whole index (13 ms in a folder of 46,000 messages) to find 50 rows.
        let rows: Vec<Item> = sqlx::query_as(
            "SELECT i.id, i.account_id, i.folder_id, i.uid, i.item_class, i.subject, i.from_addr, i.to_addrs, i.message_id, i.sent_at, \
             i.received_at, i.size, i.flags, i.keywords, i.blob, i.props, i.modseq, i.created_modseq, i.conv_id, i.conv_index \
             FROM json_each(?) j CROSS JOIN item i ON i.id = j.value WHERE i.account_id = ? AND i.folder_id = ? AND (i.flags & 64) = 0"
        )
        .bind(serde_json::to_string(ids)?)
        .bind(account_id)
        .bind(folder_id)
        .fetch_all(self.pool())
        .await?;
        count_rows(rows.len());
        Ok(rows.into_iter().map(|i| (i.id, i)).collect())
    }

    /// The id and flags of every listed item of a folder in UID order (the order of [`Store::items`]), nothing else read.
    pub async fn listed_id_flags(
        &self,
        account_id: i64,
        folder_id: i64,
    ) -> Result<Vec<(i64, Flags)>> {
        let rows: Vec<(i64, i64)> = sqlx::query_as("SELECT id, flags FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 ORDER BY uid")
            .bind(account_id)
            .bind(folder_id)
            .fetch_all(self.pool())
            .await?;
        Ok(rows.into_iter().map(|(id, f)| (id, Flags(f))).collect())
    }

    /// The overlay values of the items with these ids, by item id (see [`Store::item_overlay`]).
    pub async fn item_overlays_by_ids(
        &self,
        account_id: i64,
        ids: &[i64],
    ) -> Result<std::collections::HashMap<i64, Vec<crate::PropBlob>>> {
        if ids.is_empty() {
            return Ok(Default::default());
        }
        let rows: Vec<(i64, i64, Vec<u8>)> = sqlx::query_as(
            "SELECT p.item_id, p.tag, p.value FROM json_each(?) j CROSS JOIN item i ON i.id = j.value CROSS JOIN item_prop p ON p.item_id = i.id \
             WHERE i.account_id = ? ORDER BY p.item_id, p.tag",
        )
        .bind(serde_json::to_string(ids)?)
        .bind(account_id)
        .fetch_all(self.pool())
        .await?;
        let mut out: std::collections::HashMap<i64, Vec<crate::PropBlob>> =
            std::collections::HashMap::new();
        for (item, tag, value) in rows {
            out.entry(item).or_default().push(crate::PropBlob {
                tag: tag as u32,
                value,
            });
        }
        Ok(out)
    }

    /// Whether any message of the folder, FAI included, was added, changed or removed after `since` (two index probes).
    pub async fn folder_touched_since(
        &self,
        account_id: i64,
        folder_id: i64,
        since: i64,
    ) -> Result<bool> {
        let n: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM item WHERE folder_id = ?1 AND modseq > ?2 AND account_id = ?3) \
             OR EXISTS(SELECT 1 FROM tombstone WHERE folder_id = ?1 AND modseq > ?2)",
        )
        .bind(folder_id)
        .bind(since)
        .bind(account_id)
        .fetch_one(self.pool())
        .await?;
        Ok(n != 0)
    }

    /// How many items [`Store::items`] returns for the folder.
    pub async fn count_listed(&self, account_id: i64, folder_id: i64) -> Result<i64> {
        Ok(sqlx::query_scalar(
            "SELECT COUNT(*) FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0",
        )
        .bind(account_id)
        .bind(folder_id)
        .fetch_one(self.pool())
        .await?)
    }

    /// [`Store::changes`] limited to the first `limit` changed items and the first `limit` removals after `since` (by
    /// modseq): the first `limit` entries of the two lists merged by modseq are among them. `Changes::modseq` is the
    /// mailbox's current modseq, read in the same snapshot.
    pub async fn changes_limited(
        &self,
        account_id: i64,
        folder_id: i64,
        since: i64,
        limit: i64,
    ) -> Result<Changes> {
        self.changes_limited_recent(account_id, folder_id, since, limit, None)
            .await
    }

    /// [`Store::changes_limited`] where the changed items are only those delivered at or after `cutoff` and those with an
    /// id in `also` (`recent`: `None` lists every changed item). A time filter then reads the changes of the days it
    /// covers (an index range) instead of every change of the folder. Removals are not filtered.
    pub async fn changes_limited_recent(
        &self,
        account_id: i64,
        folder_id: i64,
        since: i64,
        limit: i64,
        recent: Option<(chrono::DateTime<chrono::Utc>, &[i64])>,
    ) -> Result<Changes> {
        self.folder(account_id, folder_id).await?;
        // A read-only snapshot: no writer lock for a listing.
        let mut tx = self.pool().begin().await?;
        let changed: Vec<Item> = match recent {
            None => {
                sqlx::query_as(concat!("SELECT ", item_columns!(), " FROM item WHERE folder_id = ? AND modseq > ? AND (flags & 64) = 0 ORDER BY modseq, id LIMIT ?"))
                    .bind(folder_id)
                    .bind(since)
                    .bind(limit.max(0))
                    .fetch_all(&mut *tx)
                    .await?
            }
            Some((cutoff, also)) => {
                // The ids in change order from the indexes, then the rows of those ids (`+account_id`: see `items_page_by_received`).
                let ids: Vec<i64> = sqlx::query_scalar(
                    "SELECT id FROM (\
                       SELECT id, modseq FROM item WHERE account_id = ?1 AND folder_id = ?2 AND (flags & 64) = 0 AND received_at >= ?4 AND modseq > ?3 \
                       UNION \
                       SELECT id, modseq FROM item WHERE id IN (SELECT value FROM json_each(?5)) AND account_id = ?1 AND folder_id = ?2 AND (flags & 64) = 0 AND modseq > ?3) \
                     ORDER BY modseq, id LIMIT ?6",
                )
                .bind(account_id)
                .bind(folder_id)
                .bind(since)
                .bind(cutoff)
                .bind(serde_json::to_string(also)?)
                .bind(limit.max(0))
                .fetch_all(&mut *tx)
                .await?;
                if ids.is_empty() {
                    Vec::new()
                } else {
                    let rows: Vec<Item> = sqlx::query_as(concat!("SELECT ", item_columns!(), " FROM item WHERE +account_id = ? AND id IN (SELECT value FROM json_each(?))"))
                        .bind(account_id)
                        .bind(serde_json::to_string(&ids)?)
                        .fetch_all(&mut *tx)
                        .await?;
                    let mut by_id: std::collections::HashMap<i64, Item> = rows.into_iter().map(|i| (i.id, i)).collect();
                    ids.iter().filter_map(|id| by_id.remove(id)).collect()
                }
            }
        };
        let removed: Vec<Tombstone> = sqlx::query_as(
            "SELECT item_id, folder_id, uid, modseq, received_at, created_modseq FROM tombstone WHERE folder_id = ?1 AND modseq > ?2 AND associated = 0 \
             AND NOT EXISTS (SELECT 1 FROM item WHERE id = tombstone.item_id AND folder_id = ?1) ORDER BY modseq LIMIT ?3",
        )
        .bind(folder_id)
        .bind(since)
        .bind(limit.max(0))
        .fetch_all(&mut *tx)
        .await?;
        let modseq: i64 = sqlx::query_scalar("SELECT modseq FROM account WHERE id = ?")
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::NotFound)?;
        tx.commit().await?;
        count_rows(changed.len());
        Ok(Changes {
            changed,
            removed,
            modseq,
        })
    }

    /// The next page of the changes *after* the last ones a caller was given (see [`ChangeCursor`]). Each list is
    /// fetched only when its cursor is `Some`; at most `limit` rows of each come back in change-number order, and the
    /// caller resumes from the last row it processed. Unlike [`Store::changes_limited`], a page can be cut inside a
    /// group of rows that share a change number (a folder deletion writes its tombstones with one number): the cursor
    /// carries the row id too, so no row is skipped or repeated.
    pub async fn changes_after(
        &self,
        account_id: i64,
        folder_id: i64,
        changed_after: Option<ChangeCursor>,
        removed_after: Option<ChangeCursor>,
        limit: i64,
    ) -> Result<ChangesPage> {
        self.folder(account_id, folder_id).await?;
        let limit = limit.max(1);
        // A read-only snapshot: the three statements see the same mailbox.
        let mut tx = self.pool().begin().await?;
        let changed: Vec<Item> = match changed_after {
            None => Vec::new(),
            Some(c) => {
                sqlx::query_as(concat!(
                    "SELECT ",
                    item_columns!(),
                    " FROM item WHERE folder_id = ?1 AND (flags & 64) = 0 \
                     AND (modseq > ?2 OR (modseq = ?2 AND id > ?3)) ORDER BY modseq, id LIMIT ?4"
                ))
                .bind(folder_id)
                .bind(c.modseq)
                .bind(c.id)
                .bind(limit)
                .fetch_all(&mut *tx)
                .await?
            }
        };
        let removed: Vec<Tombstone> = match removed_after {
            None => Vec::new(),
            Some(c) => {
                sqlx::query_as(
                    "SELECT item_id, folder_id, uid, modseq, received_at, created_modseq FROM tombstone \
                     WHERE folder_id = ?1 AND (modseq > ?2 OR (modseq = ?2 AND item_id > ?3)) AND associated = 0 \
                     AND NOT EXISTS (SELECT 1 FROM item WHERE id = tombstone.item_id AND folder_id = ?1) \
                     ORDER BY modseq, item_id LIMIT ?4",
                )
                .bind(folder_id)
                .bind(c.modseq)
                .bind(c.id)
                .bind(limit)
                .fetch_all(&mut *tx)
                .await?
            }
        };
        let modseq: i64 = sqlx::query_scalar("SELECT modseq FROM account WHERE id = ?")
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::NotFound)?;
        tx.commit().await?;
        count_rows(changed.len() + removed.len());
        Ok(ChangesPage {
            changed,
            removed,
            modseq,
        })
    }

    /// One page of the changes a folder holds in **delivery-time order**, newest delivery first: items with
    /// `since < modseq` (and at most `until_modseq`, the snapshot a first sync is built on), delivered at or before
    /// `until` (the page cursor), and removals of items that are gone. ActiveSync walks a change batch in this order:
    /// Exchange binds the mailbox manifest with `ManifestConfigFlags.OrderByDeliveryTime` and resumes it by its own
    /// state, which here is the delivery time of the last operation sent.
    // FirstTimeSyncProvider.GetPositionedQueryResult (sort by ReceivedTime descending, seek to ReceivedTime <= watermark).
    #[allow(clippy::too_many_arguments)]
    pub async fn changes_page_by_delivery(
        &self,
        account_id: i64,
        folder_id: i64,
        since: i64,
        until_modseq: Option<i64>,
        until: Option<DateTime<Utc>>,
        limit: i64,
        recent: Option<(DateTime<Utc>, &[i64])>,
    ) -> Result<Changes> {
        self.folder(account_id, folder_id).await?;
        let mut tx = self.pool().begin().await?;
        // A time filter narrows the query to the days it covers plus the items the device already has (see
        // `changes_limited_recent`); the page cursor and the snapshot apply to both arms.
        let changed: Vec<Item> = match recent {
            None => {
                sqlx::query_as(concat!(
                    "SELECT ",
                    item_columns!(),
                    " FROM item WHERE folder_id = ?1 AND (flags & 64) = 0 AND modseq > ?2 \
                     AND (?3 IS NULL OR modseq <= ?3) AND (?4 IS NULL OR received_at <= ?4) \
                     ORDER BY received_at DESC, id DESC LIMIT ?5"
                ))
                .bind(folder_id)
                .bind(since)
                .bind(until_modseq)
                .bind(until)
                .bind(limit.max(0))
                .fetch_all(&mut *tx)
                .await?
            }
            Some((cutoff, also)) => {
                let ids: Vec<i64> = sqlx::query_scalar(
                    "SELECT id FROM (\
                       SELECT id, modseq, received_at FROM item WHERE account_id = ?1 AND folder_id = ?2 AND (flags & 64) = 0 AND received_at >= ?4 AND modseq > ?3 \
                       UNION \
                       SELECT id, modseq, received_at FROM item WHERE id IN (SELECT value FROM json_each(?5)) AND account_id = ?1 AND folder_id = ?2 AND (flags & 64) = 0 AND modseq > ?3) \
                     WHERE (?7 IS NULL OR modseq <= ?7) AND (?8 IS NULL OR received_at <= ?8) \
                     ORDER BY received_at DESC, id DESC LIMIT ?6",
                )
                .bind(account_id)
                .bind(folder_id)
                .bind(since)
                .bind(cutoff)
                .bind(serde_json::to_string(also)?)
                .bind(limit.max(0))
                .bind(until_modseq)
                .bind(until)
                .fetch_all(&mut *tx)
                .await?;
                if ids.is_empty() {
                    Vec::new()
                } else {
                    let rows: Vec<Item> = sqlx::query_as(concat!("SELECT ", item_columns!(), " FROM item WHERE +account_id = ? AND id IN (SELECT value FROM json_each(?))"))
                        .bind(account_id)
                        .bind(serde_json::to_string(&ids)?)
                        .fetch_all(&mut *tx)
                        .await?;
                    let mut by_id: std::collections::HashMap<i64, Item> =
                        rows.into_iter().map(|i| (i.id, i)).collect();
                    ids.iter().filter_map(|id| by_id.remove(id)).collect()
                }
            }
        };
        // Removals sort by the delivery time of the item they remove; a removal of an item this page does not see
        // (moved out, or the second tombstone of a move) is filtered by the NOT EXISTS below.
        let removed: Vec<Tombstone> = sqlx::query_as(
            "SELECT item_id, folder_id, uid, modseq, received_at, created_modseq FROM tombstone WHERE folder_id = ?1 AND modseq > ?2 AND associated = 0 \
             AND (?3 IS NULL OR modseq <= ?3) AND (?4 IS NULL OR received_at <= ?4) \
             AND NOT EXISTS (SELECT 1 FROM item WHERE id = tombstone.item_id AND folder_id = ?1) \
             ORDER BY received_at DESC, item_id DESC LIMIT ?5",
        )
        .bind(folder_id)
        .bind(since)
        .bind(until_modseq)
        .bind(until)
        .bind(limit.max(0))
        .fetch_all(&mut *tx)
        .await?;
        let modseq: i64 = sqlx::query_scalar("SELECT modseq FROM account WHERE id = ?")
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::NotFound)?;
        tx.commit().await?;
        count_rows(changed.len() + removed.len());
        Ok(Changes {
            changed,
            removed,
            modseq,
        })
    }
}
