//! A disabled or removed mailbox can't be opened over POP (analysis/124).

use ex_store::Disconnect;

use super::*;

#[tokio::test]
async fn a_disconnected_mailbox_cannot_be_opened() {
    let env = env().await;
    deliver(&env, &[b"Subject: kept\r\n\r\nx\r\n"]).await;
    let mut open = Client::logged_in(&env).await;
    env.store.disconnect_mailbox(env.account, Disconnect::Disable).await.unwrap();
    // The session that was open shows nothing of it.
    let out = open.multi("RETR 1").await.join("\n");
    assert!(!out.contains("Subject: kept"), "{out}");
    let mut c = Client::implicit(&env).await;
    c.line().await;
    assert_eq!(c.cmd("USER bob@example.com").await, "+OK");
    let out = c.cmd("PASS secret").await;
    assert!(out.starts_with("-ERR"), "{out}");
}
