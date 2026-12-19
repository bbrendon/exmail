//! Modern authentication settings: Auth Servers, Authentication Policies and the organization settings that go
//! with them (`OAuth2ClientProfileEnabled`, `DefaultAuthenticationPolicy`).
//!
//! Exchange keeps them in Active Directory (`msExchAuthAuthServer` under `CN=Auth Servers,CN=Auth Configuration`,
//! `msExchAuthPolicy`, the organization object); exmail keeps them as JSON documents in `dir_meta`. The cmdlets write,
//! the OAuth validator (`ex_auth::oauth`) reads. Every write moves a revision that readers poll, so a change made by
//! another process is noticed without a restart.

use crate::{Error, Result, Store};
use serde::{Deserialize, Serialize};

const AUTH_SERVERS: &str = "oauth.auth_servers";
const AUTH_POLICIES: &str = "oauth.auth_policies";
const ORG: &str = "oauth.org";
const REVISION: &str = "oauth.rev";

/// An RSA public key from an OpenID Connect JWKS (`RsaKeyModulusExponent`): base64url `e`, `n` and the `kid`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RsaKeyRec {
    pub exponent: String,
    pub modulus: String,
    #[serde(default)]
    pub kid: String,
}

/// An `AuthServer` (`AuthServerSchema`). Strings are empty when unset, as in AD.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AuthServerRec {
    pub name: String,
    /// `AuthServerType` by name (`ADFS`, `AzureAD`, `MicrosoftACS`, ...).
    pub ty: String,
    pub enabled: bool,
    pub is_default_authorization_endpoint: bool,
    pub issuer_identifier: String,
    pub realm: String,
    pub application_identifier: String,
    pub auth_metadata_url: String,
    pub authorization_endpoint: String,
    pub token_issuing_endpoint: String,
    pub domain_names: Vec<String>,
    /// `CertificateDataRaw` as base64 (`CertificateStrings`): the signing certificates, DER.
    pub certificates: Vec<String>,
    /// `RsaKeyModulusExponents`.
    pub rsa_keys: Vec<RsaKeyRec>,
    pub graph_base_url: String,
    /// Unix seconds, `WhenCreated`.
    pub created: i64,
}

/// An `ADAuthPolicy`. `flags` is `AuthPolicyFlags` (`msExchProvisioningFlags`): a set bit ALLOWS the protocol
/// (`BasicAuthPolicyApplicationMapper`: bits 1..16384 for basic auth, `ModernAuthPolicyApplicationMapper`: bits
/// 65536.. for modern auth), so `-1` (all ones, the default) blocks nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthPolicyRec {
    pub name: String,
    pub flags: i32,
    pub created: i64,
}

/// The eight protocols of `New-AuthenticationPolicy`: `(name in BlockLegacyAuth<name>, basic-auth mask, modern-auth mask)`.
pub const AUTH_POLICY_PROTOCOLS: [(&str, i32, i32); 8] = [
    ("ActiveSync", 1, 65536),
    ("Autodiscover", 2, 131072),
    ("Imap", 4, 262144),
    ("Mapi", 16, 1048576),
    ("OfflineAddressBook", 32, 2097152),
    ("Pop", 128, 8388608),
    ("Rpc", 4096, 268435456),
    ("WebServices", 32768, i32::MIN),
];

impl AuthPolicyRec {
    /// `ADAuthPolicy.BlockLegacyAuth<protocol>`: the basic-auth bit is clear.
    pub fn block_legacy(&self, protocol: &str) -> bool {
        AUTH_POLICY_PROTOCOLS
            .iter()
            .find(|p| p.0 == protocol)
            .is_some_and(|p| self.flags & p.1 == 0)
    }
    /// `ADAuthPolicy.BlockModernAuth<protocol>`.
    pub fn block_modern(&self, protocol: &str) -> bool {
        AUTH_POLICY_PROTOCOLS
            .iter()
            .find(|p| p.0 == protocol)
            .is_some_and(|p| self.flags & p.2 == 0)
    }
    pub fn set_block_legacy(&mut self, protocol: &str, block: bool) {
        if let Some(p) = AUTH_POLICY_PROTOCOLS.iter().find(|p| p.0 == protocol) {
            if block {
                self.flags &= !p.1
            } else {
                self.flags |= p.1
            }
        }
    }
    pub fn set_block_modern(&mut self, protocol: &str, block: bool) {
        if let Some(p) = AUTH_POLICY_PROTOCOLS.iter().find(|p| p.0 == protocol) {
            if block {
                self.flags &= !p.2
            } else {
                self.flags |= p.2
            }
        }
    }
}

/// The organization settings the OAuth code needs (`OrganizationSchema`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OAuthOrgRec {
    /// `OAuth2ClientProfileEnabled` (`OrganizationFlags2` bit 18). Off in a fresh Exchange SE (observed on the lab).
    pub oauth2_client_profile_enabled: bool,
    /// `DefaultAuthenticationPolicy`: the name of an authentication policy.
    pub default_authentication_policy: Option<String>,
}

impl Store {
    async fn oauth_doc<T: serde::de::DeserializeOwned + Default>(&self, key: &str) -> Result<T> {
        match self.dir_meta(key).await? {
            Some(json) => {
                serde_json::from_str(&json).map_err(|e| Error::Invalid(format!("{key}: {e}")))
            }
            None => Ok(T::default()),
        }
    }

    async fn oauth_put<T: Serialize>(&self, key: &str, value: &T, empty: bool) -> Result<()> {
        let json = serde_json::to_string(value).map_err(|e| Error::Invalid(e.to_string()))?;
        self.set_dir_meta(key, if empty { None } else { Some(&json) })
            .await?;
        self.bump_oauth_revision().await
    }

    async fn bump_oauth_revision(&self) -> Result<()> {
        // `<random>:<counter>`: the random part is made once per store, so two stores never share a revision
        // (readers cache by it) and any write, by any process, changes it.
        let cur = self.oauth_revision().await?;
        let (tag, n) = match cur.split_once(':') {
            Some((t, n)) => (t.to_owned(), n.parse::<u64>().unwrap_or(0)),
            None => {
                use std::hash::{BuildHasher, Hasher};
                (
                    format!(
                        "{:016x}",
                        std::collections::hash_map::RandomState::new()
                            .build_hasher()
                            .finish()
                    ),
                    0,
                )
            }
        };
        self.set_dir_meta(REVISION, Some(&format!("{tag}:{}", n.wrapping_add(1))))
            .await
    }

    /// Changes whenever an Auth Server, policy or organization setting is written (by any process); empty while
    /// nothing was ever written.
    pub async fn oauth_revision(&self) -> Result<String> {
        Ok(self.dir_meta(REVISION).await?.unwrap_or_default())
    }

    pub async fn auth_servers(&self) -> Result<Vec<AuthServerRec>> {
        self.oauth_doc(AUTH_SERVERS).await
    }

    pub async fn set_auth_servers(&self, servers: &[AuthServerRec]) -> Result<()> {
        self.oauth_put(AUTH_SERVERS, &servers, servers.is_empty())
            .await
    }

    pub async fn auth_policies(&self) -> Result<Vec<AuthPolicyRec>> {
        self.oauth_doc(AUTH_POLICIES).await
    }

    pub async fn set_auth_policies(&self, policies: &[AuthPolicyRec]) -> Result<()> {
        self.oauth_put(AUTH_POLICIES, &policies, policies.is_empty())
            .await
    }

    pub async fn oauth_org(&self) -> Result<OAuthOrgRec> {
        self.oauth_doc(ORG).await
    }

    pub async fn set_oauth_org(&self, org: &OAuthOrgRec) -> Result<()> {
        self.oauth_put(ORG, org, *org == OAuthOrgRec::default())
            .await
    }

    /// The authentication policy assigned to a mailbox (`ADUser.AuthenticationPolicy`), by policy name.
    pub async fn user_auth_policy(&self, account_id: i64) -> Result<Option<String>> {
        Ok(self
            .get_config(account_id, "authentication_policy")
            .await?
            .and_then(|v| v.as_str().map(str::to_owned)))
    }

    /// Assigns (or with `None` clears) the authentication policy of a mailbox. Moves the revision so readers
    /// that cache policies notice.
    pub async fn set_user_auth_policy(&self, account_id: i64, policy: Option<&str>) -> Result<()> {
        let v = policy.map(|p| serde_json::Value::String(p.to_owned()));
        self.set_config(account_id, "authentication_policy", v.as_ref())
            .await?;
        self.bump_oauth_revision().await
    }
}
