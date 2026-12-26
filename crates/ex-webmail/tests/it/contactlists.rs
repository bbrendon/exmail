//! Contact lists (`/me/contactLists`, analysis/95-webmail.md §7.23): IPM.DistList items stored as EWS stores them.

use crate::common;
use axum::http::Method;
use common::*;
use serde_json::{Value, json};

async fn call(env: &Env, u: &User, m: Method, path: &str, body: Option<Value>) -> Resp {
    let mut h = vec![("content-type", "application/json")];
    h.extend(u.write());
    send(env, m, &format!("/mail/api/v1{path}"), &h, &body.map(|b| b.to_string()).unwrap_or_default()).await
}

#[tokio::test]
async fn lists_are_created_edited_and_deleted() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let c = call(&env, &alice, Method::POST, "/me/contacts", Some(json!({"givenName": "Carol", "surname": "C", "emailAddresses": [{"address": "carol@other.test"}]}))).await.json();
    let made = call(&env, &alice, Method::POST, "/me/contactLists", Some(json!({"displayName": "Team", "members": [
        {"contactId": c["id"]}, {"name": "Bob", "address": "bob@example.com"}, {"address": "x@y.test"}, {"address": "X@y.test"}]}))).await;
    assert_eq!(made.status, 201);
    let l = made.json();
    let kinds: Vec<&str> = l["members"].as_array().unwrap().iter().map(|m| m["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, vec!["contact", "mailbox", "oneOff"], "a member added twice is dropped");
    assert_eq!(l["memberCount"], 3);
    let id = l["id"].as_str().unwrap();
    // The contact list is not a contact.
    let contacts = send(&env, Method::GET, "/mail/api/v1/me/contacts", &alice.get(), "").await.json();
    assert_eq!(contacts["value"].as_array().unwrap().len(), 1);
    let all = send(&env, Method::GET, "/mail/api/v1/me/contactLists", &alice.get(), "").await.json();
    assert_eq!(all["value"][0]["displayName"], "Team");
    // Add, remove, rename.
    let added = call(&env, &alice, Method::POST, &format!("/me/contactLists/{id}/members"), Some(json!({"name": "Dan", "address": "dan@y.test"}))).await;
    assert_eq!(added.status, 201);
    let mid = added.json()["id"].as_str().unwrap().to_owned();
    assert_eq!(call(&env, &alice, Method::DELETE, &format!("/me/contactLists/{id}/members/{mid}"), None).await.status, 204);
    assert_eq!(call(&env, &alice, Method::DELETE, &format!("/me/contactLists/{id}/members/{mid}"), None).await.status, 404);
    let p = call(&env, &alice, Method::PATCH, &format!("/me/contactLists/{id}"), Some(json!({"displayName": "Crew"}))).await.json();
    assert_eq!((p["displayName"].as_str().unwrap(), p["memberCount"].as_u64().unwrap()), ("Crew", 3));
    assert_eq!(call(&env, &alice, Method::POST, "/me/contactLists", Some(json!({"displayName": " "}))).await.status, 400);
    assert_eq!(call(&env, &alice, Method::POST, &format!("/me/contactLists/{id}/members"), Some(json!({"address": "nope"}))).await.status, 400);
    // Another account cannot reach it.
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    assert_eq!(send(&env, Method::GET, &format!("/mail/api/v1/me/contactLists/{id}"), &bob.get(), "").await.status, 404);
    // Delete: gone from the lists, and a contact id is not a list.
    assert_eq!(call(&env, &alice, Method::DELETE, &format!("/me/contactLists/{id}"), None).await.status, 204);
    let all = send(&env, Method::GET, "/mail/api/v1/me/contactLists", &alice.get(), "").await.json();
    assert!(all["value"].as_array().unwrap().is_empty());
    assert_eq!(send(&env, Method::GET, &format!("/mail/api/v1/me/contactLists/{}", c["id"].as_str().unwrap()), &alice.get(), "").await.status, 404);
}

#[tokio::test]
async fn description_is_kept_on_the_list() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let made = call(&env, &alice, Method::POST, "/me/contactLists", Some(json!({"displayName": "Crew", "description": " Weekend plans ", "members": [{"address": "x@y.test"}]}))).await;
    assert_eq!(made.status, 201);
    let l = made.json();
    assert_eq!(l["description"], "Weekend plans");
    let id = l["id"].as_str().unwrap();
    // A rename keeps it; an empty description clears it; a list without one reads "".
    let p = call(&env, &alice, Method::PATCH, &format!("/me/contactLists/{id}"), Some(json!({"displayName": "Crew 2"}))).await.json();
    assert_eq!(p["description"], "Weekend plans");
    let p = call(&env, &alice, Method::PATCH, &format!("/me/contactLists/{id}"), Some(json!({"description": ""}))).await.json();
    assert_eq!(p["description"], "");
    assert_eq!(call(&env, &alice, Method::POST, "/me/contactLists", Some(json!({"displayName": "Big", "description": "x".repeat(5000)}))).await.status, 400);
}
