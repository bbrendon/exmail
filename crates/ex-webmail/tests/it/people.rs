//! People: display-name fallback and the "Deleted" contact folders (analysis/95-webmail.md §7.17).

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
async fn contacts_without_a_name_show_company_or_address() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let a = call(&env, &alice, Method::POST, "/me/contacts", Some(json!({"companyName": "Contoso"}))).await;
    assert_eq!(a.json()["displayName"], "Contoso");
    let b = call(&env, &alice, Method::POST, "/me/contacts", Some(json!({"emailAddresses": [{"address": "x@y.test"}]}))).await;
    let b = b.json();
    assert_eq!(b["displayName"], "x@y.test");
    // The stored subject stays what EWS would write (empty), only the shown name falls back.
    let list = send(&env, Method::GET, "/mail/api/v1/me/contacts", &alice.get(), "").await.json();
    let names: Vec<&str> = list["value"].as_array().unwrap().iter().map(|c| c["displayName"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["Contoso", "x@y.test"]);
    let none = call(&env, &alice, Method::POST, "/me/contacts", Some(json!({}))).await;
    assert_eq!(none.status, 400);
}

#[tokio::test]
async fn contact_folders_below_deleted_items_are_marked_and_deleted_contacts_listed() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let id = env.store.account_by_address("alice@example.com").await.unwrap().unwrap().id;
    let deleted = env.store.folder_by_role(id, ex_store::FolderRole::DeletedItems).await.unwrap();
    env.store.create_folder(id, deleted.id, "Hiri Suggested Contacts", "IPF.Contact").await.unwrap();
    let f = send(&env, Method::GET, "/mail/api/v1/me/contactFolders", &alice.get(), "").await.json();
    let rows = f["value"].as_array().unwrap();
    let hiri = rows.iter().find(|r| r["displayName"] == "Hiri Suggested Contacts").unwrap();
    assert_eq!(hiri["inDeletedItems"], true);
    assert_eq!(rows.iter().find(|r| r["wellKnownName"] == "contacts").unwrap()["inDeletedItems"], false);
    // A deleted contact shows under "deleted".
    let c = call(&env, &alice, Method::POST, "/me/contacts", Some(json!({"givenName": "Gone", "surname": "Person"}))).await.json();
    let cid = c["id"].as_str().unwrap();
    assert_eq!(call(&env, &alice, Method::DELETE, &format!("/me/contacts/{cid}"), None).await.status, 204);
    let l = send(&env, Method::GET, "/mail/api/v1/me/contactFolders/deleted/contacts", &alice.get(), "").await.json();
    assert_eq!(l["value"][0]["displayName"], "Gone Person");
}
