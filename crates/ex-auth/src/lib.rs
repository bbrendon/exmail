//! Authentication shared by every protocol: password hashing, HTTP Basic, SASL PLAIN / LOGIN.
//!
//! Exchange accepts `user@domain` (UPN), `DOMAIN\user` and the bare alias as the login name; we accept the
//! same forms and resolve them to an account by SMTP address.

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_core::config::AuthSource;
use ex_store::{Account, Store};
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

pub mod app_password;
mod argon;
mod ldap;
pub mod kerberos;
pub mod ntlm;
mod password;
pub mod oauth;
mod popimap;
pub mod spnego;
pub mod sync;
pub use app_password::{Federated, NtlmCandidate, Via};
pub use ex_store::AppProtocol;
pub use ldap::{Failure, LdapAuth, Reason, ad_data_code, map_bind_result};
pub use password::{change_password, install_password_changer};
pub use popimap::{PopImapLogin, open_delegate, parse_pop_imap_login};

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("malformed credentials")]
    Malformed,
    #[error("invalid user name or password")]
    BadCredentials,
    /// The directory (Active Directory) could not be asked, or this mailbox's authentication setting is
    /// unusable: a temporary failure, not a wrong password. Protocols answer with their retryable error
    /// (SMTP 454, IMAP NO [UNAVAILABLE], POP -ERR [SYS/TEMP], HTTP 503).
    #[error("authentication temporarily unavailable")]
    Unavailable,
    /// The mailbox's stored `auth` setting is unreadable; logins are refused until it is fixed.
    #[error("invalid user name or password")]
    BadSetting,
    #[error(transparent)]
    Store(#[from] ex_store::Error),
}

/// Hashes a password for storage (Argon2id, PHC string format).
pub fn hash_password(password: &str) -> String {
    Argon2::default()
        .hash_password(password.as_bytes())
        .expect("argon2 with default parameters and OS randomness cannot fail")
        .to_string()
}

/// The NT hash (MD4 of the UTF-16LE password) NTLM is verified with. A secret: never log it.
pub fn nt_hash(password: &str) -> [u8; 16] {
    ntlm::nt_hash(password)
}

/// Sets a local password: the Argon2 hash and the NT hash together (a password change must replace both, or
/// NTLM would keep accepting the old one).
pub async fn set_password(store: &Store, account_id: i64, password: &str) -> Result<(), AuthError> {
    Ok(store
        .set_password_hashes(account_id, &hash_password(password), &nt_hash(password))
        .await?)
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .map(|h| {
            Argon2::default()
                .verify_password(password.as_bytes(), &h)
                .is_ok()
        })
        .unwrap_or(false)
}

/// A user name and password as presented by a client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

impl Credentials {
    /// Parses an HTTP `Authorization: Basic ...` header value.
    pub fn from_basic_header(value: &str) -> Result<Self, AuthError> {
        let (scheme, rest) = value.trim().split_once(' ').ok_or(AuthError::Malformed)?;
        if !scheme.eq_ignore_ascii_case("basic") {
            return Err(AuthError::Malformed);
        }
        let decoded = B64.decode(rest.trim()).map_err(|_| AuthError::Malformed)?;
        let text = String::from_utf8(decoded).map_err(|_| AuthError::Malformed)?;
        let (u, p) = text.split_once(':').ok_or(AuthError::Malformed)?;
        Ok(Self {
            username: u.to_owned(),
            password: p.to_owned(),
        })
    }

    /// Parses a SASL PLAIN message (RFC 4616): `[authzid] NUL authcid NUL passwd`, base64-encoded.
    pub fn from_sasl_plain(b64: &str) -> Result<Self, AuthError> {
        let raw = B64.decode(b64.trim()).map_err(|_| AuthError::Malformed)?;
        let mut parts = raw.split(|&b| b == 0);
        let (Some(authz), Some(user), Some(pass), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(AuthError::Malformed);
        };
        let s = |b: &[u8]| String::from_utf8(b.to_vec()).map_err(|_| AuthError::Malformed);
        let (authz, user) = (s(authz)?, s(user)?);
        // Acting as another user (authzid != authcid) is not supported; Exchange needs an explicit
        // permission for that and we have none to grant.
        if !authz.is_empty() && !authz.eq_ignore_ascii_case(&user) {
            return Err(AuthError::BadCredentials);
        }
        Ok(Self {
            username: user,
            password: s(pass)?,
        })
    }

    /// Decodes one base64 line of SASL LOGIN (user name, then password).
    pub fn decode_sasl_login_line(b64: &str) -> Result<String, AuthError> {
        let raw = B64.decode(b64.trim()).map_err(|_| AuthError::Malformed)?;
        String::from_utf8(raw).map_err(|_| AuthError::Malformed)
    }
}

/// Turns the login forms Exchange accepts into an SMTP address to look up.
/// `user@domain` stays as is; `DOMAIN\user` and a bare `user` become `user@<default_domain>`.
pub fn normalize_login(username: &str, default_domain: Option<&str>) -> Option<String> {
    let u = username.trim();
    if u.contains('@') {
        return Some(u.to_owned());
    }
    let local = u.rsplit_once('\\').map_or(u, |(_, user)| user);
    if local.is_empty() {
        return None;
    }
    default_domain.map(|d| format!("{local}@{d}"))
}

/// The mailbox a login name (any form [`normalize_login`] accepts) belongs to, if that kind of mailbox may log in.
/// Shared by the password mechanisms and by OAuth bearer tokens, which name the user by address. Refuses an
/// account AD says may not sign in ([`refuse_blocked`]).
pub async fn login_account(
    store: &Store,
    login: &str,
    default_domain: Option<&str>,
) -> Result<Account, AuthError> {
    refuse_blocked(store, find_login(store, login, default_domain).await?).await
}

/// `account`, unless its AD user is disabled or gone: that is answered like a wrong password.
pub async fn refuse_blocked(store: &Store, account: Account) -> Result<Account, AuthError> {
    if store.account_sign_in_refused(account.id).await? {
        tracing::info!(user = %account.primary_address, "sign-in refused: the AD account is disabled or gone");
        return Err(AuthError::BadCredentials);
    }
    Ok(account)
}

/// The mailbox a login names, if that kind of mailbox can log in. The caller still has to apply
/// [`refuse_blocked`], which the password mechanisms do after checking the secret.
pub async fn find_login(
    store: &Store,
    login: &str,
    default_domain: Option<&str>,
) -> Result<Account, AuthError> {
    let addr = normalize_login(login, default_domain).ok_or(AuthError::BadCredentials)?;
    let account = store
        .account_by_address(&addr)
        .await?
        .ok_or(AuthError::BadCredentials)?;
    may_login(store, account).await
}

/// `account`, if that kind of mailbox can log in.
async fn may_login(store: &Store, account: Account) -> Result<Account, AuthError> {
    // Shared, room and equipment mailboxes (and the public folder store) are opened through
    // permissions granted to users, never by logging in as them, even if a password was set.
    let kind = store.account_profile(account.id).await?.kind;
    if !kind.may_login() {
        tracing::info!(user = %account.primary_address, ?kind, "login refused: this kind of mailbox cannot log in");
        return Err(AuthError::BadCredentials);
    }
    Ok(account)
}

/// Per-mailbox authentication setting, stored as the account setting `auth`:
/// `{"source":"ldap"|"local","ldap_login":"<DN or UPN>"}` (`ldap_login` optional, ldap only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthSetting {
    pub source: AuthSource,
    /// Explicit name to bind as in AD instead of the one derived from the mailbox address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ldap_login: Option<String>,
}

const AUTH_KEY: &str = "auth";

/// The mailbox's own setting; `None` means "use `[ldap] default_auth`".
pub async fn auth_setting(
    store: &Store,
    account_id: i64,
) -> Result<Option<AuthSetting>, AuthError> {
    match store.get_config(account_id, AUTH_KEY).await? {
        None => Ok(None),
        Some(v) => serde_json::from_value(v).map(Some).map_err(|e| {
            tracing::error!(account_id, error = %e, "unreadable \"auth\" account setting; refusing logins");
            AuthError::BadSetting
        }),
    }
}

pub async fn set_auth_setting(
    store: &Store,
    account_id: i64,
    setting: &AuthSetting,
) -> Result<(), AuthError> {
    let v = serde_json::to_value(setting).expect("plain struct serialises");
    Ok(store.set_config(account_id, AUTH_KEY, Some(&v)).await?)
}

/// The source that applies to a mailbox: its own setting, else the configured default (local without `[ldap]`).
pub fn effective_source(setting: Option<&AuthSetting>, default: AuthSource) -> AuthSource {
    setting.map_or(default, |s| s.source)
}

fn default_source(ldap: Option<&LdapAuth>) -> AuthSource {
    ldap.map(|l| l.config().default_auth).unwrap_or_default()
}

static GLOBAL_LDAP: OnceLock<Arc<LdapAuth>> = OnceLock::new();

/// Installs the `[ldap]` configuration for [`authenticate`]. Call once at startup (it reads the CA and
/// service password files, so mistakes surface immediately). `None` keeps every mailbox local.
pub fn configure(cfg: Option<&ex_core::config::Ldap>) -> Result<(), String> {
    if let Some(cfg) = cfg {
        let ldap = Arc::new(LdapAuth::new(cfg)?);
        GLOBAL_LDAP
            .set(ldap)
            .map_err(|_| "LDAP already configured".to_owned())?;
    }
    Ok(())
}

/// The configured directory, if any.
pub fn ldap() -> Option<&'static Arc<LdapAuth>> {
    GLOBAL_LDAP.get()
}

/// Checks credentials and returns the account. Local mailboxes are checked against the stored Argon2
/// hash, LDAP mailboxes by binding to Active Directory with the presented password (see [`configure`]).
pub async fn authenticate(
    store: &Store,
    creds: &Credentials,
    default_domain: Option<&str>,
) -> Result<Account, AuthError> {
    authenticate_with(store, creds, default_domain, ldap().map(|l| &**l)).await
}

/// [`authenticate`] for a client that came in over `via` (see [`authenticate_via`]).
pub async fn authenticate_as(
    store: &Store,
    creds: &Credentials,
    default_domain: Option<&str>,
    via: Via,
) -> Result<Account, AuthError> {
    authenticate_via(store, creds, default_domain, ldap().map(|l| &**l), via).await
}

/// [`authenticate`] with an explicit directory (tests; the server uses [`configure`]).
pub async fn authenticate_with(
    store: &Store,
    creds: &Credentials,
    default_domain: Option<&str>,
    ldap: Option<&LdapAuth>,
) -> Result<Account, AuthError> {
    authenticate_via(store, creds, default_domain, ldap, Via::default()).await
}

/// [`authenticate_with`] for a client that came in over `via`: an app password is accepted if it is valid for
/// that protocol, and a federated mailbox's own password only where its marker allows it.
pub async fn authenticate_via(
    store: &Store,
    creds: &Credentials,
    default_domain: Option<&str>,
    ldap: Option<&LdapAuth>,
    via: Via,
) -> Result<Account, AuthError> {
    // An empty password is never valid: against AD it would be an unauthenticated "anonymous" bind
    // that the server answers with success.
    if creds.password.is_empty() {
        return Err(AuthError::BadCredentials);
    }
    let account = find_login(store, &creds.username, default_domain).await?;
    let account = check_password(store, account, &creds.password, ldap, via).await?;
    // After the secret, so that the time does not tell a refused account from a wrong password.
    refuse_blocked(store, account).await
}

async fn check_password(
    store: &Store,
    account: Account,
    password: &str,
    ldap: Option<&LdapAuth>,
    via: Via,
) -> Result<Account, AuthError> {
    if app_password::verify(store, &account, password, via)
        .await?
        .is_some()
    {
        return Ok(account);
    }
    if let Some(f) = app_password::federated(store, account.id).await?
        && !f.allows_main(via.protocol)
    {
        // The mailbox's own password does not work here. Spend what a real check would, so the time does not
        // say that this mailbox is federated.
        let (pw, h) = (password.to_owned(), dummy_hash());
        argon::run(move || verify_password(&pw, &h)).await?;
        tracing::info!(user = %account.primary_address, "login refused: federated mailbox, own password not accepted here");
        return Err(AuthError::BadCredentials);
    }
    let setting = auth_setting(store, account.id).await?;
    match effective_source(setting.as_ref(), default_source(ldap)) {
        AuthSource::Local => authenticate_local(store, account, password).await,
        AuthSource::Ldap => {
            let Some(ldap) = ldap else {
                tracing::error!(user = %account.primary_address, "mailbox is set to LDAP authentication but there is no [ldap] section in the configuration");
                return Err(AuthError::Unavailable);
            };
            authenticate_ldap(ldap, account, setting.as_ref(), password).await
        }
    }
}

fn dummy_hash() -> String {
    static H: OnceLock<String> = OnceLock::new();
    H.get_or_init(|| hash_password("dummy")).clone()
}

async fn authenticate_local(
    store: &Store,
    account: Account,
    password: &str,
) -> Result<Account, AuthError> {
    let hash = account
        .password_hash
        .as_deref()
        .ok_or(AuthError::BadCredentials)?;
    let key = cache::Key {
        account: account.id,
        source: AuthSource::Local,
        secret: cache::Secret::Main,
    };
    if cache::hit(key, hash, password) {
        return Ok(account);
    }
    let (pw, stored) = (password.to_owned(), hash.to_owned());
    let ok = argon::run(move || verify_password(&pw, &stored)).await?;
    if ok {
        cache::insert(key, hash, password, cache::TTL);
        // A mailbox whose password predates NTLM support (or was set by a path that only knew the Argon2
        // hash) gets its NT hash now: this is the one moment the plaintext is at hand.
        if matches!(store.nt_hash(account.id).await, Ok(None))
            && let Err(e) = store
                .backfill_nt_hash(account.id, hash, &nt_hash(password))
                .await
        {
            tracing::warn!(account = account.id, error = %e, "could not store the NT hash");
        }
        Ok(account)
    } else {
        Err(AuthError::BadCredentials)
    }
}

/// Resolves the account of an NTLM Type 3 and returns it with its NT hash, applying the rules of
/// [`authenticate_with`]: login forms (`user`, `DOMAIN\user`, `user@domain`), mailboxes that may log in, and
/// local authentication only. Mailboxes whose password lives in Active Directory (or has no NT hash yet) get
/// `BadCredentials`: NTLM for them needs a domain controller pass-through (analysis/22-ntlm.md), and clients
/// fall back to Basic.
pub async fn ntlm_credentials(
    store: &Store,
    user: &str,
    domain: &str,
    default_domain: Option<&str>,
) -> Result<(Account, [u8; 16]), AuthError> {
    // The domain of a `DOMAIN\user` login is not used to find the mailbox, as with Basic.
    let login = if user.contains('@') || domain.is_empty() {
        user.to_owned()
    } else {
        format!("{domain}\\{user}")
    };
    let account = login_account(store, &login, default_domain).await?;
    let setting = auth_setting(store, account.id).await?;
    if app_password::federated(store, account.id).await?.is_some() {
        return Err(AuthError::BadCredentials);
    }
    if effective_source(setting.as_ref(), default_source(ldap().map(|l| &**l))) != AuthSource::Local
    {
        return Err(AuthError::BadCredentials);
    }
    if account.password_hash.is_none() {
        return Err(AuthError::BadCredentials);
    }
    match store.nt_hash(account.id).await? {
        Some(h) => Ok((account, h)),
        None => {
            tracing::info!(user = %account.primary_address, "NTLM refused: no NT hash stored yet (set the password or log in once with a password)");
            Err(AuthError::BadCredentials)
        }
    }
}

/// [`ntlm_credentials`] for a protocol: every NT hash the Type 3 may be verified against. That is the mailbox's own
/// (local, not federated unless the marker allows `via`) and those of its app passwords valid for the protocol
/// (none at all while the mailbox's AD user is disabled or gone).
/// The caller tries them in turn and reports the one that verified with [`app_password::note_ntlm_success`].
pub async fn ntlm_candidates(
    store: &Store,
    user: &str,
    domain: &str,
    default_domain: Option<&str>,
    via: Via,
) -> Result<(Account, Vec<NtlmCandidate>), AuthError> {
    let login = if user.contains('@') || domain.is_empty() {
        user.to_owned()
    } else {
        format!("{domain}\\{user}")
    };
    // A disabled or gone AD user has no candidates at all (answered like a wrong password).
    let account = login_account(store, &login, default_domain).await?;
    let mut out = Vec::new();
    if let Some(p) = via.protocol {
        for row in store.active_app_passwords(account.id).await? {
            if row.allows(p) {
                for h in row.nt_hash_list() {
                    out.push(NtlmCandidate {
                        nt_hash: h,
                        app_password: Some(row.clone()),
                    });
                }
            }
        }
    }
    let main_ok = match app_password::federated(store, account.id).await? {
        Some(f) => f.allows_main(via.protocol),
        None => true,
    };
    if main_ok {
        let setting = auth_setting(store, account.id).await?;
        if effective_source(setting.as_ref(), default_source(ldap().map(|l| &**l)))
            == AuthSource::Local
            && account.password_hash.is_some()
            && let Some(h) = store.nt_hash(account.id).await?
        {
            out.push(NtlmCandidate {
                nt_hash: h,
                app_password: None,
            });
        }
    }
    if out.is_empty() {
        return Err(AuthError::BadCredentials);
    }
    Ok((account, out))
}

/// Whether a connection that signed in with `proof` may go on without credentials, for a request that comes in over `via`. What
/// limits the secret is asked again: an app password may have been revoked and has its protocols, a federated mailbox's own
/// password has those its marker names. A changed main password does not end a connection (nor does it in IIS, where the
/// connection keeps the token of its handshake).
pub async fn still_proven(store: &Store, account_id: i64, proof: Proof, via: Via) -> Result<bool, AuthError> {
    Ok(match proof {
        Proof::Kerberos => true,
        Proof::MainPassword => app_password::federated(store, account_id).await?.is_none_or(|f| f.allows_main(via.protocol)),
        Proof::AppPassword(id) => {
            let rows = store.active_app_passwords(account_id).await?;
            rows.iter().any(|r| r.id == id && via.protocol.is_some_and(|p| r.allows(p)))
        }
    })
}

/// What a connection signed in with (see [`still_proven`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proof {
    Kerberos,
    MainPassword,
    /// The app password with this id.
    AppPassword(i64),
}

fn target<'a>(account: &'a Account, setting: Option<&'a AuthSetting>) -> ldap::Target<'a> {
    ldap::Target {
        user: account
            .primary_address
            .split('@')
            .next()
            .unwrap_or(&account.primary_address),
        address: &account.primary_address,
        explicit_login: setting.and_then(|s| s.ldap_login.as_deref()),
    }
}

async fn authenticate_ldap(
    ldap: &LdapAuth,
    account: Account,
    setting: Option<&AuthSetting>,
    password: &str,
) -> Result<Account, AuthError> {
    let t = target(&account, setting);
    if ldap::bad_input(t.user, password) {
        tracing::info!(user = %account.primary_address, "LDAP login refused: {}", ldap::Reason::BadInput);
        return Err(AuthError::BadCredentials);
    }
    let ttl = Duration::from_secs(ldap.config().cache_ttl_secs);
    // Entries are bound to this directory configuration and the explicit login, and live under their own key.
    let binding = format!(
        "ldap#{}#{}",
        ldap.instance(),
        t.explicit_login.unwrap_or("")
    );
    let key = cache::Key {
        account: account.id,
        source: AuthSource::Ldap,
        secret: cache::Secret::Main,
    };
    if !ttl.is_zero() {
        if cache::hit(key, &binding, password) {
            return Ok(account);
        }
        // A client that keeps sending a password AD just refused would otherwise count toward the AD
        // lockout threshold on every retry.
        if cache::rejected_recently(key, &binding, password) {
            tracing::debug!(user = %account.primary_address, "LDAP login refused again without asking AD");
            return Err(AuthError::BadCredentials);
        }
    }
    match ldap.verify(t, password).await {
        Ok(bound_as) => {
            tracing::debug!(user = %account.primary_address, %bound_as, "LDAP bind succeeded");
            if !ttl.is_zero() {
                cache::insert(key, &binding, password, ttl);
            }
            Ok(account)
        }
        Err(Failure::Rejected(reason)) => {
            tracing::info!(user = %account.primary_address, %reason, "LDAP authentication refused");
            if !ttl.is_zero() && Failure::Rejected(reason).is_wrong_password() {
                cache::insert_rejected(key, &binding, password);
            }
            Err(AuthError::BadCredentials)
        }
        Err(Failure::Unavailable(why)) => {
            tracing::error!(user = %account.primary_address, %why, "LDAP authentication unavailable");
            Err(AuthError::Unavailable)
        }
    }
}

/// Outcome of [`test_login`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginCheck {
    Accepted,
    /// Refused, with the specific reason (shown to the administrator only).
    Rejected(String),
    /// The directory could not be asked.
    Unavailable(String),
}

/// Administrator check (`exmail user test-login`): verifies a password against the source that applies to
/// the mailbox, bypassing the caches, and says which source that was and why it failed.
pub async fn test_login(
    store: &Store,
    account: &Account,
    password: &str,
    ldap: Option<&LdapAuth>,
) -> Result<(AuthSource, LoginCheck), AuthError> {
    let setting = auth_setting(store, account.id).await?;
    let source = effective_source(setting.as_ref(), default_source(ldap));
    let check = match source {
        AuthSource::Local => match account.password_hash.as_deref() {
            None => LoginCheck::Rejected("no local password set".into()),
            Some(_) if password.is_empty() => LoginCheck::Rejected("empty password".into()),
            Some(h) if verify_password(password, h) => LoginCheck::Accepted,
            Some(_) => LoginCheck::Rejected("wrong password".into()),
        },
        AuthSource::Ldap => match ldap {
            None => LoginCheck::Unavailable("no [ldap] section in the configuration".into()),
            Some(l) => match l.verify(target(account, setting.as_ref()), password).await {
                Ok(_) => LoginCheck::Accepted,
                Err(Failure::Rejected(r)) => LoginCheck::Rejected(r.to_string()),
                Err(Failure::Unavailable(w)) => LoginCheck::Unavailable(w),
            },
        },
    };
    Ok((source, check))
}

/// Cache of recently verified logins, so clients that log in constantly (IMAP polling, SMTP submission,
/// HTTP Basic on every EWS/ActiveSync request) do not pay an Argon2 verification (or an AD round trip)
/// each time.
///
/// - Holds only a SHA-256 of the password under a random per-process key, never the password.
/// - Keyed by account *and* authentication source, so an account that switches between local and LDAP
///   never reuses the other source's entry.
/// - Each entry is bound to what it was verified against: for local the account's stored password hash
///   (after a password change, even by the CLI in another process, it no longer matches); for LDAP the
///   directory configuration and explicit login.
/// - Successes live for [`cache::TTL`] (local) or `[ldap] cache_ttl_secs` (LDAP, default 10 minutes).
///   For LDAP this means an AD password change, lock-out or disabling takes up to that long to affect a
///   client that still presents the old, previously accepted password. A new or wrong password is always
///   checked against AD.
/// - A password AD refused as wrong is remembered for [`cache::REJECT_TTL`] so retry loops do not drive
///   the account into AD lockout; a lockout itself is never remembered.
/// - The map is cleared if it ever reaches [`cache::MAX`] entries.
mod cache {
    use super::AuthSource;
    use sha2::{Digest, Sha256};
    use std::{
        collections::HashMap,
        sync::{LazyLock, Mutex},
        time::{Duration, Instant},
    };

    pub const TTL: Duration = Duration::from_secs(600);
    pub const REJECT_TTL: Duration = Duration::from_secs(60);
    pub const MAX: usize = 100_000;

    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    pub struct Key {
        pub account: i64,
        pub source: AuthSource,
        pub secret: Secret,
    }

    /// Which of the account's secrets an entry is about. One entry each: devices with different app passwords must not push
    /// each other out.
    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    pub enum Secret {
        Main,
        /// The app password with this row id.
        App(i64),
        /// None of the app passwords (a refused one).
        NoApp,
    }

    struct Entry {
        binding: String,
        digest: [u8; 32],
        expires: Instant,
    }

    static KEY: LazyLock<[u8; 32]> = LazyLock::new(|| {
        let mut k = [0u8; 32];
        getrandom::fill(&mut k).expect("OS random source");
        k
    });
    static OK: LazyLock<Mutex<HashMap<Key, Entry>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
    static REJECTED: LazyLock<Mutex<HashMap<Key, Entry>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    fn digest(password: &str) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(*KEY);
        h.update(password.as_bytes());
        h.finalize().into()
    }

    fn equal(a: &[u8; 32], b: &[u8; 32]) -> bool {
        a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }

    fn lookup(
        map: &Mutex<HashMap<Key, Entry>>,
        key: Key,
        binding: &str,
        password: &str,
        drop_stale: bool,
    ) -> bool {
        let d = digest(password);
        let mut map = map.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(&key) {
            Some(e) if e.expires > Instant::now() && e.binding == binding => equal(&e.digest, &d),
            Some(e) if drop_stale || e.expires <= Instant::now() => {
                map.remove(&key);
                false
            }
            _ => false,
        }
    }

    fn store(
        map: &Mutex<HashMap<Key, Entry>>,
        key: Key,
        binding: &str,
        password: &str,
        ttl: Duration,
    ) {
        let entry = Entry {
            binding: binding.to_owned(),
            digest: digest(password),
            expires: Instant::now() + ttl,
        };
        let mut map = map.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= MAX {
            map.clear();
        }
        map.insert(key, entry);
    }

    pub fn hit(key: Key, binding: &str, password: &str) -> bool {
        lookup(&OK, key, binding, password, true)
    }

    pub fn insert(key: Key, binding: &str, password: &str, ttl: Duration) {
        store(&OK, key, binding, password, ttl);
    }

    pub fn rejected_recently(key: Key, binding: &str, password: &str) -> bool {
        lookup(&REJECTED, key, binding, password, false)
    }

    pub fn insert_rejected(key: Key, binding: &str, password: &str) {
        store(&REJECTED, key, binding, password, REJECT_TTL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_round_trip() {
        let h = hash_password("s3cret!");
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password("s3cret!", &h));
        assert!(!verify_password("wrong", &h));
        assert!(!verify_password("s3cret!", "garbage"));
    }

    #[test]
    fn basic_header() {
        let v = format!("Basic {}", B64.encode("CONSOTO\\bob:pa:ss"));
        let c = Credentials::from_basic_header(&v).unwrap();
        assert_eq!(c.username, "CONSOTO\\bob");
        assert_eq!(c.password, "pa:ss", "only the first colon separates");
        assert!(Credentials::from_basic_header("Bearer abc").is_err());
        assert!(Credentials::from_basic_header("Basic !!!").is_err());
    }

    #[test]
    fn sasl_plain() {
        let c = Credentials::from_sasl_plain(&B64.encode("\0bob@example.com\0pw")).unwrap();
        assert_eq!(
            (c.username.as_str(), c.password.as_str()),
            ("bob@example.com", "pw")
        );
        let c = Credentials::from_sasl_plain(&B64.encode("bob@example.com\0bob@example.com\0pw"))
            .unwrap();
        assert_eq!(c.username, "bob@example.com");
        assert!(
            Credentials::from_sasl_plain(&B64.encode("eve@example.com\0bob@example.com\0pw"))
                .is_err()
        );
        assert!(Credentials::from_sasl_plain(&B64.encode("bob\0pw")).is_err());
    }

    #[test]
    fn login_forms() {
        assert_eq!(
            normalize_login("Bob@Example.com", None).unwrap(),
            "Bob@Example.com"
        );
        assert_eq!(
            normalize_login("CONSOTO\\bob", Some("example.com")).unwrap(),
            "bob@example.com"
        );
        assert_eq!(
            normalize_login("bob", Some("example.com")).unwrap(),
            "bob@example.com"
        );
        assert_eq!(normalize_login("bob", None), None);
    }

    /// What the integration tests used to infer from a wall-clock bound ("cached logins are faster than Argon2"),
    /// checked on the cache itself with a key no store can produce (account ids are positive), so a sibling test
    /// logging in as its own account 1 in the same process cannot evict the entry.
    #[test]
    fn local_cache_is_bound_to_the_stored_hash_and_the_password() {
        use std::time::Duration;
        let key = cache::Key {
            account: -4242,
            source: AuthSource::Local,
            secret: cache::Secret::Main,
        };
        assert!(!cache::hit(key, "hash-a", "pw"));
        cache::insert(key, "hash-a", "pw", cache::TTL);
        assert!(cache::hit(key, "hash-a", "pw"));
        assert!(
            !cache::hit(key, "hash-a", "other"),
            "a wrong password never hits"
        );
        // A changed stored hash (password change, even by the CLI) misses and drops the entry for good.
        assert!(!cache::hit(key, "hash-b", "pw"));
        assert!(!cache::hit(key, "hash-a", "pw"));
        // An expired entry is a miss.
        cache::insert(key, "hash-a", "pw", Duration::ZERO);
        assert!(!cache::hit(key, "hash-a", "pw"));
        // The other source's entry is separate.
        let ldap = cache::Key {
            account: -4242,
            source: AuthSource::Ldap,
            secret: cache::Secret::Main,
        };
        cache::insert(key, "hash-a", "pw", cache::TTL);
        assert!(!cache::hit(ldap, "hash-a", "pw"));
        // Each app password has its own entry: asking about one leaves the other's.
        let app = |id| cache::Key { secret: cache::Secret::App(id), ..key };
        cache::insert(app(2), "hash-2", "pw-2", cache::TTL);
        assert!(!cache::hit(app(1), "hash-1", "pw-2"));
        assert!(cache::hit(app(2), "hash-2", "pw-2"));
    }
}
