//! `AUTH NTLM` / `X-EXPS NTLM` over real sockets, and the header block of mail submitted that way.

use super::*;
use base64::Engine;
use ex_auth::ntlm::{client, flags};

fn b64(b: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(b)
}

fn unb64(s: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(s).unwrap()
}

const FLAGS: u32 = flags::UNICODE
    | flags::REQUEST_TARGET
    | flags::NTLM
    | flags::ALWAYS_SIGN
    | flags::EXTENDED_SESSIONSECURITY
    | flags::BITS_128
    | flags::KEY_EXCH
    | flags::BITS_56
    | flags::SIGN;

/// Sends the Type 3 for `type2` (answering `type1`) and returns the reply to it.
async fn type3(c: &mut Client, type1: &[u8], type2: &str, user: &str, domain: &str, password: &str) -> (u16, String) {
    let o = client::Options {
        user,
        domain,
        password,
        workstation: "PC1",
        client_challenge: [7; 8],
        mic: true,
        version: true,
        zero_lm: true,
        key_exch: true,
        type1,
    };
    let (t3, _) = client::authenticate(&unb64(type2), &o);
    c.cmd(&b64(&t3)).await
}

/// `AUTH NTLM` the way Windows clients do it: no initial response, `334 NTLM supported`, Type 1, Type 2, Type 3.
async fn ntlm_login(c: &mut Client, user: &str, domain: &str, password: &str) -> (u16, String) {
    assert_eq!(c.expect("AUTH NTLM", 334).await, "NTLM supported");
    let t1 = client::negotiate(FLAGS);
    let type2 = c.expect(&b64(&t1), 334).await;
    assert!(unb64(&type2).starts_with(b"NTLMSSP\0"), "{type2}");
    type3(c, &t1, &type2, user, domain, password).await
}

async fn fresh(mode: Mode, tls: bool) -> (Env, Client) {
    fresh_with(mode, tls, Limits::default()).await
}

async fn fresh_with(mode: Mode, tls: bool, limits: Limits) -> (Env, Client) {
    let e = env().await;
    let addr = start(&e, mode, limits).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO client.test", 250).await;
    if tls {
        c.starttls().await;
        c.expect("EHLO client.test", 250).await;
    }
    (e, c)
}

#[tokio::test]
async fn ntlm_on_submission_before_tls_authenticates_and_mail_flows() {
    // Live capture: the Client Frontend connector offers `AUTH GSSAPI NTLM` before STARTTLS.
    let (e, mut c) = fresh(Mode::Submission, false).await;
    assert_eq!(ntlm_login(&mut c, "alice", "EXAMPLE", PW).await, (235, "2.7.0 Authentication successful".into()));
    // Authenticated: a second AUTH is refused, the mechanism lines are gone from EHLO.
    assert_eq!(c.expect("AUTH NTLM", 503).await, "5.5.2 Auth command already specified");
    let (_, l) = {
        c.send("EHLO client.test").await;
        c.reply().await
    };
    assert!(!l.iter().any(|x| x.starts_with("AUTH ")), "{l:?}");
    send_message(&mut c, "alice@example.test", &["bob@example.test"]).await;
    let text = String::from_utf8(inbox(&e, "bob@example.test").await.remove(0)).unwrap();
    // The hub sees every proxied client session as `Login` (07), whatever mechanism the client used.
    assert!(text.contains("X-MS-Exchange-Organization-AuthAs: Internal\r\nX-MS-Exchange-Organization-AuthMechanism: 07\r\n"), "{text}");
}

#[tokio::test]
async fn ntlm_with_initial_response_and_upn_login() {
    let (_e, mut c) = fresh(Mode::Submission, true).await;
    let t1 = client::negotiate(FLAGS);
    // `AUTH NTLM <Type 1>`: no `334 NTLM supported` round trip.
    let type2 = c.expect(&format!("AUTH NTLM {}", b64(&t1)), 334).await;
    assert!(unb64(&type2).starts_with(b"NTLMSSP\0"), "{type2}");
    assert_eq!(type3(&mut c, &t1, &type2, "alice@example.test", "", PW).await, (235, "2.7.0 Authentication successful".into()));
}

#[tokio::test]
async fn ntlm_wrong_password_counts_and_disconnects_after_more_than_three() {
    let (_e, mut c) = fresh(Mode::Submission, true).await;
    for _ in 0..3 {
        assert_eq!(ntlm_login(&mut c, "alice", "EXAMPLE", "wrong").await, (535, "5.7.3 Authentication unsuccessful".into()));
    }
    // More than MaxLogonFailures (3): the 421 replaces the 535 and the connection closes.
    let (code, t) = ntlm_login(&mut c, "alice", "EXAMPLE", "wrong").await;
    assert_eq!(code, 421, "{t}");
    assert!(t.starts_with("4.5.11 Too many authentication errors (4) on this connection"), "{t}");
    assert!(c.is_closed().await);
}

#[tokio::test]
async fn ntlm_refusals() {
    let (e, mut c) = fresh_with(Mode::Submission, true, Limits { max_auth_failures: 0, ..Limits::default() }).await;
    // Unknown user, a foreign domain and a mailbox without NT hash are all `535 5.7.3`.
    assert_eq!(ntlm_login(&mut c, "nobody", "EXAMPLE", PW).await.0, 535);
    assert_eq!(ntlm_login(&mut c, "alice", "ELSEWHERE", PW).await.0, 535);
    let carol = e.state.store.create_account("carol@example.test", "Carol", Some(&ex_auth::hash_password(PW))).await.unwrap();
    assert!(e.state.store.nt_hash(carol.id).await.unwrap().is_none());
    assert_eq!(ntlm_login(&mut c, "carol", "EXAMPLE", PW).await.0, 535);
    // Not base64, and not an NTLM message.
    assert_eq!(c.expect("AUTH NTLM !!!notbase64", 535).await, "5.7.3 Authentication unsuccessful");
    let (code, t) = c.cmd(&format!("AUTH NTLM {}", b64(b"hello"))).await;
    assert_eq!((code, t.as_str()), (535, "5.7.3 Authentication unsuccessful"));
}

#[tokio::test]
async fn ntlm_cancel_with_asterisk() {
    let (_e, mut c) = fresh(Mode::Submission, true).await;
    assert_eq!(c.expect("AUTH NTLM", 334).await, "NTLM supported");
    assert_eq!(c.expect("*", 501).await, "5.5.4 Authentication cancelled");
    assert_eq!(c.expect("AUTH NTLM *", 501).await, "5.5.4 Authentication cancelled");
    // Cancelled after the challenge too.
    let t1 = client::negotiate(FLAGS);
    c.expect(&format!("AUTH NTLM {}", b64(&t1)), 334).await;
    assert_eq!(c.expect("*", 501).await, "5.5.4 Authentication cancelled");
    // Still usable.
    assert_eq!(ntlm_login(&mut c, "alice", "EXAMPLE", PW).await.0, 235);
}

#[tokio::test]
async fn gssapi_is_not_offered_and_unknown() {
    let (_e, mut c) = fresh(Mode::Submission, true).await;
    assert_eq!(c.expect("AUTH GSSAPI", 504).await, "5.7.4 Unrecognized authentication type");
    assert_eq!(c.expect("X-EXPS NTLM", 504).await, "5.7.4 Unrecognized authentication type");
}

#[tokio::test]
async fn port_25_offers_ntlm_but_users_cannot_submit_there() {
    let (_e, mut c) = fresh(Mode::Relay, false).await;
    // The Default Frontend connector gives users no submit permission: the exchange runs, the logon fails.
    assert_eq!(ntlm_login(&mut c, "alice", "EXAMPLE", PW).await, (535, "5.7.3 Authentication unsuccessful".into()));
    // X-EXPS is for Exchange servers (machine accounts): `454 4.7.0` and the connection is closed.
    assert_eq!(c.expect("X-EXPS NTLM", 334).await, "NTLM supported");
    let t1 = client::negotiate(FLAGS);
    let type2 = c.expect(&b64(&t1), 334).await;
    assert_eq!(type3(&mut c, &t1, &type2, "alice", "EXAMPLE", PW).await, (454, "4.7.0 Temporary authentication failure".into()));
    assert!(c.is_closed().await);
}

#[tokio::test]
async fn submitted_message_header_block_follows_the_lab_order() {
    // Live capture imap-993-messages.txt: MIME-Version first, the two Received hops, the client's headers,
    // then Return-Path, the organization headers, X-Originating-IP, X-ClientProxiedBy, latency, BccFoldering.
    let (e, mut c) = fresh(Mode::Submission, true).await;
    assert_eq!(ntlm_login(&mut c, "alice", "EXAMPLE", PW).await.0, 235);
    c.expect("MAIL FROM:<alice@example.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("DATA", 354).await;
    c.raw(
        b"From: alice@example.test\r\nTo: bob@example.test\r\nSubject: order\r\nMIME-Version: 1.0\r\nReturn-Path: <forged@x.test>\r\nContent-Type: text/plain\r\n\r\nhi\r\n.\r\n",
    )
    .await;
    assert_eq!(c.reply().await.0, 250);
    let text = String::from_utf8(inbox(&e, "bob@example.test").await.remove(0)).unwrap();
    let names: Vec<&str> = text
        .split("\r\n\r\n")
        .next()
        .unwrap()
        .split("\r\n")
        .filter(|l| !l.starts_with(' '))
        .map(|l| l.split(':').next().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "MIME-Version",
            "Received",
            "Received",
            "From",
            "To",
            "Subject",
            // A Return-Path the client sent is rewritten where it stands (MimeHeaderHelper.SetReturnPathHeader).
            "Return-Path",
            "Content-Type",
            "Message-ID",
            "Date",
            "X-MS-Exchange-Organization-Network-Message-Id",
            "X-MS-Exchange-Organization-AuthSource",
            "X-MS-Exchange-Organization-AuthAs",
            "X-MS-Exchange-Organization-AuthMechanism",
            "X-Originating-IP",
            "X-ClientProxiedBy",
            "X-MS-Exchange-Transport-EndToEndLatency",
            "X-MS-Exchange-Processed-By-BccFoldering",
        ],
        "{text}"
    );
    assert!(text.contains("\r\nReturn-Path: alice@example.test\r\n"), "{text}");
    assert!(!text.contains("forged"), "{text}");
    // Folded the way the lab folds it (live capture: the second address continues on a new line).
    assert!(text.contains("X-ClientProxiedBy: mail.example.test (127.0.0.1) To mail.example.test\r\n (127.0.0.1)\r\n"), "{text}");
    let flat = text.replace("\r\n ", " ");
    // The Mailbox Transport hop carries the TLS parameters of the session the message came in on.
    let tls = flat.split("with Microsoft SMTP Server (version=").nth(1).unwrap().split(") id").next().unwrap().to_owned();
    assert!(tls.starts_with("TLS1_") && tls.contains(", cipher=TLS"), "{tls}");
    assert_eq!(flat.matches(&format!("(version={tls})")).count(), 2, "both hops show the one negotiated session: {flat}");
}

#[test]
fn timespan_is_the_dotnet_c_format() {
    use std::time::Duration;
    assert_eq!(crate::delivery::timespan(Duration::from_micros(353_242)), "00:00:00.3532420");
    assert_eq!(crate::delivery::timespan(Duration::from_millis(11_138)), "00:00:11.1380000");
    assert_eq!(crate::delivery::timespan(Duration::from_secs(3)), "00:00:03");
    assert_eq!(crate::delivery::timespan(Duration::from_secs(90_061)), "1.01:01:01");
}
