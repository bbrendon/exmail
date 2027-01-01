//! Bearer tokens against a fake issuer: an OpenID Connect discovery document and JWKS served on 127.0.0.1, the Auth
//! Server created with `New-AuthServer` through the cmdlet shell, then `authenticate_bearer_with` on good and bad tokens.

use aws_lc_rs::{
    rand::SystemRandom,
    rsa::{KeyPair, KeySize, PublicKeyComponents},
    signature::{KeyPair as _, RSA_PKCS1_SHA256, RsaKeyPair},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ex_auth::oauth::{self, BearerRequest, Category, OAuthError, OAuthState};
use ex_core::Protocol;
use ex_directory::shell::{Env, run};
use ex_store::Store;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TENANT: &str = "72f988bf-86f1-41af-91ab-2d7cd011db47";

struct Lab {
    _dir: tempfile::TempDir,
    store: Store,
    env: Env,
    key: RsaKeyPair,
    base: String,
}

impl Lab {
    async fn cmd(&self, line: &str) -> Result<String, String> {
        let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(&self.store, &self.env, &args, &mut out, &mut err)
            .await
            .map_err(|e| e.0)?;
        Ok(String::from_utf8(out).unwrap())
    }

    fn issuer(&self) -> String {
        format!("{}/{TENANT}/", self.base)
    }

    fn claims(&self) -> Value {
        let now = now();
        json!({"ver":"1.0","iss":self.issuer(),"aud":"https://mail.contoso.com/","appid":"d3590ed6-52b3-4102-aeff-aad2292ab01c",
               "scp":"user_impersonation EWS.AccessAsUser.All","smtp":"alice@contoso.com","nbf":now-60,"exp":now+3600})
    }

    fn sign(&self, header: &Value, claims: &Value) -> String {
        sign_with(&self.key, header, claims)
    }

    fn token(&self, claims: &Value) -> String {
        self.sign(&json!({"alg":"RS256","typ":"JWT","kid":"k1"}), claims)
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn sign_with(key: &RsaKeyPair, header: &Value, claims: &Value) -> String {
    let input = format!(
        "{}.{}",
        B64.encode(header.to_string()),
        B64.encode(claims.to_string())
    );
    let mut sig = vec![0u8; key.public_modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        input.as_bytes(),
        &mut sig,
    )
    .unwrap();
    format!("{input}.{}", B64.encode(sig))
}

fn components(key: &RsaKeyPair) -> PublicKeyComponents<Vec<u8>> {
    PublicKeyComponents::<Vec<u8>>::from(key.public_key())
}

async fn lab() -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let key = KeyPair::generate(KeySize::Rsa2048).unwrap();
    let c = components(&key);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let cfg = json!({"issuer":format!("{base}/{TENANT}/"),"token_endpoint":format!("{base}/token"),"authorization_endpoint":format!("{base}/authorize"),"jwks_uri":format!("{base}/keys")}).to_string();
    let keys = json!({"keys":[{"kty":"RSA","use":"sig","kid":"k1","n":B64.encode(&c.n),"e":B64.encode(&c.e)}]}).to_string();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            let (cfg, keys) = (cfg.clone(), keys.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let body = if String::from_utf8_lossy(&buf[..n]).starts_with("GET /keys") {
                    keys
                } else {
                    cfg
                };
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
            });
        }
    });
    let env = Env {
        hostname: "dc1.contoso.com".into(),
        domains: vec!["contoso.com".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: dir.path().to_path_buf(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let lab = Lab {
        _dir: dir,
        store,
        env,
        key,
        base,
    };
    lab.cmd("New-Mailbox -Name Alice -UserPrincipalName alice@contoso.com -PrimarySmtpAddress alice@contoso.com -Password secret1").await.unwrap();
    lab.cmd("New-Mailbox -Shared -Name help -PrimarySmtpAddress help@contoso.com")
        .await
        .unwrap();
    let url = format!("{}/.well-known/openid-configuration", lab.base);
    lab.cmd(&format!(
        "New-AuthServer -Name idp -Type AzureAD -AuthMetadataUrl {url}"
    ))
    .await
    .unwrap();
    lab
}

fn req(p: Protocol) -> BearerRequest {
    BearerRequest {
        protocol: p,
        url: "https://mail.contoso.com/EWS/Exchange.asmx".into(),
    }
}

async fn check(
    l: &Lab,
    state: &OAuthState,
    token: &str,
    p: Protocol,
) -> Result<String, OAuthError> {
    oauth::authenticate_bearer_with(state, &l.store, token, &req(p), Some("contoso.com"))
        .await
        .map(|a| a.primary_address)
}

fn expect(r: Result<String, OAuthError>, code: Option<u32>, category: Category, text: &str) {
    let e = r.expect_err(text);
    assert_eq!((e.code, e.category), (code, category), "{e}");
    assert!(
        e.description.contains(text),
        "{} does not contain {text}",
        e.description
    );
}

#[tokio::test]
async fn a_valid_delegated_token_authenticates_the_mailbox() {
    let l = lab().await;
    let st = OAuthState::new(Duration::ZERO);
    let t = l.token(&l.claims());
    assert_eq!(
        check(&l, &st, &t, Protocol::Ews).await.unwrap(),
        "alice@contoso.com"
    );
    // The aud may be a list, the host any case, the e-mail address in `email`.
    let mut c = l.claims();
    c["aud"] = json!(["HTTPS://Mail.Contoso.com:443/", "other"]);
    c.as_object_mut().unwrap().remove("smtp");
    c["email"] = json!("alice@contoso.com");
    assert_eq!(
        check(&l, &st, &l.token(&c), Protocol::MapiEmsmdb)
            .await
            .unwrap(),
        "alice@contoso.com"
    );
    // The Exchange application id as audience (xms_aud_guid) replaces the host check.
    let mut c = l.claims();
    c["aud"] = json!("https://elsewhere/");
    c["xms_aud_guid"] = json!("00000002-0000-0FF1-CE00-000000000000");
    assert!(check(&l, &st, &l.token(&c), Protocol::Ews).await.is_ok());
}

#[tokio::test]
async fn token_validation_failures_carry_exchanges_codes() {
    let l = lab().await;
    let st = OAuthState::new(Duration::ZERO);
    let mut c;

    expect(
        check(&l, &st, "not-a-token", Protocol::Ews).await,
        Some(2007),
        Category::InvalidToken,
        "can not be parsed",
    );
    // Parse errors come before every validator.
    c = l.claims();
    c.as_object_mut().unwrap().remove("appid");
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(2001),
        Category::InvalidToken,
        "'appid'",
    );
    c = l.claims();
    c.as_object_mut().unwrap().remove("iss");
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(10001),
        Category::InvalidIssuer,
        "missing the issuer",
    );
    c = l.claims();
    c["iss"] = json!("nonsense");
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(10002),
        Category::InvalidIssuer,
        "'nonsense'",
    );
    c = l.claims();
    c["ver"] = json!("9.9");
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(2027),
        Category::InvalidToken,
        "not known",
    );

    // Profile.
    c = l.claims();
    c.as_object_mut().unwrap().remove("scp");
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(2005),
        Category::InvalidToken,
        "'V1AppOnly'",
    );
    // A claim of the wrong type is absent.
    c = l.claims();
    c["scp"] = json!(5);
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(2005),
        Category::InvalidToken,
        "'V1AppOnly'",
    );

    // Audience.
    c = l.claims();
    c["aud"] = json!("https://other.contoso.com/");
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(4002),
        Category::InvalidResource,
        "'https://other.contoso.com/'",
    );
    c = l.claims();
    c.as_object_mut().unwrap().remove("aud");
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(2001),
        Category::InvalidToken,
        "'aud'",
    );
    c = l.claims();
    c["aud"] = json!("not a uri");
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(4004),
        Category::InvalidResource,
        "invalid '",
    );
    c = l.claims();
    c["xms_aud_guid"] = json!("11111111-0000-0000-0000-000000000000");
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(4004),
        Category::InvalidResource,
        "invalid '",
    );

    // Issuer.
    c = l.claims();
    c["iss"] = json!("https://evil.example/tenant/");
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(10004),
        Category::InvalidIssuer,
        "Issuer was 'https://evil.example/tenant/'",
    );

    // Signature (before lifetime): a token expired long ago but signed by a stranger is a signature error.
    let other = KeyPair::generate(KeySize::Rsa2048).unwrap();
    c = l.claims();
    c["exp"] = json!(now() - 100_000);
    let forged = sign_with(&other, &json!({"alg":"RS256","kid":"k1"}), &c);
    expect(
        check(&l, &st, &forged, Protocol::Ews).await,
        Some(1001),
        Category::InvalidSignature,
        "invalid signature",
    );
    for alg in ["none", "HS256", "RS1"] {
        let t = l.sign(&json!({"alg":alg,"kid":"k1"}), &l.claims());
        expect(
            check(&l, &st, &t, Protocol::Ews).await,
            Some(1001),
            Category::InvalidSignature,
            "invalid signature",
        );
    }
    let mut tampered = l.token(&l.claims());
    tampered.push('A');
    assert!(check(&l, &st, &tampered, Protocol::Ews).await.is_err());

    // Lifetime.
    c = l.claims();
    c["nbf"] = json!(now() - 7200);
    c["exp"] = json!(now() - 3600);
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(3001),
        Category::InvalidLifetime,
        "The token has expired.",
    );
    c = l.claims();
    c["nbf"] = json!(now() + 3600);
    c["exp"] = json!(now() + 7200);
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(3001),
        Category::InvalidLifetime,
        "The token has expired.",
    );
    c = l.claims();
    c.as_object_mut().unwrap().remove("exp");
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        None,
        Category::InvalidToken,
        "Jwt10322",
    );
    c = l.claims();
    c["nbf"] = json!(now() + 100);
    c["exp"] = json!(now() + 50);
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        None,
        Category::InvalidToken,
        "Jwt10403: Invalid dates.",
    );
    // 5 minutes of skew either way.
    c = l.claims();
    c["nbf"] = json!(now() - 400);
    c["exp"] = json!(now() - 200);
    assert!(check(&l, &st, &l.token(&c), Protocol::Ews).await.is_ok());

    // Permission: ActiveSync wants one of its own scopes.
    c = l.claims();
    c["scp"] = json!("user_impersonation");
    expect(
        check(&l, &st, &l.token(&c), Protocol::ActiveSync).await,
        Some(9012),
        Category::InvalidGrant,
        "no permissions",
    );
    c = l.claims();
    c["scp"] = json!("full_access_as_user");
    assert!(
        check(&l, &st, &l.token(&c), Protocol::ActiveSync)
            .await
            .is_ok()
    );
    c["scp"] = json!("Mail.Read");
    expect(
        check(&l, &st, &l.token(&c), Protocol::MapiEmsmdb).await,
        Some(9012),
        Category::InvalidGrant,
        "no permissions",
    );

    // User.
    c = l.claims();
    c["smtp"] = json!("nobody@contoso.com");
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(6001),
        Category::InvalidUser,
        "does not exist",
    );
    c = l.claims();
    c["smtp"] = json!("help@contoso.com");
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(6001),
        Category::InvalidUser,
        "does not exist",
    );
    c = l.claims();
    c.as_object_mut().unwrap().remove("smtp");
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(6012),
        Category::InvalidUser,
        "No applicable user context claims",
    );
    c["primarysid"] = json!("garbage");
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(6013),
        Category::InvalidUser,
        "Invalid SID value 'garbage'",
    );
    // A valid SID finds nobody, and does not fall back to the address (there are no SIDs here).
    c["primarysid"] = json!("S-1-5-21-1-2-3-1001");
    c["smtp"] = json!("alice@contoso.com");
    expect(
        check(&l, &st, &l.token(&c), Protocol::Ews).await,
        Some(6001),
        Category::InvalidUser,
        "does not exist",
    );
}

#[tokio::test]
async fn disabled_removed_and_changed_servers_take_effect_without_a_restart() {
    let l = lab().await;
    let st = OAuthState::new(Duration::ZERO);
    let t = l.token(&l.claims());
    assert!(check(&l, &st, &t, Protocol::Ews).await.is_ok());
    l.cmd("Set-AuthServer idp -Enabled $false").await.unwrap();
    expect(
        check(&l, &st, &t, Protocol::Ews).await,
        Some(10004),
        Category::InvalidIssuer,
        "unknown",
    );
    assert_eq!(st.challenge(&l.store, true).await, None);
    l.cmd("Set-AuthServer idp -Enabled $true -IsDefaultAuthorizationEndpoint $true")
        .await
        .unwrap();
    assert!(check(&l, &st, &t, Protocol::Ews).await.is_ok());
    let ch = st.challenge(&l.store, true).await.unwrap();
    assert!(
        ch.starts_with("Bearer client_id=\"00000002-0000-0ff1-ce00-000000000000\", token_types="),
        "{ch}"
    );
    assert!(
        ch.ends_with(&format!(
            "authorization_uri=\"{}/authorize\", issuer_kind=\"AzureAD\"",
            l.base
        )),
        "{ch}"
    );
    l.cmd("Remove-AuthServer idp").await.unwrap();
    expect(
        check(&l, &st, &t, Protocol::Ews).await,
        Some(10004),
        Category::InvalidIssuer,
        "unknown",
    );
}

#[tokio::test]
async fn nothing_changes_without_an_auth_server() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let st = OAuthState::new(Duration::ZERO);
    assert_eq!(st.challenge(&store, true).await, None);
    assert_eq!(
        oauth::triage_without_token(
            &store,
            &st,
            Some("a@contoso.com"),
            "mail",
            Protocol::Ews,
            &["contoso.com".into()]
        )
        .await
        .unwrap(),
        None
    );
    let r = oauth::authenticate_bearer_with(&st, &store, "a.b.c", &req(Protocol::Ews), None).await;
    assert_eq!(r.unwrap_err().code, Some(2007));
}

#[tokio::test]
async fn token_without_a_token_is_triaged_by_the_organization_and_user_policy() {
    let l = lab().await;
    let st = OAuthState::new(Duration::ZERO);
    let domains = vec!["contoso.com".to_owned()];
    // OAuth2ClientProfileEnabled is off (as on a fresh Exchange): the hint says OAuth is not available.
    let e = oauth::triage_without_token(
        &l.store,
        &st,
        Some("alice@contoso.com"),
        "mail.contoso.com",
        Protocol::Ews,
        &domains,
    )
    .await
    .unwrap_err();
    assert_eq!(e.category, Category::OAuthNotAvailable);
    assert_eq!(
        e.description,
        "Flighting is not enabled for domain 'alice@contoso.com'."
    );
    assert_eq!(
        e.diagnostics(),
        "4000000;reason=\"Flighting is not enabled for domain 'alice@contoso.com'.\";error_category=\"oauth_not_available\""
    );
    l.cmd("Set-OrganizationConfig -OAuth2ClientProfileEnabled $true")
        .await
        .unwrap();
    let ch = oauth::triage_without_token(
        &l.store,
        &st,
        Some("alice@contoso.com"),
        "mail.contoso.com",
        Protocol::Ews,
        &domains,
    )
    .await
    .unwrap()
    .unwrap();
    assert!(ch.starts_with("Bearer client_id="));
    // A domain the organization does not accept.
    assert!(
        oauth::triage_without_token(
            &l.store,
            &st,
            Some("x@other.org"),
            "mail",
            Protocol::Ews,
            &domains
        )
        .await
        .is_err()
    );
    // A policy that blocks modern authentication for the protocol.
    l.cmd("New-AuthenticationPolicy -Name nomodern -BlockModernAuthWebServices")
        .await
        .unwrap();
    l.cmd("Set-User alice@contoso.com -AuthenticationPolicy nomodern")
        .await
        .unwrap();
    let e = oauth::triage_without_token(
        &l.store,
        &st,
        Some("alice@contoso.com"),
        "mail",
        Protocol::Ews,
        &domains,
    )
    .await
    .unwrap_err();
    assert_eq!(e.category, Category::OAuthNotAvailable);
    assert!(
        oauth::triage_without_token(
            &l.store,
            &st,
            Some("alice@contoso.com"),
            "mail",
            Protocol::Autodiscover,
            &domains
        )
        .await
        .is_ok()
    );
    // Without a user the organization's default policy decides, and the Host header is named.
    l.cmd("Set-OrganizationConfig -DefaultAuthenticationPolicy nomodern")
        .await
        .unwrap();
    let e = oauth::triage_without_token(
        &l.store,
        &st,
        None,
        "mail.contoso.com",
        Protocol::Ews,
        &domains,
    )
    .await
    .unwrap_err();
    assert_eq!(
        e.description,
        "Flighting is not enabled for domain 'mail.contoso.com'."
    );
    // The effective policy of a mailbox: its own, else the default.
    let id = l
        .store
        .account_by_address("alice@contoso.com")
        .await
        .unwrap()
        .unwrap()
        .id;
    assert_eq!(
        oauth::policy_for(&l.store, id).await.unwrap().unwrap().name,
        "nomodern"
    );
    l.cmd("Set-User alice@contoso.com -AuthenticationPolicy $null")
        .await
        .unwrap();
    assert_eq!(
        oauth::policy_for(&l.store, id).await.unwrap().unwrap().name,
        "nomodern"
    );
    l.cmd("Set-OrganizationConfig -DefaultAuthenticationPolicy $null")
        .await
        .unwrap();
    assert!(oauth::policy_for(&l.store, id).await.unwrap().is_none());
}

/// A key that the provider retired while the server was down: the stored copy does not outlive the first token.
#[tokio::test]
async fn the_first_token_after_a_start_fetches_the_keys() {
    let l = lab().await;
    let retired = KeyPair::generate(KeySize::Rsa2048).unwrap();
    let c = components(&retired);
    let mut servers = l.store.auth_servers().await.unwrap();
    let mut old = servers[0].rsa_keys[0].clone();
    (old.modulus, old.exponent) = (B64.encode(&c.n), B64.encode(&c.e));
    servers[0].rsa_keys = vec![old];
    l.store.set_auth_servers(&servers).await.unwrap();
    let h = json!({"alg":"RS256","kid":"k1"});
    let st = OAuthState::new(Duration::ZERO);
    assert!(check(&l, &st, &sign_with(&retired, &h, &l.claims()), Protocol::Ews).await.is_err());
    assert_eq!(check(&l, &st, &sign_with(&l.key, &h, &l.claims()), Protocol::Ews).await.unwrap(), "alice@contoso.com");
    // With the metadata away the stored keys still serve.
    servers[0].auth_metadata_url = "http://127.0.0.1:1/openid-configuration".into();
    l.store.set_auth_servers(&servers).await.unwrap();
    let st = OAuthState::new(Duration::ZERO);
    assert!(check(&l, &st, &sign_with(&retired, &h, &l.claims()), Protocol::Ews).await.is_ok());
}

#[tokio::test]
async fn certificate_keys_need_x5t_and_are_preferred_over_bare_keys() {
    let l = lab().await;
    let st = OAuthState::new(Duration::ZERO);
    // A self-signed certificate with its own RSA key.
    let signer = KeyPair::generate(KeySize::Rsa2048).unwrap();
    let pkcs8: aws_lc_rs::encoding::Pkcs8V1Der =
        aws_lc_rs::encoding::AsDer::as_der(&signer).unwrap();
    let kp = rcgen::KeyPair::try_from(pkcs8.as_ref()).unwrap();
    let cert = rcgen::CertificateParams::new(vec!["adfs.contoso.com".into()])
        .unwrap()
        .self_signed(&kp)
        .unwrap();
    let der = cert.der().to_vec();
    let thumb = {
        use sha1::{Digest, Sha1};
        B64.encode(Sha1::digest(&der))
    };
    let mut servers = l.store.auth_servers().await.unwrap();
    servers[0].certificates = vec![base64::engine::general_purpose::STANDARD.encode(&der)];
    // Configured by hand: with a metadata URL its document would decide which keys count, from the first token on.
    servers[0].auth_metadata_url = String::new();
    l.store.set_auth_servers(&servers).await.unwrap();
    let h = json!({"alg":"RS256","x5t":thumb});
    assert_eq!(
        check(&l, &st, &sign_with(&signer, &h, &l.claims()), Protocol::Ews)
            .await
            .unwrap(),
        "alice@contoso.com"
    );
    // An unknown x5t: every certificate is tried.
    let h = json!({"alg":"RS256","x5t":"AAAA"});
    assert!(
        check(&l, &st, &sign_with(&signer, &h, &l.claims()), Protocol::Ews)
            .await
            .is_ok()
    );
    // No x5t, and bare keys exist: no x5t is needed, but with certificates present the bare keys are never tried.
    // (The failure marks the keys for a fetch from the metadata URL, which then replaces them: a fresh state each.)
    let bare = l.token(&l.claims());
    expect(
        check(&l, &OAuthState::new(Duration::ZERO), &bare, Protocol::Ews).await,
        Some(1001),
        Category::InvalidSignature,
        "invalid signature",
    );
    // No bare keys, no x5t: the claim is missing.
    servers[0].rsa_keys.clear();
    l.store.set_auth_servers(&servers).await.unwrap();
    let h = json!({"alg":"RS256"});
    expect(
        check(
            &l,
            &OAuthState::new(Duration::ZERO),
            &sign_with(&signer, &h, &l.claims()),
            Protocol::Ews,
        )
        .await,
        Some(2001),
        Category::InvalidToken,
        "'x5t'",
    );
}

#[tokio::test]
async fn the_process_wide_state_serves_each_store_its_own_servers_at_once() {
    let a = lab().await;
    let b = lab().await;
    let (ta, tb) = (a.token(&a.claims()), b.token(&b.claims()));
    // Alternating stores through the global state: each token is valid only for its own store.
    for _ in 0..2 {
        assert!(
            oauth::authenticate_bearer(&a.store, &ta, &req(Protocol::Ews), Some("contoso.com"))
                .await
                .is_ok()
        );
        assert!(
            oauth::authenticate_bearer(&b.store, &tb, &req(Protocol::Ews), Some("contoso.com"))
                .await
                .is_ok()
        );
        assert_eq!(
            oauth::authenticate_bearer(&a.store, &tb, &req(Protocol::Ews), Some("contoso.com"))
                .await
                .unwrap_err()
                .code,
            Some(10004)
        );
    }
    // A cmdlet change is seen by the very next request.
    a.cmd("Set-AuthServer idp -Enabled $false").await.unwrap();
    assert_eq!(
        oauth::authenticate_bearer(&a.store, &ta, &req(Protocol::Ews), Some("contoso.com"))
            .await
            .unwrap_err()
            .code,
        Some(10004)
    );
    assert!(
        oauth::authenticate_bearer(&b.store, &tb, &req(Protocol::Ews), Some("contoso.com"))
            .await
            .is_ok()
    );
}
