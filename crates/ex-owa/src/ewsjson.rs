//! JSON <-> EWS XML for the EWS-style actions of the OWA service (`FindItem`, `GetItem`, `CreateItem`, ...).
//!
//! Exchange's `service.svc` serialises the EWS data contracts with `DataContractJsonSerializer`, so the JSON member
//! names are the EWS element and attribute names (`IJsonServiceContract`, `Microsoft.Exchange.Services.Json`).
//! exmail's EWS commands speak XML (`ex_ews::run_operation`); this module converts between the two. The structure
//! (attribute or element, repeated element or wrapper array, element order, namespace) comes from the EWS schemas
//! that `ex-ews` already carries, so no operation needs its own mapping.
//!
//! JSON shape rules (as the OWA client sends and expects them):
//! - attributes and child elements are both members of one object; a text value next to attributes is `"Value"`;
//! - an element that may repeat is an array member; a wrapper type whose content is one repeating child
//!   (`ParentFolderIds`, `Items`, `Folders`, `ToRecipients`) is an array of those children, each with `"__type":"<Name>:#Exchange"`;
//! - `ResponseMessages` is the one wrapper that stays an object: `{"Items":[...]}`;
//! - booleans and numbers are JSON booleans and numbers, everything else a string.

use serde_json::{Map, Number, Value, json};
use std::{collections::HashMap, sync::OnceLock};

const TYPES_XSD: &str = include_str!("../../ex-ews/schemas/Types.xsd");
const MESSAGES_XSD: &str = include_str!("../../ex-ews/schemas/Messages.xsd");

pub const NS_M: &str = "http://schemas.microsoft.com/exchange/services/2006/messages";
pub const NS_T: &str = "http://schemas.microsoft.com/exchange/services/2006/types";

// ---------------------------------------------------------------------------------------------------------------
// A small DOM (local names only) used for both the schemas and the XML responses.

#[derive(Debug, Default, Clone)]
pub struct Dom {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Dom>,
    pub text: String,
}

impl Dom {
    pub fn attr(&self, n: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str())
    }
}

pub fn parse_xml(data: &str) -> Result<Dom, String> {
    use quick_xml::{Reader, events::Event};
    let mut reader = Reader::from_str(data);
    let mut stack: Vec<Dom> = Vec::new();
    let mut root: Option<Dom> = None;
    let make = |e: &quick_xml::events::BytesStart<'_>| -> Result<Dom, String> {
        let mut d = Dom { name: e.local_name().as_ref().to_owned(), ..Default::default() };
        for a in e.attributes() {
            let a = a.map_err(|e| e.to_string())?;
            let key = a.key.as_ref();
            if key == "xmlns" || key.starts_with("xmlns:") {
                continue;
            }
            let val = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map_err(|e| e.to_string())?.into_owned();
            d.attrs.push((a.key.local_name().as_ref().to_owned(), val));
        }
        Ok(d)
    };
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Start(e) => {
                if stack.len() > 200 {
                    return Err("nested too deeply".into());
                }
                stack.push(make(&e)?);
            }
            Event::Empty(e) => {
                let d = make(&e)?;
                match stack.last_mut() {
                    Some(p) => p.children.push(d),
                    None => root = Some(d),
                }
            }
            Event::End(_) => {
                let d = stack.pop().ok_or("unbalanced end tag")?;
                match stack.last_mut() {
                    Some(p) => p.children.push(d),
                    None => root = Some(d),
                }
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&t.xml10_content());
                }
            }
            Event::CData(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&t.xml10_content());
                }
            }
            Event::GeneralRef(r) => {
                let Some(top) = stack.last_mut() else { continue };
                if r.is_char_ref() {
                    if let Ok(Some(c)) = r.resolve_char_ref() {
                        top.text.push(c);
                    }
                } else {
                    match &*r {
                        "lt" => top.text.push('<'),
                        "gt" => top.text.push('>'),
                        "amp" => top.text.push('&'),
                        "quot" => top.text.push('"'),
                        "apos" => top.text.push('\''),
                        _ => {}
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    root.ok_or_else(|| "empty document".to_owned())
}

// ---------------------------------------------------------------------------------------------------------------
// The type table built from the schemas.

#[derive(Debug, Clone)]
pub struct ElemDef {
    pub name: String,
    pub ty: String,
    pub unbounded: bool,
    /// Namespace prefix of the element: `m` (messages schema) or `t` (types schema).
    pub prefix: char,
}

#[derive(Debug, Default, Clone)]
pub struct TypeDef {
    pub base: Option<String>,
    pub attrs: Vec<(String, String)>,
    pub elems: Vec<ElemDef>,
    /// simpleContent: text value plus attributes.
    pub text: bool,
}

#[derive(Default)]
pub struct Schema {
    pub types: HashMap<String, TypeDef>,
    /// simpleType name -> base type.
    pub simple: HashMap<String, String>,
    /// global element name -> type.
    pub roots: HashMap<String, String>,
    /// attributeGroup name -> attributes.
    pub groups: HashMap<String, Vec<(String, String)>>,
    /// Element group name -> its definition (`RecurrencePatternTypes`, ...).
    pub element_groups: HashMap<String, Dom>,
}

fn local(t: &str) -> String {
    match t.split_once(':') {
        Some(("xs" | "xsd", n)) => format!("xs:{n}"),
        Some((_, n)) => n.to_owned(),
        None => t.to_owned(),
    }
}

fn collect(s: &mut Schema, n: &Dom, unbounded: bool, def: &mut TypeDef, owner: &str, prefix: char) {
    for c in &n.children {
        match c.name.as_str() {
            "attribute" => {
                if let Some(name) = c.attr("name") {
                    def.attrs.push((name.to_owned(), local(c.attr("type").unwrap_or("xs:string"))));
                }
            }
            "attributeGroup" => {
                if let Some(g) = c.attr("ref").map(local).and_then(|r| s.groups.get(&r)) {
                    def.attrs.extend(g.iter().cloned());
                }
            }
            "group" => {
                if let Some(g) = c.attr("ref").map(local).and_then(|r| s.element_groups.get(&r)).cloned() {
                    collect(s, &g, unbounded || c.attr("maxOccurs") == Some("unbounded"), def, owner, prefix);
                }
            }
            "sequence" | "choice" | "all" => collect(s, c, unbounded || c.attr("maxOccurs") == Some("unbounded"), def, owner, prefix),
            "element" => {
                let Some(name) = c.attr("name").or_else(|| c.attr("ref").map(|r| r.rsplit(':').next().unwrap_or(r))) else { continue };
                let u = unbounded || c.attr("maxOccurs") == Some("unbounded");
                let ty = match c.attr("type") {
                    Some(t) => local(t),
                    None => match c.children.iter().find(|x| x.name == "complexType") {
                        Some(ct) => {
                            let anon = format!("{owner}.{name}");
                            let d = build(s, ct, &anon, prefix);
                            s.types.insert(anon.clone(), d);
                            anon
                        }
                        None => "xs:string".to_owned(),
                    },
                };
                def.elems.push(ElemDef { name: name.to_owned(), ty, unbounded: u, prefix });
            }
            "complexContent" | "simpleContent" => {
                if c.name == "simpleContent" {
                    def.text = true;
                }
                collect(s, c, unbounded, def, owner, prefix);
            }
            "extension" | "restriction" => {
                if c.name == "extension"
                    && let Some(b) = c.attr("base")
                    && !b.starts_with("xs:")
                    && !b.starts_with("xsd:")
                {
                    def.base = Some(local(b));
                }
                collect(s, c, unbounded, def, owner, prefix);
            }
            _ => {}
        }
    }
}

fn build(s: &mut Schema, ct: &Dom, owner: &str, prefix: char) -> TypeDef {
    let mut def = TypeDef::default();
    collect(s, ct, false, &mut def, owner, prefix);
    def
}

fn load(s: &mut Schema, xsd: &str, prefix: char) {
    let Ok(root) = parse_xml(xsd) else { return };
    // Attribute groups first: types refer to them in any order.
    for c in root.children.iter().filter(|c| c.name == "attributeGroup") {
        if let Some(n) = c.attr("name") {
            let attrs = c.children.iter().filter(|a| a.name == "attribute").filter_map(|a| Some((a.attr("name")?.to_owned(), local(a.attr("type").unwrap_or("xs:string"))))).collect();
            s.groups.insert(n.to_owned(), attrs);
        }
    }
    for c in root.children.iter().filter(|c| c.name == "group") {
        if let Some(n) = c.attr("name") {
            s.element_groups.insert(n.to_owned(), c.clone());
        }
    }
    for c in &root.children {
        match (c.name.as_str(), c.attr("name")) {
            ("complexType", Some(n)) => {
                let d = build(s, c, n, prefix);
                s.types.insert(n.to_owned(), d);
            }
            ("simpleType", Some(n)) => {
                let base = c.children.iter().find(|x| x.name == "restriction").and_then(|r| r.attr("base")).unwrap_or("xs:string");
                s.simple.insert(n.to_owned(), local(base));
            }
            ("element", Some(n)) => {
                if let Some(t) = c.attr("type") {
                    s.roots.insert(n.to_owned(), local(t));
                }
            }
            _ => {}
        }
    }
}

/// The EWS types plus the response objects only OWA's JSON service has (they are data contracts of Exchange's
/// `Microsoft.Exchange.Services.Core.Types`, not in the public XSD): `ApproveRequestItem` and `RejectRequestItem` (both
/// `ResponseObjectType` with nothing added) and `VotingResponseItem` (`Response`), accepted by `CreateItem`.
fn types_xsd() -> String {
    const CHOICE: &str = "<xs:element name=\"PostItem\" type=\"t:PostItemType\"/>";
    let extra = format!(
        "{CHOICE}<xs:element name=\"ApproveRequestItem\" type=\"t:ApproveRequestItemType\"/><xs:element name=\"RejectRequestItem\" type=\"t:RejectRequestItemType\"/><xs:element name=\"VotingResponseItem\" type=\"t:VotingResponseItemType\"/>"
    );
    let types = "<xs:complexType name=\"ApproveRequestItemType\"><xs:complexContent><xs:extension base=\"t:WellKnownResponseObjectType\"/></xs:complexContent></xs:complexType>\
        <xs:complexType name=\"RejectRequestItemType\"><xs:complexContent><xs:extension base=\"t:WellKnownResponseObjectType\"/></xs:complexContent></xs:complexType>\
        <xs:complexType name=\"VotingResponseItemType\"><xs:complexContent><xs:extension base=\"t:WellKnownResponseObjectType\"><xs:sequence><xs:element name=\"Response\" type=\"xs:string\" minOccurs=\"0\"/></xs:sequence></xs:extension></xs:complexContent></xs:complexType>";
    // The choice of `NonEmptyArrayOfAllItemsType` (what `CreateItem.Items` is).
    let mut x = String::from(TYPES_XSD);
    if let Some(at) = x.find("name=\"NonEmptyArrayOfAllItemsType\"")
        && let Some(rel) = x[at..].find(CHOICE)
    {
        x.replace_range(at + rel..at + rel + CHOICE.len(), &extra);
    }
    if let Some(end) = x.rfind("</xs:schema>") {
        x.insert_str(end, types);
    }
    x
}

pub fn schema() -> &'static Schema {
    static S: OnceLock<Schema> = OnceLock::new();
    S.get_or_init(|| {
        let mut s = Schema::default();
        load(&mut s, &types_xsd(), 't');
        load(&mut s, MESSAGES_XSD, 'm');
        s
    })
}

impl Schema {
    /// Attributes of a type including its bases.
    fn attrs(&self, ty: &str) -> Vec<(String, String)> {
        let mut v = Vec::new();
        let mut t = Some(ty.to_owned());
        let mut depth = 0;
        while let Some(n) = t {
            let Some(d) = self.types.get(&n) else { break };
            v.extend(d.attrs.iter().cloned());
            t = d.base.clone();
            depth += 1;
            if depth > 20 {
                break;
            }
        }
        v
    }
    /// Child elements in schema order: base type first.
    fn elems(&self, ty: &str) -> Vec<ElemDef> {
        let mut chain = Vec::new();
        let mut t = Some(ty.to_owned());
        while let Some(n) = t {
            let Some(d) = self.types.get(&n) else { break };
            chain.push(d);
            t = d.base.clone();
            if chain.len() > 20 {
                break;
            }
        }
        chain.iter().rev().flat_map(|d| d.elems.iter().cloned()).collect()
    }
    fn has_text(&self, ty: &str) -> bool {
        let mut t = Some(ty.to_owned());
        let mut n = 0;
        while let Some(name) = t {
            let Some(d) = self.types.get(&name) else { return false };
            if d.text {
                return true;
            }
            t = d.base.clone();
            n += 1;
            if n > 20 {
                break;
            }
        }
        false
    }
    fn kind(&self, ty: &str) -> Kind {
        let mut t = ty.to_owned();
        for _ in 0..10 {
            match t.as_str() {
                "xs:boolean" => return Kind::Bool,
                "xs:int" | "xs:long" | "xs:short" | "xs:byte" | "xs:integer" | "xs:unsignedInt" | "xs:unsignedShort" | "xs:unsignedByte"
                | "xs:nonNegativeInteger" | "xs:positiveInteger" | "xs:unsignedLong" => return Kind::Int,
                "xs:double" | "xs:float" | "xs:decimal" => return Kind::Float,
                _ if t.starts_with("xs:") => return Kind::Str,
                _ => match self.simple.get(&t) {
                    Some(b) => t = b.clone(),
                    None => return Kind::Str,
                },
            }
        }
        Kind::Str
    }
    fn is_complex(&self, ty: &str) -> bool {
        self.types.contains_key(ty)
    }
    /// A wrapper type: only repeating children, no attributes.
    fn is_array(&self, ty: &str) -> bool {
        let e = self.elems(ty);
        !e.is_empty() && e.iter().all(|x| x.unbounded) && self.attrs(ty).is_empty() && !self.has_text(ty)
    }
    /// Some other type extends `ty`: only then does the JSON name the actual type of a value (`__type`).
    fn has_derived(&self, ty: &str) -> bool {
        // (Recipients and response objects are typed by the lab's JSON whatever the schema says of their derivations.)
        ty != "EmailAddressType" && self.types.values().any(|d| d.base.as_deref() == Some(ty))
    }
    fn derives_from(&self, ty: &str, base: &str) -> bool {
        let mut t = Some(ty.to_owned());
        for _ in 0..20 {
            match t {
                Some(n) if n == base => return true,
                Some(n) => t = self.types.get(&n).and_then(|d| d.base.clone()),
                None => return false,
            }
        }
        false
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Kind {
    Bool,
    Int,
    Float,
    Str,
}

fn scalar(k: Kind, text: &str) -> Value {
    let t = text.trim();
    match k {
        Kind::Bool => match t {
            "true" | "1" => Value::Bool(true),
            "false" | "0" => Value::Bool(false),
            _ => Value::String(text.to_owned()),
        },
        Kind::Int => t.parse::<i64>().map(Value::from).or_else(|_| t.parse::<u64>().map(Value::from)).unwrap_or_else(|_| Value::String(text.to_owned())),
        Kind::Float => t.parse::<f64>().ok().and_then(Number::from_f64).map(Value::Number).unwrap_or_else(|| Value::String(text.to_owned())),
        Kind::Str => Value::String(text.to_owned()),
    }
}

/// `FindItemResponseMessageType` -> `FindItemResponseMessage`: the name Exchange puts in `__type` for the type.
pub fn json_type_name(ty: &str) -> String {
    // Lab: the meeting message types keep their suffix (`MeetingRequestMessageType:#Exchange`).
    if ty.starts_with("Meeting") && ty.ends_with("MessageType") {
        return ty.to_owned();
    }
    // Lab: the data contract of a contact item is `Contact`.
    if ty == "ContactItemType" {
        return "Contact".to_owned();
    }
    ty.strip_suffix("Type").filter(|s| !s.is_empty()).unwrap_or(ty).to_owned()
}

// ---------------------------------------------------------------------------------------------------------------
// XML -> JSON

/// Converts a response element to JSON. `typed` adds `__type` to the object (the response root and array items).
pub fn xml_to_json(d: &Dom, ty: &str, typed: bool) -> Value {
    let s = schema();
    if !s.is_complex(ty) {
        return scalar(s.kind(ty), &d.text);
    }
    if s.is_array(ty) {
        let elems = s.elems(ty);
        let items: Vec<Value> = d
            .children
            .iter()
            .map(|c| {
                let cty = elems.iter().find(|e| e.name == c.name).map_or("xs:string", |e| e.ty.as_str());
                // The arrays of items are declared as `ItemType`, so every item names its type, also one that
                // nothing extends (`MeetingRequestMessageType`: without it OWA offers no Accept and Decline).
                let item = elems.len() > 1 && s.derives_from(cty, "ItemType");
                xml_to_json(c, cty, matches!(ty, "ArrayOfResponseMessagesType" | "NonEmptyArrayOfResponseObjectsType" | "ArrayOfRealItemsType") || item || s.has_derived(cty))
            })
            .collect();
        return if ty == "ArrayOfResponseMessagesType" {
            let mut m = Map::new();
            m.insert("Items".into(), Value::Array(items));
            Value::Object(m)
        } else {
            Value::Array(items)
        };
    }
    let mut m = Map::new();
    if typed {
        m.insert("__type".into(), Value::String(format!("{}:#Exchange", json_type_name(ty))));
    }
    let attrs = s.attrs(ty);
    for (k, v) in &d.attrs {
        let at = attrs.iter().find(|(n, _)| n == k).map_or("xs:string", |(_, t)| t.as_str());
        m.insert(k.clone(), scalar(s.kind(at), v));
    }
    let elems = s.elems(ty);
    let mut order: Vec<&str> = Vec::new();
    for c in &d.children {
        if !order.contains(&c.name.as_str()) {
            order.push(&c.name);
        }
    }
    for name in order {
        let same: Vec<&Dom> = d.children.iter().filter(|c| c.name == name).collect();
        let ed = elems.iter().find(|e| e.name == name);
        let cty = ed.map_or("xs:string", |e| e.ty.as_str());
        let polymorphic = ed.is_some_and(|e| e.unbounded);
        if polymorphic || same.len() > 1 {
            m.insert(name.to_owned(), Value::Array(same.iter().map(|c| xml_to_json(c, cty, s.has_derived(cty))).collect()));
        } else {
            m.insert(name.to_owned(), xml_to_json(same[0], cty, false));
        }
    }
    // Lab: `DataContractJsonSerializer` writes the `Value` of a body also when it is empty.
    if s.has_text(ty) && (!d.text.trim().is_empty() || ty == "BodyType") {
        m.insert("Value".into(), Value::String(d.text.clone()));
    }
    Value::Object(m)
}

// ---------------------------------------------------------------------------------------------------------------
// JSON -> XML

fn esc(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if (c as u32) < 0x20 && c != '\t' && c != '\n' && c != '\r' => {}
            c => out.push(c),
        }
    }
}

fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The type to use for an object whose `__type` names a more specific type than the declared one.
fn actual_type(s: &Schema, declared: &str, obj: &Map<String, Value>) -> String {
    let Some(Value::String(t)) = obj.get("__type") else { return declared.to_owned() };
    let name = t.split(':').next().unwrap_or("");
    for cand in [format!("{name}Type"), name.to_owned()] {
        if s.is_complex(&cand) && (cand == declared || s.derives_from(&cand, declared)) {
            return cand;
        }
    }
    declared.to_owned()
}

fn emit(out: &mut String, prefix: char, name: &str, v: &Value, ty: &str) {
    let s = schema();
    match v {
        Value::Null => {}
        Value::Object(o) => {
            let ty = actual_type(s, ty, o);
            let attrs = s.attrs(&ty);
            let elems = s.elems(&ty);
            out.push_str(&format!("<{prefix}:{name}"));
            for (k, val) in o {
                if attrs.iter().any(|(n, _)| n == k)
                    && let Some(t) = text_of(val)
                {
                    out.push_str(&format!(" {k}=\""));
                    esc(&t, out);
                    out.push('"');
                }
            }
            out.push('>');
            for ed in &elems {
                let Some(val) = o.get(&ed.name) else { continue };
                match val {
                    Value::Array(items) if ed.unbounded => {
                        for it in items {
                            emit(out, ed.prefix, &ed.name, it, &ed.ty);
                        }
                    }
                    Value::Array(items) => {
                        // Wrapper type (`ParentFolderIds`): the element names come from the items.
                        out.push_str(&format!("<{}:{}>", ed.prefix, ed.name));
                        let inner = s.elems(&ed.ty);
                        for it in items {
                            if let Some(ie) = pick_item_elem(&inner, it) {
                                emit(out, ie.prefix, &ie.name, it, &ie.ty);
                            }
                        }
                        out.push_str(&format!("</{}:{}>", ed.prefix, ed.name));
                    }
                    other => match other.get("__type").and_then(Value::as_str).and_then(|t| t.split(':').next()).and_then(path_elem) {
                        Some(p) if ed.name == "Path" => emit(out, p.prefix, &p.name, other, &p.ty),
                        _ => {
                            emit(out, ed.prefix, &ed.name, other, &ed.ty);
                            if matches!(ty.as_str(), "SetItemFieldType" | "AppendToItemFieldType") {
                                add_json_only_members(out, ed, other);
                            }
                        }
                    },
                }
            }
            if s.has_text(&ty)
                && let Some(Value::String(t)) = o.get("Value")
            {
                esc(t, out);
            }
            out.push_str(&format!("</{prefix}:{name}>"));
        }
        other => {
            if let Some(t) = text_of(other) {
                out.push_str(&format!("<{prefix}:{name}>"));
                esc(&t, out);
                out.push_str(&format!("</{prefix}:{name}>"));
            }
        }
    }
}

/// The object of a `SetItemField` / `AppendToItemField` may hold a member the EWS schema lacks: OWA's JSON contract has more
/// (`DocLinks`, `MentionsEx`: `[XmlIgnore]` or newer `[DataMember]`s of `ItemType`). Exchange counts it as the one property of
/// the change (an empty array included, null not), so it must reach the property check: it is written as an empty element
/// before the object's end tag. Only names that are a property path count; the serializer ignores unknown members.
fn add_json_only_members(out: &mut String, elem: &ElemDef, obj: &Value) {
    let s = schema();
    let Value::Object(o) = obj else { return };
    let ty = actual_type(s, &elem.ty, o);
    let elems = s.elems(&ty);
    let attrs = s.attrs(&ty);
    let extra: String = o
        .iter()
        .filter(|(k, v)| !v.is_null() && !elems.iter().any(|e| e.name == **k) && !attrs.iter().any(|(n, _)| n == *k))
        .filter(|(k, _)| field_uri_table().values().any(|u| u.split_once(':').is_some_and(|(_, n)| n == k.as_str())))
        .map(|(k, _)| format!("<t:{k}></t:{k}>"))
        .collect();
    let end = format!("</{}:{}>", elem.prefix, elem.name);
    if !extra.is_empty() && out.ends_with(&end) {
        out.insert_str(out.len() - end.len(), &extra);
    }
}

/// The EWS element for a property path class of OWA's JSON (`PropertyUri` is `FieldURI`, ...).
fn path_elem(json_type: &str) -> Option<ElemDef> {
    let (name, ty) = match json_type {
        "PropertyUri" => ("FieldURI", "PathToUnindexedFieldType"),
        "ExtendedPropertyUri" => ("ExtendedFieldURI", "PathToExtendedFieldType"),
        "DictionaryPropertyUri" => ("IndexedFieldURI", "PathToIndexedFieldType"),
        _ => return None,
    };
    Some(ElemDef { name: name.into(), ty: ty.into(), unbounded: false, prefix: 't' })
}

fn pick_item_elem(inner: &[ElemDef], item: &Value) -> Option<ElemDef> {
    let t = item.get("__type").and_then(Value::as_str).and_then(|t| t.split(':').next());
    if let Some(p) = t.and_then(path_elem) {
        return Some(p);
    }
    if inner.len() == 1 {
        return inner.first().cloned();
    }
    let t = t?;
    inner.iter().find(|e| e.name == t || json_type_name(&e.ty) == t).cloned()
}

/// `PropertyUriEnum` (JSON: the C# member name, `FolderDisplayName`) to the EWS `FieldURI` text (`folder:DisplayName`).
fn field_uri_table() -> &'static HashMap<String, String> {
    static T: OnceLock<HashMap<String, String>> = OnceLock::new();
    T.get_or_init(|| serde_json::from_str(include_str!("data/field_uri.json")).unwrap_or_default())
}

/// Rewrites every `FieldURI` string in the request from OWA's enum name to the EWS name.
fn map_field_uris(v: &mut Value) {
    match v {
        Value::Object(o) => {
            for (k, x) in o.iter_mut() {
                if k == "FieldURI"
                    && let Value::String(s) = x
                    && !s.contains(':')
                    && let Some(m) = field_uri_table().get(s.as_str())
                {
                    *s = m.clone();
                } else {
                    map_field_uris(x);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(map_field_uris),
        _ => {}
    }
}

/// `TargetFolderId` is one object with a `BaseFolderId` member in OWA's JSON (`TargetFolderId.BaseFolderId`); in EWS XML
/// the folder id element is the child itself (`<ParentFolderId><DistinguishedFolderId/></ParentFolderId>`).
fn flatten_target_folder_ids(v: &mut Value) {
    match v {
        Value::Object(o) => {
            if let Some(Value::Object(inner)) = o.remove("BaseFolderId") {
                let name = inner.get("__type").and_then(Value::as_str).and_then(|t| t.split(':').next()).unwrap_or("FolderId").to_owned();
                o.insert(name, Value::Object(inner));
            }
            o.values_mut().for_each(flatten_target_folder_ids);
        }
        Value::Array(a) => a.iter_mut().for_each(flatten_target_folder_ids),
        _ => {}
    }
}

/// `Recurrence` is `{"RecurrencePattern": {...}, "RecurrenceRange": {...}}` in the JSON contract; in the XML form each is an
/// element named after its type (`<t:DailyRecurrence>`, `<t:EndDateRecurrence>`).
fn flatten_recurrence(v: &mut Value) {
    match v {
        Value::Object(o) => {
            for member in ["RecurrencePattern", "RecurrenceRange"] {
                let name = o.get(member).and_then(|m| m.get("__type")).and_then(Value::as_str).and_then(|t| t.split(':').next()).map(str::to_owned);
                if let Some(name) = name
                    && let Some(m) = o.remove(member)
                {
                    o.insert(name, m);
                }
            }
            o.values_mut().for_each(flatten_recurrence);
        }
        Value::Array(a) => a.iter_mut().for_each(flatten_recurrence),
        _ => {}
    }
}

/// Two members of a calendar item have another name in the JSON contract: the show-as state `FreeBusyType` is the XML
/// element `LegacyFreeBusyStatus`, and a `Location` object is the `EnhancedLocation` (the XML `Location` is a string).
fn rename_calendar_members(v: &mut Value) {
    match v {
        Value::Object(o) => {
            if o.get("__type").and_then(Value::as_str).is_some_and(|t| t.starts_with("CalendarItem:"))
                && let Some(x) = o.remove("FreeBusyType")
            {
                o.insert("LegacyFreeBusyStatus".into(), x);
            }
            if o.get("__type").and_then(Value::as_str).is_some_and(|t| t.starts_with("CalendarItem:"))
                && o.get("Location").is_some_and(Value::is_object)
                && let Some(x) = o.remove("Location")
            {
                o.insert("EnhancedLocation".into(), x);
            }
            o.values_mut().for_each(rename_calendar_members);
        }
        Value::Array(a) => a.iter_mut().for_each(rename_calendar_members),
        _ => {}
    }
}

/// `FolderChange.FolderId` is typed by its `__type`: the client names a default folder (the "Assign policy" menu of
/// Drafts) by `DistinguishedFolderId`, which in EWS XML is its own element.
fn name_changed_folders(body: &mut Value) {
    let Some(changes) = body.get_mut("FolderChanges").and_then(Value::as_array_mut) else { return };
    for change in changes.iter_mut().filter_map(Value::as_object_mut) {
        let distinguished = change.get("FolderId").and_then(|f| f.get("__type")).and_then(Value::as_str).is_some_and(|t| t.starts_with("DistinguishedFolderId:"));
        if distinguished && let Some(id) = change.remove("FolderId") {
            change.insert("DistinguishedFolderId".into(), id);
        }
    }
}

/// The client writes `ConversationAction.RetentionPolicyType` as the number of the enum (`RetentionType`: Delete, Archive),
/// which the data contract takes and the EWS schema does not.
fn name_retention_types(body: &mut Value) {
    let Some(actions) = body.get_mut("ConversationActions").and_then(Value::as_array_mut) else { return };
    for a in actions {
        if let Some(t) = a.get_mut("RetentionPolicyType")
            && let Some(name) = match t.as_u64() {
                Some(0) => Some("Delete"),
                Some(1) => Some("Archive"),
                _ => None,
            }
        {
            *t = Value::String(name.to_owned());
        }
    }
}

/// OWA's JSON requests carry a few members whose EWS XML form is another element: `Paging` (a `BasePagingType`) is
/// `IndexedPageItemView` / `IndexedPageFolderView` / `FractionalPageItemView` / `FractionalPageFolderView` /
/// `CalendarView` (`Services.Core.Types.FindItemRequest`, `FindFolderRequest`, `IndexedPageView`, `FractionalPageView`,
/// `CalendarPageView`), and `SortOrder` is an array of `SortResults` (`Path` + `Order`) where EWS has `FieldOrder`.
/// This rewrites those members in place so [`json_to_xml`] sees the EWS shape.
pub fn owa_members_to_ews(action: &str, body: &mut Value) {
    map_field_uris(body);
    flatten_target_folder_ids(body);
    flatten_recurrence(body);
    rename_calendar_members(body);
    if action == "ApplyConversationAction" {
        name_retention_types(body);
    }
    if action == "UpdateFolder" {
        name_changed_folders(body);
    }
    let Some(o) = body.as_object_mut() else { return };
    if let Some(Value::Object(p)) = o.remove("Paging") {
        let kind = p.get("__type").and_then(Value::as_str).and_then(|t| t.split(':').next()).unwrap_or("");
        let folder = action == "FindFolder";
        let (name, mut keep): (&str, Map<String, Value>) = match kind {
            "IndexedPageView" => (if folder { "IndexedPageFolderView" } else { "IndexedPageItemView" }, Map::new()),
            "FractionalPageView" => (if folder { "FractionalPageFolderView" } else { "FractionalPageItemView" }, Map::new()),
            "CalendarPageView" => ("CalendarView", Map::new()),
            _ => ("", Map::new()),
        };
        if !name.is_empty() {
            for k in ["BasePoint", "Offset", "MaxEntriesReturned", "Numerator", "Denominator", "StartDate", "EndDate"] {
                if let Some(v) = p.get(k).filter(|v| !v.is_null()) {
                    keep.insert(k.to_owned(), v.clone());
                }
            }
            o.insert(name.to_owned(), Value::Object(keep));
        }
    }
    // (`GetConversationItems` has a plain `SortOrder` value, `ConversationNodeSortOrder`: leave it alone.)
    if o.get("SortOrder").is_some_and(Value::is_array)
        && let Some(Value::Array(orders)) = o.remove("SortOrder")
    {
        let fields: Vec<Value> = orders
            .iter()
            .filter_map(|so| {
                let path = so.get("Path")?.clone();
                Some(json!({"Order": so.get("Order").cloned().unwrap_or(Value::from("Ascending")), "Path": path}))
            })
            .collect();
        if !fields.is_empty() {
            o.insert("SortOrder".into(), Value::Array(fields));
        }
    }
}

/// Builds the request element `<m:Action ...>` from the JSON `Body`. `None` when the action has no EWS schema.
pub fn json_to_xml(action: &str, body: &Value) -> Option<String> {
    let s = schema();
    let ty = s.roots.get(action)?;
    let mut inner = String::new();
    let empty = Map::new();
    let obj = body.as_object().unwrap_or(&empty);
    emit(&mut inner, 'm', action, &Value::Object(obj.clone()), ty);
    // Declare the namespaces on the root element.
    let first = inner.find('>')?;
    let head_end = if inner[..first].ends_with('/') { first - 1 } else { first };
    Some(format!("{} xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\"{}", &inner[..head_end], &inner[head_end..]))
}

/// The response root type for an action (`FindItem` -> `FindItemResponseType`).
pub fn response_type(action: &str) -> Option<&'static str> {
    schema().roots.get(&format!("{action}Response")).map(String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn schema_knows_the_core_types() {
        let s = schema();
        assert!(s.is_complex("FindItemType"));
        assert_eq!(s.roots.get("FindItem").map(String::as_str), Some("FindItemType"));
        assert!(s.attrs("FindItemType").iter().any(|(n, _)| n == "Traversal"));
        assert!(s.is_array("NonEmptyArrayOfBaseFolderIdsType"));
        assert!(s.is_array("ArrayOfResponseMessagesType"));
        assert_eq!(s.kind("xs:boolean"), Kind::Bool);
    }

    #[test]
    fn find_item_request_becomes_ews_xml() {
        let body = json!({
            "__type": "FindItemRequest:#Exchange",
            "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"},
            "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}],
            "Traversal": "Shallow",
            "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 25},
            "ShapeName": "MailListItem"
        });
        let xml = json_to_xml("FindItem", &body).unwrap();
        assert!(xml.starts_with("<m:FindItem Traversal=\"Shallow\" xmlns:m="), "{xml}");
        let d = parse_xml(&xml).unwrap();
        assert_eq!(d.name, "FindItem");
        let names: Vec<&str> = d.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["ItemShape", "ParentFolderIds"], "{xml}");
        let ids = &d.children[1];
        assert_eq!(ids.children[0].name, "DistinguishedFolderId");
        assert_eq!(ids.children[0].attr("Id"), Some("inbox"));
    }

    #[test]
    fn find_conversation_request_becomes_ews_xml() {
        let mut body = json!({
            "__type": "FindConversationRequest:#Exchange", "ShapeName": "ConversationListView",
            "ConversationShape": {"__type": "ConversationResponseShape:#Exchange", "BaseShape": "IdOnly",
                "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "ConversationPreview"}]},
            "ParentFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}},
            "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 25},
            "SortOrder": [{"__type": "SortResults:#Exchange", "Order": "Descending", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "ConversationLastDeliveryTime"}}]
        });
        owa_members_to_ews("FindConversation", &mut body);
        let xml = json_to_xml("FindConversation", &body).unwrap();
        assert!(xml.contains("<m:IndexedPageItemView"), "{xml}");
        assert!(xml.contains("<m:ParentFolderId><t:DistinguishedFolderId Id=\"inbox\">"), "{xml}");
        assert!(xml.contains("FieldURI=\"conversation:LastDeliveryTime\""), "{xml}");
        assert!(xml.contains("<m:ConversationShape><t:BaseShape>IdOnly</t:BaseShape>"), "{xml}");
    }

    #[test]
    fn owa_only_members_are_rewritten_to_ews() {
        let mut body = json!({
            "FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "Default", "AdditionalProperties": [
                {"__type": "ExtendedPropertyUri:#Exchange", "PropertyTag": "0x10f4", "PropertyType": "Boolean"},
                {"__type": "PropertyUri:#Exchange", "FieldURI": "FolderClass"},
                {"__type": "PropertyUri:#Exchange", "FieldURI": "FolderDisplayName"}]},
            "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "msgfolderroot"}], "Traversal": "Deep",
            "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 25}
        });
        owa_members_to_ews("FindFolder", &mut body);
        let xml = json_to_xml("FindFolder", &body).unwrap();
        assert!(xml.contains("<t:FieldURI FieldURI=\"folder:FolderClass\"></t:FieldURI>"), "{xml}");
        assert!(xml.contains("FieldURI=\"folder:DisplayName\""), "{xml}");
        assert!(xml.contains("<t:ExtendedFieldURI PropertyTag=\"0x10f4\" PropertyType=\"Boolean\"></t:ExtendedFieldURI>"), "{xml}");
        assert!(xml.contains("<m:IndexedPageFolderView BasePoint=\"Beginning\" MaxEntriesReturned=\"25\" Offset=\"0\"></m:IndexedPageFolderView>"), "{xml}");
        let mut sort = json!({"SortOrder": [{"__type": "SortResults:#Exchange", "Order": "Descending", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "DateTimeReceived"}}],
            "ItemShape": {"BaseShape": "IdOnly"}, "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}], "Traversal": "Shallow"});
        owa_members_to_ews("FindItem", &mut sort);
        let xml = json_to_xml("FindItem", &sort).unwrap();
        assert!(xml.contains("<t:FieldOrder Order=\"Descending\"><t:FieldURI FieldURI=\"item:DateTimeReceived\"></t:FieldURI></t:FieldOrder>"), "{xml}");
    }

    #[test]
    fn response_becomes_owa_json() {
        let xml = r#"<m:FindFolderResponse xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types"><m:ResponseMessages><m:FindFolderResponseMessage ResponseClass="Success"><m:ResponseCode>NoError</m:ResponseCode><m:RootFolder IndexedPagingOffset="1" TotalItemsInView="1" IncludesLastItemInRange="true"><t:Folders><t:Folder><t:FolderId Id="AAA" ChangeKey="CK"/><t:DisplayName>Inbox</t:DisplayName><t:TotalCount>3</t:TotalCount></t:Folder></t:Folders></m:RootFolder></m:FindFolderResponseMessage></m:ResponseMessages></m:FindFolderResponse>"#;
        let d = parse_xml(xml).unwrap();
        let ty = response_type("FindFolder").unwrap();
        let v = xml_to_json(&d, ty, true);
        assert_eq!(v["__type"], "FindFolderResponse:#Exchange");
        let msg = &v["ResponseMessages"]["Items"][0];
        assert_eq!(msg["__type"], "FindFolderResponseMessage:#Exchange");
        assert_eq!(msg["ResponseClass"], "Success");
        assert_eq!(msg["ResponseCode"], "NoError");
        let root = &msg["RootFolder"];
        assert_eq!(root["TotalItemsInView"], 1);
        assert_eq!(root["IncludesLastItemInRange"], true);
        let f = &root["Folders"][0];
        assert_eq!(f["__type"], "Folder:#Exchange");
        assert_eq!(f["FolderId"]["Id"], "AAA");
        assert_eq!(f["TotalCount"], 3);
        assert_eq!(f["DisplayName"], "Inbox");
    }

    #[test]
    fn create_item_message_with_recipients_and_body() {
        let body = json!({
            "__type": "CreateItemRequest:#Exchange",
            "MessageDisposition": "SendAndSaveCopy",
            "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "sentitems"}},
            "Items": [{
                "__type": "Message:#Exchange",
                "Subject": "hi",
                "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "HTML", "Value": "<b>x</b> & y"},
                "ToRecipients": [{"__type": "EmailAddressWrapper:#Exchange", "Name": "Bob", "EmailAddress": "bob@example.test", "RoutingType": "SMTP", "MailboxType": "Mailbox"}]
            }]
        });
        let xml = json_to_xml("CreateItem", &body).unwrap();
        let d = parse_xml(&xml).unwrap();
        assert_eq!(d.attr("MessageDisposition"), Some("SendAndSaveCopy"));
        let items = d.children.iter().find(|c| c.name == "Items").unwrap();
        let msg = &items.children[0];
        assert_eq!(msg.name, "Message");
        let body = msg.children.iter().find(|c| c.name == "Body").unwrap();
        assert_eq!((body.attr("BodyType"), body.text.as_str()), (Some("HTML"), "<b>x</b> & y"));
        let to = msg.children.iter().find(|c| c.name == "ToRecipients").unwrap();
        assert_eq!(to.children[0].name, "Mailbox");
    }
}
