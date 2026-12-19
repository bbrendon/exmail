//! Typed read operations on the source mailbox (all of them go through the allowlisted [`EwsClient`]).

use crate::{
    ews::{EwsClient, EwsError, EwsResult, Op, check, messages},
    xml::{Node, esc},
};
use chrono::{DateTime, NaiveDateTime, Utc};

/// Distinguished folders we map or look at (name, EWS id).
pub const DISTINGUISHED: &[&str] = &[
    "msgfolderroot", "inbox", "drafts", "sentitems", "deleteditems", "junkemail", "outbox", "calendar", "contacts", "tasks", "notes", "journal",
    "syncissues", "conflicts", "localfailures", "serverfailures", "conversationhistory",
];

/// Folder properties we ask for in hierarchy syncs and `GetFolder`.
const FOLDER_PROPS: &str = "<t:AdditionalProperties><t:FieldURI FieldURI=\"folder:DisplayName\"/><t:FieldURI FieldURI=\"folder:FolderClass\"/>\
<t:FieldURI FieldURI=\"folder:ParentFolderId\"/><t:FieldURI FieldURI=\"folder:TotalCount\"/><t:FieldURI FieldURI=\"folder:UnreadCount\"/>\
<t:ExtendedFieldURI PropertyTag=\"0x10f4\" PropertyType=\"Boolean\"/></t:AdditionalProperties>";

pub fn parse_dt(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(d.with_timezone(&Utc));
    }
    NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f").ok().map(|n| n.and_utc())
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SrcFolder {
    pub id: String,
    pub change_key: String,
    pub parent_id: Option<String>,
    pub class: String,
    pub name: String,
    pub total: Option<i64>,
    pub unread: Option<i64>,
    pub hidden: bool,
    /// A search folder (`t:SearchFolder`): a saved search, it holds no items of its own.
    pub search: bool,
}

pub fn parse_folder(n: &Node) -> SrcFolder {
    SrcFolder {
        id: n.c("FolderId").and_then(|f| f.attr("Id")).unwrap_or_default().to_owned(),
        change_key: n.c("FolderId").and_then(|f| f.attr("ChangeKey")).unwrap_or_default().to_owned(),
        parent_id: n.c("ParentFolderId").and_then(|f| f.attr("Id")).map(str::to_owned),
        class: n.text_of("FolderClass").unwrap_or_default().to_owned(),
        name: n.c("DisplayName").map(|d| d.trimmed().to_owned()).unwrap_or_default(),
        total: n.int_of("TotalCount"),
        unread: n.int_of("UnreadCount"),
        hidden: ext_prop(n, "0x10f4").is_some_and(|v| v == "true" || v == "1"),
        search: n.name == "SearchFolder",
    }
}

/// Two property tags written as `0x0e9a` and `0xE9A` are the same tag: EWS answers a `PropertyTag` without the leading
/// zeros (`PropertyTag="0xe9a"` for the ask `0x0E9A`), the request spells it with four digits.
fn same_tag(a: &str, b: &str) -> bool {
    let num = |t: &str| t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).and_then(|h| u32::from_str_radix(h, 16).ok());
    match (num(a), num(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a.eq_ignore_ascii_case(b),
    }
}

/// The value of an extended property by tag (`0x10f4`) or by `set:id` / `set:name` (`meeting:3`).
pub fn ext_prop<'a>(item: &'a Node, key: &str) -> Option<&'a str> {
    for p in item.all("ExtendedProperty") {
        let Some(uri) = p.c("ExtendedFieldURI") else { continue };
        let matches = if let Some(tag) = uri.attr("PropertyTag") {
            same_tag(tag, key)
        } else {
            let set = uri.attr("DistinguishedPropertySetId").or_else(|| uri.attr("PropertySetId")).unwrap_or_default().to_ascii_lowercase();
            let id = uri.attr("PropertyId").or_else(|| uri.attr("PropertyName")).unwrap_or_default();
            format!("{set}:{id}").eq_ignore_ascii_case(key)
        };
        if matches {
            return p.c("Value").map(|v| v.trimmed());
        }
    }
    None
}

#[derive(Debug, Clone, Default)]
pub struct HierarchySync {
    pub state: String,
    pub includes_last: bool,
    pub created: Vec<SrcFolder>,
    pub updated: Vec<SrcFolder>,
    pub deleted: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Create,
    Update,
    Delete,
    ReadFlag,
}

#[derive(Debug, Clone)]
pub struct ItemChange {
    pub kind: ChangeKind,
    pub id: String,
    pub change_key: String,
    /// The EWS item element (`Message`, `CalendarItem`, `Contact`, ...); empty for deletes.
    pub element: String,
    pub class: String,
    pub size: i64,
    pub is_read: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct ItemSync {
    pub state: String,
    pub includes_last: bool,
    pub changes: Vec<ItemChange>,
}

pub fn parse_item_sync(resp: &Node) -> EwsResult<ItemSync> {
    let msg = first_message(Op::SyncFolderItems, resp)?;
    let mut out = ItemSync {
        state: msg.text_of("SyncState").unwrap_or_default().to_owned(),
        includes_last: msg.bool_of("IncludesLastItemInRange").unwrap_or(true),
        changes: Vec::new(),
    };
    if let Some(ch) = msg.c("Changes") {
        for c in &ch.children {
            let kind = match c.name.as_str() {
                "Create" => ChangeKind::Create,
                "Update" => ChangeKind::Update,
                "Delete" => ChangeKind::Delete,
                "ReadFlagChange" => ChangeKind::ReadFlag,
                _ => continue,
            };
            let (item, element) = match kind {
                ChangeKind::Create | ChangeKind::Update => match c.children.first() {
                    Some(i) => (Some(i), i.name.clone()),
                    None => continue,
                },
                _ => (None, String::new()),
            };
            let idn = match item {
                Some(i) => i.c("ItemId"),
                None => c.c("ItemId"),
            };
            let Some(idn) = idn else { continue };
            out.changes.push(ItemChange {
                kind,
                id: idn.attr("Id").unwrap_or_default().to_owned(),
                change_key: idn.attr("ChangeKey").unwrap_or_default().to_owned(),
                element,
                class: item.and_then(|i| i.text_of("ItemClass")).unwrap_or_default().to_owned(),
                size: item.and_then(|i| i.int_of("Size")).unwrap_or(0),
                is_read: c.bool_of("IsRead"),
            });
        }
    }
    Ok(out)
}

pub fn parse_hierarchy_sync(resp: &Node) -> EwsResult<HierarchySync> {
    let msg = first_message(Op::SyncFolderHierarchy, resp)?;
    let mut out = HierarchySync {
        state: msg.text_of("SyncState").unwrap_or_default().to_owned(),
        includes_last: msg.bool_of("IncludesLastFolderInRange").unwrap_or(true),
        ..Default::default()
    };
    if let Some(ch) = msg.c("Changes") {
        for c in &ch.children {
            match c.name.as_str() {
                "Create" => out.created.extend(c.children.first().map(parse_folder)),
                "Update" => out.updated.extend(c.children.first().map(parse_folder)),
                "Delete" => out.deleted.extend(c.c("FolderId").and_then(|f| f.attr("Id")).map(str::to_owned)),
                _ => {}
            }
        }
    }
    Ok(out)
}

fn first_message(op: Op, resp: &Node) -> EwsResult<&Node> {
    let msgs = messages(resp);
    let m = msgs.first().ok_or_else(|| EwsError::Parse(format!("{} response has no message", op.name())))?;
    check(op, m)?;
    Ok(m)
}

/// Kinds of item we fetch with different shapes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Group {
    Mail,
    Calendar,
    Contact,
    DistList,
    Task,
    Note,
    /// `IPM.Activity`: a journal entry.
    Journal,
}

/// Which shape to fetch an item with, from its sync element name and item class.
pub fn group_of(element: &str, class: &str) -> Group {
    let lc = class.to_ascii_lowercase();
    match element {
        "CalendarItem" => Group::Calendar,
        "Contact" => Group::Contact,
        "DistributionList" => Group::DistList,
        "Task" => Group::Task,
        _ if lc.starts_with("ipm.stickynote") => Group::Note,
        _ if lc == "ipm.activity" || lc.starts_with("ipm.activity.") => Group::Journal,
        _ if lc.starts_with("ipm.distlist") => Group::DistList,
        // Servers that report a generic element for PIM items (exmail does for tasks): trust the class.
        _ if lc == "ipm.task" || lc.starts_with("ipm.task.") => Group::Task,
        _ if lc == "ipm.contact" || lc.starts_with("ipm.contact.") => Group::Contact,
        _ if lc == "ipm.appointment" || lc.starts_with("ipm.appointment.") => Group::Calendar,
        _ => Group::Mail,
    }
}

const COMMON_PROPS: &str = "<t:FieldURI FieldURI=\"item:ItemClass\"/><t:FieldURI FieldURI=\"item:Subject\"/><t:FieldURI FieldURI=\"item:Categories\"/>\
<t:FieldURI FieldURI=\"item:Importance\"/><t:FieldURI FieldURI=\"item:Sensitivity\"/><t:FieldURI FieldURI=\"item:DateTimeReceived\"/>\
<t:FieldURI FieldURI=\"item:DateTimeSent\"/><t:FieldURI FieldURI=\"item:DateTimeCreated\"/><t:FieldURI FieldURI=\"item:Size\"/>\
<t:FieldURI FieldURI=\"item:HasAttachments\"/>";

/// The journal's body and its log fields (PSETID_Log) and Companies / Billing / Mileage (PSETID_Common).
static JOURNAL_SHAPE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let mut s = String::from("<t:FieldURI FieldURI=\"item:Body\"/><t:FieldURI FieldURI=\"item:LastModifiedTime\"/>");
    for (set, id, ty) in crate::convert::JOURNAL_PROPS {
        s.push_str(&format!("<t:ExtendedFieldURI PropertySetId=\"{set}\" PropertyId=\"{id}\" PropertyType=\"{ty}\"/>"));
    }
    s
});

fn shape(group: Group) -> String {
    let (mime, body, extra) = match group {
        Group::Mail => (
            true,
            "",
            "<t:FieldURI FieldURI=\"message:IsRead\"/><t:FieldURI FieldURI=\"item:IsDraft\"/><t:FieldURI FieldURI=\"item:Flag\"/>\
             <t:FieldURI FieldURI=\"item:ReminderIsSet\"/><t:FieldURI FieldURI=\"item:ReminderDueBy\"/>\
             <t:FieldURI FieldURI=\"item:ReminderMinutesBeforeStart\"/>\
             <t:FieldURI FieldURI=\"message:InternetMessageId\"/>\
             <t:ExtendedFieldURI PropertyTag=\"0x1081\" PropertyType=\"Integer\"/><t:ExtendedFieldURI PropertyTag=\"0x0e07\" PropertyType=\"Integer\"/>",
        ),
        Group::Calendar => (
            false,
            "<t:BodyType>Best</t:BodyType>",
            "<t:FieldURI FieldURI=\"item:Body\"/><t:FieldURI FieldURI=\"item:Attachments\"/>\
             <t:FieldURI FieldURI=\"item:ReminderIsSet\"/><t:FieldURI FieldURI=\"item:ReminderMinutesBeforeStart\"/>\
             <t:FieldURI FieldURI=\"calendar:UID\"/><t:FieldURI FieldURI=\"calendar:Start\"/><t:FieldURI FieldURI=\"calendar:End\"/>\
             <t:FieldURI FieldURI=\"calendar:OriginalStart\"/><t:FieldURI FieldURI=\"calendar:IsAllDayEvent\"/>\
             <t:FieldURI FieldURI=\"calendar:LegacyFreeBusyStatus\"/><t:FieldURI FieldURI=\"calendar:Location\"/>\
             <t:FieldURI FieldURI=\"calendar:IsMeeting\"/><t:FieldURI FieldURI=\"calendar:IsCancelled\"/><t:FieldURI FieldURI=\"calendar:IsRecurring\"/>\
             <t:FieldURI FieldURI=\"calendar:MeetingRequestWasSent\"/><t:FieldURI FieldURI=\"calendar:IsResponseRequested\"/>\
             <t:FieldURI FieldURI=\"calendar:CalendarItemType\"/><t:FieldURI FieldURI=\"calendar:MyResponseType\"/>\
             <t:FieldURI FieldURI=\"calendar:Organizer\"/><t:FieldURI FieldURI=\"calendar:RequiredAttendees\"/>\
             <t:FieldURI FieldURI=\"calendar:OptionalAttendees\"/><t:FieldURI FieldURI=\"calendar:Resources\"/>\
             <t:FieldURI FieldURI=\"calendar:AppointmentSequenceNumber\"/><t:FieldURI FieldURI=\"calendar:AppointmentState\"/>\
             <t:FieldURI FieldURI=\"calendar:Recurrence\"/><t:FieldURI FieldURI=\"calendar:ModifiedOccurrences\"/>\
             <t:FieldURI FieldURI=\"calendar:DeletedOccurrences\"/><t:FieldURI FieldURI=\"calendar:StartTimeZone\"/>\
             <t:FieldURI FieldURI=\"calendar:EndTimeZone\"/>\
             <t:FieldURI FieldURI=\"calendar:AllowNewTimeProposal\"/><t:FieldURI FieldURI=\"calendar:DateTimeStamp\"/>\
             <t:ExtendedFieldURI DistinguishedPropertySetId=\"Meeting\" PropertyId=\"3\" PropertyType=\"Binary\"/>\
             <t:ExtendedFieldURI DistinguishedPropertySetId=\"Meeting\" PropertyId=\"35\" PropertyType=\"Binary\"/>",
        ),
        Group::Contact | Group::DistList => (false, "<t:BodyType>Best</t:BodyType>", "<t:FieldURI FieldURI=\"item:Body\"/><t:FieldURI FieldURI=\"item:Attachments\"/>"),
        Group::Task => (false, "<t:BodyType>Best</t:BodyType>", "<t:FieldURI FieldURI=\"item:Body\"/><t:FieldURI FieldURI=\"item:Attachments\"/>"),
        Group::Journal => (false, "<t:BodyType>Best</t:BodyType>", JOURNAL_SHAPE.as_str()),
        Group::Note => (
            false,
            "<t:BodyType>Best</t:BodyType>",
            "<t:FieldURI FieldURI=\"item:Body\"/><t:FieldURI FieldURI=\"item:LastModifiedTime\"/>\
             <t:ExtendedFieldURI PropertySetId=\"0006200e-0000-0000-c000-000000000046\" PropertyId=\"35584\" PropertyType=\"Integer\"/>",
        ),
    };
    // Contacts, tasks and distribution lists use AllProperties: their type-specific fields are too many to list.
    let base = if matches!(group, Group::Contact | Group::DistList | Group::Task) { "AllProperties" } else { "IdOnly" };
    format!(
        "<m:ItemShape><t:BaseShape>{base}</t:BaseShape><t:IncludeMimeContent>{mime}</t:IncludeMimeContent>{body}\
         <t:AdditionalProperties>{COMMON_PROPS}{extra}</t:AdditionalProperties></m:ItemShape>"
    )
}

/// Metadata-only shape for read-flag refreshes and verification.
const META_SHAPE: &str = "<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI=\"item:ItemClass\"/>\
<t:FieldURI FieldURI=\"item:Subject\"/><t:FieldURI FieldURI=\"item:DateTimeReceived\"/><t:FieldURI FieldURI=\"item:DateTimeSent\"/><t:FieldURI FieldURI=\"item:Size\"/>\
<t:FieldURI FieldURI=\"item:Categories\"/><t:FieldURI FieldURI=\"item:Importance\"/><t:FieldURI FieldURI=\"item:Flag\"/><t:FieldURI FieldURI=\"item:IsDraft\"/>\
<t:FieldURI FieldURI=\"message:IsRead\"/><t:FieldURI FieldURI=\"calendar:Start\"/><t:FieldURI FieldURI=\"calendar:End\"/>\
<t:FieldURI FieldURI=\"calendar:Recurrence\"/><t:FieldURI FieldURI=\"calendar:IsRecurring\"/><t:FieldURI FieldURI=\"calendar:ModifiedOccurrences\"/>\
<t:FieldURI FieldURI=\"calendar:DeletedOccurrences\"/></t:AdditionalProperties></m:ItemShape>";

/// Like [`messages`], consuming the response.
fn into_messages(resp: Node) -> Vec<Node> {
    if resp.attr("ResponseClass").is_some() {
        return vec![resp];
    }
    resp.children.into_iter().find(|c| c.name == "ResponseMessages").map(|rm| rm.children).unwrap_or_default()
}

pub fn item_ids_xml(ids: &[&str]) -> String {
    let mut s = String::from("<m:ItemIds>");
    for id in ids {
        s.push_str(&format!("<t:ItemId Id=\"{}\"/>", esc(id)));
    }
    s.push_str("</m:ItemIds>");
    s
}

/// One item of a `GetItem` result.
pub type ItemResult = EwsResult<Node>;

pub struct Source {
    pub client: EwsClient,
    /// Distinguished folder the folder hierarchy is synchronised below: `msgfolderroot`, or `archivemsgfolderroot` for the
    /// In-Place Archive view (see [`Source::archive_view`]).
    hierarchy_root: &'static str,
}

impl Source {
    pub fn new(client: EwsClient) -> Self {
        Self { client, hierarchy_root: "msgfolderroot" }
    }

    /// The same mailbox seen through its In-Place Archive: the hierarchy is read below `archivemsgfolderroot`. Ids of
    /// archive folders and items carry the archive mailbox, so
    /// `GetItem`, `SyncFolderItems` and `GetFolder` by id need no other change.
    pub fn archive_view(&self) -> Source {
        Source { client: self.client.clone(), hierarchy_root: "archivemsgfolderroot" }
    }

    /// The root folder of the In-Place Archive (`archivemsgfolderroot`); `None` when the mailbox has no archive.
    // ArchiveItem/FindConversation answer ErrorArchiveMailboxNotEnabled (ErrorInvalidOperation).
    pub async fn archive_root(&self, primary_root: &str) -> EwsResult<Option<SrcFolder>> {
        match self.distinguished_batch(&["archivemsgfolderroot"]).await {
            Ok(v) => Ok(v.into_iter().next().map(|(_, f)| f).filter(|f| f.id != primary_root)),
            Err(e) if matches!(e.code(), Some("ErrorFolderNotFound" | "ErrorItemNotFound" | "ErrorArchiveMailboxNotEnabled" | "ErrorInvalidOperation")) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The public folder tree: the hierarchy is read below `publicfoldersroot`.
    // The distinguished id `publicfoldersroot` is the root of the public folder hierarchy (IPM_SUBTREE of the
    // hierarchy mailbox); EWS routes the call to the public folder mailbox (RemotePublicFolderOperations.Execute).
    pub fn public_view(&self) -> Source {
        Source { client: self.client.clone(), hierarchy_root: "publicfoldersroot" }
    }

    /// The public folder at `path` (display names from the root, case-insensitive); `None` when there is none. Reads the whole
    /// public folder hierarchy (`SyncFolderHierarchy` of `publicfoldersroot`); use on [`Source::public_view`].
    pub async fn find_public_folder(&self, path: &[String]) -> EwsResult<Option<SrcFolder>> {
        let Some((_, root)) = self.distinguished_batch(&["publicfoldersroot"]).await?.into_iter().next() else { return Ok(None) };
        let mut all: Vec<SrcFolder> = Vec::new();
        let mut state = String::new();
        loop {
            let s = self.sync_hierarchy(&state).await?;
            all.extend(s.created);
            all.extend(s.updated);
            if s.includes_last {
                break;
            }
            state = s.state;
        }
        let mut cur = root.id;
        let mut found = None;
        for name in path {
            match all.iter().find(|f| f.parent_id.as_deref() == Some(cur.as_str()) && f.name.eq_ignore_ascii_case(name)) {
                Some(f) => {
                    cur = f.id.clone();
                    found = Some(f.clone());
                }
                None => return Ok(None),
            }
        }
        Ok(found)
    }

    /// `GetItem` with the full shape of `group`; one result per id, in order.
    pub async fn get_items(&self, group: Group, ids: &[&str]) -> EwsResult<Vec<ItemResult>> {
        self.get_items_shape(&shape(group), ids).await
    }

    /// `GetItem` with the metadata shape.
    pub async fn get_items_meta(&self, ids: &[&str]) -> EwsResult<Vec<ItemResult>> {
        self.get_items_shape(META_SHAPE, ids).await
    }

    /// `GetItem` with `IncludeMimeContent` and the metadata shape (verification of mail).
    pub async fn get_items_mime(&self, ids: &[&str]) -> EwsResult<Vec<ItemResult>> {
        self.get_items_shape(&shape(Group::Mail), ids).await
    }

    pub(crate) async fn get_items_shape(&self, shape: &str, ids: &[&str]) -> EwsResult<Vec<ItemResult>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let resp = self.client.call(Op::GetItem, "", &format!("{shape}{}", item_ids_xml(ids))).await?;
        let msgs = into_messages(resp);
        if msgs.len() != ids.len() {
            return Err(EwsError::Parse(format!("GetItem returned {} messages for {} ids", msgs.len(), ids.len())));
        }
        Ok(msgs
            .into_iter()
            .map(|mut m| {
                check(Op::GetItem, &m)?;
                // Take the item out of the message instead of cloning it (it can hold a very large MIME body).
                let items = m.children.iter_mut().find(|c| c.name == "Items").ok_or_else(|| EwsError::Parse("GetItem message without items".into()))?;
                if items.children.is_empty() {
                    return Err(EwsError::Parse("GetItem message without item".into()));
                }
                Ok(items.children.swap_remove(0))
            })
            .collect())
    }

    /// Distinguished folders that exist: (name, folder).
    pub async fn distinguished_folders(&self) -> EwsResult<Vec<(String, SrcFolder)>> {
        match self.distinguished_batch(DISTINGUISHED).await {
            // A server that does not know one of the names rejects the whole request: ask one by one.
            Err(EwsError::Fault { code, .. }) if code == "ErrorInvalidRequest" || code == "ErrorSchemaValidation" => {
                let mut out = Vec::new();
                for d in DISTINGUISHED {
                    match self.distinguished_batch(&[d]).await {
                        Ok(v) => out.extend(v),
                        Err(EwsError::Fault { .. }) => {}
                        Err(e) => return Err(e),
                    }
                }
                Ok(out)
            }
            other => other,
        }
    }

    async fn distinguished_batch(&self, names: &[&str]) -> EwsResult<Vec<(String, SrcFolder)>> {
        let mut ids = String::new();
        for d in names {
            ids.push_str(&format!("<t:DistinguishedFolderId Id=\"{d}\"/>"));
        }
        let resp = self
            .client
            .call(Op::GetFolder, "", &format!("<m:FolderShape><t:BaseShape>IdOnly</t:BaseShape>{FOLDER_PROPS}</m:FolderShape><m:FolderIds>{ids}</m:FolderIds>"))
            .await?;
        let mut out = Vec::new();
        for (name, m) in names.iter().zip(messages(&resp)) {
            match check(Op::GetFolder, m) {
                Ok(()) => {
                    if let Some(f) = m.c("Folders").and_then(|f| f.children.first()) {
                        out.push(((*name).to_owned(), parse_folder(f)));
                    }
                }
                // The archive and conversation history folders do not exist on most mailboxes.
                Err(e) if e.is_not_found() => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// Current folder properties (counts) of folders by id.
    pub async fn get_folders(&self, ids: &[&str]) -> EwsResult<Vec<EwsResult<SrcFolder>>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let list: String = ids.iter().map(|i| format!("<t:FolderId Id=\"{}\"/>", esc(i))).collect();
        let resp = self
            .client
            .call(Op::GetFolder, "", &format!("<m:FolderShape><t:BaseShape>IdOnly</t:BaseShape>{FOLDER_PROPS}</m:FolderShape><m:FolderIds>{list}</m:FolderIds>"))
            .await?;
        let msgs = messages(&resp);
        if msgs.len() != ids.len() {
            return Err(EwsError::Parse("GetFolder message count mismatch".into()));
        }
        Ok(msgs
            .into_iter()
            .map(|m| {
                check(Op::GetFolder, m)?;
                m.c("Folders").and_then(|f| f.children.first()).map(parse_folder).ok_or_else(|| EwsError::Parse("GetFolder without folder".into()))
            })
            .collect())
    }

    pub async fn sync_hierarchy(&self, state: &str) -> EwsResult<HierarchySync> {
        if self.hierarchy_root == "publicfoldersroot" {
            return self.public_hierarchy(state).await;
        }
        let st = if state.is_empty() { String::new() } else { format!("<m:SyncState>{}</m:SyncState>", esc(state)) };
        let resp = self
            .client
            .call(
                Op::SyncFolderHierarchy,
                "",
                &format!("<m:FolderShape><t:BaseShape>IdOnly</t:BaseShape>{FOLDER_PROPS}</m:FolderShape><m:SyncFolderId><t:DistinguishedFolderId Id=\"{}\"/></m:SyncFolderId>{st}", self.hierarchy_root),
            )
            .await?;
        parse_hierarchy_sync(&resp)
    }

    /// The public folder hierarchy as a hierarchy sync. Exchange refuses `SyncFolderHierarchy` below a public folder
    /// (ErrorInvalidOperation "The root of a folder hierarchy synchronization cannot be set to the id of a public folder. Use
    /// FindFolder to synchronize the public folder hierarchy") and allows only a shallow `FindFolder` there, so the tree is
    /// walked one level at a time. Every folder comes back as created (mapping an already mapped folder is a no-op update);
    /// the state is the list of folder ids seen, so a folder gone since the last pass is reported as deleted.
    // FindFolder.ValidateFindFolderOperation refuses only a Deep traversal in a PublicFolderSession
    // (ErrorDeepTraversalsNotAllowedOnPublicFolders). SyncFolderItems has no public folder restriction.
    async fn public_hierarchy(&self, state: &str) -> EwsResult<HierarchySync> {
        const MAX_FOLDERS: usize = 20_000;
        const PAGE: u32 = 500;
        let Some((_, root)) = self.distinguished_batch(&["publicfoldersroot"]).await?.into_iter().next() else {
            return Err(EwsError::Parse("GetFolder publicfoldersroot answered no folder".into()));
        };
        let mut all: Vec<SrcFolder> = Vec::new();
        let mut stack = vec![root.id.clone()];
        while let Some(parent) = stack.pop() {
            let mut offset = 0u32;
            loop {
                let resp = self
                    .client
                    .call(
                        Op::FindFolder,
                        " Traversal=\"Shallow\"",
                        &format!(
                            "<m:FolderShape><t:BaseShape>IdOnly</t:BaseShape>{FOLDER_PROPS}</m:FolderShape>\
                             <m:IndexedPageFolderView MaxEntriesReturned=\"{PAGE}\" Offset=\"{offset}\" BasePoint=\"Beginning\"/>\
                             <m:ParentFolderIds><t:FolderId Id=\"{}\"/></m:ParentFolderIds>",
                            esc(&parent)
                        ),
                    )
                    .await?;
                let msg = first_message(Op::FindFolder, &resp)?;
                let Some(rf) = msg.c("RootFolder") else { break };
                let page: Vec<SrcFolder> = rf.c("Folders").map(|f| f.children.iter().map(parse_folder).collect()).unwrap_or_default();
                let n = page.len() as u32;
                for mut f in page {
                    if f.id.is_empty() {
                        continue;
                    }
                    // The walk knows the parent; the answer's ParentFolderId may be missing or spelled differently.
                    f.parent_id = Some(parent.clone());
                    stack.push(f.id.clone());
                    all.push(f);
                    if all.len() > MAX_FOLDERS {
                        return Err(EwsError::Parse(format!("the public folder tree has more than {MAX_FOLDERS} folders")));
                    }
                }
                if rf.bool_of("IncludesLastItemInRange").unwrap_or(true) || n == 0 {
                    break;
                }
                offset += n;
            }
        }
        let prev: std::collections::HashSet<&str> = state.strip_prefix("pfwalk:").map(|l| l.split(',').filter(|i| !i.is_empty()).collect()).unwrap_or_default();
        let now: std::collections::HashSet<&str> = all.iter().map(|f| f.id.as_str()).collect();
        let deleted = prev.iter().filter(|i| !now.contains(*i)).map(|i| (*i).to_owned()).collect();
        let state = format!("pfwalk:{}", all.iter().map(|f| f.id.as_str()).collect::<Vec<_>>().join(","));
        Ok(HierarchySync { state, includes_last: true, created: all, updated: Vec::new(), deleted })
    }

    pub async fn sync_items(&self, folder_id: &str, state: &str, max: u32) -> EwsResult<ItemSync> {
        let st = if state.is_empty() { String::new() } else { format!("<m:SyncState>{}</m:SyncState>", esc(state)) };
        let resp = self
            .client
            .call(
                Op::SyncFolderItems,
                "",
                &format!(
                    "<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI=\"item:ItemClass\"/><t:FieldURI FieldURI=\"item:Size\"/></t:AdditionalProperties></m:ItemShape>\
                     <m:SyncFolderId><t:FolderId Id=\"{}\"/></m:SyncFolderId>{st}<m:MaxChangesReturned>{max}</m:MaxChangesReturned><m:SyncScope>NormalItems</m:SyncScope>",
                    esc(folder_id)
                ),
            )
            .await?;
        parse_item_sync(&resp)
    }

    /// `GetAttachment`: one result per attachment id.
    pub async fn get_attachments(&self, ids: &[&str]) -> EwsResult<Vec<EwsResult<Node>>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let list: String = ids.iter().map(|i| format!("<t:AttachmentId Id=\"{}\"/>", esc(i))).collect();
        let resp = self
            .client
            .call(Op::GetAttachment, "", &format!("<m:AttachmentShape><t:IncludeMimeContent>true</t:IncludeMimeContent></m:AttachmentShape><m:AttachmentIds>{list}</m:AttachmentIds>"))
            .await?;
        let msgs = messages(&resp);
        if msgs.len() != ids.len() {
            return Err(EwsError::Parse("GetAttachment message count mismatch".into()));
        }
        Ok(msgs
            .into_iter()
            .map(|m| {
                check(Op::GetAttachment, m)?;
                m.c("Attachments").and_then(|a| a.children.first()).cloned().ok_or_else(|| EwsError::Parse("GetAttachment without attachment".into()))
            })
            .collect())
    }

    /// `ResolveNames` for one entry: `(display name, primary smtp, proxy smtp addresses)` of each match.
    pub async fn resolve(&self, entry: &str) -> EwsResult<Vec<Resolved>> {
        let resp = self
            .client
            .call(
                Op::ResolveNames,
                " ReturnFullContactData=\"true\" SearchScope=\"ActiveDirectory\"",
                &format!("<m:UnresolvedEntry>{}</m:UnresolvedEntry>", esc(entry)),
            )
            .await?;
        let mut out = Vec::new();
        for m in messages(&resp) {
            if let Err(e) = check(Op::ResolveNames, m) {
                if e.code() == Some("ErrorNameResolutionNoResults") {
                    continue;
                }
                return Err(e);
            }
            if let Some(set) = m.c("ResolutionSet") {
                out.extend(set.all("Resolution").map(parse_resolution));
            }
        }
        Ok(out)
    }

    /// `GetUserOofSettings` of the connected / impersonated mailbox.
    pub async fn oof(&self, address: &str) -> EwsResult<Node> {
        let resp = self.client.call(Op::GetUserOofSettings, "", &format!("<t:Mailbox><t:Address>{}</t:Address></t:Mailbox>", esc(address))).await?;
        let rm = resp.c("ResponseMessage").unwrap_or(&resp);
        check(Op::GetUserOofSettings, rm)?;
        resp.find("OofSettings").cloned().ok_or_else(|| EwsError::Parse("no OofSettings".into()))
    }

    /// `GetInboxRules` response element.
    pub async fn inbox_rules(&self, address: &str) -> EwsResult<Node> {
        let resp = self.client.call(Op::GetInboxRules, "", &format!("<m:MailboxSmtpAddress>{}</m:MailboxSmtpAddress>", esc(address))).await?;
        if let Some(rm) = messages(&resp).first().copied().or(Some(&resp)) {
            check(Op::GetInboxRules, rm)?;
        }
        Ok(resp)
    }

    /// The rule messages in the associated contents (FAI) of the Inbox (`IPM.ExtendedRule.Message`,
    /// `IPM.Rule.Version2.Message`): `FindItem` with `Traversal="Associated"` lists the Inbox's hidden items, then the
    /// rule messages are read with their properties (a table column cuts large binaries, `GetItem` does not).
    /// The second value says how many associated items were listed (so "no rule messages" can be told from "nothing visible").
    pub async fn rule_messages(&self) -> EwsResult<(Vec<crate::rules_fai::RuleMessage>, usize)> {
        use crate::rules_fai::{MAX_MESSAGES, PROPS, RuleMessage};
        let mut ids: Vec<String> = Vec::new();
        let mut listed = 0usize;
        let mut offset = 0usize;
        loop {
            let resp = self
                .client
                .call(
                    Op::FindItem,
                    " Traversal=\"Associated\"",
                    &format!(
                        "<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI=\"item:ItemClass\"/></t:AdditionalProperties></m:ItemShape>\
                         <m:IndexedPageItemView MaxEntriesReturned=\"200\" Offset=\"{offset}\" BasePoint=\"Beginning\"/>\
                         <m:ParentFolderIds><t:DistinguishedFolderId Id=\"inbox\"/></m:ParentFolderIds>"
                    ),
                )
                .await?;
            let msg = first_message(Op::FindItem, &resp)?;
            let root = msg.c("RootFolder");
            let mut page = 0usize;
            if let Some(items) = root.and_then(|r| r.c("Items")) {
                for it in &items.children {
                    page += 1;
                    let class = it.text_of("ItemClass").unwrap_or_default().to_ascii_lowercase();
                    if (class.starts_with("ipm.rule.") || class == "ipm.extendedrule.message")
                        && let Some(id) = it.c("ItemId").and_then(|i| i.attr("Id"))
                    {
                        ids.push(id.to_owned());
                    }
                }
            }
            listed += page;
            offset += page;
            let last = root.and_then(|r| r.attr("IncludesLastItemInRange")).is_none_or(|v| v == "true");
            // A bounded walk: an Inbox with more associated items than this holds no rule messages beyond them that matter.
            if page == 0 || last || offset >= 5000 || ids.len() >= MAX_MESSAGES {
                break;
            }
        }
        ids.truncate(MAX_MESSAGES);
        let mut shape = String::from("<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI=\"item:ItemClass\"/>");
        for (tag, ty) in PROPS {
            shape.push_str(&format!("<t:ExtendedFieldURI PropertyTag=\"{tag}\" PropertyType=\"{ty}\"/>"));
        }
        shape.push_str("</t:AdditionalProperties></m:ItemShape>");
        let mut out = Vec::new();
        let (mut unreadable, mut first_error) = (0usize, None::<String>);
        for chunk in ids.chunks(10) {
            let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
            for res in self.get_items_shape(&shape, &refs).await? {
                match res {
                    Ok(n) => out.extend(RuleMessage::from_item(&n)),
                    Err(e) => {
                        unreadable += 1;
                        first_error.get_or_insert_with(|| e.to_string());
                    }
                }
            }
        }
        if out.is_empty()
            && let Some(e) = first_error
        {
            return Err(crate::ews::EwsError::Parse(format!("{unreadable} associated item(s) could not be read: {e}")));
        }
        Ok((out, listed))
    }

    /// The reply templates of the Inbox (`IPM.Note.Rules.ReplyTemplate.Microsoft`, `IPM.Note.Rules.OofTemplate.Microsoft`):
    /// associated messages that `OP_REPLY` / `OP_OOF_REPLY` rule actions name. Listed like the rule messages, then read with
    /// subject, text body, recipients and `PidTagReplyTemplateId`.
    pub async fn reply_templates(&self) -> EwsResult<Vec<crate::rules_fai::ReplyTemplate>> {
        use crate::rules_fai::{MAX_TEMPLATES, ReplyTemplate, is_template_class};
        let mut ids: Vec<String> = Vec::new();
        let mut offset = 0usize;
        loop {
            let resp = self
                .client
                .call(
                    Op::FindItem,
                    " Traversal=\"Associated\"",
                    &format!(
                        "<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI=\"item:ItemClass\"/></t:AdditionalProperties></m:ItemShape>\
                         <m:IndexedPageItemView MaxEntriesReturned=\"200\" Offset=\"{offset}\" BasePoint=\"Beginning\"/>\
                         <m:ParentFolderIds><t:DistinguishedFolderId Id=\"inbox\"/></m:ParentFolderIds>"
                    ),
                )
                .await?;
            let msg = first_message(Op::FindItem, &resp)?;
            let root = msg.c("RootFolder");
            let mut page = 0usize;
            if let Some(items) = root.and_then(|r| r.c("Items")) {
                for it in &items.children {
                    page += 1;
                    if is_template_class(it.text_of("ItemClass").unwrap_or_default())
                        && let Some(id) = it.c("ItemId").and_then(|i| i.attr("Id"))
                    {
                        ids.push(id.to_owned());
                    }
                }
            }
            offset += page;
            let last = root.and_then(|r| r.attr("IncludesLastItemInRange")).is_none_or(|v| v == "true");
            if page == 0 || last || offset >= 5000 || ids.len() >= MAX_TEMPLATES {
                break;
            }
        }
        ids.truncate(MAX_TEMPLATES);
        let shape = "<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:BodyType>Text</t:BodyType><t:AdditionalProperties><t:FieldURI FieldURI=\"item:ItemClass\"/>\
                     <t:FieldURI FieldURI=\"item:Subject\"/><t:FieldURI FieldURI=\"item:Body\"/><t:FieldURI FieldURI=\"message:ToRecipients\"/>\
                     <t:ExtendedFieldURI PropertyTag=\"0x65c2\" PropertyType=\"Binary\"/></t:AdditionalProperties></m:ItemShape>";
        let mut out = Vec::new();
        for chunk in ids.chunks(10) {
            let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
            for res in self.get_items_shape(shape, &refs).await? {
                // A template that cannot be read is left out: the rule that names it is then imported disabled.
                out.extend(res.ok().and_then(|n| ReplyTemplate::from_item(&n)));
            }
        }
        Ok(out)
    }

    /// The time zone of the mailbox owner: the `timezone` entry of the `OWA.UserOptions` dictionary in the mailbox's root
    /// folder (`UserOptions.TimeZone`), a Windows zone id. `None` when the mailbox has no such option.
    pub async fn mailbox_time_zone(&self) -> EwsResult<Option<String>> {
        let res = self
            .client
            .call(
                Op::GetUserConfiguration,
                "",
                "<m:UserConfigurationName Name=\"OWA.UserOptions\"><t:DistinguishedFolderId Id=\"root\"/></m:UserConfigurationName>\
                 <m:UserConfigurationProperties>Dictionary</m:UserConfigurationProperties>",
            )
            .await?;
        let Some(m) = messages(&res).first().copied() else { return Ok(None) };
        match check(Op::GetUserConfiguration, m) {
            Ok(()) => {}
            Err(e) if e.is_not_found() || e.code() == Some("ErrorItemNotFound") => return Ok(None),
            Err(e) => return Err(e),
        }
        Ok(m.find("Dictionary").and_then(|d| {
            d.all("DictionaryEntry").find_map(|e| {
                let key = e.c("DictionaryKey")?.text_of("Value")?;
                if !key.trim().eq_ignore_ascii_case("timezone") {
                    return None;
                }
                let v = e.c("DictionaryValue")?.text_of("Value")?.trim().to_owned();
                (!v.is_empty()).then_some(v)
            })
        }))
    }

    /// The permission sets (ACLs) of folders, one result per id: `None` when the answer has no permission set (a folder
    /// kind that does not carry one, or a server that left it out), which is not the same as an empty ACL.
    /// A separate `GetFolder` shape: `folder:PermissionSet` is not asked for in hierarchy syncs.
    pub async fn folder_permissions(&self, ids: &[&str]) -> EwsResult<Vec<EwsResult<Option<Vec<crate::mailbox_settings::SrcAce>>>>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let list: String = ids.iter().map(|i| format!("<t:FolderId Id=\"{}\"/>", esc(i))).collect();
        let resp = self
            .client
            .call(
                Op::GetFolder,
                "",
                &format!(
                    "<m:FolderShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI=\"folder:PermissionSet\"/></t:AdditionalProperties></m:FolderShape>\
                     <m:FolderIds>{list}</m:FolderIds>"
                ),
            )
            .await?;
        let msgs = messages(&resp);
        if msgs.len() != ids.len() {
            return Err(EwsError::Parse("GetFolder message count mismatch".into()));
        }
        Ok(msgs
            .into_iter()
            .map(|m| {
                check(Op::GetFolder, m)?;
                let f = m.c("Folders").and_then(|f| f.children.first()).ok_or_else(|| EwsError::Parse("GetFolder without folder".into()))?;
                Ok(crate::mailbox_settings::parse_permission_set(f))
            })
            .collect())
    }

    /// `GetDelegate` of a mailbox, with the folder permission levels (the levels themselves arrive with the folders' ACLs).
    pub async fn delegates(&self, address: &str) -> EwsResult<crate::mailbox_settings::SrcDelegates> {
        let resp = self
            .client
            .call(Op::GetDelegate, " IncludePermissions=\"true\"", &format!("<m:Mailbox><t:EmailAddress>{}</t:EmailAddress></m:Mailbox>", esc(address)))
            .await?;
        // The whole request failing is a message on the response itself; one user failing is one of its messages.
        check(Op::GetDelegate, &resp)?;
        Ok(crate::mailbox_settings::parse_delegates(&resp))
    }

    /// A user configuration object of the source (`GetUserConfiguration`) in a distinguished folder: its response message,
    /// or `None` when the mailbox has none by that name.
    pub async fn user_configuration(&self, name: &str, folder: &str, props: &str) -> EwsResult<Option<Node>> {
        let res = self
            .client
            .call(
                Op::GetUserConfiguration,
                "",
                &format!(
                    "<m:UserConfigurationName Name=\"{}\"><t:DistinguishedFolderId Id=\"{}\"/></m:UserConfigurationName><m:UserConfigurationProperties>{props}</m:UserConfigurationProperties>",
                    esc(name),
                    esc(folder)
                ),
            )
            .await?;
        let Some(m) = messages(&res).first().copied() else { return Ok(None) };
        match check(Op::GetUserConfiguration, m) {
            Ok(()) => Ok(Some(m.clone())),
            Err(e) if e.is_not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The category list (`IPM.Configuration.CategoryList` in the calendar folder): the raw XML.
    pub async fn category_list(&self) -> EwsResult<Option<String>> {
        use base64::{Engine, engine::general_purpose::STANDARD as B64};
        let res = self
            .client
            .call(
                Op::GetUserConfiguration,
                "",
                "<m:UserConfigurationName Name=\"CategoryList\"><t:DistinguishedFolderId Id=\"calendar\"/></m:UserConfigurationName>\
                 <m:UserConfigurationProperties>XmlData</m:UserConfigurationProperties>",
            )
            .await?;
        let Some(m) = messages(&res).first().copied() else { return Ok(None) };
        match check(Op::GetUserConfiguration, m) {
            Ok(()) => {}
            Err(e) if e.code() == Some("ErrorItemNotFound") => return Ok(None),
            Err(e) => return Err(e),
        }
        let Some(data) = m.find("XmlData") else { return Ok(None) };
        let raw = B64.decode(data.trimmed().as_bytes()).map_err(|e| EwsError::Parse(format!("category list: {e}")))?;
        Ok(Some(String::from_utf8_lossy(&raw).trim_start_matches('\u{feff}').to_owned()))
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Resolved {
    pub display_name: String,
    pub address: String,
    pub routing_type: String,
    pub mailbox_type: String,
    /// SMTP proxy addresses (`smtp:` entries of the contact data).
    pub proxies: Vec<String>,
    /// `x500:` proxy addresses (without the prefix), legacyExchangeDNs of the mailbox.
    pub x500: Vec<String>,
}

pub fn parse_resolution(r: &Node) -> Resolved {
    let mb = r.c("Mailbox");
    let mut out = Resolved {
        display_name: mb.and_then(|m| m.text_of("Name")).unwrap_or_default().to_owned(),
        address: mb.and_then(|m| m.text_of("EmailAddress")).unwrap_or_default().to_owned(),
        routing_type: mb.and_then(|m| m.text_of("RoutingType")).unwrap_or_default().to_owned(),
        mailbox_type: mb.and_then(|m| m.text_of("MailboxType")).unwrap_or_default().to_owned(),
        proxies: Vec::new(),
        x500: Vec::new(),
    };
    if let Some(c) = r.c("Contact") {
        if let Some(d) = c.text_of("DisplayName").filter(|_| out.display_name.is_empty()) {
            out.display_name = d.to_owned();
        }
        if let Some(e) = c.c("EmailAddresses") {
            for en in e.all("Entry") {
                let v = en.trimmed();
                let lower = v.to_ascii_lowercase();
                if lower.starts_with("x500:") {
                    let dn = v[5..].trim();
                    if dn.starts_with('/') && !out.x500.iter().any(|x| x.eq_ignore_ascii_case(dn)) {
                        out.x500.push(dn.to_owned());
                    }
                } else if let Some(a) = lower.strip_prefix("smtp:") {
                    // `SMTP:` (upper case) is the primary address, `smtp:` an alias; both are addresses of the mailbox.
                    let original = &v[5..];
                    if !a.is_empty() && !out.proxies.iter().any(|p| p.eq_ignore_ascii_case(original)) {
                        out.proxies.push(original.to_owned());
                    }
                } else if !lower.contains(':') && v.contains('@') && !out.proxies.iter().any(|p| p.eq_ignore_ascii_case(v)) {
                    out.proxies.push(v.to_owned());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml;

    #[test]
    fn folder_and_hierarchy_sync_parse() {
        let x = br#"<m:SyncFolderHierarchyResponse xmlns:m="m" xmlns:t="t"><m:ResponseMessages><m:SyncFolderHierarchyResponseMessage ResponseClass="Success"><m:ResponseCode>NoError</m:ResponseCode>
<m:SyncState>AAA=</m:SyncState><m:IncludesLastFolderInRange>true</m:IncludesLastFolderInRange><m:Changes>
<t:Create><t:Folder><t:FolderId Id="F1" ChangeKey="c1"/><t:ParentFolderId Id="P" ChangeKey="x"/><t:FolderClass>IPF.Note</t:FolderClass><t:DisplayName>Projekte &amp; Ideen</t:DisplayName><t:TotalCount>7</t:TotalCount><t:UnreadCount>2</t:UnreadCount>
<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0x10f4" PropertyType="Boolean"/><t:Value>true</t:Value></t:ExtendedProperty></t:Folder></t:Create>
<t:Update><t:CalendarFolder><t:FolderId Id="F2" ChangeKey="c2"/><t:DisplayName>Calendar</t:DisplayName></t:CalendarFolder></t:Update>
<t:Create><t:SearchFolder><t:FolderId Id="F4" ChangeKey="c4"/><t:DisplayName>Unread</t:DisplayName></t:SearchFolder></t:Create>
<t:Delete><t:FolderId Id="F3"/></t:Delete></m:Changes></m:SyncFolderHierarchyResponseMessage></m:ResponseMessages></m:SyncFolderHierarchyResponse>"#;
        let h = parse_hierarchy_sync(&xml::parse(x).unwrap()).unwrap();
        assert_eq!(h.state, "AAA=");
        assert!(h.includes_last);
        assert_eq!(h.created[0], SrcFolder { id: "F1".into(), change_key: "c1".into(), parent_id: Some("P".into()), class: "IPF.Note".into(), name: "Projekte & Ideen".into(), total: Some(7), unread: Some(2), hidden: true, search: false });
        assert_eq!(h.updated[0].id, "F2");
        assert!(!h.updated[0].search && h.created[1].id == "F4" && h.created[1].search, "a search folder is told apart by its element");
        assert_eq!(h.deleted, vec!["F3"]);
    }

    #[test]
    fn item_sync_parse() {
        let x = br#"<m:SyncFolderItemsResponse xmlns:m="m" xmlns:t="t"><m:ResponseMessages><m:SyncFolderItemsResponseMessage ResponseClass="Success"><m:ResponseCode>NoError</m:ResponseCode>
<m:SyncState>S1</m:SyncState><m:IncludesLastItemInRange>false</m:IncludesLastItemInRange><m:Changes>
<t:Create><t:Message><t:ItemId Id="I1" ChangeKey="k1"/><t:ItemClass>IPM.Note</t:ItemClass><t:Size>1234</t:Size></t:Message></t:Create>
<t:Update><t:CalendarItem><t:ItemId Id="I2" ChangeKey="k2"/><t:ItemClass>IPM.Appointment</t:ItemClass></t:CalendarItem></t:Update>
<t:Delete><t:ItemId Id="I3"/></t:Delete><t:ReadFlagChange><t:ItemId Id="I4" ChangeKey="k"/><t:IsRead>true</t:IsRead></t:ReadFlagChange></m:Changes></m:SyncFolderItemsResponseMessage></m:ResponseMessages></m:SyncFolderItemsResponse>"#;
        let s = parse_item_sync(&xml::parse(x).unwrap()).unwrap();
        assert_eq!(s.state, "S1");
        assert!(!s.includes_last);
        let k: Vec<_> = s.changes.iter().map(|c| (c.kind, c.id.as_str(), c.element.as_str(), c.size)).collect();
        assert_eq!(k, vec![(ChangeKind::Create, "I1", "Message", 1234), (ChangeKind::Update, "I2", "CalendarItem", 0), (ChangeKind::Delete, "I3", "", 0), (ChangeKind::ReadFlag, "I4", "", 0)]);
        assert_eq!(s.changes[3].is_read, Some(true));
        assert_eq!(s.changes[0].class, "IPM.Note");
    }

    #[test]
    fn error_message_is_reported() {
        let x = br#"<m:SyncFolderItemsResponse xmlns:m="m"><m:ResponseMessages><m:SyncFolderItemsResponseMessage ResponseClass="Error"><m:MessageText>nope</m:MessageText><m:ResponseCode>ErrorInvalidSyncStateData</m:ResponseCode></m:SyncFolderItemsResponseMessage></m:ResponseMessages></m:SyncFolderItemsResponse>"#;
        let e = parse_item_sync(&xml::parse(x).unwrap()).unwrap_err();
        assert_eq!(e.code(), Some("ErrorInvalidSyncStateData"));
    }

    #[test]
    fn groups() {
        assert_eq!(group_of("Message", "IPM.Note"), Group::Mail);
        assert_eq!(group_of("MeetingRequest", "IPM.Schedule.Meeting.Request"), Group::Mail);
        assert_eq!(group_of("Message", "IPM.StickyNote"), Group::Note);
        assert_eq!(group_of("CalendarItem", "IPM.Appointment"), Group::Calendar);
        assert_eq!(group_of("Contact", "IPM.Contact"), Group::Contact);
        assert_eq!(group_of("Message", "IPM.DistList"), Group::DistList);
        assert_eq!(group_of("Task", "IPM.Task"), Group::Task);
        assert_eq!(group_of("Message", "IPM.Task"), Group::Task);
        assert_eq!(group_of("Message", "IPM.TaskRequest"), Group::Mail);
    }

    #[test]
    fn resolution_proxies() {
        let x = br#"<t:Resolution xmlns:t="t"><t:Mailbox><t:Name>Alice A</t:Name><t:EmailAddress>alice@x.test</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType><t:MailboxType>Mailbox</t:MailboxType></t:Mailbox>
<t:Contact><t:DisplayName>Alice A</t:DisplayName><t:EmailAddresses><t:Entry Key="EmailAddress1">SMTP:alice@x.test</t:Entry><t:Entry Key="EmailAddress2">smtp:a.a@x.test</t:Entry><t:Entry Key="EmailAddress3">x500:/o=X</t:Entry></t:EmailAddresses></t:Contact></t:Resolution>"#;
        let r = parse_resolution(&xml::parse(x).unwrap());
        assert_eq!(r.proxies, vec!["alice@x.test", "a.a@x.test"]);
        assert_eq!(r.x500, vec!["/o=X"]);
        assert_eq!(r.display_name, "Alice A");
    }

    #[test]
    fn ext_props_by_tag_and_set() {
        let x = br#"<t:CalendarItem xmlns:t="t"><t:ExtendedProperty><t:ExtendedFieldURI DistinguishedPropertySetId="Meeting" PropertyId="3" PropertyType="Binary"/><t:Value>QUJD</t:Value></t:ExtendedProperty>
<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0x1081" PropertyType="Integer"/><t:Value>102</t:Value></t:ExtendedProperty></t:CalendarItem>"#;
        let n = xml::parse(x).unwrap();
        assert_eq!(ext_prop(&n, "meeting:3"), Some("QUJD"));
        assert_eq!(ext_prop(&n, "0x1081"), Some("102"));
        assert_eq!(ext_prop(&n, "0x1090"), None);
    }

    /// EWS answers `PropertyTag="0xe9a"` to an ask for `0x0E9A` (no leading zeros); the rule messages' blobs were lost to this.
    #[test]
    fn ext_props_match_a_tag_without_its_leading_zeros() {
        let x = br#"<t:Item xmlns:t="t"><t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0xe9a" PropertyType="Binary"/><t:Value>QUJD</t:Value></t:ExtendedProperty>
<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0x65ee" PropertyType="Binary"/><t:Value>REVG</t:Value></t:ExtendedProperty></t:Item>"#;
        let n = xml::parse(x).unwrap();
        assert_eq!(ext_prop(&n, "0x0e9a"), Some("QUJD"));
        assert_eq!(ext_prop(&n, "0x0E9A"), Some("QUJD"));
        assert_eq!(ext_prop(&n, "0xe9a"), Some("QUJD"));
        assert_eq!(ext_prop(&n, "0x65EE"), Some("REVG"));
        assert_eq!(ext_prop(&n, "0x0e99"), None);
    }

    #[test]
    fn dates() {
        assert_eq!(parse_dt("2026-12-04T09:30:00Z").unwrap().to_rfc3339(), "2026-12-04T09:30:00+00:00");
        assert_eq!(parse_dt("2026-12-04T09:30:00.123").unwrap().timestamp(), parse_dt("2026-12-04T09:30:00Z").unwrap().timestamp());
        assert!(parse_dt("nope").is_none());
    }
}
