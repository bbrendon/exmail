//! Shared server state and HTTP authentication. `AppState` is also what the TCP protocols (SMTP, IMAP,
//! POP) receive, so every front end sees the same config, store and TLS setup.

pub mod authlog;
pub mod backend_cookie;
pub mod clientcert;
pub mod iis;
pub mod ntlm;
pub mod oauth;
pub mod oidc;
pub mod proxy;

use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use ex_auth::{AuthError, Credentials};
use ex_core::Config;
use ex_store::{Account, Store};
use std::sync::Arc;

/// State shared by every request handler.
#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub store: Store,
    /// TLS acceptor for STARTTLS / implicit TLS listeners (SMTP, IMAP, POP).
    pub tls: Option<tokio_rustls::TlsAcceptor>,
}

impl AppState {
    /// The accepted domains every component of mail flow reads (`AcceptedDomainTable`): the cached set; for a store
    /// nobody seeded yet (tests, the first moments of a process) the `domains` of the config file.
    pub fn accepted_domains(&self) -> std::sync::Arc<ex_store::accepted_domains::DomainSet> {
        self.store
            .accepted_domains_cached()
            .unwrap_or_else(|| std::sync::Arc::new(ex_store::accepted_domains::DomainSet::from_names(&self.config.domains)))
    }

    /// The domain used to complete bare or `DOMAIN\user` logins: the default accepted domain
    /// (`AcceptedDomainTable.DefaultDomainName`).
    pub fn default_domain(&self) -> Option<String> {
        self.accepted_domains().default_name().map(str::to_owned)
    }

    /// Authenticates the request from its `Authorization` header: Basic, or NTLM / Negotiate (the handshake is
    /// bound to the connection, see [`ntlm`]; a connection that finished it stays authenticated and its later
    /// requests carry no header), or an OAuth bearer token on the virtual directories that register Exchange's
    /// OAuth module (see [`oauth`]). A password login that the user's authentication policy blocks for the
    /// protocol is refused. On failure returns the 401 to send, with the challenge Exchange uses.
    pub async fn authenticate(&self, headers: &HeaderMap) -> Result<Account, Response> {
        let (account, password) = self.authenticate_inner(headers).await?;
        if password && let Some(r) = self.legacy_auth_response(&account).await {
            return Err(r);
        }
        ntlm::note_account(account.id);
        Ok(account)
    }

    /// The account, and whether it logged on with a password (Basic, NTLM, Negotiate) rather than a token.
    async fn authenticate_inner(&self, headers: &HeaderMap) -> Result<(Account, bool), Response> {
        let Some(value) = headers.get(header::AUTHORIZATION) else {
            // No credentials in this request: an NTLM-authenticated connection speaks for itself (IIS keeps the
            // identity for the life of the connection).
            if let Some(id) = ntlm::connection_identity() {
                match ex_auth::still_proven(&self.store, id.account, id.proof, via()).await {
                    Ok(true) => {}
                    Ok(false) => return Err(self.challenge()),
                    Err(e) => {
                        tracing::error!(error = %e, "store error during authentication");
                        return Err(StatusCode::INTERNAL_SERVER_ERROR.into_response());
                    }
                }
                return match self.store.account(id.account).await {
                    // Disabled or gone in AD since the handshake: the connection's identity no longer signs in.
                    Ok(a) => match self.store.account_sign_in_refused(a.id).await {
                        Ok(false) => Ok((a, true)),
                        Ok(true) => Err(self.challenge()),
                        Err(e) => {
                            tracing::error!(error = %e, "store error during authentication");
                            Err(StatusCode::INTERNAL_SERVER_ERROR.into_response())
                        }
                    },
                    Err(ex_store::Error::NotFound) => Err(self.challenge()),
                    Err(e) => {
                        tracing::error!(error = %e, "store error during authentication");
                        Err(StatusCode::INTERNAL_SERVER_ERROR.into_response())
                    }
                };
            }
            return Err(self.challenge());
        };
        // Credentials that cannot be read are wrong ones, not none: the connection does not speak for them.
        let Ok(value) = value.to_str() else { return Err(self.challenge()) };
        if let Some(token) = oauth::bearer_token(value)
            && let Some(r) = self.bearer(token, headers).await
        {
            return r.map(|a| (a, false));
        }
        if let Some((scheme, token)) = ntlm::parse_authorization(value) {
            return match ntlm::authenticate(self, scheme, token).await {
                ntlm::Step::Done(a) => Ok((a, true)),
                ntlm::Step::Challenge(h) => Err(ntlm::challenge_response(self, h)),
                ntlm::Step::Refused => Err(self.challenge()),
                ntlm::Step::Error(code) => Err(self.error_response(code)),
            };
        }
        let creds = Credentials::from_basic_header(value).map_err(|_| self.challenge())?;
        match ex_auth::authenticate_as(&self.store, &creds, self.default_domain().as_deref(), via()).await {
            Ok(a) => Ok((a, true)),
            Err(AuthError::Store(e)) => {
                tracing::error!(error = %e, "store error during authentication");
                Err(StatusCode::INTERNAL_SERVER_ERROR.into_response())
            }
            // Directory (Active Directory) unreachable: clients retry later instead of prompting for a new password.
            Err(AuthError::Unavailable) => Err(self.error_response(StatusCode::SERVICE_UNAVAILABLE)),
            Err(e) => {
                let client = proxy::current_client().map(|c| c.to_string());
                tracing::info!(user = %creds.username, client = %client.as_deref().unwrap_or("-"), error = %e, "authentication failed");
                Err(self.challenge())
            }
        }
    }

    fn error_response(&self, code: StatusCode) -> Response {
        let mut r = code.into_response();
        if code == StatusCode::SERVICE_UNAVAILABLE {
            r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("30"));
        }
        r
    }

    /// The `WWW-Authenticate` values of an initial 401, in IIS's order for the virtual directory. Autodiscover:
    /// Basic, Negotiate, NTLM (lab `analysis/live/http-autodiscover.txt`, Exchange 2016 behind IIS); ActiveSync: Basic
    /// only (lab); the others: Negotiate, NTLM, then Basic for clients without Windows authentication. The Basic realm
    /// is the request's Host name when it is one of this server's names (IIS's default realm), else the configured name.
    pub fn challenge_values(&self) -> Vec<HeaderValue> {
        let realm = ntlm::request_host().unwrap_or_else(|| self.config.hostname.to_ascii_lowercase());
        let basic = HeaderValue::from_str(&format!("Basic realm=\"{}\"", realm.replace('"', ""))).ok();
        let windows = ntlm::offers_windows_auth();
        let mut v = Vec::new();
        let basic_first = ntlm::current_protocol() == Some(ex_core::Protocol::Autodiscover);
        if basic_first {
            v.extend(basic.clone());
        }
        if windows {
            v.push(HeaderValue::from_static("Negotiate"));
            v.push(HeaderValue::from_static("NTLM"));
        }
        if !basic_first {
            v.extend(basic);
        }
        v
    }

    /// `401 Unauthorized` with the challenge list of [`AppState::challenge_values`].
    pub fn challenge(&self) -> Response {
        let mut r = StatusCode::UNAUTHORIZED.into_response();
        for v in self.challenge_values() {
            r.headers_mut().append(header::WWW_AUTHENTICATE, v);
        }
        r
    }
}

/// How the current request came in.
fn via() -> ex_auth::Via {
    ex_auth::Via { protocol: ntlm::current_protocol().and_then(app_protocol), ip: proxy::current_client() }
}

/// The app password protocol of a virtual directory (OAB downloads and RPC over HTTP belong to Outlook's MAPI).
fn app_protocol(p: ex_core::Protocol) -> Option<ex_auth::AppProtocol> {
    use ex_auth::AppProtocol as A;
    use ex_core::Protocol as P;
    Some(match p {
        P::Autodiscover => A::Autodiscover,
        P::ActiveSync => A::ActiveSync,
        P::Ews => A::Ews,
        P::MapiEmsmdb | P::MapiNspi | P::Oab | P::RpcHttp => A::Mapi,
        P::Owa | P::Ecp => A::Owa,
    })
}

/// The one cached [`ex_directory::Directory`] of the process, shared by every protocol entry point (SMTP, IMAP,
/// POP, EWS, MAPI, Autodiscover), so a permission or group change is seen by all of them at once. `AppState`
/// is constructed as a struct literal in many places, so the handle is kept in a registry keyed by data
/// directory instead of a field. Changes through the same `Store` invalidate it by event; the change counter is
/// also checked on every use (poll interval zero) so changes from other handles or processes apply at once.
pub fn directory(state: &AppState) -> ex_directory::Directory {
    use std::{collections::HashMap, path::PathBuf, sync::{Mutex, OnceLock}, time::Duration};
    static DIRS: OnceLock<Mutex<HashMap<PathBuf, ex_directory::Directory>>> = OnceLock::new();
    let mut m = DIRS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    m.entry(state.config.data_dir.clone())
        .or_insert_with(|| {
            ex_directory::Directory::with_options(state.store.clone(), ex_directory::Options { poll_interval: Duration::ZERO })
        })
        .clone()
}
