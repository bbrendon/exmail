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
use ex_rules::props::PropValue;
use ex_store::{MessageUpdate, NewMessage};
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

/// `UserConfigurationTypes`.
const T_STREAM: i32 = 1;
const T_XML: i32 = 2;
const T_DICTIONARY: i32 = 4;
const TAG_TYPES: u16 = 0x7C06;
const TAG_DICTIONARY: u16 = 0x7C07;
const TAG_XML: u16 = 0x7C08;
const TAG_STREAM: u16 = 0x7C09;
/// `DateTime.MaxValue` in ticks.
const MAX_TICKS: i64 = 3_155_378_975_999_999_999;
const UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;

/// A configuration as read from its message (or from an older JSON setting).
struct Stored {
    /// The configuration message; `None` while only the older JSON setting exists.
    item: Option<i64>,
    types: i32,
    dictionary: Vec<(Value, Value)>,
    xml: Vec<u8>,
    binary: Vec<u8>,
    rev: i64,
}

fn b64_bytes(v: &Value) -> Vec<u8> {
    v.as_str().and_then(super::items::b64_decode).unwrap_or_default()
}

/// OWA's options (`OWA.UserOptions` of the root folder) stay in the JSON setting: ex-owa, the migration and the birthday
/// calendar read that setting directly.
fn json_only(folder: &Folder, name: &str) -> bool {
    folder.role() == Some(FolderRole::Root) && name == OWA_USER_OPTIONS
}

/// What the stored form needs of its caller: a store and the mailbox (an operation's `Ctx`, or [`Bare`] outside EWS).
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

struct Bare<'a>(&'a ex_store::Store, i64);

impl Env for Bare<'_> {
    fn store(&self) -> &ex_store::Store {
        self.0
    }
    fn aid(&self) -> i64 {
        self.1
    }
}

fn class_of(name: &str) -> String {
    format!("IPM.Configuration.{name}")
}

fn bytes_of(blobs: &[ex_store::PropBlob], id: u16) -> Option<Vec<u8>> {
    match ex_mapi::pv::from_blobs(blobs).remove(&id)? {
        PropValue::Binary(b) => Some(b),
        _ => None,
    }
}

async fn find_message(ctx: &impl Env, folder: &Folder, name: &str) -> R<Option<ex_store::Item>> {
    let class = class_of(name);
    Ok(ctx.store().items_filtered(ctx.aid(), folder.id, Some(true)).await?.into_iter().find(|i| i.item_class.eq_ignore_ascii_case(&class)))
}

/// The configuration `name` of a folder: its message, else the older JSON setting.
async fn load(ctx: &impl Env, folder: &Folder, name: &str) -> R<Option<Stored>> {
    if !json_only(folder, name)
        && let Some(item) = find_message(ctx, folder, name).await?
    {
        let blobs = ctx.store().item_overlay(ctx.aid(), item.id).await?;
        let (dict, xml, bin) = (bytes_of(&blobs, TAG_DICTIONARY), bytes_of(&blobs, TAG_XML), bytes_of(&blobs, TAG_STREAM));
        // A message without `PidTagRoamingDatatypes` has the parts it holds.
        let types = match ex_mapi::pv::from_blobs(&blobs).remove(&TAG_TYPES) {
            Some(PropValue::I32(t)) => t & 7,
            _ => (i32::from(dict.is_some()) * T_DICTIONARY) | (i32::from(xml.is_some()) * T_XML) | (i32::from(bin.is_some()) * T_STREAM),
        };
        let dictionary = dict.map(|d| dictionary_from_xml(&d)).unwrap_or_default();
        return Ok(Some(Stored { item: Some(item.id), types, dictionary, xml: xml.unwrap_or_default(), binary: bin.unwrap_or_default(), rev: item.modseq }));
    }
    Ok(ctx.store().get_config(ctx.aid(), &key(folder, name)).await?.map(|c| Stored {
        item: None,
        types: T_STREAM | T_XML | T_DICTIONARY,
        dictionary: c["dictionary"].as_array().into_iter().flatten().map(|e| (e["key"].clone(), e["value"].clone())).collect(),
        xml: b64_bytes(&c["xml"]),
        binary: b64_bytes(&c["binary"]),
        rev: c["rev"].as_i64().unwrap_or(0),
    }))
}

/// Writes the configuration into its message (created on the first save; the older JSON setting is dropped then).
async fn save(ctx: &impl Env, folder: &Folder, name: &str, cfg: &Stored) -> R<()> {
    if json_only(folder, name) {
        let b64 = |b: &[u8]| if b.is_empty() { Value::Null } else { json!(base64::engine::general_purpose::STANDARD.encode(b)) };
        let v = json!({"dictionary": entries(&cfg.dictionary), "xml": b64(&cfg.xml), "binary": b64(&cfg.binary), "rev": cfg.rev + 1});
        ctx.store().set_config(ctx.aid(), &key(folder, name), Some(&v)).await?;
        return Ok(());
    }
    let bin = |id: u16, b: &[u8]| ex_mapi::pv::to_blob(id, &PropValue::Binary(b.to_vec()));
    let mut overlay = vec![ex_mapi::pv::to_blob(TAG_TYPES, &PropValue::I32(cfg.types))];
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
            ctx.store().update_message(ctx.aid(), id, MessageUpdate { overlay_set: overlay, overlay_delete: delete, ..Default::default() }).await?;
        }
        None => {
            ctx.store().create_message(ctx.aid(), folder.id, NewMessage { item_class: class_of(name), associated: true, props: json!({}), overlay, ..Default::default() }).await?;
            ctx.store().set_config(ctx.aid(), &key(folder, name), None).await?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ `ConfigurationDictionary`

fn bad_value() -> EwsError {
    EwsError::msg("ErrorInvalidValueForProperty", "The value of the property is invalid.")
}

fn not_storable() -> EwsError {
    EwsError::msg("ErrorInvalidOperation", "The property is not valid for this operation.")
}

/// `ExDateTime.ToBinary` (= `LocalTime.ToBinary()`, a time of unspecified kind): the 100 ns ticks since 0001-01-01 of the UTC time
/// the request names (`ExDateTimeConverter.Parse` reads the value as UTC).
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

fn serialize_object(o: &Value) -> R<String> {
    if o.is_null() {
        return Ok("0-0".into());
    }
    let ty = o["type"].as_str().unwrap_or("String");
    let values: Vec<&str> = o["values"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let first = values.first().copied().unwrap_or("");
    let code = type_code(ty).ok_or_else(bad_value)?;
    let text = match ty {
        "Boolean" => if crate::xml::parse_bool(first).ok_or_else(bad_value)? { "True" } else { "False" }.to_owned(),
        "Byte" | "Integer32" | "UnsignedInteger32" | "Integer64" | "UnsignedInteger64" => first.trim().trim_start_matches('+').parse::<i128>().map_err(|_| bad_value())?.to_string(),
        "String" => first.to_owned(),
        "DateTime" => datetime_to_binary(first.trim()).ok_or_else(bad_value)?.to_string(),
        "ByteArray" => {
            let b = super::items::b64_decode(first.trim()).ok_or_else(bad_value)?;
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

fn deserialize_object(s: &str) -> Option<Value> {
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
                6 => one("ByteArray", base64::engine::general_purpose::STANDARD.encode(super::items::b64_decode(body)?)),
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

fn dictionary_to_xml(entries: &[(Value, Value)]) -> R<String> {
    let mut x = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><UserConfiguration><Info version=\"Exchange.12\" /><Data>");
    for (k, v) in entries {
        x.push_str(&format!("<e k=\"{}\" v=\"{}\" />", xml_escape(&serialize_object(k)?), xml_escape(&serialize_object(v)?)));
    }
    x.push_str("</Data></UserConfiguration>");
    Ok(x)
}

/// The entries of a stored document (none when it is corrupt).
fn dictionary_from_xml(bytes: &[u8]) -> Vec<(Value, Value)> {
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

fn key(folder: &Folder, name: &str) -> String {
    format!("userconfig.{}.{name}", folder.id)
}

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

fn entries(v: &[(Value, Value)]) -> Value {
    Value::Array(v.iter().map(|(k, val)| json!({"key": k, "value": val})).collect())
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
        let mut cfg = load(&ctx, &folder, &name).await?.ok_or_else(|| EwsError::new("ErrorItemNotFound"))?;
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
            ctx.store().delete_item(ctx.aid(), item.id).await?;
            return Ok(String::new());
        }
        let message = if json_only(&folder, &name) { None } else { find_message(&ctx, &folder, &name).await? };
        let legacy = ctx.store().get_config(ctx.aid(), &k).await?.is_some();
        if message.is_none() && !legacy {
            return Err(EwsError::new("ErrorItemNotFound"));
        }
        if let Some(m) = message {
            ctx.store().delete_item(ctx.aid(), m.id).await?;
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

/// The mailbox configuration that holds the options of OWA (`UserOptions.ConfigurationName`, a dictionary in the
/// configuration folder = the root folder here). OWA and EWS clients see the same entries.
const OWA_USER_OPTIONS: &str = "OWA.UserOptions";

async fn options_key(store: &ex_store::Store, account_id: i64) -> Option<String> {
    let root = store.folder_by_role(account_id, FolderRole::Root).await.ok()?;
    Some(format!("userconfig.{}.{OWA_USER_OPTIONS}", root.id))
}

/// A string entry of the `OWA.UserOptions` dictionary (`timezone`, `dateformat`, ...).
pub async fn mailbox_option(store: &ex_store::Store, account_id: i64, name: &str) -> Option<String> {
    let cfg = store.get_config(account_id, &options_key(store, account_id).await?).await.ok()??;
    cfg["dictionary"].as_array()?.iter().find(|e| e["key"]["values"][0].as_str() == Some(name)).and_then(|e| e["value"]["values"][0].as_str()).map(str::to_owned)
}

/// Every entry of the `OWA.UserOptions` dictionary with a string key: `(key, {"type": .., "values": [..]})`.
pub async fn mailbox_option_entries(store: &ex_store::Store, account_id: i64) -> ex_store::Result<Vec<(String, Value)>> {
    let Some(key) = options_key(store, account_id).await else { return Ok(Vec::new()) };
    let Some(cfg) = store.get_config(account_id, &key).await? else { return Ok(Vec::new()) };
    Ok(cfg["dictionary"].as_array().into_iter().flatten().filter_map(|e| Some((e["key"]["values"][0].as_str()?.to_owned(), e["value"].clone()))).collect())
}

/// Sets entries of the `OWA.UserOptions` dictionary (created when it does not exist yet), all in one save.
pub async fn set_mailbox_options(store: &ex_store::Store, account_id: i64, entries_to_set: &[(&str, &str, &str)]) -> ex_store::Result<()> {
    let key = options_key(store, account_id).await.ok_or(ex_store::Error::NotFound)?;
    let mut cfg = store.get_config(account_id, &key).await?.unwrap_or_else(|| json!({"dictionary": [], "xml": null, "binary": null, "rev": 0}));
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
    store.set_config(account_id, &key, Some(&cfg)).await
}

/// Removes entries of the `OWA.UserOptions` dictionary (a modified property whose value is null is removed, as
/// `UserConfigurationDictionaryHelper.Save` does); keys that are not there are ignored.
pub async fn remove_mailbox_options(store: &ex_store::Store, account_id: i64, keys: &[&str]) -> ex_store::Result<()> {
    let key = options_key(store, account_id).await.ok_or(ex_store::Error::NotFound)?;
    let Some(mut cfg) = store.get_config(account_id, &key).await? else { return Ok(()) };
    let kept: Vec<(Value, Value)> = cfg["dictionary"].as_array().into_iter().flatten().filter(|e| !keys.iter().any(|k| e["key"]["values"][0].as_str() == Some(k))).map(|e| (e["key"].clone(), e["value"].clone())).collect();
    if kept.len() == cfg["dictionary"].as_array().map_or(0, Vec::len) {
        return Ok(());
    }
    cfg["dictionary"] = entries(&kept);
    cfg["rev"] = json!(cfg["rev"].as_i64().unwrap_or(0) + 1);
    store.set_config(account_id, &key, Some(&cfg)).await
}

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

fn storage_error(e: EwsError) -> ex_store::Error {
    ex_store::Error::Invalid(e.message)
}

/// Every entry of the dictionary of the configuration `name` of the folder with `role` (`IPM.Configuration.<name>` there):
/// `(key, {"type": .., "values": [..]})`; none when the configuration does not exist.
pub async fn folder_config_entries(store: &ex_store::Store, account_id: i64, role: FolderRole, name: &str) -> ex_store::Result<Vec<(String, Value)>> {
    let folder = store.folder_by_role(account_id, role).await?;
    let cfg = load(&Bare(store, account_id), &folder, name).await.map_err(storage_error)?;
    Ok(cfg.into_iter().flat_map(|c| c.dictionary).filter_map(|(k, v)| Some((k["values"][0].as_str()?.to_owned(), v))).collect())
}

/// Sets entries `(key, type, value)` of that dictionary (the configuration is created when it does not exist yet), in one save.
pub async fn set_folder_config_entries(store: &ex_store::Store, account_id: i64, role: FolderRole, name: &str, set: &[(&str, &str, &str)]) -> ex_store::Result<()> {
    let folder = store.folder_by_role(account_id, role).await?;
    let scope = Bare(store, account_id);
    let mut cfg = load(&scope, &folder, name).await.map_err(storage_error)?.unwrap_or(Stored { item: None, types: T_DICTIONARY, dictionary: Vec::new(), xml: Vec::new(), binary: Vec::new(), rev: 0 });
    cfg.types |= T_DICTIONARY;
    for (k, ty, v) in set {
        let (key, value) = (json!({"type": "String", "values": [k]}), json!({"type": ty, "values": [v]}));
        match cfg.dictionary.iter_mut().find(|(k0, _)| k0["values"][0].as_str() == Some(k)) {
            Some(slot) => slot.1 = value,
            None => cfg.dictionary.push((key, value)),
        }
    }
    save(&scope, &folder, name, &cfg).await.map_err(storage_error)
}

/// A Boolean entry of the dictionary configuration `name` of the Inbox (`UserConfigurationTypes.Dictionary`), for the
/// features outside EWS that keep a switch there. `None` when the configuration or the entry does not exist.
pub async fn inbox_dictionary_bool(store: &ex_store::Store, account_id: i64, name: &str, key: &str) -> Option<bool> {
    let env = Bare(store, account_id);
    let folder = store.folder_by_role(account_id, FolderRole::Inbox).await.ok()?;
    let cfg = load(&env, &folder, name).await.ok()??;
    let (_, v) = cfg.dictionary.iter().find(|(k, _)| k["values"][0].as_str() == Some(key))?;
    v["values"][0].as_str().and_then(|t| crate::xml::parse_bool(&t.to_ascii_lowercase()))
}

/// Sets a Boolean entry of the Inbox's dictionary configuration `name`, creating the configuration when needed.
pub async fn set_inbox_dictionary_bool(store: &ex_store::Store, account_id: i64, name: &str, key: &str, value: bool) -> R<()> {
    let env = Bare(store, account_id);
    let folder = store.folder_by_role(account_id, FolderRole::Inbox).await?;
    let mut cfg = load(&env, &folder, name).await?.unwrap_or(Stored { item: None, types: T_DICTIONARY, dictionary: Vec::new(), xml: Vec::new(), binary: Vec::new(), rev: 0 });
    let (k, v) = (json!({"type": "String", "values": [key]}), json!({"type": "Boolean", "values": [if value { "true" } else { "false" }]}));
    match cfg.dictionary.iter_mut().find(|(k0, _)| k0["values"][0].as_str() == Some(key)) {
        Some(slot) => slot.1 = v,
        None => cfg.dictionary.push((k, v)),
    }
    cfg.types |= T_DICTIONARY;
    save(&env, &folder, name, &cfg).await
}
