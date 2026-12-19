//! The task groups of OWA's Tasks module: `GetTaskFolders`, `CreateTaskFolder`, `RenameTaskFolder` and `DeleteTaskFolder`
//! (`Microsoft.Exchange.Services.Wcf.GetTaskFolders` and friends over `Data.Storage.TaskGroup` / `TaskGroupEntry`).
//!
//! Exchange keeps the groups and their entries as folder-associated messages of Common Views (`IPM.Microsoft.WunderBar.Link`, section
//! Tasks) that Outlook shows in its To-Do bar tree; exmail stores the same messages ([`crate::navnodes`]). A group is a header node
//! with a class id (the default group, "My Tasks", has the "my folders" class id); an entry is a normal folder node of the default
//! store whose entry id names the task folder. The default group holds the To-Do search folder and the Tasks folder, and every task
//! folder without an entry is added to it when the folders are read (`FixGroupAssociations`).

use crate::{
    Req,
    actions::Answer,
    calgroups::{answer, error, folder_id_json, item_id_json, item_ref, lock, move_to_deleted_items},
    navnodes::{MY_CALENDARS as MY_FOLDERS_CLASS_ID, MY_TASKS_NAME, Node, Nodes, SECTION_TASKS},
};
use ex_ews::EwsIds;
use ex_http::AppState;
use ex_store::{Account, Folder, FolderRole};
use serde_json::{Value, json};
use uuid::Uuid;

// `TaskFolderActionError`.
const T_INVALID_GROUP_ID: i32 = 1;
const T_INVALID_NAME: i32 = 4;
const T_UNABLE_TO_CREATE: i32 = 5;
const T_UNABLE_TO_RENAME: i32 = 6;
const T_ALREADY_EXISTS: i32 = 7;
const T_UNABLE_TO_CREATE_NODE: i32 = 8;
const T_INVALID_ITEM_ID: i32 = 9;
const T_IS_DEFAULT: i32 = 10;
const T_CANNOT_RENAME: i32 = 11;
const T_CANNOT_RENAME_NODE: i32 = 12;
const T_CANNOT_DELETE: i32 = 13;

const TASK_MEMBERS: [&str; 2] = ["NewFolderId", "NewTaskFolderEntryId"];
/// `ClientStrings.ToDoSearch`.
const TODO_SEARCH_NAME: &str = "To-Do Search";
/// `ClientStrings.Tasks`.
const TASKS_NAME: &str = "Tasks";

/// One entry of a group: its node and the task folder row it names.
struct Entry {
    node: Node,
    folder: i64,
}

struct Group {
    node: Node,
    class_id: Uuid,
    entries: Vec<Entry>,
}

/// `TaskGroupInfoList`: the groups in order and the nodes that duplicate another one (the older of two for the same group or folder).
struct View {
    groups: Vec<Group>,
    duplicates: Vec<i64>,
}

impl View {
    fn default_group(&self) -> Option<&Group> {
        self.groups.iter().find(|g| g.class_id == MY_FOLDERS_CLASS_ID)
    }

    fn has_entry_for(&self, folder: i64) -> bool {
        self.groups.iter().any(|g| g.entries.iter().any(|e| e.folder == folder))
    }
}

/// `TaskGroup.GetTaskGroupsView`: reads the groups and then the entries, in the order of `TaskGroupViewSortOrder`. A group with
/// no class id, an entry without a parent group that exists, an entry that is not a folder of the default store are ignored; of two
/// nodes for the same group (or the same task folder) the one changed last stays, the other is a duplicate.
fn view_of(nodes: &[Node]) -> View {
    let mut groups: Vec<Group> = Vec::new();
    let mut duplicates = Vec::new();
    for n in nodes.iter().filter(|n| n.is_header_of(SECTION_TASKS)) {
        let Some(class_id) = n.group_class_id().filter(|g| !g.is_nil()) else { continue };
        match groups.iter().position(|g| g.class_id == class_id) {
            Some(i) if groups[i].node.modseq > n.modseq => duplicates.push(n.item),
            Some(i) => {
                duplicates.push(groups.remove(i).node.item);
                groups.push(Group { node: n.clone(), class_id, entries: Vec::new() });
            }
            None => groups.push(Group { node: n.clone(), class_id, entries: Vec::new() }),
        }
    }
    for n in nodes.iter().filter(|n| n.is_normal_of(SECTION_TASKS)) {
        let Some(parent) = n.parent_group().filter(|g| !g.is_nil()) else { continue };
        // `TaskGroupEntry.GetTaskGroupEntryInfoFromRow`: only an entry of the default store that names a folder counts.
        let Some(folder) = n.folder_row().filter(|_| n.flags() & crate::navnodes::FLAG_DEFAULT_STORE != 0) else { continue };
        let Some(gi) = groups.iter().position(|g| g.class_id == parent) else { continue };
        let known = groups.iter().enumerate().find_map(|(g, grp)| grp.entries.iter().position(|e| e.folder == folder).map(|e| (g, e)));
        match known {
            Some((g, e)) if groups[g].entries[e].node.modseq > n.modseq => {
                duplicates.push(n.item);
                continue;
            }
            Some((g, e)) => duplicates.push(groups[g].entries.remove(e).node.item),
            None => {}
        }
        groups[gi].entries.push(Entry { node: n.clone(), folder });
    }
    View { groups, duplicates }
}

fn last_ordinal<'a>(nodes: impl Iterator<Item = &'a Node>) -> Option<Vec<u8>> {
    nodes.map(Node::ordinal).max()
}

fn is_task_class(class: &str) -> bool {
    class == "IPF.Task" || class.starts_with("IPF.Task.")
}

/// Is this the To-Do search folder (`DefaultFolderType.ToDoSearch`)?
fn is_todo_search(f: &Folder) -> bool {
    f.is_search() && f.display_name.eq_ignore_ascii_case(TODO_SEARCH_NAME)
}

fn is_default_task_folder(f: &Folder) -> bool {
    f.role() == Some(FolderRole::Tasks) || is_todo_search(f)
}

/// `GetTaskFolders.FindTaskFolders`: the task folders of the mailbox that are not hidden, have a name and are not below Deleted Items.
fn task_folders(all: &[Folder]) -> Vec<Folder> {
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
    let mut out: Vec<Folder> = all
        .iter()
        .filter(|f| !f.deleted && !f.hidden && f.special.is_none() && is_task_class(&f.folder_class) && !f.display_name.is_empty() && !below_deleted(f))
        .cloned()
        .collect();
    out.sort_by_key(|f| f.id);
    out
}

/// `TaskGroup.CreateMyTasksGroup`: the default group with the To-Do search folder and the Tasks folder as its first entries. A
/// failure takes the group away again.
async fn create_default_group(st: &AppState, acct: &Account, nodes: &Nodes<'_>, existing: &[Node]) -> Option<Node> {
    // Exchange creates the To-Do search folder when it is first asked for.
    crate::actions::default_folder_ids(st, acct, &["todosearch"]).await;
    let all = st.store.folders_all(acct.id).await.ok()?;
    let todo = all.iter().find(|f| is_todo_search(f))?.id;
    let tasks = st.store.folder_by_role(acct.id, FolderRole::Tasks).await.ok()?.id;
    let after = last_ordinal(existing.iter().filter(|n| n.is_header_of(SECTION_TASKS)));
    let group = nodes.create_task_group(MY_TASKS_NAME, MY_FOLDERS_CLASS_ID, after.as_deref()).await?;
    let mut last: Option<Vec<u8>> = last_ordinal(existing.iter().filter(|n| n.is_normal_of(SECTION_TASKS) && n.parent_group() == Some(MY_FOLDERS_CLASS_ID)));
    for (folder, name) in [(todo, TODO_SEARCH_NAME), (tasks, TASKS_NAME)] {
        match nodes.create_task_entry(name, folder, MY_FOLDERS_CLASS_ID, MY_TASKS_NAME, last.as_deref()).await {
            Some(e) => last = Some(e.ordinal()),
            None => {
                nodes.delete(group.item).await;
                return None;
            }
        }
    }
    Some(group)
}

/// `GetTaskFolders.Execute` up to the answer: makes sure the default group exists, adds an entry to it for every task folder that
/// has none, removes the duplicates and returns the groups.
async fn provision(st: &AppState, acct: &Account, nodes: &Nodes<'_>) -> Option<(View, Vec<Folder>)> {
    let all = st.store.folders_all(acct.id).await.ok()?;
    let folders = task_folders(&all);
    let mut list = nodes.task_nodes().await;
    if view_of(&list).default_group().is_none() {
        create_default_group(st, acct, nodes, &list).await?;
        list = nodes.task_nodes().await;
    }
    let mut view = view_of(&list);
    // `FixGroupAssociations`.
    let missing: Vec<&Folder> = folders.iter().filter(|f| !view.has_entry_for(f.id)).collect();
    if !missing.is_empty() {
        let mut last = last_ordinal(list.iter().filter(|n| n.is_normal_of(SECTION_TASKS) && n.parent_group() == Some(MY_FOLDERS_CLASS_ID)));
        for f in missing {
            if let Some(e) = nodes.create_task_entry(&f.display_name, f.id, MY_FOLDERS_CLASS_ID, MY_TASKS_NAME, last.as_deref()).await {
                last = Some(e.ordinal());
            }
        }
        list = nodes.task_nodes().await;
        view = view_of(&list);
    }
    for d in std::mem::take(&mut view.duplicates) {
        nodes.delete(d).await;
    }
    let all = st.store.folders_all(acct.id).await.ok()?;
    Some((view, all))
}

/// `GetTaskFolders`: the groups with their task folders in order. `TaskFolders` is null for a group without any.
pub async fn get_task_folders(st: &AppState, acct: &Account) -> Value {
    let _g = lock().lock().await;
    let ids = EwsIds::new(acct);
    let nodes = Nodes::open(st, acct).await;
    let provisioned = match &nodes {
        Some(n) => provision(st, acct, n).await,
        None => None,
    };
    let Some((view, all)) = provisioned else { return json!({"WasSuccessful": true, "ErrorCode": 0, "TaskGroups": []}) };
    let tasks_row = all.iter().find(|f| f.role() == Some(FolderRole::Tasks)).map(|f| f.id);
    let groups: Vec<Value> = view
        .groups
        .iter()
        .map(|g| {
            let entries: Vec<Value> = g
                .entries
                .iter()
                .filter_map(|e| {
                    let f = all.iter().find(|f| f.id == e.folder)?;
                    let kind = if is_todo_search(f) {
                        1
                    } else if Some(f.id) == tasks_row {
                        2
                    } else {
                        0
                    };
                    Some(json!({
                        "ItemId": item_id_json(&ids, &e.node), "FolderName": e.node.subject, "ParentGroupId": g.class_id.to_string(),
                        "TaskFolderId": folder_id_json(&ids, f), "TaskFolderEntryType": kind, "Charm": "None"
                    }))
                })
                .collect();
            json!({
                "ItemId": item_id_json(&ids, &g.node), "GroupId": g.class_id.to_string(), "GroupName": g.node.subject,
                "GroupType": if g.class_id == MY_FOLDERS_CLASS_ID { 0 } else { 1 },
                "TaskFolders": if entries.is_empty() { Value::Null } else { Value::Array(entries) }
            })
        })
        .collect();
    json!({"WasSuccessful": true, "ErrorCode": 0, "TaskGroups": groups})
}

pub async fn run(r: &Req, acct: &Account, action: &str, req: &Value) -> Answer {
    let _g = lock().lock().await;
    let st = &r.state;
    match action {
        "CreateTaskFolder" => create_task_folder(st, acct, req["newTaskFolderName"].as_str(), req["parentGroupGuid"].as_str()).await,
        "RenameTaskFolder" => rename_task_folder(st, acct, &req["itemId"], req["newTaskFolderName"].as_str()).await,
        "DeleteTaskFolder" => delete_task_folder(st, acct, &req["itemId"]).await,
        _ => Answer::Fault("NotImplementedException", "The method or operation is not implemented."),
    }
}

fn task_answer(ids: &EwsIds, f: &Folder, entry: &Node) -> Answer {
    answer(true, 0, vec![("NewFolderId", folder_id_json(ids, f)), ("NewTaskFolderEntryId", item_id_json(ids, entry))])
}

/// `CreateTaskFolder`: a Tasks folder below the Tasks folder and its entry at the end of the group. The name is trimmed (empty is
/// `InvalidTaskFolderName`) before the group id is read; a group that does not exist makes a new "My Tasks" group
/// (`TaskGroup.Bind` -> `CreateMyTasksGroup`); a name in use is `TaskFolderAlreadyExists`; an entry that cannot be saved
/// takes the new folder away again.
async fn create_task_folder(st: &AppState, acct: &Account, name: Option<&str>, group: Option<&str>) -> Answer {
    let name = name.map(str::trim).unwrap_or_default();
    if name.is_empty() {
        return error(&TASK_MEMBERS, T_INVALID_NAME);
    }
    let Some(group) = group.and_then(|g| Uuid::parse_str(g).ok()) else { return error(&TASK_MEMBERS, T_INVALID_GROUP_ID) };
    let Some(nodes) = Nodes::open(st, acct).await else { return error(&TASK_MEMBERS, T_UNABLE_TO_CREATE) };
    let list = nodes.task_nodes().await;
    let view = view_of(&list);
    // The empty id is an `ArgumentException`.
    let (class_id, group_name, after) = if let Some(g) = view.groups.iter().find(|g| g.class_id == group) {
        (g.class_id, g.node.subject.clone(), last_ordinal(g.entries.iter().map(|e| &e.node)))
    } else {
        if group.is_nil() {
            return Answer::Fault("ArgumentException", "Invalid GroupClassId\r\nParameter name: groupClassId");
        }
        if create_default_group(st, acct, &nodes, &list).await.is_none() {
            return error(&TASK_MEMBERS, T_UNABLE_TO_CREATE);
        }
        let list = nodes.task_nodes().await;
        let after = last_ordinal(list.iter().filter(|n| n.is_normal_of(SECTION_TASKS) && n.parent_group() == Some(MY_FOLDERS_CLASS_ID)));
        (MY_FOLDERS_CLASS_ID, MY_TASKS_NAME.to_owned(), after)
    };
    let Ok(parent) = st.store.folder_by_role(acct.id, FolderRole::Tasks).await else { return error(&TASK_MEMBERS, T_UNABLE_TO_CREATE) };
    let folder = match st.store.create_folder(acct.id, parent.id, name, "IPF.Task").await {
        Ok(f) => f,
        Err(ex_store::Error::Conflict(_)) => return error(&TASK_MEMBERS, T_ALREADY_EXISTS),
        Err(_) => return error(&TASK_MEMBERS, T_UNABLE_TO_CREATE),
    };
    let ids = EwsIds::new(acct);
    match nodes.create_task_entry(name, folder.id, class_id, &group_name, after.as_deref()).await {
        Some(entry) => task_answer(&ids, &folder, &entry),
        None => {
            let _ = st.store.delete_folder(acct.id, folder.id).await;
            error(&TASK_MEMBERS, T_UNABLE_TO_CREATE_NODE)
        }
    }
}

/// The task group entry an item id names (`TaskGroupEntry.Bind`), with the folder it stands for.
async fn entry_by_id(nodes: &Nodes<'_>, ids: &EwsIds, raw: &str) -> Option<(Node, i64)> {
    let n = nodes.by_item_in(ids.item_store_id(raw)?, SECTION_TASKS).await.filter(|n| n.node_type() == crate::navnodes::TYPE_NORMAL_FOLDER)?;
    let row = n.folder_row()?;
    Some((n, row))
}

/// `RenameTaskFolderCommand`: the item id must carry an id and a change key; the new name is trimmed; the folder and then the
/// entry are renamed. The default task folders cannot be renamed.
async fn rename_task_folder(st: &AppState, acct: &Account, id: &Value, name: Option<&str>) -> Answer {
    let Some(raw) = item_ref(id) else { return error(&TASK_MEMBERS, T_INVALID_ITEM_ID) };
    let name = name.map(str::trim).unwrap_or_default();
    if name.is_empty() {
        return error(&TASK_MEMBERS, T_INVALID_NAME);
    }
    let ids = EwsIds::new(acct);
    let Some(nodes) = Nodes::open(st, acct).await else { return error(&TASK_MEMBERS, T_UNABLE_TO_RENAME) };
    let Some((entry, row)) = entry_by_id(&nodes, &ids, raw).await else { return error(&TASK_MEMBERS, T_UNABLE_TO_RENAME) };
    let Ok(f) = st.store.folder(acct.id, row).await else { return error(&TASK_MEMBERS, T_UNABLE_TO_RENAME) };
    if is_default_task_folder(&f) {
        return error(&TASK_MEMBERS, T_IS_DEFAULT);
    }
    let renamed = match st.store.update_folder(acct.id, f.id, Some(name), None).await {
        Ok(f) => f,
        Err(ex_store::Error::Conflict(_)) => return error(&TASK_MEMBERS, T_ALREADY_EXISTS),
        Err(_) => return error(&TASK_MEMBERS, T_CANNOT_RENAME),
    };
    match nodes.update_in(entry.item, SECTION_TASKS, Some(name), &[]).await {
        Some(n) => task_answer(&ids, &renamed, &n),
        None => error(&TASK_MEMBERS, T_CANNOT_RENAME_NODE),
    }
}

/// `DeleteTaskFolderCommand`: the folder goes to Deleted Items, then the entry is deleted for good; the default task folders stay.
async fn delete_task_folder(st: &AppState, acct: &Account, id: &Value) -> Answer {
    let Some(raw) = item_ref(id) else { return answer(false, T_INVALID_ITEM_ID, vec![]) };
    let ids = EwsIds::new(acct);
    let Some(nodes) = Nodes::open(st, acct).await else { return answer(false, T_CANNOT_DELETE, vec![]) };
    let Some((entry, row)) = entry_by_id(&nodes, &ids, raw).await else { return answer(false, T_CANNOT_DELETE, vec![]) };
    let Ok(f) = st.store.folder(acct.id, row).await else { return answer(false, T_CANNOT_DELETE, vec![]) };
    if is_default_task_folder(&f) {
        return answer(false, T_IS_DEFAULT, vec![]);
    }
    if !move_to_deleted_items(st, acct, &f).await {
        return answer(false, T_CANNOT_DELETE, vec![]);
    }
    // Failing to delete the entry after the folder moved is only logged by Exchange.
    nodes.delete(entry.item).await;
    answer(true, 0, vec![])
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn task_classes() {
        assert!(is_task_class("IPF.Task"));
        assert!(is_task_class("IPF.Task.Custom"));
        assert!(!is_task_class("IPF.Tasks"));
    }
}
