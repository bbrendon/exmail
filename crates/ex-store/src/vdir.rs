//! `InternalUrl` and `ExternalUrl` of the virtual directories.
//!
//! The server serves one host name and fixed paths. A directory whose URL was never set has `https://<hostname><path>`
//! for both sides (what the server hands out on its own); `Set-*VirtualDirectory` replaces the value or, with `$null`,
//! removes it, after which the URL is left out of what clients are told, as Exchange does with a null URL
//! (`ServiceTopology`: no service of that access type). The URL is only handed out: it does not change what the server
//! listens on. Stored in `dir_meta` (`vdir.url.<key>.<side>`, an empty value is `$null`).

use crate::{Result, Store};
use std::collections::HashMap;

/// The directories with URLs, and the path of each (`New*VirtualDirectory` defaults; the EWS one is the service file).
pub const VDIR_URL_PATHS: &[(&str, &str)] = &[
    ("owa", "/owa"),
    ("ecp", "/ecp"),
    ("ews", "/EWS/Exchange.asmx"),
    ("oab", "/OAB"),
    ("mapi", "/mapi"),
    ("activesync", "/Microsoft-Server-ActiveSync"),
];

/// `ClientAccessType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VdirSide {
    Internal,
    External,
}

impl VdirSide {
    fn as_str(self) -> &'static str {
        match self {
            VdirSide::Internal => "internal",
            VdirSide::External => "external",
        }
    }
}

/// The values that were set, read once per request.
#[derive(Debug, Clone, Default)]
pub struct VdirUrls {
    set: HashMap<String, String>,
}

impl VdirUrls {
    /// The URL of one side; `None` when it was set to `$null`.
    pub fn url(&self, key: &str, side: VdirSide, hostname: &str) -> Option<String> {
        match self.set.get(&meta_key(key, side)) {
            Some(v) => (!v.is_empty()).then(|| v.clone()),
            None => VDIR_URL_PATHS.iter().find(|(k, _)| *k == key).map(|(_, p)| format!("https://{hostname}{p}")),
        }
    }

    /// The host of a URL (`Uri.Host`); the configured name as it is when the URL was never set.
    pub fn host(&self, key: &str, side: VdirSide, hostname: &str) -> Option<String> {
        match self.set.get(&meta_key(key, side)) {
            Some(v) => url::Url::parse(v).ok().and_then(|u| u.host_str().map(str::to_owned)),
            None => Some(hostname.to_owned()),
        }
    }
}

fn meta_key(key: &str, side: VdirSide) -> String {
    format!("vdir.url.{key}.{}", side.as_str())
}

impl Store {
    pub async fn vdir_urls(&self) -> Result<VdirUrls> {
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT key, value FROM dir_meta WHERE key LIKE 'vdir.url.%'")
            .fetch_all(self.pool())
            .await?;
        Ok(VdirUrls { set: rows.into_iter().collect() })
    }

    /// `None` is `$null`.
    pub async fn set_vdir_url(&self, key: &str, side: VdirSide, url: Option<&str>) -> Result<()> {
        self.set_dir_meta(&meta_key(key, side), Some(url.unwrap_or_default())).await
    }

    /// Back to the never-set state (a re-created directory).
    pub async fn reset_vdir_urls(&self, key: &str) -> Result<()> {
        for side in [VdirSide::Internal, VdirSide::External] {
            self.set_dir_meta(&meta_key(key, side), None).await?;
        }
        Ok(())
    }
}

/// An absolute URL as `System.Uri` writes it back (lower-case scheme and host, no default port); `None` when the text is
/// not one (`ADVirtualDirectorySchema.InternalUrl`/`ExternalUrl`: `UriKindConstraint` Absolute).
pub fn parse_vdir_url(text: &str) -> Option<url::Url> {
    url::Url::parse(text).ok()
}
