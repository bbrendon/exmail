//! The master category list, stored the way Exchange stores it: the user configuration `CategoryList`, i.e. the associated
//! message `IPM.Configuration.CategoryList` of the Calendar folder, whose XML document is the `PidTagRoamingXmlStream` property.
//!
//! The same message is what MAPI clients (Outlook) read and write, so the document keeps every attribute and element it does not
//! know (`MasterCategoryListSerializer.SerializeUsingSource` copies them).

use crate::{actions::Answer, ewsjson::Dom};
use ex_http::AppState;
use ex_rules::{
    props::{PropValue, Style},
    wire::Writer,
};
use ex_store::{Account, FolderRole, MessageUpdate, NewMessage, PropBlob};
use serde_json::{Value, json};
use std::sync::OnceLock;
use uuid::Uuid;

/// `MasterCategoryList.MclConfigurationName` as an item class.
pub const CATEGORY_LIST_CLASS: &str = "IPM.Configuration.CategoryList";
/// `PidTagRoamingXmlStream`, binary.
const ROAMING_XML_STREAM: u16 = 0x7C08;
/// `MasterCategoryList.MaxMclXmlSize`.
const MAX_MCL_XML: usize = 524_288;
const XMLNS: &str = "CategoryList.xsd";
/// `Category.MinColor` / `Category.MaxColor`.
const MIN_COLOR: i32 = -1;
const MAX_COLOR: i32 = 24;
const LAST_TIME_USED: [&str; 7] =
    ["lastTimeUsedNotes", "lastTimeUsedJournal", "lastTimeUsedContacts", "lastTimeUsedTasks", "lastTimeUsedCalendar", "lastTimeUsedMail", "lastTimeUsed"];

/// `MasterCategoryListUtils.CreateDefaultCategoriesList` (the English resource strings; the lab's boot answer carries the same six).
pub const DEFAULTS: [(&str, i32); 6] =
    [("Red category", 0), ("Orange category", 1), ("Yellow category", 3), ("Green category", 4), ("Blue category", 7), ("Purple category", 8)];

/// One mailbox at a time reads, seeds and saves the list (`Save` resolves conflicts in Exchange; the lock keeps parallel
/// requests from seeding the defaults twice).
fn lock() -> &'static tokio::sync::Mutex<()> {
    static L: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    L.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// The document of the configuration message.
struct List {
    /// `<categories>`: the root element with its attributes (`default`, `lastSavedTime`, ...) and any foreign children.
    root: Dom,
    /// The id of the configuration message, `None` while it does not exist.
    item: Option<i64>,
}

fn guid_b(g: &Uuid) -> String {
    format!("{{{}}}", g.hyphenated().to_string().to_uppercase())
}

/// `XmlConvert.ToString(date, Utc)`: 7 fractional digits, trailing zeros dropped.
fn xml_now() -> String {
    let now = chrono::Utc::now();
    let frac = format!("{:07}", now.timestamp_subsec_nanos() / 100);
    let frac = frac.trim_end_matches('0');
    let base = now.format("%Y-%m-%dT%H:%M:%S").to_string();
    if frac.is_empty() { format!("{base}Z") } else { format!("{base}.{frac}Z") }
}

fn set_attr(d: &mut Dom, key: &str, value: String) {
    match d.attrs.iter_mut().find(|(k, _)| k == key) {
        Some(a) => a.1 = value,
        None => d.attrs.push((key.to_owned(), value)),
    }
}

fn is_category(d: &Dom) -> bool {
    d.name == "category"
}

/// `Category.Create`: a new category with a new GUID, the usage times set to now.
fn new_category(name: &str, color: i32, rename_on_first_use: bool) -> Dom {
    let mut d = Dom { name: "category".into(), ..Default::default() };
    d.attrs.push(("name".into(), name.to_owned()));
    d.attrs.push(("color".into(), color.to_string()));
    d.attrs.push(("keyboardShortcut".into(), "0".into()));
    d.attrs.push(("renameOnFirstUse".into(), if rename_on_first_use { "1" } else { "0" }.into()));
    d.attrs.push(("guid".into(), guid_b(&Uuid::new_v4())));
    let now = xml_now();
    for k in LAST_TIME_USED {
        d.attrs.push((k.to_owned(), now.clone()));
    }
    d
}

impl List {
    fn empty() -> Self {
        Self { root: Dom { name: "categories".into(), ..Default::default() }, item: None }
    }

    fn categories(&self) -> impl Iterator<Item = &Dom> {
        self.root.children.iter().filter(|c| is_category(c) && c.attr("name").is_some())
    }

    fn find(&self, name: &str) -> Option<usize> {
        // `Category.NameComparer` is `StringComparer.OrdinalIgnoreCase`.
        self.root.children.iter().position(|c| is_category(c) && c.attr("name").is_some_and(|n| n.to_lowercase() == name.to_lowercase()))
    }

    fn count(&self) -> usize {
        self.categories().count()
    }

    /// `MasterCategoryListHelper.GetMasterList`: the categories in document order.
    fn master_list(&self) -> Vec<Value> {
        self.categories().map(|c| json!({"Name": c.attr("name").unwrap_or_default(), "Color": color_of(c)})).collect()
    }

    /// `MasterCategoryList.Add`: refused (the original throws) when the name or the GUID is taken.
    fn add(&mut self, cat: Dom) -> bool {
        let name = cat.attr("name").unwrap_or_default().to_owned();
        let guid = cat.attr("guid").map(str::to_lowercase);
        let dup_guid = guid.as_ref().is_some_and(|g| self.categories().any(|c| c.attr("guid").map(str::to_lowercase).as_ref() == Some(g)));
        if self.find(&name).is_some() || dup_guid {
            return false;
        }
        self.root.children.push(cat);
        true
    }
}

fn color_of(c: &Dom) -> i32 {
    // `CategorySchema.Color` defaults to -1.
    c.attr("color").and_then(|v| v.trim().parse().ok()).unwrap_or(-1)
}

/// `Category` property constraints: a name of 1 to 255 characters without a comma, a colour from -1 to 24.
fn valid_category(name: &str, color: i32) -> bool {
    let n = name.chars().count();
    (1..=255).contains(&n) && !name.contains(',') && (MIN_COLOR..=MAX_COLOR).contains(&color)
}

fn escape(s: &str, out: &mut String, attr: bool) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            '\n' if attr => out.push_str("&#xA;"),
            '\r' if attr => out.push_str("&#xD;"),
            '\t' if attr => out.push_str("&#x9;"),
            c => out.push(c),
        }
    }
}

fn write_dom(d: &Dom, out: &mut String, root: bool) {
    out.push('<');
    out.push_str(&d.name);
    if root {
        out.push_str(" xmlns=\"");
        out.push_str(XMLNS);
        out.push('"');
    }
    for (k, v) in &d.attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        escape(v, out, true);
        out.push('"');
    }
    if d.children.is_empty() && d.text.trim().is_empty() {
        out.push_str("/>");
        return;
    }
    out.push('>');
    escape(d.text.trim(), out, false);
    for c in &d.children {
        write_dom(c, out, false);
    }
    out.push_str("</");
    out.push_str(&d.name);
    out.push('>');
}

fn to_xml(list: &List) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>");
    write_dom(&list.root, &mut out, true);
    out
}

/// The XML of the `PidTagRoamingXmlStream` overlay value (`presence byte, 32-bit length, bytes`).
fn stream_of(blobs: &[PropBlob]) -> Option<Vec<u8>> {
    let b = blobs.iter().find(|b| b.tag >> 16 == u32::from(ROAMING_XML_STREAM))?;
    let len = u32::from_le_bytes(b.value.get(1..5)?.try_into().ok()?) as usize;
    (b.value.first().is_some_and(|p| *p != 0) && b.value.len() == 5 + len).then(|| b.value[5..].to_vec())
}

/// The overlay blob `ex_mapi::pv::to_blob` writes for a binary value.
fn binary_blob(id: u16, bytes: &[u8]) -> PropBlob {
    let mut w = Writer::new();
    PropValue::Binary(bytes.to_vec()).write(&mut w, Style::Nspi);
    PropBlob { tag: (u32::from(id) << 16) | 0x0102, value: w.into_vec() }
}

fn decode_text(bytes: &[u8]) -> Option<String> {
    // The original reads the stream with an XML reader (BOM and UTF-16 aware).
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let le = bytes[0] == 0xFF;
        let units: Vec<u16> = bytes[2..].as_chunks::<2>().0.iter().map(|p| if le { u16::from_le_bytes(*p) } else { u16::from_be_bytes(*p) }).collect();
        return String::from_utf16(&units).ok();
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

/// `MasterCategoryListSerializer.Deserialize`: a document that is not `<categories>` is corrupt, a category without name or
/// GUID is skipped, duplicates (same name or GUID) are dropped.
fn parse(xml: &str) -> Option<Dom> {
    let root = crate::ewsjson::parse_xml(xml).ok()?;
    if root.name != "categories" {
        return None;
    }
    let mut list = List { root: Dom { name: root.name.clone(), attrs: root.attrs.clone(), ..Default::default() }, item: None };
    for c in &root.children {
        if is_category(c) {
            let ok = c.attr("name").is_some_and(|n| !n.is_empty()) && c.attr("guid").is_some_and(|g| Uuid::parse_str(g.trim_matches(['{', '}'])).is_ok());
            if ok {
                list.add(c.clone());
            }
        } else {
            list.root.children.push(c.clone());
        }
    }
    Some(list.root)
}

async fn calendar_folder(state: &AppState, acct: &Account) -> Option<i64> {
    state.store.folder_by_role(acct.id, FolderRole::Calendar).await.ok().map(|f| f.id)
}

async fn load(state: &AppState, acct: &Account) -> Option<List> {
    let folder = calendar_folder(state, acct).await?;
    let items = state.store.items_filtered(acct.id, folder, Some(true)).await.ok()?;
    let Some(item) = items.into_iter().find(|i| i.item_class.eq_ignore_ascii_case(CATEGORY_LIST_CLASS)) else { return Some(List::empty()) };
    let blobs = state.store.item_overlay(acct.id, item.id).await.ok()?;
    let root = stream_of(&blobs).filter(|b| b.len() <= MAX_MCL_XML).and_then(|b| decode_text(&b)).and_then(|t| parse(&t));
    Some(List { root: root.unwrap_or_else(|| List::empty().root), item: Some(item.id) })
}

/// `MasterCategoryList.Save`: writes the document into the configuration message (created on first save).
async fn save(state: &AppState, acct: &Account, list: &mut List) -> bool {
    let Some(folder) = calendar_folder(state, acct).await else { return false };
    set_attr(&mut list.root, "lastSavedTime", xml_now());
    let xml = to_xml(list).into_bytes();
    if xml.len() > MAX_MCL_XML {
        return false;
    }
    let blob = binary_blob(ROAMING_XML_STREAM, &xml);
    match list.item {
        Some(id) => state.store.update_message(acct.id, id, MessageUpdate { overlay_set: vec![blob], ..Default::default() }).await.map(|_| ()).is_ok(),
        None => match state
            .store
            .create_message(
                acct.id,
                folder,
                NewMessage { item_class: CATEGORY_LIST_CLASS.to_owned(), associated: true, props: json!({}), overlay: vec![blob], ..Default::default() },
            )
            .await
        {
            Ok(i) => {
                list.item = Some(i.id);
                true
            }
            Err(_) => false,
        },
    }
}

/// `MasterCategoryListUtils.GetMasterCategoryList`: the list, with the six defaults added and saved when it is empty.
async fn load_seeded(state: &AppState, acct: &Account) -> Option<List> {
    let mut list = load(state, acct).await?;
    if list.count() == 0 {
        for (name, color) in DEFAULTS {
            list.add(new_category(name, color, true));
        }
        save(state, acct, &mut list).await;
    }
    Some(list)
}

fn default_list() -> Vec<Value> {
    DEFAULTS.iter().map(|(n, c)| json!({"Name": n, "Color": c})).collect()
}

/// The `MasterList` of the boot configuration and of `GetMasterCategoryList`: the stored categories, `None` when the mailbox
/// has no Calendar folder (the template's list stays).
pub async fn master_list(state: &AppState, acct: &Account) -> Option<Vec<Value>> {
    let _g = lock().lock().await;
    Some(load_seeded(state, acct).await?.master_list())
}

fn answer(master: Vec<Value>) -> Value {
    json!({"ResponseCode": "NoError", "ResponseClass": "Success", "ErrorCode": 0, "WasSuccessful": true, "DefaultList": default_list(), "MasterList": master})
}

/// `UpdateMasterCategoryList`: removes, adds and recolours categories (in that order) and saves when anything changed.
// An added category whose name exists is skipped; a recolour of an
// unknown name is skipped; names and colours the category schema refuses make the original throw (a fault here).
pub async fn update(state: &AppState, acct: &Account, req: &Value) -> Answer {
    let w = &req["request"];
    let strings = |k: &str| -> Option<Vec<String>> { w[k].as_array().map(|a| a.iter().map(|s| s.as_str().unwrap_or_default().to_owned()).collect()) };
    let cats = |k: &str| -> Option<Vec<(String, i32)>> {
        w[k].as_array().map(|a| a.iter().map(|c| (c["Name"].as_str().unwrap_or_default().to_owned(), c["Color"].as_i64().unwrap_or(0) as i32)).collect())
    };
    let _g = lock().lock().await;
    let Some(mut list) = load_seeded(state, acct).await else {
        return Answer::Fault("ServiceInvalidOperationException", "The operation is not valid for the current state of the object.");
    };
    let mut changed = false;
    if let Some(names) = strings("RemoveCategoryList") {
        for n in names {
            if let Some(i) = list.find(&n) {
                list.root.children.remove(i);
                changed = true;
            }
        }
    }
    if let Some(add) = cats("AddCategoryList") {
        for (name, color) in add {
            let name = name.trim().to_owned();
            if list.find(&name).is_some() {
                continue;
            }
            if !valid_category(&name, color) {
                return Answer::Fault("ServiceArgumentException", "The request is invalid.");
            }
            changed |= list.add(new_category(&name, color, false));
        }
    }
    if let Some(change) = cats("ChangeCategoryColorList") {
        for (name, color) in change {
            let Some(i) = list.find(&name) else { continue };
            if !(MIN_COLOR..=MAX_COLOR).contains(&color) {
                return Answer::Fault("ServiceArgumentException", "The request is invalid.");
            }
            if color_of(&list.root.children[i]) != color {
                set_attr(&mut list.root.children[i], "color", color.to_string());
                changed = true;
            }
        }
    }
    if changed && !save(state, acct, &mut list).await {
        return Answer::Fault("ServiceInvalidOperationException", "The operation is not valid for the current state of the object.");
    }
    // The answer is read back from the stored list (`GetMasterCategoryListType`).
    Answer::Json(answer(list.master_list()))
}

/// One category of the master list, for the `/mail/` client (`ex-webmail`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MasterCategory {
    pub name: String,
    /// -1 (none) or a preset 0..=24.
    pub color: i32,
    /// The category's GUID as stored (`{...}`).
    pub guid: String,
}

/// A change of the master list by the `/mail/` client.
pub enum ListChange {
    Add { name: String, color: i32 },
    Recolor { name: String, color: i32 },
    Remove { name: String },
}

/// Why a [`ListChange`] was not made.
#[derive(Debug, PartialEq, Eq)]
pub enum ListError {
    /// No Calendar folder (nowhere to keep the list), or the save failed.
    Unavailable,
    /// The name or colour breaks the `Category` constraints (`valid_category`).
    Invalid,
    /// Add: the name is taken (`Category.NameComparer`, case-insensitive).
    Exists,
    /// Recolor / Remove: no category of that name.
    NotFound,
}

fn categories_of(list: &List) -> Vec<MasterCategory> {
    list.categories()
        .map(|c| MasterCategory { name: c.attr("name").unwrap_or_default().to_owned(), color: color_of(c), guid: c.attr("guid").unwrap_or_default().to_owned() })
        .collect()
}

/// The master list (seeded with the six defaults when empty, as [`master_list`]), with the GUIDs. `None` without a
/// Calendar folder.
pub async fn master_categories(state: &AppState, acct: &Account) -> Option<Vec<MasterCategory>> {
    let _g = lock().lock().await;
    Some(categories_of(&load_seeded(state, acct).await?))
}

/// One change of the master list with the checks of `UpdateMasterCategoryList` (same storage, lock and document
/// handling); the list as saved.
pub async fn change_master_list(state: &AppState, acct: &Account, change: ListChange) -> Result<Vec<MasterCategory>, ListError> {
    let _g = lock().lock().await;
    let mut list = load_seeded(state, acct).await.ok_or(ListError::Unavailable)?;
    match change {
        ListChange::Add { name, color } => {
            let name = name.trim().to_owned();
            if !valid_category(&name, color) {
                return Err(ListError::Invalid);
            }
            if !list.add(new_category(&name, color, false)) {
                return Err(ListError::Exists);
            }
        }
        ListChange::Recolor { name, color } => {
            let i = list.find(&name).ok_or(ListError::NotFound)?;
            if !(MIN_COLOR..=MAX_COLOR).contains(&color) {
                return Err(ListError::Invalid);
            }
            if color_of(&list.root.children[i]) == color {
                return Ok(categories_of(&list));
            }
            set_attr(&mut list.root.children[i], "color", color.to_string());
        }
        ListChange::Remove { name } => {
            let i = list.find(&name).ok_or(ListError::NotFound)?;
            list.root.children.remove(i);
        }
    }
    if !save(state, acct, &mut list).await {
        return Err(ListError::Unavailable);
    }
    Ok(categories_of(&list))
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn foreign_attributes_and_elements_survive_a_round_trip() {
        let xml = "<?xml version=\"1.0\" encoding=\"utf-8\"?><categories xmlns=\"CategoryList.xsd\" default=\"Red\" lastSavedTime=\"2026-01-01T00:00:00Z\" outlook=\"x\">\
            <category name=\"Red\" color=\"0\" guid=\"{9DB5B2A8-0000-0000-0000-000000000001}\" outlookExtra=\"keep\"><note>hello</note></category><vendor a=\"1\"/></categories>";
        let root = parse(xml).unwrap();
        let list = List { root, item: Some(1) };
        let out = to_xml(&list);
        assert!(out.contains("outlook=\"x\"") && out.contains("outlookExtra=\"keep\"") && out.contains("<note>hello</note>") && out.contains("<vendor a=\"1\"/>"), "{out}");
        assert_eq!(list.master_list(), vec![json!({"Name": "Red", "Color": 0})]);
    }

    #[test]
    fn names_compare_ignoring_case_and_bad_input_is_refused() {
        let mut l = List::empty();
        assert!(l.add(new_category("Project", 2, false)));
        assert!(!l.add(new_category("PROJECT", 2, false)));
        assert!(!valid_category("a,b", 1) && !valid_category("", 1) && !valid_category("x", 25) && valid_category("x", -1));
        assert!(parse("<notcategories/>").is_none());
    }
}
