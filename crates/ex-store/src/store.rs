use crate::calendar_log::Trigger;
use crate::events;
use crate::{
    Account, BlobStore, Changes, Error, Flags, Folder, FolderCounts, FolderRole, Item, NewItem,
    Result, Tombstone,
};
use chrono::{DateTime, Utc};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use crate::writer::{Holder, WriteTx};
use std::future::Future;
use std::panic::Location;
use std::path::Path;

/// Item rows loaded by the listing calls since the process started (read by the benches; a diagnostic, not state).
pub static ITEM_ROWS_LOADED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) fn count_rows(n: usize) {
    ITEM_ROWS_LOADED.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
}

// Column lists as macros so queries stay `&'static str` via `concat!` (sqlx rejects runtime-built SQL).
macro_rules! item_columns {
    () => {
        "id, account_id, folder_id, uid, item_class, subject, from_addr, to_addrs, message_id, sent_at, \
         received_at, size, flags, keywords, blob, props, modseq, created_modseq, conv_id, conv_index"
    };
}
macro_rules! folder_columns {
    () => {
        "id, account_id, parent_id, display_name, folder_class, role, uid_validity, uid_next, modseq, deleted, hidden, special"
    };
}

/// Parent of each well-known folder at provisioning time.
fn default_parent(role: FolderRole) -> Option<FolderRole> {
    match role {
        FolderRole::Root => None,
        FolderRole::MsgFolderRoot => Some(FolderRole::Root),
        _ => Some(FolderRole::MsgFolderRoot),
    }
}

/// How a message got into its folder, for the event history.
pub(crate) enum Origin<'a> {
    Saved,
    Delivered,
    CopyOf(&'a Item),
}

/// Sent after every committed change, so IMAP IDLE, ActiveSync Ping and EWS notifications can wake up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangeEvent {
    pub account_id: i64,
    /// The folder whose contents changed, or `None` for a folder-hierarchy change.
    pub folder_id: Option<i64>,
    pub modseq: i64,
}

/// The id of the next account: above every id there is and every id that was ever removed. State outside this
/// database (ActiveSync devices, web sessions, logon cookies) names a mailbox by its id, so an id is never reused.
// A new mailbox gets a new ExchangeGuid; nothing of a removed one can be taken for it.
pub(crate) const NEXT_ACCOUNT_ID: &str = "(SELECT max(coalesce(max(id), 0), \
     coalesce((SELECT CAST(value AS INTEGER) FROM dir_meta WHERE key = 'account.last_id'), 0)) + 1 FROM account_all)";

/// Records that `id` was used, before its account row is deleted.
pub(crate) async fn retire_account_id(tx: &mut sqlx::SqliteConnection, id: i64) -> Result<()> {
    sqlx::query(
        "INSERT INTO dir_meta (key, value) VALUES ('account.last_id', ?) ON CONFLICT (key) DO UPDATE \
         SET value = excluded.value WHERE CAST(excluded.value AS INTEGER) > CAST(value AS INTEGER)",
    )
    .bind(id.to_string())
    .execute(tx)
    .await?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Store {
    pool: SqlitePool,
    /// The one connection every write of this process goes through, so writers wait in line (the pool hands a
    /// connection to the one that asked first) instead of polling SQLite's lock, where one can lose for longer than
    /// the busy timeout while the others take turns: "database is locked".
    write_pool: SqlitePool,
    holder: Holder,
    dir: std::path::PathBuf,
    blobs: BlobStore,
    events: tokio::sync::broadcast::Sender<ChangeEvent>,
    dir_events: tokio::sync::broadcast::Sender<crate::DirectoryEvent>,
    /// The full-text index extraction, set once by [`Store::enable_text_index`] (see `textindex.rs`).
    pub(crate) text_index: crate::textindex::ProviderCell,
    /// The accepted domains as the mail flow reads them (see `accepted_domains.rs`).
    pub(crate) accepted_cache: crate::accepted_domains::Cache,
    /// The DKIM signing configurations as the outbound queue reads them (see `dkim.rs`).
    pub(crate) dkim_cache: crate::dkim::Cache,
    /// The settings of the automatic certificate as the server follows them (see `acme.rs`).
    pub(crate) acme_cache: crate::acme::Cache,
    /// The anti-phish policy as incoming mail is checked by it (see `antiphish.rs`).
    pub(crate) anti_phish_cache: crate::antiphish::Cache,
    /// The open mailbox sessions of EWS, EAS and OWA (see `activity.rs`).
    pub(crate) sessions: crate::activity::Sessions,
}

impl Store {
    /// Flushes the write-ahead log into the database file and closes the connection pool (clean shutdown).
    /// Other clones of this handle must not be used afterwards.
    pub async fn close(&self) {
        self.write_pool.close().await;
        let _ = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&self.pool)
            .await;
        self.pool.close().await;
    }

    /// Opens (creating if needed) the store in `dir`: `store.db` plus a `blobs/` directory.
    pub async fn open(dir: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(dir, StoreOptions::default()).await
    }

    /// Like [`Store::open`], with options (message file compression, ...).
    pub async fn open_with(dir: impl AsRef<Path>, options: StoreOptions) -> Result<Self> {
        let dir = dir.as_ref();
        tokio::fs::create_dir_all(dir.join("blobs")).await?;
        let opts = SqliteConnectOptions::new()
            .filename(dir.join("store.db"))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(match options.durability {
                Durability::Full => SqliteSynchronous::Full,
                Durability::Normal => SqliteSynchronous::Normal,
            })
            .foreign_keys(true)
            // For the writers of other processes (the command line beside the server); those of this one queue for
            // `write_pool`. A commit alone has been measured at 6 s on a loaded disk (it fsyncs with the lock held).
            .busy_timeout(WRITE_QUEUE_TIMEOUT);
        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(opts.clone())
            .await?;
        sqlx::migrate!("./migrations").run(&pool).await?;
        let write_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .acquire_timeout(WRITE_QUEUE_TIMEOUT)
            .connect_with(opts)
            .await?;
        let (events, _) = tokio::sync::broadcast::channel(1024);
        let (dir_events, _) = tokio::sync::broadcast::channel(256);
        let store = Self {
            pool,
            write_pool,
            holder: Default::default(),
            dir: dir.to_path_buf(),
            blobs: BlobStore::with_compression(dir.join("blobs"), options.compression)
                .durable(options.durability == Durability::Full),
            events,
            dir_events,
            text_index: Default::default(),
            accepted_cache: Default::default(),
            dkim_cache: Default::default(),
            acme_cache: Default::default(),
            anti_phish_cache: Default::default(),
            sessions: Default::default(),
        };
        // Accounts created before the special folders existed get them now (idempotent).
        for account in store.accounts().await? {
            store.ensure_special_folders(account.id).await?;
        }
        if !options.no_recoverable_items_purge {
            store.spawn_background();
        }
        if !options.no_background_index {
            store.spawn_indexer();
            store.spawn_conversation_backfill();
            store.spawn_message_size_backfill();
        }
        Ok(store)
    }

    /// Starts a transaction as a writer (`BEGIN IMMEDIATE`). In WAL mode a deferred transaction that reads and then
    /// writes fails with SQLITE_BUSY_SNAPSHOT (517, "database is locked") when another writer committed in between;
    /// no busy timeout helps. Taking the write lock up front makes the busy timeout apply instead.
    #[track_caller]
    pub(crate) fn begin_write(&self) -> impl Future<Output = std::result::Result<WriteTx, sqlx::Error>> + Send + '_ {
        let caller = Location::caller();
        self.holder.check(caller);
        async move {
            let tx = self.write_pool.begin_with("BEGIN IMMEDIATE").await?;
            Ok(WriteTx::new(tx, &self.holder, caller))
        }
    }

    /// The directory holding `store.db` and `blobs/`.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Connections for reading.
    pub(crate) fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// The connection for writing: every statement that changes `store.db` runs on it, or in [`Store::begin_write`].
    /// Never ask for it while holding it (see `writer.rs`).
    #[track_caller]
    pub(crate) fn writer(&self) -> &SqlitePool {
        self.holder.check(Location::caller());
        &self.write_pool
    }

    pub(crate) fn dir_events(&self) -> &tokio::sync::broadcast::Sender<crate::DirectoryEvent> {
        &self.dir_events
    }

    pub(crate) fn emit(&self, account_id: i64, folder_id: Option<i64>, modseq: i64) {
        self.notify(account_id, folder_id, modseq);
    }

    /// Subscribes to change events for all mailboxes; filter by `account_id`. A lagged receiver should
    /// treat it as "anything may have changed" and resync.
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<ChangeEvent> {
        self.events.subscribe()
    }

    /// Number of live [`Store::subscribe`] receivers. Lets a test wait until a hanging request (EAS Ping/Sync, IMAP IDLE)
    /// has registered its subscription instead of sleeping.
    #[doc(hidden)]
    pub fn change_subscribers(&self) -> usize {
        self.events.receiver_count()
    }

    pub(crate) fn notify(&self, account_id: i64, folder_id: Option<i64>, modseq: i64) {
        // No receivers is fine.
        let _ = self.events.send(ChangeEvent {
            account_id,
            folder_id,
            modseq,
        });
    }

    pub fn blobs(&self) -> &BlobStore {
        &self.blobs
    }

    // ------------------------------------------------------------------ accounts

    /// Creates an account and its well-known folders.
    pub async fn create_account(
        &self,
        address: &str,
        display_name: &str,
        password_hash: Option<&str>,
    ) -> Result<Account> {
        self.create_account_of_kind(address, display_name, password_hash, "user").await
    }

    /// [`Store::create_account`] with the raw `account.kind` of the new row (`archive` for an archive mailbox).
    pub(crate) async fn create_account_of_kind(
        &self,
        address: &str,
        display_name: &str,
        password_hash: Option<&str>,
        kind: &str,
    ) -> Result<Account> {
        let address = address.trim();
        if !address.contains('@') {
            return Err(Error::Invalid(format!("not an address: {address}")));
        }
        if self.address_in_use(address).await? {
            return Err(Error::Conflict(address.to_owned()));
        }
        let mut tx = self.begin_write().await?;
        let id: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "INSERT INTO account_all (id, primary_address, display_name, password_hash, created_at, kind) \
             VALUES ({NEXT_ACCOUNT_ID}, ?, ?, ?, ?, ?) RETURNING id",
        )))
        .bind(address)
        .bind(display_name)
        .bind(password_hash)
        .bind(Utc::now())
        .bind(kind)
        .fetch_one(&mut *tx)
        .await?;

        let mut ids = std::collections::HashMap::new();
        for role in FolderRole::ALL {
            let (name, class) = role.defaults();
            let parent = default_parent(role).map(|p| ids[&p]);
            let fid = insert_folder(&mut tx, id, parent, name, class, Some(role)).await?;
            if matches!(role, FolderRole::Archive | FolderRole::ConversationHistory) {
                // A vanilla Exchange 15.2 mailbox has neither (live capture: IMAP LIST, Get-MailboxFolderStatistics);
                // they exist as roles so the distinguished ids resolve, but stay hidden until a client creates them.
                sqlx::query("UPDATE folder SET hidden = 1 WHERE id = ?")
                    .bind(fid)
                    .execute(&mut *tx)
                    .await?;
            }
            ids.insert(role, fid);
        }
        crate::mapi::ensure_special_folders_tx(&mut tx, id).await?;
        tx.commit().await?;
        self.dir_touched().await;
        self.account(id).await
    }

    pub async fn account(&self, id: i64) -> Result<Account> {
        sqlx::query_as("SELECT id, primary_address, display_name, password_hash, modseq FROM account WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(Error::NotFound)
    }

    /// Finds the account for a primary or secondary SMTP address (case-insensitive).
    pub async fn account_by_address(&self, address: &str) -> Result<Option<Account>> {
        Ok(sqlx::query_as(
            "SELECT id, primary_address, display_name, password_hash, modseq FROM account \
             WHERE primary_address = ?1 \
                OR id = (SELECT account_id FROM account_address WHERE address = ?1)",
        )
        .bind(address.trim())
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Display names of the mailboxes that carry these SMTP addresses (primary or secondary), keyed by the lower-case
    /// address. ActiveSync renders a message's `To`/`From`/`DisplayTo` from the resolved recipient, which for a local
    /// address is the mailbox display name.
    pub async fn display_names(
        &self,
        addresses: &[String],
    ) -> Result<std::collections::HashMap<String, String>> {
        if addresses.is_empty() {
            return Ok(Default::default());
        }
        let json = serde_json::to_string(addresses)?;
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT a.primary_address, a.display_name FROM account a \
             WHERE lower(a.primary_address) IN (SELECT lower(value) FROM json_each(?1)) \
             UNION \
             SELECT aa.address, a.display_name FROM account_address aa JOIN account a ON a.id = aa.account_id \
             WHERE lower(aa.address) IN (SELECT lower(value) FROM json_each(?2))",
        )
        .bind(&json)
        .bind(&json)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(address, name)| (address.to_ascii_lowercase(), name))
            .collect())
    }

    /// All mailboxes (users, shared, room and equipment). The hidden public-folder account is not listed.
    pub async fn accounts(&self) -> Result<Vec<Account>> {
        Ok(sqlx::query_as("SELECT id, primary_address, display_name, password_hash, modseq FROM account WHERE kind NOT IN ('public', 'archive') ORDER BY id")
            .fetch_all(&self.pool)
            .await?)
    }

    /// Sets the password hash and forgets the NT hash: it belonged to the old password, so NTLM must not keep
    /// accepting it. Callers that know the password use [`Store::set_password_hashes`] instead.
    pub async fn set_password_hash(&self, account_id: i64, hash: &str) -> Result<()> {
        let n = sqlx::query("UPDATE account_all SET password_hash = ?, nt_hash = NULL WHERE id = ?")
            .bind(hash)
            .bind(account_id)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// Sets the password hash and the NT hash of the same password in one statement.
    pub async fn set_password_hashes(
        &self,
        account_id: i64,
        hash: &str,
        nt_hash: &[u8; 16],
    ) -> Result<()> {
        let n = sqlx::query("UPDATE account_all SET password_hash = ?, nt_hash = ? WHERE id = ?")
            .bind(hash)
            .bind(&nt_hash[..])
            .bind(account_id)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// Stores the NT hash of the password just given to a new mailbox (creation takes only the Argon2 hash).
    pub async fn set_nt_hash(&self, account_id: i64, nt_hash: &[u8; 16]) -> Result<()> {
        sqlx::query("UPDATE account_all SET nt_hash = ? WHERE id = ?")
            .bind(&nt_hash[..])
            .bind(account_id)
            .execute(self.writer())
            .await?;
        Ok(())
    }

    /// The NT hash of a local mailbox's password, if one is stored. Never log it.
    pub async fn nt_hash(&self, account_id: i64) -> Result<Option<[u8; 16]>> {
        let v: Option<Option<Vec<u8>>> =
            sqlx::query_scalar("SELECT nt_hash FROM account WHERE id = ?")
                .bind(account_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(v.flatten()
            .and_then(|b| <[u8; 16]>::try_from(b.as_slice()).ok()))
    }

    /// Stores the NT hash for the password whose Argon2 hash is `password_hash`: only when that is still the
    /// account's password (a concurrent password change wins). Returns whether it was stored.
    pub async fn backfill_nt_hash(
        &self,
        account_id: i64,
        password_hash: &str,
        nt_hash: &[u8; 16],
    ) -> Result<bool> {
        let n = sqlx::query(
            "UPDATE account_all SET nt_hash = ? WHERE id = ? AND password_hash = ? AND nt_hash IS NULL",
        )
        .bind(&nt_hash[..])
        .bind(account_id)
        .bind(password_hash)
        .execute(self.writer())
        .await?
        .rows_affected();
        Ok(n > 0)
    }

    pub async fn add_address(&self, account_id: i64, address: &str) -> Result<()> {
        if self.address_in_use(address).await? {
            return Err(Error::Conflict(address.to_owned()));
        }
        sqlx::query("INSERT INTO account_address (address, account_id) VALUES (?, ?)")
            .bind(address.trim())
            .bind(account_id)
            .execute(self.writer())
            .await?;
        Ok(())
    }

    pub async fn addresses(&self, account_id: i64) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT address FROM account_address WHERE account_id = ? ORDER BY address",
        )
        .bind(account_id)
        .fetch_all(&self.pool)
        .await?)
    }

    // ------------------------------------------------------------------ folders

    /// All live folders of the mailbox, parents before children (internal folders excluded, see [`Store::folders_all`]).
    pub async fn folders(&self, account_id: i64) -> Result<Vec<Folder>> {
        let rows: Vec<Folder> = sqlx::query_as(concat!(
            "SELECT ",
            folder_columns!(),
            " FROM folder WHERE account_id = ? AND deleted = 0 AND special IS NULL ORDER BY id"
        ))
        .bind(account_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Like [`Store::folders`] but including the internal ("special") folders only MAPI lists.
    pub async fn folders_all(&self, account_id: i64) -> Result<Vec<Folder>> {
        Ok(sqlx::query_as(concat!(
            "SELECT ",
            folder_columns!(),
            " FROM folder WHERE account_id = ? AND deleted = 0 ORDER BY id"
        ))
        .bind(account_id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn folder(&self, account_id: i64, folder_id: i64) -> Result<Folder> {
        sqlx::query_as(concat!(
            "SELECT ",
            folder_columns!(),
            " FROM folder WHERE account_id = ? AND id = ? AND deleted = 0"
        ))
        .bind(account_id)
        .bind(folder_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(Error::NotFound)
    }

    pub async fn folder_by_role(&self, account_id: i64, role: FolderRole) -> Result<Folder> {
        sqlx::query_as(concat!(
            "SELECT ",
            folder_columns!(),
            " FROM folder WHERE account_id = ? AND role = ? AND deleted = 0"
        ))
        .bind(account_id)
        .bind(role.as_str())
        .fetch_optional(&self.pool)
        .await?
        .ok_or(Error::NotFound)
    }

    pub async fn create_folder(
        &self,
        account_id: i64,
        parent_id: i64,
        name: &str,
        folder_class: &str,
    ) -> Result<Folder> {
        self.folder(account_id, parent_id).await?;
        if name.is_empty() {
            return Err(Error::Invalid("empty folder name".into()));
        }
        // The Archive folder is `CanCreate | AlwaysDeferInitialization` (DefaultFoldersCatalog): a vanilla
        // mailbox has none, so a client creating "Archive" under the IPM subtree succeeds (FolderCreateCommand saves a
        // new folder). Our placeholder (role archive, hidden) is that creation: reveal it instead of a name conflict.
        let placeholder: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM folder WHERE account_id = ? AND parent_id = ? AND deleted = 0 AND hidden = 1 \
             AND role = 'archive' AND display_name = ? COLLATE NOCASE",
        )
        .bind(account_id)
        .bind(parent_id)
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        if let Some(id) = placeholder {
            let mut tx = self.begin_write().await?;
            let modseq = next_modseq(&mut tx, account_id).await?;
            sqlx::query("UPDATE folder SET hidden = 0, folder_class = ?, modseq = ? WHERE id = ?")
                .bind(folder_class)
                .bind(modseq)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            events::folder_created(&mut tx, id).await?;
            tx.commit().await?;
            let folder = self.folder(account_id, id).await?;
            self.notify(account_id, None, folder.modseq);
            return Ok(folder);
        }
        let siblings: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM folder WHERE account_id = ? AND parent_id = ? AND deleted = 0 \
             AND display_name = ? COLLATE NOCASE",
        )
        .bind(account_id)
        .bind(parent_id)
        .bind(name)
        .fetch_one(&self.pool)
        .await?;
        if siblings > 0 {
            return Err(Error::Conflict(name.to_owned()));
        }
        let mut tx = self.begin_write().await?;
        let id = insert_folder(
            &mut tx,
            account_id,
            Some(parent_id),
            name,
            folder_class,
            None,
        )
        .await?;
        events::folder_created(&mut tx, id).await?;
        tx.commit().await?;
        let folder = self.folder(account_id, id).await?;
        self.notify(account_id, None, folder.modseq);
        Ok(folder)
    }

    /// Renames and/or re-parents a user folder. Well-known folders cannot be moved.
    pub async fn update_folder(
        &self,
        account_id: i64,
        folder_id: i64,
        new_name: Option<&str>,
        new_parent: Option<i64>,
    ) -> Result<Folder> {
        let folder = self.folder(account_id, folder_id).await?;
        if folder.is_internal() {
            return Err(Error::Invalid("cannot change an internal folder".into()));
        }
        if let Some(p) = new_parent {
            if folder.role().is_some() {
                return Err(Error::Invalid("cannot move a well-known folder".into()));
            }
            self.folder(account_id, p).await?;
            if self.is_descendant(account_id, p, folder_id).await? {
                return Err(Error::Invalid("cannot move a folder into itself".into()));
            }
        }
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        sqlx::query(
            "UPDATE folder SET display_name = COALESCE(?, display_name), parent_id = COALESCE(?, parent_id), \
             modseq = ? WHERE id = ?",
        )
        .bind(new_name)
        .bind(new_parent)
        .bind(modseq)
        .bind(folder_id)
        .execute(&mut *tx)
        .await?;
        let moved = new_parent.is_some_and(|p| Some(p) != folder.parent_id);
        if moved {
            events::folder_moved(&mut tx, folder_id, folder.parent_id.unwrap_or_default()).await?;
        }
        if !folder.hidden && (!moved || new_name.is_some_and(|n| n != folder.display_name)) {
            events::folder_modified(&mut tx, folder_id).await?;
        }
        tx.commit().await?;
        self.notify(account_id, None, modseq);
        self.folder(account_id, folder_id).await
    }

    async fn is_descendant(&self, account_id: i64, candidate: i64, ancestor: i64) -> Result<bool> {
        let mut cur = Some(candidate);
        while let Some(id) = cur {
            if id == ancestor {
                return Ok(true);
            }
            cur = self.folder(account_id, id).await?.parent_id;
        }
        Ok(false)
    }

    /// Deletes a user folder, its subfolders and their items (leaving tombstones for sync).
    pub async fn delete_folder(&self, account_id: i64, folder_id: i64) -> Result<()> {
        let folder = self.folder(account_id, folder_id).await?;
        if folder.is_protected() {
            return Err(Error::Invalid("cannot delete a well-known folder".into()));
        }
        // Collect the subtree.
        let all = self.folders(account_id).await?;
        let mut subtree = vec![folder_id];
        let mut i = 0;
        while i < subtree.len() {
            let parent = subtree[i];
            subtree.extend(
                all.iter()
                    .filter(|f| f.parent_id == Some(parent))
                    .map(|f| f.id),
            );
            i += 1;
        }
        // The deepest folders first, the order of the events (lab: DeleteFolder of a folder with subfolders).
        subtree.reverse();
        let deletions = self.special_folder_opt(account_id, "rdeletions").await?;
        // Without a folder to keep them in, the messages of a held mailbox stay where they are.
        let held = self.hold(account_id).await?.any();
        if deletions.is_none() && held {
            return Err(Error::Held);
        }
        let purges = if held { self.special_folder_opt(account_id, "rpurges").await? } else { None };
        // The plans are made before the write transaction opens, as in `delete_item`.
        let mut plans: std::collections::HashMap<i64, crate::calendar_log::Plan> =
            std::collections::HashMap::new();
        for fid in &subtree {
            let items: Vec<Item> = sqlx::query_as(concat!(
                "SELECT ",
                item_columns!(),
                " FROM item WHERE folder_id = ? AND (flags & 64) = 0 ORDER BY uid"
            ))
            .bind(fid)
            .fetch_all(self.pool())
            .await?;
            for it in items {
                if let Some(plan) = self
                    .calendar_log_plan(&it, Trigger::HardDelete, None)
                    .await?
                {
                    plans.insert(it.id, plan);
                }
            }
        }
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        let subtree_ids = subtree.clone();
        for fid in subtree {
            // The messages of a deleted folder go to Recoverable Items\Deletions like individually deleted ones
            // folder-associated items are destroyed, except
            // under a hold, where they go to Purges (lab: DeleteFolder HardDelete).
            let items: Vec<Item> = if plans.is_empty() && deletions.is_none() {
                Vec::new()
            } else {
                sqlx::query_as(concat!(
                    "SELECT ",
                    item_columns!(),
                    " FROM item WHERE folder_id = ? AND (flags & 64) = 0 ORDER BY uid"
                ))
                .bind(fid)
                .fetch_all(&mut *tx)
                .await?
            };
            for it in &items {
                let plan = plans.get(&it.id);
                if let Some(plan) = plan {
                    Self::calendar_log_before_tx(&mut tx, it, plan, modseq).await?;
                }
                if let Some(d) = &deletions {
                    soft_delete_tx(&mut tx, it, d.id, modseq).await?;
                    events::item_event(&mut tx, events::MOVED, it.id, Some((it.id, it.created_modseq, it.folder_id))).await?;
                    if let Some(plan) = plan {
                        Self::calendar_log_after_tx(&mut tx, it, plan, modseq).await?;
                    }
                }
            }
            if let Some(p) = &purges {
                let associated: Vec<Item> = sqlx::query_as(concat!(
                    "SELECT ",
                    item_columns!(),
                    " FROM item WHERE folder_id = ? AND (flags & 64) != 0 ORDER BY uid"
                ))
                .bind(fid)
                .fetch_all(&mut *tx)
                .await?;
                for it in &associated {
                    soft_delete_tx(&mut tx, it, p.id, modseq).await?;
                }
            }
            events::folder_items_deleted(&mut tx, fid).await?;
            sqlx::query(
                "INSERT INTO tombstone (item_id, folder_id, uid, modseq, associated, received_at, created_modseq) \
                 SELECT id, folder_id, uid, ?, (flags & 64) != 0, received_at, created_modseq FROM item WHERE folder_id = ?",
            )
            .bind(modseq)
            .bind(fid)
            .execute(&mut *tx)
            .await?;
            orphan_candidates(&mut tx, "folder_id", fid).await?;
            sqlx::query("DELETE FROM item WHERE folder_id = ?")
                .bind(fid)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE folder SET deleted = 1, modseq = ? WHERE id = ?")
                .bind(modseq)
                .bind(fid)
                .execute(&mut *tx)
                .await?;
        }
        for &fid in &subtree_ids {
            if !all.iter().any(|f| f.id == fid && f.hidden) {
                events::folder_deleted(&mut tx, fid).await?;
            }
        }
        tx.commit().await?;
        self.forget_search_folders(account_id, &subtree_ids).await?;
        self.notify(account_id, None, modseq);
        Ok(())
    }

    /// Folders created, changed or deleted after `since` (deleted ones have `deleted == true`).
    pub async fn folder_changes(&self, account_id: i64, since: i64) -> Result<(Vec<Folder>, i64)> {
        let mut tx = self.begin_write().await?;
        let rows = sqlx::query_as(concat!(
            "SELECT ",
            folder_columns!(),
            " FROM folder WHERE account_id = ? AND modseq > ? AND special IS NULL ORDER BY id"
        ))
        .bind(account_id)
        .bind(since)
        .fetch_all(&mut *tx)
        .await?;
        let modseq = current_modseq(&mut tx, account_id).await?;
        tx.commit().await?;
        Ok((rows, modseq))
    }

    /// Like [`Store::folder_changes`] but also returning the internal ("special") folders, deleted ones included, so a
    /// caller that lists some of them (EAS lists the Sync Issues tree) can still report their deletion. The caller
    /// filters on [`Folder::special`]; the modseq is the account's current one.
    pub async fn folder_changes_all(
        &self,
        account_id: i64,
        since: i64,
    ) -> Result<(Vec<Folder>, i64)> {
        let mut tx = self.begin_write().await?;
        let rows = sqlx::query_as(concat!(
            "SELECT ",
            folder_columns!(),
            " FROM folder WHERE account_id = ? AND modseq > ? ORDER BY id"
        ))
        .bind(account_id)
        .bind(since)
        .fetch_all(&mut *tx)
        .await?;
        let modseq = current_modseq(&mut tx, account_id).await?;
        tx.commit().await?;
        Ok((rows, modseq))
    }

    /// Like [`Store::folder_changes`] with the internal folders EWS lists ([`crate::EWS_LISTED_SPECIALS`]) as well. Those rows
    /// carry the modseq they were created with (no change number is taken for them), so a client that synced before they existed
    /// sees them as created only if it syncs from modseq 0; a folder created later gets its own modseq.
    pub async fn folder_changes_ews(
        &self,
        account_id: i64,
        since: i64,
    ) -> Result<(Vec<Folder>, i64)> {
        let (mut rows, modseq) = self.folder_changes(account_id, since).await?;
        let specials: Vec<Folder> = sqlx::query_as(concat!("SELECT ", folder_columns!(), " FROM folder WHERE account_id = ? AND modseq > ? AND deleted = 0 AND special IS NOT NULL ORDER BY id"))
            .bind(account_id)
            .bind(since)
            .fetch_all(&self.pool)
            .await?;
        rows.extend(specials.into_iter().filter(Folder::listed_by_ews));
        rows.sort_by_key(|f| f.id);
        Ok((rows, modseq))
    }

    // ------------------------------------------------------------------ items

    /// Stores a raw RFC 5322 message in a folder (delivery, IMAP APPEND, EAS/EWS create of a message).
    pub async fn append_message(
        &self,
        account_id: i64,
        folder_id: i64,
        raw: &[u8],
        flags: Flags,
        keywords: &[String],
        received_at: Option<DateTime<Utc>>,
    ) -> Result<Item> {
        self.append_message_inner(
            account_id,
            folder_id,
            raw,
            flags,
            keywords,
            received_at,
            false,
            None,
            None,
            Origin::Saved,
        )
        .await
    }

    /// [`Store::append_message`] for mail that arrives in the mailbox: its watchers are told of new mail.
    pub async fn append_delivered(&self, account_id: i64, folder_id: i64, raw: &[u8], flags: Flags) -> Result<Item> {
        self.append_message_inner(account_id, folder_id, raw, flags, &[], None, false, None, None, Origin::Delivered)
            .await
    }

    /// The copy an Inbox rule files of the delivered message `source`: a copied event.
    pub async fn append_rule_copy(&self, account_id: i64, source: &Item, folder_id: i64, raw: &[u8], flags: Flags, keywords: &[String]) -> Result<Item> {
        self.append_message_inner(account_id, folder_id, raw, flags, keywords, None, false, None, None, Origin::CopyOf(source))
            .await
    }

    /// [`Store::append_message`] for a message delivered to the Inbox with its Focused / Other classification already
    /// decided (`other`), so the item is stored classified in one write (the inference agent's result is a
    /// property of the delivered message, `PropertiesForAllMessageCopies`).
    pub async fn append_message_classified(
        &self,
        account_id: i64,
        folder_id: i64,
        raw: &[u8],
        flags: Flags,
        keywords: &[String],
        other: bool,
    ) -> Result<Item> {
        let props = other.then(|| serde_json::json!({ crate::focused::PROP: 1 }));
        self.append_message_inner(account_id, folder_id, raw, flags, keywords, None, false, props, None, Origin::Saved)
            .await
    }

    /// A message an IMAP client appended: Exchange stores `ImapInternalDate` next to `ReceivedTime`
    /// (`Imap4RequestAppend.Process`), and IMAP then shows that date in UTC (`Item::has_imap_internal_date`).
    pub async fn append_imap_message(
        &self,
        account_id: i64,
        folder_id: i64,
        raw: &[u8],
        flags: Flags,
        keywords: &[String],
        internal_date: DateTime<Utc>,
    ) -> Result<Item> {
        self.append_message_inner(
            account_id,
            folder_id,
            raw,
            flags,
            keywords,
            Some(internal_date),
            true,
            None,
            None,
            Origin::Saved,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn append_message_inner(
        &self,
        account_id: i64,
        folder_id: i64,
        raw: &[u8],
        flags: Flags,
        keywords: &[String],
        received_at: Option<DateTime<Utc>>,
        imap_internal_date: bool,
        initial_props: Option<serde_json::Value>,
        delivery: Option<crate::DuplicateScope>,
        origin: Origin<'_>,
    ) -> Result<Item> {
        self.folder(account_id, folder_id).await?;
        self.check_public_save(folder_id, &crate::mime_class::import_class(raw), raw.len() as u64).await?;
        let summary = Summary::parse(raw);
        let hash = self.blobs.put(raw).await?;
        let index = self.index_text(&summary.subject, &summary.from, &summary.to, Some(raw));
        let props = if imap_internal_date {
            serde_json::json!({ crate::model::IMAP_INTERNAL_DATE: true })
        } else {
            initial_props.unwrap_or_else(|| serde_json::json!({}))
        };
        let received = received_at.unwrap_or_else(Utc::now);
        // The delivered message's conversation properties, as Exchange stamps them (`conversation::index`).
        let conv_index = crate::conversation::index(summary.thread_index.as_deref(), received);
        // The inbound conversion's class (`InboundMimeConverter`): reports are stored as `REPORT.*`.
        let class = crate::mime_class::import_class(raw);
        let msg_size = crate::msgsize::mime_base(raw, &class);
        let mut tx = self.begin_write().await?;
        if let Some(d) = delivery.and_then(|scope| crate::delivered_to::Delivered::of(&summary, folder_id, scope))
            && !d.record(&mut tx, account_id).await?
        {
            return Err(crate::delivered_to::refuse(tx, &hash).await?);
        }
        let modseq = next_modseq(&mut tx, account_id).await?;
        let uid = take_uid(&mut tx, folder_id).await?;
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO item (account_id, folder_id, uid, item_class, subject, from_addr, to_addrs, message_id, \
             sent_at, received_at, size, flags, keywords, blob, modseq, created_modseq, props, conv_id, conv_index) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?15, ?16, ?17, ?18) RETURNING id",
        )
        .bind(account_id)
        .bind(folder_id)
        .bind(uid)
        .bind(&class)
        .bind(&summary.subject)
        .bind(&summary.from)
        .bind(&summary.to)
        .bind(&summary.message_id)
        .bind(summary.date)
        .bind(received)
        .bind(raw.len() as i64)
        .bind(flags.0)
        .bind(serde_json::to_string(keywords)?)
        .bind(&hash)
        .bind(modseq)
        .bind(props.to_string())
        .bind(crate::conversation::id(&summary.subject).to_vec())
        .bind(&conv_index)
        .fetch_one(&mut *tx)
        .await?;
        crate::msgsize::put(&mut tx, id, msg_size).await?;
        if let Some(t) = &index {
            Self::index_put(&mut tx, id, t).await?;
        }
        if matches!(origin, Origin::Delivered) {
            crate::delivered_to::set_delivery_props(&mut tx, account_id, id, flags).await?;
        }
        match origin {
            Origin::Saved => events::item_event(&mut tx, events::CREATED, id, None).await?,
            Origin::Delivered => {
                events::item_event(&mut tx, events::CREATED, id, None).await?;
                events::item_event(&mut tx, events::NEW_MAIL, id, None).await?;
            }
            Origin::CopyOf(s) => events::item_event(&mut tx, events::COPIED, id, Some((s.id, s.created_modseq, s.folder_id))).await?,
        }
        tx.commit().await?;
        self.notify(account_id, Some(folder_id), modseq);
        self.item(account_id, id).await
    }

    /// Stores a non-MIME item (appointment, contact, task) described by JSON properties.
    pub async fn create_item(&self, account_id: i64, folder_id: i64, new: NewItem) -> Result<Item> {
        self.create_item_with_conv_index(account_id, folder_id, new, None)
            .await
    }

    /// `create_item` with an explicit PidTagConversationIndex. Exchange stores one property for the conversation
    /// index and the contact's `PersonId` (`PersonIdProperty` is a smart property over it), so a writer that
    /// sets `PersonId` must set the column too.
    pub async fn create_item_with_conv_index(
        &self,
        account_id: i64,
        folder_id: i64,
        new: NewItem,
        conv_index: Option<Vec<u8>>,
    ) -> Result<Item> {
        self.folder(account_id, folder_id).await?;
        self.check_public_save(folder_id, &new.item_class, new.props.to_string().len() as u64).await?;
        let received = Utc::now();
        // A non-MIME item has no `Thread-Index`: Exchange's store gives it a new index when it has none
        // (`MapiMessage`/`MessageItem.CoreObjectUpdateConversationIndex`).
        let conv_index = conv_index.unwrap_or_else(|| crate::conversation::store_index(received));
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        let uid = take_uid(&mut tx, folder_id).await?;
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO item (account_id, folder_id, uid, item_class, subject, received_at, size, flags, keywords, \
             props, modseq, created_modseq, conv_id, conv_index) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?11, ?12, ?13) RETURNING id",
        )
        .bind(account_id)
        .bind(folder_id)
        .bind(uid)
        .bind(&new.item_class)
        .bind(&new.subject)
        .bind(received)
        .bind(new.props.to_string().len() as i64)
        .bind(new.flags.0)
        .bind(serde_json::to_string(&new.keywords)?)
        .bind(new.props.to_string())
        .bind(modseq)
        .bind(crate::conversation::id(&new.subject).to_vec())
        .bind(&conv_index)
        .fetch_one(&mut *tx)
        .await?;
        crate::msgsize::put(
            &mut tx,
            id,
            crate::msgsize::props_base(&new.subject, &new.props),
        )
        .await?;
        events::item_event(&mut tx, events::CREATED, id, None).await?;
        tx.commit().await?;
        self.notify(account_id, Some(folder_id), modseq);
        self.item(account_id, id).await
    }

    pub async fn item(&self, account_id: i64, item_id: i64) -> Result<Item> {
        sqlx::query_as(concat!(
            "SELECT ",
            item_columns!(),
            " FROM item WHERE account_id = ? AND id = ?"
        ))
        .bind(account_id)
        .bind(item_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(Error::NotFound)
    }

    /// Items of a folder in UID order.
    pub async fn items(&self, account_id: i64, folder_id: i64) -> Result<Vec<Item>> {
        let items: Vec<Item> = sqlx::query_as(concat!(
            "SELECT ",
            item_columns!(),
            " FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 ORDER BY uid"
        ))
        .bind(account_id)
        .bind(folder_id)
        .fetch_all(&self.pool)
        .await?;
        count_rows(items.len());
        Ok(items)
    }

    /// A page of `items`: at most `limit` items in UID order with `uid > after_uid` (0 for the first page).
    /// The caller continues with the last item's uid.
    pub async fn items_page(
        &self,
        account_id: i64,
        folder_id: i64,
        after_uid: i64,
        limit: i64,
    ) -> Result<Vec<Item>> {
        let items: Vec<Item> = sqlx::query_as(concat!("SELECT ", item_columns!(), " FROM item WHERE account_id = ? AND folder_id = ? AND uid > ? AND (flags & 64) = 0 ORDER BY uid LIMIT ?"))
            .bind(account_id)
            .bind(folder_id)
            .bind(after_uid)
            .bind(limit.clamp(1, 10_000))
            .fetch_all(&self.pool)
            .await?;
        count_rows(items.len());
        Ok(items)
    }

    /// The newest `limit` items of a folder (highest UIDs), returned in UID order.
    pub async fn items_newest(
        &self,
        account_id: i64,
        folder_id: i64,
        limit: i64,
    ) -> Result<Vec<Item>> {
        let mut items: Vec<Item> = sqlx::query_as(concat!("SELECT ", item_columns!(), " FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 ORDER BY uid DESC LIMIT ?"))
            .bind(account_id)
            .bind(folder_id)
            .bind(limit.clamp(1, 100_000))
            .fetch_all(&self.pool)
            .await?;
        items.reverse();
        count_rows(items.len());
        Ok(items)
    }

    /// The raw MIME of a message item.
    pub async fn item_content(&self, item: &Item) -> Result<Vec<u8>> {
        match &item.blob {
            Some(hash) => self.blobs.get(hash).await,
            None => Err(Error::Invalid("item has no MIME content".into())),
        }
    }

    /// At most the first `max` bytes of the raw MIME of a message item (a list preview needs no more).
    pub async fn item_content_prefix(&self, item: &Item, max: usize) -> Result<Vec<u8>> {
        match &item.blob {
            Some(hash) => self.blobs.get_prefix(hash, max).await,
            None => Err(Error::Invalid("item has no MIME content".into())),
        }
    }

    /// Replaces flags and keywords (pass `None` to leave keywords unchanged). A change of the follow-up state
    /// ([`Flags::FLAGGED`] / [`Flags::FLAG_COMPLETE`]) also writes the properties Exchange keeps for it
    /// (`followup.rs`), so every protocol sees the same flag.
    pub async fn set_flags(
        &self,
        account_id: i64,
        item_id: i64,
        flags: Flags,
        keywords: Option<&[String]>,
    ) -> Result<Item> {
        let flags = flags.normalized();
        let before = self.item(account_id, item_id).await?;
        let item = self.set_flags_raw(account_id, item_id, flags, keywords).await?;
        if before.flags.follow_up_status() != flags.follow_up_status() {
            self.follow_up_changed(account_id, &before, flags).await?;
            return self.item(account_id, item_id).await;
        }
        Ok(item)
    }

    /// [`Store::set_flags`] without the follow-up properties.
    pub(crate) async fn set_flags_raw(
        &self,
        account_id: i64,
        item_id: i64,
        flags: Flags,
        keywords: Option<&[String]>,
    ) -> Result<Item> {
        if self.hold(account_id).await?.any() {
            let item = self.item(account_id, item_id).await?;
            let untracked = (flags.0 ^ item.flags.0) & !Flags::SEEN.0 != 0 || keywords.is_some_and(|k| k != item.keywords);
            // Refuses the change inside Recoverable Items; flags and categories make no version.
            self.hold_change(&item, &crate::versions::Proposed { untracked, ..Default::default() }).await?;
        }
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        let kw = keywords.map(serde_json::to_string).transpose()?;
        let n = sqlx::query(
            "UPDATE item SET flags = ?, keywords = COALESCE(?, keywords), modseq = ? WHERE account_id = ? AND id = ?",
        )
        .bind(flags.0)
        .bind(kw)
        .bind(modseq)
        .bind(account_id)
        .bind(item_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        events::item_event(&mut tx, events::MODIFIED, item_id, None).await?;
        tx.commit().await?;
        let item = self.item(account_id, item_id).await?;
        self.notify(account_id, Some(item.folder_id), modseq);
        Ok(item)
    }

    /// Drops pending receipt bits of `flags` and nothing else: the message keeps its modseq (no change number, change
    /// key or sync change), and watchers are told it was modified.
    pub async fn clear_receipt_flags(&self, account_id: i64, item_id: i64, flags: Flags) -> Result<()> {
        let bits = flags.0 & (Flags::READ_RECEIPT_PENDING.0 | Flags::NOT_READ_RECEIPT_PENDING.0);
        let mut tx = self.begin_write().await?;
        let n = sqlx::query("UPDATE item SET flags = flags & ~?1 WHERE account_id = ?2 AND id = ?3 AND flags & ?1 <> 0")
            .bind(bits)
            .bind(account_id)
            .bind(item_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if n == 0 {
            return Ok(());
        }
        events::item_event(&mut tx, events::MODIFIED, item_id, None).await?;
        tx.commit().await?;
        // No folder: nothing of any folder changed, only the event is to be read.
        let modseq = self.modseq(account_id).await?;
        self.notify(account_id, None, modseq);
        Ok(())
    }

    /// [`Store::set_flags`] (keywords unchanged) for many items of the mailbox in one transaction: every item gets its own
    /// modseq like a single call gives it, and the folders are told once. An id that does not exist is skipped; the number
    /// of items changed is returned. An item whose follow-up state changes also gets the detail properties of
    /// `followup.rs` (as `set_flags` writes them), after the commit.
    pub async fn set_flags_many(&self, account_id: i64, updates: &[(i64, Flags)]) -> Result<usize> {
        if updates.is_empty() {
            return Ok(0);
        }
        // Nothing but the read state of an item in Recoverable Items of a held mailbox can change.
        if self.hold(account_id).await?.any() {
            for (item_id, flags) in updates {
                let Ok(item) = self.item(account_id, *item_id).await else { continue };
                let untracked = (flags.normalized().0 ^ item.flags.0) & !Flags::SEEN.0 != 0;
                self.hold_change(&item, &crate::versions::Proposed { untracked, ..Default::default() }).await?;
            }
        }
        let mut tx = self.begin_write().await?;
        let mut folders: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
        let (mut changed, mut last) = (0, 0);
        let mut follow_up: Vec<(i64, Flags)> = vec![];
        for (item_id, flags) in updates {
            let flags = &flags.normalized();
            let old: Option<i64> = sqlx::query_scalar("SELECT flags FROM item WHERE account_id = ? AND id = ?")
                .bind(account_id)
                .bind(item_id)
                .fetch_optional(&mut *tx)
                .await?;
            if old.is_some_and(|o| Flags(o).follow_up_status() != flags.follow_up_status()) {
                follow_up.push((*item_id, *flags));
            }
            let modseq = next_modseq(&mut tx, account_id).await?;
            let folder: Option<i64> = sqlx::query_scalar("UPDATE item SET flags = ?, modseq = ? WHERE account_id = ? AND id = ? RETURNING folder_id")
                .bind(flags.0)
                .bind(modseq)
                .bind(account_id)
                .bind(item_id)
                .fetch_optional(&mut *tx)
                .await?;
            if let Some(f) = folder {
                events::item_event(&mut tx, events::MODIFIED, *item_id, None).await?;
                folders.insert(f);
                changed += 1;
                last = modseq;
            }
        }
        tx.commit().await?;
        for f in folders {
            self.notify(account_id, Some(f), last);
        }
        for (id, flags) in follow_up {
            // The properties depend only on the draft bit, subject and receive time, which the update kept.
            if let Ok(item) = self.item(account_id, id).await {
                self.follow_up_changed(account_id, &item, flags).await?;
            }
        }
        Ok(changed)
    }

    /// Replaces the JSON properties (and subject) of a non-MIME item.
    pub async fn update_props(
        &self,
        account_id: i64,
        item_id: i64,
        subject: &str,
        props: &serde_json::Value,
    ) -> Result<Item> {
        self.update_props_with_conv_index(account_id, item_id, subject, props, None)
            .await
    }

    /// `update_props` that also sets `item.conv_index` (PidTagConversationIndex) when given; `None` keeps it.
    /// Exchange stores one property for the conversation index and a contact's `PersonId`
    /// (`PersonIdProperty`), so the two must not differ.
    pub async fn update_props_with_conv_index(
        &self,
        account_id: i64,
        item_id: i64,
        subject: &str,
        props: &serde_json::Value,
        conv_index: Option<&[u8]>,
    ) -> Result<Item> {
        let current = self.item(account_id, item_id).await?;
        let size = if current.blob.is_none() { props.to_string().len() as u64 } else { current.size.max(0) as u64 };
        self.check_public_item_size(current.folder_id, &current.item_class, size).await?;
        let change = crate::versions::Proposed { subject: Some(subject), props: Some(props), ..Default::default() };
        let version = self.hold_change(&current, &change).await?;
        let before = current.clone();
        let logged = match Ok::<_, Error>(current) {
            Ok(item) if item.props != *props || item.subject != subject => self
                .calendar_log_plan(&item, Trigger::Update, Some(props))
                .await?
                .map(|p| (item, p)),
            _ => None,
        };
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        if let Some((item, plan)) = &logged {
            Self::calendar_log_before_tx(&mut tx, item, plan, modseq).await?;
        }
        if let Some(v) = version {
            Self::save_version_tx(&mut tx, &before, v, modseq).await?;
        }
        let n = sqlx::query(
            "UPDATE item SET subject = ?, props = ?, modseq = ?, conv_index = COALESCE(?, conv_index), \
             msg_size = CASE WHEN blob IS NULL THEN ? ELSE msg_size END WHERE account_id = ? AND id = ?",
        )
        .bind(subject)
        .bind(props.to_string())
        .bind(modseq)
        .bind(conv_index)
        .bind(crate::msgsize::props_base(subject, props))
        .bind(account_id)
        .bind(item_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        events::item_event(&mut tx, events::MODIFIED, item_id, None).await?;
        tx.commit().await?;
        let item = self.item(account_id, item_id).await?;
        self.notify(account_id, Some(item.folder_id), modseq);
        Ok(item)
    }

    /// Moves an item to another folder. It keeps its id but gets a new UID; the source folder gets a tombstone.
    /// The mailbox size does not change, so no mailbox quota is checked.
    pub async fn move_item(&self, account_id: i64, item_id: i64, dest_folder: i64) -> Result<Item> {
        let item = self.item(account_id, item_id).await?;
        self.folder(account_id, dest_folder).await?;
        if item.folder_id == dest_folder {
            return Ok(item);
        }
        let into_deleted =
            self.folder(account_id, dest_folder).await?.role.0 == Some(FolderRole::DeletedItems);
        let plan = self
            .calendar_log_plan(
                &item,
                if into_deleted {
                    Trigger::MoveToDeletedItems
                } else {
                    Trigger::Move
                },
                None,
            )
            .await?;
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        if let Some(plan) = &plan {
            Self::calendar_log_before_tx(&mut tx, &item, plan, modseq).await?;
        }
        let uid = take_uid(&mut tx, dest_folder).await?;
        add_tombstone(&mut tx, &item, modseq).await?;
        track_last_active_parent_tx(&mut tx, &item, dest_folder).await?;
        sqlx::query("UPDATE item SET folder_id = ?1, uid = ?2, modseq = ?3, created_modseq = ?3 WHERE id = ?4")
            .bind(dest_folder)
            .bind(uid)
            .bind(modseq)
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
        events::item_event(&mut tx, events::MOVED, item_id, Some((item_id, item.created_modseq, item.folder_id))).await?;
        tx.commit().await?;
        self.notify(account_id, Some(item.folder_id), modseq);
        self.notify(account_id, Some(dest_folder), modseq);
        self.item(account_id, item_id).await
    }

    /// Copies an item into a folder as a new item (sharing the MIME blob).
    ///
    /// A copy adds a message to the mailbox, so the mailbox quota applies. A move does not grow
    /// the message (`TopMessage.Move` only changes the folder) and therefore checks no mailbox quota - see
    /// [`Store::move_item`].
    pub async fn copy_item(&self, account_id: i64, item_id: i64, dest_folder: i64) -> Result<Item> {
        let source = self.item(account_id, item_id).await?;
        self.folder(account_id, dest_folder).await?;
        // The check is on the size the mailbox has now, never on the size plus the copy (`Quota.Check`: `valueSize >
        // limit`), so the copy that takes the mailbox over the limit is accepted and the next one refused.
        self.check_storage_shutoff(account_id).await?;
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        let id = duplicate_tx(&mut tx, item_id, dest_folder, modseq).await?;
        events::item_event(&mut tx, events::COPIED, id, Some((source.id, source.created_modseq, source.folder_id))).await?;
        tx.commit().await?;
        self.notify(account_id, Some(dest_folder), modseq);
        self.item(account_id, id).await
    }

    /// Deletes an item the way Exchange's store does for a hard delete (`DeleteMessages`, EWS `HardDelete`/`SoftDelete`,
    /// IMAP EXPUNGE, POP DELE, ActiveSync Delete): the item leaves its folder (with a tombstone) and goes to
    /// Recoverable Items\Deletions, where it stays for `RetainDeletedItemsFor` (see [`Store::purge_expired`]).
    /// An item that is already in Recoverable Items, and folder-associated items, are destroyed. Moving to Deleted
    /// Items is the caller's choice. Fails with [`Error::QuotaExceeded`] when Recoverable Items is over its quota.
    pub async fn delete_item(&self, account_id: i64, item_id: i64) -> Result<()> {
        let item = self.item(account_id, item_id).await?;
        if item.flags.contains(Flags::ASSOCIATED) || self.is_dumpster_folder(item.folder_id).await?
        {
            return self.purge_item(account_id, item_id).await;
        }
        self.soft_delete_item(account_id, item_id).await
    }

    /// Moves an item to Recoverable Items\Deletions, folder-associated or not. [`Store::delete_item`] destroys an
    /// associated item instead; a user configuration delete keeps it here.
    pub async fn soft_delete_item(&self, account_id: i64, item_id: i64) -> Result<()> {
        let item = self.item(account_id, item_id).await?;
        let Some(deletions) = self.special_folder_opt(account_id, "rdeletions").await? else {
            return self.purge_item(account_id, item_id).await;
        };
        let limit = self.effective_quotas(account_id).await?.recoverable_items;
        if let Some(max) = limit.0
            && self.usage(account_id).await?.deleted_size + item.size.max(0) as u64 > max
        {
            return Err(Error::QuotaExceeded(crate::QuotaKind::RecoverableItems));
        }
        let plan = self
            .calendar_log_plan(&item, Trigger::HardDelete, None)
            .await?;
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        if let Some(plan) = &plan {
            Self::calendar_log_before_tx(&mut tx, &item, plan, modseq).await?;
        }
        soft_delete_tx(&mut tx, &item, deletions.id, modseq).await?;
        events::item_event(&mut tx, events::MOVED, item.id, Some((item.id, item.created_modseq, item.folder_id))).await?;
        if let Some(plan) = &plan {
            Self::calendar_log_after_tx(&mut tx, &item, plan, modseq).await?;
        }
        tx.commit().await?;
        self.notify(account_id, Some(item.folder_id), modseq);
        Ok(())
    }

    /// Hard-deletes an item: it leaves its folder (with a tombstone) and is destroyed, bypassing Recoverable Items\Deletions.
    /// Under a hold (litigation hold or Single Item Recovery) a message is kept in Recoverable Items\Purges instead, and
    /// one that is there already can't be deleted ([`Error::Held`]). Every protocol's permanent delete, the retention
    /// assistant and the removal of a sent message without a copy come here, folder-associated items too.
    pub async fn purge_item(&self, account_id: i64, item_id: i64) -> Result<()> {
        let item = self.item(account_id, item_id).await?;
        if self.hold(account_id).await?.any() {
            return self.keep_in_purges(&item).await;
        }
        self.destroy_item(account_id, item_id).await
    }

    /// Removes an item for good, hold or no hold: only for the source of a move whose copy lives on in the same user's
    /// mailboxes (the move to the archive). A delete a user or an assistant asks for is [`Store::purge_item`].
    // A move within one owner's mailboxes is not captured.
    pub async fn destroy_item(&self, account_id: i64, item_id: i64) -> Result<()> {
        let item = self.item(account_id, item_id).await?;
        let plan = self
            .calendar_log_plan(&item, Trigger::HardDelete, None)
            .await?;
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        if let Some(plan) = &plan {
            Self::calendar_log_before_tx(&mut tx, &item, plan, modseq).await?;
        }
        add_tombstone(&mut tx, &item, modseq).await?;
        orphan_candidates(&mut tx, "id", item_id).await?;
        events::item_event(&mut tx, events::DELETED, item_id, None).await?;
        sqlx::query("DELETE FROM item WHERE id = ?")
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.notify(account_id, Some(item.folder_id), modseq);
        Ok(())
    }

    /// Items added/changed in, or removed from, a folder after `since`.
    pub async fn changes(&self, account_id: i64, folder_id: i64, since: i64) -> Result<Changes> {
        self.folder(account_id, folder_id).await?;
        // A deferred (read) transaction: one WAL snapshot for items, tombstones and the modseq, no writer lock.
        // Placeholders are numbered: mixing `?` and `?1` mis-binds in sqlx and returned every tombstone.
        let mut tx = self.pool.begin().await?;
        let changed = sqlx::query_as(concat!(
            "SELECT ",
            item_columns!(),
            " FROM item WHERE folder_id = ?1 AND modseq > ?2 AND (flags & 64) = 0 ORDER BY modseq"
        ))
        .bind(folder_id)
        .bind(since)
        .fetch_all(&mut *tx)
        .await?;
        let removed: Vec<Tombstone> = sqlx::query_as(
            "SELECT item_id, folder_id, uid, modseq, received_at, created_modseq FROM tombstone WHERE folder_id = ?1 AND modseq > ?2 AND associated = 0 \
             AND NOT EXISTS (SELECT 1 FROM item WHERE id = tombstone.item_id AND folder_id = ?1) ORDER BY modseq",
        )
        .bind(folder_id)
        .bind(since)
        .fetch_all(&mut *tx)
        .await?;
        let modseq: i64 = sqlx::query_scalar("SELECT modseq FROM account WHERE id = ?1")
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

    // ------------------------------------------------------------------ counts, lookups, content

    /// Item count, unread count and total size of a folder.
    pub async fn folder_counts(&self, account_id: i64, folder_id: i64) -> Result<FolderCounts> {
        let (total, unread, size): (i64, i64, i64) = sqlx::query_as(
            "SELECT COUNT(*), COALESCE(SUM((flags & 1) = 0), 0), COALESCE(SUM(size), 0) FROM item \
             WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0",
        )
        .bind(account_id)
        .bind(folder_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(FolderCounts {
            total,
            unread,
            size,
        })
    }

    /// Items of the mailbox with this Message-ID (without angle brackets), any folder.
    pub async fn items_by_message_id(
        &self,
        account_id: i64,
        message_id: &str,
    ) -> Result<Vec<Item>> {
        let id = message_id
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>');
        Ok(sqlx::query_as(concat!("SELECT ", item_columns!(), " FROM item WHERE account_id = ? AND message_id = ? AND (flags & 64) = 0 AND folder_id NOT IN (SELECT id FROM dumpster_folder) ORDER BY id"))
            .bind(account_id)
            .bind(id)
            .fetch_all(&self.pool)
            .await?)
    }

    /// Whether anything in the folder changed after `since` (cheap check for Ping / IDLE style waits).
    pub async fn has_changes(&self, account_id: i64, folder_id: i64, since: i64) -> Result<bool> {
        let n: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM item WHERE account_id = ?1 AND folder_id = ?2 AND modseq > ?3 AND (flags & 64) = 0) \
             OR EXISTS(SELECT 1 FROM tombstone WHERE folder_id = ?2 AND modseq > ?3 AND associated = 0)",
        )
        .bind(account_id)
        .bind(folder_id)
        .bind(since)
        .fetch_one(&self.pool)
        .await?;
        Ok(n != 0)
    }

    /// Replaces the MIME content of a message in place (edited draft, attachment added or removed).
    /// The item keeps its id and folder; summary columns are re-derived from the new content.
    // IMAP treats message content as immutable per UID; we keep the UID like a flag change. TODO(live):
    // check whether Exchange IMAP hands out a new UID after an EWS content edit.
    pub async fn replace_message_content(
        &self,
        account_id: i64,
        item_id: i64,
        raw: &[u8],
    ) -> Result<Item> {
        let item = self.item(account_id, item_id).await?;
        if item.blob.is_none() {
            return Err(Error::Invalid("item has no MIME content".into()));
        }
        self.check_public_item_size(item.folder_id, &item.item_class, raw.len() as u64).await?;
        let summary = Summary::parse(raw);
        let hash = self.blobs.put(raw).await?;
        let index = self.index_text(&summary.subject, &summary.from, &summary.to, Some(raw));
        let conv_index = crate::conversation::index(summary.thread_index.as_deref(), Utc::now());
        let msg_size = crate::msgsize::mime_base(raw, &item.item_class);
        let version = self.hold_change(&item, &crate::versions::Proposed { raw: Some(raw), ..Default::default() }).await?;
        let plan = self.calendar_log_plan(&item, Trigger::Update, None).await?;
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        if let Some(plan) = &plan {
            Self::calendar_log_before_tx(&mut tx, &item, plan, modseq).await?;
        }
        if let Some(v) = version {
            Self::save_version_tx(&mut tx, &item, v, modseq).await?;
        }
        orphan_candidates(&mut tx, "id", item_id).await?;
        sqlx::query(
            "UPDATE item SET subject = ?, from_addr = ?, to_addrs = ?, message_id = ?, sent_at = ?, size = ?, \
             blob = ?, modseq = ?, conv_id = ?, conv_index = ?, msg_size = ? WHERE id = ?",
        )
        .bind(&summary.subject)
        .bind(&summary.from)
        .bind(&summary.to)
        .bind(&summary.message_id)
        .bind(summary.date)
        .bind(raw.len() as i64)
        .bind(&hash)
        .bind(modseq)
        .bind(crate::conversation::id(&summary.subject).to_vec())
        .bind(&conv_index)
        .bind(msg_size)
        .bind(item_id)
        .execute(&mut *tx)
        .await?;
        if let Some(t) = &index {
            Self::index_put(&mut tx, item_id, t).await?;
        }
        events::item_event(&mut tx, events::MODIFIED, item_id, None).await?;
        tx.commit().await?;
        self.notify(account_id, Some(item.folder_id), modseq);
        self.item(account_id, item_id).await
    }

    /// Marks a folder hidden or visible to clients.
    pub async fn set_folder_hidden(
        &self,
        account_id: i64,
        folder_id: i64,
        hidden: bool,
    ) -> Result<()> {
        let was_hidden = self.folder(account_id, folder_id).await?.hidden;
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        sqlx::query("UPDATE folder SET hidden = ?, modseq = ? WHERE id = ?")
            .bind(hidden)
            .bind(modseq)
            .bind(folder_id)
            .execute(&mut *tx)
            .await?;
        events::folder_changed(&mut tx, folder_id, was_hidden).await?;
        tx.commit().await?;
        self.notify(account_id, None, modseq);
        Ok(())
    }

    // ------------------------------------------------------------------ per-account settings

    /// A per-account setting (JSON), shared by every protocol. Keys: `oof`, `imap.subscriptions`, ...
    pub async fn get_config(
        &self,
        account_id: i64,
        key: &str,
    ) -> Result<Option<serde_json::Value>> {
        let v: Option<String> =
            sqlx::query_scalar("SELECT value FROM account_config WHERE account_id = ? AND key = ?")
                .bind(account_id)
                .bind(key)
                .fetch_optional(&self.pool)
                .await?;
        Ok(v.map(|v| serde_json::from_str(&v)).transpose()?)
    }

    /// The accounts that hold the setting `key`, each with the modseq of its last write (a watcher compares it with what it
    /// saw last: the write may come from another process, such as the admin CLI).
    pub async fn config_modseqs(&self, key: &str) -> Result<Vec<(i64, i64)>> {
        Ok(sqlx::query_as("SELECT account_id, modseq FROM account_config WHERE key = ?")
            .bind(key)
            .fetch_all(&self.pool)
            .await?)
    }

    /// Sets (or with `None`, removes) a per-account setting.
    pub async fn set_config(
        &self,
        account_id: i64,
        key: &str,
        value: Option<&serde_json::Value>,
    ) -> Result<()> {
        let mut tx = self.begin_write().await?;
        write_config_tx(&mut tx, account_id, key, value).await?;
        tx.commit().await?;
        Ok(())
    }

    // ------------------------------------------------------------------ message file garbage collection

    /// Deletes message files no item references any more. A file is only deleted when it became a
    /// candidate (its item was deleted or its content replaced) and it has not been written or stored
    /// again for `grace`, so a concurrent store of the same content is never lost. Run periodically.
    pub async fn collect_garbage(&self, grace: std::time::Duration) -> Result<GcStats> {
        let now = std::time::SystemTime::now();
        let cutoff = now - grace;
        let cutoff_secs = cutoff
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let mut stats = GcStats::default();
        loop {
            let batch: Vec<String> = sqlx::query_scalar(
                "SELECT hash FROM blob_orphan WHERE at <= ? ORDER BY at LIMIT 500",
            )
            .bind(cutoff_secs)
            .fetch_all(&self.pool)
            .await?;
            if batch.is_empty() {
                break;
            }
            for hash in &batch {
                stats.examined += 1;
                let referenced: bool =
                    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM item WHERE blob = ?)")
                        .bind(hash)
                        .fetch_one(&self.pool)
                        .await?;
                let done = if referenced {
                    true
                } else if self.blobs.remove_if_older(hash, cutoff).await? {
                    stats.deleted += 1;
                    true
                } else {
                    false
                };
                if done {
                    sqlx::query("DELETE FROM blob_orphan WHERE hash = ?")
                        .bind(hash)
                        .execute(self.writer())
                        .await?;
                } else {
                    // Stored again recently: look at it again in a later run.
                    let now_secs = now
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    sqlx::query("UPDATE blob_orphan SET at = ? WHERE hash = ?")
                        .bind(now_secs)
                        .bind(hash)
                        .execute(self.writer())
                        .await?;
                }
            }
        }
        Ok(stats)
    }

    /// Current mailbox modseq (the high-water mark of all changes).
    pub async fn modseq(&self, account_id: i64) -> Result<i64> {
        Ok(self.account(account_id).await?.modseq)
    }
}

pub(crate) async fn insert_folder(
    tx: &mut sqlx::SqliteConnection,
    account_id: i64,
    parent_id: Option<i64>,
    name: &str,
    class: &str,
    role: Option<FolderRole>,
) -> Result<i64> {
    let modseq = next_modseq(tx, account_id).await?;
    // UIDVALIDITY must change if a folder is recreated with the same name; seconds since epoch plus the
    // modseq makes it unique per mailbox.
    let uid_validity = (Utc::now().timestamp() & 0x3fff_ffff) + modseq;
    Ok(sqlx::query_scalar(
        "INSERT INTO folder (account_id, parent_id, display_name, folder_class, role, uid_validity, modseq) \
         VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(account_id)
    .bind(parent_id)
    .bind(name)
    .bind(class)
    .bind(role.map(FolderRole::as_str))
    .bind(uid_validity)
    .bind(modseq)
    .fetch_one(&mut *tx)
    .await?)
}

/// Inserts a folder row with an explicit `special` key and modseq (no change number is taken).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_folder_raw(
    tx: &mut sqlx::SqliteConnection,
    account_id: i64,
    parent_id: Option<i64>,
    name: &str,
    class: &str,
    role: Option<FolderRole>,
    special: Option<&str>,
    modseq: i64,
) -> Result<i64> {
    let uid_validity = (Utc::now().timestamp() & 0x3fff_ffff) + modseq;
    Ok(sqlx::query_scalar(
        "INSERT INTO folder (account_id, parent_id, display_name, folder_class, role, uid_validity, modseq, hidden, special) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(account_id)
    .bind(parent_id)
    .bind(name)
    .bind(class)
    .bind(role.map(FolderRole::as_str))
    .bind(uid_validity)
    .bind(modseq)
    .bind(special.is_some())
    .bind(special)
    .fetch_one(&mut *tx)
    .await?)
}

pub(crate) async fn next_modseq(tx: &mut sqlx::SqliteConnection, account_id: i64) -> Result<i64> {
    sqlx::query_scalar("UPDATE account_all SET modseq = modseq + 1 WHERE id = ? RETURNING modseq")
        .bind(account_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)
}

pub(crate) async fn current_modseq(
    tx: &mut sqlx::SqliteConnection,
    account_id: i64,
) -> Result<i64> {
    sqlx::query_scalar("SELECT modseq FROM account WHERE id = ?")
        .bind(account_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)
}

pub(crate) async fn take_uid(tx: &mut sqlx::SqliteConnection, folder_id: i64) -> Result<i64> {
    let next: i64 = sqlx::query_scalar(
        "UPDATE folder SET uid_next = uid_next + 1 WHERE id = ? RETURNING uid_next",
    )
    .bind(folder_id)
    .fetch_one(&mut *tx)
    .await?;
    Ok(next - 1)
}

/// Moves `item` into the Deletions folder inside `tx`: tombstone in the old folder, new UID, a `item_dumpster` row.
/// A new item in `folder` with everything of `item_id` (the MIME blob is shared).
pub(crate) async fn duplicate_tx(tx: &mut sqlx::SqliteConnection, item_id: i64, folder: i64, modseq: i64) -> Result<i64> {
        let uid = take_uid(tx, folder).await?;
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO item (account_id, folder_id, uid, item_class, subject, from_addr, to_addrs, message_id, \
             sent_at, received_at, size, flags, keywords, blob, props, modseq, created_modseq, conv_id, conv_index, msg_size) \
             SELECT account_id, ?1, ?2, item_class, subject, from_addr, to_addrs, message_id, sent_at, received_at, \
             size, flags, keywords, blob, props, ?3, ?3, conv_id, conv_index, msg_size FROM item WHERE id = ?4 RETURNING id",
        )
        .bind(folder)
        .bind(uid)
        .bind(modseq)
        .bind(item_id)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO item_prop (item_id, tag, value) SELECT ?, tag, value FROM item_prop WHERE item_id = ?")
            .bind(id)
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
    Ok(id)
}

pub(crate) async fn soft_delete_tx(
    tx: &mut sqlx::SqliteConnection,
    item: &Item,
    deletions: i64,
    modseq: i64,
) -> Result<()> {
    let uid = take_uid(tx, deletions).await?;
    add_tombstone(tx, item, modseq).await?;
    track_last_active_parent_tx(tx, item, deletions).await?;
    // The \Deleted mark was only the client's request to expunge; the dumpster keeps the message as it was.
    sqlx::query("UPDATE item SET folder_id = ?1, uid = ?2, modseq = ?3, created_modseq = ?3, flags = flags & ~8 WHERE id = ?4")
        .bind(deletions)
        .bind(uid)
        .bind(modseq)
        .bind(item.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT OR REPLACE INTO item_dumpster (item_id, account_id, orig_folder_id, deleted_at) VALUES (?, ?, ?, ?)")
        .bind(item.id)
        .bind(item.account_id)
        .bind(item.folder_id)
        .bind(Utc::now().timestamp())
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// `PidTagLastActiveParentEntryId`: the folder a message was in before it went to Deleted Items or the dumpster.
/// Into the dumpster: from Deleted Items the property stays (Exchange sets `WasParentDeletedItems`), from
/// another non-dumpster folder it records that folder; into Deleted Items: recorded unless the source is in the
/// dumpster; into any other folder: cleared. The value is the source folder's 22-byte long-term id (replica GUID and
/// 6-byte GLOBCNT, as `ex-rules` `MailboxIdentity::long_term_id`), kept in the item's MAPI property overlay.
/// A copy does not go through `Move`: it keeps the source's property as it is.
async fn track_last_active_parent_tx(
    tx: &mut sqlx::SqliteConnection,
    item: &Item,
    dest_folder: i64,
) -> Result<()> {
    const TAG: u32 = 0x348A_0102;
    async fn dumpster(tx: &mut sqlx::SqliteConnection, id: i64) -> Result<bool> {
        Ok(
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM dumpster_folder WHERE id = ?)")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?,
        )
    }
    async fn role(tx: &mut sqlx::SqliteConnection, id: i64) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT role FROM folder WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .flatten())
    }
    let into_deleted =
        role(tx, dest_folder).await?.as_deref() == Some(FolderRole::DeletedItems.as_str());
    let record = if dumpster(tx, dest_folder).await? {
        role(tx, item.folder_id).await?.as_deref() != Some(FolderRole::DeletedItems.as_str())
            && !dumpster(tx, item.folder_id).await?
    } else if into_deleted {
        !dumpster(tx, item.folder_id).await?
    } else {
        crate::mapi::set_overlay_tx(tx, crate::mapi::Table::Item, item.id, &[], &[0x348A]).await?;
        return Ok(());
    };
    if record {
        use ex_rules::{
            ids::{MailboxIdentity, fid_for_folder_row},
            props::{PropValue, Style},
            wire::Writer,
        };
        let (address, name): (String, String) =
            sqlx::query_as("SELECT primary_address, display_name FROM account WHERE id = ?")
                .bind(item.account_id)
                .fetch_one(&mut *tx)
                .await?;
        let me = MailboxIdentity::new(item.account_id, &address, &name, "");
        if let Some(lt) = me.long_term_id(fid_for_folder_row(item.folder_id)) {
            let mut entry = lt.guid.to_bytes_le().to_vec();
            entry.extend_from_slice(&lt.globcnt.to_be_bytes()[2..]);
            let mut w = Writer::new();
            PropValue::Binary(entry).write(&mut w, Style::Nspi);
            let blob = crate::PropBlob {
                tag: TAG,
                value: w.into_vec(),
            };
            crate::mapi::set_overlay_tx(tx, crate::mapi::Table::Item, item.id, &[blob], &[])
                .await?;
        }
    }
    Ok(())
}

pub(crate) async fn add_tombstone(
    tx: &mut sqlx::SqliteConnection,
    item: &Item,
    modseq: i64,
) -> Result<()> {
    sqlx::query("INSERT INTO tombstone (item_id, folder_id, uid, modseq, associated, received_at, created_modseq) VALUES (?, ?, ?, ?, ?, ?, ?)")
        .bind(item.id)
        .bind(item.folder_id)
        .bind(item.uid)
        .bind(modseq)
        .bind(item.flags.contains(Flags::ASSOCIATED))
        .bind(item.received_at)
        .bind(item.created_modseq)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// Summary columns extracted from a raw message.
pub(crate) struct Summary {
    pub(crate) subject: String,
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) message_id: Option<String>,
    pub(crate) date: Option<DateTime<Utc>>,
    /// The `Thread-Index` header: the message's conversation index (`InboundMimeHeadersParser`).
    pub(crate) thread_index: Option<String>,
}

impl Summary {
    pub(crate) fn parse(raw: &[u8]) -> Self {
        let Some(msg) = mail_parser::MessageParser::default().parse_headers(raw) else {
            return Self {
                subject: String::new(),
                from: String::new(),
                to: String::new(),
                message_id: None,
                date: None,
                thread_index: None,
            };
        };
        let addrs = |a: Option<mail_parser::AddressList>| {
            a.map(|a| {
                a.mailboxes()
                    .filter_map(|m| m.address())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
        };
        Self {
            // Without a `Subject` header Exchange takes the subject from `Thread-Topic`
            // (`InboundMimeHeadersParser.PromoteThreadTopic`: NormalizedSubject = Thread-Topic).
            subject: msg
                .subject()
                .map(str::to_owned)
                .or_else(|| {
                    msg.headers()
                        .get("Thread-Topic")
                        .and_then(|h| h.value().as_text().map(str::to_owned))
                })
                .unwrap_or_default(),
            from: addrs(msg.from()),
            to: addrs(msg.to()),
            message_id: msg.message_id().map(str::to_owned),
            date: msg
                .date()
                .and_then(|d| DateTime::from_timestamp(d.to_timestamp(), 0)),
            thread_index: msg
                .headers()
                .get("Thread-Index")
                .and_then(|h| std::str::from_utf8(h.raw_value()).ok())
                .map(str::to_owned),
        }
    }
}

/// Records the message files of the matching items as garbage-collection candidates.
pub(crate) async fn orphan_candidates(
    tx: &mut sqlx::SqliteConnection,
    column: &'static str,
    value: i64,
) -> Result<()> {
    let now = chrono::Utc::now().timestamp();
    let q = match column {
        "id" => {
            "INSERT OR REPLACE INTO blob_orphan (hash, at) SELECT blob, ?1 FROM item WHERE id = ?2 AND blob IS NOT NULL"
        }
        _ => {
            "INSERT OR REPLACE INTO blob_orphan (hash, at) SELECT blob, ?1 FROM item WHERE folder_id = ?2 AND blob IS NOT NULL"
        }
    };
    sqlx::query(q)
        .bind(now)
        .bind(value)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// Options for [`Store::open_with`].
#[derive(Debug, Clone, Default)]
pub struct StoreOptions {
    pub compression: crate::Compression,
    /// Whether committed mail survives a power loss (see [`Durability`]). Default: `Full`.
    pub durability: Durability,
    /// Do not start the background task that fills the full-text index (tests drive it with `index_pending`).
    pub no_background_index: bool,
    /// Do not run the periodic purge of expired Recoverable Items (items then stay until removed by hand).
    pub no_recoverable_items_purge: bool,
}

/// How hard the store works to make an acknowledged change survive a power loss.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Durability {
    /// SQLite `synchronous=FULL` (the write-ahead log is fsynced at every commit) and message files are
    /// fsynced, with their directories, before the row that references them commits.
    #[default]
    Full,
    /// SQLite `synchronous=NORMAL` and no fsync of message files: faster, but the last transactions can be
    /// lost in a power loss.
    Normal,
}

/// Result of [`Store::collect_garbage`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GcStats {
    pub examined: u64,
    pub deleted: u64,
}

/// The write of [`Store::set_config`] inside the caller's write transaction.
pub(crate) async fn write_config_tx(
    tx: &mut sqlx::SqliteConnection,
    account_id: i64,
    key: &str,
    value: Option<&serde_json::Value>,
) -> Result<()> {
    let modseq = next_modseq(tx, account_id).await?;
    match value {
        Some(v) => {
            sqlx::query(
                "INSERT INTO account_config (account_id, key, value, modseq) VALUES (?, ?, ?, ?) \
                 ON CONFLICT (account_id, key) DO UPDATE SET value = excluded.value, modseq = excluded.modseq",
            )
            .bind(account_id)
            .bind(key)
            .bind(v.to_string())
            .bind(modseq)
            .execute(&mut *tx)
            .await?;
        }
        None => {
            sqlx::query("DELETE FROM account_config WHERE account_id = ? AND key = ?")
                .bind(account_id)
                .bind(key)
                .execute(&mut *tx)
                .await?;
        }
    }
    Ok(())
}

/// How long a writer waits for its turn among the writers of this process.
const WRITE_QUEUE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
