//! Values of the DDI table and their JSON form.
//!
//! The cells of the `DataTable` are .NET objects; on the wire they become the `JsonDictionary<object>` of a row
//! (`DDIHelper.PrepareVariableForSerialization`, DataContractJsonSerializer). exmail's cmdlets give `Typed` values
//! (`ex_directory::shell::invoke`), the client gives JSON: both are mapped into [`V`].

use ex_directory::shell::Value;
use ex_directory::shell::invoke::Typed;
use std::collections::HashMap;

/// The longest string a value or an expression result may reach.
pub const MAX_STRING: usize = 1 << 20;
/// Deepest nesting accepted in client JSON values.
const MAX_JSON_DEPTH: usize = 16;

/// The keys of the `Hashtable` `DDIHelper.ConvertTo{Add,Remove}HashTable` builds, as members of a [`V::Obj`].
pub(crate) const HASH_ADD: &str = "\u{1}add";
pub(crate) const HASH_REMOVE: &str = "\u{1}remove";

#[derive(Debug, Clone, PartialEq)]
pub enum V {
    /// `null` and `DBNull`.
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    List(Vec<V>),
    /// `Identity:ECP`: `RawIdentity` and `DisplayName`.
    Id { raw: String, display: String },
    /// A client object without a type we know (kept for round trips of values such as `LastErrorContext`).
    Obj(Vec<(String, V)>),
}

impl V {
    #[cfg(test)]
    pub fn str(s: impl Into<String>) -> V {
        V::Str(s.into())
    }

    /// `DDIHelper.IsEmptyValue`: null, DBNull, an empty collection, an empty string.
    pub fn is_empty_value(&self) -> bool {
        match self {
            V::Null => true,
            V::Str(s) => s.is_empty(),
            V::List(l) => l.is_empty(),
            V::Obj(o) => o.is_empty(),
            V::Id { raw, .. } => raw.is_empty(),
            V::Bool(_) | V::Int(_) => false,
        }
    }

    /// `Convert.ToString` of the value (`True`/`False` for booleans, as .NET prints them).
    pub fn to_text(&self) -> String {
        match self {
            V::Null => String::new(),
            V::Bool(true) => "True".into(),
            V::Bool(false) => "False".into(),
            V::Int(i) => i.to_string(),
            V::Str(s) => s.clone(),
            V::Id { raw, .. } => raw.clone(),
            V::List(l) => l.iter().map(V::to_text).collect::<Vec<_>>().join(","),
            V::Obj(_) => String::new(),
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            V::Bool(b) => Some(*b),
            V::Str(s) if s.eq_ignore_ascii_case("true") => Some(true),
            V::Str(s) if s.eq_ignore_ascii_case("false") => Some(false),
            _ => None,
        }
    }

    /// The value as a cmdlet parameter (`Command.AddParameter(name, value)`): identities travel as their raw text.
    pub fn to_param(&self) -> Value {
        match self {
            V::Null => Value::Null,
            V::Bool(b) => Value::Bool(*b),
            V::Int(i) => Value::Int(*i),
            V::Str(s) => Value::Str(s.clone()),
            V::Id { raw, .. } => Value::Str(raw.clone()),
            V::List(l) => Value::List(l.iter().map(|i| if let V::Obj(o) = i { super::workflow::connectors::entry_text(o).unwrap_or_default() } else { i.to_text() }).collect()),
            V::Obj(o) if !o.is_empty() && o.iter().all(|(k, _)| k == HASH_ADD || k == HASH_REMOVE) => {
                let items = |key: &str| match o.iter().find(|(k, _)| k == key) {
                    Some((_, V::List(l))) => l.iter().map(V::to_text).collect(),
                    _ => Vec::new(),
                };
                Value::Table { add: items(HASH_ADD), remove: items(HASH_REMOVE) }
            }
            V::Obj(o) => super::workflow::connectors::entry_text(o).map_or(Value::Null, Value::Str),
        }
    }

    /// From a cmdlet output property.
    pub fn from_typed(t: &Typed) -> V {
        match t {
            Typed::Null => V::Null,
            Typed::Str(s) => V::Str(s.clone()),
            Typed::Bool(b) => V::Bool(*b),
            Typed::Int(i) => V::Int(*i),
            Typed::List(l) => V::List(l.iter().map(|s| V::Str(s.clone())).collect()),
        }
    }

    /// From client JSON (`DDIParameters`). `Identity:ECP` objects become [`V::Id`]; a missing or empty `RawIdentity` is refused
    /// (`Identity.RawIdentity`: `FaultIfNullOrEmpty("RawIdentity cannot be null.")`).
    pub fn from_json(j: &serde_json::Value) -> Result<V, String> {
        Self::from_json_at(j, 0)
    }

    fn from_json_at(j: &serde_json::Value, depth: usize) -> Result<V, String> {
        if depth > MAX_JSON_DEPTH {
            return Err("The maximum nesting depth was exceeded.".into());
        }
        use serde_json::Value as J;
        Ok(match j {
            J::Null => V::Null,
            J::Bool(b) => V::Bool(*b),
            J::Number(n) => match n.as_i64() {
                Some(i) => V::Int(i),
                None => V::Str(n.to_string()),
            },
            J::String(s) => V::Str(s.clone()),
            J::Array(a) => V::List(a.iter().map(|x| Self::from_json_at(x, depth + 1)).collect::<Result<_, _>>()?),
            J::Object(o) => {
                if o.get("__type").and_then(J::as_str).is_some_and(|t| t.starts_with("Identity:")) || (o.contains_key("RawIdentity") && o.len() <= 3) {
                    return Ok(V::Id { raw: identity_raw(j)?, display: o.get("DisplayName").and_then(J::as_str).map(str::to_owned).unwrap_or_default() }.with_default_display());
                }
                V::Obj(o.iter().filter(|(k, _)| *k != "__type").map(|(k, v)| Ok((k.clone(), Self::from_json_at(v, depth + 1)?))).collect::<Result<_, String>>()?)
            }
        })
    }

    /// `Identity.OnDeserialized`: an empty display name is the raw identity.
    fn with_default_display(self) -> V {
        match self {
            V::Id { raw, display } if display.is_empty() => V::Id { display: raw.clone(), raw },
            v => v,
        }
    }
}

/// The `RawIdentity` of a client identity object; empty or missing is a fault (`RawIdentity cannot be null.`).
pub fn identity_raw(j: &serde_json::Value) -> Result<String, String> {
    match j.get("RawIdentity").and_then(serde_json::Value::as_str) {
        Some(s) if !s.is_empty() => Ok(s.to_owned()),
        _ => Err("RawIdentity cannot be null.".into()),
    }
}

/// Appends the `DataContractJsonSerializer` form of a value.
pub fn write_json(out: &mut String, v: &V) {
    match v {
        V::Null => out.push_str("null"),
        V::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        V::Int(i) => out.push_str(&i.to_string()),
        V::Str(s) => out.push_str(&crate::fault::js_string(s)),
        V::List(l) => {
            out.push('[');
            for (i, x) in l.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(out, x);
            }
            out.push(']');
        }
        V::Id { raw, display } => {
            out.push_str("{\"__type\":\"Identity:ECP\",\"DisplayName\":");
            out.push_str(&crate::fault::js_string(display));
            out.push_str(",\"RawIdentity\":");
            out.push_str(&crate::fault::js_string(raw));
            out.push('}');
        }
        V::Obj(o) => {
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&crate::fault::js_string(k));
                out.push(':');
                write_json(out, x);
            }
            out.push('}');
        }
    }
}

/// A row of the table: column name (case-insensitive) to value. A column that is not in the map is DBNull.
#[derive(Debug, Clone, Default)]
pub struct Row {
    cells: HashMap<String, V>,
}

impl Row {
    pub fn get(&self, col: &str) -> V {
        self.cells.get(&col.to_ascii_lowercase()).cloned().unwrap_or(V::Null)
    }
    pub fn set(&mut self, col: &str, v: V) {
        self.cells.insert(col.to_ascii_lowercase(), v);
    }
}
