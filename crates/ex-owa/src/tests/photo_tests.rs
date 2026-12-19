//! `UploadPhoto` (preview, save, cancel, clear) and `GetPersonaPhoto` through real `service.svc` requests.

use super::*;
use base64::Engine;

fn png(w: u32, h: u32) -> String {
    let mut out = Vec::new();
    let img = image::RgbImage::from_pixel(w, h, image::Rgb([200, 60, 20]));
    image::write_buffer_with_format(&mut std::io::Cursor::new(&mut out), &img, w, h, image::ExtendedColorType::Rgb8, image::ImageFormat::Png).unwrap();
    base64::engine::general_purpose::STANDARD.encode(out)
}

async fn upload(e: &Env, c: &str, k: &str, command: i64, email: &str, content: Option<String>) -> Resp {
    let mut req = json!({"__type": "UploadPhotoRequest:#Exchange", "Command": command, "EmailAddress": email});
    if let Some(content) = content {
        req["Content"] = json!(content);
    }
    service(e, c, k, "UploadPhoto", &json!({"request": req})).await
}

const PHOTO: &str = "/owa/service.svc/s/GetPersonaPhoto?email=alice%40example.test&UA=0&size=HR96x96";

#[tokio::test]
async fn upload_preview_save_cancel_and_clear_follow_the_photo_pipeline() {
    let e = env().await;
    let c = logon(&e, "alice@example.test", "secret", "4").await;
    let (c, k) = get_canary(&e, &c).await;
    let me = "alice@example.test";
    // No photo: the clear 1x1 GIF, one day.
    let r = send(&e, "GET", PHOTO, &[("cookie", &c)], "").await;
    assert_eq!((r.status, r.header("content-type"), r.header("etag")), (StatusCode::OK, "image/gif", ""));
    // Saving without a preview fails like the reader: no `IPM.UserPhoto.Preview`.
    let r = upload(&e, &c, &k, 0, me, None).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(r.json()["Body"]["FaultMessage"], "No photo with class 'IPM.UserPhoto.Preview' exists.");
    // Rejected uploads.
    let r = upload(&e, &c, &k, 1, me, Some(base64::engine::general_purpose::STANDARD.encode("hello"))).await;
    assert_eq!(r.json()["Body"]["FaultMessage"], "The file you chose isn't an image. Please choose a different file.");
    assert_eq!(upload(&e, &c, &k, 1, me, Some(png(40, 90))).await.json()["Body"]["ExceptionName"], "UserPhotoImageTooSmallException");
    assert_eq!(upload(&e, &c, &k, 1, "", None).await.json()["Body"]["ExceptionName"], "OwaInvalidRequestException");
    assert_eq!(upload(&e, &c, &k, 1, "nobody@example.test", Some(png(100, 100))).await.json()["Body"]["ExceptionName"], "OwaInvalidRequestException");
    assert_eq!(upload(&e, &c, &k, 1, "bob@example.test", Some(png(100, 100))).await.json()["Body"]["ExceptionName"], "OwaInvalidOperationException");
    // A preview is served as the preview only.
    let r = upload(&e, &c, &k, 1, me, Some(png(300, 200))).await;
    assert_eq!((r.status, r.body.as_str()), (StatusCode::OK, "{}"));
    let r = send(&e, "GET", &format!("{PHOTO}&isPreview=true"), &[("cookie", &c)], "").await;
    assert_eq!((r.status, r.header("content-type")), (StatusCode::OK, "image/jpeg"));
    let preview_etag = r.header("etag").to_owned();
    assert_eq!(preview_etag.len(), 10, "{preview_etag}");
    let r = send(&e, "GET", PHOTO, &[("cookie", &c)], "").await;
    assert_eq!(r.header("content-type"), "image/gif");
    // Cancel.
    upload(&e, &c, &k, 3, me, None).await;
    let r = send(&e, "GET", &format!("{PHOTO}&isPreview=true"), &[("cookie", &c)], "").await;
    assert_eq!(r.header("content-type"), "image/gif");
    // Preview then save: the photo, its ETag, the 304 and the smaller sizes.
    upload(&e, &c, &k, 1, me, Some(png(700, 700))).await;
    assert_eq!(upload(&e, &c, &k, 0, me, None).await.status, StatusCode::OK);
    let r = send(&e, "GET", PHOTO, &[("cookie", &c)], "").await;
    assert_eq!((r.status, r.header("content-type")), (StatusCode::OK, "image/jpeg"));
    assert_eq!((r.header("cache-control"), r.headers.contains_key("expires")), ("private", true));
    let etag = r.header("etag").to_owned();
    let r = send(&e, "GET", PHOTO, &[("cookie", &c), ("if-none-match", &etag)], "").await;
    assert_eq!((r.status, r.body.len(), r.header("etag")), (StatusCode::NOT_MODIFIED, 0, etag.as_str()));
    let r = send(&e, "GET", PHOTO, &[("cookie", &c), ("if-none-match", "\"00000000\"")], "").await;
    assert_eq!(r.status, StatusCode::OK);
    // The preview is gone after the save; the directory photo is the 64x64 size.
    let alice = e.state.store.account_by_address(me).await.unwrap().unwrap();
    // (Exchange leaves the preview's thumbprint property; the message is what is gone.)
    let gone = e.state.store.photo_retrieve(alice.id, ex_store::photo::PhotoSize::Hr96, true, None).await.unwrap();
    assert_eq!(gone, ex_store::photo::Served::Directory(e.state.store.photo_ad_thumbnail(alice.id).await.unwrap().unwrap()));
    assert!(e.state.store.photo_ad_thumbnail(alice.id).await.unwrap().is_some());
    // Clearing: the thumbprint is 0 and the photo is the GIF again, whatever the ETag.
    assert_eq!(upload(&e, &c, &k, 2, me, None).await.status, StatusCode::OK);
    let r = send(&e, "GET", PHOTO, &[("cookie", &c), ("if-none-match", &etag)], "").await;
    assert_eq!((r.status, r.header("content-type")), (StatusCode::OK, "image/gif"));
    assert!(e.state.store.photo_ad_thumbnail(alice.id).await.unwrap().is_none());
}

#[tokio::test]
async fn persona_photo_sizes_fall_back_and_other_mailboxes_have_none() {
    let e = env().await;
    let c = logon(&e, "alice@example.test", "secret", "4").await;
    let (c, k) = get_canary(&e, &c).await;
    // 100x100: HR96x96 and smaller exist; HR240x240 answers with the next smaller one (96).
    upload(&e, &c, &k, 1, "alice@example.test", Some(png(100, 100))).await;
    upload(&e, &c, &k, 0, "alice@example.test", None).await;
    let a = send(&e, "GET", "/owa/service.svc/s/GetPersonaPhoto?email=alice%40example.test&size=HR240x240", &[("cookie", &c)], "").await;
    let b = send(&e, "GET", PHOTO, &[("cookie", &c)], "").await;
    assert_eq!((a.status, a.body.len()), (StatusCode::OK, b.body.len()));
    let r = send(&e, "GET", "/owa/service.svc/s/GetPersonaPhoto?email=bob%40example.test&size=HR96x96", &[("cookie", &c)], "").await;
    assert_eq!(r.header("content-type"), "image/gif");
    let r = send(&e, "GET", "/owa/service.svc/s/GetPersonaPhoto?email=alice%40example.test&size=HR1024xN", &[("cookie", &c)], "").await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
}
