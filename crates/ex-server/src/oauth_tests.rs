//! OAuth bearer tokens and BlockLegacyAuth through the whole HTTP stack (real socket, `dispatch`, the protocol
//! handlers, the store), against a fake issuer: an OpenID Connect discovery document and JWKS on 127.0.0.1 and
//! an Auth Server created with `New-AuthServer`.

use super::ntlm_tests::{Conn, EWS, MAPI, Reply, Server, WINDOWS_FLAGS, ntlm_handshake, server};
use aws_lc_rs::{
    rand::SystemRandom,
    rsa::{KeyPair, KeySize, PublicKeyComponents},
    signature::{KeyPair as _, RSA_PKCS1_SHA256, RsaKeyPair},
};
use base64::{Engine, engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as B64}};
use ex_directory::shell::{Env, run};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TENANT: &str = "72f988bf-86f1-41af-91ab-2d7cd011db47";
const AUTODISCOVER: &str = "/autodiscover/autodiscover.xml";
const EAS: &str = "/Microsoft-Server-ActiveSync";
const OAB: &str = "/OAB/";
/// Every virtual directory that registers the OAuth module.
const VDIRS: [&str; 5] = [EWS, MAPI, EAS, OAB, AUTODISCOVER];

struct Idp {
    key: RsaKeyPair,
    base: String,
    /// The `iss` of its tokens (`issuer` of the discovery document).
    iss: String,
}

impl Idp {
    fn issuer(&self) -> String {
        self.iss.clone()
    }

    fn claims(&self) -> Value {
        let now = now();
        json!({"ver":"1.0","iss":self.issuer(),"aud":"https://texch.contoso.com/","appid":"d3590ed6-52b3-4102-aeff-aad2292ab01c",
               "scp":"user_impersonation EWS.AccessAsUser.All","smtp":"alice@contoso.com","nbf":now-60,"exp":now+3600})
    }

    fn token(&self, claims: &Value) -> String {
        sign_with(&self.key, &json!({"alg":"RS256","typ":"JWT","kid":"k1"}), claims)
    }

    fn good(&self) -> String {
        self.token(&self.claims())
    }
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

fn sign_with(key: &RsaKeyPair, header: &Value, claims: &Value) -> String {
    let input = format!("{}.{}", B64.encode(header.to_string()), B64.encode(claims.to_string()));
    let mut sig = vec![0u8; key.public_modulus_len()];
    key.sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), input.as_bytes(), &mut sig).unwrap();
    format!("{input}.{}", B64.encode(sig))
}

/// Serves the discovery document and the key set of a fresh key.
async fn idp() -> Idp {
    idp_at(&format!("/{TENANT}/"), None).await
}

/// An issuer whose per-application issuer URL ends in `path` (Authentik: `/application/o/<slug>/`), with its authorization
/// endpoint elsewhere when `authorize` is given (the `/adfs/` facade).
async fn idp_at(path: &str, authorize: Option<&str>) -> Idp {
    let key = KeyPair::generate(KeySize::Rsa2048).unwrap();
    let c = PublicKeyComponents::<Vec<u8>>::from(key.public_key());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let iss = format!("{base}{path}");
    let authorize = authorize.map_or_else(|| format!("{base}/authorize"), str::to_owned);
    let cfg = json!({"issuer":iss,"token_endpoint":format!("{base}/token"),"authorization_endpoint":authorize,"jwks_uri":format!("{base}/keys")}).to_string();
    let keys = json!({"keys":[{"kty":"RSA","use":"sig","kid":"k1","n":B64.encode(&c.n),"e":B64.encode(&c.e)}]}).to_string();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { return };
            let (cfg, keys) = (cfg.clone(), keys.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let body = if String::from_utf8_lossy(&buf[..n]).starts_with("GET /keys") { keys } else { cfg };
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
            });
        }
    });
    Idp { key, base, iss }
}

async fn cmd(srv: &Server, line: &str) {
    let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
    cmd_args(srv, args).await;
}

async fn cmd_args(srv: &Server, args: Vec<String>) {
    let line = args.join(" ");
    let env = Env {
        hostname: "texch.contoso.com".into(),
        domains: vec!["contoso.com".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: std::env::temp_dir(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    run(&srv.store, &env, &args, &mut out, &mut err).await.unwrap_or_else(|e| panic!("{line}: {}", e.0));
}

/// A server with alice and bob (password `Secret1!`) and, when `oauth`, the Auth Server of a fake issuer.
async fn setup(oauth: bool) -> (Server, Idp) {
    let srv = server().await;
    srv.user("alice@contoso.com", "Secret1!").await;
    srv.user("bob@contoso.com", "Secret1!").await;
    let idp = idp().await;
    if oauth {
        cmd(&srv, &format!("New-AuthServer -Name idp -Type AzureAD -AuthMetadataUrl {}/.well-known/openid-configuration", idp.base)).await;
        cmd(&srv, "Set-AuthServer -Identity idp -IsDefaultAuthorizationEndpoint $true").await;
    }
    (srv, idp)
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

async fn get(c: &mut Conn, path: &str, auth: &str) -> Reply {
    c.send("GET", path, Some(auth), b"").await
}

fn basic(user: &str, pw: &str) -> String {
    format!("Basic {}", STANDARD.encode(format!("{user}:{pw}")))
}

/// Header names in order, for comparing two answers without their per-request values.
fn names(r: &Reply) -> Vec<String> {
    r.headers.iter().map(|(n, _)| n.to_ascii_lowercase()).collect()
}

#[tokio::test]
async fn empty_bearer_gets_the_challenge_on_each_oauth_vdir() {
    let (srv, _idp) = setup(true).await;
    let mut c = srv.connect().await;
    // OAuth2ClientProfileEnabled is off, as on a fresh a request that names its user (X-User-Identity)
    // gets the hint (PerformTokenTriage); without one only the organization's policy is looked at.
    for path in VDIRS {
        let r = c.send_with("GET", path, &[("Authorization", "Bearer"), ("X-User-Identity", "alice@contoso.com")], b"").await;
        assert_eq!(r.status, 401, "{path}");
        let d = r.first("x-ms-diagnostics").unwrap_or_else(|| panic!("{path}: {:?}", r.headers));
        assert!(d.starts_with("4000000;reason=\"Flighting is not enabled for domain 'alice@contoso.com'.\""), "{d}");
        assert!(r.all("www-authenticate")[0].ends_with(", error=\"invalid_token\""), "{path}");
        assert!(!r.all("www-authenticate")[0].contains("authorization_uri"));
    }
    cmd(&srv, "Set-OrganizationConfig -OAuth2ClientProfileEnabled $true").await;
    for path in VDIRS {
        let r = get(&mut c, path, "Bearer").await;
        assert_eq!(r.status, 401, "{path}");
        assert!(r.first("x-ms-diagnostics").is_none());
        let w = r.all("www-authenticate");
        assert!(w[0].starts_with("Bearer client_id=\"00000002-0000-0ff1-ce00-000000000000\", token_types=\"app_asserted_user_v1 service_asserted_app_v1\", authorization_uri=\""), "{}", w[0]);
        assert!(w[0].ends_with(", issuer_kind=\"AzureAD\""), "{}", w[0]);
        // IIS adds its own challenges after the module's.
        assert_eq!(w[1..].iter().map(|v| v.split(' ').next().unwrap()).collect::<Vec<_>>(), if path == EAS { vec!["Basic"] } else if path == AUTODISCOVER { vec!["Basic", "Negotiate", "NTLM"] } else { vec!["Negotiate", "NTLM", "Basic"] }, "{path}");
        assert_eq!(r.first("x-aspnet-version"), Some("4.0.30319"));
    }
    // The user named by X-User-Identity: an accepted domain gets the challenge, another one the hint.
    let r = c.send_with("GET", EWS, &[("Authorization", "Bearer"), ("X-User-Identity", "alice@contoso.com")], b"").await;
    assert!(r.all("www-authenticate")[0].contains("authorization_uri="));
    let r = c.send_with("GET", EWS, &[("Authorization", "Bearer"), ("X-User-Identity", "x@other.org")], b"").await;
    assert!(r.first("x-ms-diagnostics").unwrap().contains("Flighting is not enabled for domain 'x@other.org'."));
    // A bearer header on a directory without the module is handled as before: the plain challenge.
    let r = get(&mut c, "/owa/", "Bearer").await;
    assert!(r.first("x-ms-diagnostics").is_none() && !r.all("www-authenticate").iter().any(|v| v.starts_with("Bearer")), "{:?}", r.headers);
}

#[tokio::test]
async fn a_valid_token_authenticates_each_oauth_vdir() {
    let (srv, idp) = setup(true).await;
    let mut c = srv.connect().await;
    let auth = bearer(&idp.good());
    assert_eq!(get(&mut c, EWS, &auth).await.status, 200);
    assert_eq!(get(&mut c, MAPI, &auth).await.status, 200);
    for (method, path) in [("OPTIONS", EAS), ("GET", OAB), ("GET", AUTODISCOVER)] {
        let r = c.send(method, path, Some(&auth), b"").await;
        assert!(r.status != 401 && r.status < 500, "{path}: {} {:?}", r.status, r.headers);
    }
    // Case of the scheme is free; so is the case of the audience host.
    let mut cl = idp.claims();
    cl["aud"] = json!("HTTPS://TEXCH.contoso.com:443/");
    assert_eq!(get(&mut c, EWS, &format!("bearer {}", idp.token(&cl))).await.status, 200);
    // A bearer identity is not kept on the connection: the next request needs its own token.
    assert_eq!(c.send("GET", EWS, None, b"").await.status, 401);
    // ActiveSync needs one of its scopes; a token with only `user_impersonation` is refused there and accepted on MAPI.
    let mut cl = idp.claims();
    cl["scp"] = json!("user_impersonation");
    let t = bearer(&idp.token(&cl));
    let r = c.send("OPTIONS", EAS, Some(&t), b"").await;
    assert_eq!(r.status, 401);
    assert!(r.first("x-ms-diagnostics").unwrap().starts_with("2000008;reason=\""), "{:?}", r.headers);
    assert_eq!(get(&mut c, MAPI, &t).await.status, 200);
}

#[tokio::test]
async fn refused_tokens_answer_with_exchanges_status_diagnostics_and_challenge() {
    let (srv, idp) = setup(true).await;
    let mut c = srv.connect().await;
    let mut cases: Vec<(&str, String, &str)> = vec![];
    let mut cl = idp.claims();
    cl["aud"] = json!("https://other.contoso.com/");
    cases.push(("audience", idp.token(&cl), "4002;"));
    cl = idp.claims();
    cl["iss"] = json!("https://evil.example/tenant/");
    cases.push(("issuer", idp.token(&cl), "2000009;"));
    cl = idp.claims();
    cl["exp"] = json!(now() - 3600);
    cl["nbf"] = json!(now() - 7200);
    cases.push(("expired", idp.token(&cl), "3001;"));
    let other = KeyPair::generate(KeySize::Rsa2048).unwrap();
    cases.push(("signature", sign_with(&other, &json!({"alg":"RS256","kid":"k1"}), &idp.claims()), "1001;"));
    cl = idp.claims();
    cl["smtp"] = json!("nobody@contoso.com");
    cases.push(("unknown user", idp.token(&cl), "6001;"));
    cases.push(("garbage", "not.a.token".into(), "2007;"));
    for (what, token, diag) in cases {
        let r = get(&mut c, EWS, &bearer(&token)).await;
        assert_eq!(r.status, 401, "{what}");
        let d = r.first("x-ms-diagnostics").unwrap_or_else(|| panic!("{what}: {:?}", r.headers));
        let category = match diag {
            "4002;" => "2000003",
            "2000009;" => "2000009",
            "3001;" => "2000002",
            "1001;" => "2000000",
            "6001;" => "2000005",
            _ => "2000001",
        };
        assert!(d.starts_with(&format!("{category};reason=\"")), "{what}: {d}");
        let w = r.all("www-authenticate");
        // The long challenge without authorization_uri / issuer_kind, then `error`, then IIS's schemes.
        assert!(w[0].starts_with("Bearer client_id=\"00000002-0000-0ff1-ce00-000000000000\", token_types="), "{what}: {}", w[0]);
        assert!(w[0].ends_with(", error=\"invalid_token\"") && !w[0].contains("authorization_uri") && !w[0].contains("issuer_kind"), "{what}: {}", w[0]);
        assert_eq!(w[1], "Negotiate", "{what}");
        // The answer is written by ASP.NET, with no body.
        assert_eq!(r.first("cache-control"), Some("private"));
        assert!(r.body.is_empty());
    }
}

#[tokio::test]
async fn the_audience_host_cannot_be_chosen_by_the_client() {
    let (srv, idp) = setup(true).await;
    let mut c = srv.connect().await;
    // A token for another host name is not valid here just because the client says that is the host it asked for.
    let mut cl = idp.claims();
    cl["aud"] = json!("https://evil.example/");
    let t = bearer(&idp.token(&cl));
    let r = c.send_with("GET", EWS, &[("Host", "evil.example"), ("Authorization", &t)], b"").await;
    assert_eq!(r.status, 401);
    assert!(r.first("x-ms-diagnostics").unwrap().starts_with("2000003;"), "{:?}", r.headers);
    // A name of ours is accepted, with or without the default port.
    let good = bearer(&idp.good());
    let r = c.send_with("GET", EWS, &[("Host", "TEXCH.contoso.com:443"), ("Authorization", &good)], b"").await;
    assert_eq!(r.status, 200);
}

/// What a back-end cookie says about the user, without its clock: the cookie name, the `key=entry` pairs (the key is
/// the user's SID) and each entry decoded (`Obscurify`: XOR 0xFF, base64) with the expiry field removed. The expiry is
/// `now + 30 days` to the second, so two answers given a second apart carry different bytes for the same user.
fn cookie_identity(set_cookie: &[&str]) -> Vec<(String, Vec<(String, String)>)> {
    set_cookie
        .iter()
        .map(|c| {
            let (name, value) = c.split(';').next().unwrap().split_once('=').unwrap();
            let pairs = value
                .split('&')
                .map(|kv| {
                    let (k, e) = kv.split_once('=').unwrap();
                    let clear: String = STANDARD.decode(e).unwrap().into_iter().map(|b| (b ^ 0xFF) as char).collect();
                    // Database~<guid>~<domain>~<expiry>[~<forest>~<0|1>]
                    let mut f: Vec<&str> = clear.split('~').collect();
                    assert!(f.len() >= 4 && f[0] == "Database", "{clear}");
                    f.remove(3);
                    (k.to_owned(), f.join("~"))
                })
                .collect();
            (name.to_owned(), pairs)
        })
        .collect()
}

#[tokio::test]
async fn a_token_speaks_for_its_user_only() {
    let (srv, idp) = setup(true).await;
    let mut c = srv.connect().await;
    let soap = |mailbox: &str| {
        format!(
            r#"<?xml version="1.0"?><soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types" xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages"><soap:Body><m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="inbox">{mailbox}</t:DistinguishedFolderId></m:FolderIds></m:GetFolder></soap:Body></soap:Envelope>"#
        )
    };
    let auth = bearer(&idp.good());
    let own = c.send_with("POST", EWS, &[("Authorization", &auth), ("Content-Type", "text/xml")], soap("").as_bytes()).await;
    assert_eq!(own.status, 200);
    assert!(String::from_utf8_lossy(&own.body).contains("NoError"), "{}", String::from_utf8_lossy(&own.body));
    // Another mailbox named in the request, an anchor mailbox or impersonation header: none of it widens the token.
    let other = c
        .send_with("POST", EWS, &[("Authorization", &auth), ("Content-Type", "text/xml")], soap("<t:Mailbox><t:EmailAddress>bob@contoso.com</t:EmailAddress></t:Mailbox>").as_bytes())
        .await;
    assert!(!String::from_utf8_lossy(&other.body).contains("NoError"), "{}", String::from_utf8_lossy(&other.body));
    let anchored = c
        .send_with("POST", EWS, &[("Authorization", &auth), ("X-AnchorMailbox", "bob@contoso.com"), ("X-User-Identity", "bob@contoso.com"), ("Content-Type", "text/xml")], soap("").as_bytes())
        .await;
    assert_eq!(anchored.status, 200);
    // The account is the token's, not the anchor's: the back-end cookie (the front end's anchor mailbox) is alice's.
    assert!(!own.all("set-cookie").is_empty());
    assert_eq!(cookie_identity(&anchored.all("set-cookie")), cookie_identity(&own.all("set-cookie")));
    // A token of a mailbox the issuer vouches for with another address finds that user only.
    let mut cl = idp.claims();
    cl["smtp"] = json!("bob@contoso.com");
    let r = get(&mut c, EWS, &bearer(&idp.token(&cl))).await;
    assert_eq!(r.status, 200);
    // ... and bob's token gets bob's cookie, not alice's.
    assert!(!r.all("set-cookie").is_empty());
    assert_ne!(cookie_identity(&r.all("set-cookie")), cookie_identity(&own.all("set-cookie")));
}

/// The comparison above must not see the clock: the same user answered a second apart differs in raw bytes only.
#[test]
fn cookie_identity_ignores_the_expiry_only() {
    let at = |account, now| ex_http::backend_cookie::set_cookie("texch.contoso.com", account, ex_http::backend_cookie::Shape::OrganizationAware, "/EWS", true, &[], now);
    let (a, b, other) = (at(7, 1_800_000_000), at(7, 1_800_000_001), at(8, 1_800_000_000));
    assert_ne!(a, b, "the raw cookie carries the second it was made in");
    assert_eq!(cookie_identity(&[&a]), cookie_identity(&[&b]));
    assert_ne!(cookie_identity(&[&a]), cookie_identity(&[&other]));
}

#[tokio::test]
async fn block_legacy_auth_refuses_passwords_but_not_tokens() {
    let (srv, idp) = setup(true).await;
    cmd(&srv, "New-AuthenticationPolicy -Name nolegacy -BlockLegacyAuthWebServices").await;
    // Not assigned yet: Basic works.
    let mut c = srv.connect().await;
    assert_eq!(get(&mut c, EWS, &basic("alice@contoso.com", "Secret1!")).await.status, 200);
    cmd(&srv, "Set-User alice@contoso.com -AuthenticationPolicy nolegacy").await;

    // Basic: a bare 401 with IIS's challenges, written by ASP.NET.
    let r = get(&mut c, EWS, &basic("alice@contoso.com", "Secret1!")).await;
    assert_eq!(r.status, 401);
    assert_eq!(r.all("www-authenticate")[..2], ["Negotiate", "NTLM"]);
    assert!(r.body.is_empty() && r.first("x-ms-diagnostics").is_none());
    // Bob has no policy; other protocols of alice are not blocked.
    assert_eq!(get(&mut c, EWS, &basic("bob@contoso.com", "Secret1!")).await.status, 200);
    assert_ne!(get(&mut c, AUTODISCOVER, &basic("alice@contoso.com", "Secret1!")).await.status, 401);
    // NTLM: the handshake completes (HTTP.sys authenticated the connection), then the request is refused,
    // and so are the later requests on that connection.
    let mut n = srv.connect().await;
    let (_, r3) = ntlm_handshake(&mut n, EWS, "GET", "alice", "CONTOSO", "Secret1!").await;
    assert_eq!(r3.status, 401);
    assert_eq!(n.send("GET", EWS, None, b"").await.status, 401);
    // A token is not a legacy login.
    assert_eq!(get(&mut c, EWS, &bearer(&idp.good())).await.status, 200);
    let _ = WINDOWS_FLAGS;

    // The organization's default policy applies to users without their own.
    cmd(&srv, "Set-OrganizationConfig -DefaultAuthenticationPolicy nolegacy").await;
    assert_eq!(get(&mut c, EWS, &basic("bob@contoso.com", "Secret1!")).await.status, 401);
    cmd(&srv, "Set-OrganizationConfig -DefaultAuthenticationPolicy $null").await;
    assert_eq!(get(&mut c, EWS, &basic("bob@contoso.com", "Secret1!")).await.status, 200);
}

#[tokio::test]
async fn without_an_auth_server_a_bearer_header_changes_nothing() {
    let (srv, _idp) = setup(false).await;
    let mut c = srv.connect().await;
    for path in VDIRS {
        let anon = c.send("GET", path, None, b"").await;
        for h in ["Bearer", "Bearer x.y.z", "Bearer  "] {
            let r = get(&mut c, path, h).await;
            assert_eq!(r.status, anon.status, "{path} {h}");
            assert_eq!(r.all("www-authenticate"), anon.all("www-authenticate"), "{path} {h}");
            assert_eq!(names(&r), names(&anon), "{path} {h}");
            assert!(r.first("x-ms-diagnostics").is_none());
        }
    }
    // BlockLegacyAuth needs no Auth Server: it is a policy of its own.
    cmd(&srv, "New-AuthenticationPolicy -Name nolegacy -BlockLegacyAuthWebServices").await;
    cmd(&srv, "Set-User alice@contoso.com -AuthenticationPolicy nolegacy").await;
    assert_eq!(get(&mut c, EWS, &basic("alice@contoso.com", "Secret1!")).await.status, 401);
}

/// Authentik behind an `/adfs/` facade: an `ADFS` Auth Server from OpenID Connect metadata whose issuer is the
/// application URL (trailing slash, a path), whose authorization endpoint is the facade's `/adfs/oauth2/authorize`, and
/// whose access tokens carry the extra claims Authentik adds (`azp`, `sub`, `acr`, `scope`) besides the mapped
/// `ver`, `appid`, `scp`, `smtp`, `upn`.
#[tokio::test]
async fn an_adfs_server_from_openid_metadata_challenges_and_accepts_authentik_shaped_tokens() {
    let srv = server().await;
    srv.user("alice@contoso.com", "Secret1!").await;
    let idp = idp_at("/application/o/outlook/", Some("https://fs.contoso.com/adfs/oauth2/authorize")).await;
    cmd(&srv, &format!("New-AuthServer -Name authentik -Type ADFS -AuthMetadataUrl {}/.well-known/openid-configuration", idp.base)).await;
    cmd(&srv, "Set-AuthServer -Identity authentik -IsDefaultAuthorizationEndpoint $true").await;
    cmd(&srv, "Set-OrganizationConfig -OAuth2ClientProfileEnabled $true").await;
    let mut c = srv.connect().await;
    for path in VDIRS {
        let w = get(&mut c, path, "Bearer").await.all("www-authenticate")[0].to_owned();
        assert_eq!(
            w,
            "Bearer client_id=\"00000002-0000-0ff1-ce00-000000000000\", token_types=\"app_asserted_user_v1 service_asserted_app_v1\", authorization_uri=\"https://fs.contoso.com/adfs/oauth2/authorize\", issuer_kind=\"ADFS\"",
            "{path}"
        );
    }
    let now = now();
    let claims = json!({"iss":idp.issuer(),"sub":"4f1c0a9e","aud":"https://texch.contoso.com/","azp":"d3590ed6-52b3-4102-aeff-aad2292ab01c",
        "acr":"goauthentik.io/providers/oauth2/default","scope":"openid offline_access","ver":"1.0","appid":"d3590ed6-52b3-4102-aeff-aad2292ab01c",
        "appidacr":"2","scp":"user_impersonation EAS.AccessAsUser.All EWS.AccessAsUser.All offline_access","smtp":"alice@contoso.com",
        "upn":"alice@contoso.com","iat":now,"nbf":now-60,"exp":now+3600});
    let auth = bearer(&idp.token(&claims));
    assert_eq!(get(&mut c, EWS, &auth).await.status, 200);
    assert_eq!(get(&mut c, MAPI, &auth).await.status, 200);
    assert_ne!(c.send("OPTIONS", EAS, Some(&auth), b"").await.status, 401);
    // The audience of Autodiscover is its own host name: a token for the mail host is refused there.
    let r = c.send_with("GET", AUTODISCOVER, &[("Authorization", &auth), ("Host", "autodiscover.contoso.com")], b"").await;
    assert_eq!(r.status, 401, "{:?}", r.headers);
    // A token without `ver` / `appid` / `scp` (an Authentik scope mapping that did not run) is refused with Exchange's text.
    let mut bare = claims.clone();
    for k in ["ver", "appid", "scp"] {
        bare.as_object_mut().unwrap().remove(k);
    }
    let r = get(&mut c, EWS, &bearer(&idp.token(&bare))).await;
    assert_eq!(r.status, 401);
    // Without `ver` the token is a legacy S2S token, whose audience must look like `id@realm/host` (InvalidAudience).
    assert!(r.first("x-ms-diagnostics").unwrap().contains("The audience claim value is invalid"), "{:?}", r.headers);
    // A `primarysid` claim does not fall through to `smtp` (exmail has no SIDs): the Authentik mapping must not emit one.
    let mut sid = claims.clone();
    sid["primarysid"] = json!("S-1-5-21-1-2-3-1105");
    let r = get(&mut c, EWS, &bearer(&idp.token(&sid))).await;
    assert_eq!(r.status, 401);
    assert!(r.first("x-ms-diagnostics").unwrap().starts_with("2000005;"), "{:?}", r.headers);
}

/// `Set-AutodiscoverVirtualDirectory -OAuthAuthentication $false` and friends: the directory loses `OAuthAuthModule`
/// (`ExchangeServiceVDirHelper.SetOAuthAuthenticationModule`), so a Bearer header is not looked at and gets IIS's plain
/// challenge, also with a valid token; the directories that keep the module still accept it.
#[tokio::test]
async fn oauth_off_per_virtual_directory() {
    let (srv, idp) = setup(true).await;
    cmd(&srv, "Set-OrganizationConfig -OAuth2ClientProfileEnabled $true").await;
    cmd_args(&srv, ["Set-AutodiscoverVirtualDirectory", "-Identity", "Autodiscover (Default Web Site)", "-OAuthAuthentication", "$false"].map(str::to_owned).to_vec()).await;
    cmd_args(&srv, ["Set-WebServicesVirtualDirectory", "-Identity", "EWS (Default Web Site)", "-OAuthAuthentication", "$false"].map(str::to_owned).to_vec()).await;
    cmd_args(&srv, ["Set-OabVirtualDirectory", "-Identity", "OAB (Default Web Site)", "-OAuthAuthentication", "$false"].map(str::to_owned).to_vec()).await;
    cmd_args(&srv, ["Set-MapiVirtualDirectory", "-Identity", "mapi (Default Web Site)", "-IISAuthenticationMethods", "Ntlm,Negotiate"].map(str::to_owned).to_vec()).await;
    let mut c = srv.connect().await;
    let auth = bearer(&idp.good());
    for path in [AUTODISCOVER, EWS, OAB, MAPI] {
        for h in ["Bearer", auth.as_str()] {
            let r = get(&mut c, path, h).await;
            assert_eq!(r.status, 401, "{path}");
            assert!(r.first("x-ms-diagnostics").is_none(), "{path}: {:?}", r.headers);
            let w = r.all("www-authenticate");
            assert!(!w.iter().any(|v| v.starts_with("Bearer")), "{path}: {w:?}");
            let anon = c.send("GET", path, None, b"").await;
            assert_eq!(w, anon.all("www-authenticate"), "{path}");
            assert_eq!(names(&r), names(&anon), "{path}");
        }
    }
    // ActiveSync keeps the module: the challenge and the token work.
    let r = get(&mut c, EAS, "Bearer").await;
    assert!(r.all("www-authenticate")[0].starts_with("Bearer "), "{:?}", r.headers);
    let r = c.send("OPTIONS", EAS, Some(&auth), b"").await;
    assert!(r.status != 401 && r.status < 500, "{} {:?}", r.status, r.headers);
    // Passwords are not affected.
    assert_eq!(get(&mut c, EWS, &basic("alice@contoso.com", "Secret1!")).await.status, 200);
    // Back on: Autodiscover takes the token again.
    cmd_args(&srv, ["Set-AutodiscoverVirtualDirectory", "-Identity", "Autodiscover (Default Web Site)", "-OAuthAuthentication", "$true"].map(str::to_owned).to_vec()).await;
    let r = get(&mut c, AUTODISCOVER, "Bearer").await;
    assert!(r.all("www-authenticate")[0].starts_with("Bearer "), "{:?}", r.headers);
}

/// The 401 of each directory, in IIS's order, with the Basic realm of the request's Host when it is one of ours.
#[tokio::test]
async fn challenge_order_and_realm_per_virtual_directory() {
    let (srv, _idp) = setup(false).await;
    let mut c = srv.connect().await;
    for (path, expect) in [
        (AUTODISCOVER, vec!["Basic realm=\"texch.contoso.com\"", "Negotiate", "NTLM"]),
        (EWS, vec!["Negotiate", "NTLM", "Basic realm=\"texch.contoso.com\""]),
        (MAPI, vec!["Negotiate", "NTLM", "Basic realm=\"texch.contoso.com\""]),
        (OAB, vec!["Negotiate", "NTLM", "Basic realm=\"texch.contoso.com\""]),
        (EAS, vec!["Basic realm=\"texch.contoso.com\""]),
    ] {
        let r = c.send("POST", path, None, b"").await;
        assert_eq!(r.status, 401, "{path}");
        assert_eq!(r.all("www-authenticate"), expect, "{path}");
    }
    // The realm follows the Host header when it is one of our names, else the configured name.
    let r = c.send_with("POST", AUTODISCOVER, &[("Host", "Autodiscover.contoso.com")], b"").await;
    assert_eq!(r.all("www-authenticate")[0], "Basic realm=\"autodiscover.contoso.com\"");
    let r = c.send_with("POST", AUTODISCOVER, &[("Host", "evil.example")], b"").await;
    assert_eq!(r.all("www-authenticate")[0], "Basic realm=\"texch.contoso.com\"");
}
