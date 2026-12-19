//! The favorite folders of OWA's folder pane: `GetFavorites` and `UpdateFavoriteFolder`
//! (`Microsoft.Exchange.Services.Wcf.GetFavorites`, `UpdateFavoriteFolder` over `Wcf.Types.FavoriteFolderCollection`).
//!
//! Exchange keeps a favorite as a navigation node (`IPM.Microsoft.WunderBar.Link` message of Common Views, [`crate::navnodes`]) in
//! the Favorites section whose entry id is the folder's; a mailbox that has none gets Inbox, Sent Items and Drafts when its user
//! context is created (`RequestDispatcher.InitializeFavorites`, here: [`initialize_defaults`] at `GetOwaUserConfiguration`).
//! `GetFavorites` lists the nodes of the Favorites section; `UpdateFavoriteFolder` looks in every section
//! (`FavoriteFolderCollection.GetFavoritesCollection(session, None)`), which is why a calendar folder that has a group entry counts
//! as a favorite there. Calendar and contact folders are added in their own sections.
//!
//! exmail has no public folders: the legacy public folder favorites (`IsLegacyPublicFolderType`) do not occur.

use crate::{
    Req,
    actions::Answer,
    navnodes::{Node, Nodes, SECTION_CALENDAR, SECTION_CONTACTS, SECTION_FAVORITES, TYPE_SEARCH_FOLDER, ordinal_between},
};
use ex_ews::EwsIds;
use ex_http::AppState;
use ex_store::{Account, Folder, FolderRole};
use serde_json::{Value, json};

/// One favorite: its node and the folder it names.
struct Favorite {
    node: Node,
    folder: Folder,
}

/// `FavoriteFolderCollection.LoadCommonViewAssociatedMessages` + `ProcessFavoritesList`: the nodes of the section (or of all
/// sections) of type normal folder, search folder or "2", in the order item class, section, ordinal, with an entry id that names a
/// folder; the second node for the same folder is dropped.
async fn load(st: &AppState, acct: &Account, nodes: &Nodes<'_>, section: Option<i32>) -> Vec<Favorite> {
    let mut list = nodes.nodes_in(section).await;
    list.sort_by_key(|n| (n.section(), n.ordinal()));
    let mut out: Vec<Favorite> = Vec::new();
    for n in list {
        if !matches!(n.node_type(), 0..=2) {
            continue;
        }
        let Some(row) = n.folder_row() else { continue };
        if out.iter().any(|f| f.folder.id == row) {
            continue;
        }
        if let Ok(folder) = st.store.folder(acct.id, row).await {
            out.push(Favorite { node: n, folder });
        }
    }
    out
}

fn folder_json(ids: &EwsIds, f: &Favorite) -> Value {
    let kind = if f.node.node_type() == TYPE_SEARCH_FOLDER { "SearchFolder:#Exchange" } else { "Folder:#Exchange" };
    json!({"__type": kind, "FolderId": {"Id": ids.folder(f.folder.id), "ChangeKey": ids.folder_change_key(f.folder.modseq)}, "DisplayName": f.node.subject})
}

/// `GetFavorites`: the favorite folders in order.
pub async fn get_favorites(st: &AppState, acct: &Account) -> Value {
    let ids = EwsIds::new(acct);
    let Some(nodes) = Nodes::open(st, acct).await else { return json!({"Favorites": []}) };
    let list = load(st, acct, &nodes, Some(SECTION_FAVORITES)).await;
    json!({"Favorites": list.iter().map(|f| folder_json(&ids, f)).collect::<Vec<_>>()})
}

/// `FavoriteFolderCollection.InitializeDefaultFavorites`: a mailbox without favorites gets Inbox, Sent Items and Drafts, each after
/// the one before.
pub async fn initialize_defaults(st: &AppState, acct: &Account) {
    let _g = crate::calgroups::lock().lock().await;
    let Some(nodes) = Nodes::open(st, acct).await else { return };
    if !load(st, acct, &nodes, Some(SECTION_FAVORITES)).await.is_empty() {
        return;
    }
    let mut last: Option<Vec<u8>> = None;
    for role in [FolderRole::Inbox, FolderRole::SentItems, FolderRole::Drafts] {
        let Ok(f) = st.store.folder_by_role(acct.id, role).await else { continue };
        let Some(ordinal) = ordinal_between(last.as_deref(), None) else { return };
        match nodes.create_favorite(&f.display_name, f.id, f.is_search(), SECTION_FAVORITES, ordinal).await {
            Some(n) => last = Some(n.ordinal()),
            None => return,
        }
    }
}

fn response(ok: bool, already: bool, message: Option<String>) -> Answer {
    Answer::Json(json!({"WasSuccessful": ok, "IsAlreadyPresentBeforeAdd": already, "ErrorMessage": message}))
}

fn failed(message: String) -> Answer {
    response(false, false, Some(message))
}

/// `UpdateFavoriteOperationType`: a name or its number.
fn operation(v: &Value) -> Result<i64, Answer> {
    match v {
        Value::String(s) => ["Add", "Remove", "Move", "Rename"]
            .iter()
            .position(|n| n == s)
            .map(|i| i as i64)
            .ok_or(Answer::Fault("OwaSerializationException", "Cannot deserialize object of type UpdateFavoriteFolderRequest")),
        Value::Number(n) => Ok(n.as_i64().unwrap_or(-1)),
        _ => Ok(0),
    }
}

/// `MoveFavoriteFolderType` (`BeforeTarget` 0, `AfterTarget` 1); `None` when absent.
fn move_type(v: &Value) -> Result<Option<i64>, Answer> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) => match s.as_str() {
            "BeforeTarget" => Ok(Some(0)),
            "AfterTarget" => Ok(Some(1)),
            _ => Err(Answer::Fault("OwaSerializationException", "Cannot deserialize object of type UpdateFavoriteFolderRequest")),
        },
        Value::Number(n) => Ok(n.as_i64()),
        _ => Ok(None),
    }
}

/// The `Id` of a `FolderId` member.
fn folder_id_text(v: &Value) -> Option<&str> {
    v["Id"].as_str()
}

struct Update<'a> {
    st: &'a AppState,
    acct: &'a Account,
    ids: EwsIds,
    nodes: Nodes<'a>,
    list: Vec<Favorite>,
}

impl Update<'_> {
    /// `FindFavoriteFolderNodeFromFolderId`: the favorite of a folder id (its folder, or else the same text).
    fn find(&self, folder_id: &Value) -> Option<usize> {
        let id = folder_id_text(folder_id)?;
        let row = self.ids.folder_store_id(id);
        self.list.iter().position(|f| row.is_some_and(|r| r == f.folder.id) || self.ids.folder(f.folder.id) == id)
    }

    /// `SetOrdinalValue`: after or before the target favorite, else at the end. `Ok(None)` leaves the ordinal as it is (a target
    /// without a move type), `Err` is an ordinal that cannot be made (the neighbours are not in order).
    fn ordinal(&self, target: &Value, kind: Option<i64>, section: i32) -> Result<Option<Vec<u8>>, ()> {
        // The neighbours are the favorites of the same section: another section's ordinals say nothing about this one's order.
        let same: Vec<Vec<u8>> = self.list.iter().filter(|f| f.node.section() == section).map(|f| f.node.ordinal()).collect();
        let Some(t) = self.find(target).and_then(|i| self.list[i].node.ordinal().into()).and_then(|o: Vec<u8>| same.iter().position(|x| *x == o)) else {
            return ordinal_between(same.iter().max().map(Vec::as_slice), None).map(Some).ok_or(());
        };
        let at = &same[t];
        match kind {
            Some(1) => ordinal_between(Some(at), same.get(t + 1).map(Vec::as_slice)).map(Some).ok_or(()),
            Some(0) => ordinal_between(t.checked_sub(1).and_then(|p| same.get(p)).map(Vec::as_slice), Some(at)).map(Some).ok_or(()),
            _ => Ok(None),
        }
    }

    async fn add(&self, folder: &Value, target: &Value, kind: Option<i64>) -> Answer {
        let id = folder_id_text(&folder["FolderId"]).unwrap_or_default();
        if !target.is_null() && kind.is_none() {
            return failed("MoveType cannot be null if TargetFolderId is set.".to_owned());
        }
        if self.find(&folder["FolderId"]).is_some() {
            return response(false, true, Some(format!("FolderId: '{id}' is already in the favorites folder list.")));
        }
        let unable = || failed(format!("Could not add folder to favorites list. FolderId: '{id}'"));
        let Some(f) = self.ids.folder_store_id(id) else { return unable() };
        let Ok(f) = self.st.store.folder(self.acct.id, f).await else { return unable() };
        // The kind of favorite follows the kind of folder (Exchange reads it from the folder id's change key).
        let class = f.folder_class.to_ascii_lowercase();
        let section = if class.starts_with("ipf.appointment") {
            SECTION_CALENDAR
        } else if class.starts_with("ipf.contact") {
            SECTION_CONTACTS
        } else {
            SECTION_FAVORITES
        };
        let Ok(Some(ordinal)) = self.ordinal(target, kind, section) else { return unable() };
        let search = f.is_search() || folder["__type"].as_str().is_some_and(|t| t.starts_with("SearchFolder:"));
        let name = folder["DisplayName"].as_str().unwrap_or_default();
        match self.nodes.create_favorite(name, f.id, search, section, ordinal).await {
            Some(_) => response(true, false, None),
            None => unable(),
        }
    }

    async fn remove(&self, folder: &Value) -> Answer {
        let id = folder_id_text(&folder["FolderId"]).unwrap_or_default();
        let Some(i) = self.find(&folder["FolderId"]) else { return failed(format!("FolderId: '{id}' was not found in the favorites folder list")) };
        if self.nodes.delete(self.list[i].node.item).await {
            response(true, false, None)
        } else {
            failed(format!("Unable to delete Favorite folder entry. FolderId: '{id}'. NavigationNodeId: '{}' Result: Failed", self.ids.item(self.list[i].node.item)))
        }
    }

    /// `MoveFavoriteFolder` / `RenameFavoriteFolder`: the entry takes the request's display name and (move) its new place.
    async fn change(&self, folder: &Value, target: &Value, kind: Option<i64>, rename: bool) -> Answer {
        let id = folder_id_text(&folder["FolderId"]).unwrap_or_default();
        if !rename && target.is_null() && kind.is_none() {
            return failed("TargetFolderId and MoveType must be set for Move operation.".to_owned());
        }
        let Some(i) = self.find(&folder["FolderId"]) else { return failed(format!("FolderId: '{id}' was not found in the favorites folder list")) };
        let unable = || failed(if rename { format!("Could not rename favorite folder. FolderId: '{id}'") } else { format!("Could not move favorite folder. FolderId: '{id}'") });
        let favorite = &self.list[i];
        let name = folder["DisplayName"].as_str().unwrap_or_default();
        let section = favorite.node.section();
        let saved = if rename {
            self.nodes.update_in(favorite.node.item, section, Some(name), &[]).await
        } else {
            match self.ordinal(target, kind, section) {
                Ok(Some(o)) => self.nodes.set_ordinal(favorite.node.item, section, Some(name), o).await,
                Ok(None) => self.nodes.update_in(favorite.node.item, section, Some(name), &[]).await,
                Err(()) => None,
            }
        };
        if saved.is_some() { response(true, false, None) } else { unable() }
    }
}

/// `UpdateFavoriteFolder`: add, remove, move or rename a favorite.
pub async fn update_favorite_folder(r: &Req, acct: &Account, req: &Value) -> Answer {
    let request = &req["request"];
    if !request.is_object() {
        return Answer::Fault("NullReferenceException", "Object reference not set to an instance of an object.");
    }
    let folder = &request["Folder"];
    if !folder.is_object() {
        return failed("Folder cannot be null in UpdateFavoriteFolderRequest.".to_owned());
    }
    let (op, kind) = match (operation(&request["Operation"]), move_type(&request["MoveType"])) {
        (Ok(o), Ok(k)) => (o, k),
        (Err(a), _) | (_, Err(a)) => return a,
    };
    if folder["FolderId"].is_null() {
        return Answer::Fault("NullReferenceException", "Object reference not set to an instance of an object.");
    }
    let _g = crate::calgroups::lock().lock().await;
    let st = &r.state;
    let Some(nodes) = Nodes::open(st, acct).await else { return failed("Could not add folder to favorites list.".to_owned()) };
    let list = load(st, acct, &nodes, None).await;
    let u = Update { st, acct, ids: EwsIds::new(acct), nodes, list };
    let target = &request["TargetFolderId"];
    match op {
        0 => u.add(folder, target, kind).await,
        1 => u.remove(folder).await,
        2 => u.change(folder, target, kind, false).await,
        3 => u.change(folder, target, kind, true).await,
        n => failed(format!("Invalid UpdateFavoriteOperationType: '{n}'")),
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn operations_are_names_or_numbers() {
        assert!(matches!(operation(&json!("Move")), Ok(2)));
        assert!(matches!(operation(&json!(3)), Ok(3)));
        assert!(operation(&json!("Swap")).is_err());
        assert!(matches!(move_type(&json!("AfterTarget")), Ok(Some(1))));
        assert!(matches!(move_type(&Value::Null), Ok(None)));
    }
}
