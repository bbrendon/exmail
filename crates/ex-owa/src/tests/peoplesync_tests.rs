//! `SyncPeople` (`peoplesync.rs`) through real `service.svc` requests: the paged first sync, the ICS changes after it, the
//! deleted people, the jump header keys and the faults (shapes as the lab answers them).

use super::*;
use base64::Engine as _;
use ex_store::{FolderRole, NewItem};

struct People {
    e: Env,
    cookies: String,
    canary: String,
    acct: ex_store::Account,
    contacts: ex_store::Folder,
}

async fn people() -> People {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let contacts = e.state.store.folder_by_role(acct.id, FolderRole::Contacts).await.unwrap();
    People { e, cookies, canary, acct, contacts }
}

fn person_index(person: &[u8; 16]) -> String {
    let mut b = [0u8; 22];
    b[0] = 1;
    b[6..].copy_from_slice(person);
    base64::engine::general_purpose::STANDARD.encode(b)
}

impl People {
    /// A contact; `person` stores a `PersonId` on it (`ConversationIndex`), as OWA's CreatePersona and linking do.
    async fn contact(&self, folder: i64, given: &str, surname: &str, company: &str, person: Option<[u8; 16]>) -> ex_store::Item {
        let c = ex_pim::Contact { given_name: given.into(), surname: surname.into(), display_name: format!("{given} {surname}"), company_name: company.into(), ..Default::default() };
        let mut props = c.to_props();
        if let Some(p) = person {
            props["ConversationIndex"] = json!(person_index(&p));
        }
        self.e.state.store.create_item(self.acct.id, folder, NewItem { item_class: "IPM.Contact".into(), subject: c.display_name.clone(), props, flags: Default::default(), keywords: vec![] }).await.unwrap()
    }

    fn persona_of_item(&self, id: i64) -> String {
        let ids = ex_ews::EwsIds::new(&self.acct);
        ids.persona(&ids.person_of_item(id))
    }

    fn persona_of(&self, person: &[u8; 16]) -> String {
        ex_ews::EwsIds::new(&self.acct).persona(person)
    }

    async fn call(&self, body: Value) -> Resp {
        let req = json!({"__type": "SyncPeopleJsonRequest:#Exchange", "Header": {"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013"},
            "Body": body});
        service(&self.e, &self.cookies, &self.canary, "SyncPeople", &req).await
    }

    async fn sync(&self, state: &str, max: i64, extra: Value) -> Value {
        let mut b = json!({"__type": "SyncPeopleRequest:#Exchange", "SyncState": state, "MaxChangesReturned": max, "MaxPersonas": 5000});
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            b[k] = v;
        }
        let r = self.call(b).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.json()["Body"].clone()
    }

    /// Syncs from `state` until the server says it has answered everything; (persona ids answered, deleted ids, the last state).
    async fn sync_all(&self, state: &str, max: i64) -> (Vec<String>, Vec<String>, String) {
        let (mut people, mut deleted, mut state) = (Vec::new(), Vec::new(), state.to_owned());
        for _ in 0..50 {
            let b = self.sync(&state, max, json!({})).await;
            assert_eq!(b["ResponseCode"], "NoError", "{b}");
            let p = b["People"].as_array().unwrap();
            let d = b["DeletedPeople"].as_array().unwrap();
            assert!((p.len() + d.len()) as i64 <= max, "{b}");
            people.extend(p.iter().map(|x| x["PersonaId"]["Id"].as_str().unwrap().to_owned()));
            deleted.extend(d.iter().map(|x| x["Id"].as_str().unwrap().to_owned()));
            state = b["SyncState"].as_str().unwrap().to_owned();
            if b["IncludesLastItemInRange"] == true {
                return (people, deleted, state);
            }
        }
        panic!("the sync did not end");
    }
}

#[tokio::test]
async fn sync_people_pages_every_person_then_reports_changes() {
    let p = people().await;
    let store = &p.e.state.store;
    let second = store.create_folder(p.acct.id, p.contacts.id, "Team", "IPF.Contact").await.unwrap();
    let a = p.contact(p.contacts.id, "Anna", "Zeller", "Contoso", None).await;
    let b = p.contact(p.contacts.id, "Bert", "Müller", "", None).await;
    let c = p.contact(second.id, "Carl", "Ohm", "", None).await;
    // Two contacts of one person (a linked persona): one persona.
    let linked = [7u8; 16];
    let d1 = p.contact(p.contacts.id, "Dora", "Linked", "", Some(linked)).await;
    let d2 = p.contact(second.id, "Dora", "Linked", "Fabrikam", Some(linked)).await;
    let list = store
        .create_item(p.acct.id, p.contacts.id, NewItem { item_class: "IPM.DistList".into(), subject: "Seed team".into(), props: json!({}), flags: Default::default(), keywords: vec![] })
        .await
        .unwrap();
    // Not a contact: never a persona.
    store.create_item(p.acct.id, p.contacts.id, NewItem { item_class: "IPM.Note".into(), subject: "note".into(), props: json!({}), flags: Default::default(), keywords: vec![] }).await.unwrap();

    // The first call: no state, jump headers; two persons per call.
    let first = p.sync("", 2, json!({"JumpHeaderValues": ["#", "a", "b", "Müller", "", null]})).await;
    assert_eq!(first["ResponseClass"], "Success");
    assert_eq!(first["SortKeyVersion"], "00060502,00060502");
    assert_eq!(first["JumpHeaderSortKeys"], json!(["071F0101010100", "0E020101010100", "0E090101010100", "0E510E9F0E480E480E210E8A01021301010100", "", null]));
    assert_eq!(first["IncludesLastItemInRange"], false);
    assert_eq!(first["People"].as_array().unwrap().len(), 2);
    assert_eq!(first["DeletedPeople"], json!([]));
    let state = first["SyncState"].as_str().unwrap();
    let f: Vec<&str> = state.split(',').collect();
    assert_eq!((f[0], f[1]), ("SR1", "True"), "{state}");
    assert!(!f[2].is_empty() && f[3].parse::<i32>().is_ok(), "{state}");
    // Every contact folder of the mailbox (the hidden people folders too) with its `StoreObjectId` and ICS state.
    assert_eq!((f.len() - 4) % 2, 0);
    let folder_ids: Vec<Vec<u8>> = f[4..].chunks(2).map(|c| base64::engine::general_purpose::STANDARD.decode(c[0]).unwrap()).collect();
    assert!(folder_ids.len() >= 3, "{state}");
    assert!(folder_ids.iter().all(|b| b.len() == 48 && b[0] == 46 && b[47] == 3), "{state}");
    // No jump headers asked: none answered.
    let next = p.sync(state, 2, json!({})).await;
    assert!(next.get("JumpHeaderSortKeys").is_none(), "{next}");

    // The whole walk: every person once, the list too, nothing deleted.
    let (seen, deleted, state) = p.sync_all("", 2).await;
    let mut want = vec![p.persona_of_item(a.id), p.persona_of_item(b.id), p.persona_of_item(c.id), p.persona_of(&linked), p.persona_of_item(list.id)];
    let mut got = seen.clone();
    want.sort();
    got.sort();
    assert_eq!(got, want);
    assert!(deleted.is_empty());
    assert!(state.starts_with("SR1,False,,"), "{state}");
    let _ = &d2;

    // The persona carries the sync shape: folders, the culture sort keys and the headers.
    let all = p.sync("", 50, json!({})).await;
    let bert = all["People"].as_array().unwrap().iter().find(|x| x["PersonaId"]["Id"] == p.persona_of_item(b.id)).unwrap().clone();
    assert_eq!(bert["DisplayNameFirstLastSortKey"], "0E090E210E8A0E9907020E510E9F0E480E480E210E8A010202020202021301010100");
    assert_eq!(bert["DisplayNameFirstLastHeader"], "b");
    assert_eq!(bert["DisplayNameLastFirstHeader"], "m");
    assert!(bert.get("CompanyNameSortKey").is_none(), "{bert}");
    assert!(bert["FolderIds"].as_array().is_some_and(|f| !f.is_empty()), "{bert}");
    let dora = all["People"].as_array().unwrap().iter().find(|x| x["PersonaId"]["Id"] == p.persona_of(&linked)).unwrap().clone();
    assert_eq!(dora["AttributionsArray"].as_array().unwrap().len(), 2, "{dora}");
    assert_eq!(dora["CompanyNameSortKey"], sortkey_hex("Fabrikam"));
    assert_eq!(all["IncludesLastItemInRange"], true);

    // Nothing changed: nothing answered.
    let quiet = p.sync(&state, 10, json!({})).await;
    assert_eq!((quiet["People"].clone(), quiet["DeletedPeople"].clone(), quiet["IncludesLastItemInRange"].clone()), (json!([]), json!([]), json!(true)));
    let state = quiet["SyncState"].as_str().unwrap().to_owned();

    // Changes: a renamed contact is answered again; a deleted contact (stored PersonId) and a contact moved to Deleted Items are
    // deleted people; the person of a linked contact that still has a contact is answered, not deleted.
    let mut props = a.props.clone();
    props["given_name"] = json!("Anne");
    store.update_props(p.acct.id, a.id, "Anne Zeller", &props).await.unwrap();
    let e_person = [9u8; 16];
    let e = p.contact(p.contacts.id, "Emil", "Gone", "", Some(e_person)).await;
    let (_, _, state) = p.sync_all(&state, 10).await;
    store.delete_item(p.acct.id, e.id).await.unwrap();
    let deleted_items = store.folder_by_role(p.acct.id, FolderRole::DeletedItems).await.unwrap();
    store.move_item(p.acct.id, c.id, deleted_items.id).await.unwrap();
    store.delete_item(p.acct.id, d1.id).await.unwrap();
    let (seen, deleted, _) = p.sync_all(&state, 10).await;
    assert_eq!(seen, vec![p.persona_of(&linked)]);
    let mut want_deleted = vec![p.persona_of(&e_person), p.persona_of_item(c.id)];
    let mut deleted_sorted = deleted.clone();
    want_deleted.sort();
    deleted_sorted.sort();
    assert_eq!(deleted_sorted, want_deleted);

    // The renamed contact came with the first round of changes.
    let (seen_rename, _, _) = p.sync_all(quiet["SyncState"].as_str().unwrap(), 10).await;
    assert!(seen_rename.contains(&p.persona_of_item(a.id)), "{seen_rename:?}");
}

fn sortkey_hex(s: &str) -> String {
    crate::sortkey::sort_key(s)
}

#[tokio::test]
async fn sync_people_restarts_for_a_new_folder_and_needs_a_full_sync_for_a_gone_one() {
    let p = people().await;
    let store = &p.e.state.store;
    let team = store.create_folder(p.acct.id, p.contacts.id, "Team", "IPF.Contact").await.unwrap();
    p.contact(p.contacts.id, "Anna", "Zeller", "", None).await;
    let (_, _, state) = p.sync_all("", 50).await;

    // A new contact folder changes the folder hash: the query sync starts again; the folder's contacts come with it.
    let more = store.create_folder(p.acct.id, p.contacts.id, "More", "IPF.Contact").await.unwrap();
    let x = p.contact(more.id, "Xaver", "New", "", None).await;
    let b = p.sync(&state, 50, json!({})).await;
    let ids: Vec<&str> = b["People"].as_array().unwrap().iter().map(|x| x["PersonaId"]["Id"].as_str().unwrap()).collect();
    assert!(ids.contains(&p.persona_of_item(x.id).as_str()), "{b}");
    let state2 = b["SyncState"].as_str().unwrap().to_owned();
    assert_ne!(state2.split(',').nth(3), state.split(',').nth(3));

    // A folder of the state that is gone: the client must sync from scratch.
    store.delete_folder(p.acct.id, team.id).await.unwrap();
    let b = p.sync(&state2, 50, json!({})).await;
    assert_eq!(b["ResponseCode"], "ErrorFullSyncRequiredException", "{b}");
    assert_eq!(b["MessageText"], "Server-side changes requires a full resync of the client.");
    assert_eq!(b["ResponseClass"], "Error");
    assert_eq!((b["SyncState"].clone(), b["SortKeyVersion"].clone(), b["IncludesLastItemInRange"].clone()), (Value::Null, Value::Null, json!(false)));
    assert!(b.get("People").is_none() && b.get("DeletedPeople").is_none(), "{b}");
}

#[tokio::test]
async fn sync_people_faults_like_the_lab() {
    let p = people().await;
    p.contact(p.contacts.id, "Anna", "Zeller", "", None).await;
    p.contact(p.contacts.id, "Bert", "Ohm", "", None).await;
    let code = |b: &Value| (b["ResponseCode"].as_str().unwrap_or_default().to_owned(), b["MessageText"].as_str().unwrap_or_default().to_owned());

    // `MaxChangesReturned` is required: the request does not deserialize.
    let r = p.call(json!({"SyncState": ""})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(r.json()["Body"]["ExceptionName"], "OwaSerializationException");
    assert_eq!(r.json()["Body"]["FaultMessage"], "Cannot deserialize object of type SyncPeopleJsonRequest");
    let r = p.call(json!({"MaxChangesReturned": "5"})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);

    // A first sync of more contacts than `MaxPersonas`; with a state (even a foreign one) the check is skipped.
    let b = p.sync("", 5, json!({"MaxPersonas": 1})).await;
    assert_eq!(code(&b), ("ErrorTooManyContactsException".into(), "Too many contacts to sync.".into()));
    let b = p.sync("garbage", 5, json!({"MaxPersonas": 1})).await;
    assert_eq!(b["ResponseCode"], "NoError", "{b}");
    assert_eq!(b["People"].as_array().unwrap().len(), 2);

    let b = p.sync("SR1,maybe,,0", 0, json!({})).await;
    assert_eq!(code(&b), ("ErrorInvalidSyncStateData".into(), "Synchronization state data is corrupt or otherwise invalid.".into()));
    let b = p.sync("SR1,True", 0, json!({})).await;
    assert_eq!(code(&b), ("ErrorInternalServerError".into(), "An internal server error occurred. The operation failed., ".into()));
    let b = p.sync("SR1,True,,0,abc", 0, json!({})).await;
    assert_eq!(code(&b).0, "ErrorInvalidSyncStateData");
    let b = p.sync("SR1,True,@@@,0", 0, json!({})).await;
    assert_eq!(code(&b), ("ErrorCorruptData".into(), "Data is corrupt., Invalid Base64 string.".into()));
    let b = p.sync("SR1,True,,0,AAAA,", 0, json!({})).await;
    assert_eq!(code(&b).0, "ErrorCorruptData");
    // A folder this mailbox does not have: a full sync is needed.
    let b = p.sync("SR1,False,,0,LgAAAACNuqEEy6CuR4CCPsjkQjfbAQDYw6asvqsrS7HACX8t0trcAAAAAAEOAAAD,", 0, json!({})).await;
    assert_eq!(code(&b).0, "ErrorFullSyncRequiredException");
    // An ICS state we did not write.
    let (_, _, state) = p.sync_all("", 50).await;
    let mut f: Vec<String> = state.split(',').map(str::to_owned).collect();
    f[5] = "H4sIAAAAAAAA".into();
    let b = p.sync(&f.join(","), 5, json!({})).await;
    assert_eq!(code(&b).0, "ErrorInvalidSyncStateData");

    // `MaxChangesReturned` 0 on a first sync: nothing answered, the walk does not move.
    let b = p.sync("", 0, json!({})).await;
    assert_eq!((b["People"].clone(), b["IncludesLastItemInRange"].clone()), (json!([]), json!(false)));
    assert!(b["SyncState"].as_str().unwrap().starts_with("SR1,True,"), "{b}");
}

#[tokio::test]
async fn sync_people_follows_linking_and_unlinking() {
    let p = people().await;
    let store = &p.e.state.store;
    let a = p.contact(p.contacts.id, "Anna", "Zeller", "", None).await;
    let b = p.contact(p.contacts.id, "Bert", "Ohm", "Link Co", None).await;
    let (pa, pb) = (p.persona_of_item(a.id), p.persona_of_item(b.id));
    let (_, _, state) = p.sync_all("", 50).await;

    // LinkPersonas gives Bert's contact Anna's PersonId: Bert's persona is gone, Anna's is answered again (two contacts).
    let r = service(&p.e, &p.cookies, &p.canary, "LinkPersonas", &json!({"request": {"__type": "LinkPersonasRequest:#Exchange", "PersonaIds": [pa, pb]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let b1 = p.sync(&state, 50, json!({})).await;
    let people: Vec<&Value> = b1["People"].as_array().unwrap().iter().collect();
    assert_eq!(people.len(), 1, "{b1}");
    assert_eq!(people[0]["PersonaId"]["Id"], json!(pa));
    assert_eq!(people[0]["AttributionsArray"].as_array().map(Vec::len), Some(2), "{b1}");
    assert_eq!(b1["DeletedPeople"], json!([{"Id": pb}]));
    let state = b1["SyncState"].as_str().unwrap().to_owned();

    // UnlinkPersona takes Bert's contact out again: Anna's persona is answered with one contact, Bert's with his own id.
    let ids = ex_ews::EwsIds::new(&p.acct);
    let ib = store.item(p.acct.id, b.id).await.unwrap();
    let contact_id = json!({"Id": ids.item_of(&ib), "ChangeKey": ids.item_change_key(ib.modseq)});
    let r = service(&p.e, &p.cookies, &p.canary, "UnlinkPersona", &json!({"personaId": pa, "contactId": contact_id})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let ib = store.item(p.acct.id, b.id).await.unwrap();
    let bert = ids.persona(&crate::persona::person_of_item(&ib, &ids));
    assert_ne!(bert, pa);
    let (seen, deleted, _) = p.sync_all(&state, 50).await;
    let mut seen_sorted = seen.clone();
    seen_sorted.sort();
    let mut want = vec![pa.clone(), bert];
    want.sort();
    assert_eq!(seen_sorted, want);
    assert!(deleted.is_empty(), "{deleted:?}");
}
