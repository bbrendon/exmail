//! A disabled or removed mailbox can't be opened over IMAP (analysis/124).

use ex_store::Disconnect;

use super::*;

#[tokio::test]
async fn a_disconnected_mailbox_cannot_be_opened() {
    let env = env().await;
    deliver(&env, &[b"Subject: kept\r\n\r\nx\r\n"]).await;
    let mut open = Client::logged_in(&env).await;
    assert!(joined(&open.cmd("SELECT INBOX").await).contains("* 1 EXISTS"));
    env.store.disconnect_mailbox(env.account, Disconnect::Disable).await.unwrap();
    // The session that was open shows nothing of it; the server may end it.
    open.send_raw(b"x1 FETCH 1 BODY[]\r\nx2 SELECT INBOX\r\nx3 LOGOUT\r\n").await;
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(10), tokio::io::AsyncReadExt::read_to_end(&mut open.r, &mut out)).await;
    let out = String::from_utf8_lossy(&out);
    assert!(!out.contains("Subject: kept") && !out.contains("x2 OK"), "{out}");
    let mut c = Client::implicit(&env).await;
    c.line().await;
    assert_eq!(c.cmd("LOGIN bob@example.com secret").await[0], "a1 NO LOGIN failed.");
}
