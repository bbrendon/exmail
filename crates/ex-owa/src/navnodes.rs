//! Navigation nodes of the calendar section: the calendar groups and the calendar entries OWA and Outlook show in the calendar
//! folder tree. Exchange keeps them as folder-associated messages of the Common Views folder with the class
//! `IPM.Microsoft.WunderBar.Link` (`Data.Storage.CalendarGroup`, `CalendarGroupEntry`, both `FolderTreeData`); exmail stores the
//! same messages (the `PidTagWlink*` properties as overlay values), so MAPI clients see what OWA wrote.
//!
//! A group is a node of type `Header` with a group class id; an entry is a node of type `NormalFolder` whose parent group class id
//! is the group's and whose entry id names the calendar folder.

use ex_http::AppState;
use ex_rules::{
    ids::{LOCAL_REPLID, MailboxIdentity, StoreId, fid_for_folder_row, folder_from_fid},
    props::{PropValue, Style},
    wire::{Reader, Writer},
};
use ex_store::{Account, Item, MessageUpdate, NamedPropKey, NewMessage, PropBlob};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const NODE_CLASS: &str = "IPM.Microsoft.WunderBar.Link";
/// `FolderTreeDataSection`.
pub const SECTION_FAVORITES: i32 = 1;
pub const SECTION_CALENDAR: i32 = 3;
pub const SECTION_TASKS: i32 = 5;
/// `FolderTreeDataType`.
pub const TYPE_NORMAL_FOLDER: i32 = 0;
pub const TYPE_SEARCH_FOLDER: i32 = 1;
pub const TYPE_HEADER: i32 = 4;
/// `FolderTreeDataFlags.IsDefaultStore`.
pub const FLAG_DEFAULT_STORE: i32 = 0x0010_0000;
/// `CalendarGroup.CalendarSectionClassId`.
pub const CALENDAR_SECTION_CLASS_ID: Uuid = Uuid::from_u128(0x00067802_0000_0000_c000_000000000046);
/// `TaskGroup.TaskSectionClassId`.
pub const TASK_SECTION_CLASS_ID: Uuid = Uuid::from_u128(0x00067803_0000_0000_c000_000000000046);
/// `NavigationNode.MailFolderFavoriteClassId` / `ContactFolderFavoriteClassId` (the calendar one is the calendar section's).
pub const MAIL_FAVORITE_CLASS_ID: Uuid = Uuid::from_u128(0x00067800_0000_0000_c000_000000000046);
pub const CONTACT_FAVORITE_CLASS_ID: Uuid = Uuid::from_u128(0x00067801_0000_0000_c000_000000000046);
pub const SECTION_CONTACTS: i32 = 4;
/// `NavigationNodeParentGroup.MyFoldersClassId` / `OtherFoldersClassId` / `PeoplesFoldersClassId`.
pub const MY_CALENDARS: Uuid = Uuid::from_u128(0x0006f0b7_0000_0000_c000_000000000046);
pub const OTHER_CALENDARS: Uuid = Uuid::from_u128(0x0006f0b8_0000_0000_c000_000000000046);
pub const PEOPLES_CALENDARS: Uuid = Uuid::from_u128(0x0006f0b9_0000_0000_c000_000000000046);

// The `PidTagWlink*` property ids (`PropTag.NavigationNode*`).
const P_GROUP_HEADER_ID: u16 = 0x6842;
const P_TYPE: u16 = 0x6849;
const P_FLAGS: u16 = 0x684A;
/// `FolderTreeData.OutlookTagId` (`NavigationNodeOutlookTagId`, `PidTagWlinkSaveStamp`): a new random number on every save.
const P_OUTLOOK_TAG: u16 = 0x6847;
const P_ORDINAL: u16 = 0x684B;
const P_ENTRY_ID: u16 = 0x684C;
const P_RECORD_KEY: u16 = 0x684D;
const P_STORE_ENTRY_ID: u16 = 0x684E;
const P_CLASS_ID: u16 = 0x684F;
const P_PARENT_GROUP: u16 = 0x6850;
const P_GROUP_NAME: u16 = 0x6851;
const P_SECTION: u16 = 0x6852;
const P_CALENDAR_COLOR: u16 = 0x6853;
const P_ADDRESS_BOOK_EID: u16 = 0x6854;
const P_ADDRESS_BOOK_STORE_EID: u16 = 0x6891;
const TYPE_SHARED_FOLDER: i32 = 2;
/// `FolderTreeDataFlags.SharedIn`.
const FLAG_SHARED_IN: i32 = 0x200;
/// `WellKnownNamedPropertyGuid.ConsumerCalendar` and the name of `NavigationNodeCalendarArgbColor`.
const CONSUMER_CALENDAR: Uuid = Uuid::from_u128(0x58b6f260_0251_4293_9737_2ef23187f89d);
const ARGB_COLOR_NAME: &str = "NavigationNodeCalendarArgbColor";

pub const MY_CALENDARS_NAME: &str = "My Calendars";
/// `ClientStrings.MyTasks`, `ToDoSearch` and `Tasks` (the mailbox language is not looked at: exmail has the English strings).
pub const MY_TASKS_NAME: &str = "My Tasks";
pub const OTHER_CALENDARS_NAME: &str = "Other Calendars";

/// One node: the stored message and its decoded properties.
#[derive(Debug, Clone)]
pub struct Node {
    pub item: i64,
    pub modseq: i64,
    pub subject: String,
    pub props: BTreeMap<u16, PropValue>,
    /// The id the named property `NavigationNodeCalendarArgbColor` has in this mailbox (0 when it was never assigned).
    argb_id: u16,
}

/// `FolderTreeData.GenerateNewOutlookTagId`: `Random.Next()`, a non-negative number.
fn new_outlook_tag() -> i32 {
    (Uuid::new_v4().as_u128() as u32 & 0x7fff_ffff) as i32
}

fn guid_bytes(g: &Uuid) -> Vec<u8> {
    // `Guid.ToByteArray`: the first three fields little endian.
    g.to_bytes_le().to_vec()
}

fn guid_of(b: &[u8]) -> Option<Uuid> {
    <[u8; 16]>::try_from(b).ok().map(Uuid::from_bytes_le)
}

impl Node {
    fn int(&self, id: u16) -> Option<i32> {
        match self.props.get(&id) {
            Some(PropValue::I32(v)) => Some(*v),
            _ => None,
        }
    }

    fn bin(&self, id: u16) -> Option<&[u8]> {
        match self.props.get(&id) {
            Some(PropValue::Binary(b)) => Some(b),
            _ => None,
        }
    }

    pub fn is_calendar_section(&self) -> bool {
        self.section() == SECTION_CALENDAR
    }

    /// `FolderTreeDataSchema.GroupSection` (0 is `None`).
    pub fn section(&self) -> i32 {
        self.int(P_SECTION).unwrap_or(0)
    }

    /// `FolderTreeDataSchema.Type` (-1 when the node has none).
    pub fn node_type(&self) -> i32 {
        self.int(P_TYPE).unwrap_or(-1)
    }

    /// `FolderTreeDataFlags`.
    pub fn flags(&self) -> i32 {
        self.int(P_FLAGS).unwrap_or(0)
    }

    /// A header node of the section (`TaskGroup.IsTaskGroup` and friends).
    pub fn is_header_of(&self, section: i32) -> bool {
        self.section() == section && self.node_type() == TYPE_HEADER
    }

    /// An entry (normal folder node) of the section.
    pub fn is_normal_of(&self, section: i32) -> bool {
        self.section() == section && self.node_type() == TYPE_NORMAL_FOLDER
    }

    pub fn is_group(&self) -> bool {
        self.is_calendar_section() && self.int(P_TYPE) == Some(TYPE_HEADER)
    }

    pub fn is_entry(&self) -> bool {
        self.is_calendar_section() && self.int(P_TYPE) != Some(TYPE_HEADER) && self.parent_group().is_some()
    }

    /// `CalendarGroup.GroupClassId`.
    pub fn group_class_id(&self) -> Option<Uuid> {
        self.bin(P_GROUP_HEADER_ID).and_then(guid_of)
    }

    /// `CalendarGroupEntry.ParentGroupClassId`.
    pub fn parent_group(&self) -> Option<Uuid> {
        self.bin(P_PARENT_GROUP).and_then(guid_of)
    }

    pub fn ordinal(&self) -> Vec<u8> {
        self.bin(P_ORDINAL).map(<[u8]>::to_vec).unwrap_or_default()
    }

    /// The legacy calendar colour (`LegacyCalendarColor`, -1 is auto).
    pub fn color(&self) -> i32 {
        self.int(P_CALENDAR_COLOR).unwrap_or(-1)
    }

    /// `CalendarGroupEntry.CalendarArgbColor`.
    pub fn argb_color(&self) -> i32 {
        if self.argb_id == 0 { 0 } else { self.int(self.argb_id).unwrap_or(0) }
    }

    /// The folder row the entry stands for (`CalendarGroupEntry.CalendarId`), `None` for an entry without a local folder.
    pub fn folder_row(&self) -> Option<i64> {
        folder_row_of_entry_id(self.bin(P_ENTRY_ID)?)
    }
}

/// The folder row of a folder entry id (MS-OXCDATA 2.2.4.1: flags, mailbox GUID, type, database GUID, 6 byte GLOBCNT, pad).
pub fn folder_row_of_entry_id(eid: &[u8]) -> Option<i64> {
    if eid.len() != 46 {
        return None;
    }
    let mut r = Reader::new(&eid[38..44]);
    let mut g = [0u8; 8];
    g[2..].copy_from_slice(r.bytes(6).ok()?);
    folder_from_fid(StoreId::new(LOCAL_REPLID, u64::from_be_bytes(g)))
}

fn blob(id: u16, v: &PropValue) -> PropBlob {
    let mut w = Writer::new();
    v.write(&mut w, Style::Nspi);
    PropBlob { tag: (u32::from(id) << 16) | u32::from(v.ptype()), value: w.into_vec() }
}

fn decode(blobs: &[PropBlob]) -> BTreeMap<u16, PropValue> {
    let mut m = BTreeMap::new();
    for b in blobs {
        let tag = ex_rules::props::PropTag(b.tag);
        let mut r = Reader::new(&b.value);
        if let Ok(v) = PropValue::read(&mut r, tag.ptype(), Style::Nspi) {
            m.insert(tag.id(), v);
        }
    }
    m
}

/// `FolderTreeData.BinaryOrdinalGenerator.GetInbetweenOrdinalValue`: an ordinal that sorts between the two (`None` is open).
pub fn ordinal_between(before: Option<&[u8]>, after: Option<&[u8]>) -> Option<Vec<u8>> {
    let all_zero = |b: &[u8]| b.iter().all(|x| *x == 0);
    if let (Some(b), Some(a)) = (before, after)
        && b >= a
    {
        return None;
    }
    let before = before.filter(|b| !all_zero(b));
    let mut after = after.filter(|a| !all_zero(a));
    let mut out: Vec<u8> = Vec::new();
    let (b, a) = loop {
        let i = out.len();
        let b = i32::from(before.map_or(0, |o| o.get(i).copied().unwrap_or(0)));
        let a = i32::from(after.map_or(255, |o| o.get(i).copied().unwrap_or(255)));
        if a > b + 1 {
            break (b, a);
        }
        if i > 4096 {
            return None;
        }
        out.push(b as u8);
        if b + 1 == a {
            after = None;
        }
    };
    out.push(((a + b) / 2) as u8);
    Some(out)
}

/// The folder-tree-data store of one mailbox.
/// What a shared calendar entry points at (`CalendarGroupEntry.Create(session, legacyDN, group)` for the sharer's default
/// calendar, `CreateForRemoteSecondaryCalendarFolder` for another calendar).
pub enum SharedRef {
    Primary { sharer_abeid: Vec<u8> },
    Secondary { store_entry_id: Vec<u8>, folder_entry_id: Vec<u8> },
}

pub struct Nodes<'a> {
    pub state: &'a AppState,
    pub acct: &'a Account,
    /// The Common Views folder.
    pub folder: i64,
}

impl<'a> Nodes<'a> {
    pub async fn open(state: &'a AppState, acct: &'a Account) -> Option<Nodes<'a>> {
        let f = state.store.special_folder(acct.id, "commonviews").await.ok()?;
        Some(Nodes { state, acct, folder: f.id })
    }

    fn identity(&self) -> MailboxIdentity {
        MailboxIdentity::new(self.acct.id, &self.acct.primary_address, &self.acct.display_name, &self.state.config.hostname)
    }

    /// The entry id of a calendar folder (`CalendarGroupEntry.CalendarId`).
    pub fn folder_entry_id(&self, folder_row: i64) -> Vec<u8> {
        self.identity().folder_entry_id(fid_for_folder_row(folder_row))
    }

    async fn argb_id(&self, create: bool) -> u16 {
        let key = NamedPropKey::Name { guid: CONSUMER_CALENDAR, name: ARGB_COLOR_NAME.to_owned() };
        self.state.store.named_property_ids(self.acct.id, &[key], create).await.ok().and_then(|v| v.first().copied().flatten()).unwrap_or(0)
    }

    async fn node(&self, item: &Item, argb_id: u16) -> Option<Node> {
        let blobs = self.state.store.item_overlay(self.acct.id, item.id).await.ok()?;
        Some(Node { item: item.id, modseq: item.modseq, subject: item.subject.clone(), props: decode(&blobs), argb_id })
    }

    /// Every node of the calendar section in the order of `CalendarGroup.CalendarGroupViewSortOrder`: by parent group class id
    /// (groups first), then ordinal.
    pub async fn calendar_nodes(&self) -> Vec<Node> {
        let mut out = self.nodes_in(Some(SECTION_CALENDAR)).await;
        out.sort_by(|a, b| {
            let key = |n: &Node| (n.parent_group().map(|g| guid_bytes(&g)), n.ordinal());
            key(a).cmp(&key(b))
        });
        out
    }

    /// Every task group and task group entry in the order of `TaskGroup.TaskGroupViewSortOrder`: by parent group class id
    /// (the groups, which have none, first), then ordinal.
    pub async fn task_nodes(&self) -> Vec<Node> {
        let mut out = self.nodes_in(Some(SECTION_TASKS)).await;
        out.sort_by(|a, b| {
            let key = |n: &Node| (n.parent_group().map(|g| guid_bytes(&g)), n.ordinal());
            key(a).cmp(&key(b))
        });
        out
    }

    /// The navigation nodes (`IPM.Microsoft.WunderBar.Link` messages of Common Views) of one section, or of every section.
    pub async fn nodes_in(&self, section: Option<i32>) -> Vec<Node> {
        let argb = self.argb_id(false).await;
        let items = self.state.store.items_filtered(self.acct.id, self.folder, Some(true)).await.unwrap_or_default();
        let mut out = Vec::new();
        for it in items.iter().filter(|i| i.item_class.eq_ignore_ascii_case(NODE_CLASS)) {
            if let Some(n) = self.node(it, argb).await.filter(|n| section.is_none_or(|s| n.section() == s)) {
                out.push(n);
            }
        }
        out
    }

    pub async fn by_item(&self, item: i64) -> Option<Node> {
        self.by_item_in(item, SECTION_CALENDAR).await
    }

    /// The node an item id names when it is one of the section's.
    pub async fn by_item_in(&self, item: i64, section: i32) -> Option<Node> {
        let it = self.state.store.item(self.acct.id, item).await.ok()?;
        if it.folder_id != self.folder || !it.item_class.eq_ignore_ascii_case(NODE_CLASS) {
            return None;
        }
        let argb = self.argb_id(false).await;
        self.node(&it, argb).await.filter(|n| n.section() == section)
    }

    /// Creates a calendar group header (`CalendarGroup.Create`): the node, its ordinal after the last group.
    pub async fn create_group(&self, name: &str, class_id: Uuid, ordinal_after: Option<&[u8]>) -> Option<Node> {
        self.create_header(SECTION_CALENDAR, CALENDAR_SECTION_CLASS_ID, name, class_id, ordinal_after).await
    }

    /// Creates a task group header (`TaskGroup.Create`).
    pub async fn create_task_group(&self, name: &str, class_id: Uuid, ordinal_after: Option<&[u8]>) -> Option<Node> {
        self.create_header(SECTION_TASKS, TASK_SECTION_CLASS_ID, name, class_id, ordinal_after).await
    }

    async fn create_header(&self, section: i32, section_class: Uuid, name: &str, class_id: Uuid, ordinal_after: Option<&[u8]>) -> Option<Node> {
        let ordinal = ordinal_between(ordinal_after, None)?;
        let overlay = vec![
            blob(P_TYPE, &PropValue::I32(TYPE_HEADER)),
            blob(P_FLAGS, &PropValue::I32(0)),
            blob(P_SECTION, &PropValue::I32(section)),
            blob(P_GROUP_HEADER_ID, &PropValue::Binary(guid_bytes(&class_id))),
            blob(P_CLASS_ID, &PropValue::Binary(guid_bytes(&section_class))),
            blob(P_ORDINAL, &PropValue::Binary(ordinal)),
        ];
        self.create(section, name, overlay).await
    }

    /// Creates a task group entry (`TaskGroupEntry.Create`): a normal folder node of the default store whose entry id and record
    /// key name the task folder.
    pub async fn create_task_entry(&self, name: &str, folder_row: i64, group: Uuid, group_name: &str, ordinal_after: Option<&[u8]>) -> Option<Node> {
        let ordinal = ordinal_between(ordinal_after, None)?;
        let eid = self.folder_entry_id(folder_row);
        let overlay = vec![
            blob(P_TYPE, &PropValue::I32(TYPE_NORMAL_FOLDER)),
            blob(P_FLAGS, &PropValue::I32(FLAG_DEFAULT_STORE)),
            blob(P_SECTION, &PropValue::I32(SECTION_TASKS)),
            blob(P_CLASS_ID, &PropValue::Binary(guid_bytes(&TASK_SECTION_CLASS_ID))),
            blob(P_PARENT_GROUP, &PropValue::Binary(guid_bytes(&group))),
            blob(P_GROUP_NAME, &PropValue::Unicode(group_name.to_owned())),
            blob(P_ORDINAL, &PropValue::Binary(ordinal)),
            blob(P_ENTRY_ID, &PropValue::Binary(eid.clone())),
            blob(P_RECORD_KEY, &PropValue::Binary(eid)),
            blob(P_STORE_ENTRY_ID, &PropValue::Binary(self.identity().store_entry_id())),
        ];
        self.create(SECTION_TASKS, name, overlay).await
    }

    /// Creates a favorite folder entry (`FavoriteFolderEntry.Create`): in `section` (Favorites for a mail folder, Calendar or
    /// Contacts for those folders, which sit in the "other folders" group) with the class id of that kind of favorite.
    pub async fn create_favorite(&self, name: &str, folder_row: i64, search_folder: bool, section: i32, ordinal: Vec<u8>) -> Option<Node> {
        let eid = self.folder_entry_id(folder_row);
        let class_id = match section {
            SECTION_CALENDAR => CALENDAR_SECTION_CLASS_ID,
            SECTION_CONTACTS => CONTACT_FAVORITE_CLASS_ID,
            _ => MAIL_FAVORITE_CLASS_ID,
        };
        let mut overlay = vec![
            blob(P_TYPE, &PropValue::I32(if search_folder { TYPE_SEARCH_FOLDER } else { TYPE_NORMAL_FOLDER })),
            blob(P_SECTION, &PropValue::I32(section)),
            blob(P_CLASS_ID, &PropValue::Binary(guid_bytes(&class_id))),
            blob(P_ORDINAL, &PropValue::Binary(ordinal)),
            blob(P_ENTRY_ID, &PropValue::Binary(eid)),
            blob(P_STORE_ENTRY_ID, &PropValue::Binary(self.identity().store_entry_id())),
        ];
        if section == SECTION_CALENDAR || section == SECTION_CONTACTS {
            overlay.push(blob(P_PARENT_GROUP, &PropValue::Binary(guid_bytes(&OTHER_CALENDARS))));
        }
        self.create(section, name, overlay).await
    }

    /// Creates a local calendar entry (`CalendarGroupEntry.Create`): normal folder, default store, colour auto.
    pub async fn create_entry(&self, name: &str, folder_row: i64, group: Uuid, group_name: &str, ordinal_after: Option<&[u8]>) -> Option<Node> {
        let ordinal = ordinal_between(ordinal_after, None)?;
        let eid = self.folder_entry_id(folder_row);
        let overlay = vec![
            blob(P_TYPE, &PropValue::I32(TYPE_NORMAL_FOLDER)),
            blob(P_FLAGS, &PropValue::I32(FLAG_DEFAULT_STORE)),
            blob(P_SECTION, &PropValue::I32(SECTION_CALENDAR)),
            blob(P_CLASS_ID, &PropValue::Binary(guid_bytes(&CALENDAR_SECTION_CLASS_ID))),
            blob(P_CALENDAR_COLOR, &PropValue::I32(-1)),
            blob(P_PARENT_GROUP, &PropValue::Binary(guid_bytes(&group))),
            blob(P_GROUP_NAME, &PropValue::Unicode(group_name.to_owned())),
            blob(P_ORDINAL, &PropValue::Binary(ordinal)),
            blob(P_ENTRY_ID, &PropValue::Binary(eid.clone())),
            blob(P_RECORD_KEY, &PropValue::Binary(eid)),
            blob(P_STORE_ENTRY_ID, &PropValue::Binary(self.identity().store_entry_id())),
        ];
        self.create(SECTION_CALENDAR, name, overlay).await
    }

    /// The entry of the "Other calendars" group that already points at `remote` (`FindExistingEntry`).
    pub async fn find_shared_entry(&self, remote: &SharedRef) -> Option<Node> {
        self.calendar_nodes().await.into_iter().find(|n| {
            n.int(P_TYPE) == Some(TYPE_SHARED_FOLDER)
                && match remote {
                    SharedRef::Primary { sharer_abeid } => n.bin(P_ADDRESS_BOOK_EID) == Some(sharer_abeid.as_slice()),
                    SharedRef::Secondary { store_entry_id, folder_entry_id } => n.bin(P_ENTRY_ID) == Some(folder_entry_id.as_slice()) && n.bin(P_STORE_ENTRY_ID) == Some(store_entry_id.as_slice()),
                }
        })
    }

    /// Creates a shared calendar entry in the "Other calendars" group.
    pub async fn create_shared_entry(&self, name: &str, remote: &SharedRef) -> Option<Node> {
        self.create_shared_entry_in(name, remote, OTHER_CALENDARS, OTHER_CALENDARS_NAME).await
    }

    /// Creates a shared calendar entry in the calendar group `group` (`CalendarGroupEntry.Create(session, legacyDN, group)`).
    pub async fn create_shared_entry_in(&self, name: &str, remote: &SharedRef, group: Uuid, group_name: &str) -> Option<Node> {
        let ordinal = ordinal_between(None, None)?;
        let mut overlay = vec![
            blob(P_TYPE, &PropValue::I32(TYPE_SHARED_FOLDER)),
            blob(P_SECTION, &PropValue::I32(SECTION_CALENDAR)),
            blob(P_CLASS_ID, &PropValue::Binary(guid_bytes(&CALENDAR_SECTION_CLASS_ID))),
            blob(P_CALENDAR_COLOR, &PropValue::I32(-1)),
            blob(P_PARENT_GROUP, &PropValue::Binary(guid_bytes(&group))),
            blob(P_GROUP_NAME, &PropValue::Unicode(group_name.to_owned())),
            blob(P_ORDINAL, &PropValue::Binary(ordinal)),
        ];
        match remote {
            SharedRef::Primary { sharer_abeid } => {
                overlay.push(blob(P_FLAGS, &PropValue::I32(0)));
                overlay.push(blob(P_ADDRESS_BOOK_EID, &PropValue::Binary(sharer_abeid.clone())));
                overlay.push(blob(P_ADDRESS_BOOK_STORE_EID, &PropValue::Binary(self.identity().store_entry_id())));
            }
            SharedRef::Secondary { store_entry_id, folder_entry_id } => {
                overlay.push(blob(P_FLAGS, &PropValue::I32(FLAG_SHARED_IN)));
                overlay.push(blob(P_ENTRY_ID, &PropValue::Binary(folder_entry_id.clone())));
                overlay.push(blob(P_RECORD_KEY, &PropValue::Binary(folder_entry_id.clone())));
                overlay.push(blob(P_STORE_ENTRY_ID, &PropValue::Binary(store_entry_id.clone())));
            }
        }
        self.create(SECTION_CALENDAR, name, overlay).await
    }

    async fn create(&self, section: i32, subject: &str, mut overlay: Vec<PropBlob>) -> Option<Node> {
        overlay.push(blob(P_OUTLOOK_TAG, &PropValue::I32(new_outlook_tag())));
        let new = NewMessage {
            item_class: NODE_CLASS.to_owned(),
            subject: subject.to_owned(),
            associated: true,
            props: serde_json::json!({}),
            overlay,
            ..Default::default()
        };
        let item = self.state.store.create_message(self.acct.id, self.folder, new).await.ok()?;
        let argb = self.argb_id(false).await;
        self.node(&item, argb).await.filter(|n| n.section() == section)
    }

    /// Replaces properties and/or the subject of a node; returns the node as stored.
    pub async fn update(&self, item: i64, subject: Option<&str>, set: &[(u16, PropValue)]) -> Option<Node> {
        self.update_in(item, SECTION_CALENDAR, subject, set).await
    }

    /// [`Nodes::update`] for a node of any section. `FolderTreeData.OnBeforeSave` gives the node a new outlook tag on every save.
    pub async fn update_in(&self, item: i64, section: i32, subject: Option<&str>, set: &[(u16, PropValue)]) -> Option<Node> {
        let mut overlay_set: Vec<PropBlob> = set.iter().map(|(id, v)| blob(*id, v)).collect();
        overlay_set.push(blob(P_OUTLOOK_TAG, &PropValue::I32(new_outlook_tag())));
        let up = MessageUpdate { subject: subject.map(str::to_owned), overlay_set, ..Default::default() };
        self.state.store.update_message(self.acct.id, item, up).await.ok()?;
        self.by_item_in(item, section).await
    }

    /// Gives a node of the section a new ordinal (`FolderTreeData.SetNodeOrdinal`) and, with `name`, a new subject.
    pub async fn set_ordinal(&self, item: i64, section: i32, name: Option<&str>, ordinal: Vec<u8>) -> Option<Node> {
        self.update_in(item, section, name, &[(P_ORDINAL, PropValue::Binary(ordinal))]).await
    }

    pub async fn set_color(&self, item: i64, color: i32) -> Option<Node> {
        self.update(item, None, &[(P_CALENDAR_COLOR, PropValue::I32(color))]).await
    }

    pub async fn set_argb_color(&self, item: i64, argb: i32) -> Option<Node> {
        let id = self.argb_id(true).await;
        if id == 0 {
            return None;
        }
        self.update(item, None, &[(id, PropValue::I32(argb))]).await
    }

    pub async fn move_entry(&self, item: i64, group: Uuid, group_name: &str, ordinal: Vec<u8>) -> Option<Node> {
        self.update(
            item,
            None,
            &[(P_PARENT_GROUP, PropValue::Binary(guid_bytes(&group))), (P_GROUP_NAME, PropValue::Unicode(group_name.to_owned())), (P_ORDINAL, PropValue::Binary(ordinal))],
        )
        .await
    }

    pub async fn delete(&self, item: i64) -> bool {
        self.state.store.delete_item(self.acct.id, item).await.is_ok()
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn ordinals_sort_between_neighbours() {
        let first = ordinal_between(None, None).unwrap();
        assert_eq!(first, vec![127]);
        let second = ordinal_between(Some(&first), None).unwrap();
        assert!(second > first);
        let mid = ordinal_between(Some(&first), Some(&second)).unwrap();
        assert!(first < mid && mid < second, "{first:?} {mid:?} {second:?}");
        assert!(ordinal_between(Some(&second), Some(&first)).is_none());
        let tight = ordinal_between(Some(&[5]), Some(&[6])).unwrap();
        assert!(tight.as_slice() > &[5][..] && tight.as_slice() < &[6][..]);
    }

    #[test]
    fn folder_entry_ids_round_trip() {
        let id = MailboxIdentity::new(1, "a@x.test", "A", "h.x.test");
        let eid = id.folder_entry_id(fid_for_folder_row(42));
        assert_eq!(folder_row_of_entry_id(&eid), Some(42));
        assert_eq!(folder_row_of_entry_id(&eid[1..]), None);
    }
}
