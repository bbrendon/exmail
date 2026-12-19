//! The People module's contact-folder and directory-side actions: `CreateContactFolder`, `DeleteContactFolder`, `MoveContactFolder`,
//! `GetGroupInfo`, `GetPersonaLinkSuggestions`, `GetOrganizationHierarchyForPersona`, `GetPersonaOrganizationHierarchy`,
//! `GetPersonaModernGroupMembership`, and `GetPersonalNotesForPersona` is in persona.rs next to the other notes actions.
//!
//! exmail has no manager data, no modern groups and no link candidates, so those answer
//! as the lab answers for an entry without such data; recorded in analysis/live/owa-people-tasks-diff.txt.

use ex_http::AppState;
use ex_store::{Account, Error as StoreError};
use serde_json::{Value, json};

use crate::persona::{Out, fault_of};
use crate::service;

pub fn handles(action: &str) -> bool {
    matches!(
        action,
        "CreateContactFolder"
            | "DeleteContactFolder"
            | "MoveContactFolder"
            | "GetGroupInfo"
            | "GetPersonaLinkSuggestions"
            | "GetOrganizationHierarchyForPersona"
            | "GetPersonaOrganizationHierarchy"
            | "GetPersonaModernGroupMembership"
    )
}

fn hdr() -> Value {
    json!({"ServerVersionInfo": service::server_version_info()})
}

fn err(exception: &'static str, message: &str) -> Out {
    Out::Fault(fault_of(exception, message))
}

pub async fn run(state: &AppState, acct: &Account, action: &str, req: &Value) -> Out {
    match action {
        "CreateContactFolder" => create_folder(state, acct, req).await,
        "DeleteContactFolder" => delete_folder(state, acct, req).await,
        "MoveContactFolder" => move_folder(state, acct, req).await,
        "GetPersonaLinkSuggestions" => Out::Json(json!({"Matches": []})),
        "GetGroupInfo" => get_group_info(state, acct, req).await,
        "GetOrganizationHierarchyForPersona" => {
            let r = req
                .get("getOrganizationHierarchyForPersonaRequest")
                .filter(|r| r.is_object());
            hierarchy(
                state,
                r.and_then(|r| r.get("GalObjectGuid"))
                    .and_then(Value::as_str),
                r.and_then(|r| r.pointer("/EmailAddress/EmailAddress"))
                    .and_then(Value::as_str),
            )
            .await
        }
        "GetPersonaOrganizationHierarchy" => {
            hierarchy(
                state,
                req.get("galObjectGuid").and_then(Value::as_str),
                None,
            )
            .await
        }
        "GetPersonaModernGroupMembership" => modern_groups(state, req).await,
        _ => Out::Json(json!({})),
    }
}

/// The folder a `FolderId` of the request names.
async fn folder_of(
    state: &AppState,
    acct: &Account,
    v: Option<&Value>,
) -> Option<ex_store::Folder> {
    let v = v?;
    let v = v.get("BaseFolderId").unwrap_or(v);
    let id = v.get("Id").and_then(Value::as_str)?;
    let ids = ex_ews::EwsIds::new(acct);
    if v.get("__type")
        .and_then(Value::as_str)
        .is_some_and(|t| t.starts_with("DistinguishedFolderId"))
    {
        return match id {
            "contacts" => state
                .store
                .folder_by_role(acct.id, ex_store::FolderRole::Contacts)
                .await
                .ok(),
            _ => None,
        };
    }
    state
        .store
        .folder(acct.id, ids.folder_store_id(id)?)
        .await
        .ok()
}

/// `FolderSchema.PeopleHubSortGroupPriority` / `...Version`: named properties of the folder (`PS_Common`, by name, PtypInteger32).
fn priority_key(name: &str) -> ex_store::NamedPropKey {
    ex_store::NamedPropKey::Name { guid: uuid::Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046), name: name.to_owned() }
}

const PT_LONG: u32 = 0x0003;
/// `PeopleFilterGroupPriorityManager.SetSortGroupPriorityOnFolder` writes version 2 with the priority.
const PRIORITY_VERSION: i32 = 2;

/// The stored sort group priority of a folder: `Some` when it has version 2 and a priority of 0 or more.
pub(crate) async fn stored_priority(state: &AppState, acct: &Account, folder_id: i64) -> Option<i32> {
    let ids = state.store.named_property_ids(acct.id, &[priority_key("PeopleHubSortGroupPriority"), priority_key("PeopleHubSortGroupPriorityVersion")], false).await.ok()?;
    let (prio, version) = (ids.first().copied().flatten()?, ids.get(1).copied().flatten()?);
    let props = state.store.folder_overlay(acct.id, folder_id).await.ok()?;
    let get = |id: u16| props.iter().find(|p| p.tag == (u32::from(id) << 16 | PT_LONG)).and_then(|p| p.value.get(..4)).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    (get(version)? == PRIORITY_VERSION).then(|| get(prio)).flatten().filter(|p| *p >= 0)
}

/// `SetSortGroupPriorityOnFolder`: the priority and version 2 on the folder.
pub(crate) async fn store_priority(state: &AppState, acct: &Account, folder_id: i64, priority: i32) -> bool {
    let Ok(ids) = state.store.named_property_ids(acct.id, &[priority_key("PeopleHubSortGroupPriority"), priority_key("PeopleHubSortGroupPriorityVersion")], true).await else { return false };
    let (Some(Some(prio)), Some(Some(version))) = (ids.first().copied(), ids.get(1).copied()) else { return false };
    let blob = |id: u16, v: i32| ex_store::PropBlob { tag: u32::from(id) << 16 | PT_LONG, value: v.to_le_bytes().to_vec() };
    state.store.set_folder_overlay(acct.id, folder_id, &[blob(prio, priority), blob(version, PRIORITY_VERSION)], &[]).await.is_ok()
}

fn folder_json(acct: &Account, f: &ex_store::Folder) -> Value {
    let ids = ex_ews::EwsIds::new(acct);
    json!({"Id": ids.folder(f.id), "ChangeKey": ids.folder_change_key(f.modseq)})
}

async fn create_folder(state: &AppState, acct: &Account, req: &Value) -> Out {
    let Some(parent) = folder_of(state, acct, req.get("parentFolderId")).await else {
        return err(
            "ErrorItemNotFoundException",
            "The specified object was not found in the store., Folder not found.",
        );
    };
    let name = req
        .get("displayName")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let name = name.get(..name.len().min(255)).unwrap_or_default();
    match state
        .store
        .create_folder(acct.id, parent.id, name, "IPF.Contact")
        .await
    {
        Ok(f) => {
            // `SetSortGroupPriorityOnFolder(folder, priority)` before the first save.
            store_priority(state, acct, f.id, req.get("priority").and_then(Value::as_i64).unwrap_or(0) as i32).await;
            Out::Json(json!({"FolderId": folder_json(acct, &f), "ResponseCode": "NoError"}))
        }
        Err(StoreError::Conflict(_)) => {
            Out::Json(json!({"FolderId": null, "ResponseCode": "ErrorFolderExists"}))
        }
        Err(_) => Out::Json(json!({"FolderId": null, "ResponseCode": "ErrorFolderExists"})),
    }
}

// A bare boolean, true when the folder was moved to Deleted Items.
async fn delete_folder(state: &AppState, acct: &Account, req: &Value) -> Out {
    let Some(f) = folder_of(state, acct, req.get("folderId")).await else {
        return Out::Json(json!(false));
    };
    Out::Json(json!(
        state.store.delete_folder(acct.id, f.id).await.is_ok()
    ))
}

// Sets the sort-group priority on the folder; ObjectNotFound -> ResponseCode ErrorItemNotFound.
async fn move_folder(state: &AppState, acct: &Account, req: &Value) -> Out {
    match folder_of(state, acct, req.get("folderId")).await {
        Some(f) => {
            store_priority(state, acct, f.id, req.get("priority").and_then(Value::as_i64).unwrap_or(0) as i32).await;
            Out::Json(json!({"FolderId": folder_json(acct, &f), "ResponseCode": "NoError"}))
        }
        None => Out::Json(json!({"FolderId": null, "ResponseCode": "ErrorItemNotFound"})),
    }
}

// A recipient that is not a distribution list answers the empty
// GetGroupResponse; exmail has no personal-DL personas here, so a PDL item id answers the same.
async fn get_group_info(_state: &AppState, _acct: &Account, req: &Value) -> Out {
    let r = req.get("getGroupInfoRequest").filter(|r| r.is_object());
    let Some(r) = r else {
        return err(
            "OwaSerializationException",
            "Cannot deserialize object of type GetGroupInfoRequestWrapper",
        );
    };
    let has = |k: &str| r.get(k).is_some_and(|v| !v.is_null());
    let email = r
        .pointer("/EmailAddress/EmailAddress")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let ad = r
        .get("AdObjectId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !has("ItemId") && email.is_empty() && ad.is_empty() {
        return err(
            "ArgumentException",
            "Must specify itemId, adObjectId or legacyExchangeDN",
        );
    }
    if !has("Paging") {
        return err(
            "ArgumentNullException",
            "Value cannot be null.\r\nParameter name: paging",
        );
    }
    Out::Json(
        json!({"Description": null, "Members": null, "MembersCount": 0, "Notes": null, "Owners": null, "PersonaId": null}),
    )
}

// No recipient / not an organization person: a null body; a person without a
// manager and without direct reports: all four members null. exmail keeps no manager data.
async fn hierarchy(state: &AppState, guid: Option<&str>, email: Option<&str>) -> Out {
    let found = match email.filter(|e| !e.is_empty()) {
        Some(e) if guid.is_none_or(|g| uuid::Uuid::parse_str(g).is_err()) => state
            .store
            .account_by_address(e)
            .await
            .ok()
            .flatten()
            .is_some(),
        _ => false,
    };
    if found {
        Out::Json(
            json!({"DirectReports": null, "ManagementChain": null, "Manager": null, "Peers": null}),
        )
    } else {
        Out::Json(Value::Null)
    }
}

// An empty / invalid SmtpAddress or a missing PagingOptions is
// ErrorInvalidRequest; an unknown address answers Groups null; a known one with no group mailboxes answers [].
async fn modern_groups(state: &AppState, req: &Value) -> Out {
    // GetPersonaModernGroupMembershipRequestWrapper {request: JsonRequest {Header, Body}}.
    let r = req.get("request").filter(|r| r.is_object()).unwrap_or(req);
    let b = r.get("Body").filter(|b| b.is_object()).unwrap_or(r);
    let smtp = b
        .get("SmtpAddress")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let valid = smtp.len() < 320
        && smtp.split_once('@').is_some_and(|(l, d)| {
            !l.is_empty() && d.contains('.') && !smtp.contains(char::is_whitespace)
        });
    if !valid || b.get("PagingOptions").is_none_or(Value::is_null) {
        return Out::Json(
            json!({"Header": hdr(), "Body": {"ErrorCode": 500, "ExceptionName": "ErrorInvalidRequestException", "FaultMessage": "The request is invalid.", "IsTransient": false, "ResponseCode": "ErrorInvalidRequest"}}),
        );
    }
    let known = state
        .store
        .account_by_address(smtp)
        .await
        .ok()
        .flatten()
        .is_some();
    Out::Json(
        json!({"Header": hdr(), "Body": {"Groups": if known { json!([]) } else { Value::Null }}}),
    )
}
