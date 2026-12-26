//! Offline address book identity and sequence, kept as directory settings (no table of its own).
//!
//! Exchange keeps these in Active Directory: the OfflineAddressBook object's `ExchangeObjectId` (the GUID in
//! `/OAB/<guid>/`) and, per address list, the GUID and sequence number the OAB generator stamps in `oab.xml`

use crate::{Result, Store};
use uuid::Uuid;

const OAB_GUID: &str = "oab.guid";
const OAL_ID: &str = "oab.oal_id";
const OAB_SEQ: &str = "oab.seq";
const OAB_HASH: &str = "oab.hash";
const OAB_REQUESTED: &str = "oab.regenerate";
const OAB_TOUCHED: &str = "oab.touched";
const OAB_RECORDS: &str = "oab.records";
const OAB_CREATED: &str = "oab.created";
const OAB_LAST_REQUESTED: &str = "oab.last_requested";

/// What the generator recorded on the OAB object, as `Get-OfflineAddressBook` shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OabInfo {
    pub guid: Uuid,
    /// Unix seconds when the OAB object was first used.
    pub created: i64,
    /// Unix seconds of the last generation.
    pub last_touched: Option<i64>,
    pub last_records: Option<i64>,
    /// Unix seconds of the last download of the manifest.
    pub last_requested: Option<i64>,
}

impl Store {
    /// Stores `value` under `key` unless the key exists, and returns the stored value (race-safe across processes).
    async fn dir_meta_init(&self, key: &str, value: &str) -> Result<String> {
        sqlx::query("INSERT OR IGNORE INTO dir_meta (key, value) VALUES (?, ?)")
            .bind(key)
            .bind(value)
            .execute(self.writer())
            .await?;
        Ok(self
            .dir_meta(key)
            .await?
            .unwrap_or_else(|| value.to_owned()))
    }

    /// Unix seconds since which this server's configuration objects exist: `whenChanged` of one that nothing stamped (the
    /// default connectors, one stored by an earlier build). The first call records it: the offline address book's creation
    /// if there is one, else now.
    pub async fn server_installed(&self) -> Result<i64> {
        let first = match self.dir_meta(OAB_CREATED).await? {
            Some(v) => v,
            None => std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()).to_string(),
        };
        Ok(self.dir_meta_init("server.installed", &first).await?.parse().unwrap_or(0))
    }

    /// The GUID of the default offline address book (`/OAB/<guid>/`), created on first use.
    pub async fn oab_guid(&self) -> Result<Uuid> {
        let v = self
            .dir_meta_init(OAB_GUID, &Uuid::new_v4().to_string())
            .await?;
        Ok(Uuid::parse_str(&v).unwrap_or_else(|_| Uuid::nil()))
    }

    /// The id of the OAB's address list (the Default Global Address List), created on first use.
    pub async fn oal_id(&self) -> Result<Uuid> {
        let v = self
            .dir_meta_init(OAL_ID, &Uuid::new_v4().to_string())
            .await?;
        Ok(Uuid::parse_str(&v).unwrap_or_else(|_| Uuid::nil()))
    }

    /// The sequence number of the OAL file whose records hash to `content_hash`: the stored one when nothing
    /// changed since the last generation, else the next one (the first generation is 1); and whether it moved.
    pub async fn oab_sequence(&self, content_hash: &str) -> Result<(u32, bool)> {
        let mut tx = self.begin_write().await?;
        let stored: Option<String> = sqlx::query_scalar("SELECT value FROM dir_meta WHERE key = ?")
            .bind(OAB_HASH)
            .fetch_optional(&mut *tx)
            .await?;
        let seq: Option<String> = sqlx::query_scalar("SELECT value FROM dir_meta WHERE key = ?")
            .bind(OAB_SEQ)
            .fetch_optional(&mut *tx)
            .await?;
        let seq = seq.and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        if stored.as_deref() == Some(content_hash) && seq > 0 {
            return Ok((seq, false));
        }
        let next = seq.saturating_add(1);
        for (k, v) in [
            (OAB_HASH, content_hash.to_owned()),
            (OAB_SEQ, next.to_string()),
        ] {
            sqlx::query("INSERT INTO dir_meta (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value")
                .bind(k)
                .bind(v)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok((next, true))
    }

    /// Asks for the OAB files to be generated again (`Update-OfflineAddressBook`): the serving side compares
    /// [`Store::oab_regenerations`] with the one its files were built for.
    pub async fn oab_request_regeneration(&self) -> Result<()> {
        let mut tx = self.begin_write().await?;
        let n: Option<String> = sqlx::query_scalar("SELECT value FROM dir_meta WHERE key = ?")
            .bind(OAB_REQUESTED)
            .fetch_optional(&mut *tx)
            .await?;
        let next = n
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0)
            .saturating_add(1);
        sqlx::query("INSERT INTO dir_meta (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value")
            .bind(OAB_REQUESTED)
            .bind(next.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// How many regenerations were requested so far.
    pub async fn oab_regenerations(&self) -> Result<u64> {
        Ok(self
            .dir_meta(OAB_REQUESTED)
            .await?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0))
    }

    /// Records a finished generation.
    pub async fn oab_record_generation(&self, records: u32) -> Result<()> {
        self.set_dir_meta(
            OAB_TOUCHED,
            Some(&chrono::Utc::now().timestamp().to_string()),
        )
        .await?;
        self.set_dir_meta(OAB_RECORDS, Some(&records.to_string()))
            .await
    }

    /// Notes a download of `oab.xml`, at most once an hour.
    pub async fn oab_note_requested(&self) -> Result<()> {
        let now = chrono::Utc::now().timestamp();
        let last = self
            .dir_meta(OAB_LAST_REQUESTED)
            .await?
            .and_then(|v| v.parse::<i64>().ok());
        if last.is_none_or(|l| now - l >= 3600) {
            self.set_dir_meta(OAB_LAST_REQUESTED, Some(&now.to_string()))
                .await?;
        }
        Ok(())
    }

    /// The OAB object's identity and generation statistics.
    pub async fn oab_info(&self) -> Result<OabInfo> {
        let num = |v: Option<String>| v.and_then(|v| v.parse::<i64>().ok());
        Ok(OabInfo {
            guid: self.oab_guid().await?,
            created: self
                .dir_meta_init(OAB_CREATED, &chrono::Utc::now().timestamp().to_string())
                .await?
                .parse()
                .unwrap_or(0),
            last_touched: num(self.dir_meta(OAB_TOUCHED).await?),
            last_records: num(self.dir_meta(OAB_RECORDS).await?),
            last_requested: num(self.dir_meta(OAB_LAST_REQUESTED).await?),
        })
    }
}
