//! The named response shapes of OWA's JSON requests and the members of its answers that are not part of EWS.
//!
//! The client names a shape (`ShapeName`, `WellKnownShapeName`) and the server stands in the properties
//! (`OwaResponseShapeResolver.GetResponseShape`: the named shape's properties come first, then the client's own, over
//! the client's `BaseShape`). The shapes of `Microsoft.Exchange.Clients.Owa2.Server.Core.WellKnownShapes`:
//! `ConversationListView` (the inbox rows of the conversation view) and `ItemPart` (one message of the reading pane).
//! The answers carry a few data-contract members that the EWS XML of `ex-ews` does not have (`FamilyId` of a
//! conversation, `IsRootNode` of a node, ...): [`finish_response`] adds them.

use serde_json::{Value, json};

/// `FindConversationBasePropertySet`: the `PropertyUriEnum` members of the conversation list rows.
const CONVERSATION_BASE: &[&str] = &[
    "ConversationGuidId", "Topic", "ConversationLastDeliveryTime", "ConversationCategories", "ConversationFlagStatus", "ConversationHasAttachments",
    "ConversationMessageCount", "ConversationGlobalMessageCount", "ConversationUnreadCount", "ConversationGlobalUnreadCount", "ConversationSize",
    "ConversationItemClasses", "ConversationImportance", "ConversationItemIds", "ConversationGlobalItemIds", "ConversationLastModifiedTime",
    "ConversationInstanceKey", "ConversationPreview", "ConversationGlobalIconIndex", "ConversationIconIndex", "ConversationDraftItemIds",
    "ConversationHasIrm", "ConversationIsLocked",
];

/// `ItemPart`: what the reading pane asks of every message of a conversation (`CommonMailReadingPaneShape` and `ItemPartBase`).
const ITEM_PART: &[&str] = &[
    "ItemParentId", "Attachments", "Subject", "Importance", "Sensitivity", "DateTimeCreated", "DateTimeReceived", "DateTimeSent", "HasAttachments",
    "IsDraft", "ItemClass", "From", "Sender", "ToRecipients", "CcRecipients", "BccRecipients", "IsRead", "UniqueBody", "ConversationId",
    "ConversationIndex", "ResponseObjects", "Flag", "ItemLastModifiedTime", "DisplayTo", "Size", "InternetMessageId", "IsReadReceiptRequested",
    "IsDeliveryReceiptRequested", "Preview", "InstanceKey", "IconIndex", "ReceivedOrRenewTime", "IsGroupEscalationMessage", "RecipientCounts",
    // The retention hint of the reading pane (lab: every reading pane answer of a message has them), and the archive tag
    // the "Assign policy" menu ticks (lab: `GetConversationItems` answers `ArchiveTag`).
    "ItemPolicyTag", "ItemRetentionDate", "ItemArchiveTag",
];

/// The meeting members of `CommonMailReadingPaneEwsShape`: every reading pane shape asks them, the reading pane of a
/// conversation too (When, Where and a proposed time of a meeting message).
const MEETING_MEMBERS: &[&str] = &[
    "Start", "StartWallClock", "StartTimeZoneId", "End", "EndWallClock", "EndTimeZoneId", "Location", "MeetingRequestType", "Recurrence",
    "ResponseType", "IsResponseRequested", "IsCancelled", "AssociatedCalendarItemId", "IsOutOfDate", "IsDelegated", "IsRecurring",
    "IntendedFreeBusyStatus", "RequiredAttendees", "OptionalAttendees", "CalendarItemType", "Organizer", "ProposedStart", "ProposedEnd",
    "IsOrganizer", "DoNotForwardMeeting",
];

/// What `ItemNormalizedBody` and `ItemPart` ask of a message opened from the messages view (`GetItem`): `MailListItem`'s own
/// properties, then `CommonMailReadingPaneEwsShape` (recipients, response objects, the meeting request members,
/// `InternetMessageId`, `BlockStatus`, `ReceivedRepresenting`, ...) and `CommonItemBase`'s `IsGroupEscalationMessage`.
const READING_PANE_EXTRA: &[&str] = &[
    "Attachments", "ToRecipients", "CcRecipients", "BccRecipients", "ResponseObjects", "InternetMessageId", "BlockStatus",
    "HasBlockedImages", "ReplyTo", "ReceivedRepresenting", "RecipientCounts", "IsGroupEscalationMessage", "ItemRetentionDate",
];

/// Extended properties of the reading pane shapes, in the order Exchange answers them: `NormalizedSubject`, `LastVerbExecuted`,
/// `LastVerbExecutionTime`, `NativeBodyInfo`, `DocumentId` (`WellKnownProperties`).
const READING_PANE_EXTENDED: &[(&str, &str)] =
    &[("0xe1d", "String"), ("0x1081", "Integer"), ("0x1082", "SystemTime"), ("0x1016", "Integer"), ("0x6815", "Integer"), ("0x301a", "Integer")];

/// `FullCalendarItem` / `PartialCalendarItem` (`WellKnownShapes.GetFullCalendarItemAdditionalProperties`, `GetPartialCalendarItemAdditionalProperties`,
/// base shape IdOnly): what the calendar form and the peek ask of one event. Only the members `ex-ews` renders are listed; the others of the
/// decompiled lists (`StartWallClock`, `AppointmentState`, `IsSeriesCancelled`, `JoinOnlineMeetingUrl`, ...) have no EWS property in exmail.
const CALENDAR_PARTIAL: &[&str] = &[
    "ItemParentId", "Sensitivity", "IsCancelled", "HasAttachments", "LegacyFreeBusyStatus", "CalendarItemType", "Start", "End", "IsAllDayEvent",
    "Organizer", "Subject", "IsMeeting", "UID", "InstanceKey", "ItemEffectiveRights", "ConversationId", "Categories", "IsRecurring",
    "MeetingRequestWasSent",
];
const CALENDAR_FULL_EXTRA: &[&str] = &[
    "IntendedFreeBusyStatus", "MyResponseType", "RequiredAttendees", "OptionalAttendees", "Resources", "Attachments", "Body", "DateTimeReceived",
    "Recurrence", "ReminderIsSet", "ReminderMinutesBeforeStart", "ItemClass", "ItemLastModifiedTime", "DateTimeCreated", "Preview",
    "StartTimeZone", "EndTimeZone",
];

/// `TaskListItem`: the properties of a row of the Tasks list (`WellKnownShapes.TaskListItem`, `FindItem` on the To-Do search folder).
const TASK_LIST_ITEM: &[&str] = &[
    "ItemId", "ItemParentId", "InstanceKey", "Subject", "Importance", "Sensitivity", "HasAttachments", "ItemClass", "IsRead", "Flag", "TaskDoItTime",
    "TaskDueDate", "TaskIsComplete", "TaskIsTaskRecurring", "TaskStatus", "TaskCompleteDate", "TaskStartDate", "TaskDelegationState", "Categories",
    "TaskCharm",
];

/// `MailListItem` (`WellKnownShapes.MailListItem`, base shape IdOnly): the row of the message list ("Show as: Messages", and every
/// folder the client lists as messages). The decompiled list holds 35 entries; `TaskStatusDescription` is `task:StatusDescription`.
/// The flighted members (`SuperSort`, `ClutterReasons`, `MessageSafety`, ...) depend on the features the client announces and are
/// not added.
const MAIL_LIST_ITEM: &[&str] = &[
    "ItemId", "ItemParentId", "ConversationId", "Subject", "Importance", "Sensitivity", "DateTimeReceived", "DateTimeCreated", "DateTimeSent",
    "ItemLastModifiedTime", "HasAttachments", "IsDraft", "IsSubmitted", "ItemClass", "From", "Sender", "InstanceKey", "Size", "IsRead", "Flag",
    "Preview", "ItemPolicyTag", "ItemArchiveTag", "DisplayTo", "Categories", "IsDeliveryReceiptRequested", "IsReadReceiptRequested",
    "TaskStatusDescription", "IconIndex", "ReceivedOrRenewTime",
];

/// Extended properties of `MailListItem`: `NormalizedSubject`, `RetentionPeriod`, `ArchivePeriod`, `LastVerbExecuted`,
/// `LastVerbExecutionTime` (`SharingInstanceGuid` is a named property of the sharing set exmail does not keep).
const MAIL_LIST_ITEM_EXTENDED: &[(&str, &str)] = &[("0xe1d", "String"), ("0x301a", "Integer"), ("0x301e", "Integer"), ("0x1081", "Integer"), ("0x1082", "SystemTime")];

/// The default folders `top` names, in that order and each with the folders below it, before the rest of the hierarchy.
// The subtree of a folder goes up to the next folder of the same parent.
pub(crate) fn shift_default_folders_to_top(folders: &mut Vec<Value>, top: &[&str]) {
    let parent = |f: &Value| f.pointer("/ParentFolderId/Id").and_then(Value::as_str).map(str::to_owned);
    let mut subtrees: Vec<Vec<Value>> = vec![Vec::new(); top.len()];
    let mut rest = Vec::with_capacity(folders.len());
    let mut all = std::mem::take(folders).into_iter().peekable();
    while let Some(f) = all.next() {
        let slot = f.get("DistinguishedFolderId").and_then(Value::as_str).and_then(|n| top.iter().position(|t| t.eq_ignore_ascii_case(n)));
        let Some(slot) = slot.filter(|s| subtrees[*s].is_empty()) else {
            rest.push(f);
            continue;
        };
        let of = parent(&f);
        subtrees[slot].push(f);
        while let Some(below) = all.next_if(|n| parent(n) != of) {
            subtrees[slot].push(below);
        }
    }
    folders.extend(subtrees.into_iter().flatten());
    folders.append(&mut rest);
}

/// `Folder` (`WellKnownShapes.Folder`, FindFolder / GetFolder / SyncFolderHierarchy): the folder properties of the navigation tree.
const FOLDER_SHAPE: &[&str] = &[
    "FolderId", "ParentFolderId", "FolderDisplayName", "UnreadCount", "TotalCount", "ChildFolderCount", "FolderClass", "FolderEffectiveRights",
    "DistinguishedFolderId", "FolderPolicyTag", "FolderArchiveTag",
];

/// Extended properties of `Folder`: `FolderSize`, `Hidden`, `RetentionFlags`, `RemoteFolderDisplayName` (`WorkingSetSourcePartitionInternal` and
/// `SourceWellKnownFolderType` are named properties exmail does not keep).
const FOLDER_EXTENDED: &[(&str, &str)] = &[("0xe08", "Long"), ("0x10f4", "Boolean"), ("0x301d", "Integer"), ("0x7018", "String")];

/// `MessageDetails` (`WellKnownShapes.MessageDetails`): the transport headers of a message.
const MESSAGE_DETAILS_EXTENDED: &[(&str, &str)] = &[("0x7d", "String")];

/// `MailCompose` (`WellKnownShapes.CreateComposeResponseShape`): what the editor shows of a draft. The classification,
/// location, OME and append-on-send members of the shape are extended properties exmail does not keep.
const MAIL_COMPOSE: &[&str] = &[
    "ItemClass", "ItemParentId", "ToRecipients", "CcRecipients", "BccRecipients", "From", "Sender", "ReplyTo", "Body", "Subject", "Importance",
    "Attachments", "IsDraft", "ConversationId", "Sensitivity", "IsDeliveryReceiptRequested", "IsReadReceiptRequested",
    // The draft of a forwarded meeting shows its When and Where (lab).
    "Start", "End", "Location", "ResponseType",
];

/// The extended properties of `MailCompose` exmail has: `NormalizedSubject` and `NativeBodyInfo`.
const MAIL_COMPOSE_EXTENDED: &[(&str, &str)] = &[("0xe1d", "String"), ("0x1016", "Integer")];

/// Extended properties of `ItemPart` (`NormalizedSubject`, `NativeBodyInfo`, `LastVerbExecuted`).
const ITEM_PART_EXTENDED: &[(&str, &str)] = &[("0xe1d", "String"), ("0x1016", "Integer"), ("0x1081", "Integer"), ("0x301a", "Integer")];

fn property_uri(name: &str) -> Value {
    json!({"__type": "PropertyUri:#Exchange", "FieldURI": name})
}

/// Properties of a named shape (JSON `AdditionalProperties` items), in front of the client's own.
fn named(action: &str, shape: &str) -> Vec<Value> {
    match (action, shape) {
        ("FindConversation", "ConversationListView" | "ReactConversationListView") => {
            CONVERSATION_BASE.iter().chain(["ConversationUniqueSenders"].iter()).map(|n| property_uri(n)).collect()
        }
        ("FindConversation", "ConversationUberListView" | "ReactConversationUberListView") => CONVERSATION_BASE
            .iter()
            .chain(["ConversationUniqueSenders", "ConversationUniqueRecipients"].iter())
            .map(|n| property_uri(n))
            .collect(),
        // A message opened from the messages view: the reading pane's shape for one item (`GetItem`).
        ("GetItem", "ItemPart" | "ModernItemPart" | "QuickComposeItemPart" | "ItemPartNormalizedBody" | "ItemPartUniqueBody" | "ItemNormalizedBody") => {
            let mut v: Vec<Value> = MAIL_LIST_ITEM.iter().chain(READING_PANE_EXTRA).chain(MEETING_MEMBERS).map(|n| property_uri(n)).collect();
            // `ItemNormalizedBody` and `ItemPartNormalizedBody` carry the normalized body, the other `ItemPart` shapes the unique body.
            v.push(property_uri(if shape.ends_with("NormalizedBody") { "NormalizedBody" } else { "UniqueBody" }));
            for (tag, ty) in READING_PANE_EXTENDED {
                v.push(json!({"__type": "ExtendedPropertyUri:#Exchange", "PropertyTag": tag, "PropertyType": ty}));
            }
            v
        }
        ("GetConversationItems", "QuickComposeItemPart") => named("GetConversationItems", "ItemPart"),
        ("GetConversationItems", "ItemPart" | "ModernItemPart" | "ItemPartNormalizedBody" | "ItemPartUniqueBody") => {
            let mut v: Vec<Value> = ITEM_PART.iter().chain(MEETING_MEMBERS).map(|n| property_uri(n)).collect();
            if shape == "ItemPartNormalizedBody" {
                v.push(property_uri("NormalizedBody"));
            }
            for (tag, ty) in ITEM_PART_EXTENDED {
                v.push(json!({"__type": "ExtendedPropertyUri:#Exchange", "PropertyTag": tag, "PropertyType": ty}));
            }
            v
        }
        ("CreateItem" | "GetItem", "MailCompose" | "MailComposeNormalizedBody") => {
            let mut v: Vec<Value> = MAIL_COMPOSE.iter().map(|n| property_uri(n)).collect();
            if shape == "MailComposeNormalizedBody" {
                v.retain(|p| p["FieldURI"] != "Body");
                v.push(property_uri("NormalizedBody"));
            }
            for (tag, ty) in MAIL_COMPOSE_EXTENDED {
                v.push(json!({"__type": "ExtendedPropertyUri:#Exchange", "PropertyTag": tag, "PropertyType": ty}));
            }
            v
        }
        ("FindItem", "MailListItem") => {
            let mut v: Vec<Value> = MAIL_LIST_ITEM.iter().map(|n| property_uri(n)).collect();
            for (tag, ty) in MAIL_LIST_ITEM_EXTENDED {
                v.push(json!({"__type": "ExtendedPropertyUri:#Exchange", "PropertyTag": tag, "PropertyType": ty}));
            }
            v
        }
        // `ItemNormalizedBody` and `EditableItems` (the editor's reload of a draft) are the reading pane's shape with the normalized body
        // (`EditableItems` also the Bcc recipients and the body). exmail has no `UserHighlightData` and the flighted members.
        (_, "ItemNormalizedBody" | "EditableItems") if matches!(action, "GetItem" | "FindItem" | "CreateItem" | "UpdateItem" | "SyncFolderItems") => {
            let mut v: Vec<Value> = ITEM_PART.iter().chain(MEETING_MEMBERS).map(|n| property_uri(n)).collect();
            v.push(property_uri("NormalizedBody"));
            if shape == "EditableItems" {
                v.push(property_uri("Body"));
            }
            for (tag, ty) in ITEM_PART_EXTENDED {
                v.push(json!({"__type": "ExtendedPropertyUri:#Exchange", "PropertyTag": tag, "PropertyType": ty}));
            }
            v
        }
        (_, "MessageDetails") if matches!(action, "GetItem" | "FindItem") => {
            MESSAGE_DETAILS_EXTENDED.iter().map(|(tag, ty)| json!({"__type": "ExtendedPropertyUri:#Exchange", "PropertyTag": tag, "PropertyType": ty})).collect()
        }
        ("FindFolder" | "GetFolder" | "SyncFolderHierarchy", "Folder") => {
            let mut v: Vec<Value> = FOLDER_SHAPE.iter().map(|n| property_uri(n)).collect();
            for (tag, ty) in FOLDER_EXTENDED {
                v.push(json!({"__type": "ExtendedPropertyUri:#Exchange", "PropertyTag": tag, "PropertyType": ty}));
            }
            v
        }
        ("GetItem", "PartialCalendarItem" | "FullCalendarItem") => {
            let mut v: Vec<Value> = CALENDAR_PARTIAL.iter().map(|n| property_uri(n)).collect();
            if shape == "FullCalendarItem" {
                v.extend(CALENDAR_FULL_EXTRA.iter().map(|n| property_uri(n)));
                // Lab: `NormalizedSubject` and `NativeBodyInfo` ride along (`WellKnownProperties`, as for the reading pane).
                for (tag, ty) in [READING_PANE_EXTENDED[0], READING_PANE_EXTENDED[3]] {
                    v.push(json!({"__type": "ExtendedPropertyUri:#Exchange", "PropertyTag": tag, "PropertyType": ty}));
                }
            }
            v.push(property_uri("Location"));
            v
        }
        ("FindItem", "TaskListItem") => TASK_LIST_ITEM.iter().map(|n| property_uri(n)).collect(),
        _ => Vec::new(),
    }
}

/// A `ShapeName` exmail has no properties for is logged once per action and name, so the next missing shape shows in the server log.
fn warn_unhandled(action: &str, body: &Value) {
    use std::collections::HashSet;
    use std::sync::{LazyLock, Mutex};
    static SEEN: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
    let Some(name) = body.get("ShapeName").and_then(Value::as_str).filter(|n| !n.is_empty()) else { return };
    let key = format!("{action}/{name}");
    if SEEN.lock().is_ok_and(|mut s| s.insert(key)) {
        tracing::warn!(action, shape = name, "OWA response shape not implemented; the client's own shape is used");
    }
}

/// Puts the properties of the request's `ShapeName` into its response shape (`ConversationShape` / `ItemShape`).
pub fn apply_named_shape(action: &str, body: &mut Value) {
    let (member, ty) = match action {
        "FindConversation" => ("ConversationShape", "ConversationResponseShape:#Exchange"),
        "GetConversationItems" | "FindItem" | "CreateItem" | "GetItem" | "UpdateItem" | "SyncFolderItems" => ("ItemShape", "ItemResponseShape:#Exchange"),
        "FindFolder" | "GetFolder" | "SyncFolderHierarchy" => ("FolderShape", "FolderResponseShape:#Exchange"),
        _ => {
            warn_unhandled(action, body);
            return;
        }
    };
    let Some(o) = body.as_object_mut() else { return };
    let props = o.get("ShapeName").and_then(Value::as_str).map(|n| named(action, n)).unwrap_or_default();
    if props.is_empty() {
        warn_unhandled(action, &Value::Object(o.clone()));
    }
    if !o.get(member).is_some_and(Value::is_object) {
        o.insert(member.into(), json!({"__type": ty, "BaseShape": "IdOnly"}));
    }
    if props.is_empty() {
        return;
    }
    if let Some(shape) = o.get_mut(member).and_then(Value::as_object_mut) {
        let mut all = props;
        if let Some(Value::Array(own)) = shape.remove("AdditionalProperties") {
            all.extend(own);
        }
        shape.insert("AdditionalProperties".into(), Value::Array(all));
    }
}

fn array_mut<'a>(v: &'a mut Value, key: &str) -> Option<&'a mut Vec<Value>> {
    v.get_mut(key).and_then(Value::as_array_mut)
}

/// Data-contract members of the JSON answer that EWS XML does not carry (`ConversationType`, `ConversationResponseType`,
/// `ConversationNodeType`, `MessageType` as `Microsoft.Exchange.Services.Core.Types` declares them).
pub fn finish_response(action: &str, shape: &str, body: &mut Value) {
    match action {
        // The rows of the messages view and the message of the reading pane (`FindItem` / `GetItem` with a named shape).
        "FindItem" | "GetItem" if !shape.is_empty() && shape != "MessageDetails" && !named(action, shape).is_empty() => {
            let Some(msgs) = body.pointer_mut("/ResponseMessages/Items").and_then(Value::as_array_mut) else { return };
            for m in msgs {
                let items = if action == "FindItem" { m.pointer_mut("/RootFolder/Items") } else { m.get_mut("Items") };
                for it in items.and_then(Value::as_array_mut).into_iter().flatten() {
                    finish_listed_item(action, it);
                }
            }
        }
        // `FindPeopleResponseMessage`: the persona list is the data member `ResultSet` (XML `People`), and the row counters are
        // always written; nothing matched = `FirstMatchingRowIndex` -1 (recorded on the lab).
        "FindPeople" => {
            let Some(o) = body.as_object_mut() else { return };
            let people = o.remove("People").unwrap_or_else(|| json!([]));
            let n = people.as_array().map_or(0, Vec::len);
            o.insert("ResultSet".into(), people);
            o.entry("TotalNumberOfPeopleInView").or_insert(json!(n));
            o.entry("FirstMatchingRowIndex").or_insert(json!(if n == 0 { -1 } else { 0 }));
            o.entry("FirstLoadedRowIndex").or_insert(json!(0));
            o.entry("TotalNumberOfFavoritesInView").or_insert(json!(0));
        }
        "FindConversation" => {
            if let Some(convs) = array_mut(body, "Conversations") {
                for c in convs {
                    let Some(o) = c.as_object_mut() else { continue };
                    let family = o.get("ConversationId").cloned();
                    let last = o.get("LastDeliveryTime").cloned();
                    // `MailboxScope` is written when it is null; the three other members belong to every row.
                    o.entry("MailboxScope").or_insert(Value::Null);
                    o.entry("IsLocked").or_insert(json!(false));
                    if let Some(f) = family {
                        o.entry("FamilyId").or_insert(f);
                    }
                    if let Some(l) = last {
                        o.entry("LastDeliveryOrRenewTime").or_insert(l);
                    }
                }
            }
        }
        "GetConversationItems" => {
            let Some(msgs) = body.pointer_mut("/ResponseMessages/Items").and_then(Value::as_array_mut) else { return };
            for m in msgs {
                let Some(conv) = m.get_mut("Conversation").and_then(Value::as_object_mut) else { continue };
                let nodes = conv.get_mut("ConversationNodes").and_then(Value::as_array_mut).map(|n| {
                    for node in n.iter_mut() {
                        finish_node(node);
                    }
                    n.len()
                });
                // The EWS answer carries the size of the whole conversation (not in the schema, so it arrives as text).
                match conv.get("TotalConversationNodesCount").and_then(Value::as_str).and_then(|t| t.parse::<u64>().ok()) {
                    Some(total) => {
                        conv.insert("TotalConversationNodesCount".into(), json!(total));
                    }
                    None => {
                        if let Some(n) = nodes {
                            conv.entry("TotalConversationNodesCount").or_insert(json!(n));
                        }
                    }
                }
                conv.entry("LastModifiedTime").or_insert(Value::Null);
            }
        }
        _ => {}
    }
}

/// Members of a message of a `MailListItem` row or of the reading pane that the EWS XML does not carry.
fn finish_listed_item(action: &str, it: &mut Value) {
    let Some(m) = it.as_object_mut() else { return };
    if let Some(r) = m.get("DateTimeReceived").cloned() {
        m.entry("ReceivedOrRenewTime").or_insert(r);
    }
    for k in ["From", "Sender"] {
        let Some(mb) = m.get_mut(k).and_then(|f| f.get_mut("Mailbox")).and_then(Value::as_object_mut) else { continue };
        if action == "FindItem" {
            // The list rows carry the participants unresolved (lab: `OneOff` for a sender of this organization).
            mb.insert("MailboxType".into(), json!("OneOff"));
        } else if mb.get("MailboxType").and_then(Value::as_str) == Some("Mailbox") {
            // A resolved mailbox carries the (empty) SIP address of the directory object (lab: " ").
            mb.entry("SipUri").or_insert(json!(" "));
        }
    }
    if action != "GetItem" {
        return;
    }
    // External content of a message from an unknown sender is blocked.
    let external = m.get("Sender").or_else(|| m.get("From")).and_then(|f| f.pointer("/Mailbox/MailboxType")).and_then(Value::as_str) == Some("OneOff");
    m.entry("BlockStatus").or_insert(json!(external));
    m.entry("HasBlockedImages").or_insert(json!(false));
    m.entry("IsGroupEscalationMessage").or_insert(json!(false));
    for k in ["ToRecipients", "CcRecipients", "BccRecipients"] {
        for r in m.get_mut(k).and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(r) = r.as_object_mut() {
                r.entry("Submitted").or_insert(json!(false));
            }
        }
    }
    let count = |k: &str| m.get(k).and_then(Value::as_array).map_or(0, Vec::len);
    let (to, cc, bcc) = (count("ToRecipients"), count("CcRecipients"), count("BccRecipients"));
    let mut rc = serde_json::Map::new();
    for (k, n) in [("ToRecipientsCount", to), ("CcRecipientsCount", cc), ("BccRecipientsCount", bcc)] {
        if n > 0 {
            rc.insert(k.into(), json!(n));
        }
    }
    m.entry("RecipientCounts").or_insert(Value::Object(rc));
}

fn finish_node(node: &mut Value) {
    let Some(o) = node.as_object_mut() else { return };
    // OWA marks a root only in the threaded view of a group conversation; a mailbox conversation never sets it.
    o.entry("IsRootNode").or_insert(json!(false));
    let Some(items) = o.get_mut("Items").and_then(Value::as_array_mut) else { return };
    for it in items {
        let Some(m) = it.as_object_mut() else { continue };
        if let Some(r) = m.get("DateTimeReceived").cloned() {
            m.entry("ReceivedOrRenewTime").or_insert(r);
        }
        m.entry("IsGroupEscalationMessage").or_insert(json!(false));
        m.entry("BlockStatus").or_insert(json!(false));
        m.entry("HasBlockedImages").or_insert(json!(false));
        if m.contains_key("ToRecipients") {
            for k in ["CcRecipients", "BccRecipients"] {
                m.entry(k).or_insert(json!([]));
            }
        }
        // `Submitted` is the data-contract flag of a recipient (set once a draft's recipient has been sent to).
        for k in ["ToRecipients", "CcRecipients", "BccRecipients"] {
            for r in m.get_mut(k).and_then(Value::as_array_mut).into_iter().flatten() {
                if let Some(r) = r.as_object_mut() {
                    r.entry("Submitted").or_insert(json!(false));
                }
            }
        }
        let count = |k: &str| m.get(k).and_then(Value::as_array).map_or(0, Vec::len);
        let (to, cc, bcc) = (count("ToRecipients"), count("CcRecipients"), count("BccRecipients"));
        let mut rc = serde_json::Map::new();
        if to > 0 {
            rc.insert("ToRecipientsCount".into(), json!(to));
        }
        if cc > 0 {
            rc.insert("CcRecipientsCount".into(), json!(cc));
        }
        if bcc > 0 {
            rc.insert("BccRecipientsCount".into(), json!(bcc));
        }
        m.entry("RecipientCounts").or_insert(Value::Object(rc));
    }
}

// ------------------------------------------------------------------ the Tasks list

/// The paging and sorting of a `FindItem` with `ShapeName` `TaskListItem`, taken from the request: the rows are sorted and paged
/// here (the EWS command pages first), and the rows get `DoItTime`.
pub struct TaskView {
    offset: usize,
    max: usize,
    sort: Vec<(String, bool)>,
}

/// Most rows of a task list that are sorted in one call.
const TASK_LIST_MAX: usize = 2000;

/// Reads `Paging` and `SortOrder` of the request, asks the EWS command for all rows in its own order, and adds the properties
/// `DoItTime` is made of.
pub fn prepare_task_list(body: &mut Value) -> Option<TaskView> {
    let o = body.as_object_mut()?;
    let paging = o.get("Paging").cloned().unwrap_or(Value::Null);
    let offset = paging.get("Offset").and_then(Value::as_u64).map_or(0, |n| n as usize).min(TASK_LIST_MAX);
    let max = paging.get("MaxEntriesReturned").and_then(Value::as_u64).map_or(TASK_LIST_MAX, |n| n as usize).min(TASK_LIST_MAX);
    let sort = o
        .remove("SortOrder")
        .and_then(|s| s.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .take(4)
        .filter_map(|s| Some((s.pointer("/Path/FieldURI").and_then(Value::as_str)?.to_owned(), s.get("Order").and_then(Value::as_str) == Some("Descending"))))
        .collect();
    o.insert("Paging".into(), json!({"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": TASK_LIST_MAX}));
    if let Some(Value::Array(a)) = o.get_mut("ItemShape").and_then(|s| s.get_mut("AdditionalProperties")) {
        for n in ["ReminderIsSet", "ReminderDueBy", "DateTimeCreated"] {
            a.push(property_uri(n));
        }
    }
    Some(TaskView { offset, max, sort })
}

fn task_sort_key(it: &Value, field: &str) -> (bool, String) {
    let text = |k: &str| it.get(k).and_then(Value::as_str).map(str::to_owned);
    let key = if field.contains("DueDate") {
        text("DueDate")
    } else if field.contains("StartDate") {
        text("StartDate")
    } else if field.contains("Status") {
        // The `TaskStatus` enumeration order.
        text("Status").map(|s| ["NotStarted", "InProgress", "Completed", "WaitingOnOthers", "Deferred"].iter().position(|n| *n == s).unwrap_or(9).to_string())
    } else if field.contains("Importance") {
        text("Importance").map(|s| ["Low", "Normal", "High"].iter().position(|n| *n == s).unwrap_or(9).to_string())
    } else if field.contains("Categories") {
        it.get("Categories").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(";").to_lowercase())
    } else if field.contains("Subject") {
        text("Subject").map(|s| s.to_lowercase())
    } else {
        None
    };
    // A row without the value sorts first in the ascending order.
    key.map_or((false, String::new()), |k| (true, k))
}

/// The task members OWA writes differently from EWS's XML: `PercentComplete` is a string (`PercentCompleteProperty`
/// answers `(value * 100).ToString()`), and `IsComplete` / `IsRecurring` are left out when false (lab).
pub fn finish_task_items(v: &mut Value) {
    match v {
        Value::Object(o) => {
            // Lab: `ContactSource` (`ContactSourceType`: ActiveDirectory, Store) is the number of the member.
            if let Some(n) = match o.get("ContactSource").and_then(Value::as_str) {
                Some("ActiveDirectory") => Some(0),
                Some("Store") => Some(1),
                _ => None,
            } {
                o.insert("ContactSource".into(), json!(n));
            }
            if o.get("__type").and_then(Value::as_str) == Some("Task:#Exchange") {
                if let Some(p) = o.get("PercentComplete").and_then(Value::as_f64) {
                    o.insert("PercentComplete".into(), Value::String(if p.fract() == 0.0 { format!("{}", p as i64) } else { p.to_string() }));
                }
                for k in ["IsComplete", "IsRecurring"] {
                    if o.get(k) == Some(&json!(false)) {
                        o.remove(k);
                    }
                }
                // Lab: the data contract's `Recurrence` is `RecurrencePattern` + `RecurrenceRange`, minutes are numbers, and the
                // normalized body keeps its CRLF (XML parsing folds them to LF).
                if o.get("Recurrence").is_some_and(Value::is_object) {
                    let r = crate::calitem::recurrence_json(&o["Recurrence"], false);
                    o.insert("Recurrence".into(), r);
                }
                if let Some(m) = o.get("ReminderMinutesBeforeStart").and_then(Value::as_str).and_then(|s| s.trim().parse::<i64>().ok()) {
                    o.insert("ReminderMinutesBeforeStart".into(), json!(m));
                }
                if let Some(Value::String(b)) = o.get_mut("NormalizedBody").and_then(|n| n.get_mut("Value"))
                    && !b.contains('\r')
                {
                    *b = b.replace('\n', "\r\n");
                }
            }
            for x in o.values_mut() {
                finish_task_items(x);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(finish_task_items),
        _ => {}
    }
}

/// Lab: a task's `NormalizedBody` keeps CRLF, but `htmlfilter::filter_bodies` runs after `finish_task_items` and its
/// HTML round trip writes LF. Restore Exchange's endings on the task bodies once the filter has run.
pub fn crlf_task_bodies(v: &mut Value) {
    match v {
        Value::Object(o) => {
            if o.get("__type").and_then(Value::as_str) == Some("Task:#Exchange")
                && let Some(Value::String(b)) = o.get_mut("NormalizedBody").and_then(|n| n.get_mut("Value"))
                && !b.contains('\r')
            {
                *b = b.replace('\n', "\r\n");
            }
            o.values_mut().for_each(crlf_task_bodies);
        }
        Value::Array(a) => a.iter_mut().for_each(crlf_task_bodies),
        _ => {}
    }
}

/// Sorts and pages the rows of the task list, writes `DoItTime`, and leaves out the members the lab does not write for a task row
/// (`IsComplete` / `IsRecurring` when false).
pub fn finish_task_list(view: &TaskView, body: &mut Value) {
    let Some(msgs) = body.pointer_mut("/ResponseMessages/Items").and_then(Value::as_array_mut) else { return };
    for m in msgs {
        let Some(root) = m.get_mut("RootFolder").and_then(Value::as_object_mut) else { continue };
        let Some(Value::Array(items)) = root.get_mut("Items") else { continue };
        for it in items.iter_mut() {
            let Some(o) = it.as_object_mut() else { continue };
            let reminder = (o.get("ReminderIsSet") == Some(&json!(true))).then(|| o.get("ReminderDueBy").cloned()).flatten();
            let doit = reminder.or_else(|| o.get("DueDate").cloned()).or_else(|| o.get("DateTimeCreated").cloned());
            if let Some(d) = doit.filter(|d| !d.is_null()) {
                o.insert("DoItTime".into(), d);
            }
            for k in ["ReminderIsSet", "ReminderDueBy", "DateTimeCreated"] {
                o.remove(k);
            }
            for k in ["IsComplete", "IsRecurring"] {
                if o.get(k) == Some(&json!(false)) {
                    o.remove(k);
                }
            }
        }
        let total = items.len();
        // The EWS command lists the newest first; equal keys stay in their creation order (lab), so the sort starts from the oldest.
        if !view.sort.is_empty() {
            items.reverse();
        }
        let mut keyed: Vec<(Vec<(bool, String)>, Value)> = std::mem::take(items).into_iter().map(|it| (view.sort.iter().map(|(f, _)| task_sort_key(&it, f)).collect(), it)).collect();
        // Lab: the rows are sorted ascending by the keys (equal keys in their creation order); a descending sort is that order reversed
        // as a whole.
        keyed.sort_by(|(a, _), (b, _)| a.cmp(b));
        let reversed = view.sort.first().is_some_and(|(_, desc)| *desc);
        if reversed {
            keyed.reverse();
        }
        let start = view.offset.min(total);
        let page: Vec<Value> = keyed.into_iter().map(|(_, it)| it).skip(start).take(view.max).collect();
        root.insert("IndexedPagingOffset".into(), json!(start + page.len()));
        root.insert("IncludesLastItemInRange".into(), json!(start + page.len() >= total));
        root.insert("TotalItemsInView".into(), json!(total));
        root.insert("Items".into(), Value::Array(page));
    }
}

#[cfg(test)]
mod task_list_tests {
    use super::*;

    fn rows(body: &Value) -> Vec<String> {
        body.pointer("/ResponseMessages/Items/0/RootFolder/Items").and_then(Value::as_array).unwrap().iter().map(|i| i["Subject"].as_str().unwrap().to_owned()).collect()
    }

    #[test]
    fn sorted_paged_with_do_it_time() {
        // The EWS command answers newest first.
        let items = json!([
            {"Subject": "c", "DueDate": "2027-01-03T00:00:00Z", "IsComplete": false},
            {"Subject": "b", "DueDate": "2027-01-02T00:00:00Z", "ReminderIsSet": true, "ReminderDueBy": "2027-01-01T09:00:00Z"},
            {"Subject": "a", "DateTimeCreated": "2026-12-01T00:00:00Z"}]);
        let mut req = json!({"Paging": {"Offset": 0, "MaxEntriesReturned": 2}, "SortOrder": [{"Order": "Ascending", "Path": {"FieldURI": "TaskDueDate"}}], "ItemShape": {"AdditionalProperties": []}});
        let view = prepare_task_list(&mut req).unwrap();
        let mut body = json!({"ResponseMessages": {"Items": [{"RootFolder": {"Items": items}}]}});
        finish_task_list(&view, &mut body);
        assert_eq!(rows(&body), ["a", "b"]);
        assert_eq!(body.pointer("/ResponseMessages/Items/0/RootFolder/Items/0/DoItTime"), Some(&json!("2026-12-01T00:00:00Z")));
        assert_eq!(body.pointer("/ResponseMessages/Items/0/RootFolder/Items/1/DoItTime"), Some(&json!("2027-01-01T09:00:00Z")));
        assert_eq!(body.pointer("/ResponseMessages/Items/0/RootFolder/TotalItemsInView"), Some(&json!(3)));
        assert_eq!(body.pointer("/ResponseMessages/Items/0/RootFolder/IncludesLastItemInRange"), Some(&json!(false)));
    }
}

#[cfg(test)]
mod task_item_tests {
    use super::*;

    #[test]
    fn the_compose_shape_is_the_same_for_the_draft_the_compose_view_loads() {
        let members = named("GetItem", "MailCompose");
        assert!(!members.is_empty() && members == named("CreateItem", "MailCompose"));
    }

    #[test]
    fn task_item_contract() {
        let mut v = json!({"Items": [{"__type": "Task:#Exchange", "PercentComplete": 50.0, "IsComplete": false, "IsRecurring": false,
            "ReminderMinutesBeforeStart": "0", "NormalizedBody": {"Value": "<div>\n</div>\n"},
            "Recurrence": {"DailyRecurrence": {"Interval": "2"}, "NoEndRecurrence": {"StartDate": "2027-03-01Z"}}}]});
        finish_task_items(&mut v);
        let t = &v["Items"][0];
        assert_eq!(t["PercentComplete"], json!("50"));
        assert!(t.get("IsComplete").is_none() && t.get("IsRecurring").is_none());
        assert_eq!(t["ReminderMinutesBeforeStart"], json!(0));
        assert_eq!(t["NormalizedBody"]["Value"], json!("<div>\r\n</div>\r\n"));
        assert_eq!(t["Recurrence"]["RecurrencePattern"]["__type"], json!("DailyRecurrence:#Exchange"));
        assert_eq!(t["Recurrence"]["RecurrenceRange"]["__type"], json!("NoEndRecurrence:#Exchange"));
    }

    #[test]
    fn task_bodies_get_crlf_after_the_html_filter() {
        // The HTML filter writes LF; the task contract (lab) keeps CRLF.
        let mut v = json!({"Items": [{"__type": "Task:#Exchange", "NormalizedBody": {"BodyType": "HTML", "Value": "<div>\n<div>x</div>\n</div>\n"}},
            {"__type": "Message:#Exchange", "NormalizedBody": {"BodyType": "HTML", "Value": "<div>\n<div>x</div>\n</div>\n"}}]});
        crlf_task_bodies(&mut v);
        assert_eq!(v["Items"][0]["NormalizedBody"]["Value"], json!("<div>\r\n<div>x</div>\r\n</div>\r\n"));
        // A message's body is left to its own shape.
        assert_eq!(v["Items"][1]["NormalizedBody"]["Value"], json!("<div>\n<div>x</div>\n</div>\n"));
        // An existing CRLF body is not doubled.
        let mut v = json!({"__type": "Task:#Exchange", "NormalizedBody": {"Value": "<div>\r\n</div>\r\n"}});
        crlf_task_bodies(&mut v);
        assert_eq!(v["NormalizedBody"]["Value"], json!("<div>\r\n</div>\r\n"));
    }
}
