//! A disabled or removed mailbox can't be opened over ActiveSync (analysis/124).

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use base64::Engine;
use ex_core::Config;
use ex_http::AppState;
use ex_store::Store;
use ex_wbxml::{Element, encode, tags::folderhierarchy as fh};
use ex_store::Disconnect;
use std::sync::Arc;
use tower::ServiceExt;

struct Env {
    _dir: tempfile::TempDir,
    state: AppState,
    store: Store,
    bob: i64,
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password("secret");
    let bob = store.create_account("bob@example.com", "Bob", Some(&hash)).await.unwrap();
    let config: Config = Config {
        hostname: "mail.example.com".into(),
        domains: vec!["example.com".into()],
        data_dir: dir.path().to_path_buf(),
        listen: Default::default(),
        tls: None,
        storage: Default::default(),
        ldap: None,
        proxy: Default::default(),
        antispam: Default::default(),
        dns: Default::default(),
        owa: Default::default(),
        address_book: Default::default(),
        ecp: Default::default(),
        oidc: None,
        kerberos: None,
        webmail: Default::default(),
        logging: Default::default(),
        activesync: Default::default(),
        eas_client_cert: Default::default(),
    };
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    Env { _dir: dir, state, store, bob: bob.id }
}

fn basic() -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("bob@example.com:secret"))
}

fn request(method: &str, uri: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri).header(header::AUTHORIZATION, basic()).header(header::HOST, "mail.example.com");
    for (n, v) in headers {
        b = b.header(*n, *v);
    }
    b.body(Body::from(body)).unwrap()
}

macro_rules! serve {
    ($name:ident, $handle:path) => {
        async fn $name(e: &Env, req: Request<Body>) -> StatusCode {
            let state = e.state.clone();
            let app = Router::new().fallback(move |req: axum::extract::Request| {
                let state = state.clone();
                async move { $handle(state, req).await }
            });
            app.oneshot(req).await.unwrap().status()
        }
    };
}
serve!(eas, ex_eas::handle);

async fn foldersync(e: &Env, version: &str) -> StatusCode {
    let body = encode(&Element::new(fh::FOLDER_SYNC).with(Element::text(fh::SYNC_KEY, "0")));
    let uri = "/Microsoft-Server-ActiveSync?Cmd=FolderSync&User=bob@example.com&DeviceId=DEV1&DeviceType=iPhone";
    eas(e, request("POST", uri, &[("MS-ASProtocolVersion", version), ("Content-Type", "application/vnd.ms-sync.wbxml")], body)).await
}

#[tokio::test]
async fn a_disconnected_mailbox_cannot_be_opened() {
    let e = env().await;
    assert_eq!(foldersync(&e, "14.1").await, StatusCode::OK);
    e.store.disconnect_mailbox(e.bob, Disconnect::Disable).await.unwrap();
    assert_eq!(foldersync(&e, "14.1").await, StatusCode::UNAUTHORIZED);
    // A new mailbox at the address is another one: the password is its own.
    e.store.create_account("bob@example.com", "Bob Two", None).await.unwrap();
    assert_eq!(foldersync(&e, "14.1").await, StatusCode::UNAUTHORIZED);
}
