//! The per-mailbox protocol switches of `Set-CASMailbox` that the servers enforce: ActiveSync, Outlook on the web, OWA for
//! Devices, the Exchange admin center, MAPI and the Exchange Web Services access settings (POP3 and IMAP4 are in
//! [`crate::popimap`]).
//!
//!
//! Storage: the account setting `casmailbox.client`. Only what differs from the default is kept, so a mailbox nobody has
//! set a switch on has no row; older builds ignore it. A row that cannot be read or parsed is an error, never a default:
//! the request fails, as Exchange's does when the directory lookup fails.

use ex_store::{Loaded, Shape, Store};
use serde::{Deserialize, Serialize};

const KEY: &str = "casmailbox.client";

/// `EwsApplicationAccessPolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EwsAccessPolicy {
    EnforceAllowList,
    EnforceBlockList,
}

impl EwsAccessPolicy {
    pub const NAMES: [&'static str; 2] = ["EnforceAllowList", "EnforceBlockList"];
    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize]
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Switches {
    pub active_sync: bool,
    pub owa: bool,
    pub owa_for_devices: bool,
    pub ecp: bool,
    pub mapi: bool,
    pub ews_enabled: Option<bool>,
    pub ews_allow_outlook: Option<bool>,
    pub ews_allow_mac_outlook: Option<bool>,
    pub ews_allow_entourage: Option<bool>,
    pub ews_access_policy: Option<EwsAccessPolicy>,
    pub ews_exceptions: Vec<String>,
}

impl Default for Switches {
    fn default() -> Self {
        Switches {
            active_sync: true,
            owa: true,
            owa_for_devices: true,
            ecp: true,
            mapi: true,
            ews_enabled: None,
            ews_allow_outlook: None,
            ews_allow_mac_outlook: None,
            ews_allow_entourage: None,
            ews_access_policy: None,
            ews_exceptions: Vec::new(),
        }
    }
}

impl Switches {
    /// Whether the authenticated caller may use Exchange Web Services with this `User-Agent`.
    pub fn ews_allowed(&self, user_agent: &str) -> bool {
        if self.ews_enabled == Some(false) {
            return user_agent.contains("OutlookGroupsAppService");
        }
        let by_client = if user_agent.contains("Microsoft Office Outlook")
            || user_agent.contains("Microsoft Outlook")
        {
            self.ews_allow_outlook
        } else if user_agent.contains("MacOutlook") {
            self.ews_allow_mac_outlook
        } else if user_agent.contains("Microsoft-Entourage") {
            self.ews_allow_entourage
        } else {
            None
        };
        if let Some(v) = by_client {
            return v;
        }
        // A directory attribute without values is an empty
        // collection, not null: an allow list without entries admits nobody.
        match self.ews_access_policy {
            None => true,
            Some(policy) => {
                let listed = self.ews_exceptions.iter().any(|p| user_agent_matches(p, user_agent));
                listed == (policy == EwsAccessPolicy::EnforceAllowList)
            }
        }
    }
}

fn user_agent_matches(pattern: &str, user_agent: &str) -> bool {
    if pattern == "*" || pattern == "**" {
        return true;
    }
    if let Some(rest) = pattern.strip_prefix('*') {
        let found = match rest.strip_suffix('*') {
            Some(mid) => user_agent.contains(mid),
            None => user_agent.ends_with(rest),
        };
        return !user_agent.is_empty() && found;
    }
    if let Some(start) = pattern.strip_suffix('*') {
        return !user_agent.is_empty() && user_agent.starts_with(start);
    }
    pattern.to_lowercase() == user_agent.to_lowercase()
}

pub async fn load(store: &Store, account_id: i64) -> Result<Switches, ex_store::Error> {
    match store.get_config(account_id, KEY).await? {
        None => Ok(Switches::default()),
        Some(v) => Ok(serde_json::from_value(v)?),
    }
}

/// The switches, to be changed and given to [`save`].
pub async fn edit(store: &Store, account_id: i64) -> Result<Loaded<Switches>, ex_store::Error> {
    Ok(Loaded::read(load(store, account_id).await?))
}

/// Stores the switches this writer changed; one another writer set meanwhile stays (a protocol that was turned off is
/// not turned on again by it).
pub async fn save(store: &Store, account_id: i64, s: &Loaded<Switches>) -> Result<(), ex_store::Error> {
    store.save_config(account_id, KEY, s, Shape::Record(&[]), Some(&Switches::default())).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_set_allows_everything() {
        let s = Switches::default();
        for ua in ["", "python", "Microsoft Office Outlook 16", "MacOutlook/1", "Microsoft-Entourage/13"] {
            assert!(s.ews_allowed(ua), "{ua}");
        }
        assert!(s.active_sync && s.owa && s.owa_for_devices && s.ecp && s.mapi);
    }

    #[test]
    fn ews_order_of_tests() {
        let mut s = Switches { ews_enabled: Some(false), ews_allow_outlook: Some(true), ..Switches::default() };
        assert!(!s.ews_allowed("Microsoft Outlook"));
        assert!(s.ews_allowed("x OutlookGroupsAppService y"));
        s.ews_enabled = Some(true);
        s.ews_allow_outlook = Some(false);
        assert!(!s.ews_allowed("Microsoft Office Outlook 16.0"));
        assert!(s.ews_allowed("python"));
        s.ews_access_policy = Some(EwsAccessPolicy::EnforceAllowList);
        assert!(!s.ews_allowed("python"));
        s.ews_exceptions = vec!["Py*".into()];
        assert!(s.ews_allowed("Pyx"));
        assert!(!s.ews_allowed("python"));
        s.ews_access_policy = Some(EwsAccessPolicy::EnforceBlockList);
        s.ews_exceptions = vec!["*thon".into()];
        assert!(!s.ews_allowed("python"));
        assert!(s.ews_allowed("curl"));
        // a per-client switch that is set decides before the list
        s.ews_allow_mac_outlook = Some(true);
        s.ews_exceptions = vec!["*".into()];
        assert!(s.ews_allowed("MacOutlook"));
    }
}
