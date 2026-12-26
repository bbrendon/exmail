//! A disabled or removed mailbox can't be opened over Outlook on the web (analysis/124).

use super::*;
use ex_store::Disconnect;

#[tokio::test]
async fn a_disconnected_mailbox_cannot_be_opened() {
    let e = env().await;
    let cookies = logon(&e, "bob@example.test", PW, "0").await;
    let (cookies, _) = get_canary(&e, &cookies).await;
    let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap().id;
    e.state.store.disconnect_mailbox(bob, Disconnect::Disable).await.unwrap();
    // The session is over, and the kept password opens none.
    let r = send(&e, "GET", "/owa/", &[("cookie", &cookies)], "").await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.body);
    assert!(r.header("location").contains("logon.aspx"), "{}", r.header("location"));
    let body = format!("destination=%2Fowa%2F&flags=0&username=bob@example.test&password={PW}&forcedownlevel=0");
    let r = send(&e, "POST", "/owa/auth.owa", &[("content-type", FORM)], &body).await;
    assert!(r.header("location").contains("reason=2"), "{} {}", r.status, r.header("location"));
}
