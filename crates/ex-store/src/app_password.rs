//! Per-device app passwords (see migration 0033). The store only keeps the hashes and the scoping; generating
//! and checking secrets is ex-auth's job.

use crate::{Error, Result, Store};

/// The protocols an app password can be limited to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppProtocol {
    ActiveSync,
    Ews,
    Imap,
    Pop,
    Smtp,
    Mapi,
    Autodiscover,
    Owa,
}

impl AppProtocol {
    pub const ALL: [AppProtocol; 8] = [
        Self::ActiveSync,
        Self::Ews,
        Self::Imap,
        Self::Pop,
        Self::Smtp,
        Self::Mapi,
        Self::Autodiscover,
        Self::Owa,
    ];
    /// What a new app password may be used for unless said otherwise: everything but OWA (which signs in
    /// through the identity provider).
    pub const DEFAULT: [AppProtocol; 7] = [
        Self::ActiveSync,
        Self::Ews,
        Self::Imap,
        Self::Pop,
        Self::Smtp,
        Self::Mapi,
        Self::Autodiscover,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ActiveSync => "activesync",
            Self::Ews => "ews",
            Self::Imap => "imap",
            Self::Pop => "pop",
            Self::Smtp => "smtp",
            Self::Mapi => "mapi",
            Self::Autodiscover => "autodiscover",
            Self::Owa => "owa",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|p| p.as_str().eq_ignore_ascii_case(s.trim()))
    }
}

#[derive(Debug, Clone)]
pub struct AppPasswordRow {
    pub id: i64,
    pub account_id: i64,
    pub label: String,
    /// Argon2 hash of the normalised secret. Never log it.
    pub hash: String,
    /// NT hashes (16 bytes each) of the accepted spellings of the secret, concatenated. Never log them.
    pub nt_hashes: Vec<u8>,
    pub protocols: Vec<AppProtocol>,
    pub created: i64,
    pub last_used: Option<i64>,
    pub last_ip: Option<String>,
    pub revoked: Option<i64>,
}

impl AppPasswordRow {
    pub fn allows(&self, p: AppProtocol) -> bool {
        self.protocols.contains(&p)
    }
    pub fn nt_hash_list(&self) -> Vec<[u8; 16]> {
        self.nt_hashes.as_chunks::<16>().0.to_vec()
    }
}

type Raw = (
    i64,
    i64,
    String,
    String,
    Vec<u8>,
    String,
    i64,
    Option<i64>,
    Option<String>,
    Option<i64>,
);

fn row(r: Raw) -> AppPasswordRow {
    AppPasswordRow {
        id: r.0,
        account_id: r.1,
        label: r.2,
        hash: r.3,
        nt_hashes: r.4,
        protocols: r.5.split(',').filter_map(AppProtocol::parse).collect(),
        created: r.6,
        last_used: r.7,
        last_ip: r.8,
        revoked: r.9,
    }
}

impl Store {
    /// Adds an app password; returns its id.
    pub async fn add_app_password(
        &self,
        account_id: i64,
        label: &str,
        hash: &str,
        nt_hashes: &[u8],
        protocols: &[AppProtocol],
    ) -> Result<i64> {
        let list = protocols
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let now = unix_now();
        let mut tx = self.begin_write().await?;
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO app_password (account_id, label, hash, nt_hashes, protocols, created) VALUES (?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(account_id)
        .bind(label)
        .bind(hash)
        .bind(nt_hashes)
        .bind(list)
        .bind(now)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// All app passwords of a mailbox, revoked ones included, oldest first.
    pub async fn app_passwords(&self, account_id: i64) -> Result<Vec<AppPasswordRow>> {
        let rows: Vec<Raw> =
            sqlx::query_as("SELECT id, account_id, label, hash, nt_hashes, protocols, created, last_used, last_ip, revoked FROM app_password WHERE account_id = ? ORDER BY id")
                .bind(account_id)
                .fetch_all(self.pool())
                .await?;
        Ok(rows.into_iter().map(row).collect())
    }

    /// The app passwords that can still sign in.
    pub async fn active_app_passwords(&self, account_id: i64) -> Result<Vec<AppPasswordRow>> {
        let rows: Vec<Raw> = sqlx::query_as(
            "SELECT id, account_id, label, hash, nt_hashes, protocols, created, last_used, last_ip, revoked FROM app_password WHERE account_id = ? AND revoked IS NULL ORDER BY id",
        )
        .bind(account_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows.into_iter().map(row).collect())
    }

    /// Revokes an app password of this mailbox. `NotFound` if there is none (or it is already revoked).
    pub async fn revoke_app_password(&self, account_id: i64, id: i64) -> Result<()> {
        let mut tx = self.begin_write().await?;
        let n = sqlx::query("UPDATE app_password SET revoked = ? WHERE id = ? AND account_id = ? AND revoked IS NULL")
            .bind(unix_now())
            .bind(id)
            .bind(account_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// Records a successful sign-in.
    pub async fn touch_app_password(&self, id: i64, ip: Option<&str>) -> Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query("UPDATE app_password SET last_used = ?, last_ip = ? WHERE id = ?")
            .bind(unix_now())
            .bind(ip)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
