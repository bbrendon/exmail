//! `GetUserPhoto` (REST-style GET and SOAP) against a mailbox photo stored as ex-migrate stores it: the associated
//! message `IPM.UserPhoto` of the root with one `UserPhotoHR<size>` binary property per size.

use crate::tests::{Env, call_as, env, first};
use crate::handle;
use axum::{body::Body, extract::Request, http::StatusCode};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_store::{FolderRole, NamedPropKey, NewMessage, PropBlob};

const PSETID_COMMON: uuid::Uuid = uuid::Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046);
const SIZES: [&str; 9] = ["HR648x648", "HR504x504", "HR432x432", "HR360x360", "HR240x240", "HR120x120", "HR96x96", "HR64x64", "HR48x48"];

fn image(tag: &str) -> Vec<u8> {
    let mut b = vec![0xFF, 0xD8, 0xFF, 0xE0];
    b.extend_from_slice(tag.as_bytes());
    b
}

/// Bob's photo with the given sizes.
async fn photo_for_bob(e: &Env, sizes: &[&str]) {
    let store = &e.state.store;
    let bob = store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let root = store.folder_by_role(bob.id, FolderRole::Root).await.unwrap().id;
    let keys: Vec<NamedPropKey> = SIZES.iter().map(|s| NamedPropKey::Name { guid: PSETID_COMMON, name: format!("UserPhoto{s}") }).collect();
    let ids = store.named_property_ids(bob.id, &keys, true).await.unwrap();
    let mut overlay = Vec::new();
    for (name, id) in SIZES.iter().zip(ids) {
        if sizes.contains(name) {
            let mut w = ex_rules::wire::Writer::new();
            ex_rules::props::PropValue::Binary(image(name)).write(&mut w, ex_rules::props::Style::Nspi);
            overlay.push(PropBlob { tag: (u32::from(id.unwrap()) << 16) | 0x0102, value: w.into_vec() });
        }
    }
    store.create_message(bob.id, root, NewMessage { item_class: "IPM.UserPhoto".into(), associated: true, overlay, ..Default::default() }).await.unwrap();
}

async fn get(e: &Env, query: &str, inm: Option<&str>) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut b = Request::builder().method("GET").uri(format!("/EWS/Exchange.asmx/s/GetUserPhoto?{query}")).header("authorization", format!("Basic {}", B64.encode("alice@example.test:secret")));
    if let Some(v) = inm {
        b = b.header("if-none-match", v);
    }
    let resp = handle(e.state.clone(), b.body(Body::empty()).unwrap()).await;
    let (parts, body) = resp.into_parts();
    (parts.status, parts.headers, axum::body::to_bytes(body, 1 << 20).await.unwrap().to_vec())
}

#[tokio::test]
async fn rest_serves_the_size_then_the_smaller_ones_with_an_etag() {
    let e = env().await;
    photo_for_bob(&e, &["HR648x648", "HR96x96", "HR48x48"]).await;
    let (st, h, body) = get(&e, "email=bob@example.test&size=HR96x96", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, image("HR96x96"));
    assert_eq!(h["content-type"], "image/jpeg");
    assert_eq!(h["cache-control"], "private");
    let etag = h["etag"].to_str().unwrap().to_owned();
    assert!(etag.starts_with('"') && etag.len() == 10, "{etag}");
    assert!(h.contains_key("expires"));
    // A size that is not stored steps down to the next smaller one; the ETag is the photo's, whatever the size.
    let (st, h, body) = get(&e, "email=Bob@Example.test&size=hr120x120", None).await;
    assert_eq!((st, body), (StatusCode::OK, image("HR96x96")));
    assert_eq!(h["etag"].to_str().unwrap(), etag);
    let (_, h, body) = get(&e, "email=bob@example.test&size=HR64x64", None).await;
    assert_eq!((body, h["etag"].to_str().unwrap()), (image("HR48x48"), etag.as_str()));
    // The exact quoted ETag is a 304 without a body; anything else is the photo.
    let (st, h, body) = get(&e, "email=bob@example.test&size=HR96x96", Some(&etag)).await;
    assert_eq!((st, body.len()), (StatusCode::NOT_MODIFIED, 0));
    assert_eq!(h["etag"].to_str().unwrap(), etag);
    let (st, ..) = get(&e, "email=bob@example.test&size=HR96x96", Some(etag.trim_matches('"'))).await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn rest_answers_not_found_and_request_errors_like_the_lab() {
    let e = env().await;
    // No photo, an unknown mailbox, the preview of a mailbox without one: 404, empty, one day.
    for q in ["email=bob@example.test&size=HR96x96", "email=nobody@example.test&size=HR96x96", "email=bob@example.test&size=HR96x96&isPreview=true"] {
        let (st, h, body) = get(&e, q, None).await;
        assert_eq!((st, body.len()), (StatusCode::NOT_FOUND, 0), "{q}");
        assert_eq!(h["content-type"], "application/octet-stream");
        assert!(h.contains_key("expires") && !h.contains_key("etag"));
    }
    photo_for_bob(&e, &["HR96x96"]).await;
    // Smaller than every stored size: 404 (the reader only steps down).
    let (st, ..) = get(&e, "email=bob@example.test&size=HR48x48", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    // A missing or unknown size is the WCF error page.
    for q in ["email=bob@example.test", "email=bob@example.test&size=bogus", "email=bob@example.test&size=HR200x200"] {
        let (st, h, body) = get(&e, q, None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{q}");
        assert_eq!(h["content-type"], "text/html");
        assert!(String::from_utf8_lossy(&body).contains("<p class=\"heading1\">Request Error</p>"));
    }
    // A number, or a size the mailbox has no property for, is an empty 500.
    for q in ["email=bob@example.test&size=96", "email=bob@example.test&size=HR1024xN"] {
        let (st, _, body) = get(&e, q, None).await;
        assert_eq!((st, body.len()), (StatusCode::INTERNAL_SERVER_ERROR, 0), "{q}");
    }
    // A missing or malformed address is a fault.
    for q in ["size=HR96x96", "email=&size=HR96x96", "email=notanemail&size=HR96x96"] {
        let (st, h, body) = get(&e, q, None).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{q}");
        assert_eq!(h["content-type"], "application/xml; charset=utf-8");
        assert!(String::from_utf8_lossy(&body).contains("ErrorInvalidSmtpAddress"));
    }
}

#[tokio::test]
async fn soap_answers_with_the_picture_or_its_status() {
    let e = env().await;
    let req = |size: &str| format!("<m:GetUserPhoto><m:Email>bob@example.test</m:Email><m:SizeRequested>{size}</m:SizeRequested></m:GetUserPhoto>");
    let (st, text, doc) = call_as(&e, "alice@example.test", &req("HR96x96")).await;
    // Lab: no photo is HTTP 404 with a success body.
    assert_eq!(st, StatusCode::NOT_FOUND, "{text}");
    assert_eq!(first(&doc, "ResponseCode").trimmed(), "NoError");
    assert_eq!(first(&doc, "HasChanged").trimmed(), "true");
    assert_eq!(first(&doc, "PictureData").trimmed(), "");
    assert!(!text.contains("<ContentType"), "{text}");
    photo_for_bob(&e, &["HR648x648", "HR48x48"]).await;
    let (st, text, doc) = call_as(&e, "alice@example.test", &req("HR96x96")).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(first(&doc, "GetUserPhotoResponse").attr("ResponseClass"), Some("Success"));
    assert!(!text.contains("ResponseMessages"));
    assert_eq!(B64.decode(first(&doc, "PictureData").trimmed()).unwrap(), image("HR48x48"));
    assert_eq!(first(&doc, "ContentType").trimmed(), "image/jpeg");
    assert_eq!(first(&doc, "HasChanged").trimmed(), "true");
    // Without a size the first one of the enumeration (HR48x48) is served.
    let (_, _, doc) = call_as(&e, "alice@example.test", "<m:GetUserPhoto><m:Email>bob@example.test</m:Email></m:GetUserPhoto>").await;
    assert_eq!(B64.decode(first(&doc, "PictureData").trimmed()).unwrap(), image("HR48x48"));
    // The names of the enumeration are case sensitive.
    let (st, text, _) = call_as(&e, "alice@example.test", &req("hr96x96")).await;
    assert_eq!((st, text.contains("ErrorInvalidRequest")), (StatusCode::INTERNAL_SERVER_ERROR, true));
    let (st, text, _) = call_as(&e, "alice@example.test", "<m:GetUserPhoto><m:SizeRequested>HR96x96</m:SizeRequested></m:GetUserPhoto>").await;
    assert_eq!((st, text.contains("ErrorInvalidSmtpAddress")), (StatusCode::INTERNAL_SERVER_ERROR, true));
}

#[tokio::test]
async fn etag_is_the_migrated_user_photo_cache_id_when_present() {
    let e = env().await;
    photo_for_bob(&e, &["HR96x96"]).await;
    let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    // ex-migrate stores the source thumbprint as a signed int; the ETag is `{:08X}` of it as u32 (`PhotoThumbprinter.FormatAsETag`).
    e.state.store.set_config(bob.id, "user_photo_cache_id", Some(&serde_json::json!(0xA1B2C3D4u32 as i32))).await.unwrap();
    let (st, h, _) = get(&e, "email=bob@example.test&size=HR96x96", None).await;
    assert_eq!((st, h["etag"].to_str().unwrap()), (StatusCode::OK, "\"A1B2C3D4\""));
    let (st, ..) = get(&e, "email=bob@example.test&size=HR96x96", Some("\"A1B2C3D4\"")).await;
    assert_eq!(st, StatusCode::NOT_MODIFIED);
}
