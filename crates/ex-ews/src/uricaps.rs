//! What the server's `PropertyUriEnum` (`UnindexedFieldURIType`, 829 members) allows per object type.
//!
//! The table (`uri_caps.txt`, one line per `FieldURI`) records, for each path:
//! - whether it can sort or group (`BaseGroupByType.PropertyPathToPropertyDefinition`: the path is in `SearchSchemaMap`
//!   and the property definition has the sort capability, else `ErrorUnsupportedPathForSortGroup`);
//! - the answer to `Exists` on an item / on a folder (`ExistsFilterConverter`: `ErrorInvalidPropertyForExists` for the
//!   message flags, `BaseLeafFilterConverter.GetAndValidatePropertyDefinitionForQuery`: `ErrorUnsupportedPathForQuery`
//!   when the path is not queryable, `ErrorRestrictionTooComplex` when the store cannot restrict on it);
//! - the same for `IsEqualTo` (comparisons) and `Contains`;
//! - for every object schema (message, calendar item, contact, task, post item, distribution list, and the four folder
//!   schemas) whether the path is a member and which of set / delete / append its `PropertyInformation` implements
//!   (`UpdatePropertyList.CreatePropertyList`).
//!
//! The membership and the capabilities were read from the lab Exchange SE build with one request per path and
//! object type (`tests/live/ews_compare.py` cases cover the shapes), then cross-checked with `SearchSchemaMap`.
//! Columns: `path sort group exists exists-folder eq contains msg cal con tsk post dl folder cal-folder task-folder
//! contacts-folder`. Object columns are three characters: `s`/`d`/`a` when set/delete/append are implemented, `.` when
//! not, `---` when the schema does not have the path.

use crate::error::{EwsError, R};
use crate::xml::{NS_T, Node, Out};
use std::collections::HashMap;
use std::sync::OnceLock;

/// The object schemas of the table, in column order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Schema {
    Message = 0,
    Calendar = 1,
    Contact = 2,
    Task = 3,
    Post = 4,
    DistList = 5,
    Folder = 6,
    CalendarFolder = 7,
    TaskFolder = 8,
    ContactsFolder = 9,
}

/// The result of `Exists`/comparison validation on one path.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Query {
    Ok,
    /// `ErrorUnsupportedPathForQuery`.
    Unsupported,
    /// `ErrorInvalidPropertyForExists` (a message flag: "Use IsEqualTo instead").
    ForExists,
    /// `ErrorRestrictionTooComplex` ("Cannot create restriction").
    TooComplex,
    /// `ErrorContainsFilterWrongType` (`Contains` on a property that is not a string).
    WrongType,
}

pub struct Row {
    pub sort: bool,
    pub group: bool,
    pub exists_item: Query,
    pub exists_folder: Query,
    pub eq: Query,
    pub contains: Query,
    /// (set, delete, append) per schema, `None` when the schema lacks the path.
    schemas: [Option<(bool, bool, bool)>; 10],
}

impl Row {
    /// `None`: the schema does not have the property (`ErrorInvalidPropertyRequest`).
    pub fn schema(&self, s: Schema) -> Option<(bool, bool, bool)> {
        self.schemas[s as usize]
    }
}

fn query(c: &str) -> Query {
    match c {
        "o" => Query::Ok,
        "e" => Query::ForExists,
        "c" => Query::TooComplex,
        "w" => Query::WrongType,
        _ => Query::Unsupported,
    }
}

fn table() -> &'static HashMap<String, Row> {
    static T: OnceLock<HashMap<String, Row>> = OnceLock::new();
    T.get_or_init(|| {
        let mut m = HashMap::new();
        for line in include_str!("uri_caps.txt").lines() {
            let f: Vec<&str> = line.split(' ').collect();
            if f.len() != 17 {
                continue;
            }
            let mut schemas = [None; 10];
            for (i, s) in f[7..17].iter().enumerate() {
                let b = s.as_bytes();
                schemas[i] = (*s != "---").then(|| (b[0] == b's', b[1] == b'd', b[2] == b'a'));
            }
            m.insert(
                f[0].to_ascii_lowercase(),
                Row { sort: f[1] == "y", group: f[2] == "y", exists_item: query(f[3]), exists_folder: query(f[4]), eq: query(f[5]), contains: query(f[6]), schemas },
            );
        }
        m
    })
}

/// The value type a comparison constant must convert to (`BaseConverter.GetConverterForPropertyDefinition(property).ConvertToObject`).
/// Paths that are not listed in `uri_kinds.txt` are strings: any constant converts.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Bool,
    I16,
    I32,
    I64,
    Float,
    Guid,
    DateTime,
    Base64,
    /// The names an enumeration converter parses (case sensitive).
    Enum(Vec<String>),
}

fn kinds() -> &'static HashMap<String, Kind> {
    static T: OnceLock<HashMap<String, Kind>> = OnceLock::new();
    T.get_or_init(|| {
        let mut m = HashMap::new();
        for line in include_str!("uri_kinds.txt").lines() {
            let Some((path, k)) = line.split_once(' ') else { continue };
            let kind = match k {
                "bool" => Kind::Bool,
                "i16" => Kind::I16,
                "i32" => Kind::I32,
                "i64" => Kind::I64,
                "float" => Kind::Float,
                "guid" => Kind::Guid,
                "dt" => Kind::DateTime,
                "b64" => Kind::Base64,
                other => match other.strip_prefix("enum:") {
                    Some(names) => Kind::Enum(names.split('|').map(str::to_owned).collect()),
                    None => continue,
                },
            };
            m.insert(path.to_ascii_lowercase(), kind);
        }
        m
    })
}

/// .NET `NumberStyles.Integer` with the invariant culture: surrounding white space and one sign.
fn parse_integer(s: &str, min: i64, max: i64) -> bool {
    let t = s.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r'));
    let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && t.parse::<i128>().is_ok_and(|v| v >= i128::from(min) && v <= i128::from(max))
}

/// `DateTime.Parse(s, InvariantCulture)` accepts nearly every date and time notation; the ISO forms are checked exactly, any
/// other text with the shape of a date (digits with a date or time separator, or a month name) is accepted too, so a query the
/// original answers is never refused. Plain words and bare numbers are not dates (lab).
fn parse_date_time(s: &str) -> bool {
    let t = s.trim();
    if chrono::DateTime::parse_from_rfc3339(t).is_ok() {
        return true;
    }
    let digits = t.bytes().filter(u8::is_ascii_digit).count();
    let separated = t.contains(['-', '/', ':', '.']);
    let month = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"].iter().any(|m| t.to_ascii_lowercase().contains(m));
    (digits >= 4 && separated && !t.starts_with('-') && !t.contains(|c: char| c.is_ascii_alphabetic() && !matches!(c, 'T' | 'Z' | 't' | 'z'))) || (month && digits >= 1)
}

fn valid_constant(kind: &Kind, v: &str) -> bool {
    match kind {
        Kind::Bool => matches!(v.to_ascii_lowercase().as_str(), "true" | "false" | "1" | "0"),
        Kind::I16 => parse_integer(v, i64::from(i16::MIN), i64::from(i16::MAX)),
        Kind::I32 => parse_integer(v, i64::from(i32::MIN), i64::from(i32::MAX)),
        Kind::I64 => parse_integer(v, i64::MIN, i64::MAX),
        Kind::Float => v.trim().replace(',', "").parse::<f64>().is_ok(),
        Kind::Guid => uuid::Uuid::parse_str(v.trim().trim_start_matches('(').trim_end_matches(')')).is_ok(),
        Kind::DateTime => parse_date_time(v),
        Kind::Base64 => {
            let clean: String = v.split_whitespace().collect();
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, clean).is_ok()
        }
        Kind::Enum(names) => names.iter().any(|n| n == v),
    }
}

/// The row of a `FieldURI` value (case-insensitive), `None` for a path outside the enumeration.
pub fn row(uri: &str) -> Option<&'static Row> {
    table().get(&uri.to_ascii_lowercase())
}

/// The members of `DictionaryURIType` (`DictionaryUriEnum`): the paths `IndexedFieldURI` may name.
const DICTIONARY_URIS: &[&str] = &[
    "item:InternetMessageHeader",
    "contacts:ImAddress",
    "contacts:PhysicalAddress",
    "contacts:PhoneNumber",
    "contacts:EmailAddress",
    "contacts:PhysicalAddress:Street",
    "contacts:PhysicalAddress:City",
    "contacts:PhysicalAddress:State",
    "contacts:PhysicalAddress:CountryOrRegion",
    "contacts:PhysicalAddress:PostalCode",
    "distributionlist:Members:Member",
];

/// Is the path of an `IndexedFieldURI` in the enumeration? (Lab: another value is an ErrorInvalidRequest fault.)
pub fn is_dictionary_uri(uri: &str) -> bool {
    DICTIONARY_URIS.contains(&uri)
}

const PHONE_KEYS: &[&str] = &[
    "AssistantPhone", "BusinessFax", "BusinessPhone", "BusinessPhone2", "Callback", "CarPhone", "CompanyMainPhone", "HomeFax", "HomePhone", "HomePhone2", "Isdn",
    "MobilePhone", "OtherFax", "OtherTelephone", "Pager", "PrimaryPhone", "RadioPhone", "Telex", "TtyTddPhone",
];
const ADDRESS_KEYS: &[&str] = &["Business", "Home", "Other"];

pub(crate) fn indexed_path_known(uri: &str, index: &str) -> bool {
    let is = |list: &[&str]| list.iter().any(|k| k.eq_ignore_ascii_case(index));
    match uri.to_ascii_lowercase().as_str() {
        "item:internetmessageheader" => !index.is_empty(),
        "contacts:emailaddress" => is(&["EmailAddress1", "EmailAddress2", "EmailAddress3", "OriginalDisplayName1", "OriginalDisplayName2", "OriginalDisplayName3"]),
        "contacts:imaddress" => is(&["ImAddress1", "ImAddress2", "ImAddress3"]),
        "contacts:phonenumber" => is(PHONE_KEYS),
        "contacts:physicaladdress:street" | "contacts:physicaladdress:city" | "contacts:physicaladdress:state" | "contacts:physicaladdress:countryorregion" | "contacts:physicaladdress:postalcode" => is(ADDRESS_KEYS),
        _ => false,
    }
}

/// The `Key` values of an `Entry` of a contact dictionary (`EmailAddressKeyType`, `PhoneNumberKeyType`, `ImAddressKeyType`,
/// `PhysicalAddressKeyType`); a value outside them fails deserialization (lab: ErrorInvalidRequest fault).
pub fn entry_key_valid(dictionary: &str, key: &str) -> bool {
    match dictionary {
        "EmailAddresses" => ["EmailAddress1", "EmailAddress2", "EmailAddress3"].contains(&key),
        "ImAddresses" => ["ImAddress1", "ImAddress2", "ImAddress3"].contains(&key),
        "PhoneNumbers" => PHONE_KEYS.contains(&key),
        "PhysicalAddresses" => ADDRESS_KEYS.contains(&key),
        _ => true,
    }
}

fn path_error(code: &'static str, text: &str, n: &Node) -> EwsError {
    let mut e = EwsError::msg(code, text);
    let mut o = Out::new();
    o.empty(&format!("t:{}", n.name), &n.attrs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>());
    e.message_xml = Some(o.finish());
    e
}

/// The path element of a sort field, group-by or restriction leaf.
fn path_of(n: &Node) -> Option<&Node> {
    n.children.iter().find(|c| c.ns == NS_T && matches!(c.name.as_str(), "FieldURI" | "IndexedFieldURI" | "ExtendedFieldURI"))
}

/// `holder` is the `FieldOrder`, `GroupBy` or
/// `AggregateOn` element that carries the path.
pub fn check_sort_path(holder: &Node) -> R<()> {
    let Some(p) = path_of(holder) else { return Ok(()) };
    if p.name == "IndexedFieldURI" && !indexed_path_known(p.attr("FieldURI").unwrap_or_default(), p.attr("FieldIndex").unwrap_or_default()) {
        return Err(path_error("ErrorUnsupportedPathForSortGroup", "The property can not be used for sorting or grouping results.", p));
    }
    if p.name == "FieldURI"
        && let Some(r) = p.attr("FieldURI").and_then(row)
        && !(if holder.name == "FieldOrder" { r.sort } else { r.group })
    {
        return Err(path_error("ErrorUnsupportedPathForSortGroup", "The property can not be used for sorting or grouping results.", p));
    }
    Ok(())
}

/// The filter converters of a `Restriction` (`ExistsFilterConverter`, `ComparisonFilterConverter`,
/// `ContainsFilterConverter`) check the path of every leaf, in document order, before the query runs. `folder`: the
/// restriction of `FindFolder`.
pub fn check_restriction(expr: &Node, folder: bool) -> R<()> {
    match expr.name.as_str() {
        "And" | "Or" | "Not" => {
            for c in expr.children.iter().filter(|c| c.ns == NS_T) {
                check_restriction(c, folder)?;
            }
            Ok(())
        }
        leaf @ ("Exists" | "IsEqualTo" | "IsNotEqualTo" | "IsGreaterThan" | "IsGreaterThanOrEqualTo" | "IsLessThan" | "IsLessThanOrEqualTo" | "Contains") => {
            let Some(p) = path_of(expr) else { return Ok(()) };
            if p.name == "IndexedFieldURI" && !indexed_path_known(p.attr("FieldURI").unwrap_or_default(), p.attr("FieldIndex").unwrap_or_default()) {
                return Err(path_error("ErrorUnsupportedPathForQuery", "The property can not be used with this type of restriction.", p));
            }
            if p.name != "FieldURI" {
                return Ok(());
            }
            let Some(r) = p.attr("FieldURI").and_then(row) else { return Ok(()) };
            let q = match leaf {
                "Exists" if folder => r.exists_folder,
                "Exists" => r.exists_item,
                "Contains" => r.contains,
                _ => r.eq,
            };
            // ErrorInvalidValueForProperty. The path was validated first.
            if q == Query::Ok
                && !matches!(leaf, "Exists" | "Contains")
                && let Some(kind) = p.attr("FieldURI").and_then(|u| kinds().get(&u.to_ascii_lowercase()))
                && let Some(value) = expr.t("FieldURIOrConstant").and_then(|c| c.t("Constant")).and_then(|c| c.attr("Value"))
                && !valid_constant(kind, value)
            {
                // Lab: a date that does not parse is answered by the date converter's own text, without the path.
                if matches!(kind, Kind::DateTime) {
                    return Err(EwsError::msg("ErrorInvalidValueForProperty", "The specified date isn't valid."));
                }
                return Err(path_error("ErrorInvalidValueForProperty", "The specified value is invalid for property.", p));
            }
            match q {
                Query::Ok => Ok(()),
                Query::Unsupported => Err(path_error("ErrorUnsupportedPathForQuery", "The property can not be used with this type of restriction.", p)),
                Query::ForExists => Err(path_error("ErrorInvalidPropertyForExists", "Property cannot be used in Exists expression.  Use IsEqualTo instead.", p)),
                Query::WrongType => Err(EwsError::msg("ErrorContainsFilterWrongType", "The Contains filter can only be used for string properties.")),
                Query::TooComplex => Err(EwsError::msg("ErrorRestrictionTooComplex", "The restriction or sort order is too complex for this operation., Cannot create restriction.")),
            }
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_covers_the_enumeration() {
        assert_eq!(table().len(), include_str!("field_uris.txt").lines().count());
        let s = row("item:Subject").unwrap();
        assert!(s.sort && s.exists_item == Query::Ok);
        assert_eq!(s.schema(Schema::Message), Some((true, true, false)));
        assert!(row("item:Bogus").is_none());
    }
}
