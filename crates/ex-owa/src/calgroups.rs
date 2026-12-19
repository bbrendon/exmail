//! The calendar group and calendar folder commands of OWA's `service.svc` (`Microsoft.Exchange.Services.Wcf`):
//! `CreateCalendarGroup`, `RenameCalendarGroup`, `DeleteCalendarGroup`, `CreateCalendar`, `RenameCalendar`, `DeleteCalendar`,
//! `SetCalendarColor`, `SetCalendarHexColor`, `MoveCalendar` and `SetCalendarGroupOrder` (the task folder commands are in
//! [`crate::taskgroups`]). Exchange runs the calendar ones as entity commands over the calendar group and
//! group entry navigation nodes (`Entities.Calendaring.EntitySets.Calendars`, `CalendarGroups`); the nodes are stored by
//! [`crate::navnodes`]. Every answer is HTTP 200 with `WasSuccessful` and an `ErrorCode` (the `CalendarActionError` /
//! `TaskFolderActionError` number).

use crate::{
    Req,
    actions::Answer,
    navnodes::{MY_CALENDARS, MY_CALENDARS_NAME, Node, Nodes, OTHER_CALENDARS, OTHER_CALENDARS_NAME, PEOPLES_CALENDARS, ordinal_between},
};
use ex_ews::EwsIds;
use ex_http::AppState;
use ex_store::{Account, Folder, FolderRole};
use serde_json::{Value, json};
use std::sync::OnceLock;
use uuid::Uuid;

// `CalendarActionError`.
const C_INVALID_GROUP_NAME: i32 = 1;
const C_CANNOT_CREATE_GROUP: i32 = 2;
const C_INVALID_GROUP_ID: i32 = 3;
const C_CANNOT_SAVE_GROUP: i32 = 4;
const C_UNABLE_TO_FIND_GROUP_WITH_ID: i32 = 23;
const C_INVALID_GROUP_TYPE_FOR_DELETION: i32 = 5;
const C_GROUP_HAS_CHILDREN: i32 = 6;
const C_UNABLE_TO_CHANGE_COLOR: i32 = 8;
const C_INVALID_CALENDAR_NAME: i32 = 9;
const C_UNABLE_TO_CREATE_CALENDAR_FOLDER: i32 = 10;
const C_UNABLE_TO_RENAME_CALENDAR: i32 = 11;
const C_UNABLE_TO_RENAME_GROUP: i32 = 12;
const C_UNABLE_TO_DELETE_GROUP: i32 = 13;
const C_CALENDAR_ALREADY_EXISTS: i32 = 14;
const C_INVALID_ITEM_ID: i32 = 16;
const C_FOLDER_IS_DEFAULT_CALENDAR: i32 = 17;
const C_CANNOT_DELETE_CALENDAR: i32 = 20;
const C_INVALID_NODE_ORDER: i32 = 21;
const C_UNABLE_TO_UPDATE_NODE: i32 = 22;
const C_INVALID_EMAIL: i32 = 36;
const C_UNRESOLVED_EMAIL: i32 = 37;
const C_UNABLE_TO_CHANGE_HEX_COLOR: i32 = 40;
/// One request at a time provisions and changes a mailbox's calendar nodes (the default groups must not be created twice).
pub(crate) fn lock() -> &'static tokio::sync::Mutex<()> {
    static L: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    L.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// What `GetCalendarFolders` lists: the groups in order, each with its entries in order.
pub struct Group {
    pub node: Node,
    pub entries: Vec<Node>,
}

/// The type number of `CalendarGroupType` of a group class id.
pub fn group_type(id: Uuid) -> i32 {
    match id {
        MY_CALENDARS => 0,
        OTHER_CALENDARS => 1,
        PEOPLES_CALENDARS => 2,
        _ => 3,
    }
}

/// The calendar folders a mailbox has: calendar and birthday calendar folders, not deleted and not below Deleted Items.
async fn calendar_folders(state: &AppState, acct: &Account) -> Vec<Folder> {
    let all = state.store.folders_all(acct.id).await.unwrap_or_default();
    let deleted = all.iter().find(|f| f.role() == Some(FolderRole::DeletedItems)).map(|f| f.id);
    let below_deleted = |f: &Folder| {
        let mut p = f.parent_id;
        for _ in 0..64 {
            match p {
                Some(id) if Some(id) == deleted => return true,
                Some(id) => p = all.iter().find(|x| x.id == id).and_then(|x| x.parent_id),
                None => return false,
            }
        }
        true
    };
    all.iter()
        .filter(|f| {
            !f.deleted && !f.hidden && f.special.is_none() && (f.folder_class == "IPF.Appointment" || f.folder_class == "IPF.Appointment.Birthday") && !below_deleted(f)
        })
        .cloned()
        .collect()
}

fn last_ordinal<'a>(nodes: impl Iterator<Item = &'a Node>) -> Option<Vec<u8>> {
    nodes.map(Node::ordinal).max()
}

/// `CalendarGroup.Bind` / `GetCalendarGroupsAndFolders`: makes sure the default groups exist (My Calendars with the default
/// calendar's entry, Other Calendars) and that every calendar folder has an entry (a folder without one is added to My
/// Calendars), then returns the groups and their entries.
pub async fn provision(state: &AppState, acct: &Account) -> Option<Vec<Group>> {
    let _g = lock().lock().await;
    provision_locked(state, acct).await
}

async fn provision_locked(state: &AppState, acct: &Account) -> Option<Vec<Group>> {
    let nodes = Nodes::open(state, acct).await?;
    let mut list = nodes.calendar_nodes().await;
    let mut changed = false;
    let has_group = |list: &[Node], id: Uuid| list.iter().any(|n| n.is_group() && n.group_class_id() == Some(id));
    if !has_group(&list, MY_CALENDARS) {
        let after = last_ordinal(list.iter().filter(|n| n.is_group()));
        nodes.create_group(MY_CALENDARS_NAME, MY_CALENDARS, after.as_deref()).await?;
        changed = true;
        list = nodes.calendar_nodes().await;
    }
    if !has_group(&list, OTHER_CALENDARS) {
        let after = last_ordinal(list.iter().filter(|n| n.is_group()));
        nodes.create_group(OTHER_CALENDARS_NAME, OTHER_CALENDARS, after.as_deref()).await?;
        changed = true;
        list = nodes.calendar_nodes().await;
    }
    let default = state.store.folder_by_role(acct.id, FolderRole::Calendar).await.ok().map(|f| f.id);
    let mut folders = calendar_folders(state, acct).await;
    // The default calendar's entry comes first.
    folders.sort_by_key(|f| Some(f.id) != default);
    for f in folders {
        if list.iter().any(|n| n.is_entry() && n.folder_row() == Some(f.id)) {
            continue;
        }
        let after = last_ordinal(list.iter().filter(|n| n.is_entry() && n.parent_group() == Some(MY_CALENDARS)));
        nodes.create_entry(&f.display_name, f.id, MY_CALENDARS, MY_CALENDARS_NAME, after.as_deref()).await?;
        changed = true;
        list = nodes.calendar_nodes().await;
    }
    let _ = changed;
    let mut groups: Vec<Group> = list.iter().filter(|n| n.is_group()).map(|n| Group { node: n.clone(), entries: Vec::new() }).collect();
    groups.sort_by_key(|g| g.node.ordinal());
    for e in list.into_iter().filter(Node::is_entry) {
        if let Some(g) = groups.iter_mut().find(|g| g.node.group_class_id() == e.parent_group()) {
            g.entries.push(e);
        }
    }
    Some(groups)
}

// ---- the answers

pub(crate) fn item_id_json(ids: &EwsIds, n: &Node) -> Value {
    json!({"Id": ids.item(n.item), "ChangeKey": ids.item_change_key(n.modseq)})
}

pub(crate) fn folder_id_json(ids: &EwsIds, f: &Folder) -> Value {
    json!({"Id": ids.folder(f.id), "ChangeKey": ids.folder_change_key(f.modseq)})
}

/// A `CalendarActionResponse`: the members of the response class the command answers with (null on failure).
pub(crate) fn answer(ok: bool, error: i32, extra: Vec<(&str, Value)>) -> Answer {
    let mut m = serde_json::Map::new();
    m.insert("WasSuccessful".into(), json!(ok));
    m.insert("ErrorCode".into(), json!(error));
    for (k, v) in extra {
        m.insert(k.into(), v);
    }
    Answer::Json(Value::Object(m))
}

const GROUP_MEMBERS: [&str; 2] = ["NewGroupClassId", "NewGroupItemId"];
const FOLDER_MEMBERS: [&str; 2] = ["NewCalendarEntryId", "NewFolderId"];
const ENTRY_MEMBERS: [&str; 1] = ["NewCalendarEntryId"];

pub(crate) fn error(members: &[&'static str], code: i32) -> Answer {
    answer(false, code, members.iter().map(|m| (*m, Value::Null)).collect())
}

/// `ItemId` of a request: `Id` and `ChangeKey` both given.
pub(crate) fn item_ref(v: &Value) -> Option<&str> {
    let id = v["Id"].as_str().filter(|s| !s.is_empty())?;
    v["ChangeKey"].as_str().filter(|s| !s.is_empty())?;
    Some(id)
}

pub(crate) fn smtp_valid(a: &str) -> bool {
    a.split_once('@').is_some_and(|(l, d)| !l.is_empty() && d.contains('.') && !d.starts_with('.') && !d.ends_with('.') && !a.contains(char::is_whitespace))
}

pub async fn run(r: &Req, acct: &Account, action: &str, req: &Value) -> Answer {
    let _g = lock().lock().await;
    let st = &r.state;
    match action {
        "CreateCalendarGroup" => create_group(st, acct, req["newGroupName"].as_str()).await,
        "RenameCalendarGroup" => rename_group(st, acct, &req["groupId"], req["newGroupName"].as_str()).await,
        "DeleteCalendarGroup" => delete_group(st, acct, req["groupId"].as_str()).await,
        "CreateCalendar" => create_calendar(st, acct, req).await,
        "RenameCalendar" => rename_calendar(st, acct, &req["itemId"], req["newCalendarName"].as_str()).await,
        "DeleteCalendar" => delete_calendar(st, acct, &req["itemId"]).await,
        "SetCalendarColor" => set_color(st, acct, &req["itemId"], req["calendarColor"].as_i64(), false).await,
        "SetCalendarHexColor" => set_color(st, acct, &req["itemId"], req["hexColor"].as_i64(), true).await,
        "MoveCalendar" => move_calendar(st, acct, req).await,
        "SetCalendarGroupOrder" => set_group_order(st, acct, req["groupToPosition"].as_str(), req["beforeGroup"].as_str()).await,
        _ => Answer::Fault("NotImplementedException", "The method or operation is not implemented."),
    }
}

// ---- calendar groups

/// `CreateCalendarGroupCommand`: the name is trimmed; an empty name is `InvalidGroupName`. The group goes after the last one.
async fn create_group(st: &AppState, acct: &Account, name: Option<&str>) -> Answer {
    let name = name.map(str::trim).unwrap_or_default();
    if name.is_empty() {
        return error(&GROUP_MEMBERS, C_INVALID_GROUP_NAME);
    }
    let ids = EwsIds::new(acct);
    // `CalendarGroup.OnBeforeSave` makes the default groups first when there are none.
    let Some(groups) = provision_locked(st, acct).await else { return error(&GROUP_MEMBERS, C_CANNOT_CREATE_GROUP) };
    let Some(nodes) = Nodes::open(st, acct).await else { return error(&GROUP_MEMBERS, C_CANNOT_CREATE_GROUP) };
    let after = last_ordinal(groups.iter().map(|g| &g.node));
    let class_id = Uuid::new_v4();
    match nodes.create_group(name, class_id, after.as_deref()).await {
        Some(n) => answer(true, 0, vec![("NewGroupClassId", json!(class_id.to_string())), ("NewGroupItemId", item_id_json(&ids, &n))]),
        None => error(&GROUP_MEMBERS, C_CANNOT_CREATE_GROUP),
    }
}

/// `RenameCalendarGroupCommand`.
async fn rename_group(st: &AppState, acct: &Account, id: &Value, name: Option<&str>) -> Answer {
    let ids = EwsIds::new(acct);
    let Some(raw) = item_ref(id) else { return error(&GROUP_MEMBERS, C_INVALID_ITEM_ID) };
    let name = name.map(str::trim).unwrap_or_default();
    if name.is_empty() {
        return error(&GROUP_MEMBERS, C_INVALID_GROUP_NAME);
    }
    let Some(nodes) = Nodes::open(st, acct).await else { return error(&GROUP_MEMBERS, C_UNABLE_TO_RENAME_GROUP) };
    let Some(node) = group_by_id(&nodes, &ids, raw).await else { return error(&GROUP_MEMBERS, C_UNABLE_TO_RENAME_GROUP) };
    match nodes.update(node.item, Some(name), &[]).await {
        Some(n) => answer(true, 0, vec![("NewGroupClassId", json!(n.group_class_id().unwrap_or_default().to_string())), ("NewGroupItemId", item_id_json(&ids, &n))]),
        None => error(&GROUP_MEMBERS, C_UNABLE_TO_RENAME_GROUP),
    }
}

async fn group_by_id(nodes: &Nodes<'_>, ids: &EwsIds, raw: &str) -> Option<Node> {
    nodes.by_item(ids.item_store_id(raw)?).await.filter(Node::is_group)
}

/// `DeleteCalendarGroupCommand`: the id is an item id or (older clients) a group class id; My and Other Calendars cannot be
/// deleted, a group with calendars cannot be deleted; a group that does not exist is deleted already.
async fn delete_group(st: &AppState, acct: &Account, id: Option<&str>) -> Answer {
    let Some(id) = id.filter(|s| !s.is_empty()) else { return answer(false, C_INVALID_ITEM_ID, vec![]) };
    let ids = EwsIds::new(acct);
    let Some(nodes) = Nodes::open(st, acct).await else { return answer(false, C_UNABLE_TO_DELETE_GROUP, vec![]) };
    let list = nodes.calendar_nodes().await;
    let found = match Uuid::parse_str(id) {
        Ok(g) => list.iter().find(|n| n.is_group() && n.group_class_id() == Some(g)).cloned(),
        Err(_) => group_by_id(&nodes, &ids, id).await,
    };
    let Some(group) = found else { return answer(true, 0, vec![]) };
    let class_id = group.group_class_id().unwrap_or_default();
    if matches!(group_type(class_id), 0 | 1) {
        return answer(false, C_INVALID_GROUP_TYPE_FOR_DELETION, vec![]);
    }
    let children: Vec<&Node> = list.iter().filter(|n| n.is_entry() && n.parent_group() == Some(class_id)).collect();
    if children.iter().any(|n| n.folder_row().is_some()) {
        return answer(false, C_GROUP_HAS_CHILDREN, vec![]);
    }
    for c in children {
        nodes.delete(c.item).await;
    }
    if nodes.delete(group.item).await { answer(true, 0, vec![]) } else { answer(false, C_UNABLE_TO_DELETE_GROUP, vec![]) }
}

/// `SetCalendarGroupOrder`: moves the group right after `beforeGroup` (to the front when there is none): the new ordinal is one
/// between that group's and the next group's (the first other group when `beforeGroup` is absent).
async fn set_group_order(st: &AppState, acct: &Account, to_position: Option<&str>, before: Option<&str>) -> Answer {
    let plain = |code: i32| answer(false, code, vec![]);
    let target = to_position.and_then(|g| Uuid::parse_str(g).ok());
    let before_id = before.map(|g| Uuid::parse_str(g).ok());
    let (Some(target), true) = (target, before_id != Some(None)) else { return plain(C_INVALID_GROUP_ID) };
    let Some(nodes) = Nodes::open(st, acct).await else { return plain(C_UNABLE_TO_FIND_GROUP_WITH_ID) };
    let mut groups: Vec<Node> = nodes.calendar_nodes().await.into_iter().filter(Node::is_group).collect();
    groups.sort_by_key(Node::ordinal);
    let mut flag = before.is_none();
    let (mut found, mut before_ord, mut after_ord): (Option<&Node>, Option<Vec<u8>>, Option<Vec<u8>>) = (None, None, None);
    for g in &groups {
        if found.is_some() && after_ord.is_some() {
            break;
        }
        let Some(class_id) = g.group_class_id() else { continue };
        if class_id == target {
            found = Some(g);
        } else if before_id.flatten() == Some(class_id) {
            before_ord = Some(g.ordinal());
            flag = true;
        } else if flag {
            after_ord = Some(g.ordinal());
            flag = false;
        }
    }
    let Some(found) = found else { return plain(C_UNABLE_TO_FIND_GROUP_WITH_ID) };
    let Some(ordinal) = ordinal_between(before_ord.as_deref(), after_ord.as_deref()) else { return plain(C_CANNOT_SAVE_GROUP) };
    match nodes.set_ordinal(found.item, crate::navnodes::SECTION_CALENDAR, None, ordinal).await {
        Some(_) => answer(true, 0, vec![]),
        None => plain(C_CANNOT_SAVE_GROUP),
    }
}

// ---- calendars

/// `CreateCalendar` + `Calendars.CreateCalendar`: a calendar folder below the Calendar folder and its entry at the end of the group.
async fn create_calendar(st: &AppState, acct: &Account, req: &Value) -> Answer {
    let name = req["newCalendarName"].as_str().map(str::trim).unwrap_or_default();
    if name.is_empty() {
        return error(&FOLDER_MEMBERS, C_INVALID_CALENDAR_NAME);
    }
    let Some(group) = req["parentGroupGuid"].as_str().and_then(|g| Uuid::parse_str(g).ok()) else { return error(&FOLDER_MEMBERS, C_INVALID_GROUP_ID) };
    let email = req["emailAddress"].as_str().map(str::trim).filter(|_| !req["emailAddress"].is_null());
    if let Some(e) = email {
        if !smtp_valid(e) {
            return error(&FOLDER_MEMBERS, C_INVALID_EMAIL);
        }
        // A calendar of another user is a shared calendar entry (`LegacyExchangeDN` of the user); sharing is not ported.
        let own = acct.primary_address.eq_ignore_ascii_case(e);
        if !own {
            let known = st.store.account_by_address(&e.to_ascii_lowercase()).await.ok().flatten().is_some();
            return error(&FOLDER_MEMBERS, if known { C_UNABLE_TO_CREATE_CALENDAR_FOLDER } else { C_UNRESOLVED_EMAIL });
        }
    }
    let ids = EwsIds::new(acct);
    let Some(groups) = provision_locked(st, acct).await else { return error(&FOLDER_MEMBERS, C_UNABLE_TO_CREATE_CALENDAR_FOLDER) };
    let Some(g) = groups.iter().find(|g| g.node.group_class_id() == Some(group)) else { return error(&FOLDER_MEMBERS, C_UNABLE_TO_CREATE_CALENDAR_FOLDER) };
    let Ok(parent) = st.store.folder_by_role(acct.id, FolderRole::Calendar).await else { return error(&FOLDER_MEMBERS, C_UNABLE_TO_CREATE_CALENDAR_FOLDER) };
    let folder = match st.store.create_folder(acct.id, parent.id, name, "IPF.Appointment").await {
        Ok(f) => f,
        Err(ex_store::Error::Conflict(_)) => return error(&FOLDER_MEMBERS, C_CALENDAR_ALREADY_EXISTS),
        Err(_) => return error(&FOLDER_MEMBERS, C_UNABLE_TO_CREATE_CALENDAR_FOLDER),
    };
    let Some(nodes) = Nodes::open(st, acct).await else { return error(&FOLDER_MEMBERS, C_UNABLE_TO_CREATE_CALENDAR_FOLDER) };
    let after = last_ordinal(g.entries.iter());
    let group_name = g.node.subject.clone();
    match nodes.create_entry(name, folder.id, group, &group_name, after.as_deref()).await {
        Some(n) => answer(true, 0, vec![("NewCalendarEntryId", item_id_json(&ids, &n)), ("NewFolderId", folder_id_json(&ids, &folder))]),
        None => {
            // `CreateCalendar.OnExecute`: the folder is removed again when its entry cannot be saved.
            let _ = st.store.delete_folder(acct.id, folder.id).await;
            error(&FOLDER_MEMBERS, C_UNABLE_TO_CREATE_CALENDAR_FOLDER)
        }
    }
}

/// The entry node a request's `ItemId` names.
async fn entry_by_id(nodes: &Nodes<'_>, ids: &EwsIds, raw: &str) -> Option<Node> {
    nodes.by_item(ids.item_store_id(raw)?).await.filter(Node::is_entry)
}

/// `RenameCalendarCommand`: renames the folder and the entry; the default calendar cannot be renamed.
async fn rename_calendar(st: &AppState, acct: &Account, id: &Value, name: Option<&str>) -> Answer {
    let ids = EwsIds::new(acct);
    let Some(raw) = item_ref(id) else { return error(&FOLDER_MEMBERS, C_INVALID_ITEM_ID) };
    let name = name.map(str::trim).unwrap_or_default();
    if name.is_empty() {
        return error(&FOLDER_MEMBERS, C_INVALID_CALENDAR_NAME);
    }
    let fail = || error(&FOLDER_MEMBERS, C_UNABLE_TO_RENAME_CALENDAR);
    let Some(nodes) = Nodes::open(st, acct).await else { return fail() };
    let Some(entry) = entry_by_id(&nodes, &ids, raw).await else { return fail() };
    let mut folder = None;
    if let Some(row) = entry.folder_row() {
        let Ok(f) = st.store.folder(acct.id, row).await else { return fail() };
        if f.role() == Some(FolderRole::Calendar) {
            return error(&FOLDER_MEMBERS, C_FOLDER_IS_DEFAULT_CALENDAR);
        }
        if f.display_name != name {
            match st.store.update_folder(acct.id, row, Some(name), None).await {
                Ok(f) => folder = Some(f),
                Err(ex_store::Error::Conflict(_)) => return error(&FOLDER_MEMBERS, C_CALENDAR_ALREADY_EXISTS),
                Err(_) => return fail(),
            }
        } else {
            folder = Some(f);
        }
    }
    let Some(n) = nodes.update(entry.item, Some(name), &[]).await else { return fail() };
    answer(true, 0, vec![("NewCalendarEntryId", item_id_json(&ids, &n)), ("NewFolderId", folder.as_ref().map_or(Value::Null, |f| folder_id_json(&ids, f)))])
}

/// Moves a folder to Deleted Items (`DeleteItemFlags.MoveToDeletedItems`); a name already taken there gets a number.
pub(crate) async fn move_to_deleted_items(st: &AppState, acct: &Account, f: &Folder) -> bool {
    let Ok(deleted) = st.store.folder_by_role(acct.id, FolderRole::DeletedItems).await else { return false };
    if st.store.update_folder(acct.id, f.id, None, Some(deleted.id)).await.is_ok() {
        return true;
    }
    for n in 2..100 {
        let name = format!("{} ({n})", f.display_name);
        if st.store.update_folder(acct.id, f.id, Some(&name), Some(deleted.id)).await.is_ok() {
            return true;
        }
    }
    false
}

/// `DeleteCalendarCommand`: the calendar folder goes to Deleted Items, its entry is deleted for good; the default calendar stays.
async fn delete_calendar(st: &AppState, acct: &Account, id: &Value) -> Answer {
    let ids = EwsIds::new(acct);
    let Some(raw) = item_ref(id) else { return answer(false, C_INVALID_ITEM_ID, vec![]) };
    let fail = || answer(false, C_CANNOT_DELETE_CALENDAR, vec![]);
    let Some(nodes) = Nodes::open(st, acct).await else { return fail() };
    let Some(entry) = entry_by_id(&nodes, &ids, raw).await else { return fail() };
    if let Some(row) = entry.folder_row() {
        let Ok(f) = st.store.folder(acct.id, row).await else { return fail() };
        if f.role().is_some() || f.special.is_some() {
            return answer(false, C_FOLDER_IS_DEFAULT_CALENDAR, vec![]);
        }
        if !move_to_deleted_items(st, acct, &f).await {
            return fail();
        }
    }
    // The entry is hard deleted; failing to do so after the folder moved is only logged by Exchange.
    nodes.delete(entry.item).await;
    answer(true, 0, vec![])
}

/// `SetCalendarColorCommand` / `SetCalendarHexColorCommand`: the legacy colour (-1 to 8) or the ARGB value of the entry.
async fn set_color(st: &AppState, acct: &Account, id: &Value, value: Option<i64>, hex: bool) -> Answer {
    let ids = EwsIds::new(acct);
    let default_error = if hex { C_UNABLE_TO_CHANGE_HEX_COLOR } else { C_UNABLE_TO_CHANGE_COLOR };
    let Some(raw) = item_ref(id) else { return error(&ENTRY_MEMBERS, C_INVALID_ITEM_ID) };
    let fail = || error(&ENTRY_MEMBERS, default_error);
    let Some(value) = value else { return fail() };
    let Some(nodes) = Nodes::open(st, acct).await else { return fail() };
    let Some(entry) = entry_by_id(&nodes, &ids, raw).await else { return fail() };
    let updated = if hex {
        let Ok(v) = i32::try_from(value) else { return fail() };
        nodes.set_argb_color(entry.item, v).await
    } else {
        // `CalendarColor`: Auto (-1) and the nine colours.
        if !(-1..=8).contains(&value) {
            return fail();
        }
        nodes.set_color(entry.item, value as i32).await
    };
    match updated {
        Some(n) => answer(true, 0, vec![("NewCalendarEntryId", item_id_json(&ids, &n))]),
        None => fail(),
    }
}

/// `MoveCalendar`: the entry of `calendarToMove` goes into the group, right after the entry of `calendarBefore` (to the front when
/// there is none).
async fn move_calendar(st: &AppState, acct: &Account, req: &Value) -> Answer {
    let ids = EwsIds::new(acct);
    let plain = |code: i32| answer(false, code, vec![]);
    let folder_of = |v: &Value| item_ref(v).and_then(|id| ids.folder_store_id(id));
    let (move_ref, before_ref) = (&req["calendarToMove"], &req["calendarBefore"]);
    if item_ref(move_ref).is_none() || (!before_ref.is_null() && item_ref(before_ref).is_none()) {
        return plain(C_INVALID_ITEM_ID);
    }
    let Some(group) = req["parentGroupId"].as_str().and_then(|g| Uuid::parse_str(g).ok()) else { return plain(C_INVALID_GROUP_ID) };
    let (to_move, before) = (folder_of(move_ref), if before_ref.is_null() { None } else { folder_of(before_ref) });
    let Some(nodes) = Nodes::open(st, acct).await else { return plain(C_UNABLE_TO_UPDATE_NODE) };
    let list = nodes.calendar_nodes().await;
    let Some(group_node) = list.iter().find(|n| n.is_group() && n.group_class_id() == Some(group)) else { return plain(C_INVALID_NODE_ORDER) };
    let children: Vec<&Node> = list.iter().filter(|n| n.is_entry() && n.parent_group() == Some(group)).collect();
    // `MoveCalendar.FindCalendarNodeId`: walk the group's entries; the one after `calendarBefore` gives the upper bound.
    let (mut before_ord, mut after_ord): (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
    let mut found: Option<i64> = None;
    let mut flag = before_ref.is_null();
    for c in &children {
        let row = c.folder_row();
        if flag {
            after_ord = Some(c.ordinal());
            flag = false;
        } else if before.is_some() && row == before {
            flag = true;
            before_ord = Some(c.ordinal());
        } else if row.is_some() && row == to_move {
            found = Some(c.item);
        }
    }
    let found = found.or_else(|| list.iter().find(|n| n.is_entry() && n.folder_row().is_some() && n.folder_row() == to_move).map(|n| n.item));
    let Some(found) = found else { return plain(C_INVALID_NODE_ORDER) };
    if !before_ref.is_null() && before_ord.is_none() {
        return plain(C_INVALID_NODE_ORDER);
    }
    let Some(ord) = ordinal_between(before_ord.as_deref(), after_ord.as_deref()) else { return plain(C_UNABLE_TO_UPDATE_NODE) };
    match nodes.move_entry(found, group, &group_node.subject, ord).await {
        Some(_) => answer(true, 0, vec![]),
        None => plain(C_UNABLE_TO_UPDATE_NODE),
    }
}
