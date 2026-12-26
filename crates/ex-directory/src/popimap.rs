//! The settings of the POP3 and IMAP4 services: the server-wide object (`Get-PopSettings`, `Get-ImapSettings`) and the
//! per-mailbox switches of `Get-CASMailbox` / `Set-CASMailbox`. The cmdlets write them; `ex-pop` and `ex-imap` read them
//! when a connection starts, so a change is seen by the next connection without a restart.
//!
//!
//! Storage: the server object is one JSON document in the directory settings (`dir_meta`), only the fields that differ
//! from the defaults; the mailbox switches are the account setting `casmailbox.popimap` (`account_config`).

use ex_store::{Loaded, Shape};
use ex_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Which of the two services.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Protocol {
    Pop,
    Imap,
}

impl Protocol {
    fn key(self) -> &'static str {
        match self {
            Protocol::Pop => "popimap.pop",
            Protocol::Imap => "popimap.imap",
        }
    }

    /// `POP3` / `IMAP4`, the `ProtocolName` of the settings object.
    pub fn name(self) -> &'static str {
        match self {
            Protocol::Pop => "POP3",
            Protocol::Imap => "IMAP4",
        }
    }

    /// The text the service says in its greeting when `Banner` was never changed.
    pub fn default_banner(self) -> &'static str {
        match self {
            Protocol::Pop => "The Microsoft Exchange POP3 service is ready.",
            Protocol::Imap => "The Microsoft Exchange IMAP4 service is ready.",
        }
    }
}

/// `LoginOptions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoginType {
    PlainTextLogin = 1,
    PlainTextAuthentication = 2,
    SecureLogin = 3,
}

impl LoginType {
    pub const NAMES: [&'static str; 3] =
        ["PlainTextLogin", "PlainTextAuthentication", "SecureLogin"];

    /// The number the services compare (`(int)LoginType`).
    pub fn level(self) -> u8 {
        self as u8
    }

    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize - 1]
    }

    pub fn parse(s: &str) -> Option<LoginType> {
        match Self::NAMES
            .iter()
            .position(|n| n.eq_ignore_ascii_case(s.trim()))?
        {
            0 => Some(LoginType::PlainTextLogin),
            1 => Some(LoginType::PlainTextAuthentication),
            _ => Some(LoginType::SecureLogin),
        }
    }
}

/// `MimeTextFormat` names, by value.
pub const MIME_FORMATS: [&str; 7] = [
    "TextOnly",
    "HtmlOnly",
    "HtmlAndTextAlternative",
    "TextEnrichedOnly",
    "TextEnrichedAndTextAlternative",
    "BestBodyFormat",
    "Tnef",
];
/// `CalendarItemRetrievalOptions` names, by value.
pub const CALENDAR_OPTIONS: [&str; 4] = ["iCalendar", "intranetUrl", "InternetUrl", "Custom"];
/// `BestBodyFormat`.
pub const BEST_BODY_FORMAT: u8 = 5;

/// The server-wide settings of one service, with Exchange's defaults for what was never set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerSettings {
    pub banner: String,
    pub login_type: LoginType,
    /// `AuthenticatedConnectionTimeout`, seconds (30 to 86400).
    pub authenticated_timeout: u64,
    /// `PreAuthenticatedConnectionTimeout`, seconds (30 to 3600).
    pub preauth_timeout: u64,
    pub max_connections: i32,
    /// Connections from one address that have not logged on yet.
    pub max_connection_from_single_ip: i32,
    pub max_connections_per_user: i32,
    /// `MessageRetrievalMimeFormat`, index into [`MIME_FORMATS`].
    pub mime_format: u8,
    /// `CalendarItemRetrievalOption`, index into [`CALENDAR_OPTIONS`].
    pub calendar_option: u8,
    pub enable_exact_rfc822_size: bool,
    pub suppress_read_receipt: bool,
    /// POP only: `MessageRetrievalSortOrder` is `Ascending` (the default: the PopImapFlags bit is not set).
    pub sort_ascending: bool,
}

impl ServerSettings {
    /// The schema defaults.
    pub fn defaults(p: Protocol) -> ServerSettings {
        ServerSettings {
            banner: p.default_banner().to_owned(),
            login_type: LoginType::SecureLogin,
            authenticated_timeout: 1800,
            preauth_timeout: 60,
            max_connections: i32::MAX,
            max_connection_from_single_ip: i32::MAX,
            max_connections_per_user: 16,
            mime_format: BEST_BODY_FORMAT,
            calendar_option: 0,
            enable_exact_rfc822_size: false,
            suppress_read_receipt: false,
            sort_ascending: true,
        }
    }

    /// What the service acts on now: the stored fields over the defaults. An unreadable setting is a default.
    pub async fn load(store: &Store, p: Protocol) -> ServerSettings {
        let mut v = serde_json::to_value(Self::defaults(p)).unwrap_or(Value::Null);
        if let Ok(Some(text)) = store.dir_meta(p.key()).await
            && let (Ok(Value::Object(stored)), Some(base)) =
                (serde_json::from_str::<Value>(&text), v.as_object_mut())
        {
            for (k, val) in stored {
                if base.contains_key(&k) {
                    base.insert(k, val);
                }
            }
        }
        serde_json::from_value(v).unwrap_or_else(|_| Self::defaults(p))
    }

    /// The settings, to be changed and given to [`ServerSettings::save`].
    pub async fn edit(store: &Store, p: Protocol) -> Loaded<ServerSettings> {
        Loaded::new(Self::load(store, p).await, &Self::defaults(p))
    }

    /// Stores the changes (of the settings only what differs from the defaults is kept).
    pub async fn save(settings: &Loaded<ServerSettings>, store: &Store, p: Protocol) -> Result<(), ex_store::Error> {
        let Value::Object(base) = serde_json::to_value(Self::defaults(p)).unwrap_or_default() else { return Ok(()) };
        store
            .update_dir_meta(p.key(), |current| {
                let stored = current.and_then(|t| serde_json::from_str::<Value>(&t).ok());
                let mut now = base.clone();
                for (k, v) in stored.as_ref().and_then(Value::as_object).into_iter().flatten() {
                    if now.contains_key(k) {
                        now.insert(k.clone(), v.clone());
                    }
                }
                let now = serde_json::from_value(Value::Object(now)).unwrap_or_else(|_| Self::defaults(p));
                let Value::Object(merged) = serde_json::to_value(settings.merged_with(now, Shape::Record(&[]))?)? else { return Ok(None) };
                let diff: Map<String, Value> = merged.into_iter().filter(|(k, v)| base.get(k) != Some(v)).collect();
                Ok(Some((!diff.is_empty()).then(|| Value::Object(diff).to_string())))
            })
            .await
    }
}

/// One mailbox's switches for one service (`CASMailbox.PopEnabled`, `PopUseProtocolDefaults`, ...).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserSettings {
    pub enabled: bool,
    pub use_protocol_defaults: bool,
    pub messages_retrieval_mime_format: u8,
    pub enable_exact_rfc822_size: bool,
    pub suppress_read_receipt: bool,
    pub force_ical_for_calendar_retrieval_option: bool,
}

impl Default for UserSettings {
    // PopForceICalForCalendarRetrievalOption (the defaults of the calculated properties).
    fn default() -> Self {
        UserSettings {
            enabled: true,
            use_protocol_defaults: true,
            messages_retrieval_mime_format: BEST_BODY_FORMAT,
            enable_exact_rfc822_size: false,
            suppress_read_receipt: false,
            force_ical_for_calendar_retrieval_option: false,
        }
    }
}

const USER_KEY: &str = "casmailbox.popimap";

impl UserSettings {
    /// The stored switches of a mailbox for `p`; a mailbox that has none has the defaults.
    pub async fn load(
        store: &Store,
        account_id: i64,
        p: Protocol,
    ) -> Result<UserSettings, ex_store::Error> {
        Ok(Self::load_both(store, account_id).await?.get(p).clone())
    }

    pub async fn load_both(store: &Store, account_id: i64) -> Result<Both, ex_store::Error> {
        Ok(store
            .get_config(account_id, USER_KEY)
            .await?
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default())
    }

    /// The switches of both services, to be changed and given to [`UserSettings::save_both`].
    pub async fn edit_both(store: &Store, account_id: i64) -> Result<Loaded<Both>, ex_store::Error> {
        Ok(Loaded::read(Self::load_both(store, account_id).await?))
    }

    pub async fn save_both(
        store: &Store,
        account_id: i64,
        both: &Loaded<Both>,
    ) -> Result<(), ex_store::Error> {
        const EACH: Shape = Shape::Record(&[]);
        store.save_config(account_id, USER_KEY, both, Shape::Record(&[("pop", EACH), ("imap", EACH)]), None).await
    }
}

/// The switches of both services of one mailbox.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Both {
    pub pop: UserSettings,
    pub imap: UserSettings,
}

impl Both {
    pub fn get(&self, p: Protocol) -> &UserSettings {
        match p {
            Protocol::Pop => &self.pop,
            Protocol::Imap => &self.imap,
        }
    }

    pub fn get_mut(&mut self, p: Protocol) -> &mut UserSettings {
        match p {
            Protocol::Pop => &mut self.pop,
            Protocol::Imap => &mut self.imap,
        }
    }
}

/// Whether the mailbox may use the service. The logon stops here before anything else is looked at.
pub async fn protocol_enabled(
    store: &Store,
    account_id: i64,
    p: Protocol,
) -> Result<bool, ex_store::Error> {
    Ok(UserSettings::load(store, account_id, p).await?.enabled)
}

// ------------------------------------------------------------------------------------------ connection limits

/// What the connection limits count, shared by all listeners of the service.
#[derive(Default)]
pub struct Limits {
    /// Connections open (`VirtualServer.sessions.Count`).
    total: AtomicUsize,
    /// Connections per client address that have not logged on (`ProtocolSession.unauthenticatedConnectionsPerIp`).
    unauth_by_ip: Mutex<HashMap<IpAddr, usize>>,
    /// Logged-on connections per user (`ResponseFactory.connectionsPerUser`).
    by_user: Mutex<HashMap<i64, usize>>,
}

impl Limits {
    /// The limits of the service of this server; the plain and the implicit TLS listener count together
    /// (One `VirtualServer` per service).
    pub fn shared(data_dir: &std::path::Path) -> Arc<Limits> {
        static ALL: std::sync::OnceLock<Mutex<HashMap<std::path::PathBuf, Arc<Limits>>>> =
            std::sync::OnceLock::new();
        let mut m = ALL
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        m.entry(data_dir.to_path_buf()).or_default().clone()
    }
}

/// One connection's share of [`Limits`]; whatever it holds is given back when the connection ends.
pub struct Slot {
    limits: Arc<Limits>,
    unauth_ip: Option<IpAddr>,
    user: Option<i64>,
}

impl Slot {
    /// Counts a new connection.
    pub fn new(limits: Arc<Limits>) -> Slot {
        limits.total.fetch_add(1, Ordering::SeqCst);
        Slot {
            limits,
            unauth_ip: None,
            user: None,
        }
    }

    pub fn total(&self) -> usize {
        self.limits.total.load(Ordering::SeqCst)
    }

    /// Counts the connection as not logged on; false when `max` connections from `ip` are already waiting.
    pub fn add_unauth(&mut self, ip: IpAddr, max: usize) -> bool {
        let mut m = self
            .limits
            .unauth_by_ip
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let n = m.entry(ip).or_insert(0);
        *n += 1;
        self.unauth_ip = Some(ip);
        *n <= max
    }

    /// The logon succeeded: the connection no longer counts as waiting.
    pub fn authenticated(&mut self) {
        if let Some(ip) = self.unauth_ip.take() {
            self.release_ip(ip);
        }
    }

    fn release_ip(&self, ip: IpAddr) {
        let mut m = self
            .limits
            .unauth_by_ip
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(n) = m.get_mut(&ip) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                m.remove(&ip);
            }
        }
    }

    /// Counts a logged-on connection of `user`; false when the user already has `max`.
    pub fn add_user(&mut self, user: i64, max: usize) -> bool {
        let mut m = self
            .limits
            .by_user
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let n = m.entry(user).or_insert(0);
        if *n >= max {
            return false;
        }
        *n += 1;
        self.user = Some(user);
        true
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.limits.total.fetch_sub(1, Ordering::SeqCst);
        if let Some(ip) = self.unauth_ip.take() {
            self.release_ip(ip);
        }
        if let Some(u) = self.user.take() {
            let mut m = self
                .limits
                .by_user
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(n) = m.get_mut(&u) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    m.remove(&u);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_type_names() {
        assert_eq!(
            LoginType::parse("securelogin"),
            Some(LoginType::SecureLogin)
        );
        assert_eq!(LoginType::SecureLogin.level(), 3);
        assert_eq!(LoginType::PlainTextLogin.name(), "PlainTextLogin");
        assert_eq!(LoginType::parse("x"), None);
    }
}
