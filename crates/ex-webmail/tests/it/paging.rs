//! A large folder is listed page by page in SQL: a page reads only its own item rows, and a row reads only the start
//! of its message. One test in its own binary, because `ex_store::ITEM_ROWS_LOADED` counts for the whole process.

use crate::common;

use axum::http::{Method, StatusCode};
use common::*;
use ex_store::{Flags, FolderRole, ITEM_ROWS_LOADED};
use std::sync::atomic::Ordering;

const N: i64 = 3000;

fn small(i: i64) -> Vec<u8> {
    format!("From: \"Sender {i}\" <s{i}@example.net>\r\nTo: Alice Example <alice@example.com>\r\nSubject: m{i}\r\n\r\nBody of   message {i}.\r\n").into_bytes()
}

/// A message far larger than what a list row reads: its body text first, the attachment at the end.
fn large() -> Vec<u8> {
    let filler = "x".repeat(76);
    let data: String = (0..4000).map(|_| format!("{filler}\r\n")).collect();
    format!(
        "From: Big <big@example.net>\r\nTo: alice@example.com\r\nSubject: large\r\nImportance: High\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nSee the   attached file.\r\n\
         --b\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"data.bin\"\r\n\r\n{data}--b--\r\n"
    )
    .into_bytes()
}

#[tokio::test]
async fn a_large_folder_pages_in_sql_with_bounded_reads() {
    let env = enabled().await;
    for i in 0..N {
        // Received out of id order (every third message is older), so the page order is the received time's.
        let minute = if i % 3 == 0 { i - 10_000 } else { i };
        deliver(&env, "alice@example.com", FolderRole::Inbox, &small(i), Flags::default(), minute).await;
    }
    let big = deliver(&env, "alice@example.com", FolderRole::Inbox, &large(), Flags::SEEN, N + 1).await;
    assert!(big.size > 256 << 10);
    let u = login(&env, "alice@example.com", "alice-pw").await;
    let h = u.get();

    // The order the pages must follow: newest received first, then the higher id.
    let mut expected: Vec<(i64, String)> = (0..N).map(|i| (if i % 3 == 0 { i - 10_000 } else { i }, format!("m{i}"))).collect();
    expected.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.len().cmp(&a.1.len())).then(b.1.cmp(&a.1)));
    let mut expected: Vec<String> = expected.into_iter().map(|(_, s)| s).collect();
    expected.insert(0, "large".into());

    let before = ITEM_ROWS_LOADED.load(Ordering::Relaxed);
    let r = send(&env, Method::GET, "/mail/api/v1/me/mailFolders/inbox/messages?$top=50", &h, "").await;
    let rows = ITEM_ROWS_LOADED.load(Ordering::Relaxed) - before;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(rows <= 51, "a page of 50 read {rows} item rows");
    let j = r.json();
    let v = j["value"].as_array().unwrap();
    let subjects: Vec<&str> = v.iter().map(|m| m["subject"].as_str().unwrap()).collect();
    assert_eq!(subjects, expected[..50].iter().map(String::as_str).collect::<Vec<_>>());
    // The large message: preview, importance and attachment from the start of its MIME.
    let l = &v[0];
    assert_eq!((l["bodyPreview"].as_str(), l["importance"].as_str(), l["hasAttachments"].as_bool(), l["isRead"].as_bool()), (Some("See the attached file."), Some("high"), Some(true), Some(true)));
    assert_eq!(v[1]["from"]["emailAddress"]["name"], format!("Sender {}", N - 1));
    assert_eq!(v[1]["bodyPreview"], format!("Body of message {}.", N - 1));

    // Deep pages: still one page of rows each, in the same order.
    for skip in [1000usize, 2950] {
        let before = ITEM_ROWS_LOADED.load(Ordering::Relaxed);
        let j = send(&env, Method::GET, &format!("/mail/api/v1/me/mailFolders/inbox/messages?$top=50&$skip={skip}"), &h, "").await.json();
        let rows = ITEM_ROWS_LOADED.load(Ordering::Relaxed) - before;
        assert!(rows <= 51, "skip {skip}: {rows} item rows");
        let subjects: Vec<&str> = j["value"].as_array().unwrap().iter().map(|m| m["subject"].as_str().unwrap()).collect();
        let want = &expected[skip..(skip + 50).min(expected.len())];
        assert_eq!(subjects, want.iter().map(String::as_str).collect::<Vec<_>>(), "skip {skip}");
        assert_eq!(j.get("@odata.nextLink").is_some(), skip + 50 < expected.len());
    }

    // The full message still reads all of it.
    let j = send(&env, Method::GET, &format!("/mail/api/v1/me/messages/{}", big.id), &h, "").await.json();
    assert_eq!(j["attachments"][0]["name"], "data.bin");
    assert!(j["attachments"][0]["size"].as_u64().unwrap() > 256 << 10);
}
