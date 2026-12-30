//! OAuth 2.0 bearer tokens (modern authentication): validates `Authorization: Bearer <JWT>` the way Exchange's
//! `Microsoft.Exchange.Security.OAuth` does, against the Auth Servers configured with `New-AuthServer`.
//!
//! A parse error therefore comes before any validator, and the signature is checked before the lifetime.
//!
//! What is accepted: V1 delegated tokens (`ver` 1.0 with `scp`) from an enabled Auth Server of type AD FS, Azure AD,
//! Microsoft ACS, Google ID token or Substrate STS. The mailbox is found by the `smtp` (or `email`) claim. App-only
//! tokens, ID tokens, guest tokens and S2S tokens are refused with the error Exchange gives for a profile that does not
//! apply to the protocol.
//!
//! Deviations from Exchange, deliberate:
//! - The mailbox is found by e-mail address only. Exchange resolves `primarysid` / `onprem_sid` first; exmail has no
//!   security identifiers, so a valid SID claim finds no user (6001), as it does in Exchange when the SID is unknown
//!   (Exchange does not fall back to the address either). An invalid SID string is 6013 as in Exchange.
//! - Signing keys are refreshed from the metadata URL with the server certificate validated (Exchange's
//!   `OnlineCertificateProvider` trusts any certificate).
//! - Not modelled: multi-tenancy, partner applications, S2S/ACS app tokens, Conditional Access, substrate POP.

use aws_lc_rs::{rsa::PublicKeyComponents, signature};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64URL};
use ex_core::Protocol;
use ex_directory::oauth::{http::FetchOptions, metadata::fetch_signing_keys};
use ex_store::{Account, AuthPolicyRec, AuthServerRec, OAuthOrgRec, RsaKeyRec, Store};
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Longest token read (Exchange reads whatever the header holds; real tokens are 1-4 KiB).
pub const MAX_TOKEN_LEN: usize = 16 * 1024;
/// `ApplicationId` of Exchange as an OAuth resource (`AuthConfig.ServiceName` default).
pub const APPLICATION_ID: &str = "00000002-0000-0ff1-ce00-000000000000";
/// Clock skew of `LifetimeValidator`.
const SKEW: i64 = 5 * 60;
/// `OnlineCertificateProvider`: how often keys are fetched again.
const REFRESH_INTERVAL: i64 = 24 * 3600;

// ---------------------------------------------------------------------------------------------------- errors

/// `OAuthErrorCategory`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum Category {
    InvalidSignature = 2000000,
    InvalidToken = 2000001,
    InvalidLifetime = 2000002,
    InvalidResource = 2000003,
    InvalidTenant = 2000004,
    InvalidUser = 2000005,
    InvalidClient = 2000006,
    InternalError = 2000007,
    InvalidGrant = 2000008,
    InvalidIssuer = 2000009,
    InvalidRequest = 2000013,
    OAuthNotAvailable = 4000000,
}

impl Category {
    /// The name in `x-ms-diagnostics` (`MSDiagnosticsHeader.ErrorMapping`).
    pub fn name(self) -> &'static str {
        match self {
            Category::InvalidSignature => "invalid_signature",
            Category::InvalidToken => "invalid_token",
            Category::InvalidLifetime => "invalid_lifetime",
            Category::InvalidResource => "invalid_resource",
            Category::InvalidTenant => "invalid_tenant",
            Category::InvalidUser => "invalid_user",
            Category::InvalidClient => "invalid_client",
            Category::InternalError => "internal_error",
            Category::InvalidGrant => "invalid_grant",
            Category::InvalidIssuer => "invalid_issuer",
            Category::InvalidRequest => "invalid_request",
            Category::OAuthNotAvailable => "oauth_not_available",
        }
    }
}

/// A token Exchange refuses. `code` is the `OAuthErrors` value (absent for the library's own `Jwt1xxxx` messages).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{description}")]
pub struct OAuthError {
    pub code: Option<u32>,
    pub category: Category,
    pub description: String,
}

impl OAuthError {
    fn new(code: u32, description: impl Into<String>) -> Self {
        // `OAuthErrorsUtil.GetErrorCategory`: 2000000 + code / 1000 - 1.
        let category = match code / 1000 {
            1 => Category::InvalidSignature,
            2 => Category::InvalidToken,
            3 => Category::InvalidLifetime,
            4 => Category::InvalidResource,
            5 => Category::InvalidTenant,
            6 => Category::InvalidUser,
            7 => Category::InvalidClient,
            8 => Category::InternalError,
            9 => Category::InvalidGrant,
            10 => Category::InvalidIssuer,
            14 => Category::InvalidRequest,
            _ => Category::InvalidToken,
        };
        OAuthError {
            code: Some(code),
            category,
            description: description.into(),
        }
    }

    /// An error of the token library: no `OAuthErrors` code, category and text only.
    fn library(category: Category, description: impl Into<String>) -> Self {
        OAuthError {
            code: None,
            category,
            description: description.into(),
        }
    }

    fn missing_claim(name: &str) -> Self {
        Self::new(
            2001,
            format!("The token is missing the claim type '{name}'."),
        )
    }

    /// The status of the response (`OAuthHttpModule.DoFullAuth`): 401, except internal errors.
    pub fn status(&self) -> u16 {
        if self.category == Category::InternalError {
            500
        } else {
            401
        }
    }

    /// The `x-ms-diagnostics` header value (`MSDiagnosticsHeader.GenerateDiagnosticsString`).
    pub fn diagnostics(&self) -> String {
        diagnostics(self.category, &self.description)
    }
}

/// `MSDiagnosticsHeader.GenerateDiagnosticsString`.
pub fn diagnostics(category: Category, description: &str) -> String {
    if description.is_empty() {
        format!("{};error_category=\"{}\"", category as i32, category.name())
    } else {
        format!(
            "{};reason=\"{description}\";error_category=\"{}\"",
            category as i32,
            category.name()
        )
    }
}

fn internal(e: impl std::fmt::Display) -> OAuthError {
    tracing::error!(error = %e, "OAuth validation failed internally");
    OAuthError::library(Category::InternalError, "")
}

// ---------------------------------------------------------------------------------------------------- challenge

/// The kind of an Auth Server for the `issuer_kind` challenge parameter (`IssuerKind`).
fn issuer_kind(ty: &str) -> &'static str {
    match ty {
        "MicrosoftACS" => "ACS",
        "AzureAD" => "AzureAD",
        "ADFS" => "ADFS",
        "GoogleIdToken" => "Google",
        _ => "SubstrateSts",
    }
}

/// The `WWW-Authenticate: Bearer ...` value Exchange sends so a client starts OAuth, or `None` when no Auth Server is
/// enabled (then Exchange sends no Bearer challenge and nothing changes). `long` is the form with the authorization
/// endpoint of the one default server (`ChallengeResponseStringWithClientProfileEnabled`).
pub fn build_challenge(servers: &[AuthServerRec], long: bool) -> Option<String> {
    let enabled: Vec<&AuthServerRec> = servers
        .iter()
        .filter(|s| s.enabled && is_trusted_type(&s.ty))
        .collect();
    if enabled.is_empty() {
        return None;
    }
    let mut out = format!("Bearer client_id=\"{APPLICATION_ID}\",");
    // PartnerApp and ACS issuers only; AD FS and Azure AD servers are not listed.
    let trusted: Vec<String> = enabled
        .iter()
        .filter(|s| s.ty == "MicrosoftACS")
        .map(|s| {
            if s.realm.is_empty() {
                s.issuer_identifier.clone()
            } else {
                format!("{}@{}", s.issuer_identifier, s.realm)
            }
        })
        .collect();
    if !trusted.is_empty() {
        out.push_str(&format!(" trusted_issuers=\"{}\",", trusted.join(",")));
    }
    out.push_str(" token_types=\"app_asserted_user_v1 service_asserted_app_v1\"");
    if long {
        // Only when exactly one server qualifies; with more, Exchange logs an event and adds neither.
        let eligible: Vec<&&AuthServerRec> = enabled
            .iter()
            .filter(|s| {
                matches!(s.ty.as_str(), "AzureAD" | "ADFS")
                    && s.is_default_authorization_endpoint
                    && !s.authorization_endpoint.is_empty()
            })
            .collect();
        if let [one] = eligible.as_slice() {
            out.push_str(&format!(
                ", authorization_uri=\"{}\", issuer_kind=\"{}\"",
                one.authorization_endpoint,
                issuer_kind(&one.ty)
            ));
        }
    }
    Some(out)
}

/// The `WWW-Authenticate` value of a failed token: the long challenge without `authorization_uri` and `issuer_kind`,
/// plus `error="invalid_token"`.
pub fn error_challenge(challenge: &str) -> String {
    let rest = challenge.strip_prefix("Bearer ").unwrap_or(challenge);
    let kept: Vec<&str> = rest
        .split(", ")
        .filter(|p| !p.starts_with("issuer_kind") && !p.starts_with("authorization_uri"))
        .collect();
    format!("Bearer {}, error=\"invalid_token\"", kept.join(", "))
}

// ---------------------------------------------------------------------------------------------------- policy

/// Flights (`AuthenticationPolicy.settings.ini`) at their defaults.
const BLOCK_BASIC_AUTH_FOR_UNKNOWN_APPLICATIONS: bool = true;
const BLOCK_MODERN_AUTH_FOR_UNKNOWN_APPLICATIONS: bool = false;

/// The policy protocol (`New-AuthenticationPolicy` names) of a virtual directory; `None`: an application the policies
/// do not name (they fall under "Others").
fn policy_protocol(p: Protocol) -> Option<&'static str> {
    Some(match p {
        Protocol::Autodiscover => "Autodiscover",
        Protocol::ActiveSync => "ActiveSync",
        Protocol::Ews => "WebServices",
        Protocol::MapiEmsmdb | Protocol::MapiNspi => "Mapi",
        Protocol::Oab => "OfflineAddressBook",
        Protocol::RpcHttp => "Rpc",
        Protocol::Owa | Protocol::Ecp => return None,
    })
}

fn masks(p: Protocol) -> (i32, i32) {
    masks_by_name(policy_protocol(p).unwrap_or(""))
}

/// Masks of a policy protocol name (`ActiveSync`, `Imap`, `Pop`, ...); an unknown name is "Others" (-1).
fn masks_by_name(name: &str) -> (i32, i32) {
    match ex_store::AUTH_POLICY_PROTOCOLS.iter().find(|x| x.0 == name) {
        Some(x) => (x.1, x.2),
        None => (-1, -1),
    }
}

/// `AuthPolicyEvaluator.IsBasicAuthAllowed`: may this user authenticate with a password to this protocol? Without a
/// policy (`None`: the user has none and the organization has no default) everything is allowed.
pub fn is_legacy_auth_allowed(policy: Option<&AuthPolicyRec>, protocol: Protocol) -> bool {
    is_legacy_auth_allowed_for(policy, policy_protocol(protocol).unwrap_or(""))
}

/// [`is_legacy_auth_allowed`] by policy protocol name, for IMAP (`"Imap"`) and POP (`"Pop"`), which are not HTTP
/// virtual directories.
pub fn is_legacy_auth_allowed_for(policy: Option<&AuthPolicyRec>, name: &str) -> bool {
    let Some(p) = policy else { return true };
    let mask = masks_by_name(name).0;
    if !BLOCK_BASIC_AUTH_FOR_UNKNOWN_APPLICATIONS && mask == -1 {
        return true;
    }
    p.flags & mask != 0
}

/// `AuthPolicyEvaluator.IsModernAuthAllowed`.
pub fn is_modern_auth_allowed(policy: Option<&AuthPolicyRec>, protocol: Protocol) -> bool {
    let Some(p) = policy else { return true };
    let mask = masks(protocol).1;
    if !BLOCK_MODERN_AUTH_FOR_UNKNOWN_APPLICATIONS && mask == -1 {
        return true;
    }
    p.flags & mask != 0
}

/// `OAuthHttpModule.ShouldReturnOAuthDisabledHint`: `GetOAuth2ClientProfileEnabledSetting` answers the opposite of the
/// organization setting (and "true" for a domain the organization does not accept).
pub fn should_return_oauth_disabled_hint(org: &OAuthOrgRec, domain_accepted: bool) -> bool {
    !domain_accepted || !org.oauth2_client_profile_enabled
}

/// The policy that applies to a mailbox: its own, else the organization's default
/// (`AuthPolicyLoader.ReadPolicyFromUserEntry` / `ReadPolicyFromOrganization`). `Ok(None)`: nothing resolves.
///
/// A policy that cannot be resolved (no user policy and no default, a name that names no policy: `AuthBlockStatus`
/// `CannotResolveUserAuthPolicy`, `CannotResolveAuthOrganizationPolicyId`, `CannotResolveOrganizationDefaultAuthPolicy`)
/// allows: every caller (`ProxyModule.IsLegacyAuthAllowed`, `ProtocolUser.Configure`) blocks only on
/// `AuthBlockStatus.Deny`. A directory read that FAILS is different: `AuthPolicyEvaluator`, `AuthPolicyRepo` and
/// `AuthPolicyLoader` catch nothing, so the exception reaches the caller; hence the store error is returned here.
pub async fn policy_for(
    store: &Store,
    account_id: i64,
) -> Result<Option<AuthPolicyRec>, ex_store::Error> {
    let all = store.auth_policies().await?;
    if all.is_empty() {
        return Ok(None);
    }
    let name = match store.user_auth_policy(account_id).await? {
        Some(n) => n,
        None => match store.oauth_org().await?.default_authentication_policy {
            Some(n) => n,
            None => return Ok(None),
        },
    };
    Ok(all.into_iter().find(|p| p.name.eq_ignore_ascii_case(&name)))
}

/// Is a password logon of this mailbox refused by its authentication policy for POP/IMAP (`"Imap"`, `"Pop"`)?
/// `Err`: the policy could not be read.
// ResponseFactory.ConfigureUser after the password was verified; it fails like a wrong password. ConfigureUser runs
// inside TryToConnect, whose `catch (LocalizedException)` turns a directory exception into the same failed logon.
pub async fn legacy_auth_blocked(
    store: &Store,
    account_id: i64,
    name: &str,
) -> Result<bool, ex_store::Error> {
    Ok(!is_legacy_auth_allowed_for(
        policy_for(store, account_id).await?.as_ref(),
        name,
    ))
}

/// `IsModernAuthAllowedOrgLevel`: the organization's default policy, for a request that names no user.
pub async fn org_policy(store: &Store) -> Result<Option<AuthPolicyRec>, ex_store::Error> {
    let Some(name) = store.oauth_org().await?.default_authentication_policy else {
        return Ok(None);
    };
    Ok(store
        .auth_policies()
        .await?
        .into_iter()
        .find(|p| p.name.eq_ignore_ascii_case(&name)))
}

/// The answer for a request without a token (`OAuthHttpModule.PerformTokenTriage`): `Err` is the 401 with
/// `oauth_not_available` (modern authentication is not on for this user or organization), `Ok` carries the Bearer
/// challenge to add (long form), or `None` when no Auth Server exists.
pub async fn triage_without_token(
    store: &Store,
    state: &OAuthState,
    user: Option<&str>,
    host: &str,
    protocol: Protocol,
    accepted_domains: &[String],
) -> Result<Option<String>, OAuthError> {
    let set = state.load(store).await.map_err(internal)?;
    let Some(challenge) = build_challenge(&set.servers, true) else {
        return Ok(None);
    };
    let not_available = |who: &str| {
        OAuthError::library(
            Category::OAuthNotAvailable,
            format!("Flighting is not enabled for domain '{who}'."),
        )
    };
    match user {
        Some(u) if u.contains('@') => {
            let domain = u.rsplit('@').next().unwrap_or_default();
            let accepted = accepted_domains
                .iter()
                .any(|d| d.eq_ignore_ascii_case(domain));
            let policy = match store.account_by_address(u).await {
                Ok(Some(a)) => policy_for(store, a.id).await,
                Ok(None) => org_policy(store).await,
                Err(e) => Err(e),
            }
            .map_err(internal)?;
            if should_return_oauth_disabled_hint(&set.org, accepted)
                || !is_modern_auth_allowed(policy.as_ref(), protocol)
            {
                return Err(not_available(u));
            }
        }
        _ => {
            let policy = org_policy(store).await.map_err(internal)?;
            if !is_modern_auth_allowed(policy.as_ref(), protocol) {
                return Err(not_available(host));
            }
        }
    }
    Ok(Some(challenge))
}

// ---------------------------------------------------------------------------------------------------- state

/// What a request is for.
#[derive(Debug, Clone)]
pub struct BearerRequest {
    /// The virtual directory (selects the accepted scopes and the policy protocol).
    pub protocol: Protocol,
    /// The absolute URL the client asked for (`Request.Url`); its scheme and host must match the token's audience.
    pub url: String,
}

/// Scopes the token must grant for a protocol (the app pool's `V1AppScopes`); `*` allows any.
pub fn allowed_scopes(p: Protocol) -> &'static [&'static str] {
    match p {
        Protocol::MapiEmsmdb | Protocol::MapiNspi | Protocol::Oab => &["user_impersonation"],
        Protocol::ActiveSync => &[
            "full_access_as_user",
            "EAS.AccessAsUser.All",
            "EWS.AccessAsUser.All",
        ],
        Protocol::Ews | Protocol::Autodiscover | Protocol::RpcHttp | Protocol::Owa | Protocol::Ecp => &["*"],
    }
}

fn is_trusted_type(t: &str) -> bool {
    matches!(
        t,
        "MicrosoftACS" | "AzureAD" | "ADFS" | "SubstrateSts" | "GoogleIdToken"
    )
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// `OnlineCertificateProvider`'s bookkeeping for one Auth Server.
#[derive(Debug, Clone)]
struct KeyState {
    certs: Vec<String>,
    rsa: Vec<RsaKeyRec>,
    next_fetch: i64,
    /// Fetches made so far, whatever came of them.
    fetches: u64,
    fetch_count: u32,
    successes: VecDeque<i64>,
    signature_failed: bool,
}

impl KeyState {
    fn new(s: &AuthServerRec) -> Self {
        // The keys the cmdlet stored serve until that fetch succeeds.
        KeyState {
            certs: s.certificates.clone(),
            rsa: s.rsa_keys.clone(),
            next_fetch: 0,
            fetches: 0,
            fetch_count: 0,
            successes: VecDeque::new(),
            signature_failed: false,
        }
    }

    fn need_fetch_now(&self, now: i64) -> bool {
        if now >= self.next_fetch {
            return true;
        }
        // A signature failed: fetch again, but at most 3 times per interval.
        if self.signature_failed
            && (self.successes.len() < 3
                || self
                    .successes
                    .front()
                    .is_some_and(|t| t + REFRESH_INTERVAL <= now))
        {
            return true;
        }
        // Retry after a failed fetch.
        self.fetch_count > 0 && self.fetch_count <= 3
    }

    fn post_fetch(&mut self, ok: bool, now: i64) {
        self.fetches += 1;
        if ok {
            self.successes.push_back(now);
            while self.successes.len() > 3 {
                self.successes.pop_front();
            }
            self.next_fetch = now + REFRESH_INTERVAL;
            self.fetch_count = 0;
        } else {
            self.fetch_count += 1;
            if self.fetch_count > 3 {
                self.next_fetch = now + REFRESH_INTERVAL;
            }
        }
        self.signature_failed = false;
    }
}

struct ServerSet {
    servers: Vec<AuthServerRec>,
    org: OAuthOrgRec,
    keys: Vec<Mutex<KeyState>>,
    /// Held while keys are fetched: requests that come meanwhile wait for the result instead of fetching too.
    fetching: tokio::sync::Mutex<()>,
}

struct Loaded {
    rev: Option<String>,
    checked: Option<Instant>,
    set: Arc<ServerSet>,
}

/// The Auth Servers in use. Reloaded from the store when a cmdlet changed them (the store's OAuth revision is read at
/// most every `poll`), so a change needs no restart.
pub struct OAuthState {
    poll: Duration,
    inner: Mutex<Loaded>,
}

impl Default for OAuthState {
    fn default() -> Self {
        // The revision is read on every call: it carries a per-store random tag, so several stores in one process
        // (tests) never see each other's servers, and a cmdlet change applies at once.
        Self::new(Duration::ZERO)
    }
}

impl OAuthState {
    pub fn new(poll: Duration) -> Self {
        let set = Arc::new(ServerSet {
            servers: Vec::new(),
            org: OAuthOrgRec::default(),
            keys: Vec::new(),
            fetching: Default::default(),
        });
        OAuthState {
            poll,
            inner: Mutex::new(Loaded {
                rev: None,
                checked: None,
                set,
            }),
        }
    }

    async fn load(&self, store: &Store) -> Result<Arc<ServerSet>, ex_store::Error> {
        {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.checked.is_some_and(|c| c.elapsed() < self.poll) {
                return Ok(g.set.clone());
            }
        }
        let rev = store.oauth_revision().await?;
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.rev.as_deref() == Some(rev.as_str()) {
                g.checked = Some(Instant::now());
                return Ok(g.set.clone());
            }
        }
        let servers = store.auth_servers().await?;
        let org = store.oauth_org().await?;
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // Keep what was fetched for a server that did not change.
        let keys = servers
            .iter()
            .map(|s| {
                let old = g.set.servers.iter().position(|o| {
                    o.name == s.name
                        && o.issuer_identifier == s.issuer_identifier
                        && o.auth_metadata_url == s.auth_metadata_url
                        && o.certificates == s.certificates
                        && o.rsa_keys == s.rsa_keys
                });
                let st = old
                    .and_then(|i| g.set.keys[i].lock().ok().map(|k| k.clone()))
                    .unwrap_or_else(|| KeyState::new(s));
                Mutex::new(st)
            })
            .collect();
        let set = Arc::new(ServerSet { servers, org, keys, fetching: Default::default() });
        g.rev = Some(rev);
        g.checked = Some(Instant::now());
        g.set = set.clone();
        Ok(set)
    }

    /// The Bearer challenge for the current configuration (see [`build_challenge`]).
    pub async fn challenge(&self, store: &Store, long: bool) -> Option<String> {
        build_challenge(&self.load(store).await.ok()?.servers, long)
    }

    /// Fetches the keys of every server whose refresh is due.
    async fn refresh_due(&self, set: &ServerSet) {
        let due = |i: usize| set.keys[i].lock().unwrap_or_else(|e| e.into_inner()).need_fetch_now(now_secs());
        for (i, s) in set.servers.iter().enumerate() {
            if !s.enabled || s.auth_metadata_url.is_empty() || !due(i) {
                continue;
            }
            // Whoever waited here for another request's fetch takes its result, a failed one too: with the metadata away
            // every waiter would otherwise sit out a timeout of its own, one after the other.
            let made = |i: usize| set.keys[i].lock().unwrap_or_else(|e| e.into_inner()).fetches;
            let before = made(i);
            let _one = set.fetching.lock().await;
            if made(i) != before || !due(i) {
                continue;
            }
            let now = now_secs();
            let r = fetch_signing_keys(&s.auth_metadata_url, &FetchOptions::default()).await;
            let mut k = set.keys[i].lock().unwrap_or_else(|e| e.into_inner());
            match r {
                Ok((certs, rsa)) if !certs.is_empty() || !rsa.is_empty() => {
                    k.certs = certs;
                    k.rsa = rsa;
                    k.post_fetch(true, now);
                }
                Ok(_) => k.post_fetch(false, now),
                Err(e) => {
                    tracing::warn!(server = %s.name, error = %e, "refreshing the signing keys of an Auth Server failed");
                    k.post_fetch(false, now);
                }
            }
        }
    }
}

fn global() -> &'static OAuthState {
    static G: std::sync::OnceLock<OAuthState> = std::sync::OnceLock::new();
    G.get_or_init(OAuthState::default)
}

/// The process-wide state, for the protocol front ends.
pub fn state() -> &'static OAuthState {
    global()
}

// ---------------------------------------------------------------------------------------------------- token

struct Token {
    header: Value,
    claims: Value,
    signing_input: String,
    signature: Vec<u8>,
}

/// A claim as `OAuthHelper.TryGetClaimValue` reads it: only a string counts, a value of another type is absent.
fn claim<'a>(v: &'a Value, name: &str) -> Option<&'a str> {
    v.get(name).and_then(Value::as_str)
}

fn claim_nonempty<'a>(v: &'a Value, name: &str) -> Option<&'a str> {
    claim(v, name).filter(|s| !s.is_empty())
}

fn unreadable() -> OAuthError {
    OAuthError::new(
        2007,
        "OAuth token submitted with the request can not be parsed.",
    )
}

/// `OAuthTokenExtractor.ExtractToken` (JwtSecurityTokenHandler.ReadToken): a compact JWS of three parts.
fn read_token(token: &str) -> Result<Token, OAuthError> {
    if token.is_empty() || token.len() > MAX_TOKEN_LEN {
        return Err(unreadable());
    }
    let parts: Vec<&str> = token.split('.').collect();
    let [h, c, s] = parts.as_slice() else {
        return Err(unreadable());
    };
    let dec = |p: &str| {
        B64URL
            .decode(p.trim_end_matches('='))
            .map_err(|_| unreadable())
    };
    let header: Value = serde_json::from_slice(&dec(h)?).map_err(|_| unreadable())?;
    let claims: Value = serde_json::from_slice(&dec(c)?).map_err(|_| unreadable())?;
    if !header.is_object() || !claims.is_object() {
        return Err(unreadable());
    }
    Ok(Token {
        header,
        claims,
        signing_input: format!("{h}.{c}"),
        signature: dec(s)?,
    })
}

/// The first element of `aud` (a string or an array of strings): `jwt.Audiences.FirstOrDefault()`.
fn audience(claims: &Value) -> Option<String> {
    match claims.get("aud")? {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => a.first().and_then(Value::as_str).map(str::to_owned),
        _ => None,
    }
}

/// `scheme://host[:port]` of an absolute URI, lower-cased, default port dropped (`Uri.GetLeftPart(Authority)`).
fn left_part_authority(uri: &str) -> Option<String> {
    let (scheme, rest) = uri.split_once("://")?;
    if scheme.is_empty()
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    {
        return None;
    }
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let auth = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
    if auth.is_empty() {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    let mut auth = auth.to_ascii_lowercase();
    let default = match scheme.as_str() {
        "https" => ":443",
        "http" => ":80",
        _ => "",
    };
    if !default.is_empty() && auth.ends_with(default) {
        auth.truncate(auth.len() - default.len());
    }
    Some(format!("{scheme}://{auth}"))
}

fn is_absolute_uri(s: &str) -> bool {
    left_part_authority(s).is_some()
        || s.split_once(':').is_some_and(|(sc, r)| {
            !r.is_empty()
                && sc.len() > 1
                && sc
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        })
}

#[derive(Debug, PartialEq, Eq)]
enum Profile {
    V1AppActAs,
    Other(&'static str),
}

/// What `JwtToken.Parse` finds out; every error here is a parse error, before the validators.
struct Parsed {
    profile: Profile,
    issuer: String,
    audience: Option<String>,
}

fn parse(t: &Token) -> Result<Parsed, OAuthError> {
    let c = &t.claims;
    let ver = claim(c, "ver");
    // Application: V1 tokens name their client.
    if ver == Some("1.0") && claim_nonempty(c, "appid").is_none() {
        return Err(OAuthError::missing_claim("appid"));
    }
    let aud = audience(c);
    if ver.is_none() {
        // Legacy S2S tokens: the audience is `<resource>/<host>@<realm>`.
        match &aud {
            Some(a) if a.contains('@') && a.contains('/') => {}
            other => {
                return Err(OAuthError::new(
                    4004,
                    format!(
                        "The audience claim value is invalid '{}'.",
                        other.clone().unwrap_or_default()
                    ),
                ));
            }
        }
    }
    // Issuer.
    let Some(iss) = claim_nonempty(c, "iss") else {
        return Err(OAuthError::new(10001, "The token is missing the issuer."));
    };
    if !is_absolute_uri(iss) {
        let ok = iss
            .split_once('@')
            .is_some_and(|(id, realm)| !id.is_empty() && !realm.is_empty());
        if !ok {
            return Err(OAuthError::new(
                10002,
                format!("The issuer claim value is invalid '{iss}'."),
            ));
        }
    }
    // Token type.
    let profile = match ver {
        Some("1.0") => {
            if claim(c, "scp").is_some() {
                Profile::V1AppActAs
            } else if claim(c, "appid").is_some() {
                Profile::Other("V1AppOnly")
            } else {
                Profile::Other("V1IdToken")
            }
        }
        Some(v) if v.eq_ignore_ascii_case("MSExchange.SelfIssued.V1") => {
            Profile::Other(if claim(c, "acr").is_some() {
                "V1ExchangeSelfIssuedActAs"
            } else {
                "V1ExchangeSelfIssuedAppOnly"
            })
        }
        Some(_) => return Err(OAuthError::new(2027, "Token type is not known.")),
        None => Profile::Other(if claim(c, "actortoken").is_some() {
            "S2SAppActAs"
        } else {
            "S2SAppOnly"
        }),
    };
    Ok(Parsed {
        profile,
        issuer: iss.to_owned(),
        audience: aud,
    })
}

/// `ExtractToken` ... `ValidatorManagerBase.Validate`, up to and including the lifetime; returns the index of the Auth
/// Server that vouched for the token. `Err((idx, e))` carries the server whose signature failed.
fn validate(
    t: &Token,
    p: &Parsed,
    req: &BearerRequest,
    servers: &[AuthServerRec],
    keys: &[KeyState],
    now: i64,
) -> Result<usize, (Option<usize>, OAuthError)> {
    let plain = |e: OAuthError| (None, e);
    // TokenProfileValidator: only delegated V1 tokens are allowed on these protocols.
    if let Profile::Other(name) = &p.profile {
        return Err(plain(OAuthError::new(
            2005,
            format!("This token profile '{name}' is not applicable for the current protocol."),
        )));
    }
    // AudienceValidator (V1, app-id based audience validation on).
    let Some(aud) = &p.audience else {
        return Err(plain(OAuthError::missing_claim("aud")));
    };
    if let Some(g) = claim_nonempty(&t.claims, "xms_aud_guid") {
        if !g.eq_ignore_ascii_case(APPLICATION_ID) {
            return Err(plain(OAuthError::new(
                4004,
                format!("The audience claim value is invalid '{aud}'."),
            )));
        }
    } else {
        let Some(a) = left_part_authority(aud) else {
            return Err(plain(OAuthError::new(
                4004,
                format!("The audience claim value is invalid '{aud}'."),
            )));
        };
        if left_part_authority(&req.url).as_deref() != Some(a.as_str()) {
            return Err(plain(OAuthError::new(
                4002,
                format!("The hostname component of the audience claim value '{aud}' is invalid"),
            )));
        }
    }
    // IssuerValidator: an enabled Auth Server that has keys, whose issuer is the token's.
    let idx = servers
        .iter()
        .enumerate()
        .position(|(i, s)| {
            s.enabled
                && is_trusted_type(&s.ty)
                && (!keys[i].certs.is_empty() || !keys[i].rsa.is_empty())
                && if s.ty == "MicrosoftACS" {
                    let full = if s.realm.is_empty() {
                        s.issuer_identifier.clone()
                    } else {
                        format!("{}@{}", s.issuer_identifier, s.realm)
                    };
                    full.eq_ignore_ascii_case(&p.issuer)
                } else {
                    s.issuer_identifier.eq_ignore_ascii_case(&p.issuer)
                }
        })
        .ok_or_else(|| {
            plain(OAuthError::new(
                10004,
                format!(
                    "The issuer of the token is unknown. Issuer was '{}'.",
                    p.issuer
                ),
            ))
        })?;
    // JwtSecurityTokenValidator: the signature.
    verify_signature(t, &keys[idx]).map_err(|e| (Some(idx), e))?;
    // LifetimeValidator.
    lifetime(&t.claims, now).map_err(plain)?;
    // PermissionValidator (V1, delegated): the granted scopes against the scopes of this virtual directory.
    let granted: Vec<&str> = claim(&t.claims, "scp")
        .unwrap_or_default()
        .split(' ')
        .filter(|s| !s.is_empty())
        .collect();
    let wanted = allowed_scopes(req.protocol);
    let ok = granted
        .iter()
        .any(|g| wanted.contains(&"*") || wanted.iter().any(|w| w.eq_ignore_ascii_case(g)));
    if !ok {
        return Err(plain(OAuthError::new(
            9012,
            "The token contains no permissions, or permissions can not be understood.",
        )));
    }
    Ok(idx)
}

fn numeric(c: &Value, name: &str) -> Option<i64> {
    match c.get(name)? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// `YYYY-MM-DD HH:MM:SS` of a Unix time (UTC), for the library's messages.
fn fmt_time(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    // Civil from days (Howard Hinnant).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn lifetime(c: &Value, now: i64) -> Result<(), OAuthError> {
    let Some(exp) = numeric(c, "exp") else {
        return Err(OAuthError::library(
            Category::InvalidToken,
            "Jwt10322: Lifetime validation failed. The token is missing the 'exp' (Expiration Time) claim.",
        ));
    };
    let nbf = numeric(c, "nbf");
    if let Some(nbf) = nbf {
        if nbf > exp {
            return Err(OAuthError::library(
                Category::InvalidToken,
                format!(
                    "Jwt10403: Invalid dates. validFrom: '{}' > validTo: {}.",
                    fmt_time(nbf),
                    fmt_time(exp)
                ),
            ));
        }
        if nbf > now + SKEW {
            return Err(OAuthError::new(3001, "The token has expired."));
        }
    }
    if exp < now - SKEW {
        return Err(OAuthError::new(3001, "The token has expired."));
    }
    Ok(())
}

fn invalid_signature() -> OAuthError {
    OAuthError::new(1001, "The token has an invalid signature.")
}

/// Lenient base64url (also accepts the standard alphabet and padding, as the key documents are not uniform).
fn b64(s: &str) -> Option<Vec<u8>> {
    let t: String = s
        .trim()
        .trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            c => c,
        })
        .collect();
    B64URL.decode(t).ok()
}

fn trim_zeros(b: &[u8]) -> &[u8] {
    let n = b.iter().take_while(|x| **x == 0).count();
    &b[n..]
}

fn verify_rsa(alg: &str, n: &[u8], e: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    let params: &'static signature::RsaParameters = match alg {
        "RS256" => &signature::RSA_PKCS1_2048_8192_SHA256,
        "RS384" => &signature::RSA_PKCS1_2048_8192_SHA384,
        "RS512" => &signature::RSA_PKCS1_2048_8192_SHA512,
        _ => return false,
    };
    PublicKeyComponents {
        n: trim_zeros(n),
        e: trim_zeros(e),
    }
    .verify(params, msg, sig)
    .is_ok()
}

/// The RSA public key of a base64 DER certificate, and its SHA-1 thumbprint (`x5t`).
fn cert_key(b64cert: &str) -> Option<(String, Vec<u8>, Vec<u8>)> {
    let der = b64(&b64cert.split_whitespace().collect::<String>())?;
    let (_, cert) = x509_parser::parse_x509_certificate(&der).ok()?;
    let x509_parser::public_key::PublicKey::RSA(rsa) = cert.public_key().parsed().ok()? else {
        return None;
    };
    Some((
        B64URL.encode(Sha1::digest(&der)),
        rsa.modulus.to_vec(),
        rsa.exponent.to_vec(),
    ))
}

fn verify_signature(t: &Token, k: &KeyState) -> Result<(), OAuthError> {
    // `alg` none and HMAC are never accepted: only RSA signatures made with a configured key count.
    let alg = claim(&t.header, "alg").unwrap_or_default();
    if !matches!(alg, "RS256" | "RS384" | "RS512") {
        return Err(invalid_signature());
    }
    let x5t = claim_nonempty(&t.header, "x5t");
    if x5t.is_none() && k.rsa.is_empty() {
        return Err(OAuthError::missing_claim("x5t"));
    }
    let msg = t.signing_input.as_bytes();
    if !k.certs.is_empty() {
        let keys: Vec<_> = k.certs.iter().filter_map(|c| cert_key(c)).collect();
        // The certificate named by x5t, else every certificate. RSA keys are not tried when certificates exist.
        let named: Vec<_> = keys
            .iter()
            .filter(|(thumb, ..)| x5t.is_some_and(|x| x.trim_end_matches('=') == thumb))
            .collect();
        let tried: Vec<_> = if named.is_empty() {
            keys.iter().collect()
        } else {
            named
        };
        return if tried
            .iter()
            .any(|(_, n, e)| verify_rsa(alg, n, e, msg, &t.signature))
        {
            Ok(())
        } else {
            Err(invalid_signature())
        };
    }
    let kid = claim_nonempty(&t.header, "kid");
    let by_kid: Vec<&RsaKeyRec> = k
        .rsa
        .iter()
        .filter(|r| kid.is_some_and(|x| x == r.kid))
        .collect();
    let tried: Vec<&RsaKeyRec> = if by_kid.is_empty() {
        k.rsa.iter().collect()
    } else {
        by_kid
    };
    let ok = tried
        .iter()
        .any(|r| match (b64(&r.modulus), b64(&r.exponent)) {
            (Some(n), Some(e)) => verify_rsa(alg, &n, &e, msg, &t.signature),
            _ => false,
        });
    if ok { Ok(()) } else { Err(invalid_signature()) }
}

async fn resolve_user(
    store: &Store,
    claims: &Value,
    default_domain: Option<&str>,
) -> Result<Account, OAuthError> {
    let sid = claim_nonempty(claims, "primarysid").or_else(|| claim_nonempty(claims, "onprem_sid"));
    if let Some(sid) = sid {
        if !is_sid(sid) {
            return Err(OAuthError::new(
                6013,
                format!("Invalid SID value '{sid}' in primary SID claim type"),
            ));
        }
        // exmail has no security identifiers: nobody has this SID.
        return Err(no_user());
    }
    // `smtp`, with `email` as the parse-time fallback when `smtp` is blank.
    let Some(smtp) = claim_nonempty(claims, "smtp").or_else(|| claim_nonempty(claims, "email"))
    else {
        return Err(OAuthError::new(
            6012,
            "No applicable user context claims found.",
        ));
    };
    // An address, never a bare name that would be completed with the default domain.
    if !smtp.contains('@') {
        return Err(no_user());
    }
    crate::login_account(store, smtp, default_domain)
        .await
        .map_err(|e| match e {
            crate::AuthError::BadCredentials => no_user(),
            other => internal(other),
        })
}

fn no_user() -> OAuthError {
    OAuthError::new(
        6001,
        "The user specified by the user-context in the token does not exist.",
    )
}

/// `SecurityIdentifier` string form: `S-1-<authority>-<sub>...`.
fn is_sid(s: &str) -> bool {
    let mut it = s.split('-');
    it.next().is_some_and(|p| p.eq_ignore_ascii_case("S"))
        && it.next() == Some("1")
        && it
            .next()
            .is_some_and(|a| !a.is_empty() && a.chars().all(|c| c.is_ascii_digit()))
        && s.split('-').count() >= 4
        && s.split('-')
            .skip(3)
            .all(|a| !a.is_empty() && a.chars().all(|c| c.is_ascii_digit()))
}

/// Validates a bearer token with the process-wide Auth Servers ([`state`]).
pub async fn authenticate_bearer(
    store: &Store,
    token: &str,
    req: &BearerRequest,
    default_domain: Option<&str>,
) -> Result<Account, OAuthError> {
    authenticate_bearer_with(global(), store, token, req, default_domain).await
}

/// [`authenticate_bearer`] with an explicit state (tests).
pub async fn authenticate_bearer_with(
    state: &OAuthState,
    store: &Store,
    token: &str,
    req: &BearerRequest,
    default_domain: Option<&str>,
) -> Result<Account, OAuthError> {
    let set = state.load(store).await.map_err(internal)?;
    let tok = read_token(token)?;
    let parsed = parse(&tok)?;
    state.refresh_due(&set).await;
    let snapshot: Vec<KeyState> = set
        .keys
        .iter()
        .map(|k| k.lock().unwrap_or_else(|e| e.into_inner()).clone())
        .collect();
    let now = now_secs();
    match validate(&tok, &parsed, req, &set.servers, &snapshot, now) {
        Ok(_) => {}
        Err((idx, e)) => {
            if let (Some(i), Some(1001)) = (idx, e.code) {
                // `PokeOnlineCertificateProvider`: the next request may fetch the keys again.
                set.keys[i]
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .signature_failed = true;
            }
            return Err(e);
        }
    }
    resolve_user(store, &tok.claims, default_domain).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_header_has_category_reason_and_name() {
        assert_eq!(
            diagnostics(
                Category::InvalidSignature,
                "The token has an invalid signature."
            ),
            "2000000;reason=\"The token has an invalid signature.\";error_category=\"invalid_signature\""
        );
        assert_eq!(
            diagnostics(Category::InvalidToken, ""),
            "2000001;error_category=\"invalid_token\""
        );
        assert_eq!(
            OAuthError::new(3001, "x").category,
            Category::InvalidLifetime
        );
        assert_eq!(
            OAuthError::new(10004, "x").category,
            Category::InvalidIssuer
        );
        assert_eq!(OAuthError::new(6001, "x").status(), 401);
        assert_eq!(
            OAuthError::library(Category::InternalError, "").status(),
            500
        );
    }

    fn server(ty: &str, issuer: &str, realm: &str) -> AuthServerRec {
        AuthServerRec {
            name: issuer.into(),
            ty: ty.into(),
            enabled: true,
            issuer_identifier: issuer.into(),
            realm: realm.into(),
            ..Default::default()
        }
    }

    #[test]
    fn challenge_forms() {
        assert_eq!(build_challenge(&[], true), None);
        let mut s = server("AzureAD", "https://sts.windows.net/t/", "t");
        s.enabled = false;
        assert_eq!(build_challenge(&[s.clone()], false), None);
        s.enabled = true;
        s.authorization_endpoint = "https://login/authorize".into();
        s.is_default_authorization_endpoint = true;
        let short = build_challenge(&[s.clone()], false).unwrap();
        assert_eq!(
            short,
            "Bearer client_id=\"00000002-0000-0ff1-ce00-000000000000\", token_types=\"app_asserted_user_v1 service_asserted_app_v1\""
        );
        let long = build_challenge(&[s.clone()], true).unwrap();
        assert_eq!(
            long,
            format!(
                "{short}, authorization_uri=\"https://login/authorize\", issuer_kind=\"AzureAD\""
            )
        );
        assert_eq!(
            error_challenge(&long),
            format!("{short}, error=\"invalid_token\"")
        );
        // Two default servers: neither is advertised.
        let mut s2 = s.clone();
        s2.name = "b".into();
        s2.ty = "ADFS".into();
        assert_eq!(build_challenge(&[s, s2], true).unwrap(), short);
        // ACS issuers are listed.
        let acs = server("MicrosoftACS", "0000", "abc");
        assert!(
            build_challenge(&[acs], false)
                .unwrap()
                .contains("trusted_issuers=\"0000@abc\", token_types")
        );
    }

    #[test]
    fn policy_helpers_follow_the_flag_bits() {
        let mut p = AuthPolicyRec {
            name: "p".into(),
            flags: -1,
            created: 0,
        };
        assert!(is_legacy_auth_allowed(Some(&p), Protocol::ActiveSync));
        p.set_block_legacy("ActiveSync", true);
        assert!(!is_legacy_auth_allowed(Some(&p), Protocol::ActiveSync));
        assert!(is_legacy_auth_allowed(Some(&p), Protocol::Ews));
        assert!(is_modern_auth_allowed(Some(&p), Protocol::ActiveSync));
        p.set_block_legacy("ActiveSync", false);
        p.set_block_modern("ActiveSync", true);
        assert!(!is_modern_auth_allowed(Some(&p), Protocol::ActiveSync));
        assert!(is_legacy_auth_allowed(Some(&p), Protocol::ActiveSync));
        // No policy, or a protocol the policies do not name: allowed.
        assert!(
            is_legacy_auth_allowed(None, Protocol::ActiveSync)
                && is_modern_auth_allowed(None, Protocol::Owa)
        );
        let zero = AuthPolicyRec {
            name: "z".into(),
            flags: 0,
            created: 0,
        };
        assert!(is_modern_auth_allowed(Some(&zero), Protocol::Owa));
        assert!(!is_legacy_auth_allowed(Some(&zero), Protocol::Owa));
    }

    #[test]
    fn disabled_hint_is_inverted_and_true_for_unknown_domains() {
        let mut org = OAuthOrgRec::default();
        assert!(should_return_oauth_disabled_hint(&org, true));
        org.oauth2_client_profile_enabled = true;
        assert!(!should_return_oauth_disabled_hint(&org, true));
        assert!(should_return_oauth_disabled_hint(&org, false));
    }

    #[test]
    fn key_refresh_follows_the_online_certificate_provider() {
        let s = AuthServerRec::default();
        let mut k = KeyState::new(&s);
        // The first use fetches: the stored keys may have been retired while the server was down.
        assert!(k.need_fetch_now(1000));
        k.next_fetch = 1000 + REFRESH_INTERVAL;
        assert!(!k.need_fetch_now(1000 + 10));
        assert!(k.need_fetch_now(1000 + REFRESH_INTERVAL + 1));
        // A signature failure forces a fetch while fewer than 3 succeeded in the interval.
        k.signature_failed = true;
        assert!(k.need_fetch_now(1010));
        k.post_fetch(true, 1010);
        assert!(!k.signature_failed && !k.need_fetch_now(1011));
        for t in [1020, 1030] {
            k.signature_failed = true;
            assert!(k.need_fetch_now(t));
            k.post_fetch(true, t);
        }
        k.signature_failed = true;
        assert!(
            !k.need_fetch_now(1040),
            "three fetches in the interval already"
        );
        assert!(k.need_fetch_now(1010 + REFRESH_INTERVAL));
        // A failed fetch is retried (up to 3 times), then waits for the interval.
        let mut k = KeyState::new(&s);
        k.next_fetch = REFRESH_INTERVAL;
        k.post_fetch(false, 5);
        assert!(k.need_fetch_now(6));
        k.post_fetch(false, 6);
        k.post_fetch(false, 7);
        assert!(k.need_fetch_now(8));
        k.post_fetch(false, 8);
        assert!(!k.need_fetch_now(9));
        assert_eq!(k.next_fetch, 8 + REFRESH_INTERVAL);
    }

    #[test]
    fn audience_authority_ignores_case_default_port_and_path() {
        assert_eq!(
            left_part_authority("HTTPS://Mail.Contoso.com:443/ews/x").as_deref(),
            Some("https://mail.contoso.com")
        );
        assert_eq!(
            left_part_authority("https://mail.contoso.com:444/").as_deref(),
            Some("https://mail.contoso.com:444")
        );
        assert_eq!(left_part_authority("mail.contoso.com"), None);
        assert!(is_sid("S-1-5-21-1-2-3-1001") && !is_sid("S-1-5") && !is_sid("x"));
    }

    #[test]
    fn unreadable_tokens_are_2007() {
        for t in ["", "a.b", "a.b.c", "e30", &"x".repeat(MAX_TOKEN_LEN + 1)] {
            assert_eq!(
                read_token(t).err().and_then(|e| e.code),
                Some(2007),
                "{t:.20}"
            );
        }
    }
}
