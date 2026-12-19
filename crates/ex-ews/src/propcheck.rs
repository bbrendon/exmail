//! The property checks of `UpdateItem` / `UpdateFolder`: a property the
//! schema of the object does not have, and an update command (set, delete, append) its `PropertyInformation` does not
//! implement. The table is `uri_caps.txt` (see `uricaps.rs`).

use crate::error::EwsError;
use crate::uricaps::{self, Schema};
use crate::xml::{Node, Out};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Set,
    Delete,
    Append,
}

fn error(code: &'static str, uri: &str) -> EwsError {
    let mut e = EwsError::new(code);
    let mut o = Out::new();
    o.empty("t:FieldURI", &[("FieldURI", uri)]);
    e.message_xml = Some(o.finish());
    e
}

fn verdict(caps: (bool, bool, bool), op: Op, uri: &str) -> Result<(), EwsError> {
    let (set, delete, append) = caps;
    match op {
        Op::Set if !set => Err(error("ErrorInvalidPropertySet", uri)),
        Op::Delete if !delete => Err(error("ErrorInvalidPropertyDelete", uri)),
        Op::Append if !append => Err(error("ErrorInvalidPropertyAppend", uri)),
        _ => Ok(()),
    }
}

/// The operation of one child of `Updates` (`SetItemField`, `DeleteItemField`, `AppendToItemField`, and the folder ones).
pub fn op_of(update: &Node) -> Option<Op> {
    match update.name.as_str() {
        "SetItemField" | "SetFolderField" => Some(Op::Set),
        "DeleteItemField" | "DeleteFolderField" => Some(Op::Delete),
        "AppendToItemField" | "AppendToFolderField" => Some(Op::Append),
        _ => None,
    }
}

/// The `FieldURI` an update names (extended and indexed properties are not checked here).
fn uri_of(update: &Node) -> Option<String> {
    update.children.iter().find(|c| c.name == "FieldURI").and_then(|c| c.attr("FieldURI")).map(str::to_ascii_lowercase)
}

/// The schema of an item class (`StoreObjectType`): `None` for a class whose schema is a union of the others (meeting
/// messages: `MeetingMessageSchema` adds the calendar properties to the message ones) - the update is checked leniently.
fn schema_of(class: &str) -> Option<Schema> {
    let c = class.to_ascii_lowercase();
    Some(if c.starts_with("ipm.appointment") {
        Schema::Calendar
    } else if c.starts_with("ipm.contact") {
        Schema::Contact
    } else if c.starts_with("ipm.distlist") {
        Schema::DistList
    } else if c.starts_with("ipm.task") {
        Schema::Task
    } else if c.starts_with("ipm.post") {
        Schema::Post
    } else if c.starts_with("ipm.schedule.meeting") {
        return None;
    } else {
        Schema::Message
    })
}

/// The property elements of the container of a `SetItemField` / `AppendToItemField` (`<t:Message>`, `<t:Contact>`, `<t:Folder>`).
fn container_props(update: &Node) -> Vec<&Node> {
    update.children.iter().filter(|c| !matches!(c.name.as_str(), "FieldURI" | "IndexedFieldURI" | "ExtendedFieldURI")).flat_map(|c| c.children.iter()).collect()
}

/// The `FieldURI` paths whose element name is `name`, for the `PropertyInfo` of a count error and the mismatch test.
fn uris_named(name: &str) -> Vec<&'static str> {
    include_str!("field_uris.txt").lines().filter(|u| u.split_once(':').is_some_and(|(_, n)| n == name)).collect()
}

/// A set or append names exactly one property (ErrorIncorrectUpdatePropertyCount, with the number of properties found
/// and their paths), and it is the property of the path (ErrorUpdatePropertyMismatch).
fn check_container(update: &Node, uri: &str, shown: &Node, class_uris: &dyn Fn(&str) -> bool) -> Result<(), EwsError> {
    let props = container_props(update);
    if props.len() != 1 {
        let info: Vec<String> = props
            .iter()
            .map(|p| {
                let c = uris_named(&p.name);
                c.iter().find(|u| class_uris(u)).or(c.first()).map(|u| (*u).to_owned()).unwrap_or_else(|| p.name.clone())
            })
            .collect();
        let mut e = EwsError::new("ErrorIncorrectUpdatePropertyCount");
        let mut o = Out::new();
        o.el_attrs("t:Value", &[("Name", "PropertyCount")], &props.len().to_string());
        if info.is_empty() {
            o.empty("t:Value", &[("Name", "PropertyInfo")]);
        } else {
            o.el_attrs("t:Value", &[("Name", "PropertyInfo")], &info.join(", "));
        }
        e.message_xml = Some(o.finish());
        return Err(e);
    }
    // The element must be the one the path names; a name that is no property of any path is left to the update itself.
    let name = &props[0].name;
    let path_name = uri.split_once(':').map_or(uri, |p| p.1);
    if shown.name == "FieldURI" && !path_name.eq_ignore_ascii_case(name) && !uris_named(name).is_empty() {
        let mut e = EwsError::new("ErrorUpdatePropertyMismatch");
        let mut o = Out::new();
        o.empty("t:FieldURI", &[("FieldURI", shown.attr("FieldURI").unwrap_or_default())]);
        e.message_xml = Some(o.finish());
        return Err(e);
    }
    Ok(())
}

/// The schema must have the property (ErrorInvalidPropertyRequest),
/// then the command must be implemented (ErrorInvalidPropertySet, ErrorInvalidPropertyDelete, ErrorInvalidPropertyAppend),
/// then a set or append names exactly one property to modify (ErrorIncorrectUpdatePropertyCount).
pub fn check_item_update(class: &str, update: &Node) -> Result<(), EwsError> {
    let Some(op) = op_of(update) else { return Ok(()) };
    if let Some(ix) = update.children.iter().find(|c| c.name == "IndexedFieldURI") {
        return check_indexed(schema_of(class), op, update, ix);
    }
    let Some(uri) = uri_of(update) else { return Ok(()) };
    let shown = update.children.iter().find(|c| c.name == "FieldURI").and_then(|c| c.attr("FieldURI")).unwrap_or_default();
    let Some(row) = uricaps::row(&uri) else { return Ok(()) };
    let caps = match schema_of(class) {
        Some(s) => row.schema(s),
        // A meeting message: the message schema plus the calendar one.
        None => row.schema(Schema::Message).or_else(|| row.schema(Schema::Calendar)),
    };
    // Lab: `message:IsRead` is accepted for a set on every item type (the read flag is an item property) with no
    // property count check; delete and append are not part of the other schemas.
    if uri == "message:isread" && schema_of(class) != Some(Schema::Message) && schema_of(class).is_some() {
        return if op == Op::Set { Ok(()) } else { Err(error("ErrorInvalidPropertyRequest", shown)) };
    }
    let Some(caps) = caps else { return Err(error("ErrorInvalidPropertyRequest", shown)) };
    verdict(caps, op, shown)?;
    if op != Op::Delete && uri != "message:isread" {
        let schema = schema_of(class).unwrap_or(Schema::Message);
        let path = update.children.iter().find(|c| c.name == "FieldURI").expect("uri_of found it");
        check_container(update, &uri, path, &|u| uricaps::row(u).is_some_and(|r| r.schema(schema).is_some()))?;
    }
    Ok(())
}

/// The update of one entry of a contact dictionary (`IndexedFieldURI`): the path must be an indexed property of the contact
/// schema (lab: ErrorInvalidPropertyRequest for another index; set and delete are implemented, append is not).
fn check_indexed(schema: Option<Schema>, op: Op, update: &Node, ix: &Node) -> Result<(), EwsError> {
    let uri = ix.attr("FieldURI").unwrap_or_default();
    let known = uricaps::indexed_path_known(uri, ix.attr("FieldIndex").unwrap_or_default())
        && (schema == Some(Schema::Contact) || (schema == Some(Schema::Message) && uri == "item:InternetMessageHeader") || schema.is_none());
    let invalid = |code: &'static str| {
        let mut e = EwsError::new(code);
        let mut o = Out::new();
        o.empty("t:IndexedFieldURI", &ix.attrs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>());
        e.message_xml = Some(o.finish());
        e
    };
    if !known {
        return Err(invalid("ErrorInvalidPropertyRequest"));
    }
    match op {
        Op::Append => Err(invalid("ErrorInvalidPropertyAppend")),
        Op::Set => check_container(update, "", ix, &|_| true),
        Op::Delete => Ok(()),
    }
}

/// The same for a folder (`FolderSchema`, `BaseFolderSchema` and the calendar, task and contacts folder schemas).
pub fn check_folder_update(class: &str, update: &Node) -> Result<(), EwsError> {
    let (Some(op), Some(uri)) = (op_of(update), uri_of(update)) else { return Ok(()) };
    let shown = update.children.iter().find(|c| c.name == "FieldURI").and_then(|c| c.attr("FieldURI")).unwrap_or_default();
    let Some(row) = uricaps::row(&uri) else { return Ok(()) };
    let c = class.to_ascii_lowercase();
    let schema = if c.starts_with("ipf.appointment") {
        Schema::CalendarFolder
    } else if c.starts_with("ipf.task") {
        Schema::TaskFolder
    } else if c.starts_with("ipf.contact") {
        Schema::ContactsFolder
    } else {
        Schema::Folder
    };
    let Some(caps) = row.schema(schema) else { return Err(error("ErrorInvalidPropertyRequest", shown)) };
    verdict(caps, op, shown)?;
    if op != Op::Delete {
        let path = update.children.iter().find(|c| c.name == "FieldURI").expect("uri_of found it");
        check_container(update, &uri, path, &|u| uricaps::row(u).is_some_and(|r| r.schema(schema).is_some()))?;
    }
    Ok(())
}
