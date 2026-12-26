//! Sweep and the Quick steps / Conditional formatting / Customize actions documents (`/me/sweep`, `/me/settings/...`).

use crate::common;
use axum::http::{Method, StatusCode};
use common::*;
use ex_store::{Flags, FolderRole};
use serde_json::{Value, json};

const B: &str = "/mail/api/v1/me";

async fn call(env: &Env, m: Method, u: &User, path: &str, body: Value) -> Resp {
    let mut h = u.write().to_vec();
    h.push(("content-type", "application/json"));
    send(env, m, &format!("{B}/{path}"), &h, &body.to_string()).await
}

async fn count(env: &Env, user: &str, role: FolderRole) -> usize {
    let acct = env.store.account_by_address(user).await.unwrap().unwrap();
    let f = env.store.folder_by_role(acct.id, role).await.unwrap();
    env.store.items(acct.id, f.id).await.unwrap().len()
}

fn mail(from: &str, n: i64) -> Vec<u8> {
    format!("From: {from}\r\nTo: alice@example.com\r\nSubject: s{n}\r\nMessage-ID: <{n}@x>\r\n\r\nhi\r\n").into_bytes()
}

#[tokio::test]
async fn sweep_keeps_the_latest_and_remembers_the_rule() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    for n in 1..=3 {
        deliver(&env, "alice@example.com", FolderRole::Inbox, &mail("spam@x.test", n), Flags::default(), n).await;
    }
    deliver(&env, "alice@example.com", FolderRole::Inbox, &mail("friend@x.test", 9), Flags::default(), 9).await;
    let r = call(&env, Method::POST, &alice, "sweep", json!({"sender": "spam@x.test", "folderId": "inbox", "action": "delete", "mode": "keepLatest", "always": true})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["moved"], 2);
    assert_eq!(count(&env, "alice@example.com", FolderRole::Inbox).await, 2);
    assert_eq!(count(&env, "alice@example.com", FolderRole::DeletedItems).await, 2);
    let rules = call(&env, Method::GET, &alice, "sweep/rules", json!({})).await.json();
    assert_eq!(rules["value"].as_array().unwrap().len(), 1);
    assert_eq!(rules["value"][0]["folderName"], "Inbox");
    // A new message of the sender: the rule sweeps it on the next run, the latest stays.
    deliver(&env, "alice@example.com", FolderRole::Inbox, &mail("spam@x.test", 4), Flags::default(), 4).await;
    let run = call(&env, Method::POST, &alice, "sweep/run", json!({})).await;
    assert_eq!(run.json()["moved"], 1);
    let id = rules["value"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(call(&env, Method::DELETE, &alice, &format!("sweep/rules/{id}"), json!({})).await.status, StatusCode::NO_CONTENT);
    assert_eq!(call(&env, Method::DELETE, &alice, &format!("sweep/rules/{id}"), json!({})).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn sweep_refuses_bad_requests() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    for body in [
        json!({"sender": "nobody", "folderId": "inbox", "action": "delete", "mode": "all"}),
        json!({"sender": "a@x.test", "folderId": "inbox", "action": "burn", "mode": "all"}),
        json!({"sender": "a@x.test", "folderId": "inbox", "action": "delete", "mode": "olderThan", "days": 0}),
        json!({"sender": "a@x.test", "folderId": "inbox", "action": "move", "mode": "all"}),
    ] {
        assert_eq!(call(&env, Method::POST, &alice, "sweep", body).await.status, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn the_automation_documents_round_trip_and_are_bounded() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    let doc = json!({"version": 1, "quickSteps": [{"name": "Done", "actions": [{"type": "markRead"}]}]});
    assert_eq!(call(&env, Method::GET, &alice, "settings/quickSteps", json!({})).await.json(), json!({}));
    assert_eq!(call(&env, Method::PUT, &alice, "settings/quickSteps", doc.clone()).await.status, StatusCode::OK);
    assert_eq!(call(&env, Method::GET, &alice, "settings/quickSteps", json!({})).await.json(), doc);
    assert_eq!(call(&env, Method::GET, &bob, "settings/quickSteps", json!({})).await.json(), json!({}));
    let many: Vec<Value> = (0..5).map(|i| json!(format!("a{i}"))).collect();
    assert_eq!(call(&env, Method::PUT, &alice, "settings/customizeActions", json!({"quickActions": many})).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(call(&env, Method::PUT, &alice, "settings/customizeActions", json!({"quickActions": ["delete", "flag"]})).await.status, StatusCode::OK);
    let rules: Vec<Value> = (0..101).map(|i| json!({"name": format!("r{i}")})).collect();
    assert_eq!(call(&env, Method::PUT, &alice, "settings/conditionalFormatting", json!({"rules": rules})).await.status, StatusCode::BAD_REQUEST);
}
