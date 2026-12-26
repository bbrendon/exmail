//! User configuration objects: GetUserConfiguration, CreateUserConfiguration, UpdateUserConfiguration,
//! DeleteUserConfiguration.
//!
//! Exchange stores a user configuration as an associated message `IPM.Configuration.<name>` of its folder
//! (`UserConfiguration`): `PidTagRoamingDatatypes` (0x7C06) says which parts exist, the dictionary is the XML document of
//! `ConfigurationDictionary` in 0x7C07, the XML data is 0x7C08 and the binary data 0x7C09. The same messages are what
//! Outlook and OWA (the master category list) read and write. Configurations of older stores (one JSON setting per
//! mailbox, folder and name) are still read, and moved into a message when they are changed.

use super::{close, message, open, require};
use crate::{
    Ctx, access,
    error::{EwsError, R},
    ids::{self, Kind},
    render::resolve_folder,
    xml::{NS_T, Node, Out},
};
use base64::Engine as _;
use ex_store::{Folder, FolderRole, WorkingHours};
use serde_json::{Value, json};

const DICTIONARY_TYPES: &[&str] = &["DateTime", "Boolean", "Byte", "String", "Integer32", "UnsignedInteger32", "Integer64", "UnsignedInteger64", "StringArray", "ByteArray"];

/// Exchange `UserConfigurationManager.IsValidName`: letters, digits and dots, shorter than 237 characters,
/// not starting with `IPM.Configuration`.
fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() < 237 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.') && !name.to_ascii_lowercase().starts_with("ipm.configuration")
}

/// The `WorkHours` configuration of the Calendar folder is the mailbox's working hours (the XML stream of its
/// `IPM.Configuration.WorkHours` message), not a free-form setting.
fn is_work_hours(folder: &Folder, name: &str) -> bool {
    folder.role() == Some(FolderRole::Calendar) && name.eq_ignore_ascii_case("WorkHours")
}

/// The XML document of a request, as working hours.
fn work_hours_of(xml: Option<&str>) -> R<WorkingHours> {
    let bytes = xml.and_then(super::items::b64_decode).ok_or_else(|| EwsError::msg("ErrorInvalidValueForProperty", "The value of the property is invalid."))?;
    // TODO(live): the original stores any stream; one that is not a version 1 working hours document is refused here.
    WorkingHours::parse_xml(&bytes).ok_or_else(|| EwsError::msg("ErrorInvalidValueForProperty", "The value of the property is invalid."))
}


// ------------------------------------------------------------------ the stored form
// Lives in `ex_store::userconfig` (the shell cmdlets read and write the same configurations).

use ex_store::userconfig::{self as uc, Stored};
use uc::{T_DICTIONARY, T_STREAM, T_XML};

impl From<uc::Error> for EwsError {
    fn from(e: uc::Error) -> Self {
        match e {
            uc::Error::BadValue => bad_value(),
            uc::Error::NotStorable => not_storable(),
            uc::Error::Store(e) => e.into(),
        }
    }
}

fn bad_value() -> EwsError {
    EwsError::msg("ErrorInvalidValueForProperty", "The value of the property is invalid.")
}

fn not_storable() -> EwsError {
    EwsError::msg("ErrorInvalidOperation", "The property is not valid for this operation.")
}

/// What the stored form needs of its caller: a store and the mailbox (an operation's `Ctx`).
trait Env {
    fn store(&self) -> &ex_store::Store;
    fn aid(&self) -> i64;
}

impl Env for Ctx {
    fn store(&self) -> &ex_store::Store {
        Ctx::store(self)
    }
    fn aid(&self) -> i64 {
        Ctx::aid(self)
    }
}

async fn find_message(ctx: &impl Env, folder: &Folder, name: &str) -> R<Option<ex_store::Item>> {
    Ok(uc::find_message(ctx.store(), ctx.aid(), folder, name).await?)
}

async fn load(ctx: &impl Env, folder: &Folder, name: &str) -> R<Option<Stored>> {
    Ok(uc::load(ctx.store(), ctx.aid(), folder, name).await?)
}

async fn save(ctx: &impl Env, folder: &Folder, name: &str, cfg: &Stored) -> R<()> {
    Ok(uc::save(ctx.store(), ctx.aid(), folder, name, cfg).await?)
}

use uc::{json_only, key};

fn child<'a>(n: &'a Node, name: &str) -> Option<&'a Node> {
    n.children.iter().find(|c| c.name == name)
}

/// The `UserConfigurationName` element: its name and the folder it names.
async fn target<'a>(ctx: &Ctx, n: &'a Node, need: u32) -> R<(Ctx, Folder, String, &'a Node)> {
    let name = n.attr("Name").unwrap_or_default().to_owned();
    if !valid_name(&name) {
        return Err(EwsError::msg("ErrorInvalidValueForProperty", "The user configuration name is invalid.  The name must be fewer than 237 characters, can contain only the characters \"A-Z\", \"a-z\", \"0-9\", and \".\", and must not start with \"IPM.Configuration\"."));
    }
    let f = n.children.iter().find(|c| matches!(c.name.as_str(), "DistinguishedFolderId" | "FolderId")).ok_or_else(|| EwsError::new("ErrorInvalidFolderId"))?;
    let (ctx, folder) = resolve_folder(ctx, f, need).await?;
    Ok((ctx, folder, name, n))
}

fn dictionary_object(n: &Node) -> R<Value> {
    let ty = n.t_text("Type").unwrap_or_default();
    if !DICTIONARY_TYPES.contains(&ty) {
        return Err(EwsError::msg("ErrorInvalidValueForProperty", "The value of the property is invalid."));
    }
    let values: Vec<String> = n.all(NS_T, "Value").map(|v| v.trimmed().to_owned()).collect();
    let bad = match ty {
        "Boolean" => values.first().is_none_or(|v| crate::xml::parse_bool(v).is_none()),
        "Byte" => values.first().is_none_or(|v| v.parse::<u8>().is_err()),
        "Integer32" => values.first().is_none_or(|v| v.parse::<i32>().is_err()),
        "UnsignedInteger32" => values.first().is_none_or(|v| v.parse::<u32>().is_err()),
        "Integer64" => values.first().is_none_or(|v| v.parse::<i64>().is_err()),
        "UnsignedInteger64" => values.first().is_none_or(|v| v.parse::<u64>().is_err()),
        "ByteArray" => values.first().is_none_or(|v| super::items::b64_decode(v).is_none()),
        _ => false,
    };
    if bad {
        return Err(EwsError::msg("ErrorInvalidValueForProperty", "The value of the property is invalid."));
    }
    Ok(json!({"type": ty, "values": values}))
}

fn write_dictionary_object(o: &mut Out, tag: &str, v: &Value) {
    o.start(tag, &[]);
    o.el("t:Type", v["type"].as_str().unwrap_or("String"));
    for s in v["values"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        o.el("t:Value", s);
    }
    o.end(tag);
}

/// The settings given in an `m:UserConfiguration` element, with dictionary keys deduplicated.
/// Dictionary entries (key, value), XML data and binary data given in a request.
type Given = (Option<Vec<(Value, Value)>>, Option<String>, Option<String>);

fn parse_config(n: &Node) -> R<Given> {
    if child(n, "ItemId").is_some() {
        return Err(EwsError::msg("ErrorInvalidOperation", "ItemId cannot be specified when creating or updating a user configuration."));
    }
    let dict = match child(n, "Dictionary") {
        Some(d) => {
            let mut v: Vec<(Value, Value)> = Vec::new();
            for e in d.all(NS_T, "DictionaryEntry") {
                let k = dictionary_object(e.t("DictionaryKey").ok_or_else(|| EwsError::new("ErrorInvalidValueForProperty"))?)?;
                if v.iter().any(|(x, _)| *x == k) {
                    return Err(EwsError::msg("ErrorInvalidValueForProperty", "The key already exists in the dictionary."));
                }
                let val = e.t("DictionaryValue").map(dictionary_object).transpose()?.unwrap_or(Value::Null);
                v.push((k, val));
            }
            Some(v)
        }
        None => None,
    };
    let data = |name: &str| -> R<Option<String>> {
        child(n, name)
            .map(|c| {
                let t = c.trimmed().to_owned();
                super::items::b64_decode(&t).map(|_| t).ok_or_else(|| EwsError::msg("ErrorInvalidValueForProperty", "The value of the property is invalid."))
            })
            .transpose()
    };
    Ok((dict, data("XmlData")?, data("BinaryData")?))
}

pub async fn get_user_configuration(ctx: &Ctx, req: &Node) -> R<String> {
    get_configuration(ctx, req, false).await
}

/// Like GetUserConfiguration for the
/// dictionary only (no ItemId, XmlData or BinaryData) and only of the pairs in `UserConfigurationNameType.AllowGetConfigurations`
/// (`root` / `OWA.UserOptions`).
pub async fn get_specific_user_configuration(ctx: &Ctx, req: &Node) -> R<String> {
    get_configuration(ctx, req, true).await
}

async fn get_configuration(ctx: &Ctx, req: &Node, specific: bool) -> R<String> {
    let op = if specific { "GetSpecificUserConfiguration" } else { "GetUserConfiguration" };
    let mut o = Out::new();
    open(&mut o, op);
    let r: R<String> = async {
        let n = child(req, "UserConfigurationName").ok_or_else(|| EwsError::new("ErrorInvalidRequest"))?;
        let props = child(req, "UserConfigurationProperties").map(|p| p.trimmed().to_owned()).unwrap_or_else(|| "All".into());
        if specific {
            // CoreResources ErrorInvalidSpecificUserConfigurationType / Folder / FolderNamePair, all ErrorInvalidRequest.
            if props != "Dictionary" {
                return Err(EwsError::msg("ErrorInvalidRequest", "Only support dictionary type of user configuration in get and update specific user configuration operations."));
            }
            let folder = n.children.first().filter(|f| f.name == "DistinguishedFolderId").ok_or_else(|| EwsError::msg("ErrorInvalidRequest", "The folder is invalid, only well-known folders are supported for specific user configuration."))?;
            if folder.attr("Id") != Some("root") || n.attr("Name") != Some("OWA.UserOptions") {
                return Err(EwsError::msg("ErrorInvalidRequest", "The specific folder and user configuration name pair is not supported."));
            }
        }
        let all = props == "All";
        let wants = |w: &str| all || props.split_whitespace().any(|p| p == w);
        let (ctx, folder, name, name_node) = target(ctx, n, access::need::READ).await?;
        let not_found = || EwsError::msg("ErrorItemNotFound", format!("The specified object was not found in the store., The configuration object was not found. Name = {name}."));
        let cfg = if is_work_hours(&folder, &name) {
            let w = ctx.store().working_hours(ctx.aid()).await?;
            if w.is_default {
                return Err(not_found());
            }
            Stored { item: find_message(&ctx, &folder, &name).await?.map(|i| i.id), types: T_XML, dictionary: Vec::new(), xml: w.to_xml().into_bytes(), binary: Vec::new(), rev: 1 }
        } else {
            load(&ctx, &folder, &name).await?.ok_or_else(not_found)?
        };
        let mut x = Out::new();
        x.start("m:UserConfiguration", &[]);
        x.start("t:UserConfigurationName", &[("Name", &name)]);
        for c in &name_node.children {
            let tag = format!("t:{}", c.name);
            x.empty(&tag, &c.attrs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>());
        }
        x.end("t:UserConfigurationName");
        if wants("Id") && !specific {
            x.empty("t:ItemId", &[("Id", &ids::encode(&ctx.ids, Kind::Item, cfg.item.unwrap_or(folder.id), &[])), ("ChangeKey", &ids::change_key(&ctx.ids.guid, Kind::Item, cfg.rev))]);
        }
        // A part is answered when the configuration has that type
        // and the part holds data.
        let has = |t: i32| cfg.types & t != 0;
        if wants("Dictionary") && has(T_DICTIONARY) && !cfg.dictionary.is_empty() {
            x.start("t:Dictionary", &[]);
            for (k, v) in &cfg.dictionary {
                x.start("t:DictionaryEntry", &[]);
                write_dictionary_object(&mut x, "t:DictionaryKey", k);
                if !v.is_null() {
                    write_dictionary_object(&mut x, "t:DictionaryValue", v);
                }
                x.end("t:DictionaryEntry");
            }
            x.end("t:Dictionary");
        }
        if wants("XmlData") && !specific && has(T_XML) && !cfg.xml.is_empty() {
            x.el("t:XmlData", &base64::engine::general_purpose::STANDARD.encode(&cfg.xml));
        }
        if wants("BinaryData") && !specific && has(T_STREAM) && !cfg.binary.is_empty() {
            x.el("t:BinaryData", &base64::engine::general_purpose::STANDARD.encode(&cfg.binary));
        }
        x.end("m:UserConfiguration");
        Ok(x.finish())
    }
    .await;
    message(&mut o, &format!("{op}ResponseMessage"), r);
    close(&mut o, op);
    Ok(o.finish())
}

pub async fn create_user_configuration(ctx: &Ctx, req: &Node) -> R<String> {
    let mut o = Out::new();
    open(&mut o, "CreateUserConfiguration");
    let r: R<String> = async {
        let uc = child(req, "UserConfiguration").ok_or_else(|| EwsError::new("ErrorInvalidRequest"))?;
        let n = child(uc, "UserConfigurationName").ok_or_else(|| EwsError::new("ErrorInvalidRequest"))?;
        let (dict, xml, bin) = parse_config(uc)?;
        let (ctx, folder, name, _) = target(ctx, n, access::need::CREATE).await?;
        if is_work_hours(&folder, &name) {
            if !ctx.store().working_hours(ctx.aid()).await?.is_default {
                return Err(EwsError::msg("ErrorItemSave", "The user configuration already exists in the specified folder."));
            }
            ctx.store().set_working_hours(ctx.aid(), &work_hours_of(xml.as_deref())?).await?;
            return Ok(String::new());
        }
        if load(&ctx, &folder, &name).await?.is_some() {
            return Err(EwsError::msg("ErrorItemSave", "The user configuration already exists in the specified folder."));
        }
        let cfg = Stored {
            item: None,
            types: T_STREAM | T_XML | T_DICTIONARY,
            dictionary: dict.unwrap_or_default(),
            xml: xml.as_deref().and_then(super::items::b64_decode).unwrap_or_default(),
            binary: bin.as_deref().and_then(super::items::b64_decode).unwrap_or_default(),
            rev: 0,
        };
        save(&ctx, &folder, &name, &cfg).await?;
        Ok(String::new())
    }
    .await;
    message(&mut o, "CreateUserConfigurationResponseMessage", r);
    close(&mut o, "CreateUserConfiguration");
    Ok(o.finish())
}

pub async fn update_user_configuration(ctx: &Ctx, req: &Node) -> R<String> {
    let mut o = Out::new();
    open(&mut o, "UpdateUserConfiguration");
    let r: R<String> = async {
        let uc = child(req, "UserConfiguration").ok_or_else(|| EwsError::new("ErrorInvalidRequest"))?;
        let n = child(uc, "UserConfigurationName").ok_or_else(|| EwsError::new("ErrorInvalidRequest"))?;
        let (dict, xml, bin) = parse_config(uc)?;
        let (ctx, folder, name, _) = target(ctx, n, access::need::CREATE).await?;
        if is_work_hours(&folder, &name) {
            if ctx.store().working_hours(ctx.aid()).await?.is_default {
                return Err(EwsError::new("ErrorItemNotFound"));
            }
            if xml.is_some() {
                ctx.store().set_working_hours(ctx.aid(), &work_hours_of(xml.as_deref())?).await?;
            }
            return Ok(String::new());
        }
        // Lab: an update of a missing configuration says which one (OWA asks this of `OWA.ViewStateConfiguration` in a new mailbox).
        let mut cfg = load(&ctx, &folder, &name).await?.ok_or_else(|| EwsError::msg("ErrorItemNotFound", format!("The specified object was not found in the store., The configuration object was not found. Name = {name}.")))?;
        let missing = |what: &str| EwsError::msg("ErrorItemSavePropertyError", format!("The {what} property doesn't exist on the specified user configuration."));
        // OWA's request type
        // (`UpdateUserConfigurationOwaRequest`, `replaceDictionary = false` -> `UpdateDictionary`) changes the given keys only, and
        // an empty dictionary changes nothing; `ex-owa` marks its requests with the attribute.
        let merge = req.attr("OwaRequest") == Some("true");
        if let Some(given) = dict.filter(|d| !merge || !d.is_empty()) {
            if cfg.types & T_DICTIONARY == 0 {
                return Err(missing("Dictionary"));
            }
            if !merge {
                cfg.dictionary = Vec::new();
            }
            for (gk, gv) in given {
                match cfg.dictionary.iter_mut().find(|(k, _)| *k == gk) {
                    Some(slot) => slot.1 = gv,
                    None => cfg.dictionary.push((gk, gv)),
                }
            }
        }
        if let Some(x) = &xml {
            if cfg.types & T_XML == 0 {
                return Err(missing("XmlData"));
            }
            cfg.xml = super::items::b64_decode(x).unwrap_or_default();
        }
        if let Some(b) = &bin {
            if cfg.types & T_STREAM == 0 {
                return Err(missing("BinaryData"));
            }
            cfg.binary = super::items::b64_decode(b).unwrap_or_default();
        }
        save(&ctx, &folder, &name, &cfg).await?;
        Ok(String::new())
    }
    .await;
    message(&mut o, "UpdateUserConfigurationResponseMessage", r);
    close(&mut o, "UpdateUserConfiguration");
    Ok(o.finish())
}

pub async fn delete_user_configuration(ctx: &Ctx, req: &Node) -> R<String> {
    let mut o = Out::new();
    open(&mut o, "DeleteUserConfiguration");
    let r: R<String> = async {
        let n = require(child(req, "UserConfigurationName"), "UserConfigurationName")?;
        let (ctx, folder, name, _) = target(ctx, n, access::need::CREATE).await?;
        let k = key(&folder, &name);
        if is_work_hours(&folder, &name) {
            let found = find_message(&ctx, &folder, ex_store::WORK_HOURS_CLASS.trim_start_matches("IPM.Configuration.")).await?;
            let item = found.ok_or_else(|| EwsError::new("ErrorItemNotFound"))?;
            ctx.store().soft_delete_item(ctx.aid(), item.id).await?;
            return Ok(String::new());
        }
        let message = if json_only(&folder, &name) { None } else { find_message(&ctx, &folder, &name).await? };
        let legacy = ctx.store().get_config(ctx.aid(), &k).await?.is_some();
        if message.is_none() && !legacy {
            return Err(EwsError::new("ErrorItemNotFound"));
        }
        if let Some(m) = message {
            ctx.store().soft_delete_item(ctx.aid(), m.id).await?;
        }
        if legacy {
            ctx.store().set_config(ctx.aid(), &k, None).await?;
        }
        Ok(String::new())
    }
    .await;
    message(&mut o, "DeleteUserConfigurationResponseMessage", r);
    close(&mut o, "DeleteUserConfiguration");
    Ok(o.finish())
}

// ------------------------------------------------------------------ the options of OWA (`OWA.UserOptions`)
// The functions live in `ex_store::userconfig`.
pub use uc::{mailbox_option, mailbox_option_entries, remove_mailbox_options, set_mailbox_options};

/// The XML data of the Inbox configuration `name` (empty when it does not exist): the stream of the `IPM.Configuration.<name>`
/// message, as `UserConfigurationHelper.GetFolderConfiguration(session, inbox, name, XML)` reads it.
pub(crate) async fn read_inbox_xml(ctx: &Ctx, name: &str) -> R<Vec<u8>> {
    let folder = ctx.store().folder_by_role(ctx.aid(), FolderRole::Inbox).await?;
    Ok(load(ctx, &folder, name).await?.map(|c| c.xml).unwrap_or_default())
}

/// Saves the XML data of the Inbox configuration `name`, creating the configuration (XML only) when it does not exist.
pub(crate) async fn write_inbox_xml(ctx: &Ctx, name: &str, xml: &[u8]) -> R<()> {
    let folder = ctx.store().folder_by_role(ctx.aid(), FolderRole::Inbox).await?;
    let mut cfg = load(ctx, &folder, name).await?.unwrap_or(Stored { item: None, types: T_XML, dictionary: Vec::new(), xml: Vec::new(), binary: Vec::new(), rev: 0 });
    cfg.xml = xml.to_vec();
    cfg.types |= T_XML;
    save(ctx, &folder, name, &cfg).await
}

// ------------------------------------------------------------------ dictionaries of a folder's configuration

pub use uc::{folder_config_entries, set_folder_config_entries};

/// A Boolean entry of the dictionary configuration `name` of the Inbox (`UserConfigurationTypes.Dictionary`), for the
/// features outside EWS that keep a switch there. `None` when the configuration or the entry does not exist.
pub async fn inbox_dictionary_bool(store: &ex_store::Store, account_id: i64, name: &str, key: &str) -> Option<bool> {
    let folder = store.folder_by_role(account_id, FolderRole::Inbox).await.ok()?;
    let cfg = uc::load(store, account_id, &folder, name).await.ok()??;
    let (_, v) = cfg.dictionary.iter().find(|(k, _)| k["values"][0].as_str() == Some(key))?;
    v["values"][0].as_str().and_then(|t| crate::xml::parse_bool(&t.to_ascii_lowercase()))
}

/// Sets a Boolean entry of the Inbox's dictionary configuration `name`, creating the configuration when needed.
pub async fn set_inbox_dictionary_bool(store: &ex_store::Store, account_id: i64, name: &str, key: &str, value: bool) -> R<()> {
    let folder = store.folder_by_role(account_id, FolderRole::Inbox).await?;
    let mut cfg = uc::load(store, account_id, &folder, name).await?.unwrap_or(Stored { item: None, types: T_DICTIONARY, dictionary: Vec::new(), xml: Vec::new(), binary: Vec::new(), rev: 0 });
    let (k, v) = (json!({"type": "String", "values": [key]}), json!({"type": "Boolean", "values": [if value { "true" } else { "false" }]}));
    match cfg.dictionary.iter_mut().find(|(k0, _)| k0["values"][0].as_str() == Some(key)) {
        Some(slot) => slot.1 = v,
        None => cfg.dictionary.push((k, v)),
    }
    cfg.types |= T_DICTIONARY;
    Ok(uc::save(store, account_id, &folder, name, &cfg).await?)
}
