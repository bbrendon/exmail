//! Extended properties (`ExtendedFieldURI` / `ExtendedProperty`): parsing and validation of the property path, the value
//! codec for every EWS property type, and the storage in the store's MAPI property overlay (`item_prop`, `folder_prop`,
//! `named_prop`), the storage MAPI uses, so a property set here is visible to Outlook and the other way round.
//!

use crate::Ctx;
use crate::error::{EwsError, R};
use crate::xml::{Node, Out};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_rules::props::{PropTag, PropValue, Style, pt};
use ex_rules::wire::{Reader, Writer};
use ex_store::{NamedPropKey, PropBlob};
use uuid::Uuid;

/// Property sets with a `DistinguishedPropertySetId` name.
const SETS: &[(&str, u128)] = &[
    ("Meeting", 0x6ED8DA90450B101B98DA00AA003F1305),
    ("Appointment", 0x0006200200000000C000000000000046),
    ("Common", 0x0006200800000000C000000000000046),
    ("PublicStrings", 0x0002032900000000C000000000000046),
    ("Address", 0x0006200400000000C000000000000046),
    ("InternetHeaders", 0x0002038600000000C000000000000046),
    ("CalendarAssistant", 0x11000E07B51B40D6AF21CAA85EDAB1D0),
    ("UnifiedMessaging", 0x4442858EA9E34E80B900317A210CC15B),
    ("Task", 0x0006200300000000C000000000000046),
    ("Sharing", 0x0006204000000000C000000000000046),
];

/// `MapiPropertyType` names in the order of the enumeration with the MAPI type each one stands for.
const TYPES: &[(&str, u16)] = &[
    ("ApplicationTime", pt::APPTIME),
    ("ApplicationTimeArray", pt::MV | pt::APPTIME),
    ("Binary", pt::BINARY),
    ("BinaryArray", pt::MV | pt::BINARY),
    ("Boolean", pt::BOOLEAN),
    ("CLSID", pt::CLSID),
    ("CLSIDArray", pt::MV | pt::CLSID),
    ("Currency", pt::CURRENCY),
    ("CurrencyArray", pt::MV | pt::CURRENCY),
    ("Double", pt::DOUBLE),
    ("DoubleArray", pt::MV | pt::DOUBLE),
    ("Error", pt::ERROR),
    ("Float", pt::R4),
    ("FloatArray", pt::MV | pt::R4),
    ("Integer", pt::LONG),
    ("IntegerArray", pt::MV | pt::LONG),
    ("Long", pt::I8),
    ("LongArray", pt::MV | pt::I8),
    ("Null", pt::NULL),
    ("Object", pt::OBJECT),
    ("ObjectArray", pt::MV | pt::OBJECT),
    ("Short", pt::I2),
    ("ShortArray", pt::MV | pt::I2),
    ("SystemTime", pt::SYSTIME),
    ("SystemTimeArray", pt::MV | pt::SYSTIME),
    ("String", pt::UNICODE),
    ("StringArray", pt::MV | pt::UNICODE),
];

/// Largest number of values of an array property (a client bound; MS-OXCDATA allows 100,000 on the wire).
const MAX_VALUES: usize = 100_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    /// `PropertyTag`: the property id (the type is `PropertyType`).
    Tag(u16),
    /// `PropertyId` of a named property.
    Id(i32),
    /// `PropertyName` of a named property.
    Name(String),
}

/// A parsed, classified `ExtendedFieldURI`.
#[derive(Debug, Clone)]
pub struct ExtUri {
    /// The property set GUID (`DistinguishedPropertySetId` resolved to its GUID), or `None` for a tag.
    pub set: Option<Uuid>,
    pub key: Key,
    /// `PropertyType` as written.
    pub type_name: String,
    pub mapi_type: u16,
}

fn invalid(attrs: &ExtUriAttrs) -> EwsError {
    let mut e = EwsError::new("ErrorInvalidExtendedProperty");
    let mut o = Out::new();
    o.empty("t:ExtendedFieldURI", &attrs.refs());
    e.message_xml = Some(o.finish());
    e
}

/// The attributes of the element as written, for the `MessageXml` of an error.
#[derive(Default)]
struct ExtUriAttrs {
    list: Vec<(String, String)>,
}

impl ExtUriAttrs {
    fn refs(&self) -> Vec<(&str, &str)> {
        self.list.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
    }
}

fn parse_tag(s: &str) -> Option<u16> {
    // Both allow leading and trailing white space.
    let t = s.trim();
    if t.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("0x")) {
        u16::from_str_radix(t.replace("0x", "").replace("0X", "").trim(), 16).ok()
    } else {
        t.parse::<u16>().ok()
    }
}

impl ExtUri {
    pub fn parse(n: &Node) -> R<ExtUri> {
        let mut attrs = ExtUriAttrs::default();
        let mut distinguished: Option<&'static str> = None;
        let mut set_id: Option<Uuid> = None;
        let mut tag: Option<u16> = None;
        let mut id: Option<i32> = None;
        let mut name: Option<String> = None;
        // An unset `PropertyType` is the first enumeration value.
        let mut type_name = "ApplicationTime".to_owned();
        for (k, v) in &n.attrs {
            match k.as_str() {
                "DistinguishedPropertySetId" => {
                    distinguished = SETS.iter().find(|(s, _)| *s == v).map(|(s, _)| *s);
                    if distinguished.is_none() {
                        attrs.list.push((k.clone(), v.clone()));
                        return Err(invalid(&attrs));
                    }
                }
                "PropertyId" => match v.trim().parse::<i32>() {
                    Ok(i) => id = Some(i),
                    Err(_) => {
                        attrs.list.push((k.clone(), v.clone()));
                        return Err(invalid(&attrs));
                    }
                },
                "PropertyName" => name = Some(v.clone()),
                "PropertySetId" => match Uuid::parse_str(v.trim()) {
                    Ok(g) if !g.is_nil() => set_id = Some(g),
                    Ok(_) => {}
                    Err(_) => {
                        attrs.list.push((k.clone(), v.clone()));
                        return Err(invalid(&attrs));
                    }
                },
                "PropertyTag" => match parse_tag(v) {
                    Some(t) => tag = Some(t),
                    None => {
                        attrs.list.push((k.clone(), v.clone()));
                        return Err(invalid(&attrs));
                    }
                },
                "PropertyType" => {
                    if TYPES.iter().any(|(t, _)| t == v) {
                        type_name = v.clone();
                    } else {
                        attrs.list.push((k.clone(), v.clone()));
                        return Err(invalid(&attrs));
                    }
                }
                _ => {}
            }
        }
        let mapi_type = TYPES.iter().find(|(t, _)| *t == type_name).map(|(_, m)| *m).unwrap_or(pt::UNICODE);
        let uri = {
            let dist_guid = distinguished.and_then(|d| SETS.iter().find(|(s, _)| *s == d).map(|(_, g)| Uuid::from_u128(*g)));
            let has_set = distinguished.is_some() || set_id.is_some();
            let ok = if has_set {
                !(distinguished.is_some() && set_id.is_some())
                    && tag.is_none()
                    && !(name.as_deref().is_some_and(|s| !s.is_empty()) && id.is_some())
                    && !(name.as_deref().is_none_or(str::is_empty) && id.is_none())
            } else {
                tag.is_some() && name.as_deref().is_none_or(str::is_empty) && id.is_none()
            };
            if !ok {
                // `ToString` of the path: the attributes that were given.
                if let Some(d) = distinguished {
                    attrs.list.push(("DistinguishedPropertySetId".into(), d.into()));
                }
                if let Some(g) = set_id {
                    attrs.list.push(("PropertySetId".into(), g.to_string()));
                }
                if let Some(i) = id {
                    attrs.list.push(("PropertyId".into(), i.to_string()));
                }
                if let Some(nm) = name.as_deref().filter(|s| !s.is_empty()) {
                    attrs.list.push(("PropertyName".into(), nm.to_owned()));
                }
                if let Some(t) = tag {
                    attrs.list.push(("PropertyTag".into(), format!("0x{t:x}")));
                }
                attrs.list.push(("PropertyType".into(), type_name.clone()));
                return Err(invalid(&attrs));
            }
            let key = if has_set {
                match (id, name) {
                    (Some(i), _) => Key::Id(i),
                    (None, Some(nm)) => Key::Name(nm),
                    _ => unreachable!("classified above"),
                }
            } else {
                Key::Tag(tag.unwrap_or_default())
            };
            ExtUri { set: dist_guid.or(set_id), key, type_name, mapi_type }
        };
        Ok(uri)
    }

    /// The attributes of the path in the order Exchange writes them (`ExtendedPropertyUri.ToXml`).
    pub fn attrs(&self) -> Vec<(String, String)> {
        let mut v = Vec::new();
        match &self.key {
            Key::Tag(t) => v.push(("PropertyTag".to_owned(), format!("0x{t:x}"))),
            Key::Id(i) => {
                self.push_set(&mut v);
                v.push(("PropertyId".to_owned(), i.to_string()));
            }
            Key::Name(n) => {
                self.push_set(&mut v);
                v.push(("PropertyName".to_owned(), n.clone()));
            }
        }
        v.push(("PropertyType".to_owned(), self.type_name.clone()));
        v
    }

    fn push_set(&self, v: &mut Vec<(String, String)>) {
        // A GUID of a distinguished set is written by its name.
        let name = self.set.and_then(|g| SETS.iter().find(|(_, s)| Uuid::from_u128(*s) == g).map(|(n, _)| *n));
        match (name, self.set) {
            (Some(n), _) => v.push(("DistinguishedPropertySetId".to_owned(), n.to_owned())),
            (None, Some(g)) => v.push(("PropertySetId".to_owned(), g.to_string())),
            _ => {}
        }
    }

    pub fn write_uri(&self, o: &mut Out) {
        let a = self.attrs();
        let refs: Vec<(&str, &str)> = a.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        o.empty("t:ExtendedFieldURI", &refs);
    }

    /// The `MessageXml` of an error that names this path.
    fn error_with_path(&self, code: &'static str) -> EwsError {
        let mut e = EwsError::new(code);
        let mut o = Out::new();
        self.write_uri(&mut o);
        e.message_xml = Some(o.finish());
        e
    }

    /// The type must be requestable, a property tag cannot name a custom
    /// (named) property, and a well-known named property keeps its type.
    pub fn validate(&self) -> R<()> {
        if matches!(self.mapi_type, pt::ERROR | pt::NULL | pt::OBJECT) || self.mapi_type == pt::MV | pt::OBJECT {
            return Err(EwsError::new("ErrorUnsupportedMapiPropertyType"));
        }
        match &self.key {
            Key::Tag(t) if *t >= 0x8000 => Err(EwsError::new("ErrorNoPropertyTagForCustomProperties")),
            Key::Tag(_) => Ok(()),
            _ => match self.named_key().as_ref().and_then(known_type) {
                Some(ptype) if ptype != self.mapi_type => Err(self.error_with_path("ErrorInvalidExtendedProperty")),
                _ => Ok(()),
            },
        }
    }

    pub fn named_key(&self) -> Option<NamedPropKey> {
        let guid = self.set?;
        match &self.key {
            Key::Tag(_) => None,
            Key::Id(i) => Some(NamedPropKey::Lid { guid, lid: *i as u32 }),
            Key::Name(n) => Some(NamedPropKey::Name { guid, name: n.clone() }),
        }
    }

    /// The property id of a tag path.
    pub fn tag_id(&self) -> Option<u16> {
        match self.key {
            Key::Tag(t) => Some(t),
            _ => None,
        }
    }

    /// A stable key for a restriction / sort order: the property tag, or the property set GUID plus the id/name. Two paths
    /// that name the same MAPI property (`DistinguishedPropertySetId="Common"` and its `PropertySetId` GUID) share a key;
    /// a name is compared ordinally, as Exchange's `StorePropName` equality is.
    pub fn canonical(&self) -> String {
        match &self.key {
            Key::Tag(t) => format!("ext:0x{t:04x}"),
            Key::Id(i) => format!("ext:named:{}:{}", self.set.map(|g| g.to_string()).unwrap_or_default(), i),
            Key::Name(n) => format!("ext:named:{}:{}", self.set.map(|g| g.to_string()).unwrap_or_default(), n),
        }
    }
}

/// The type of a well-known named property. Exchange checks against its own schema, which differs from MS-OXPROPS (the
/// table behind `ex_mapi::named`) for these three: OWA deletes `SharingInstanceGuid` as `CLSID` in every draft update.
fn known_type(key: &NamedPropKey) -> Option<u16> {
    const SHARING: Uuid = Uuid::from_u128(0x0006204000000000C000000000000046);
    const UNIFIED_MESSAGING: Uuid = Uuid::from_u128(0x4442858EA9E34E80B900317A210CC15B);
    match key {
        NamedPropKey::Lid { guid, lid: 0x8A01 | 0x8A1C } if *guid == SHARING => Some(pt::CLSID),
        NamedPropKey::Name { guid, name } if *guid == UNIFIED_MESSAGING && name == "UMAudioNotes" => Some(pt::MV | pt::UNICODE),
        _ => ex_mapi::named::definition(key).map(|d| d.ptype),
    }
}

// ------------------------------------------------------------------ values

fn bad_value(uri: &ExtUri) -> EwsError {
    uri.error_with_path("ErrorInvalidExtendedPropertyValue")
}

fn filetime_of(t: chrono::DateTime<chrono::Utc>) -> u64 {
    let secs = t.timestamp() + 11_644_473_600;
    (secs.max(0) as u64) * 10_000_000 + u64::from(t.timestamp_subsec_nanos() / 100)
}

pub fn datetime_of(ft: u64) -> Option<chrono::DateTime<chrono::Utc>> {
    let secs = (ft / 10_000_000) as i64 - 11_644_473_600;
    chrono::DateTime::from_timestamp(secs, ((ft % 10_000_000) * 100) as u32)
}

/// [`datetime_of`] for a sort / restriction value.
pub fn time_of(ft: u64) -> Option<chrono::DateTime<chrono::Utc>> {
    datetime_of(ft)
}

fn scalar(ptype: u16, s: &str, uri: &ExtUri) -> R<PropValue> {
    let t = s.trim();
    let bad = || bad_value(uri);
    Ok(match ptype {
        pt::I2 => PropValue::I16(t.parse().map_err(|_| bad())?),
        pt::LONG => PropValue::I32(t.parse().map_err(|_| bad())?),
        pt::R4 => PropValue::F32(t.parse().map_err(|_| bad())?),
        pt::DOUBLE => PropValue::F64(t.parse().map_err(|_| bad())?),
        pt::CURRENCY => PropValue::Currency(t.parse().map_err(|_| bad())?),
        pt::APPTIME => PropValue::AppTime(t.parse().map_err(|_| bad())?),
        pt::I8 => PropValue::I64(t.parse().map_err(|_| bad())?),
        pt::BOOLEAN => match t.to_ascii_lowercase().as_str() {
            "true" => PropValue::Bool(true),
            "false" => PropValue::Bool(false),
            _ => return Err(bad()),
        },
        pt::UNICODE => PropValue::Unicode(s.to_owned()),
        pt::SYSTIME => PropValue::SysTime(filetime_of(crate::props::parse_dt(t).ok_or_else(bad)?)),
        pt::CLSID => PropValue::Guid(Uuid::parse_str(t.trim_matches(['{', '}'])).map_err(|_| bad())?),
        pt::BINARY => PropValue::Binary(B64.decode(s.split_whitespace().collect::<String>()).map_err(|_| bad())?),
        _ => return Err(EwsError::new("ErrorUnsupportedMapiPropertyType")),
    })
}

/// The value of an `ExtendedProperty` element (`Value`, or `Values` for an array type).
pub fn parse_value(uri: &ExtUri, prop: &Node) -> R<PropValue> {
    let mv = uri.mapi_type & pt::MV != 0;
    let base = uri.mapi_type & !pt::MV;
    if !mv {
        let v = prop.t("Value").ok_or_else(|| bad_value(uri))?;
        return scalar(base, &v.text, uri);
    }
    let vals = prop.t("Values").ok_or_else(|| bad_value(uri))?;
    let items: Vec<&Node> = vals.all(crate::xml::NS_T, "Value").collect();
    if items.len() > MAX_VALUES {
        return Err(bad_value(uri));
    }
    let mut out: Vec<PropValue> = Vec::with_capacity(items.len());
    for n in items {
        out.push(scalar(base, &n.text, uri)?);
    }
    macro_rules! collect {
        ($variant:ident, $mv:ident) => {
            PropValue::$mv(out.into_iter().filter_map(|v| if let PropValue::$variant(x) = v { Some(x) } else { None }).collect())
        };
    }
    Ok(match base {
        pt::I2 => collect!(I16, MvI16),
        pt::LONG => collect!(I32, MvI32),
        pt::R4 => collect!(F32, MvF32),
        pt::DOUBLE => collect!(F64, MvF64),
        pt::CURRENCY => collect!(Currency, MvCurrency),
        pt::APPTIME => collect!(AppTime, MvAppTime),
        pt::I8 => collect!(I64, MvI64),
        pt::UNICODE => collect!(Unicode, MvUnicode),
        pt::SYSTIME => collect!(SysTime, MvSysTime),
        pt::CLSID => collect!(Guid, MvGuid),
        pt::BINARY => collect!(Binary, MvBinary),
        // Exchange has no boolean array.
        _ => return Err(EwsError::new("ErrorUnsupportedMapiPropertyType")),
    })
}

/// The texts of a value; a time is written in the request's time zone.
fn text_of(v: &PropValue, tz: &crate::RequestZone) -> Vec<String> {
    let secs = |t: &u64| datetime_of(*t).map(|d| tz.xsd(d)).unwrap_or_default();
    match v {
        PropValue::I16(x) => vec![x.to_string()],
        PropValue::I32(x) => vec![x.to_string()],
        PropValue::F32(x) => vec![x.to_string()],
        PropValue::F64(x) | PropValue::AppTime(x) => vec![x.to_string()],
        PropValue::Currency(x) | PropValue::I64(x) => vec![x.to_string()],
        PropValue::Bool(b) => vec![b.to_string()],
        PropValue::Unicode(s) => vec![s.clone()],
        PropValue::Str8(b) => vec![String::from_utf8_lossy(b).into_owned()],
        PropValue::SysTime(t) => vec![secs(t)],
        PropValue::Guid(g) => vec![g.to_string()],
        PropValue::Binary(b) => vec![B64.encode(b)],
        PropValue::MvI16(l) => l.iter().map(ToString::to_string).collect(),
        PropValue::MvI32(l) => l.iter().map(ToString::to_string).collect(),
        PropValue::MvF32(l) => l.iter().map(ToString::to_string).collect(),
        PropValue::MvF64(l) | PropValue::MvAppTime(l) => l.iter().map(ToString::to_string).collect(),
        PropValue::MvCurrency(l) | PropValue::MvI64(l) => l.iter().map(ToString::to_string).collect(),
        PropValue::MvUnicode(l) => l.clone(),
        PropValue::MvStr8(l) => l.iter().map(|b| String::from_utf8_lossy(b).into_owned()).collect(),
        PropValue::MvSysTime(l) => l.iter().map(secs).collect(),
        PropValue::MvGuid(l) => l.iter().map(ToString::to_string).collect(),
        PropValue::MvBinary(l) => l.iter().map(|b| B64.encode(b)).collect(),
        _ => Vec::new(),
    }
}

/// Writes `<t:ExtendedProperty>` for a value (`Value`, or `Values` for an array).
pub fn write_property(o: &mut Out, uri: &ExtUri, v: &PropValue, tz: &crate::RequestZone) {
    o.start("t:ExtendedProperty", &[]);
    uri.write_uri(o);
    let l = text_of(v, tz);
    if uri.mapi_type & pt::MV != 0 {
        o.start("t:Values", &[]);
        for s in &l {
            o.el("t:Value", s);
        }
        o.end("t:Values");
    } else {
        o.el("t:Value", l.first().map_or("", String::as_str));
    }
    o.end("t:ExtendedProperty");
}

/// Writes `<t:ExtendedProperty>` for a plain string (a computed value of a scalar type).
pub fn write_text(o: &mut Out, uri: &ExtUri, text: &str) {
    o.start("t:ExtendedProperty", &[]);
    uri.write_uri(o);
    o.el("t:Value", text);
    o.end("t:ExtendedProperty");
}

// ------------------------------------------------------------------ overlay storage

fn to_blob(id: u16, v: &PropValue) -> PropBlob {
    let mut w = Writer::new();
    v.write(&mut w, Style::Nspi);
    PropBlob { tag: PropTag::new(id, v.ptype()).0, value: w.into_vec() }
}

fn from_blob(b: &PropBlob) -> Option<(PropTag, PropValue)> {
    let tag = PropTag(b.tag);
    PropValue::read(&mut Reader::new(&b.value), tag.ptype(), Style::Nspi).ok().map(|v| (tag, v))
}

/// The value of a property in an overlay: the blob whose id and type are the requested ones.
pub fn value_in(blobs: &[PropBlob], id: u16, ptype: u16) -> Option<PropValue> {
    blobs.iter().filter_map(from_blob).find(|(t, _)| t.id() == id && t.ptype() == ptype).map(|(_, v)| v)
}

/// The overlay of one item or folder.
pub struct Overlay(Vec<PropBlob>);

impl Overlay {
    pub async fn of_item(ctx: &Ctx, item_id: i64) -> Overlay {
        Overlay(ctx.store().item_overlay(ctx.aid(), item_id).await.unwrap_or_default())
    }

    pub async fn of_folder(ctx: &Ctx, folder_id: i64) -> Overlay {
        Overlay(ctx.store().folder_overlay(ctx.aid(), folder_id).await.unwrap_or_default())
    }

    /// The value of the property of the path (the stored type must be the requested one).
    pub async fn value(&self, ctx: &Ctx, uri: &ExtUri) -> Option<PropValue> {
        if self.0.is_empty() {
            return None;
        }
        let id = property_id(ctx, uri, false).await?;
        value_in(&self.0, id, uri.mapi_type)
    }
}

/// The property id of a path: the tag itself, or the mailbox's id of the named property (`create`: allocate one).
pub async fn property_id(ctx: &Ctx, uri: &ExtUri, create: bool) -> Option<u16> {
    match &uri.key {
        Key::Tag(t) => Some(*t),
        _ => {
            let key = uri.named_key()?;
            ctx.store().named_property_ids(ctx.aid(), &[key], create).await.ok()?.into_iter().next().flatten()
        }
    }
}

/// A change of one property: set a value, or delete the property.
pub enum Change {
    Set(ExtUri, PropValue),
    Delete(ExtUri),
}

/// Tags whose values are the item's own (flags, size...): the overlay does not hold them.
pub fn is_builtin_tag(uri: &ExtUri) -> bool {
    matches!(uri.key, Key::Tag(0x0E07 | 0x1090))
}

async fn blobs_of(ctx: &Ctx, changes: &[Change]) -> R<(Vec<PropBlob>, Vec<u16>)> {
    let mut set = Vec::new();
    let mut del = Vec::new();
    for c in changes {
        match c {
            Change::Set(uri, v) => {
                let Some(id) = property_id(ctx, uri, true).await else { return Err(EwsError::new("ErrorInternalServerError")) };
                set.push(to_blob(id, v));
            }
            Change::Delete(uri) => {
                if let Some(id) = property_id(ctx, uri, false).await {
                    del.push(id);
                }
            }
        }
    }
    Ok((set, del))
}

pub async fn apply_item(ctx: &Ctx, item_id: i64, changes: &[Change]) -> R<Option<ex_store::Item>> {
    if changes.is_empty() {
        return Ok(None);
    }
    let (set, del) = blobs_of(ctx, changes).await?;
    Ok(Some(ctx.store().set_item_overlay(ctx.aid(), item_id, &set, &del).await?))
}

pub async fn apply_folder(ctx: &Ctx, folder_id: i64, changes: &[Change]) -> R<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let (mut set, mut del) = blobs_of(ctx, changes).await?;
    // A public folder's limits are not a client's to write. The other
    // properties are saved; the save then fails as partially successful (ServiceCommandBase.ValidateFolderSaveResult).
    let refused = ctx.store().client_refused_folder_props(ctx.aid()).await?;
    let denied = set.iter().map(|p| (p.tag >> 16) as u16).chain(del.iter().copied()).find(|id| refused.contains(id));
    set.retain(|p| !refused.contains(&((p.tag >> 16) as u16)));
    del.retain(|id| !refused.contains(id));
    if !set.is_empty() || !del.is_empty() {
        ctx.store().set_folder_overlay(ctx.aid(), folder_id, &set, &del).await?;
    }
    if let Some(id) = denied {
        let mut e = EwsError::msg("ErrorFolderSavePropertyError", "The folder save operation failed due to invalid property values.");
        let tag = format!("0x{id:04x}");
        let ptype = if id == 0x66C5 { "Boolean" } else { "Integer" };
        let mut o = crate::xml::Out::new();
        o.empty("t:ExtendedFieldURI", &[("PropertyTag", tag.as_str()), ("PropertyType", ptype)]);
        e.message_xml = Some(o.finish());
        return Err(e);
    }
    Ok(())
}

/// The `ExtendedProperty` children of an item or folder element of CreateItem / CreateFolder as changes.
pub fn changes_of_container(container: &Node) -> R<Vec<Change>> {
    let mut v = Vec::new();
    for p in container.all(crate::xml::NS_T, "ExtendedProperty") {
        let uri = ExtUri::parse(p.t("ExtendedFieldURI").ok_or_else(|| EwsError::new("ErrorInvalidExtendedProperty"))?)?;
        uri.validate()?;
        if is_builtin_tag(&uri) {
            continue;
        }
        let val = parse_value(&uri, p)?;
        v.push(Change::Set(uri, val));
    }
    Ok(v)
}

/// One update of `SetItemField` / `DeleteItemField` (or the folder forms) on an extended property.
pub fn change_of_update(update: &Node) -> R<Option<Change>> {
    let Some(u) = update.children.iter().find(|c| c.name == "ExtendedFieldURI") else { return Ok(None) };
    let uri = ExtUri::parse(u)?;
    uri.validate()?;
    if is_builtin_tag(&uri) {
        return Ok(None);
    }
    if matches!(update.name.as_str(), "DeleteItemField" | "DeleteFolderField") {
        return Ok(Some(Change::Delete(uri)));
    }
    if !matches!(update.name.as_str(), "SetItemField" | "SetFolderField") {
        return Ok(None);
    }
    let container = update.children.iter().find(|c| c.name != "ExtendedFieldURI");
    // The value is carried by the one `ExtendedProperty` of the container; it must name the same property.
    let Some(prop) = container.and_then(|c| c.t("ExtendedProperty")) else { return Err(EwsError::new("ErrorInvalidPropertySet")) };
    let val = parse_value(&uri, prop)?;
    Ok(Some(Change::Set(uri, val)))
}
