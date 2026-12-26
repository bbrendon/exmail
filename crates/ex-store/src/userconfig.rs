//! User configuration objects of a mailbox, below every protocol: the stored form (an associated message
//! `IPM.Configuration.<name>` of a folder) and the `ConfigurationDictionary` codec. EWS (`GetUserConfiguration`...), OWA, and the
//! shell cmdlets that keep their settings in a dictionary (`Get/Set-MailboxCalendarConfiguration`...) all go through here.
//!
//! Exchange stores a user configuration as an associated message `IPM.Configuration.<name>` of its folder
//! (`UserConfiguration`): `PidTagRoamingDatatypes` (0x7C06) says which parts exist, the dictionary is the XML document of
//! `ConfigurationDictionary` in 0x7C07, the XML data is 0x7C08 and the binary data 0x7C09. The same messages are what
//! Outlook and OWA (the master category list) read and write. Configurations of older stores (one JSON setting per
//! mailbox, folder and name) are still read, and moved into a message when they are changed.
//!
//! The overlay blobs are written with `ex_rules::props` exactly as `to_blob`/`from_blobs` do (ex-mapi sits above
//! this crate; its test `userconfig_blobs_equal_the_store_form` compares the bytes).

use crate::{Folder, FolderRole, MessageUpdate, NewMessage, PropBlob, Store};
use base64::Engine as _;
use ex_rules::props::{PropTag, PropValue, Style};
use ex_rules::wire::{Reader, Writer};
use serde_json::{Value, json};

/// Why a dictionary cannot be stored.
#[derive(Debug)]
pub enum Error {
    /// A value of the dictionary is not valid (`ErrorInvalidValueForProperty` of EWS).
    BadValue,
    /// The value cannot be stored (`CheckSupportedType`; `ErrorInvalidOperation` of EWS).
    NotStorable,
    Store(crate::Error),
}

impl From<crate::Error> for Error {
    fn from(e: crate::Error) -> Self {
        Self::Store(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

fn bad_value() -> Error {
    Error::BadValue
}

fn not_storable() -> Error {
    Error::NotStorable
}

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let clean: String = s.split_whitespace().collect();
    base64::engine::general_purpose::STANDARD.decode(clean).ok()
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

/// The mailbox configuration that holds the options of OWA (`UserOptions.ConfigurationName`, a dictionary in the
/// configuration folder = the root folder here). OWA and EWS clients see the same entries.
pub const OWA_USER_OPTIONS: &str = "OWA.UserOptions";

/// `UserConfigurationTypes`.
pub const T_STREAM: i32 = 1;
pub const T_XML: i32 = 2;
pub const T_DICTIONARY: i32 = 4;
pub const TAG_TYPES: u16 = 0x7C06;
pub const TAG_DICTIONARY: u16 = 0x7C07;
pub const TAG_XML: u16 = 0x7C08;
pub const TAG_STREAM: u16 = 0x7C09;
/// `DateTime.MaxValue` in ticks.
pub const MAX_TICKS: i64 = 3_155_378_975_999_999_999;
const UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;

/// A configuration as read from its message (or from an older JSON setting).
pub struct Stored {
    /// The configuration message; `None` while only the older JSON setting exists.
    pub item: Option<i64>,
    pub types: i32,
    pub dictionary: Vec<(Value, Value)>,
    pub xml: Vec<u8>,
    pub binary: Vec<u8>,
    pub rev: i64,
}

fn b64_bytes(v: &Value) -> Vec<u8> {
    v.as_str().and_then(b64_decode).unwrap_or_default()
}

/// OWA's options (`OWA.UserOptions` of the root folder) stay in the JSON setting: ex-owa, the migration and the birthday
/// calendar read that setting directly.
pub fn json_only(folder: &Folder, name: &str) -> bool {
    folder.role() == Some(FolderRole::Root) && name == OWA_USER_OPTIONS
}

fn class_of(name: &str) -> String {
    format!("IPM.Configuration.{name}")
}

fn bytes_of(blobs: &[PropBlob], id: u16) -> Option<Vec<u8>> {
    match from_blobs(blobs).remove(&id)? {
        PropValue::Binary(b) => Some(b),
        _ => None,
    }
}

pub async fn find_message(store: &Store, aid: i64, folder: &Folder, name: &str) -> Result<Option<crate::Item>> {
    let class = class_of(name);
    Ok(store.items_filtered(aid, folder.id, Some(true)).await?.into_iter().find(|i| i.item_class.eq_ignore_ascii_case(&class)))
}

/// The configuration `name` of a folder: its message, else the older JSON setting.
pub async fn load(store: &Store, aid: i64, folder: &Folder, name: &str) -> Result<Option<Stored>> {
    if !json_only(folder, name)
        && let Some(item) = find_message(store, aid, folder, name).await?
    {
        let blobs = store.item_overlay(aid, item.id).await?;
        let (dict, xml, bin) = (bytes_of(&blobs, TAG_DICTIONARY), bytes_of(&blobs, TAG_XML), bytes_of(&blobs, TAG_STREAM));
        // A message without `PidTagRoamingDatatypes` has the parts it holds.
        let types = match from_blobs(&blobs).remove(&TAG_TYPES) {
            Some(PropValue::I32(t)) => t & 7,
            _ => (i32::from(dict.is_some()) * T_DICTIONARY) | (i32::from(xml.is_some()) * T_XML) | (i32::from(bin.is_some()) * T_STREAM),
        };
        let dictionary = dict.map(|d| dictionary_from_xml(&d)).unwrap_or_default();
        return Ok(Some(Stored { item: Some(item.id), types, dictionary, xml: xml.unwrap_or_default(), binary: bin.unwrap_or_default(), rev: item.modseq }));
    }
    Ok(store.get_config(aid, &key(folder, name)).await?.map(|c| Stored {
        item: None,
        types: T_STREAM | T_XML | T_DICTIONARY,
        dictionary: c["dictionary"].as_array().into_iter().flatten().map(|e| (e["key"].clone(), e["value"].clone())).collect(),
        xml: b64_bytes(&c["xml"]),
        binary: b64_bytes(&c["binary"]),
        rev: c["rev"].as_i64().unwrap_or(0),
    }))
}

/// Writes the configuration into its message (created on the first save; the older JSON setting is dropped then).
pub async fn save(store: &Store, aid: i64, folder: &Folder, name: &str, cfg: &Stored) -> Result<()> {
    if json_only(folder, name) {
        let b64 = |b: &[u8]| if b.is_empty() { Value::Null } else { json!(base64::engine::general_purpose::STANDARD.encode(b)) };
        let v = json!({"dictionary": entries(&cfg.dictionary), "xml": b64(&cfg.xml), "binary": b64(&cfg.binary), "rev": cfg.rev + 1});
        store.set_config(aid, &key(folder, name), Some(&v)).await?;
        return Ok(());
    }
    let bin = |id: u16, b: &[u8]| to_blob(id, &PropValue::Binary(b.to_vec()));
    let mut overlay = vec![to_blob(TAG_TYPES, &PropValue::I32(cfg.types))];
    if !cfg.dictionary.is_empty() {
        overlay.push(bin(TAG_DICTIONARY, dictionary_to_xml(&cfg.dictionary)?.as_bytes()));
    }
    if !cfg.xml.is_empty() {
        overlay.push(bin(TAG_XML, &cfg.xml));
    }
    if !cfg.binary.is_empty() {
        overlay.push(bin(TAG_STREAM, &cfg.binary));
    }
    match cfg.item {
        Some(id) => {
            let mut delete = Vec::new();
            for (id16, empty) in [(TAG_DICTIONARY, cfg.dictionary.is_empty()), (TAG_XML, cfg.xml.is_empty()), (TAG_STREAM, cfg.binary.is_empty())] {
                if empty {
                    delete.push(id16);
                }
            }
            store.update_message(aid, id, MessageUpdate { overlay_set: overlay, overlay_delete: delete, ..Default::default() }).await?;
        }
        None => {
            store.create_message(aid, folder.id, NewMessage { item_class: class_of(name), associated: true, props: json!({}), overlay, ..Default::default() }).await?;
            store.set_config(aid, &key(folder, name), None).await?;
        }
    }
    Ok(())
}

fn datetime_to_binary(v: &str) -> Option<i64> {
    let t = chrono::DateTime::parse_from_rfc3339(v).map(|d| d.with_timezone(&chrono::Utc)).or_else(|_| chrono::NaiveDateTime::parse_from_str(v, "%Y-%m-%dT%H:%M:%S%.f").map(|n| n.and_utc())).ok()?;
    let ticks = t.timestamp().checked_mul(10_000_000)?.checked_add(i64::from(t.timestamp_subsec_nanos() / 100))?.checked_add(UNIX_EPOCH_TICKS)?;
    (0..=MAX_TICKS).contains(&ticks).then_some(ticks)
}

fn datetime_from_binary(b: i64) -> Option<String> {
    let since = (b & 0x3FFF_FFFF_FFFF_FFFF) - UNIX_EPOCH_TICKS;
    let t = chrono::DateTime::from_timestamp(since.div_euclid(10_000_000), (since.rem_euclid(10_000_000) * 100) as u32)?;
    Some(if t.timestamp_subsec_nanos() == 0 { t.format("%Y-%m-%dT%H:%M:%SZ").to_string() } else { t.format("%Y-%m-%dT%H:%M:%S%.fZ").to_string() })
}

fn type_code(ty: &str) -> Option<i32> {
    Some(match ty {
        "Boolean" => 3,
        "Byte" => 6,
        "Integer32" => 9,
        "UnsignedInteger32" => 10,
        "Integer64" => 11,
        "UnsignedInteger64" => 12,
        "String" => 18,
        "DateTime" => 16,
        "ByteArray" | "StringArray" => 1,
        _ => return None,
    })
}

pub fn serialize_object(o: &Value) -> Result<String> {
    if o.is_null() {
        return Ok("0-0".into());
    }
    let ty = o["type"].as_str().unwrap_or("String");
    let values: Vec<&str> = o["values"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let first = values.first().copied().unwrap_or("");
    let code = type_code(ty).ok_or_else(bad_value)?;
    let text = match ty {
        "Boolean" => if parse_bool(first).ok_or_else(bad_value)? { "True" } else { "False" }.to_owned(),
        "Byte" | "Integer32" | "UnsignedInteger32" | "Integer64" | "UnsignedInteger64" => first.trim().trim_start_matches('+').parse::<i128>().map_err(|_| bad_value())?.to_string(),
        "String" => first.to_owned(),
        "DateTime" => datetime_to_binary(first.trim()).ok_or_else(bad_value)?.to_string(),
        "ByteArray" => {
            let b = b64_decode(first.trim()).ok_or_else(bad_value)?;
            // CheckSupportedType: an empty array cannot be stored.
            if b.is_empty() {
                return Err(not_storable());
            }
            format!("6-{}", base64::engine::general_purpose::STANDARD.encode(b))
        }
        "StringArray" => {
            if values.is_empty() {
                return Err(not_storable());
            }
            let mut t = format!("18-{}", values.len());
            for v in &values {
                t.push_str(&format!("-{}-{v}", v.encode_utf16().count()));
            }
            t
        }
        _ => return Err(bad_value()),
    };
    Ok(format!("{code}-{text}"))
}

pub fn deserialize_object(s: &str) -> Option<Value> {
    let (code, rest) = s.split_once('-')?;
    let one = |ty: &str, v: String| json!({"type": ty, "values": [v]});
    Some(match code.trim().parse::<i32>().ok()? {
        0 => (rest == "0").then_some(Value::Null)?,
        3 => {
            let t = rest.trim();
            one("Boolean", if t.eq_ignore_ascii_case("true") { "true" } else if t.eq_ignore_ascii_case("false") { "false" } else { return None }.into())
        }
        6 => one("Byte", rest.parse::<u8>().ok()?.to_string()),
        7 | 9 => one("Integer32", rest.parse::<i32>().ok()?.to_string()),
        8 | 10 => one("UnsignedInteger32", rest.parse::<u32>().ok()?.to_string()),
        11 => one("Integer64", rest.parse::<i64>().ok()?.to_string()),
        12 => one("UnsignedInteger64", rest.parse::<u64>().ok()?.to_string()),
        16 => one("DateTime", datetime_from_binary(rest.parse::<i64>().ok()?)?),
        18 => one("String", rest.to_owned()),
        1 => {
            let (kind, body) = rest.split_once('-')?;
            match kind.parse::<i32>().ok()? {
                6 => one("ByteArray", base64::engine::general_purpose::STANDARD.encode(b64_decode(body)?)),
                18 => {
                    let (count, mut tail) = body.split_once('-').unwrap_or((body, ""));
                    let n: usize = count.parse().ok().filter(|n| *n > 0)?;
                    let mut out = Vec::new();
                    for _ in 0..n {
                        let (len, after) = tail.split_once('-')?;
                        let units: usize = len.parse().ok()?;
                        // The length counts UTF-16 units.
                        let (mut taken, mut end) = (0, 0);
                        for (i, c) in after.char_indices() {
                            if taken >= units {
                                break;
                            }
                            taken += c.len_utf16();
                            end = i + c.len_utf8();
                        }
                        if taken != units {
                            return None;
                        }
                        out.push(after[..end].to_owned());
                        tail = after[end..].strip_prefix('-').unwrap_or(&after[end..]);
                    }
                    json!({"type": "StringArray", "values": out})
                }
                _ => return None,
            }
        }
        _ => return None,
    })
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub fn dictionary_to_xml(entries: &[(Value, Value)]) -> Result<String> {
    let mut x = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><UserConfiguration><Info version=\"Exchange.12\" /><Data>");
    for (k, v) in entries {
        x.push_str(&format!("<e k=\"{}\" v=\"{}\" />", xml_escape(&serialize_object(k)?), xml_escape(&serialize_object(v)?)));
    }
    x.push_str("</Data></UserConfiguration>");
    Ok(x)
}

/// The entries of a stored document (none when it is corrupt).
pub fn dictionary_from_xml(bytes: &[u8]) -> Vec<(Value, Value)> {
    use quick_xml::{Reader, events::Event};
    let text = if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let le = bytes[0] == 0xFF;
        let units: Vec<u16> = bytes[2..].as_chunks::<2>().0.iter().map(|p| if le { u16::from_le_bytes(*p) } else { u16::from_be_bytes(*p) }).collect();
        String::from_utf16(&units).unwrap_or_default()
    } else {
        String::from_utf8_lossy(bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes)).into_owned()
    };
    let mut r = Reader::from_str(&text);
    let mut out: Vec<(Value, Value)> = Vec::new();
    loop {
        match r.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) if e.name().as_ref() == "e" => {
                let (mut k, mut v) = (None, None);
                for a in e.attributes().flatten() {
                    let val = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map(|c| c.into_owned()).unwrap_or_default();
                    match a.key.as_ref() {
                        "k" if k.is_none() => k = deserialize_object(&val),
                        "v" if v.is_none() => v = deserialize_object(&val),
                        _ => {}
                    }
                }
                match k {
                    Some(k) if !k.is_null() && !out.iter().any(|(x, _)| *x == k) => out.push((k, v.unwrap_or(Value::Null))),
                    _ => return Vec::new(),
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

/// `ex_mapi::pv::to_blob`.
pub fn to_blob(id: u16, v: &PropValue) -> PropBlob {
    let mut w = Writer::new();
    v.write(&mut w, Style::Nspi);
    PropBlob { tag: PropTag::new(id, v.ptype()).0, value: w.into_vec() }
}

/// `ex_mapi::pv::from_blobs`: values that do not parse are dropped.
pub fn from_blobs(blobs: &[PropBlob]) -> std::collections::BTreeMap<u16, PropValue> {
    let mut m = std::collections::BTreeMap::new();
    for b in blobs {
        let tag = PropTag(b.tag);
        let mut r = Reader::new(&b.value);
        if let Ok(v) = PropValue::read(&mut r, tag.ptype(), Style::Nspi) {
            m.insert(tag.id(), v);
        }
    }
    m
}

/// The key of a configuration in the older JSON settings.
pub fn key(folder: &Folder, name: &str) -> String {
    format!("userconfig.{}.{name}", folder.id)
}

/// The dictionary as the JSON setting holds it.
pub fn entries(v: &[(Value, Value)]) -> Value {
    Value::Array(v.iter().map(|(k, val)| json!({"key": k, "value": val})).collect())
}

fn storage(e: Error) -> crate::Error {
    match e {
        Error::Store(e) => e,
        Error::BadValue => crate::Error::Invalid("The value of the property is invalid.".into()),
        Error::NotStorable => crate::Error::Invalid("The property is not valid for this operation.".into()),
    }
}

async fn options_key(store: &Store, account_id: i64) -> Option<String> {
    let root = store.folder_by_role(account_id, FolderRole::Root).await.ok()?;
    Some(format!("userconfig.{}.{OWA_USER_OPTIONS}", root.id))
}

/// A string entry of the `OWA.UserOptions` dictionary (`timezone`, `dateformat`, ...).
pub async fn mailbox_option(store: &Store, account_id: i64, name: &str) -> Option<String> {
    let cfg = store.get_config(account_id, &options_key(store, account_id).await?).await.ok()??;
    cfg["dictionary"].as_array()?.iter().find(|e| e["key"]["values"][0].as_str() == Some(name)).and_then(|e| e["value"]["values"][0].as_str()).map(str::to_owned)
}

/// Every entry of the `OWA.UserOptions` dictionary with a string key: `(key, {"type": .., "values": [..]})`.
pub async fn mailbox_option_entries(store: &Store, account_id: i64) -> crate::Result<Vec<(String, Value)>> {
    let Some(key) = options_key(store, account_id).await else { return Ok(Vec::new()) };
    let Some(cfg) = store.get_config(account_id, &key).await? else { return Ok(Vec::new()) };
    Ok(cfg["dictionary"].as_array().into_iter().flatten().filter_map(|e| Some((e["key"]["values"][0].as_str()?.to_owned(), e["value"].clone()))).collect())
}

/// Sets entries of the `OWA.UserOptions` dictionary (created when it does not exist yet), all in one save.
pub async fn set_mailbox_options(store: &Store, account_id: i64, entries_to_set: &[(&str, &str, &str)]) -> crate::Result<()> {
    let key = options_key(store, account_id).await.ok_or(crate::Error::NotFound)?;
    store
        .update_config(account_id, &key, |current| {
            let mut cfg = current.unwrap_or_else(|| json!({"dictionary": [], "xml": null, "binary": null, "rev": 0}));
            let mut merged: Vec<(Value, Value)> = cfg["dictionary"].as_array().into_iter().flatten().map(|e| (e["key"].clone(), e["value"].clone())).collect();
            for (name, ty, value) in entries_to_set {
                let (k, v) = (json!({"type": "String", "values": [name]}), json!({"type": ty, "values": [value]}));
                match merged.iter_mut().find(|(k0, _)| k0["values"][0].as_str() == Some(name)) {
                    Some(slot) => slot.1 = v,
                    None => merged.push((k, v)),
                }
            }
            cfg["dictionary"] = entries(&merged);
            cfg["rev"] = json!(cfg["rev"].as_i64().unwrap_or(0) + 1);
            Ok(Some(Some(cfg)))
        })
        .await
}

/// Removes entries of the `OWA.UserOptions` dictionary (a modified property whose value is null is removed, as
/// `UserConfigurationDictionaryHelper.Save` does); keys that are not there are ignored.
pub async fn remove_mailbox_options(store: &Store, account_id: i64, keys: &[&str]) -> crate::Result<()> {
    let key = options_key(store, account_id).await.ok_or(crate::Error::NotFound)?;
    store
        .update_config(account_id, &key, |current| {
            let Some(mut cfg) = current else { return Ok(None) };
            let kept: Vec<(Value, Value)> = cfg["dictionary"].as_array().into_iter().flatten().filter(|e| !keys.iter().any(|k| e["key"]["values"][0].as_str() == Some(k))).map(|e| (e["key"].clone(), e["value"].clone())).collect();
            if kept.len() == cfg["dictionary"].as_array().map_or(0, Vec::len) {
                return Ok(None);
            }
            cfg["dictionary"] = entries(&kept);
            cfg["rev"] = json!(cfg["rev"].as_i64().unwrap_or(0) + 1);
            Ok(Some(Some(cfg)))
        })
        .await
}

/// Every entry of the dictionary of the configuration `name` of the folder with `role` (`IPM.Configuration.<name>` there):
/// `(key, {"type": .., "values": [..]})`; none when the configuration does not exist.
pub async fn folder_config_entries(store: &Store, account_id: i64, role: FolderRole, name: &str) -> crate::Result<Vec<(String, Value)>> {
    let folder = store.folder_by_role(account_id, role).await?;
    let cfg = load(store, account_id, &folder, name).await.map_err(storage)?;
    Ok(cfg.into_iter().flat_map(|c| c.dictionary).filter_map(|(k, v)| Some((k["values"][0].as_str()?.to_owned(), v))).collect())
}

/// Sets entries `(key, type, value)` of that dictionary (the configuration is created when it does not exist yet), in one save.
pub async fn set_folder_config_entries(store: &Store, account_id: i64, role: FolderRole, name: &str, set: &[(&str, &str, &str)]) -> crate::Result<()> {
    let folder = store.folder_by_role(account_id, role).await?;
    let mut cfg = load(store, account_id, &folder, name).await.map_err(storage)?.unwrap_or(Stored { item: None, types: T_DICTIONARY, dictionary: Vec::new(), xml: Vec::new(), binary: Vec::new(), rev: 0 });
    cfg.types |= T_DICTIONARY;
    for (k, ty, v) in set {
        let (key, value) = (json!({"type": "String", "values": [k]}), json!({"type": ty, "values": [v]}));
        match cfg.dictionary.iter_mut().find(|(k0, _)| k0["values"][0].as_str() == Some(k)) {
            Some(slot) => slot.1 = value,
            None => cfg.dictionary.push((key, value)),
        }
    }
    save(store, account_id, &folder, name, &cfg).await.map_err(storage)
}
