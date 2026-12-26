//! `authenticate` against an in-process fake LDAP server (BER over TCP, optionally TLS), so the whole
//! chain runs: account lookup, per-user source, bind / search-then-bind, error mapping, failover, cache.

use ex_auth::{
    AuthError, AuthSetting, Credentials, LdapAuth, LoginCheck, auth_setting, authenticate_with,
    set_auth_setting, test_login,
};
use ex_core::config::AuthSource;
use ex_store::Store;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpListener,
};

// ------------------------------------------------------------------------------ BER helpers

fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match content.len() {
        n if n < 128 => out.push(n as u8),
        n if n < 256 => out.extend([0x81, n as u8]),
        n => out.extend([0x82, (n >> 8) as u8, n as u8]),
    }
    out.extend(content);
    out
}

/// Splits one TLV off the front: (tag, content, rest).
fn split(buf: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *buf.first()?;
    let b1 = *buf.get(1)? as usize;
    let (len, off) = if b1 < 128 {
        (b1, 2)
    } else {
        let n = b1 & 0x7f;
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | *buf.get(2 + i)? as usize;
        }
        (len, 2 + n)
    };
    let content = buf.get(off..off + len)?;
    Some((tag, content, &buf[off + len..]))
}

async fn read_message<S: AsyncRead + Unpin>(s: &mut S) -> Option<Vec<u8>> {
    let mut head = vec![0u8; 2];
    s.read_exact(&mut head).await.ok()?;
    let mut total = head.clone();
    let len = if head[1] < 128 {
        head[1] as usize
    } else {
        let n = (head[1] & 0x7f) as usize;
        let mut lb = vec![0u8; n];
        s.read_exact(&mut lb).await.ok()?;
        total.extend(&lb);
        lb.iter().fold(0usize, |a, b| (a << 8) | *b as usize)
    };
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).await.ok()?;
    total.extend(body);
    Some(total)
}

fn result(op: u8, id: &[u8], rc: u8, diag: &str) -> Vec<u8> {
    let mut r = tlv(0x0a, &[rc]);
    r.extend(tlv(0x04, b""));
    r.extend(tlv(0x04, diag.as_bytes()));
    let mut m = tlv(0x02, id);
    m.extend(tlv(op, &r));
    tlv(0x30, &m)
}

fn entry(id: &[u8], dn: &str) -> Vec<u8> {
    let mut e = tlv(0x04, dn.as_bytes());
    e.extend(tlv(0x30, b""));
    let mut m = tlv(0x02, id);
    m.extend(tlv(0x64, &e));
    tlv(0x30, &m)
}

// ------------------------------------------------------------------------------ the fake server

#[derive(Clone)]
enum Verdict {
    Ok,
    /// invalidCredentials with this AD data code.
    Ad(&'static str),
}

#[derive(Default)]
struct State {
    /// bind name (lowercase) -> (password, verdict when the password is right)
    users: HashMap<String, (String, Verdict)>,
    /// search: substring of the request -> DNs returned
    directory: Vec<(String, Vec<String>)>,
    /// every bind with its name (password never recorded)
    binds: Vec<String>,
    searches: usize,
    /// accept an empty-password bind with a name as "anonymous success" like AD
    anonymous_ok: bool,
}

struct Fake {
    port: u16,
    state: Arc<Mutex<State>>,
}

impl Fake {
    async fn start(
        users: &[(&str, &str, Verdict)],
        tls: Option<tokio_rustls::TlsAcceptor>,
    ) -> Fake {
        Fake::start_mode(users, tls, false).await
    }

    /// `starttls`: the connection starts in clear text and upgrades after the StartTLS extended request.
    async fn start_mode(
        users: &[(&str, &str, Verdict)],
        tls: Option<tokio_rustls::TlsAcceptor>,
        starttls: bool,
    ) -> Fake {
        let state = Arc::new(Mutex::new(State {
            anonymous_ok: true,
            ..Default::default()
        }));
        for (n, p, v) in users {
            state
                .lock()
                .unwrap()
                .users
                .insert(n.to_lowercase(), (p.to_string(), v.clone()));
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let st = state.clone();
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    return;
                };
                let (st, tls) = (st.clone(), tls.clone());
                tokio::spawn(async move {
                    match tls {
                        Some(acc) if starttls => {
                            let mut sock = sock;
                            let Some(msg) = read_message(&mut sock).await else {
                                return;
                            };
                            let (_, body, _) = split(&msg).unwrap();
                            let (_, id, rest) = split(body).unwrap();
                            let (op, _, _) = split(rest).unwrap();
                            assert_eq!(op, 0x77, "first request must be StartTLS");
                            let mut r = tlv(0x0a, &[0]);
                            r.extend(tlv(0x04, b""));
                            r.extend(tlv(0x04, b""));
                            let mut m = tlv(0x02, id);
                            m.extend(tlv(0x78, &r));
                            sock.write_all(&tlv(0x30, &m)).await.unwrap();
                            if let Ok(s) = acc.accept(sock).await {
                                serve(s, st).await
                            }
                        }
                        Some(acc) => {
                            if let Ok(s) = acc.accept(sock).await {
                                serve(s, st).await
                            }
                        }
                        None => serve(sock, st).await,
                    }
                });
            }
        });
        Fake { port, state }
    }

    fn url(&self, scheme: &str) -> String {
        format!("{scheme}://localhost:{}", self.port)
    }
    fn binds(&self) -> Vec<String> {
        self.state.lock().unwrap().binds.clone()
    }
    fn directory(&self, needle: &str, dns: &[&str]) {
        self.state
            .lock()
            .unwrap()
            .directory
            .push((needle.into(), dns.iter().map(|s| s.to_string()).collect()));
    }
}

async fn serve<S: AsyncRead + AsyncWrite + Unpin>(mut s: S, st: Arc<Mutex<State>>) {
    while let Some(msg) = read_message(&mut s).await {
        let Some((_, body, _)) = split(&msg) else {
            return;
        };
        let Some((_, id, rest)) = split(body) else {
            return;
        };
        let Some((op, content, _)) = split(rest) else {
            return;
        };
        let reply = match op {
            0x60 => {
                // BindRequest { version, name, [0] password }
                let (_, _, r) = split(content).unwrap();
                let (_, name, r) = split(r).unwrap();
                let (_, pw, _) = split(r).unwrap();
                let name = String::from_utf8_lossy(name).to_string();
                let pw = String::from_utf8_lossy(pw).to_string();
                let mut g = st.lock().unwrap();
                g.binds.push(name.clone());
                match g.users.get(&name.to_lowercase()).cloned() {
                    _ if pw.is_empty() && g.anonymous_ok => result(0x61, id, 0, ""),
                    Some((p, v)) if p == pw => match v {
                        Verdict::Ok => result(0x61, id, 0, ""),
                        Verdict::Ad(code) => result(
                            0x61,
                            id,
                            49,
                            &format!(
                                "80090308: LdapErr: DSID-0C090569, comment: AcceptSecurityContext error, data {code}, v4563"
                            ),
                        ),
                    },
                    _ => result(
                        0x61,
                        id,
                        49,
                        "80090308: LdapErr: DSID-0C090569, comment: AcceptSecurityContext error, data 52e, v4563",
                    ),
                }
            }
            0x63 => {
                let mut g = st.lock().unwrap();
                g.searches += 1;
                let text = String::from_utf8_lossy(content).to_string();
                let mut out = Vec::new();
                let hit = g
                    .directory
                    .iter()
                    .find(|(needle, _)| text.contains(needle.as_str()))
                    .cloned();
                if let Some((_, dns)) = hit {
                    for dn in &dns {
                        out.extend(entry(id, dn));
                    }
                }
                out.extend(result(0x65, id, 0, ""));
                out
            }
            0x42 => return,
            _ => result(0x78, id, 2, "unsupported"),
        };
        if s.write_all(&reply).await.is_err() {
            return;
        }
    }
}

// ------------------------------------------------------------------------------ fixtures

async fn store_with(
    addr: &str,
    local_pw: Option<&str>,
) -> (Store, tempfile::TempDir, ex_store::Account) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    // The login cache is process-global and keyed by account id, and every fresh store hands out id 1 first, so
    // tests running in parallel would evict each other's entries. Give every account of every test its own id
    // by burning a distinct number of ids first (the ids are only unique within one store).
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    for i in 0..NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
        store
            .create_account(&format!("filler{i}@filler.invalid"), "Filler", None)
            .await
            .unwrap();
    }
    let hash = local_pw.map(ex_auth::hash_password);
    let acct = store
        .create_account(addr, "Test", hash.as_deref())
        .await
        .unwrap();
    (store, dir, acct)
}

fn ldap(extra: &str) -> LdapAuth {
    let cfg = ex_core::Config::from_toml(&format!("hostname = \"h\"\n[ldap]\n{extra}"))
        .unwrap()
        .ldap
        .unwrap();
    LdapAuth::new(&cfg).unwrap()
}

fn creds(user: &str, pw: &str) -> Credentials {
    Credentials {
        username: user.into(),
        password: pw.into(),
    }
}

async fn login(
    store: &Store,
    ldap: &LdapAuth,
    user: &str,
    pw: &str,
) -> Result<ex_store::Account, AuthError> {
    authenticate_with(store, &creds(user, pw), Some("contoso.com"), Some(ldap)).await
}

async fn set_ldap(store: &Store, id: i64, login: Option<&str>) {
    let s = AuthSetting {
        source: AuthSource::Ldap,
        ldap_login: login.map(str::to_owned),
    };
    set_auth_setting(store, id, &s).await.unwrap();
}

const AD_PW: &str = "Ad-passw0rd!";

// ------------------------------------------------------------------------------ tests

#[tokio::test]
async fn direct_bind_success_and_failures() {
    let fake = Fake::start(
        &[
            ("bob@contoso.com", AD_PW, Verdict::Ok),
            ("lock@contoso.com", AD_PW, Verdict::Ad("775")),
            ("dis@contoso.com", AD_PW, Verdict::Ad("533")),
            ("exp@contoso.com", AD_PW, Verdict::Ad("532")),
            ("must@contoso.com", AD_PW, Verdict::Ad("773")),
        ],
        None,
    )
    .await;
    for user in ["bob", "lock", "dis", "exp", "must"] {
        // A fresh directory object per mailbox: every test store numbers its accounts from 1, and cache
        // entries are bound to the directory instance.
        let l = ldap(&format!(
            "urls = [\"{}\"]\nallow_plaintext = true\nlogin_template = \"{{user}}@contoso.com\"",
            fake.url("ldap")
        ));
        let (store, _d, acct) = store_with(&format!("{user}@contoso.com"), None).await;
        set_ldap(&store, acct.id, None).await;
        let r = login(&store, &l, &format!("{user}@contoso.com"), AD_PW).await;
        if user == "bob" {
            assert_eq!(r.unwrap().primary_address, "bob@contoso.com");
            // DOMAIN\user and bare forms resolve to the same account and the same bind name.
            assert!(login(&store, &l, "CONTOSO\\bob", AD_PW).await.is_ok());
        } else {
            assert!(
                matches!(r, Err(AuthError::BadCredentials)),
                "{user}: disabled/locked/expired/must-change are plain refusals: {r:?}"
            );
        }
    }
    // The bind name came from the mailbox, not from what was typed.
    assert!(
        fake.binds().iter().all(|b| b.ends_with("@contoso.com")),
        "{:?}",
        fake.binds()
    );

    let l = ldap(&format!(
        "urls = [\"{}\"]\nallow_plaintext = true\nlogin_template = \"{{user}}@contoso.com\"",
        fake.url("ldap")
    ));
    let (store, _d, acct) = store_with("bob2@contoso.com", None).await;
    set_ldap(&store, acct.id, None).await;
    assert!(
        matches!(
            login(&store, &l, "bob2@contoso.com", "wrong").await,
            Err(AuthError::BadCredentials)
        ),
        "unknown to AD"
    );
}

#[tokio::test]
async fn empty_and_control_character_passwords_never_reach_ad() {
    // The fake behaves like AD: an empty-password bind with a name "succeeds" (unauthenticated bind).
    let fake = Fake::start(&[("bob@contoso.com", AD_PW, Verdict::Ok)], None).await;
    let l = ldap(&format!(
        "urls = [\"{}\"]\nallow_plaintext = true\nlogin_template = \"{{address}}\"\ncache_ttl_secs = 0",
        fake.url("ldap")
    ));
    let (store, _d, acct) = store_with("bob@contoso.com", Some("local-pw")).await;
    set_ldap(&store, acct.id, None).await;
    for pw in ["", "pw\r\nx", "a\0b", "tab\there"] {
        assert!(
            matches!(
                login(&store, &l, "bob@contoso.com", pw).await,
                Err(AuthError::BadCredentials)
            ),
            "{pw:?}"
        );
    }
    assert!(
        fake.binds().is_empty(),
        "nothing was sent to the directory: {:?}",
        fake.binds()
    );
    // Local accounts reject the empty password too.
    set_auth_setting(
        &store,
        acct.id,
        &AuthSetting {
            source: AuthSource::Local,
            ldap_login: None,
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        login(&store, &l, "bob@contoso.com", "").await,
        Err(AuthError::BadCredentials)
    ));
    assert!(
        login(&store, &l, "bob@contoso.com", "local-pw")
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn directory_down_is_a_temporary_failure_and_failover_works() {
    // A port that refuses connections for the whole test: bound and never listening, on both addresses of
    // "localhost". (A port taken from a listener that was then closed can be given to another test's server.)
    let (closed, _held) = loop {
        let v4 = tokio::net::TcpSocket::new_v4().unwrap();
        v4.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let port = v4.local_addr().unwrap().port();
        // No IPv6 on the machine: nothing can listen there either.
        let Ok(v6) = tokio::net::TcpSocket::new_v6() else {
            break (port, (v4, None));
        };
        match v6.bind(format!("[::1]:{port}").parse().unwrap()) {
            Ok(()) => break (port, (v4, Some(v6))),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
            Err(_) => break (port, (v4, None)),
        }
    };
    let (store, _d, acct) = store_with("bob@contoso.com", None).await;
    set_ldap(&store, acct.id, None).await;
    let down = ldap(&format!(
        "urls = [\"ldap://localhost:{closed}\"]\nallow_plaintext = true\nlogin_template = \"{{address}}\""
    ));
    assert!(matches!(
        login(&store, &down, "bob@contoso.com", AD_PW).await,
        Err(AuthError::Unavailable)
    ));
    // A refused bind on a reachable DC is not "unavailable".
    let fake = Fake::start(&[("bob@contoso.com", AD_PW, Verdict::Ok)], None).await;
    let both = ldap(&format!(
        "urls = [\"ldap://localhost:{closed}\", \"{}\"]\nallow_plaintext = true\nlogin_template = \"{{address}}\"",
        fake.url("ldap")
    ));
    assert!(
        login(&store, &both, "bob@contoso.com", AD_PW).await.is_ok(),
        "second DC answers"
    );
    assert!(matches!(
        login(&store, &both, "bob@contoso.com", "nope").await,
        Err(AuthError::BadCredentials)
    ));

    // Plain ldap:// without allow_plaintext means StartTLS: the fake does not offer it, so no password is sent.
    let strict = ldap(&format!(
        "urls = [\"{}\"]\nlogin_template = \"{{address}}\"",
        fake.url("ldap")
    ));
    let before = fake.binds().len();
    assert!(matches!(
        login(&store, &strict, "bob@contoso.com", AD_PW).await,
        Err(AuthError::Unavailable)
    ));
    assert_eq!(
        fake.binds().len(),
        before,
        "no bind was attempted without TLS"
    );

    // An LDAP-mode mailbox with no [ldap] section is a temporary failure, never a wrong password.
    let r = authenticate_with(&store, &creds("bob@contoso.com", AD_PW), None, None).await;
    assert!(matches!(r, Err(AuthError::Unavailable)));
}

#[tokio::test]
async fn search_then_bind() {
    let fake = Fake::start(
        &[
            ("CN=Svc,DC=contoso,DC=com", "svc-pw", Verdict::Ok),
            ("CN=Bob B,OU=Staff,DC=contoso,DC=com", AD_PW, Verdict::Ok),
        ],
        None,
    )
    .await;
    fake.directory("bob@contoso.com", &["CN=Bob B,OU=Staff,DC=contoso,DC=com"]);
    fake.directory(
        "dup@contoso.com",
        &["CN=A,DC=contoso,DC=com", "CN=B,DC=contoso,DC=com"],
    );
    let dir = tempfile::tempdir().unwrap();
    let pwfile = dir.path().join("svc.pw");
    std::fs::write(&pwfile, "svc-pw\n").unwrap();
    let l = ldap(&format!(
        "urls = [\"{}\"]\nallow_plaintext = true\nbind_dn = \"CN=Svc,DC=contoso,DC=com\"\nbind_password_file = {:?}\nbase_dn = \"DC=contoso,DC=com\"\ncache_ttl_secs = 0",
        fake.url("ldap"),
        pwfile.display().to_string()
    ));

    let (store, _d, bob) = store_with("bob@contoso.com", None).await;
    set_ldap(&store, bob.id, None).await;
    assert!(login(&store, &l, "bob@contoso.com", AD_PW).await.is_ok());
    assert!(
        fake.binds()
            .contains(&"CN=Bob B,OU=Staff,DC=contoso,DC=com".to_owned()),
        "bound as the found DN"
    );
    assert!(matches!(
        login(&store, &l, "bob@contoso.com", "bad").await,
        Err(AuthError::BadCredentials)
    ));

    // The service connection is reused (pool): one service bind for several logins.
    let svc_binds = fake
        .binds()
        .iter()
        .filter(|b| b.starts_with("CN=Svc"))
        .count();
    assert_eq!(svc_binds, 1, "pooled search connection");

    // No match / several matches: refused, and nothing is guessed.
    let (s2, _d2, nobody) = store_with("nobody@contoso.com", None).await;
    set_ldap(&s2, nobody.id, None).await;
    assert!(matches!(
        login(&s2, &l, "nobody@contoso.com", AD_PW).await,
        Err(AuthError::BadCredentials)
    ));
    let (s3, _d3, dup) = store_with("dup@contoso.com", None).await;
    set_ldap(&s3, dup.id, None).await;
    assert!(matches!(
        login(&s3, &l, "dup@contoso.com", AD_PW).await,
        Err(AuthError::BadCredentials)
    ));
    assert!(
        !fake.binds().iter().any(|b| b == "CN=A,DC=contoso,DC=com"),
        "ambiguous match is never bound"
    );

    // An explicit per-user login skips the search.
    let (s4, _d4, odd) = store_with("odd@contoso.com", None).await;
    set_ldap(&s4, odd.id, Some("CN=Bob B,OU=Staff,DC=contoso,DC=com")).await;
    let searches_before = fake.state.lock().unwrap().searches;
    assert!(login(&s4, &l, "odd@contoso.com", AD_PW).await.is_ok());
    assert_eq!(fake.state.lock().unwrap().searches, searches_before);

    // Wrong service account password: the user gets a temporary failure, not "wrong password".
    std::fs::write(&pwfile, "stale\n").unwrap();
    let l2 = ldap(&format!(
        "urls = [\"{}\"]\nallow_plaintext = true\nbind_dn = \"CN=Svc,DC=contoso,DC=com\"\nbind_password_file = {:?}\nbase_dn = \"DC=contoso,DC=com\"",
        fake.url("ldap"),
        pwfile.display().to_string()
    ));
    assert!(matches!(
        login(&store, &l2, "bob@contoso.com", AD_PW).await,
        Err(AuthError::Unavailable)
    ));
}

#[tokio::test]
async fn cache_is_keyed_by_source_and_respects_ttl() {
    let fake = Fake::start(&[("bob@contoso.com", AD_PW, Verdict::Ok)], None).await;
    let tmpl = |ttl: u32| {
        format!(
            "urls = [\"{}\"]\nallow_plaintext = true\nlogin_template = \"{{address}}\"\ncache_ttl_secs = {ttl}",
            fake.url("ldap")
        )
    };
    let cached = ldap(&tmpl(600));
    let uncached = ldap(&tmpl(0));
    let (store, _d, acct) = store_with("bob@contoso.com", Some("local-pw")).await;
    set_ldap(&store, acct.id, None).await;

    assert!(
        login(&store, &cached, "bob@contoso.com", AD_PW)
            .await
            .is_ok()
    );
    assert!(
        login(&store, &cached, "bob@contoso.com", AD_PW)
            .await
            .is_ok()
    );
    assert_eq!(fake.binds().len(), 1, "second login served from the cache");

    // ttl 0: always asks AD.
    assert!(
        login(&store, &uncached, "bob@contoso.com", AD_PW)
            .await
            .is_ok()
    );
    assert!(
        login(&store, &uncached, "bob@contoso.com", AD_PW)
            .await
            .is_ok()
    );
    assert_eq!(fake.binds().len(), 3);

    // A repeated wrong password is not sent to AD again (lockout protection), a different one is.
    let n = fake.binds().len();
    for _ in 0..3 {
        assert!(matches!(
            login(&store, &cached, "bob@contoso.com", "wrong1").await,
            Err(AuthError::BadCredentials)
        ));
    }
    assert_eq!(fake.binds().len(), n + 1);
    assert!(matches!(
        login(&store, &cached, "bob@contoso.com", "wrong2").await,
        Err(AuthError::BadCredentials)
    ));
    assert_eq!(fake.binds().len(), n + 2);
    assert!(
        login(&store, &cached, "bob@contoso.com", AD_PW)
            .await
            .is_ok(),
        "the right password still works after refusals"
    );

    // Switching to local: the cached LDAP success must not carry over; only the local password works.
    set_auth_setting(
        &store,
        acct.id,
        &AuthSetting {
            source: AuthSource::Local,
            ldap_login: None,
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        login(&store, &cached, "bob@contoso.com", AD_PW).await,
        Err(AuthError::BadCredentials)
    ));
    assert!(
        login(&store, &cached, "bob@contoso.com", "local-pw")
            .await
            .is_ok()
    );
    // ...and back: the AD password works again, the local one no longer does.
    set_ldap(&store, acct.id, None).await;
    assert!(
        login(&store, &cached, "bob@contoso.com", AD_PW)
            .await
            .is_ok()
    );
    assert!(matches!(
        login(&store, &cached, "bob@contoso.com", "local-pw").await,
        Err(AuthError::BadCredentials)
    ));
}

#[tokio::test]
async fn setting_roundtrip_default_auth_and_test_login() {
    let fake = Fake::start(&[("bob@contoso.com", AD_PW, Verdict::Ad("775"))], None).await;
    let l = ldap(&format!(
        "urls = [\"{}\"]\nallow_plaintext = true\nlogin_template = \"{{address}}\"\ndefault_auth = \"ldap\"",
        fake.url("ldap")
    ));
    let (store, _d, acct) = store_with("bob@contoso.com", Some("local-pw")).await;
    assert_eq!(auth_setting(&store, acct.id).await.unwrap(), None);
    // No per-user setting: default_auth = ldap applies.
    let (src, check) = test_login(&store, &acct, AD_PW, Some(&l)).await.unwrap();
    assert_eq!(src, AuthSource::Ldap);
    assert!(
        matches!(&check, LoginCheck::Rejected(r) if r.contains("locked out")),
        "{check:?}"
    );
    // The stored JSON has the documented shape.
    set_ldap(&store, acct.id, Some("bob@corp.example")).await;
    let raw = store.get_config(acct.id, "auth").await.unwrap().unwrap();
    assert_eq!(
        raw,
        serde_json::json!({"source": "ldap", "ldap_login": "bob@corp.example"})
    );
    set_auth_setting(
        &store,
        acct.id,
        &AuthSetting {
            source: AuthSource::Local,
            ldap_login: None,
        },
    )
    .await
    .unwrap();
    let raw = store.get_config(acct.id, "auth").await.unwrap().unwrap();
    assert_eq!(raw, serde_json::json!({"source": "local"}));
    let (src, check) = test_login(&store, &acct, "local-pw", Some(&l))
        .await
        .unwrap();
    assert_eq!((src, check), (AuthSource::Local, LoginCheck::Accepted));
    // A garbage setting fails closed.
    store
        .set_config(
            acct.id,
            "auth",
            Some(&serde_json::json!({"source": "kerberos"})),
        )
        .await
        .unwrap();
    assert!(
        login(&store, &l, "bob@contoso.com", "local-pw")
            .await
            .is_err()
    );
}

fn pki() -> (String, tokio_rustls::TlsAcceptor) {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::new(vec![]).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.distinguished_name
        .push(rcgen::DnType::CommonName, "Test CA");
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["localhost".to_string()])
        .unwrap()
        .signed_by(&leaf_key, &rcgen::Issuer::from_params(&ca, &ca_key))
        .unwrap();
    let chain = vec![leaf.der().clone()];
    let key = rustls::pki_types::PrivateKeyDer::try_from(leaf_key.serialize_der()).unwrap();
    let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(chain, key)
    .unwrap();
    (
        ca_cert.pem(),
        tokio_rustls::TlsAcceptor::from(Arc::new(cfg)),
    )
}

#[tokio::test]
async fn ldaps_verifies_the_domain_controller_certificate() {
    let (ca_pem, acceptor) = pki();
    let fake = Fake::start(&[("bob@contoso.com", AD_PW, Verdict::Ok)], Some(acceptor)).await;
    let dir = tempfile::tempdir().unwrap();
    let ca_file = dir.path().join("ca.pem");
    std::fs::write(&ca_file, ca_pem).unwrap();
    let (store, _d, acct) = store_with("bob@contoso.com", None).await;
    set_ldap(&store, acct.id, None).await;
    let base = format!(
        "urls = [\"{}\"]\nlogin_template = \"{{address}}\"\ncache_ttl_secs = 0\n",
        fake.url("ldaps")
    );

    let good = ldap(&format!(
        "{base}ca_file = {:?}",
        ca_file.display().to_string()
    ));
    assert!(
        login(&store, &good, "bob@contoso.com", AD_PW).await.is_ok(),
        "CA-signed certificate accepted"
    );
    assert!(matches!(
        login(&store, &good, "bob@contoso.com", "bad").await,
        Err(AuthError::BadCredentials)
    ));

    // Another CA in ca_file: the certificate is refused and no password is sent.
    let (other_pem, _) = pki();
    let other = dir.path().join("other.pem");
    std::fs::write(&other, other_pem).unwrap();
    let n = fake.binds().len();
    let wrong_ca = ldap(&format!(
        "{base}ca_file = {:?}",
        other.display().to_string()
    ));
    assert!(matches!(
        login(&store, &wrong_ca, "bob@contoso.com", AD_PW).await,
        Err(AuthError::Unavailable)
    ));
    assert_eq!(
        fake.binds().len(),
        n,
        "untrusted server never saw the password"
    );

    // Lab switch: accepts anything.
    let lax = ldap(&format!("{base}insecure_skip_verify = true"));
    assert!(login(&store, &lax, "bob@contoso.com", AD_PW).await.is_ok());
}

#[tokio::test]
async fn ldap_url_uses_starttls_by_default() {
    let (ca_pem, acceptor) = pki();
    let fake = Fake::start_mode(
        &[("bob@contoso.com", AD_PW, Verdict::Ok)],
        Some(acceptor),
        true,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let ca_file = dir.path().join("ca.pem");
    std::fs::write(&ca_file, ca_pem).unwrap();
    let (store, _d, acct) = store_with("bob@contoso.com", None).await;
    set_ldap(&store, acct.id, None).await;
    // No allow_plaintext: ldap:// means StartTLS, verified against ca_file.
    let l = ldap(&format!(
        "urls = [\"{}\"]\nlogin_template = \"{{address}}\"\ncache_ttl_secs = 0\nca_file = {:?}",
        fake.url("ldap"),
        ca_file.display().to_string()
    ));
    assert!(login(&store, &l, "bob@contoso.com", AD_PW).await.is_ok());
    assert!(matches!(
        login(&store, &l, "bob@contoso.com", "bad").await,
        Err(AuthError::BadCredentials)
    ));
}

/// A domain controller like Windows Server 2012 R2: LDAPS with TLS 1.2 ECDHE-RSA CBC suites only (no
/// GCM, no TLS 1.3). rustls cannot talk to it; the OpenSSL-based client can.
async fn cbc_only_fake(
    users: &[(&str, &str, Verdict)],
    cipher: &str,
    ca_pem_out: &mut String,
) -> Fake {
    use openssl::{
        pkey::PKey,
        ssl::{Ssl, SslAcceptor, SslMethod, SslVersion},
        x509::X509,
    };
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::new(vec![]).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.distinguished_name
        .push(rcgen::DnType::CommonName, "Test CA");
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    // RSA leaf: the ECDHE-RSA suites need an RSA key.
    let rsa = PKey::from_rsa(openssl::rsa::Rsa::generate(2048).unwrap()).unwrap();
    let leaf_key = KeyPair::try_from(rsa.private_key_to_pkcs8().unwrap().as_slice()).unwrap();
    let leaf = CertificateParams::new(vec!["localhost".to_string()])
        .unwrap()
        .signed_by(&leaf_key, &rcgen::Issuer::from_params(&ca, &ca_key))
        .unwrap();
    *ca_pem_out = ca_cert.pem();
    let mut b = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls()).unwrap();
    b.set_min_proto_version(Some(SslVersion::TLS1_2)).unwrap();
    b.set_max_proto_version(Some(SslVersion::TLS1_2)).unwrap();
    b.set_cipher_list(cipher).unwrap();
    b.set_private_key(&rsa).unwrap();
    b.set_certificate(&X509::from_der(leaf.der()).unwrap())
        .unwrap();
    let acceptor = b.build();

    let state = Arc::new(Mutex::new(State {
        anonymous_ok: true,
        ..Default::default()
    }));
    for (n, p, v) in users {
        state
            .lock()
            .unwrap()
            .users
            .insert(n.to_lowercase(), (p.to_string(), v.clone()));
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let st = state.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                return;
            };
            let (st, acc) = (st.clone(), acceptor.clone());
            tokio::spawn(async move {
                let ssl = Ssl::new(acc.context()).unwrap();
                let mut s = tokio_openssl::SslStream::new(ssl, sock).unwrap();
                if std::pin::Pin::new(&mut s).accept().await.is_ok() {
                    serve(s, st).await
                }
            });
        }
    });
    Fake { port, state }
}

#[tokio::test]
async fn ldaps_accepts_a_domain_controller_offering_only_cbc_suites() {
    for cipher in ["ECDHE-RSA-AES256-SHA384", "ECDHE-RSA-AES128-SHA"] {
        let mut ca_pem = String::new();
        let fake = cbc_only_fake(
            &[("bob@contoso.com", AD_PW, Verdict::Ok)],
            cipher,
            &mut ca_pem,
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let ca_file = dir.path().join("ca.pem");
        std::fs::write(&ca_file, &ca_pem).unwrap();
        let (store, _d, acct) = store_with("bob@contoso.com", None).await;
        set_ldap(&store, acct.id, None).await;
        let base = format!(
            "urls = [\"{}\"]\nlogin_template = \"{{address}}\"\ncache_ttl_secs = 0\n",
            fake.url("ldaps")
        );
        let good = ldap(&format!(
            "{base}ca_file = {:?}",
            ca_file.display().to_string()
        ));
        assert!(
            login(&store, &good, "bob@contoso.com", AD_PW).await.is_ok(),
            "{cipher}: verified CBC handshake"
        );
        assert!(matches!(
            login(&store, &good, "bob@contoso.com", "bad").await,
            Err(AuthError::BadCredentials)
        ));

        // A different CA is refused (no bind reaches the server) unless insecure_skip_verify.
        let mut other_pem = String::new();
        let _other = cbc_only_fake(&[], cipher, &mut other_pem).await;
        let other = dir.path().join("other.pem");
        std::fs::write(&other, other_pem).unwrap();
        let wrong = ldap(&format!(
            "{base}ca_file = {:?}",
            other.display().to_string()
        ));
        let before = fake.binds().len();
        assert!(
            login(&store, &wrong, "bob@contoso.com", AD_PW)
                .await
                .is_err()
        );
        assert_eq!(
            fake.binds().len(),
            before,
            "no password sent to an untrusted server"
        );
        let lax = ldap(&format!("{base}insecure_skip_verify = true"));
        assert!(login(&store, &lax, "bob@contoso.com", AD_PW).await.is_ok());
    }
}
