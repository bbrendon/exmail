//! HTTP `NTLM` and `Negotiate` (SPNEGO around NTLM) authentication, as IIS Windows Authentication does it.
//!
//! NTLM authenticates a *connection*, not a request: IIS (HTTP.sys) binds the handshake to the TCP connection,
//! and once it is done later requests on that connection carry no `Authorization` header and are served as the
//! authenticated user (Outlook's MAPI/HTTP relies on this). So the state lives in a [`ConnAuth`], created by
//! the accept loop for every connection and handed to the dispatcher, which makes it visible to
//! [`crate::AppState::authenticate`] through a task-local, exactly like the client address ([`crate::proxy::CLIENT`]).
//!
//! Flow, for either scheme:
//! 1. `Authorization: NTLM <Type1>` / `Negotiate <NegTokenInit{Type1}>` -> 401 `WWW-Authenticate: <scheme> <Type2>`;
//!    the challenge is remembered in the connection (one at a time, single use).
//! 2. `Authorization: ... <Type3>` -> verified against the NT hash of the mailbox; on success the connection
//!    is authenticated, the answer carries `Persistent-Auth: true` (and, for SPNEGO, the final NegTokenResp).
//! 3. Later requests without `Authorization` on the same connection reuse the identity, where the secret that proved it
//!    is still good (a revoked app password, or one not valid for the virtual directory, gets the challenge). Any new `Authorization`
//!    NTLM/Negotiate header starts over and drops the old identity; a failure leaves the connection anonymous.
//!
//! Kerberos (`[kerberos]` in the configuration) is served by [`kerberos`]: a Negotiate token whose first mechanism is
//! Kerberos (or a raw GSS-API Kerberos token) is an AP-REQ; success authenticates the connection like NTLM does.
//! Without a keytab a Negotiate token without NTLMSSP gets the plain challenge, as IIS would. Design notes and the AD pass-through plan: analysis/22-ntlm.md.

use axum::{
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_auth::{
    AuthError, Proof,
    kerberos as krb,
    ntlm::{self, ServerNames},
    spnego::{self, NegState, Token},
};
use ex_core::Protocol;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Longest `Authorization` value looked at (a Type 3 with a long workstation name is ~1 KB; base64 of
/// [`ntlm::MAX_MESSAGE`] plus the SPNEGO framing).
const MAX_HEADER: usize = 24 * 1024;
/// Longest Kerberos `Authorization` value: a service ticket carries the PAC (AD's MaxTokenSize is 48000 bytes).
const MAX_KRB_HEADER: usize = 96 * 1024;
/// How long an issued Type 2 waits for its Type 3.
const CHALLENGE_TTL: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scheme {
    Ntlm,
    Negotiate,
}

impl Scheme {
    pub fn name(self) -> &'static str {
        match self {
            Scheme::Ntlm => "NTLM",
            Scheme::Negotiate => "Negotiate",
        }
    }
}

struct Pending {
    challenge: ntlm::Challenge,
    /// The Type 1 came wrapped in a NegTokenInit: answer with NegTokenResp, not raw NTLM.
    wrapped: bool,
    /// DER of the client's MechTypeList (for the mechListMIC), when it sent one.
    mech_types_der: Option<Vec<u8>>,
    issued: Instant,
}

#[derive(Default)]
struct State {
    pending: Option<Pending>,
    /// The mailbox this connection authenticated as with NTLM/Negotiate, and with what.
    identity: Option<Identity>,
    /// The client the pending handshake or the identity belongs to (behind a proxy the address it reports).
    client: Option<std::net::IpAddr>,
}

impl State {
    /// Forgets the sign-in when another client's request comes over the connection. Directly connected clients never
    /// change; a proxy that shares its connections to us between clients would otherwise hand one user's sign-in to the next.
    fn for_client(&mut self, client: Option<std::net::IpAddr>) {
        if self.client != client {
            if self.identity.is_some() || self.pending.is_some() {
                tracing::warn!(was = ?self.client, now = ?client, "a signed-in connection carries another client's request: the proxy pools its connections (docs/haproxy.md, http-reuse); sign-in dropped");
            }
            *self = State { client, ..State::default() };
        }
    }
}

/// Who a connection is, and what proved it: the secret's own limits hold for every later request
/// ([`ex_auth::still_proven`]).
#[derive(Clone, Copy)]
pub(crate) struct Identity {
    pub account: i64,
    pub proof: Proof,
}

/// The authentication state of one TCP connection. Cloning shares it.
#[derive(Clone, Default)]
pub struct ConnAuth(Arc<Mutex<State>>);

impl ConnAuth {
    /// The state as the current request's client may see it.
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.for_client(crate::proxy::current_client());
        s
    }
}

/// What one request's authentication decided, for the response to carry.
#[derive(Default)]
struct Outcome {
    /// The handshake finished on this request: IIS adds `Persistent-Auth: true`.
    completed: bool,
    /// The final SPNEGO token of a completed Negotiate handshake.
    final_header: Option<HeaderValue>,
    /// The account this request authenticated as (the front end's anchor mailbox for the back-end cookie).
    account: Option<i64>,
    /// The answer was written by the OAuth module or the legacy-auth check (ASP.NET), not by IIS itself.
    module_answer: bool,
}

struct Request {
    conn: ConnAuth,
    proto: Option<Protocol>,
    /// `https://<host>[:port]` as the OAuth audience check sees the request URL (see [`crate::oauth::trusted_base`]);
    /// empty outside the dispatcher.
    base: String,
    path: String,
    outcome: Mutex<Outcome>,
}

tokio::task_local! {
    static REQUEST: Arc<Request>;
}

/// Runs `f` (the handling of one request) with the connection's authentication state and the virtual directory
/// visible to [`crate::AppState::authenticate`].
pub async fn scope<F: std::future::Future>(conn: ConnAuth, proto: Option<Protocol>, f: F) -> F::Output {
    scope_for(conn, proto, String::new(), String::new(), f).await
}

/// [`scope`] with the request URL's authority base and path, which OAuth bearer authentication needs.
pub async fn scope_for<F: std::future::Future>(conn: ConnAuth, proto: Option<Protocol>, base: String, path: String, f: F) -> F::Output {
    REQUEST.scope(Arc::new(Request { conn, proto, base, path, outcome: Mutex::default() }), f).await
}

/// The virtual directory, URL base and path of the current request, when the dispatcher set them.
pub(crate) fn request_url() -> Option<(Protocol, String)> {
    REQUEST
        .try_with(|r| match (r.proto, r.base.is_empty()) {
            (Some(p), false) => Some((p, format!("{}{}", r.base, r.path))),
            _ => None,
        })
        .ok()
        .flatten()
}

/// Marks the answer as written by the OAuth module / legacy-auth check (ASP.NET headers, see `iis::finish`).
pub(crate) fn note_module_answer() {
    let _ = REQUEST.try_with(|r| r.outcome.lock().unwrap_or_else(|e| e.into_inner()).module_answer = true);
}

/// Whether [`note_module_answer`] was called for the current request.
pub fn module_answer() -> bool {
    REQUEST.try_with(|r| r.outcome.lock().unwrap_or_else(|e| e.into_inner()).module_answer).unwrap_or(false)
}

/// The virtual directory of the current request.
pub(crate) fn current_protocol() -> Option<Protocol> {
    REQUEST.try_with(|r| r.proto).ok().flatten()
}

/// Records the account the request authenticated as, for [`authenticated_account`].
pub(crate) fn note_account(id: i64) {
    let _ = REQUEST.try_with(|r| r.outcome.lock().unwrap_or_else(|e| e.into_inner()).account = Some(id));
}

/// The account the current request authenticated as, if it did (and `decorate` has not run yet or ran before).
pub fn authenticated_account() -> Option<i64> {
    REQUEST.try_with(|r| r.outcome.lock().unwrap_or_else(|e| e.into_inner()).account).ok().flatten()
}

/// Adds what the authentication of this request owes the response: `Persistent-Auth: true` on the answer that
/// completes a handshake (lab: only that one) and the final `WWW-Authenticate: Negotiate <token>`.
pub fn decorate(mut resp: Response) -> Response {
    let Ok(out) = REQUEST.try_with(|r| {
        let mut o = r.outcome.lock().unwrap_or_else(|e| e.into_inner());
        let (account, module) = (o.account, o.module_answer);
        let mut out = std::mem::take(&mut *o);
        o.account = account;
        o.module_answer = module;
        out.account = None;
        out
    }) else {
        return resp;
    };
    if out.completed {
        resp.headers_mut().insert("persistent-auth", HeaderValue::from_static("true"));
    }
    if let Some(h) = out.final_header {
        resp.headers_mut().append(header::WWW_AUTHENTICATE, h);
    }
    resp
}

/// The host name (no port) of the current request when it is one of this server's names (see
/// [`crate::oauth::trusted_base`]); `None` outside the dispatcher.
pub(crate) fn request_host() -> Option<String> {
    REQUEST
        .try_with(|r| {
            let h = r.base.strip_prefix("https://")?;
            let name = match h.rsplit_once(':') {
                Some((n, p)) if p.bytes().all(|b| b.is_ascii_digit()) => n,
                _ => h,
            };
            (!name.is_empty()).then(|| name.to_owned())
        })
        .ok()
        .flatten()
}

/// The schemes a virtual directory offers, in IIS's order. ActiveSync is Basic only (lab: its 401 lists one
/// scheme, also after a failed NTLM attempt); the others offer Windows authentication, and Basic stays for clients
/// without it.
pub fn offers_windows_auth() -> bool {
    REQUEST.try_with(|r| r.proto != Some(Protocol::ActiveSync)).unwrap_or(true)
}

fn with_request<T>(f: impl FnOnce(&Request) -> T) -> T {
    let mut f = Some(f);
    match REQUEST.try_with(|r| f.take().map(|f| f(r))) {
        Ok(Some(v)) => v,
        // Called outside the dispatcher (unit tests of a handler): a connection that lives for this call only.
        _ => (f.take().expect("not consumed when the task-local is missing"))(&Request {
            conn: ConnAuth::default(),
            proto: None,
            base: String::new(),
            path: String::new(),
            outcome: Mutex::default(),
        }),
    }
}

/// What the current connection is already authenticated as (NTLM/Negotiate), if anything.
pub(crate) fn connection_identity() -> Option<Identity> {
    with_request(|r| r.conn.state().identity)
}

/// Splits `Authorization: <scheme> <token>` into a Windows scheme and its base64 token; `None` for Basic and
/// anything else.
pub fn parse_authorization(value: &str) -> Option<(Scheme, &str)> {
    let value = value.trim();
    let (scheme, token) = value.split_once(' ').map_or((value, ""), |(s, t)| (s, t.trim()));
    if scheme.eq_ignore_ascii_case("ntlm") {
        Some((Scheme::Ntlm, token))
    } else if scheme.eq_ignore_ascii_case("negotiate") {
        Some((Scheme::Negotiate, token))
    } else {
        None
    }
}

/// Outcome of handling one NTLM/Negotiate `Authorization` header.
pub enum Step {
    /// Authenticated as this mailbox.
    Done(ex_store::Account),
    /// Answer 401 with this `WWW-Authenticate` value first (a Type 2) .
    Challenge(HeaderValue),
    /// Not authenticated: answer the plain challenge and let the client start over.
    Refused,
    /// A server-side failure.
    Error(StatusCode),
}

fn header_value(scheme: Scheme, token: &[u8]) -> Option<HeaderValue> {
    HeaderValue::from_str(&format!("{} {}", scheme.name(), B64.encode(token))).ok()
}

/// Handles `Authorization: NTLM|Negotiate <token>`.
pub async fn authenticate(state: &crate::AppState, scheme: Scheme, token_b64: &str) -> Step {
    with_request(|r| r.conn.state().identity = None);
    let kerberos = scheme == Scheme::Negotiate && state.config.kerberos.is_some();
    if token_b64.len() > if kerberos { MAX_KRB_HEADER } else { MAX_HEADER } {
        return Step::Refused;
    }
    // `Authorization: NTLM` with no token only asks for the challenge list.
    let Ok(token) = B64.decode(token_b64) else { return Step::Refused };
    if token.is_empty() || !offers_windows_auth() {
        return Step::Refused;
    }
    if kerberos && let Some(step) = kerberos_step(state, &token).await {
        return step;
    }
    // NTLM messages are small; a longer token that was not Kerberos is not served.
    if token_b64.len() > MAX_HEADER {
        return Step::Refused;
    }
    let names = ServerNames::from_config(&state.config.hostname, &state.config.domains);

    // What the client sent: a raw NTLM message (either scheme), or SPNEGO (Negotiate).
    let (message, wrapped, mech_types_der, mech_list_mic) = if token.starts_with(ntlm::SIGNATURE) {
        (token, false, None, None)
    } else if scheme == Scheme::Negotiate {
        match spnego::parse(&token) {
            Some(Token::Init { mech_types, mech_types_der, mech_token }) => {
                // Kerberos (or anything but NTLMSSP) cannot be served without a keytab: the plain challenge.
                if !mech_types.iter().any(|m| m == spnego::OID_NTLMSSP) {
                    return Step::Refused;
                }
                match mech_token {
                    Some(t) => (t, true, Some(mech_types_der), None),
                    None => return Step::Refused,
                }
            }
            Some(Token::Resp { response_token: Some(t), mech_list_mic }) => (t, true, None, mech_list_mic),
            _ => return Step::Refused,
        }
    } else {
        return Step::Refused;
    };
    if message.len() < 12 || !message.starts_with(ntlm::SIGNATURE) {
        return Step::Refused;
    }
    match u32::from_le_bytes(message[8..12].try_into().expect("length checked")) {
        1 => type1(scheme, &names, message, wrapped, mech_types_der),
        3 => type3(state, scheme, &message, mech_list_mic).await,
        _ => Step::Refused,
    }
}

/// A Kerberos AP-REQ in a Negotiate token (raw GSS-API, or the first mechanism of a NegTokenInit): `None` when the
/// token is something else (NTLM), otherwise the outcome.
async fn kerberos_step(state: &crate::AppState, token: &[u8]) -> Option<Step> {
    let (wrapped, framed) = match spnego::parse(token) {
        Some(Token::Init { mech_types, mech_token: Some(t), .. }) if mech_types.first().is_some_and(|m| krb::is_krb5_oid(m)) => (true, t),
        Some(_) => return None,
        None => (false, token.to_vec()),
    };
    let (oid, id, ap_req) = krb::unwrap_gss(&framed)?;
    if id != krb::TOK_AP_REQ {
        return Some(Step::Refused);
    }
    let cfg = state.config.kerberos.as_ref()?;
    let client = crate::proxy::current_client().map(|c| c.to_string());
    let client = client.as_deref().unwrap_or("-");
    let Some(acceptor) = krb::acceptor(cfg, &state.config.hostname, &state.config.domains) else { return Some(Step::Refused) };
    let accepted = match acceptor.accept(ap_req) {
        Ok(a) => a,
        Err(e) => {
            tracing::info!(client, error = %e, "Kerberos authentication failed");
            return Some(Step::Refused);
        }
    };
    let who = format!("{}@{}", accepted.user, accepted.realm);
    let account = match krb::account_for(&state.store, &accepted.user, &accepted.realm, &state.config.domains, state.default_domain().as_deref()).await {
        Ok(a) => a,
        Err(AuthError::Store(e)) => {
            tracing::error!(error = %e, "store error during Kerberos authentication");
            return Some(Step::Error(StatusCode::INTERNAL_SERVER_ERROR));
        }
        Err(AuthError::Unavailable) => return Some(Step::Error(StatusCode::SERVICE_UNAVAILABLE)),
        Err(e) => {
            tracing::info!(user = %who, client, error = %e, "Kerberos authentication failed: no mailbox");
            return Some(Step::Refused);
        }
    };
    // Mutual authentication: the AP-REP, in a NegTokenResp (accept-completed) for SPNEGO, bare GSS-API otherwise.
    let rep = accepted.ap_rep.as_deref().map(|r| krb::wrap_gss(oid, krb::TOK_AP_REP, r));
    let final_header = if wrapped {
        header_value(Scheme::Negotiate, &spnego::resp(NegState::AcceptCompleted, Some(oid), rep.as_deref(), None))
    } else {
        rep.and_then(|r| header_value(Scheme::Negotiate, &r))
    };
    with_request(|r| {
        r.conn.state().identity = Some(Identity { account: account.id, proof: Proof::Kerberos });
        let mut o = r.outcome.lock().unwrap_or_else(|e| e.into_inner());
        o.completed = true;
        o.final_header = final_header;
    });
    tracing::debug!(user = %account.primary_address, "Kerberos authentication succeeded");
    Some(Step::Done(account))
}

fn type1(scheme: Scheme, names: &ServerNames, type1: Vec<u8>, wrapped: bool, mech_types_der: Option<Vec<u8>>) -> Step {
    let challenge = match ntlm::challenge(names, &type1) {
        Ok(c) => c,
        Err(e) => {
            tracing::debug!(error = %e, "NTLM Type 1 refused");
            return Step::Refused;
        }
    };
    let out = if wrapped {
        spnego::resp(NegState::AcceptIncomplete, Some(spnego::OID_NTLMSSP), Some(&challenge.type2), None)
    } else {
        challenge.type2.clone()
    };
    let Some(h) = header_value(scheme, &out) else { return Step::Refused };
    with_request(|r| r.conn.state().pending = Some(Pending { challenge, wrapped, mech_types_der, issued: Instant::now() }));
    Step::Challenge(h)
}

async fn type3(state: &crate::AppState, scheme: Scheme, message: &[u8], client_mic: Option<Vec<u8>>) -> Step {
    // Single use: whatever the outcome, this challenge is spent.
    let Some(pending) = with_request(|r| r.conn.state().pending.take()) else { return Step::Refused };
    if pending.issued.elapsed() > CHALLENGE_TTL {
        return Step::Refused;
    }
    let t3 = match ntlm::parse_authenticate(message) {
        Ok(t) => t,
        Err(e) => {
            tracing::debug!(error = %e, "NTLM Type 3 refused");
            return Step::Refused;
        }
    };
    let names = ServerNames::from_config(&state.config.hostname, &state.config.domains);
    let client = crate::proxy::current_client().map(|c| c.to_string());
    let who = if t3.domain.is_empty() { t3.user.clone() } else { format!("{}\\{}", t3.domain, t3.user) };
    let fail = |why: &dyn std::fmt::Display| {
        tracing::info!(user = %who, client = %client.as_deref().unwrap_or("-"), error = %why, "NTLM authentication failed");
        Step::Refused
    };
    // A domain that is not ours is another domain's user: IIS would pass it to that domain's controller.
    if !t3.user.contains('@') && !names.is_own_domain(&t3.domain) && !state.config.domains.iter().any(|d| names_match(d, &t3.domain)) {
        return fail(&"unknown domain");
    }
    let via = crate::via();
    let (account, candidates) = match ex_auth::ntlm_candidates(&state.store, &t3.user, &t3.domain, state.default_domain().as_deref(), via).await {
        Ok(v) => v,
        Err(AuthError::Store(e)) => {
            tracing::error!(error = %e, "store error during NTLM authentication");
            return Step::Error(StatusCode::INTERNAL_SERVER_ERROR);
        }
        Err(AuthError::Unavailable) => return Step::Error(StatusCode::SERVICE_UNAVAILABLE),
        Err(e) => return fail(&e),
    };
    let mut verified = None;
    let mut last_err = None;
    for c in &candidates {
        match ntlm::verify(&pending.challenge, message, &t3, &c.nt_hash) {
            Ok(s) => {
                verified = Some((s, c));
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }
    let Some((session, matched)) = verified else {
        return match last_err {
            Some(e) => fail(&e),
            None => fail(&"no credentials"),
        };
    };
    let proof = matched.app_password.as_ref().map_or(Proof::MainPassword, |row| Proof::AppPassword(row.id));
    ex_auth::app_password::note_ntlm_success(&state.store, matched, via.ip).await;
    // SPNEGO: the final NegTokenResp, with the server's mechListMIC when the client sent one
    // (RFC 4178 5.4; MS-SPNG 3.1.5.1). A client MIC that does not verify is logged, not fatal: the NTLM
    // proof above already authenticated the user.
    let final_header = if pending.wrapped && scheme == Scheme::Negotiate {
        let mic = match (&client_mic, &pending.mech_types_der) {
            (Some(c), Some(der)) => {
                if session.mic(false, der).is_none_or(|m| m[..] != c[..]) {
                    tracing::debug!(user = %who, "SPNEGO mechListMIC of the client did not verify");
                }
                session.mic(true, der)
            }
            _ => None,
        };
        header_value(scheme, &spnego::resp(NegState::AcceptCompleted, None, None, mic.as_ref().map(|m| &m[..])))
    } else {
        None
    };
    with_request(|r| {
        r.conn.state().identity = Some(Identity { account: account.id, proof });
        let mut o = r.outcome.lock().unwrap_or_else(|e| e.into_inner());
        o.completed = true;
        o.final_header = final_header;
    });
    tracing::debug!(user = %account.primary_address, scheme = scheme.name(), "NTLM authentication succeeded");
    Step::Done(account)
}

fn names_match(domain: &str, claimed: &str) -> bool {
    domain.eq_ignore_ascii_case(claimed) || domain.split('.').next().is_some_and(|l| l.eq_ignore_ascii_case(claimed))
}

/// The 401 that answers a Type 1: the Type 2 first, then the other schemes still on offer.
pub fn challenge_response(state: &crate::AppState, first: HeaderValue) -> Response {
    let used = first.to_str().ok().and_then(|v| v.split(' ').next()).unwrap_or("").to_owned();
    let mut r = StatusCode::UNAUTHORIZED.into_response();
    r.headers_mut().append(header::WWW_AUTHENTICATE, first);
    for v in state.challenge_values() {
        if !v.to_str().unwrap_or("").split(' ').next().is_some_and(|s| s.eq_ignore_ascii_case(&used)) {
            r.headers_mut().append(header::WWW_AUTHENTICATE, v);
        }
    }
    r
}
