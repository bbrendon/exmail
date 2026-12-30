//! Per-device ActiveSync state, kept in `<data_dir>/eas/eas.db` (separate from the shared mail store).
//!
//! * `device`: policy keys, hierarchy sync key (current + previous, with the store modseq each maps to),
//!   device information, saved Ping parameters.
//! * `folder_map`: store folder id <-> the short decimal id the device sees, plus what was sent.
//! * `collection`: per-folder sync key (current + previous) and the modseq it maps to.
//! * `item_map`: store item id <-> the per-collection counter of the ServerId `<collectionId>:<n>`, and
//!   when the client learned of / lost the item (as sync keys, so a replayed key re-sends the same batch).

use chrono::{DateTime, Utc};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

pub type Result<T, E = sqlx::Error> = std::result::Result<T, E>;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS device (
    account_id   INTEGER NOT NULL,
    device_id    TEXT NOT NULL COLLATE NOCASE,
    device_type  TEXT NOT NULL DEFAULT '',
    user_agent   TEXT,
    model TEXT, imei TEXT, friendly_name TEXT, os TEXT, os_language TEXT, phone_number TEXT,
    mobile_operator TEXT, outbound_sms INTEGER,
    policy_key_waiting INTEGER NOT NULL DEFAULT 0,
    policy_key         INTEGER NOT NULL DEFAULT 0,
    policy_key_needed  INTEGER NOT NULL DEFAULT 0,
    hier_key        INTEGER NOT NULL DEFAULT 0,
    hier_modseq     INTEGER NOT NULL DEFAULT 0,
    hier_prev_key   INTEGER,
    hier_prev_modseq INTEGER,
    folder_counter  INTEGER NOT NULL DEFAULT 0,
    ping_hbi        INTEGER,
    ping_folders    TEXT,
    last_sync_request BLOB,
    first_seen TEXT NOT NULL,
    last_seen  TEXT NOT NULL,
    PRIMARY KEY (account_id, device_id)
);
CREATE TABLE IF NOT EXISTS folder_map (
    account_id INTEGER NOT NULL,
    device_id  TEXT NOT NULL COLLATE NOCASE,
    short_id   TEXT NOT NULL,
    folder_id  INTEGER NOT NULL,
    known_at   INTEGER,
    gone_at    INTEGER,
    own_modseq INTEGER,
    PRIMARY KEY (account_id, device_id, short_id),
    UNIQUE (account_id, device_id, folder_id)
);
CREATE TABLE IF NOT EXISTS collection (
    account_id INTEGER NOT NULL,
    device_id  TEXT NOT NULL COLLATE NOCASE,
    short_id   TEXT NOT NULL,
    sync_key   INTEGER NOT NULL DEFAULT 0,
    modseq     INTEGER NOT NULL DEFAULT 0,
    prev_key   INTEGER,
    prev_modseq INTEGER,
    next_n     INTEGER NOT NULL DEFAULT 1,
    options    TEXT,
    -- First (or filter-change) sync: deliver the mailbox by delivery time newest first; the snapshot is the mailbox
    -- modseq the walk was taken on, so items arriving meanwhile wait for the ordinary sync that follows.
    fts_snapshot INTEGER,
    -- Delivery time of the last operation sent in the batch being walked (the page cursor), NULL when the batch is
    -- complete and `modseq` is the watermark of the last complete batch.
    page_until TEXT,
    -- Modseq snapshot of the batch being walked (taken when its first page is built); items arriving after it are
    -- delivered by the next sync, so a long page walk cannot skip them.
    page_snapshot INTEGER,
    prev_fts_snapshot INTEGER,
    prev_page_until TEXT,
    prev_page_snapshot INTEGER,
    -- A sync key the client presented that is neither the current nor the previous one. Exchange records it as the
    -- recovery key and accepts it on the following request, recovering to the previous state
    -- (SyncCommand: SyncState[CustomStateDatumType.RecoverySyncKey] = SyncKey; SyncCollection.VerifySyncKey "R").
    recovery_key INTEGER,
    PRIMARY KEY (account_id, device_id, short_id)
);
CREATE TABLE IF NOT EXISTS item_map (
    account_id INTEGER NOT NULL,
    device_id  TEXT NOT NULL COLLATE NOCASE,
    short_id   TEXT NOT NULL,
    item_id    INTEGER NOT NULL,
    n          INTEGER NOT NULL,
    known_at   INTEGER,
    gone_at    INTEGER,
    own_modseq INTEGER,
    client_id  TEXT,
    PRIMARY KEY (account_id, device_id, short_id, item_id),
    UNIQUE (account_id, device_id, short_id, n)
);
CREATE INDEX IF NOT EXISTS item_map_client ON item_map(account_id, device_id, short_id, client_id);
-- A change counter per mailbox for what another process can do to a waiting request (a wipe ordered, a partnership
-- removed from the shell): the server polls it, like the directory generation in the mail store.
-- The mailbox log of a device (Exchange: MailboxLogger, one entry per request while `ActiveSyncDebugLogging` is on).
CREATE TABLE IF NOT EXISTS mailbox_log (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id INTEGER NOT NULL,
    device_id  TEXT NOT NULL COLLATE NOCASE,
    entry      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS mailbox_log_device ON mailbox_log (account_id, device_id, id);
CREATE TABLE IF NOT EXISTS wake (
    account_id INTEGER PRIMARY KEY,
    gen        INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sent_mail (
    account_id INTEGER NOT NULL,
    device_id  TEXT NOT NULL COLLATE NOCASE,
    client_id  TEXT NOT NULL,
    at         TEXT NOT NULL,
    PRIMARY KEY (account_id, device_id, client_id)
);
"#;

/// Handle on the EAS state database; cheap to clone.
#[derive(Clone)]
pub struct EasDb {
    pub(crate) pool: SqlitePool,
    locks: Arc<Mutex<LockMap>>,
    hanging: Arc<Mutex<HangMap>>,
    /// In-process wake-ups (the account id); another process is noticed by the `wake` counter instead.
    wake_tx: tokio::sync::broadcast::Sender<i64>,
}

type LockMap = HashMap<(i64, String), Arc<tokio::sync::Mutex<()>>>;
type HangMap = HashMap<(i64, String, &'static str), Arc<tokio::sync::Notify>>;

/// The hanging request (Ping, or Sync with Wait or HeartbeatInterval) a device has open for one command type. A newer
/// one of the same type takes its place and wakes it, so it answers at once; dropping the slot frees the place.
pub struct HangSlot {
    map: Arc<Mutex<HangMap>>,
    key: (i64, String, &'static str),
    pub stolen: Arc<tokio::sync::Notify>,
}

impl Drop for HangSlot {
    fn drop(&mut self) {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if map.get(&self.key).is_some_and(|n| Arc::ptr_eq(n, &self.stolen)) {
            map.remove(&self.key);
        }
    }
}
type Registry = Mutex<HashMap<PathBuf, Arc<tokio::sync::OnceCell<EasDb>>>>;

impl EasDb {
    /// The database for a data directory, opened on first use and shared by all requests.
    pub async fn for_data_dir(data_dir: &Path) -> Result<EasDb> {
        static REG: OnceLock<Registry> = OnceLock::new();
        let cell = {
            let mut reg = REG.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
            reg.entry(data_dir.to_path_buf()).or_default().clone()
        };
        cell.get_or_try_init(|| EasDb::open(data_dir.join("eas"))).await.cloned()
    }

    pub async fn open(dir: PathBuf) -> Result<EasDb> {
        tokio::fs::create_dir_all(&dir).await.map_err(sqlx::Error::Io)?;
        let opts = SqliteConnectOptions::new()
            .filename(dir.join("eas.db"))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(std::time::Duration::from_secs(10));
        let pool = SqlitePoolOptions::new().max_connections(6).connect_with(opts).await?;
        sqlx::raw_sql(SCHEMA).execute(&pool).await?;
        // Columns added after the first release; an existing column is the expected "error".
        for sql in [
            "ALTER TABLE collection ADD COLUMN wire_key INTEGER",
            "ALTER TABLE collection ADD COLUMN prev_wire_key INTEGER",
            "ALTER TABLE device ADD COLUMN policy_key_needed INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE folder_map ADD COLUMN sig TEXT",
            "ALTER TABLE folder_map ADD COLUMN prev_sig TEXT",
            "ALTER TABLE folder_map ADD COLUMN sig_at INTEGER",
            "ALTER TABLE collection ADD COLUMN supported TEXT",
            "ALTER TABLE collection ADD COLUMN fts_snapshot INTEGER",
            "ALTER TABLE collection ADD COLUMN page_until TEXT",
            "ALTER TABLE collection ADD COLUMN prev_fts_snapshot INTEGER",
            "ALTER TABLE collection ADD COLUMN prev_page_until TEXT",
            "ALTER TABLE collection ADD COLUMN recovery_key INTEGER",
            "ALTER TABLE collection ADD COLUMN page_snapshot INTEGER",
            "ALTER TABLE collection ADD COLUMN prev_page_snapshot INTEGER",
            // 1: the item was handed to the device with a self-contained 16.1 ServerId (serverid.rs); 0: `<short>:<n>`.
            "ALTER TABLE item_map ADD COLUMN persistent INTEGER NOT NULL DEFAULT 0",
            // Remote wipe (Exchange keeps these in the global sync state, CustomStateDatumType.WipeRequestTime and the
            // like) and the statistics Get-MobileDeviceStatistics reports. Times are `stamp()` texts.
            "ALTER TABLE device ADD COLUMN wipe_request TEXT",
            "ALTER TABLE device ADD COLUMN wipe_sent TEXT",
            "ALTER TABLE device ADD COLUMN wipe_ack TEXT",
            "ALTER TABLE device ADD COLUMN ao_wipe_request TEXT",
            "ALTER TABLE device ADD COLUMN ao_wipe_sent TEXT",
            "ALTER TABLE device ADD COLUMN ao_wipe_ack TEXT",
            "ALTER TABLE device ADD COLUMN wipe_requestor TEXT",
            "ALTER TABLE device ADD COLUMN ao_wipe_requestor TEXT",
            "ALTER TABLE device ADD COLUMN wipe_addresses TEXT",
            "ALTER TABLE device ADD COLUMN client_version TEXT",
            "ALTER TABLE device ADD COLUMN last_policy_time TEXT",
            "ALTER TABLE device ADD COLUMN policy_status INTEGER NOT NULL DEFAULT 1",
            "ALTER TABLE device ADD COLUMN provision_supported INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE device ADD COLUMN last_sync_attempt TEXT",
            "ALTER TABLE device ADD COLUMN last_sync_success TEXT",
            // The access state the last request stamped (GlobalInfo.DeviceAccessState / Reason / ControlRule) and
            // whether the device sent its device information (GlobalInfo.DeviceInformationReceived).
            "ALTER TABLE device ADD COLUMN access_state TEXT",
            "ALTER TABLE device ADD COLUMN access_reason TEXT",
            "ALTER TABLE device ADD COLUMN access_rule TEXT",
            "ALTER TABLE device ADD COLUMN info_received INTEGER NOT NULL DEFAULT 0",
            // GlobalInfo.LastPolicyXMLHash (a stable hash of the document the device was last given) and DevicePolicyApplied.
            "ALTER TABLE device ADD COLUMN last_policy_hash INTEGER",
            "ALTER TABLE device ADD COLUMN policy_applied TEXT",
            // GlobalInfo.ABQMailId: the quarantine mail in the Inbox, the one item a quarantined device may fetch.
            "ALTER TABLE device ADD COLUMN abq_item INTEGER",
        ] {
            let _ = sqlx::query(sql).execute(&pool).await;
        }
        Ok(EasDb { pool, locks: Default::default(), hanging: Default::default(), wake_tx: tokio::sync::broadcast::channel(64).0 })
    }

    /// The change counter of a mailbox's hanging requests (0 until the first change).
    pub async fn wake_gen(&self, account_id: i64) -> Result<i64> {
        Ok(sqlx::query_scalar("SELECT gen FROM wake WHERE account_id = ?").bind(account_id).fetch_optional(&self.pool).await?.unwrap_or(0))
    }

    /// Records a change the hanging requests of the mailbox must see (the caller has written it): bumps the counter
    /// other processes poll and wakes the requests of this process at once.
    pub async fn signal_wake(&self, account_id: i64) -> Result<()> {
        sqlx::query("INSERT INTO wake (account_id, gen) VALUES (?, 1) ON CONFLICT(account_id) DO UPDATE SET gen = gen + 1").bind(account_id).execute(&self.pool).await?;
        let _ = self.wake_tx.send(account_id);
        Ok(())
    }

    /// In-process wake-ups; the receiver sees the account id of each.
    pub fn subscribe_wake(&self) -> tokio::sync::broadcast::Receiver<i64> {
        self.wake_tx.subscribe()
    }

    pub fn dev(&self, account_id: i64, device_id: &str) -> Dev {
        Dev { db: self.clone(), account_id, device_id: device_id.to_owned() }
    }

    /// Takes the hanging-request place of a device for one command type, waking the request that held it.
    pub fn take_hang(&self, account_id: i64, device: &str, command: &'static str) -> HangSlot {
        let key = (account_id, device.to_ascii_lowercase(), command);
        let stolen = Arc::new(tokio::sync::Notify::new());
        let previous = self.hanging.lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone(), stolen.clone());
        if let Some(p) = previous {
            // notify_one keeps a permit, so a request that is not yet waiting still sees it.
            p.notify_one();
        }
        HangSlot { map: self.hanging.clone(), key, stolen }
    }

    /// Serialises state-changing work for one device (held per request phase, never while waiting).
    pub async fn lock(&self, account_id: i64, device_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let m = {
            let mut map = self.locks.lock().unwrap_or_else(|e| e.into_inner());
            if map.len() > 1024 {
                map.retain(|_, v| Arc::strong_count(v) > 1);
            }
            map.entry((account_id, device_id.to_ascii_lowercase())).or_default().clone()
        };
        m.lock_owned().await
    }
}

/// The default `EasMaxDevices` of the Exchange throttling policy.
pub const MAX_DEVICES: i64 = 100;

/// What [`Dev::touch`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Touch {
    Created,
    Existing,
    LimitReached,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DeviceRow {
    pub policy_key_waiting: i64,
    /// The key the device holds after acknowledging (`PolicyKeyNeeded`), 0 until the first Provision.
    pub policy_key_needed: i64,
    /// The key acknowledged in Provision phase two (0 = never provisioned: `LastPolicyTime` unset).
    pub policy_key: i64,
    pub last_policy_time: Option<String>,
    pub last_policy_hash: Option<i64>,
    pub policy_applied: Option<String>,
    pub hier_key: i64,
    pub hier_modseq: i64,
    pub hier_prev_key: Option<i64>,
    pub hier_prev_modseq: Option<i64>,
    pub ping_hbi: Option<i64>,
    pub ping_folders: Option<String>,
    pub last_sync_request: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Default)]
pub struct DeviceInfo {
    pub model: Option<String>,
    pub imei: Option<String>,
    pub friendly_name: Option<String>,
    pub os: Option<String>,
    pub os_language: Option<String>,
    pub phone_number: Option<String>,
    pub user_agent: Option<String>,
    pub mobile_operator: Option<String>,
    pub outbound_sms: Option<bool>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct FolderMapRow {
    pub short_id: String,
    pub known_at: Option<i64>,
    pub gone_at: Option<i64>,
    /// The folder's modseq at the client's own last change of it (`set_folder_own`).
    pub own_modseq: Option<i64>,
    /// What the client was last told about the folder (`folders::signature`), the one before it and the hierarchy
    /// key that changed it.
    pub sig: Option<String>,
    pub prev_sig: Option<String>,
    pub sig_at: Option<i64>,
}

impl FolderMapRow {
    /// Does a client presenting `key` know this folder?
    pub fn known(&self, key: i64) -> bool {
        known(self.known_at, self.gone_at, key)
    }

    /// What a client presenting `key` was told about the folder (the previous state for a client that has not
    /// seen the last change yet, i.e. one repeating its request after a lost response).
    pub fn signature_at(&self, key: i64) -> Option<&str> {
        if self.sig_at.is_some_and(|a| a > key) { self.prev_sig.as_deref() } else { self.sig.as_deref() }
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CollectionRow {
    /// Internal generation counter of the current key (ordered; item rows refer to it).
    pub sync_key: i64,
    pub modseq: i64,
    pub prev_key: Option<i64>,
    pub prev_modseq: Option<i64>,
    pub options: Option<String>,
    /// The key the client sees for the current / previous generation (`NULL`: the generation itself).
    /// Exchange hands out random keys from 12.1 on, which carry no order.
    pub wire_key: Option<i64>,
    pub prev_wire_key: Option<i64>,
    /// The `Supported` tag names the client sent with sync key 0 (JSON array), `NULL` when it sent none.
    pub supported: Option<String>,
    /// Modseq snapshot of the first (delivery-time) walk in progress; `None` outside one.
    pub fts_snapshot: Option<i64>,
    /// Delivery time of the last operation sent; the page resumes at that time. `None` when no batch is open.
    pub page_until: Option<DateTime<Utc>>,
    pub prev_fts_snapshot: Option<i64>,
    pub prev_page_until: Option<DateTime<Utc>>,
    pub page_snapshot: Option<i64>,
    pub prev_page_snapshot: Option<i64>,
    /// See the schema comment: the invalid key a recovery sync was promised to.
    pub recovery_key: Option<i64>,
}

impl CollectionRow {
    pub fn wire(&self) -> i64 {
        self.wire_key.unwrap_or(self.sync_key)
    }
    pub fn prev_wire(&self) -> Option<i64> {
        self.prev_key.map(|p| self.prev_wire_key.unwrap_or(p))
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ItemMapRow {
    pub item_id: i64,
    pub n: i64,
    pub known_at: Option<i64>,
    pub gone_at: Option<i64>,
    pub own_modseq: Option<i64>,
    pub persistent: bool,
}

impl ItemMapRow {
    /// The ServerId this device knows the item by in the collection `short` (store folder `folder_id`): the
    /// self-contained 16.1 id when the item was handed out as one and the request is 16.1 or later, else `<short>:<n>`.
    pub fn server_id(&self, account_id: i64, short: &str, folder_id: i64, version: u16) -> String {
        if self.persistent && version >= 161 && let Some(s) = crate::serverid::encode(account_id, folder_id, self.item_id) {
            return s;
        }
        format!("{short}:{}", self.n)
    }

    pub fn known(&self, key: i64) -> bool {
        known(self.known_at, self.gone_at, key)
    }
}

/// Known to a client that presents sync key `key`: added at or before it and not removed at or before it.
fn known(known_at: Option<i64>, gone_at: Option<i64>, key: i64) -> bool {
    known_at.is_some_and(|k| k <= key) && !gone_at.is_some_and(|g| g <= key)
}

/// Per-(account, device) access to the state tables.
#[derive(Clone)]
pub struct Dev {
    db: EasDb,
    pub account_id: i64,
    pub device_id: String,
}

/// The protocol version as the statistics show it (`DeviceActiveSyncVersion`): 121 is "12.1".
fn version_text(version: u16) -> String {
    format!("{}.{}", version / 10, version % 10)
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

impl EasDb {
    /// Starts a transaction that will write (`BEGIN IMMEDIATE`). The write lock is taken up front, so the busy timeout
    /// applies. A deferred transaction that reads first and writes later fails at once with SQLITE_BUSY_SNAPSHOT
    /// ("database is locked") in WAL mode when another writer committed in between; no busy timeout helps then.
    /// Every transaction of this crate goes through here (the same rule as `ex_store::Store::begin_write`).
    pub(crate) async fn begin_write(&self) -> std::result::Result<sqlx::Transaction<'static, sqlx::Sqlite>, sqlx::Error> {
        self.pool.begin_with("BEGIN IMMEDIATE").await
    }
}

impl EasDb {
    /// Deletes the state of devices whose mailbox is gone: the account no longer exists, or the account with that id
    /// is younger than the device (ids were reused before they were retired). Returns how many devices went.
    // The partnerships and sync state of a mailbox go with it (they live on the user object and in the
    // mailbox), so a new mailbox starts with none.
    pub async fn forget_removed_mailboxes(&self, store: &ex_store::Store) -> anyhow::Result<usize> {
        let devices: Vec<(i64, String, String)> = sqlx::query_as("SELECT account_id, device_id, first_seen FROM device").fetch_all(&self.pool).await?;
        let mut made = HashMap::new();
        let mut gone = 0;
        for (account_id, device_id, first_seen) in devices {
            let created = match made.get(&account_id) {
                Some(c) => *c,
                None => {
                    let c = store.account_created_at(account_id).await?;
                    made.insert(account_id, c);
                    c
                }
            };
            let stale = match created {
                None => true,
                Some(c) => DateTime::parse_from_rfc3339(&first_seen).is_ok_and(|f| f < c),
            };
            if !stale {
                continue;
            }
            let mut tx = self.begin_write().await?;
            for table in ["device", "folder_map", "collection", "item_map", "sent_mail", "mailbox_log"] {
                sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table} WHERE account_id = ? AND device_id = ?"))).bind(account_id).bind(&device_id).execute(&mut *tx).await?;
            }
            tx.commit().await?;
            gone += 1;
        }
        Ok(gone)
    }
}

impl Dev {
    pub(crate) fn pool(&self) -> &SqlitePool {
        &self.db.pool
    }

    /// Creates the device row if needed and records the last-seen time and user agent. A device beyond
    /// `max_devices` partnerships of the account is refused.
    pub async fn touch(&self, device_type: &str, user_agent: Option<&str>, version: u16, max_devices: i64) -> Result<Touch> {
        let known: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM device WHERE account_id = ? AND device_id = ?")
            .bind(self.account_id)
            .bind(&self.device_id)
            .fetch_one(self.pool())
            .await?;
        if known == 0 {
            let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM device WHERE account_id = ?").bind(self.account_id).fetch_one(self.pool()).await?;
            if count >= max_devices {
                return Ok(Touch::LimitReached);
            }
        }
        sqlx::query(
            "INSERT INTO device (account_id, device_id, device_type, user_agent, first_seen, last_seen, client_version) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6) \
             ON CONFLICT (account_id, device_id) DO UPDATE SET device_type = ?3, \
             user_agent = COALESCE(?4, user_agent), last_seen = ?5, client_version = ?6",
        )
        .bind(self.account_id)
        .bind(&self.device_id)
        .bind(device_type)
        .bind(user_agent)
        .bind(now())
        .bind(version_text(version))
        .execute(self.pool())
        .await?;
        Ok(if known == 0 { Touch::Created } else { Touch::Existing })
    }

    pub async fn device(&self) -> Result<DeviceRow> {
        sqlx::query_as(
            "SELECT policy_key_waiting, policy_key_needed, policy_key, last_policy_time, last_policy_hash, policy_applied, hier_key, hier_modseq, hier_prev_key, \
             hier_prev_modseq, ping_hbi, ping_folders, last_sync_request FROM device \
             WHERE account_id = ? AND device_id = ?",
        )
        .bind(self.account_id)
        .bind(&self.device_id)
        .fetch_one(self.pool())
        .await
    }

    pub async fn set_device_info(&self, i: &DeviceInfo) -> Result<()> {
        sqlx::query(
            "UPDATE device SET model = COALESCE(?, model), imei = COALESCE(?, imei), \
             friendly_name = COALESCE(?, friendly_name), os = COALESCE(?, os), \
             os_language = COALESCE(?, os_language), phone_number = COALESCE(?, phone_number), \
             user_agent = COALESCE(?, user_agent), mobile_operator = COALESCE(?, mobile_operator), \
             outbound_sms = COALESCE(?, outbound_sms), info_received = 1 WHERE account_id = ? AND device_id = ?",
        )
        .bind(&i.model)
        .bind(&i.imei)
        .bind(&i.friendly_name)
        .bind(&i.os)
        .bind(&i.os_language)
        .bind(&i.phone_number)
        .bind(&i.user_agent)
        .bind(&i.mobile_operator)
        .bind(i.outbound_sms)
        .bind(self.account_id)
        .bind(&self.device_id)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// The keys, the hash and the policy `DetectPolicyChange` settled on.
    pub async fn save_policy_state(&self, r: &DeviceRow) -> Result<()> {
        sqlx::query("UPDATE device SET policy_key_waiting = ?, policy_key_needed = ?, last_policy_hash = ?, policy_applied = ? WHERE account_id = ? AND device_id = ?")
            .bind(r.policy_key_waiting)
            .bind(r.policy_key_needed)
            .bind(r.last_policy_hash)
            .bind(&r.policy_applied)
            .bind(self.account_id)
            .bind(&self.device_id)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// `PolicyKeyOnDevice`: what the device acknowledged.
    pub async fn set_policy_on_device(&self, key: i64) -> Result<()> {
        sqlx::query("UPDATE device SET policy_key = ? WHERE account_id = ? AND device_id = ?")
            .bind(key)
            .bind(self.account_id)
            .bind(&self.device_id)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    pub async fn set_hier(&self, key: i64, modseq: i64, prev: Option<(i64, i64)>) -> Result<()> {
        sqlx::query(
            "UPDATE device SET hier_key = ?, hier_modseq = ?, hier_prev_key = ?, hier_prev_modseq = ? \
             WHERE account_id = ? AND device_id = ?",
        )
        .bind(key)
        .bind(modseq)
        .bind(prev.map(|p| p.0))
        .bind(prev.map(|p| p.1))
        .bind(self.account_id)
        .bind(&self.device_id)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub async fn set_ping(&self, hbi: i64, folders: &str) -> Result<()> {
        sqlx::query("UPDATE device SET ping_hbi = ?, ping_folders = ? WHERE account_id = ? AND device_id = ?")
            .bind(hbi)
            .bind(folders)
            .bind(self.account_id)
            .bind(&self.device_id)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    pub async fn clear_last_sync_request(&self) -> Result<()> {
        sqlx::query("UPDATE device SET last_sync_request = NULL WHERE account_id = ? AND device_id = ?")
            .bind(self.account_id)
            .bind(&self.device_id)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    pub async fn set_last_sync_request(&self, wbxml: &[u8]) -> Result<()> {
        sqlx::query("UPDATE device SET last_sync_request = ? WHERE account_id = ? AND device_id = ?")
            .bind(wbxml)
            .bind(self.account_id)
            .bind(&self.device_id)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    // ------------------------------------------------------------------ folder ids

    /// The short id for a store folder, allocating the next counter value for a new one.
    pub async fn ensure_short(&self, folder_id: i64) -> Result<String> {
        if let Some(s) = self.short_for_folder(folder_id).await? {
            return Ok(s);
        }
        let mut tx = self.db.begin_write().await?;
        let n: i64 = sqlx::query_scalar(
            "UPDATE device SET folder_counter = folder_counter + 1 WHERE account_id = ? AND device_id = ? \
             RETURNING folder_counter",
        )
        .bind(self.account_id)
        .bind(&self.device_id)
        .fetch_one(&mut *tx)
        .await?;
        let short = n.to_string();
        sqlx::query("INSERT INTO folder_map (account_id, device_id, short_id, folder_id) VALUES (?, ?, ?, ?)")
            .bind(self.account_id)
            .bind(&self.device_id)
            .bind(&short)
            .bind(folder_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(short)
    }

    pub async fn short_for_folder(&self, folder_id: i64) -> Result<Option<String>> {
        sqlx::query_scalar("SELECT short_id FROM folder_map WHERE account_id = ? AND device_id = ? AND folder_id = ?")
            .bind(self.account_id)
            .bind(&self.device_id)
            .bind(folder_id)
            .fetch_optional(self.pool())
            .await
    }

    pub async fn folder_for_short(&self, short: &str) -> Result<Option<i64>> {
        sqlx::query_scalar("SELECT folder_id FROM folder_map WHERE account_id = ? AND device_id = ? AND short_id = ?")
            .bind(self.account_id)
            .bind(&self.device_id)
            .bind(short)
            .fetch_optional(self.pool())
            .await
    }

    pub async fn folder_row(&self, folder_id: i64) -> Result<Option<FolderMapRow>> {
        sqlx::query_as(
            "SELECT short_id, known_at, gone_at, own_modseq, sig, prev_sig, sig_at FROM folder_map \
             WHERE account_id = ? AND device_id = ? AND folder_id = ?",
        )
        .bind(self.account_id)
        .bind(&self.device_id)
        .bind(folder_id)
        .fetch_optional(self.pool())
        .await
    }

    /// Forgets what the client has been told about folders (FolderSync with key 0).
    pub async fn reset_folders_known(&self) -> Result<()> {
        sqlx::query("UPDATE folder_map SET known_at = NULL, gone_at = NULL, own_modseq = NULL, sig = NULL, prev_sig = NULL, sig_at = NULL WHERE account_id = ? AND device_id = ?")
            .bind(self.account_id)
            .bind(&self.device_id)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// Records what the client knows about a folder; `sig` is what it was told (`None`: unchanged or gone).
    pub async fn mark_folder(&self, folder_id: i64, known_at: Option<i64>, gone_at: Option<i64>, sig: Option<&str>) -> Result<()> {
        sqlx::query(
            "UPDATE folder_map SET known_at = ?, gone_at = ?, sig = COALESCE(?, sig), prev_sig = COALESCE(?, sig), sig_at = NULL \
             WHERE account_id = ? AND device_id = ? AND folder_id = ?",
        )
        .bind(known_at)
        .bind(gone_at)
        .bind(sig)
        .bind(sig)
        .bind(self.account_id)
        .bind(&self.device_id)
        .bind(folder_id)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Records that the folder's current version is this device's own change.
    ///
    /// Exchange records client folder operations in the hierarchy sync state (`FolderHierarchySync.
    /// RecordClientOperation`); a FolderSync that presents an older (recovery) key never sends them back. `FolderSync`
    /// uses the stored modseq to recognise such a folder when the key precedes its creation.
    pub async fn set_folder_own(&self, folder_id: i64, modseq: i64) -> Result<()> {
        sqlx::query(
            "UPDATE folder_map SET own_modseq = ? WHERE account_id = ? AND device_id = ? AND folder_id = ?",
        )
        .bind(modseq)
        .bind(self.account_id)
        .bind(&self.device_id)
        .bind(folder_id)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// A FolderSync Update was sent (or the signature of a folder known from before the signatures was filled in):
    /// remember the new state, and the old one for a client that repeats the request with the previous key.
    pub async fn set_folder_sig(&self, folder_id: i64, sig: &str, key: i64) -> Result<()> {
        sqlx::query(
            "UPDATE folder_map SET prev_sig = sig, sig = ?, sig_at = ? \
             WHERE account_id = ? AND device_id = ? AND folder_id = ? AND sig IS NOT ?",
        )
        .bind(sig)
        .bind(key)
        .bind(self.account_id)
        .bind(&self.device_id)
        .bind(folder_id)
        .bind(sig)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    // ------------------------------------------------------------------ collections

    pub async fn collection(&self, short: &str) -> Result<Option<CollectionRow>> {
        sqlx::query_as(
            "SELECT sync_key, modseq, prev_key, prev_modseq, options, wire_key, prev_wire_key, supported, \
                    fts_snapshot, page_until, page_snapshot, prev_fts_snapshot, prev_page_until, prev_page_snapshot, recovery_key \
             FROM collection \
             WHERE account_id = ? AND device_id = ? AND short_id = ?",
        )
        .bind(self.account_id)
        .bind(&self.device_id)
        .bind(short)
        .fetch_optional(self.pool())
        .await
    }

    pub async fn ensure_collection(&self, short: &str) -> Result<CollectionRow> {
        sqlx::query("INSERT OR IGNORE INTO collection (account_id, device_id, short_id) VALUES (?, ?, ?)")
            .bind(self.account_id)
            .bind(&self.device_id)
            .bind(short)
            .execute(self.pool())
            .await?;
        self.collection(short).await?.ok_or(sqlx::Error::RowNotFound)
    }

    /// `cur`: (generation, key shown to the client); `prev`: the same plus the modseq of the previous state.
    pub async fn set_collection(&self, short: &str, cur: (i64, i64), modseq: i64, prev: Option<(i64, i64, i64)>) -> Result<()> {
        sqlx::query(
            "UPDATE collection SET sync_key = ?, wire_key = ?, modseq = ?, prev_key = ?, prev_wire_key = ?, prev_modseq = ? \
             WHERE account_id = ? AND device_id = ? AND short_id = ?",
        )
        .bind(cur.0)
        .bind(cur.1)
        .bind(modseq)
        .bind(prev.map(|p| p.0))
        .bind(prev.map(|p| p.1))
        .bind(prev.map(|p| p.2))
        .bind(self.account_id)
        .bind(&self.device_id)
        .bind(short)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Remembers the state of the delivery-time walk: the first-sync snapshot and the page cursor of the current key,
    /// plus the same for the previous key (a client that repeats a lost request resumes where it was).
    pub async fn set_collection_page(
        &self,
        short: &str,
        cur: (Option<i64>, Option<i64>, Option<DateTime<Utc>>),
        prev: (Option<i64>, Option<i64>, Option<DateTime<Utc>>),
    ) -> Result<()> {
        sqlx::query(
            "UPDATE collection SET fts_snapshot = ?, page_snapshot = ?, page_until = ?, \
                    prev_fts_snapshot = ?, prev_page_snapshot = ?, prev_page_until = ? \
             WHERE account_id = ? AND device_id = ? AND short_id = ?",
        )
        .bind(cur.0)
        .bind(cur.1)
        .bind(cur.2)
        .bind(prev.0)
        .bind(prev.1)
        .bind(prev.2)
        .bind(self.account_id)
        .bind(&self.device_id)
        .bind(short)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Ends a delivery-time first walk without issuing a new key (its last page was full and the next request found
    /// nothing): the snapshot becomes the collection's watermark.
    pub async fn complete_collection_page(&self, short: &str, modseq: i64) -> Result<()> {
        sqlx::query(
            "UPDATE collection SET modseq = ?, fts_snapshot = NULL, page_snapshot = NULL, page_until = NULL \
             WHERE account_id = ? AND device_id = ? AND short_id = ?",
        )
        .bind(modseq)
        .bind(self.account_id)
        .bind(&self.device_id)
        .bind(short)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Records (`Some`) or forgets (`None`) the key a recovery sync is owed to.
    pub async fn set_recovery_key(&self, short: &str, key: Option<i64>) -> Result<()> {
        sqlx::query("UPDATE collection SET recovery_key = ? WHERE account_id = ? AND device_id = ? AND short_id = ?")
            .bind(key)
            .bind(self.account_id)
            .bind(&self.device_id)
            .bind(short)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// Remembers the `Supported` list of a sync-key-0 request (`None`: the client sent none).
    pub async fn set_collection_supported(&self, short: &str, supported: Option<&str>) -> Result<()> {
        sqlx::query("UPDATE collection SET supported = ? WHERE account_id = ? AND device_id = ? AND short_id = ?")
            .bind(supported)
            .bind(self.account_id)
            .bind(&self.device_id)
            .bind(short)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    pub async fn set_collection_options(&self, short: &str, options: &str) -> Result<()> {
        sqlx::query("UPDATE collection SET options = ? WHERE account_id = ? AND device_id = ? AND short_id = ?")
            .bind(options)
            .bind(self.account_id)
            .bind(&self.device_id)
            .bind(short)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// Sync key 0: the client starts over, so it knows no items any more and any batch walk is abandoned.
    pub async fn reset_collection(&self, short: &str) -> Result<()> {
        sqlx::query("UPDATE item_map SET known_at = NULL, gone_at = NULL, own_modseq = NULL WHERE account_id = ? AND device_id = ? AND short_id = ?")
            .bind(self.account_id)
            .bind(&self.device_id)
            .bind(short)
            .execute(self.pool())
            .await?;
        sqlx::query(
            "UPDATE collection SET fts_snapshot = NULL, page_snapshot = NULL, page_until = NULL, prev_fts_snapshot = NULL, \
                    prev_page_snapshot = NULL, prev_page_until = NULL, recovery_key = NULL \
             WHERE account_id = ? AND device_id = ? AND short_id = ?",
        )
        .bind(self.account_id)
        .bind(&self.device_id)
        .bind(short)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    // ------------------------------------------------------------------ items

    /// Mapping rows for the given store item ids in one collection.
    pub async fn item_rows(&self, short: &str, ids: &[i64]) -> Result<HashMap<i64, ItemMapRow>> {
        let mut out = HashMap::with_capacity(ids.len());
        let json = serde_json::to_string(ids).unwrap_or_else(|_| "[]".into());
        let rows: Vec<ItemMapRow> = sqlx::query_as(
            "SELECT item_id, n, known_at, gone_at, own_modseq, persistent FROM item_map \
             WHERE account_id = ? AND device_id = ? AND short_id = ? AND item_id IN (SELECT value FROM json_each(?))",
        )
        .bind(self.account_id)
        .bind(&self.device_id)
        .bind(short)
        .bind(json)
        .fetch_all(self.pool())
        .await?;
        for r in rows {
            out.insert(r.item_id, r);
        }
        Ok(out)
    }

    /// The items the device has been sent (in any generation) in a collection.
    pub async fn known_item_ids(&self, short: &str) -> Result<Vec<i64>> {
        sqlx::query_scalar("SELECT item_id FROM item_map WHERE account_id = ? AND device_id = ? AND short_id = ? AND known_at IS NOT NULL")
            .bind(self.account_id)
            .bind(&self.device_id)
            .bind(short)
            .fetch_all(self.pool())
            .await
    }

    pub async fn item_row(&self, short: &str, item_id: i64) -> Result<Option<ItemMapRow>> {
        Ok(self.item_rows(short, &[item_id]).await?.remove(&item_id))
    }

    /// The mapping row of an item, allocated if the item has none yet. A new row at AirSync 16.1 or later is handed
    /// out with a self-contained ServerId (`persistent`); an existing row keeps the kind of id the device already has.
    // An id already in the ItemIdMapping is returned as stored.
    pub async fn ensure_row(&self, short: &str, item_id: i64, version: u16) -> Result<ItemMapRow> {
        if let Some(r) = self.item_row(short, item_id).await? {
            return Ok(r);
        }
        self.ensure_collection(short).await?;
        let mut tx = self.db.begin_write().await?;
        let n: i64 = sqlx::query_scalar(
            "UPDATE collection SET next_n = next_n + 1 WHERE account_id = ? AND device_id = ? AND short_id = ? \
             RETURNING next_n - 1",
        )
        .bind(self.account_id)
        .bind(&self.device_id)
        .bind(short)
        .fetch_one(&mut *tx)
        .await?;
        let persistent = version >= 161;
        sqlx::query("INSERT INTO item_map (account_id, device_id, short_id, item_id, n, persistent) VALUES (?, ?, ?, ?, ?, ?)")
            .bind(self.account_id)
            .bind(&self.device_id)
            .bind(short)
            .bind(item_id)
            .bind(n)
            .bind(persistent)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(ItemMapRow { item_id, n, known_at: None, gone_at: None, own_modseq: None, persistent })
    }

    /// The `n` of the ServerId for an item, allocating one if the item has no mapping yet.
    pub async fn ensure_n(&self, short: &str, item_id: i64, version: u16) -> Result<i64> {
        Ok(self.ensure_row(short, item_id, version).await?.n)
    }

    /// `(n, ServerId)` of an item of the collection `short` (store folder `folder_id`).
    pub async fn server_id(&self, short: &str, folder_id: i64, item_id: i64, version: u16) -> Result<(i64, String)> {
        let row = self.ensure_row(short, item_id, version).await?;
        Ok((row.n, row.server_id(self.account_id, short, folder_id, version)))
    }

    /// The store item a ServerId sent by the device names: `<short>:<n>` of the collection `short`, or from 16.1 on a
    /// self-contained id (`serverid.rs`), which names the item whatever collection the request carries (the second
    /// value is the folder the id was made for).
    pub async fn item_for_sid(&self, short: &str, sid: &str, version: u16) -> Result<Option<(i64, Option<i64>)>> {
        if let Some((s, n)) = sid.split_once(':') {
            if s != short {
                return Ok(None);
            }
            let Ok(n) = n.parse::<i64>() else { return Ok(None) };
            return Ok(self.item_for_n(short, n).await?.map(|i| (i, None)));
        }
        if version >= 161 {
            return Ok(crate::serverid::decode(self.account_id, sid).map(|(f, i)| (i, Some(f))));
        }
        Ok(None)
    }

    /// Store item id for `<short>:<n>`.
    pub async fn item_for_n(&self, short: &str, n: i64) -> Result<Option<i64>> {
        sqlx::query_scalar("SELECT item_id FROM item_map WHERE account_id = ? AND device_id = ? AND short_id = ? AND n = ?")
            .bind(self.account_id)
            .bind(&self.device_id)
            .bind(short)
            .bind(n)
            .fetch_optional(self.pool())
            .await
    }

    /// Store item id for a client-assigned id of an item the client added.
    pub async fn item_for_client_id(&self, short: &str, client_id: &str) -> Result<Option<(i64, i64)>> {
        sqlx::query_as("SELECT item_id, n FROM item_map WHERE account_id = ? AND device_id = ? AND short_id = ? AND client_id = ?")
            .bind(self.account_id)
            .bind(&self.device_id)
            .bind(short)
            .bind(client_id)
            .fetch_optional(self.pool())
            .await
    }

    pub async fn set_item_state(
        &self,
        short: &str,
        item_id: i64,
        known_at: Option<i64>,
        gone_at: Option<i64>,
        own_modseq: Option<i64>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE item_map SET known_at = ?, gone_at = ?, own_modseq = ? \
             WHERE account_id = ? AND device_id = ? AND short_id = ? AND item_id = ?",
        )
        .bind(known_at)
        .bind(gone_at)
        .bind(own_modseq)
        .bind(self.account_id)
        .bind(&self.device_id)
        .bind(short)
        .bind(item_id)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub async fn set_item_client_id(&self, short: &str, item_id: i64, client_id: &str) -> Result<()> {
        sqlx::query("UPDATE item_map SET client_id = ? WHERE account_id = ? AND device_id = ? AND short_id = ? AND item_id = ?")
            .bind(client_id)
            .bind(self.account_id)
            .bind(&self.device_id)
            .bind(short)
            .bind(item_id)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    // ------------------------------------------------------------------ sent mail, OOF

    /// Records a SendMail ClientId; returns `false` if it was already used (duplicate submission).
    pub async fn record_client_id(&self, client_id: &str) -> Result<bool> {
        let cutoff = (chrono::Utc::now() - chrono::Duration::days(2)).to_rfc3339();
        sqlx::query("DELETE FROM sent_mail WHERE at < ?").bind(cutoff).execute(self.pool()).await?;
        let r = sqlx::query("INSERT OR IGNORE INTO sent_mail (account_id, device_id, client_id, at) VALUES (?, ?, ?, ?)")
            .bind(self.account_id)
            .bind(&self.device_id)
            .bind(client_id)
            .bind(now())
            .execute(self.pool())
            .await?;
        Ok(r.rows_affected() > 0)
    }

    pub async fn forget_client_id(&self, client_id: &str) -> Result<()> {
        sqlx::query("DELETE FROM sent_mail WHERE account_id = ? AND device_id = ? AND client_id = ?")
            .bind(self.account_id)
            .bind(&self.device_id)
            .bind(client_id)
            .execute(self.pool())
            .await?;
        Ok(())
    }
}

