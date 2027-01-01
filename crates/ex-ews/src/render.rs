//! Response shapes (IdOnly / Default / AllProperties + AdditionalProperties) and the item / folder renderers.
//! Element order follows the XSD sequences in `Types.xsd`.

use crate::{
    Ctx,
    error::{EwsError, R},
    access,
    ids::{self, Kind},
    mime::{Att, self, MimeDoc, Person},
    props,
    xml::{Node, Out},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_store::{Flags, Folder, FolderRole, Item};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Base {
    IdOnly,
    Default,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyPref {
    Best,
    Html,
    Text,
}

/// A requested extended property. The update and value decoding of the path are deferred to the renderer so that an invalid
/// path fails the response message of the object it was asked for (Exchange answers `ErrorInvalidExtendedProperty` there,
/// not as a fault).
#[derive(Debug, Clone)]
pub struct ExtProp {
    pub uri: R<crate::extprops::ExtUri>,
}

#[derive(Debug, Clone)]
pub struct Shape {
    pub base: Base,
    /// Lower-cased `FieldURI` values from `AdditionalProperties`.
    pub add: HashSet<String>,
    /// `IndexedFieldURI`s: (lower-cased path, index).
    pub indexed: Vec<(String, String)>,
    pub ext: Vec<ExtProp>,
    pub mime: bool,
    pub body: BodyPref,
    /// Property-bag read (FindItem / SyncFolderItems): Default excludes Body.
    pub bag: bool,
    /// The members of the item type's own Default shape (a meeting message has its own list), lower-cased `FieldURI`s.
    pub only: Option<&'static [&'static str]>,
}

impl Shape {
    /// Parses `ItemShape` / `FolderShape` (missing => Default).
    pub fn parse(n: Option<&Node>, bag: bool) -> R<Self> {
        let mut s = Self { base: Base::Default, add: HashSet::new(), indexed: vec![], ext: vec![], mime: false, body: BodyPref::Best, bag, only: None };
        let Some(n) = n else { return Ok(s) };
        if let Some(b) = n.t_text("BaseShape") {
            s.base = match b {
                "IdOnly" => Base::IdOnly,
                "Default" => Base::Default,
                "AllProperties" => Base::All,
                // Lab: an enumeration value outside the schema fails deserialization as a plain ErrorInvalidRequest fault.
                _ => return Err(EwsError::new("ErrorInvalidRequest")),
            };
        }
        s.mime = n.t_text("IncludeMimeContent").and_then(crate::xml::parse_bool).unwrap_or(false);
        // Lab: a BodyType outside BodyTypeResponseType (Best, HTML, Text) fails deserialization (ErrorInvalidRequest fault).
        s.body = match n.t_text("BodyType") {
            Some("HTML") => BodyPref::Html,
            Some("Text") => BodyPref::Text,
            Some("Best") | None => BodyPref::Best,
            Some(_) => return Err(EwsError::new("ErrorInvalidRequest")),
        };
        if let Some(a) = n.t("AdditionalProperties") {
            for p in &a.children {
                match p.name.as_str() {
                    "FieldURI" | "IndexedFieldURI" => {
                        if let Some(u) = p.attr("FieldURI") {
                            let u = u.to_ascii_lowercase();
                            if p.name == "IndexedFieldURI" {
                                s.indexed.push((u.clone(), p.attr("FieldIndex").unwrap_or_default().to_owned()));
                                continue;
                            }
                            if u == "item:mimecontent" && !bag {
                                s.mime = true;
                            }
                            s.add.insert(u);
                        }
                    }
                    "ExtendedFieldURI" => {
                        // The
                        // result is kept as an error so the response message of the object reports it (lab: GetItem and
                        // GetFolder answer ErrorInvalidExtendedProperty, not a fault).
                        let uri = crate::extprops::ExtUri::parse(p).and_then(|u| {
                            u.validate()?;
                            Ok(u)
                        });
                        s.ext.push(ExtProp { uri });
                    }
                    _ => {}
                }
            }
        }
        Ok(s)
    }

    /// Whether a property is emitted: in AllProperties, in Default (`def`), or explicitly requested.
    pub fn has(&self, uri: &str, def: bool) -> bool {
        // Lab: a property-bag read (FindItem, SyncFolderItems) cannot return these, not even when they are asked for one by one.
        if self.bag && BAG_UNSUPPORTED.contains(&uri) {
            return false;
        }
        // Lab: AllProperties does not include these (they come only when asked for one by one).
        if self.base == Base::All && ALL_EXCLUDED.contains(&uri) {
            return self.add.contains(uri);
        }
        let base = match self.base {
            Base::All => true,
            Base::Default => self.only.map_or(def, |l| l.contains(&uri)),
            Base::IdOnly => false,
        };
        base || self.add.contains(uri)
    }

    /// Like `has`, but only from the base shape: a property that cannot be asked for by its path (lab: the dictionaries of a
    /// contact come with Default and AllProperties, or by `IndexedFieldURI`; a plain `FieldURI` of one answers nothing).
    pub fn has_from_base(&self, uri: &str, def: bool) -> bool {
        match self.base {
            Base::All => true,
            Base::Default => self.only.map_or(def, |l| l.contains(&uri)),
            Base::IdOnly => false,
        }
    }

    /// Like `has`, for properties a property-bag read (`bag`: FindItem, SyncFolderItems) cannot return at all (lab: not even
    /// when requested one by one).
    pub fn has_bag(&self, uri: &str, def: bool, bag: bool) -> bool {
        if bag {
            false
        } else {
            self.has(uri, def)
        }
    }

    /// The indexes asked for of a dictionary path (`IndexedFieldURI`), e.g. `contacts:emailaddress`.
    pub fn indexes(&self, uri: &str) -> Vec<&str> {
        self.indexed.iter().filter(|(u, _)| u == uri).map(|(_, i)| i.as_str()).collect()
    }

    /// Emitted only when explicitly requested (AllProperties removes these).
    pub fn explicit(&self, uri: &str) -> bool {
        self.add.contains(uri)
    }
}

const ALL_EXCLUDED: &[&str] = &[
    "item:uniquebody", "item:normalizedbody", "item:preview", "calendar:enhancedlocation", "item:storeentryid", "calendar:starttimezone", "calendar:endtimezone",
];

const BAG_UNSUPPORTED: &[&str] = &[
    "item:body", "item:uniquebody", "item:normalizedbody", "item:attachments", "item:responseobjects",
    "message:torecipients", "message:ccrecipients", "message:bccrecipients", "item:mimecontent", "item:internetmessageheaders",
];

// ------------------------------------------------------------------ folder lookup

/// The Recoverable Items folder a distinguished folder name stands for (`DistinguishedFolderIdNameType`).
pub fn dumpster_of_name(name: &str) -> Option<ex_store::DumpsterFolder> {
    use ex_store::DumpsterFolder as D;
    match name {
        "recoverableitemsroot" => Some(D::Root),
        "recoverableitemsdeletions" => Some(D::Deletions),
        "recoverableitemspurges" => Some(D::Purges),
        "recoverableitemsversions" => Some(D::Versions),
        _ => None,
    }
}

/// The archive mailbox folders the `archive*` distinguished names stand for.
async fn archive_folder(actx: &Ctx, name: &str) -> Option<Folder> {
    use ex_store::DumpsterFolder as D;
    let st = actx.store();
    let a = actx.aid();
    match name {
        "archiveroot" => st.folder_by_role(a, FolderRole::Root).await.ok(),
        "archivemsgfolderroot" => st.folder_by_role(a, FolderRole::MsgFolderRoot).await.ok(),
        "archiveinbox" => st.folder_by_role(a, FolderRole::Inbox).await.ok(),
        "archivedeleteditems" => st.folder_by_role(a, FolderRole::DeletedItems).await.ok(),
        "archiverecoverableitemsroot" => st.dumpster_folder(a, D::Root).await.ok(),
        "archiverecoverableitemsdeletions" => st.dumpster_folder(a, D::Deletions).await.ok(),
        "archiverecoverableitemsversions" => st.dumpster_folder(a, D::Versions).await.ok(),
        "archiverecoverableitemspurges" => st.dumpster_folder(a, D::Purges).await.ok(),
        "archiverecoverableitemsdiscoveryholds" => st.special_folder(a, "rdiscoveryholds").await.ok(),
        _ => None,
    }
}

/// Is this one of the nine `archive*` distinguished folder names (`IdConverter.IsArchiveDistinguishedFolderId`)?
fn is_archive_name(name: &str) -> bool {
    matches!(
        name,
        "archiveroot"
            | "archivemsgfolderroot"
            | "archiveinbox"
            | "archivedeleteditems"
            | "archiverecoverableitemsroot"
            | "archiverecoverableitemsdeletions"
            | "archiverecoverableitemsversions"
            | "archiverecoverableitemspurges"
            | "archiverecoverableitemsdiscoveryholds"
    )
}

/// Is this folder part of the Recoverable Items tree?
pub fn is_dumpster(f: &Folder) -> bool {
    f.special.as_deref().is_some_and(|s| ex_store::DumpsterFolder::ALL.iter().any(|d| d.special() == s))
}

/// Is this the Recoverable Items DiscoveryHolds folder (`recoverableitemsdiscoveryholds`, made on request)? The id GetFolder
/// returns for it opens it again.
pub fn is_discovery_holds(f: &Folder) -> bool {
    f.special.as_deref() == Some("rdiscoveryholds")
}

/// Is this one of the people folders (`DistinguishedFolderIdName` `recipientcache`, `relevantcontacts`, ...)?
pub fn is_people_folder(f: &Folder) -> bool {
    f.special.as_deref().is_some_and(|s| ex_store::PEOPLE_DISTINGUISHED.contains(&s))
}

/// The distinguished folder names that stand for one of exmail's internal (special) folders: `(name, special key)`.
pub const DISTINGUISHED_SPECIAL: &[(&str, &str)] = &[
    ("searchfolders", "finder"),
    ("syncissues", "syncissues"),
    ("conflicts", "conflicts"),
    ("localfailures", "localfailures"),
    ("serverfailures", "serverfailures"),
    ("yammerroot", "yammerroot"),
    ("yammerinbound", "yammerinbound"),
    ("yammeroutbound", "yammeroutbound"),
    ("yammerfeeds", "yammerfeeds"),
    // The default folders of DefaultFoldersCatalog a fresh mailbox has (`CreateIfMissing`) that have a DistinguishedFolderIdName.
    ("peopleconnect", "peopleconnect"),
    ("inference", "inference"),
    ("temporarysaves", "temporarysaves"),
    ("orionnotes", "orionnotes"),
    ("xrminsights", "xrminsights"),
    // Deferred default folders (`AlwaysDeferInitialization`), reached by distinguished id only.
    ("teamchathistory", "teamchathistory"),
    ("sharepointnotifications", "sharepointnotifications"),
];

/// Is this one of the internal folders a distinguished name reaches?
pub fn is_distinguished_special(f: &Folder) -> bool {
    f.special.as_deref().is_some_and(|s| DISTINGUISHED_SPECIAL.iter().any(|(_, k)| *k == s))
}

/// The distinguished folders a fresh mailbox does not have and Exchange creates when asked (`GetOrCreateDefaultFolder`, see
/// `Store::default_folder_on_demand`). Only the mailbox owner creates them (a delegate's session finds an existing folder only).
// AdminAuditLogs (EWS.settings.ini UseGetOrCreateDefaultFolderInsteadOfGetDefaultFolderId Enabled=true), so the CanCreate types
// RecoverableItemsDiscoveryHolds (46, `CanCreate | AlwaysDeferInitialization`) and DocumentCentricConversations (83,
// `CreateIfMissing | AlwaysDeferInitialization`) are made on request. `adminauditlogs` goes to GetAdminAuditLogsFolderId (access
// denied without a system logon, `resolve_folder`); `audits` is no DistinguishedFolderIdName.
async fn on_demand_folder(tctx: &Ctx, caller: &Ctx, name: &str) -> R<Option<Folder>> {
    if !matches!(
        name,
        "conversationhistory" | "scheduled" | "clutter" | "voicemail" | "allitems" | "unifiedinbox" | "recoverableitemsdiscoveryholds" | "documentcentricconversations"
    ) {
        return Ok(None);
    }
    if tctx.acct.id == caller.caller.id {
        return Ok(Some(tctx.store().default_folder_on_demand(tctx.aid(), name).await.map_err(|_| EwsError::new("ErrorFolderNotFound"))?.ok_or_else(|| EwsError::new("ErrorFolderNotFound"))?));
    }
    // Not the owner: only what exists (the role folder when it is visible).
    if name == "conversationhistory" {
        return Ok(tctx.store().folder_by_role(tctx.aid(), FolderRole::ConversationHistory).await.ok().filter(|f| !f.hidden));
    }
    Err(EwsError::new("ErrorFolderNotFound"))
}

/// The name of the To-Do search folder (`DefaultFolderType.ToDoSearch`, the one Outlook creates too).
pub const TODO_SEARCH_NAME: &str = "To-Do Search";

/// Is this the To-Do search folder?
pub fn is_todo_search(f: &Folder) -> bool {
    f.is_search() && f.display_name.eq_ignore_ascii_case(TODO_SEARCH_NAME)
}

/// The `todosearch` distinguished folder (`MailboxSession.GetDefaultFolderId(ToDoSearch)`): a search folder in Finder that
/// Exchange creates when it is first needed (a fresh mailbox has none; OWA's boot data asks for it). A folder Outlook created
/// under the same name is the one found. It holds no criteria until a client sets them, so it lists nothing.
pub async fn todo_search_folder(ctx: &Ctx) -> R<Folder> {
    let store = ctx.store();
    let all = store.folders_all(ctx.aid()).await.map_err(|_| EwsError::new("ErrorFolderNotFound"))?;
    if let Some(f) = all.iter().find(|f| is_todo_search(f)) {
        return Ok(f.clone());
    }
    let finder = all.iter().find(|f| f.special.as_deref() == Some("finder")).ok_or_else(|| EwsError::new("ErrorFolderNotFound"))?;
    store.create_search_folder(ctx.aid(), finder.id, TODO_SEARCH_NAME).await.map_err(|_| EwsError::new("ErrorFolderNotFound"))
}

/// `t:Flag` of an item (`FlagType`): `FlagStatus` and the dates the flag holds (`StartDate`, `DueDate`, `CompleteDate`).
async fn write_flag(ctx: &Ctx, o: &mut Out, item: &Item) {
    let info = ctx.store().follow_up_info(ctx.aid(), item).await;
    o.start("t:Flag", &[]);
    write_flag_members(ctx, o, &info);
    o.end("t:Flag");
}

fn write_flag_members(ctx: &Ctx, o: &mut Out, info: &ex_store::followup::FollowUpInfo) {
    use ex_store::followup::{COMPLETE, FLAGGED};
    o.el("t:FlagStatus", match info.status { FLAGGED => "Flagged", COMPLETE => "Complete", _ => "NotFlagged" });
    if info.status == FLAGGED {
        if let Some(t) = info.start {
            o.el("t:StartDate", &ctx.tz.xsd(t));
        }
        if let Some(t) = info.due {
            o.el("t:DueDate", &ctx.tz.xsd(t));
        }
    }
    if info.status == COMPLETE
        && let Some(t) = info.complete_date.or(info.complete_time)
    {
        o.el("t:CompleteDate", &ctx.tz.xsd(t));
    }
}

/// Does an item match the To-Do search criteria (`ToDoSearchValidation.GetToDoSearchCriteria`)? The criteria are an OR of: a task
/// (`IPM.Task` or `IPM.Task.*`, unless delegated and not accepted); a follow-up icon set (`FollowupIcon` != 0); the
/// `ToDoItemFlags` "is to-do item" bit; a completed flag (`PR_FLAG_STATUS` 1 without icon) or a completed task (`TaskStatus` 2).
/// Setting a follow-up flag sets the icon and the to-do bit, exmail stores it as `Flags::FLAGGED`, so a
/// flagged item matches. exmail keeps no delegation state, so no task is excluded as delegated.
pub fn is_todo_item(it: &Item) -> bool {
    let class = it.item_class.to_ascii_lowercase();
    class == "ipm.task" || class.starts_with("ipm.task.") || it.flags.contains(Flags::FLAGGED) || it.flags.contains(Flags::FLAG_COMPLETE)
}

/// The items of the To-Do search folder: every item below the mailbox root that matches `is_todo_item`, from folders other than
/// the excluded ones. `SearchFolderValidation.ExcludeFromRemindersSearchFolder` is a data blob in the decompiled text; read from the
/// `Microsoft.Exchange.Data.Storage.dll` of the install (the field is named by the SHA-256 of its 36 bytes), it holds nine
/// `DefaultFolderType` values: Conflicts, LocalFailures, ServerFailures, SyncIssues, DeletedItems, JunkEmail, Outbox, Drafts and
/// DocumentSyncIssues. The criteria carry `ParentItemId != folder` for each. exmail's Sync Issues folders are `special` folders
/// and skipped with them. The scope is deep (`DeepTraversal`) and the criteria ignore hidden and special folders.
pub async fn todo_search_items(ctx: &Ctx) -> R<Vec<Item>> {
    let store = ctx.store();
    let all = store.folders_all(ctx.aid()).await.map_err(|_| EwsError::new("ErrorInternalServerError"))?;
    let mut out = Vec::new();
    for f in all.iter().filter(|f| !f.hidden && f.special.is_none() && f.role.0 != Some(FolderRole::Root)) {
        if matches!(f.role.0, Some(FolderRole::DeletedItems | FolderRole::JunkEmail | FolderRole::Drafts | FolderRole::Outbox)) {
            continue;
        }
        let items = store.items(ctx.aid(), f.id).await.map_err(|_| EwsError::new("ErrorInternalServerError"))?;
        out.extend(items.into_iter().filter(is_todo_item));
    }
    Ok(out)
}

/// Resolves a `FolderId` / `DistinguishedFolderId` element to a folder, in the mailbox it names (the
/// `Mailbox` element of a distinguished id, or the mailbox an id encodes). The caller needs the `need` rights
/// on the folder (`access::need`), else `ErrorAccessDenied`. Returns the context at that mailbox.
pub async fn resolve_folder(ctx: &Ctx, n: &Node, need: u32) -> R<(Ctx, Folder)> {
    let (tctx, folder) = match n.name.as_str() {
        "DistinguishedFolderId" => {
            let name0 = n.attr("Id").unwrap_or_default();
            if name0 == "publicfoldersroot" {
                // The IPM_SUBTREE of the public folder session
                // (IdConverter.GetPublicFolderSession); without a public folder mailbox no replica is available.
                let id = ctx.store().public_account_id().await.ok().flatten().ok_or_else(|| EwsError::new("ErrorNoPublicFolderReplicaAvailable"))?;
                let pctx = ctx.at_public(ctx.store().account(id).await.map_err(|_| EwsError::new("ErrorNoPublicFolderReplicaAvailable"))?);
                let f = pctx.store().public_root().await.map_err(|_| EwsError::new("ErrorFolderNotFound"))?;
                access::require(&pctx, &f, need).await?;
                return Ok((pctx, f));
            }
            let tctx = match n.t("Mailbox").and_then(|m| m.t_text("EmailAddress")).map(str::trim).filter(|a| !a.is_empty()) {
                Some(a) => access::mailbox_by_address(ctx, a).await?,
                None => ctx.clone(),
            };
            let name = n.attr("Id").unwrap_or_default();
            // The archive names go to the archive mailbox of the
            // user, the owner's session only; without an ArchiveGuid the folder is not found.
            if is_archive_name(name) {
                let owner = crate::access::owner_session(ctx).await?;
                let base_id = if tctx.caller_is_archive() { owner.acct.id } else { tctx.acct.id };
                if base_id != owner.acct.id {
                    return Err(EwsError::new("ErrorAccessDenied"));
                }
                let link = tctx.store().archive_of(owner.acct.id).await.ok().flatten().ok_or_else(|| EwsError::new("ErrorFolderNotFound"))?;
                let acct = tctx.store().account(link.archive_id).await.map_err(|_| EwsError::new("ErrorFolderNotFound"))?;
                let actx = owner.at_archive(acct);
                let f = archive_folder(&actx, name).await.ok_or_else(|| EwsError::new("ErrorFolderNotFound"))?;
                access::require(&actx, &f, need).await?;
                return Ok((actx, f));
            }
            // The `recoverableitems*` distinguished folders are the Recoverable Items tree (the dumpster).
            let f = if let Some(which) = dumpster_of_name(name) {
                tctx.store().dumpster_folder(tctx.aid(), which).await.map_err(|_| EwsError::new("ErrorFolderNotFound"))?
            } else if name == "todosearch" {
                todo_search_folder(&tctx).await?
            } else if name == "adminauditlogs" {
                // Lab: the Admin Audit Logs folder only opens for a system logon.
                return Err(EwsError::msg("ErrorAccessDenied", "Access is denied. Check credentials and try again., The AdmingAuditLogs folder can't be accessed from a non-system logon."));
            } else if let Some(f) = Box::pin(on_demand_folder(&tctx, ctx, name)).await? {
                f
            } else if let Some((_, key)) = DISTINGUISHED_SPECIAL.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
                tctx.store().special_folder(tctx.aid(), key).await.map_err(|_| EwsError::new("ErrorFolderNotFound"))?
            } else if let Some(key) = ex_store::PEOPLE_DISTINGUISHED.iter().find(|k| k.eq_ignore_ascii_case(name)) {
                // The people folders (Recipient Cache, RelevantContacts, ...) every Exchange mailbox has.
                tctx.store().special_folder(tctx.aid(), key).await.map_err(|_| EwsError::new("ErrorFolderNotFound"))?
            } else {
                let role = FolderRole::parse(name).ok_or_else(|| EwsError::new("ErrorFolderNotFound"))?;
                tctx.store().folder_by_role(tctx.aid(), role).await.ok().filter(|f| !f.hidden).ok_or_else(|| EwsError::new("ErrorFolderNotFound"))?
            };
            (tctx, f)
        }
        "FolderId" => {
            // A search folder (the To-Do search, AllItems, Document Centric Conversations, ...) opens by the id GetFolder gave.
            let d = ids::decode_folder(n.attr("Id").unwrap_or_default())?;
            let tctx = access::mailbox_by_guid(ctx, &d.guid).await?;
            let f = tctx.store().folder(tctx.aid(), d.id).await.ok().filter(|f| !f.hidden || f.listed_by_ews() || is_dumpster(f) || is_discovery_holds(f) || is_people_folder(f) || is_distinguished_special(f) || f.is_search()).ok_or_else(|| EwsError::new("ErrorFolderNotFound"))?;
            (tctx, f)
        }
        _ => return Err(EwsError::msg("ErrorInvalidFolderId", "The folder id is invalid.")),
    };
    access::require(&tctx, &folder, need).await?;
    Ok((tctx, folder))
}

/// Resolves an item id in the mailbox it names; the caller needs `need` rights on the item's folder.
/// Returns the context at that mailbox and the folder the item is in.
pub async fn resolve_item(ctx: &Ctx, n: &Node, need: u32) -> R<(Ctx, Item, Folder)> {
    resolve_item_id(ctx, n.attr("Id").unwrap_or_default(), n.attr("ChangeKey"), need).await
}

pub async fn resolve_item_id(ctx: &Ctx, id: &str, change_key: Option<&str>, need: u32) -> R<(Ctx, Item, Folder)> {
    let d = ids::decode_item(id)?;
    let tctx = access::mailbox_by_guid(ctx, &d.guid).await?;
    if let Some(ck) = change_key {
        ids::parse_change_key(ck, &tctx.ids.guid)?;
    }
    let item = tctx.store().item(tctx.aid(), d.id).await.map_err(|_| EwsError::new("ErrorItemNotFound"))?;
    // A move creates a new message with a new entry id; the id from before the move no longer finds an item.
    if d.stamp != 0 && d.stamp != ids::stamp_of(item.created_modseq) {
        return Err(EwsError::new("ErrorItemNotFound"));
    }
    let folder = tctx.store().folder(tctx.aid(), item.folder_id).await.map_err(|_| EwsError::new("ErrorItemNotFound"))?;
    access::require(&tctx, &folder, need).await?;
    Ok((tctx, item, folder))
}

// ------------------------------------------------------------------ folders

pub fn folder_element(class: &str) -> &'static str {
    match class {
        c if c.starts_with("IPF.Appointment") => "CalendarFolder",
        c if c.starts_with("IPF.Contact") => "ContactsFolder",
        c if c.starts_with("IPF.Task") => "TasksFolder",
        _ => "Folder",
    }
}

pub fn write_id(ctx: &Ctx, o: &mut Out, name: &str, kind: Kind, id: i64, modseq: Option<i64>) {
    let idstr = ids::encode(&ctx.ids, kind, id, &[]);
    match modseq {
        Some(m) => o.empty(name, &[("Id", &idstr), ("ChangeKey", &ids::change_key(&ctx.ids.guid, kind, m))]),
        None => o.empty(name, &[("Id", &idstr)]),
    }
}

/// Lab: the ParentFolderId of folders and items always carries the same four-byte ChangeKey (`AQAAAA==`).
pub fn write_parent_id(ctx: &Ctx, o: &mut Out, id: i64) {
    o.empty("t:ParentFolderId", &[("Id", &ids::encode(&ctx.ids, Kind::Folder, id, &[])), ("ChangeKey", "AQAAAA==")]);
}

pub fn write_folder_id(ctx: &Ctx, o: &mut Out, name: &str, f: &Folder) {
    write_id(ctx, o, name, Kind::Folder, f.id, Some(f.modseq));
}

pub fn write_item_id(ctx: &Ctx, o: &mut Out, name: &str, i: &Item) {
    match crate::props::occurrence_start(i) {
        Some(t) => write_occurrence_id(ctx, o, name, i, t),
        None => {
            let idstr = ids::item_id(&ctx.ids, i);
            o.empty(name, &[("Id", &idstr), ("ChangeKey", &ids::item_change_key(&ctx.ids.guid, i))]);
        }
    }
}

/// Id of one occurrence of the series item `i` (it carries the occurrence's original start).
fn write_occurrence_id(ctx: &Ctx, o: &mut Out, name: &str, i: &Item, original: i64) {
    let id = ids::encode_occurrence(&ctx.ids, i.id, ids::stamp_of(i.created_modseq), original);
    o.empty(name, &[("Id", &id), ("ChangeKey", &ids::item_change_key(&ctx.ids.guid, i))]);
}

/// `FirstOccurrence`, `LastOccurrence`, `ModifiedOccurrences` and `DeletedOccurrences` of a recurring
/// master.
fn write_series_occurrences(ctx: &Ctx, o: &mut Out, item: &Item, shape: &Shape, c: &ex_pim::CalendarItem) {
    let Some(start) = c.start else { return };
    let far = start + chrono::Duration::days(366 * 100);
    let from = start - chrono::Duration::days(1);
    let occ = |o: &mut Out, tag: &str, x: &ex_cal::Occurrence| {
        o.start(tag, &[]);
        write_occurrence_id(ctx, o, "t:ItemId", item, x.original_start.timestamp());
        o.el("t:Start", &ctx.tz.xsd(x.start));
        o.el("t:End", &ctx.tz.xsd(x.end));
        o.el("t:OriginalStart", &ctx.tz.xsd(x.original_start));
        o.end(tag);
    };
    if shape.has("calendar:firstoccurrence", true)
        && let Some(x) = ex_cal::expand_limited(c, from, far, 1).first()
    {
        occ(o, "t:FirstOccurrence", x);
    }
    if shape.has("calendar:lastoccurrence", true) && !matches!(c.recurrence.as_ref().map(|r| &r.range), Some(ex_pim::RecurrenceRange::NoEnd) | None) {
        let all = ex_cal::expand_limited(c, from, far, 10_000);
        if let Some(x) = all.last() {
            occ(o, "t:LastOccurrence", x);
        }
    }
    if shape.has("calendar:modifiedoccurrences", true) && !c.exceptions.is_empty() {
        o.start("t:ModifiedOccurrences", &[]);
        let all = ex_cal::expand_limited(c, from, far, 10_000);
        for x in all.iter().filter(|x| x.exception.is_some()) {
            occ(o, "t:Occurrence", x);
        }
        o.end("t:ModifiedOccurrences");
    }
    if shape.has("calendar:deletedoccurrences", true) && !c.deleted_occurrences.is_empty() {
        o.start("t:DeletedOccurrences", &[]);
        for d in &c.deleted_occurrences {
            o.start("t:DeletedOccurrence", &[]);
            o.el("t:Start", &ctx.tz.xsd(*d));
            o.end("t:DeletedOccurrence");
        }
        o.end("t:DeletedOccurrences");
    }
}

/// `t:EffectiveRights` (Exchange `EffectiveRightsProperty`); `rights` are folder-right bits.
pub fn effective_rights(o: &mut Out, rights: u32, view_private: bool) {
    let e = access::effective(rights);
    o.start("t:EffectiveRights", &[]);
    o.bool_el("t:CreateAssociated", e.create_associated);
    o.bool_el("t:CreateContents", e.create_contents);
    o.bool_el("t:CreateHierarchy", e.create_hierarchy);
    o.bool_el("t:Delete", e.delete);
    o.bool_el("t:Modify", e.modify);
    o.bool_el("t:Read", e.read);
    o.bool_el("t:ViewPrivateItems", view_private);
    o.end("t:EffectiveRights");
}

/// The mailbox's folders as clients see them (hidden ones left out).
/// For another user's mailbox only the folders the caller may see (Visible right; Exchange filters the
/// hierarchy table by `FolderViewHierarchy` access).
pub async fn visible_folders(ctx: &Ctx) -> R<Vec<Folder>> {
    // Recoverable Items is a child of the mailbox root like the other system folders (lab: FindFolder of `root`).
    let all: Vec<Folder> = ctx.store().folders_all(ctx.aid()).await?.into_iter().filter(|f| f.listed_by_ews() || is_dumpster(f)).collect();
    if access::full_access(ctx).await? {
        return Ok(all);
    }
    let snap = ctx.snapshot().await?;
    Ok(all.into_iter().filter(|f| snap.folder_access(Some(ctx.caller.id), ctx.acct.id, f.id, f.role()).has(access::need::VISIBLE)).collect())
}

/// (total, unread) item counts.
pub async fn counts(ctx: &Ctx, folder_id: i64) -> R<(i64, i64)> {
    let c = ctx.store().folder_counts(ctx.aid(), folder_id).await?;
    Ok((c.total, c.unread))
}

pub async fn write_folder(ctx: &Ctx, o: &mut Out, f: &Folder, all: &[Folder], shape: &Shape) -> R<()> {
    // Lab: the Spooler Queue folder is a SearchFolder in the hierarchy.
    let el = format!("t:{}", if f.special.as_deref() == Some("spoolerqueue") || (f.is_search() && f.display_name == "Voice Mail") { "SearchFolder" } else { folder_element(&f.folder_class) });
    o.start(&el, &[]);
    write_folder_id(ctx, o, "t:FolderId", f);
    // Live capture (Exchange 15.2.2562.57): the Default folder shape is FolderId, DisplayName, TotalCount,
    // ChildFolderCount and UnreadCount only; ParentFolderId, FolderClass and EffectiveRights need AllProperties.
    // The two root folders have no class (and `root` has an empty name) on the live server; `root` has no parent either.
    let is_root = f.role() == Some(FolderRole::Root);
    // Lab: the root folder is its own parent (AllProperties / folder:ParentFolderId).
    if shape.has("folder:parentfolderid", false)
        && let Some(p) = if is_root { Some(f.id) } else { f.parent_id }
    {
        write_parent_id(ctx, o, p);
    }
    let classless = is_root || f.role() == Some(FolderRole::MsgFolderRoot);
    if shape.has("folder:folderclass", false) && !classless && !f.folder_class.is_empty() {
        o.el("t:FolderClass", &f.folder_class);
    }
    if shape.has("folder:displayname", true) {
        o.el("t:DisplayName", if is_root { "" } else { &f.display_name });
    }
    let want_total = shape.has("folder:totalcount", true);
    // Calendar and contacts folders carry no UnreadCount; tasks folders do.
    let want_unread = !matches!(folder_element(&f.folder_class), "CalendarFolder" | "ContactsFolder") && shape.has("folder:unreadcount", true);
    let (total, unread) = if want_total || want_unread { counts(ctx, f.id).await? } else { (0, 0) };
    if want_total {
        o.el("t:TotalCount", &total.to_string());
    }
    // Lab: a SearchFolder element (the search folders of the hierarchy) has no ChildFolderCount.
    if shape.has("folder:childfoldercount", true) && el != "t:SearchFolder" {
        let n = all.iter().filter(|x| x.parent_id == Some(f.id)).count();
        o.el("t:ChildFolderCount", &n.to_string());
    }
    if shape.has("folder:effectiverights", false) {
        effective_rights(o, access::folder_rights(ctx, f).await?, access::view_private_items(ctx).await?);
    }
    if shape.explicit("folder:distinguishedfolderid")
        && let Some(r) = f.role()
    {
        o.el("t:DistinguishedFolderId", r.as_str());
    }
    // Lab: AllProperties lists the PermissionSet only for calendar and contacts folders; asked for by name it is always there.
    let perm_in_all = matches!(folder_element(&f.folder_class), "CalendarFolder" | "ContactsFolder");
    if shape.explicit("folder:permissionset") || (perm_in_all && shape.has("folder:permissionset", false)) {
        write_permission_set(ctx, o, f).await?;
    }
    if shape.has("folder:policytag", false) {
        crate::ops::retention_tag::write_folder(ctx.store(), ctx.aid(), f.id, o).await?;
    }
    if shape.has("folder:archivetag", false) {
        crate::ops::retention_tag::write_folder_archive(ctx.store(), ctx.aid(), f.id, o).await?;
    }
    if want_unread {
        o.el("t:UnreadCount", &unread.to_string());
    }
    // Extended properties of the folder (OWA's `Folder` shape): PidTagMessageSizeExtended, PidTagAttributeHidden,
    // PidTagRetentionFlags (the lab answers 128 for the default mail folders).
    let mut overlay: Option<crate::extprops::Overlay> = None;
    for e in &shape.ext {
        let uri = e.uri.as_ref().map_err(|err| err.clone())?;
        let v = match uri.tag_id() {
            Some(0x0E08) => ctx.store().folder_counts(ctx.aid(), f.id).await.map(|c| c.size).unwrap_or(0).to_string(),
            Some(0x10F4) => f.hidden.to_string(),
            Some(0x301D) if !is_root => (0x80 | ctx.store().folder_retention(ctx.aid(), f.id).await.ok().and_then(|r| r.flags).unwrap_or(0)).to_string(),
            _ => {
                if overlay.is_none() {
                    overlay = Some(crate::extprops::Overlay::of_folder(ctx, f.id).await);
                }
                if let Some(v) = overlay.as_ref().expect("loaded").value(ctx, uri).await {
                    crate::extprops::write_property(o, uri, &v, &ctx.tz);
                }
                continue;
            }
        };
        crate::extprops::write_text(o, uri, &v);
    }
    o.end(&el);
    Ok(())
}

/// A calendar folder has `CalendarPermissions`, any other folder
/// `Permissions`.
async fn write_permission_set(ctx: &Ctx, o: &mut Out, f: &Folder) -> R<()> {
    use ex_store::Trustee;
    use ex_store::folder_rights as fr;
    let calendar = folder_element(&f.folder_class) == "CalendarFolder";
    let acl = ctx.store().folder_acl(f.id).await?;
    let snap = ctx.snapshot().await?;
    let rights_of = |t: Trustee| acl.iter().find(|a| a.trustee == t).map(|a| a.rights);
    let default = rights_of(Trustee::Default).unwrap_or(if calendar { fr::FREE_BUSY_SIMPLE } else { 0 });
    let mut entries: Vec<(Trustee, u32)> = vec![(Trustee::Default, default), (Trustee::Anonymous, rights_of(Trustee::Anonymous).unwrap_or(0))];
    entries.extend(acl.iter().filter(|a| !matches!(a.trustee, Trustee::Default | Trustee::Anonymous)).map(|a| (a.trustee, a.rights)));
    let (set, item) = if calendar { ("t:CalendarPermissions", "t:CalendarPermission") } else { ("t:Permissions", "t:Permission") };
    o.start("t:PermissionSet", &[]);
    o.start(set, &[]);
    for (trustee, r) in entries {
        o.start(item, &[]);
        o.start("t:UserId", &[]);
        match trustee {
            Trustee::Default => o.el("t:DistinguishedUser", "Default"),
            Trustee::Anonymous => o.el("t:DistinguishedUser", "Anonymous"),
            Trustee::Account(id) => {
                if let Some(a) = snap.account(id) {
                    o.el("t:PrimarySmtpAddress", &a.address);
                    o.el("t:DisplayName", &a.display_name);
                }
            }
            Trustee::Group(id) => {
                if let Some(g) = snap.group(id) {
                    o.el("t:PrimarySmtpAddress", g.address.as_deref().unwrap_or(&g.name));
                    o.el("t:DisplayName", &g.display_name);
                }
            }
            // a folder ACL never holds a contact (it owns groups only)
            Trustee::Contact(_) => {}
        }
        o.end("t:UserId");
        let has = |b: u32| r & b != 0;
        o.bool_el("t:CanCreateItems", has(fr::CREATE));
        o.bool_el("t:CanCreateSubFolders", has(fr::CREATE_SUBFOLDER));
        o.bool_el("t:IsFolderOwner", has(fr::OWNER));
        o.bool_el("t:IsFolderVisible", has(fr::VISIBLE));
        o.bool_el("t:IsFolderContact", has(fr::CONTACT));
        o.el("t:EditItems", if has(fr::EDIT_ANY) { "All" } else if has(fr::EDIT_OWNED) { "Owned" } else { "None" });
        o.el("t:DeleteItems", if has(fr::DELETE_ANY) { "All" } else if has(fr::DELETE_OWNED) { "Owned" } else { "None" });
        o.el(
            "t:ReadItems",
            match () {
                _ if has(fr::READ_ANY) => "FullDetails",
                _ if calendar && has(fr::FREE_BUSY_DETAILED) => "TimeAndSubjectAndLocation",
                _ if calendar && has(fr::FREE_BUSY_SIMPLE) => "TimeOnly",
                _ => "None",
            },
        );
        let level = match fr::role_name(r) {
            Some("owner") => "Owner",
            Some("publishingeditor") => "PublishingEditor",
            Some("editor") => "Editor",
            Some("publishingauthor") => "PublishingAuthor",
            Some("author") => "Author",
            Some("noneditingauthor") => "NoneditingAuthor",
            Some("reviewer") => "Reviewer",
            Some("contributor") => "Contributor",
            Some("none") => "None",
            Some("availabilityonly") if calendar => "FreeBusyTimeOnly",
            Some("limiteddetails") if calendar => "FreeBusyTimeAndSubjectAndLocation",
            _ if r == 0 => "None",
            _ => "Custom",
        };
        o.el(if calendar { "t:CalendarPermissionLevel" } else { "t:PermissionLevel" }, level);
        o.end(item);
    }
    o.end(set);
    o.end("t:PermissionSet");
    Ok(())
}

// ------------------------------------------------------------------ items

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    Message,
    Calendar,
    Contact,
    Task,
    Other,
}

pub fn kind_of(class: &str) -> ItemKind {
    let c = class.to_ascii_lowercase();
    if c.starts_with("ipm.appointment") {
        ItemKind::Calendar
    } else if c.starts_with("ipm.contact") {
        ItemKind::Contact
    } else if c.starts_with("ipm.task") {
        ItemKind::Task
    } else if c.starts_with("ipm.note") || c.starts_with("ipm.schedule.meeting") || c.starts_with("report.") || c.is_empty() {
        ItemKind::Message
    } else {
        ItemKind::Other
    }
}

pub fn iso(d: chrono::DateTime<chrono::Utc>) -> String {
    props::fmt_dt(d)
}

fn mbox_type(ctx: &Ctx, email: &str) -> &'static str {
    match email.rsplit_once('@') {
        Some((_, d)) if ctx.state.accepted_domains().is_internal(d) => "Mailbox",
        _ => "OneOff",
    }
}

/// The sender and the "from" of a message a client of this mailbox wrote and sent (the copy in Sent Items) keep the
/// directory entry of the sender, so EWS reports them with `RoutingType` EX and the legacy DN (upper case, as the address book
/// formats an EX address) as `EmailAddress`; messages that arrived by SMTP carry the SMTP address. Lab: Sent Items rows of OWA.
async fn write_sender(ctx: &Ctx, o: &mut Out, p: &Person, ex: bool, one_off: bool) {
    if one_off {
        // Lab: a FindItem row of a delivered message names its sender by the SMTP address of the message (a one-off entry);
        // only a single-item read resolves it to the mailbox.
        o.start("t:Mailbox", &[]);
        o.el("t:Name", if p.name.is_empty() { &p.email } else { &p.name });
        o.el("t:EmailAddress", &p.email);
        o.el("t:RoutingType", "SMTP");
        o.el("t:MailboxType", "OneOff");
        o.end("t:Mailbox");
    } else if ex && let Ok(Some(a)) = ctx.store().account_by_address(&p.email).await {
        o.start("t:Mailbox", &[]);
        o.el("t:Name", if p.name.is_empty() { &p.email } else { &p.name });
        o.el("t:EmailAddress", &ex_core::ids::legacy_dn(&a.primary_address).to_ascii_uppercase());
        o.el("t:RoutingType", "EX");
        o.el("t:MailboxType", mbox_type(ctx, &p.email));
        o.end("t:Mailbox");
    } else {
        write_mailbox(ctx, o, p);
    }
}

pub fn write_mailbox(ctx: &Ctx, o: &mut Out, p: &Person) {
    o.start("t:Mailbox", &[]);
    o.el("t:Name", if p.name.is_empty() { &p.email } else { &p.name });
    o.el("t:EmailAddress", &p.email);
    o.el("t:RoutingType", "SMTP");
    o.el("t:MailboxType", mbox_type(ctx, &p.email));
    o.end("t:Mailbox");
}

/// A recipient or sender written as a bare address of one of this server's mailboxes shows the mailbox's display name
/// (Exchange resolves the address against the directory when the message is delivered, so the recipient table, `DisplayTo`
/// and the `Mailbox` elements carry the name; lab: `To: reatest1@contoso.com` reads `DisplayTo` = "REA Test reatest1").
pub(crate) async fn resolve_local_names(ctx: &Ctx, doc: &mut MimeDoc) {
    let mut cache: std::collections::HashMap<String, Option<String>> = std::collections::HashMap::new();
    let all = doc.to.iter_mut().chain(doc.cc.iter_mut()).chain(doc.bcc.iter_mut()).chain(doc.reply_to.iter_mut()).chain(doc.from.iter_mut()).chain(doc.sender.iter_mut());
    for p in all {
        if !p.name.is_empty() || mbox_type(ctx, &p.email) != "Mailbox" {
            continue;
        }
        let key = p.email.to_ascii_lowercase();
        if !cache.contains_key(&key) {
            let n = ctx.store().account_by_address(&p.email).await.ok().flatten().map(|a| a.display_name).filter(|n| !n.is_empty());
            cache.insert(key.clone(), n);
        }
        if let Some(Some(n)) = cache.get(&key) {
            p.name = n.clone();
        }
    }
}

fn write_recipients(ctx: &Ctx, o: &mut Out, name: &str, list: &[Person]) {
    if list.is_empty() {
        return;
    }
    o.start(name, &[]);
    for p in list {
        write_mailbox(ctx, o, p);
    }
    o.end(name);
}

pub(crate) fn display_names(list: &[Person]) -> String {
    list.iter().map(|p| if p.name.is_empty() { p.email.as_str() } else { p.name.as_str() }).collect::<Vec<_>>().join("; ")
}

/// `item:Size` / PidTagMessageSize: the store's one size per item (`ex_store::msgsize`).
async fn stored_size(ctx: &Ctx, item: &Item) -> i64 {
    ctx.store().message_size(ctx.aid(), item.id).await.unwrap_or(item.size)
}

/// `Attachment.Size` (PidTagAttachSize) of an attachment Exchange stores in the item's MIME: the store's native MIME
/// parser promotes the size of the generated MIME part and the attachment's string properties, not the decoded content
/// length (lab: a 5 byte `note.txt` answers 163). The lab's values are reproduced by the model below: three UTF-16
/// copies of the file name (6 per character), the ANSI content type twice, the extension (at most five characters, as
/// Exchange truncates it), the data, and the parameter escaping of characters MIME quotes.
pub(crate) fn attachment_size(name: &str, content_type: &str, data_len: usize) -> usize {
    let chars = name.chars().count();
    let mut size = 82 + data_len + 6 * chars + 2 * content_type.chars().count();
    if let Some(i) = name.rfind('.')
        && i + 1 < chars
    {
        size += 2 * name[i + 1..].chars().count().min(5) + 2;
    }
    for c in name.chars() {
        size += match c {
            '+' | ';' | ',' | '=' => 4,
            ' ' | ':' | '"' => 2,
            _ => 0,
        };
    }
    size
}

/// `t:Attachments` of a calendar item, contact or task (their attachments live in the props).
fn write_pim_attachments(ctx: &Ctx, o: &mut Out, item: &Item, atts: &[(Att, bool)]) {
    o.start("t:Attachments", &[]);
    for (i, (a, photo)) in atts.iter().enumerate() {
        o.start("t:FileAttachment", &[]);
        o.empty("t:AttachmentId", &[("Id", &attachment_id(ctx, item, i))]);
        o.el("t:Name", &a.name);
        o.el("t:ContentType", &a.content_type);
        if let Some(c) = &a.content_id {
            o.el("t:ContentId", c);
        }
        o.el("t:Size", &attachment_size(&a.name, &a.content_type, a.data.len()).to_string());
        o.bool_el("t:IsInline", a.inline);
        o.bool_el("t:IsContactPhoto", *photo);
        o.end("t:FileAttachment");
    }
    o.end("t:Attachments");
}

pub fn attachment_id(ctx: &Ctx, item: &Item, index: usize) -> String {
    ids::encode_stamped(&ctx.ids, Kind::Item, item.id, ids::stamp_of(item.created_modseq), &[(index as u32).to_le_bytes().to_vec()])
}

/// The body of a message whose only body is PidTagRtfCompressed (0x1009) in the overlay: what Outlook saves over MAPI for
/// an RTF message (the Sync Issues logs), whose MIME then has an empty text part. Fills `doc` with the RTF's body, HTML
/// or the text it encapsulates; answers whether it did (the native body is then RTF).
pub(crate) async fn rtf_body_into(ctx: &Ctx, item: &Item, doc: &mut MimeDoc) -> bool {
    if doc.html.is_some() || doc.text.as_deref().is_some_and(|t| !t.trim().is_empty()) {
        return false;
    }
    let Ok(overlay) = ctx.store().item_overlay(ctx.aid(), item.id).await else { return false };
    let Some(blob) = overlay.iter().find(|b| b.tag == 0x1009_0102) else { return false };
    use ex_rules::props::{PropValue, Style};
    let Ok(PropValue::Binary(compressed)) = PropValue::read(&mut ex_rules::wire::Reader::new(&blob.value), ex_rules::props::PropTag(blob.tag).ptype(), Style::Nspi) else {
        return false;
    };
    let Some(rtf) = ex_smtp::template_body::rtf_decompress(&compressed) else { return false };
    match ex_smtp::template_body::rtf_body(&rtf) {
        (true, html) => {
            doc.text = Some(ex_smtp::template_body::rtf_text(&rtf).unwrap_or_else(|| crate::htmltext::html_to_text(&html)));
            doc.text_converted = true;
            doc.html = Some(html);
        }
        (false, text) => doc.text = Some(text.replace("\r\n", "\n").replace('\n', "\r\n")),
    }
    true
}

fn body_of(doc: &MimeDoc, pref: BodyPref) -> (&'static str, String) {
    match (pref, &doc.html, &doc.text) {
        (BodyPref::Html, Some(h), _) | (BodyPref::Best, Some(h), _) => ("HTML", h.clone()),
        (BodyPref::Html, None, t) => ("HTML", mime::text_to_html(t.as_deref().unwrap_or_default())),
        (BodyPref::Best, None, t) => ("Text", t.clone().unwrap_or_default()),
        (BodyPref::Text, _, Some(t)) => ("Text", t.clone()),
        (BodyPref::Text, Some(h), None) => ("Text", mime::html_to_text(h)),
        (BodyPref::Text, None, None) => ("Text", String::new()),
    }
}

fn write_body(o: &mut Out, doc: &MimeDoc, pref: BodyPref) {
    let (kind, content) = body_of(doc, pref);
    o.el_attrs("t:Body", &[("BodyType", kind), ("IsTruncated", "false")], &content);
}

/// `ConversationIndex` of an item: the index the store stamped at delivery (`PidTagConversationIndex`). For a message
/// that carries a `Thread-Index` that is that header's bytes; otherwise the 22 bytes Exchange creates for a new
/// conversation (one byte 1, five bytes of the FILETIME of the first message, the 16-byte conversation GUID). A row
/// written before the column existed falls back to those 22 bytes.
pub(crate) fn conversation_index(item: &Item) -> Vec<u8> {
    if let Some(index) = &item.conv_index {
        return index.clone();
    }
    let ft = ((item.received_at.timestamp() + 11_644_473_600) as u64) * 10_000_000;
    let mut b = vec![1u8];
    b.extend_from_slice(&(ft >> 24).to_be_bytes()[3..]);
    b.extend_from_slice(&conversation_id(item));
    b
}

/// The conversation of an item: the id the store stamped at delivery (`PidTagConversationId`); for a row written
/// before the column existed, the conversation of its subject (`ex_store::conversation`).
pub(crate) fn conversation_id(item: &Item) -> [u8; 16] {
    item.conv_id
        .as_deref()
        .and_then(|b| <[u8; 16]>::try_from(b).ok())
        .unwrap_or_else(|| ex_store::conversation::id(&item.subject))
}

/// `WebClientReadFormQueryString`: the OWA read-form query of an item (the id is URL-encoded).
fn web_client_query(ctx: &Ctx, item: &Item, kind: ItemKind) -> String {
    let id = ids::item_id(&ctx.ids, item);
    let enc: String = id.chars().map(|c| match c {
        'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => c.to_string(),
        c => format!("%{:02X}", c as u32),
    }).collect();
    match kind {
        ItemKind::Calendar => format!("?itemid={enc}&exvsurl=1&path=/calendar/item"),
        ItemKind::Contact => format!("?ItemID={enc}&exvsurl=1&viewmodel=PersonaCardViewModelFactory"),
        ItemKind::Task => format!("?ItemID={enc}&exvsurl=1&viewmodel=TaskReadingPaneViewModelPopOutFactory"),
        _ => format!("?ItemID={enc}&exvsurl=1&viewmodel=ReadMessageItem"),
    }
}

fn write_conversation_id(ctx: &Ctx, o: &mut Out, name: &str, item: &Item) {
    o.empty(name, &[("Id", &ids::encode_conversation(&ctx.ids, &conversation_id(item)))]);
}

/// Where the quoted earlier messages of a reply start: the markers Outlook, OWA and the common mail clients put in front of
/// the text they quote.
const QUOTE_MARKERS_HTML: &[&str] = &["id=\"divrplyfwdmsg\"", "id=\"appendonsend\"", "<blockquote", "class=\"gmail_quote\"", "class=\"outlookmessageheader\"", "-----original message-----"];

/// `UniqueBody`: the part of the body that is not quoted from earlier messages of the conversation
/// (`Microsoft.Exchange.Data.Storage` conversation `UniqueBody` generation). exmail cuts the body in front of the first
/// quote marker of the usual reply formats; a message without a marker is unique as a whole.
fn unique_body(doc: &MimeDoc, pref: BodyPref) -> (&'static str, String) {
    let (kind, content) = body_of(doc, pref);
    if kind == "HTML" {
        let lower = content.to_ascii_lowercase();
        let cut = QUOTE_MARKERS_HTML.iter().filter_map(|m| lower.find(m)).min().and_then(|at| lower[..at].rfind('<'));
        if let Some(at) = cut {
            let mut head = content[..at].to_owned();
            head.push_str("</body></html>");
            return (kind, head);
        }
        (kind, content)
    } else {
        let mut keep = String::new();
        let mut quoted = false;
        for line in content.split_inclusive('\n') {
            let t = line.trim();
            if t.starts_with("________________") || t.eq_ignore_ascii_case("-----original message-----") || (t.starts_with('>') && keep.trim().is_empty()) {
                quoted = true;
            }
            if quoted {
                break;
            }
            keep.push_str(line);
        }
        (kind, keep)
    }
}

/// `Preview` (`PidTagPreview`): the first 255 characters of the plain-text body, line breaks and runs of blanks kept, with
/// the line breaks at both ends cut off.
pub(crate) fn preview_of(doc: &MimeDoc) -> String {
    let text = match (&doc.text, &doc.html) {
        (Some(t), _) if !(doc.text_converted && doc.html.is_some()) => t.clone(),
        // Exchange's HTML-to-text converter ends a paragraph with a blank line and writes CRLF (lab: "a</p><p>b" reads "a\r\n\r\nb").
        (_, Some(h)) => crate::htmltext::html_to_text(h),
        _ => String::new(),
    };
    let head: String = text.chars().take(255).collect();
    head.trim_matches(|c| c == '\r' || c == '\n').to_owned()
}

/// Whether the transport stamped the message as submitted through the store (MAPI, EWS, OWA: `AuthMechanism` 04) and delivered it.
fn is_store_submitted(hs: &[(String, String)]) -> bool {
    let has = |n: &str, v: &str| hs.iter().any(|(k, x)| k.eq_ignore_ascii_case(n) && x.trim() == v);
    has("X-MS-Exchange-Organization-AuthMechanism", "04") && hs.iter().any(|(k, _)| k.eq_ignore_ascii_case("Received"))
}

/// The transport headers of a message that went through the transport as a MAPI message (lab: every message an EWS, OWA or MAPI
/// client sent, meeting requests, responses and cancellations among them): the store keeps it as `application/ms-tnef`, so the
/// headers hold no `From` / `To` / `Cc` (they are MAPI properties of the TNEF), no `Content-class` and no `X-MS-Has-Attach`, but
/// the `Content-Type` of the TNEF, `Accept-Language`, `Content-Language`, the directionality and the antivirus stamp, in this order.
///
/// `Accept-Language` is the message's own (stamped at submission), else the mailbox's cultures (`languages`, then en-US);
/// `Content-Language` is the message's own, en-US in the lab when it has none.
fn tnef_headers(hs: Vec<(String, String)>, calendar: Vec<(String, String)>, languages: &[String]) -> Vec<(String, String)> {
    const ORDER: &[&str] = &[
        "Received", "Content-Type", "Content-Transfer-Encoding", "Subject", "Thread-Topic", "Thread-Index", "\0other", "Date", "Message-ID",
        "Accept-Language", "Content-Language", "X-MS-Exchange-Organization-SCL", "X-MS-TNEF-Correlator", "MIME-Version",
        "X-MS-Exchange-Organization-MessageDirectionality", "X-MS-Exchange-Organization-AuthSource", "X-MS-Exchange-Organization-AuthAs",
        "X-MS-Exchange-Organization-AuthMechanism", "X-Originating-IP", "X-MS-Exchange-Organization-Network-Message-Id",
        // A message the Mailbox Rules Agent generated (lab, tests/live/agent_header_probe.py).
        "X-MS-Exchange-Parent-Message-Id", "Auto-Submitted", "X-MS-Exchange-Generated-Message-Source", "Return-Path",
        "X-MS-Exchange-Organization-AVStamp-Enterprise", "X-MS-Exchange-Transport-EndToEndLatency", "X-MS-Exchange-Processed-By-BccFoldering",
    ];
    const DROPPED: &[&str] = &["From", "To", "Cc", "Bcc", "Reply-To", "Sender", "Content-class", "X-MS-Has-Attach", "Content-Type", "Content-Transfer-Encoding", "MIME-Version", "X-MS-TNEF-Correlator"];
    let msg_id = hs.iter().find(|(k, _)| k.eq_ignore_ascii_case("Message-ID")).map(|(_, v)| v.clone()).unwrap_or_default();
    let get = |n: &str| -> Vec<(String, String)> { hs.iter().filter(|(k, _)| k.eq_ignore_ascii_case(n)).cloned().collect() };
    let mut out = Vec::with_capacity(hs.len() + 6);
    for name in ORDER {
        match *name {
            "\0other" => out.extend(calendar.iter().cloned().chain(hs.iter().filter(|(k, _)| !ORDER.iter().any(|n| n.eq_ignore_ascii_case(k)) && !DROPPED.iter().any(|n| n.eq_ignore_ascii_case(k))).cloned())),
            "Content-Type" => out.push(("Content-Type".into(), "application/ms-tnef".into())),
            "Content-Transfer-Encoding" => out.push(("Content-Transfer-Encoding".into(), "binary".into())),
            "Accept-Language" => match get(name).into_iter().next() {
                Some(h) if !h.1.trim().is_empty() => out.push(h),
                _ => out.push(((*name).into(), ex_smtp::accept_language(languages))),
            },
            "Content-Language" => match get(name).into_iter().next() {
                Some(h) if !h.1.trim().is_empty() => out.push(h),
                _ => out.push(((*name).into(), "en-US".into())),
            },
            "X-MS-TNEF-Correlator" => out.push((("X-MS-TNEF-Correlator").into(), msg_id.clone())),
            "MIME-Version" => out.push(("MIME-Version".into(), "1.0".into())),
            "X-MS-Exchange-Organization-MessageDirectionality" => out.push(((*name).into(), "Originating".into())),
            "X-MS-Exchange-Organization-AVStamp-Enterprise" => out.push(((*name).into(), "1.0".into())),
            n => out.extend(get(n)),
        }
    }
    out
}

/// `X-MS-Exchange-Calendar-Originator-Id` (the sender's mailbox GUID and legacy DN) and `X-MS-Exchange-Calendar-Series-Instance-Id`
/// (the base64 of the message's GlobalObjectId) of a submitted meeting request or cancellation; a response has neither (lab).
fn calendar_headers(item: &Item, hs: &[(String, String)]) -> Vec<(String, String)> {
    let class = item.item_class.to_ascii_lowercase();
    if !(class.starts_with("ipm.schedule.meeting.request") || class.starts_with("ipm.schedule.meeting.canceled")) {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some((_, rp)) = hs.iter().find(|(k, _)| k.eq_ignore_ascii_case("Return-Path")) {
        let sender = rp.trim().trim_matches(['<', '>']).to_ascii_lowercase();
        if !sender.is_empty() {
            out.push(("X-MS-Exchange-Calendar-Originator-Id".to_owned(), format!("{};{}", ex_core::ids::mailbox_guid(&sender), ex_core::ids::legacy_dn(&sender))));
        }
    }
    if let Some(g) = ex_assist::info_of(item).map(|i| i.global_object_id).filter(|g| !g.is_empty()) {
        out.push(("X-MS-Exchange-Calendar-Series-Instance-Id".to_owned(), g));
    }
    out
}

/// `PidTagStoreEntryId` as EWS gives it: the store's id wrapped by `StoreEntryId.WrapStoreId` (`00000000 | MuidStoreWrap | 00 00 |
/// "EMSMDB.DLL" padded to 14 | 00000000 | private store UID | flags 0x0C | server FQDN NUL | mailbox GUID | database GUID`; lab: the
/// 16 + 16 bytes after the server name are the GUIDs of the mailbox and its database, not a legacy DN).
pub fn store_entry_id(ctx: &Ctx) -> Vec<u8> {
    let host = ctx.state.config.hostname.to_ascii_lowercase();
    let mut b = vec![0u8; 4];
    b.extend_from_slice(&ex_rules::ids::PROVIDER_UID_STORE);
    b.extend_from_slice(&[0, 0]);
    b.extend_from_slice(b"EMSMDB.DLL\0\0\0\0");
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(&ex_rules::ids::PROVIDER_UID_WRAPPED_MAILBOX);
    b.extend_from_slice(&0x0Cu32.to_le_bytes());
    b.extend_from_slice(host.as_bytes());
    b.push(0);
    b.extend_from_slice(&ctx.ids.guid.to_bytes_le());
    b.extend_from_slice(&ex_http::backend_cookie::database_guid(&host).to_bytes_le());
    b
}

/// `PidTagInstanceKey`: names one row of a table; any 20 bytes that differ per item and folder do.
pub fn instance_key(item: &Item) -> [u8; 20] {
    let mut k = [0u8; 20];
    k[0] = 1;
    k[6..10].copy_from_slice(&(item.folder_id as u32).to_be_bytes());
    k[12..20].copy_from_slice(&item.id.to_be_bytes());
    k
}

/// `IconIndexType` of a message (`IconIndexProperty`): the replied / forwarded state, `Default` when nothing is special.
pub fn icon_index(flags: Flags, draft: bool) -> &'static str {
    if draft {
        "Default"
    } else if flags.contains(Flags::ANSWERED) {
        "MailReplied"
    } else if flags.contains(Flags::FORWARDED) {
        "MailForwarded"
    } else {
        "Default"
    }
}

/// What the extended properties of an item need besides the item row.
#[derive(Default)]
struct ExtState {
    native_body: Option<u8>,
    /// PidTagTransportMessageHeaders: the header block of the message.
    headers: Option<String>,
    /// Verb and its time (ISO 8601).
    verb: Option<(i32, String)>,
}

async fn last_verb_state(ctx: &Ctx, item: &Item, shape: &Shape) -> Option<(i32, String)> {
    if !shape.ext.iter().any(|e| matches!(e.uri.as_ref().ok().and_then(crate::extprops::ExtUri::tag_id), Some(0x1081 | 0x1082))) {
        return None;
    }
    if let Ok(Some((v, at))) = ctx.store().last_verb(ctx.aid(), item.id).await {
        let t = match at {
            Some(t) => ctx.tz.xsd(t),
            None => ctx.tz.xsd(ctx.store().item_times(ctx.aid(), item.id).await.map_or(item.received_at, |t| t.modified)),
        };
        return Some((v, t));
    }
    let v = if item.flags.contains(Flags::ANSWERED) {
        102
    } else if item.flags.contains(Flags::FORWARDED) {
        104
    } else {
        return None;
    };
    Some((v, ctx.tz.xsd(ctx.store().item_times(ctx.aid(), item.id).await.map_or(item.received_at, |t| t.modified))))
}

/// The header block of a message as `PidTagTransportMessageHeaders` holds it: every header line CRLF-terminated, no blank line.
fn transport_headers(raw: &[u8]) -> String {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 2).or_else(|| raw.windows(2).position(|w| w == b"\n\n").map(|i| i + 1)).unwrap_or(raw.len());
    let mut h = String::from_utf8_lossy(&raw[..end]).into_owned();
    if !h.ends_with("\r\n") {
        h.push_str("\r\n");
    }
    h
}

async fn write_ext_props(ctx: &Ctx, o: &mut Out, shape: &Shape, item: &Item, ext: &ExtState) -> R<()> {
    if shape.ext.is_empty() {
        return Ok(());
    }
    let mut overlay: Option<crate::extprops::Overlay> = None;
    for e in &shape.ext {
        let uri = e.uri.as_ref().map_err(|err| err.clone())?;
        let v = match uri.tag_id() {
            Some(0x0E07) => {
                let mut f = 0;
                if item.flags.contains(Flags::SEEN) {
                    f |= 1;
                }
                if item.flags.contains(Flags::DRAFT) {
                    f |= 8;
                }
                f.to_string()
            }
            Some(0x1090) => item.flags.follow_up_status().to_string(),
            Some(0x0E08) => stored_size(ctx, item).await.to_string(),
            // PidTagNormalizedSubject.
            Some(0x0E1D) => ex_store::conversation::topic(&item.subject),
            // PidTagLastVerbExecuted and its time: only set once the message was answered or forwarded.
            Some(0x1081) => match &ext.verb {
                Some((v, _)) => v.to_string(),
                None => continue,
            },
            Some(0x1082) => match &ext.verb {
                Some((_, t)) => t.clone(),
                None => continue,
            },
            // PidTagNativeBody: 1 plain text, 3 HTML.
            Some(0x1016) => match ext.native_body {
                Some(n) => n.to_string(),
                None => continue,
            },
            Some(0x007D) => match &ext.headers {
                Some(h) => h.clone(),
                None => continue,
            },
            // PidTagConversationIndex: the index the store stamped on the item (the lab reads it on every item class).
            Some(0x0071) => {
                crate::extprops::write_property(o, uri, &ex_rules::props::PropValue::Binary(conversation_index(item)), &ctx.tz);
                continue;
            }
            // PidTagDocumentId: the store's per-mailbox counter of the item.
            Some(0x6815) => (item.id as i32).to_string(),
            // PidTagMessageClass, PidTagSubject.
            Some(0x001A) => item.item_class.clone(),
            Some(0x0037) => item.subject.clone(),
            _ => {
                if overlay.is_none() {
                    overlay = Some(crate::extprops::Overlay::of_item(ctx, item.id).await);
                }
                if let Some(v) = overlay.as_ref().expect("loaded").value(ctx, uri).await {
                    crate::extprops::write_property(o, uri, &v, &ctx.tz);
                }
                continue;
            }
        };
        crate::extprops::write_text(o, uri, &v);
    }
    Ok(())
}

pub fn visible_categories(item: &Item) -> Vec<&str> {
    item.keywords.iter().map(String::as_str).filter(|k| !k.starts_with('$') && !k.starts_with('\\')).collect()
}

fn write_categories(o: &mut Out, cats: &[&str]) {
    if cats.is_empty() {
        return;
    }
    o.start("t:Categories", &[]);
    for c in cats {
        o.el("t:String", c);
    }
    o.end("t:Categories");
}

pub fn element_name(kind: ItemKind, class: &str) -> &'static str {
    match kind {
        // Meeting messages are their own item types.
        ItemKind::Message if class.to_ascii_lowercase().starts_with("ipm.schedule.meeting.request") => "MeetingRequest",
        ItemKind::Message if class.to_ascii_lowercase().starts_with("ipm.schedule.meeting.resp") => "MeetingResponse",
        ItemKind::Message if class.to_ascii_lowercase().starts_with("ipm.schedule.meeting.canceled") => "MeetingCancellation",
        ItemKind::Message if class.to_ascii_lowercase().starts_with("ipm.schedule.meeting") => "MeetingMessage",
        ItemKind::Message => "Message",
        ItemKind::Calendar => "CalendarItem",
        ItemKind::Contact => "Contact",
        ItemKind::Task => "Task",
        ItemKind::Other if is_distlist(class) => "DistributionList",
        ItemKind::Other => "Item",
    }
}

/// Writes one item element (`t:Message`, `t:CalendarItem`, ...).
pub async fn write_item(ctx: &Ctx, o: &mut Out, item: &Item, shape: &Shape) -> R<()> {
    let kind = kind_of(&item.item_class);
    let el = format!("t:{}", element_name(kind, &item.item_class));
    o.start(&el, &[]);
    // Item rights follow from the rights on its folder (read, edit any, delete any).
    let eff = if shape.has("item:effectiverights", false) {
        let r = match ctx.store().folder(ctx.aid(), item.folder_id).await {
            Ok(f) => access::folder_rights(ctx, &f).await?,
            Err(_) => 0,
        };
        let has = |b: u32| r & b != 0;
        let mapped = (if has(ex_store::folder_rights::READ_ANY) { ex_store::folder_rights::READ_ANY } else { 0 })
            | (if has(ex_store::folder_rights::EDIT_ANY) || has(ex_store::folder_rights::EDIT_OWNED) { ex_store::folder_rights::OWNER } else { 0 })
            | (if has(ex_store::folder_rights::DELETE_ANY) { ex_store::folder_rights::OWNER } else { 0 });
        Some((mapped, access::view_private_items(ctx).await?))
    } else {
        None
    };
    match kind {
        ItemKind::Message => Box::pin(write_message(ctx, o, item, shape, eff)).await?,
        ItemKind::Calendar | ItemKind::Contact | ItemKind::Task | ItemKind::Other => write_other(ctx, o, item, shape, kind, eff).await?,
    }
    o.end(&el);
    Ok(())
}

const MEETING_REQUEST_DEFAULT: &[&str] = &[
    "item:subject", "item:sensitivity", "item:responseobjects", "item:hasattachments", "item:isassociated", "item:attachments", "message:torecipients",
    "message:ccrecipients", "message:bccrecipients", "message:isread", "meeting:associatedcalendaritemid", "meeting:isdelegated", "meeting:isoutofdate",
    "meeting:hasbeenprocessed", "meeting:responsetype", "meetingrequest:meetingrequesttype", "meetingrequest:intendedfreebusystatus", "calendar:start",
    "calendar:end", "calendar:location", "calendar:organizer", "calendar:requiredattendees", "calendar:optionalattendees", "calendar:resources",
    "calendar:adjacentmeetingcount", "calendar:conflictingmeetingcount",
];
const MEETING_MESSAGE_DEFAULT: &[&str] = MEETING_CANCELLATION_DEFAULT;
const MEETING_RESPONSE_DEFAULT: &[&str] = &[
    "item:subject", "item:sensitivity", "item:responseobjects", "item:hasattachments", "item:isassociated", "item:attachments", "message:torecipients",
    "message:ccrecipients", "message:bccrecipients", "message:isread", "meeting:associatedcalendaritemid", "meeting:isdelegated", "meeting:isoutofdate",
    "meeting:hasbeenprocessed", "meeting:responsetype", "meeting:proposedstart", "meeting:proposedend",
];
const MEETING_CANCELLATION_DEFAULT: &[&str] = &[
    "item:subject", "item:sensitivity", "item:responseobjects", "item:hasattachments", "item:isassociated", "item:attachments", "message:torecipients",
    "message:ccrecipients", "message:bccrecipients", "message:isread", "meeting:associatedcalendaritemid", "meeting:isdelegated", "meeting:isoutofdate",
    "meeting:hasbeenprocessed", "meeting:responsetype",
];

/// The Default shape of a meeting message type (a single-item read; a property-bag read keeps the message defaults).
fn meeting_default(class: &str) -> Option<&'static [&'static str]> {
    let c = class.to_ascii_lowercase();
    if c.starts_with("ipm.schedule.meeting.request") {
        Some(MEETING_REQUEST_DEFAULT)
    } else if c.starts_with("ipm.schedule.meeting.resp") {
        Some(MEETING_RESPONSE_DEFAULT)
    } else if c.starts_with("ipm.schedule.meeting.canceled") {
        Some(MEETING_CANCELLATION_DEFAULT)
    } else if c.starts_with("ipm.schedule.meeting") {
        Some(MEETING_MESSAGE_DEFAULT)
    } else {
        None
    }
}

/// The members after `Preview` that AllProperties leaves out (they come when a request names them), in the order of the lab's
/// answers: PredictedActionReasons, BlockStatus, HasBlockedImages, TextBody, MimeContentUTF8, ConversationThreadId.
// A property-bag read (FindItem) answers the predicted reasons and the thread id only (lab).
fn write_after_preview(ctx: &Ctx, o: &mut Out, item: &Item, shape: &Shape, text: Option<&str>, mime: Option<&[u8]>, thread: bool) {
    if shape.explicit("item:predictedactionreasons") {
        o.start("t:PredictedActionReasons", &[]);
        o.el("t:PredictedActionReason", "None");
        o.end("t:PredictedActionReasons");
    }
    if !shape.bag {
        if shape.explicit("item:blockstatus") {
            o.bool_el("t:BlockStatus", false);
        }
        if shape.explicit("item:hasblockedimages") {
            o.bool_el("t:HasBlockedImages", false);
        }
        if shape.explicit("item:textbody")
            && let Some(t) = text
        {
            o.el_attrs("t:TextBody", &[("BodyType", "Text"), ("IsTruncated", "false")], t);
        }
        if shape.explicit("item:mimecontentutf8")
            && let Some(m) = mime
        {
            o.el_attrs("t:MimeContentUTF8", &[("CharacterSet", "UTF-8")], &B64.encode(m));
        }
    }
    // It sits after MimeContentUTF8 in the schema order.
    if shape.explicit("item:inferenceclassification") {
        match item.props.get("InferenceClassification").and_then(Value::as_i64) {
            Some(0) => o.el("t:InferenceClassification", "Focused"),
            Some(1) => o.el("t:InferenceClassification", "Other"),
            _ => {}
        }
    }
    if thread && shape.explicit("item:conversationthreadid") {
        o.empty("t:ConversationThreadId", &[("Id", &ids::encode_conversation_thread(&ctx.ids, &conversation_id(item)))]);
    }
}

/// The reminder of a message: the stored properties, each written when the message has it (a reminder switched off too).
async fn write_stored_reminder(ctx: &Ctx, o: &mut Out, item: &Item, shape: &Shape) {
    const MEMBERS: [(&str, &str, u32, u16); 4] = [
        ("item:reminderdueby", "t:ReminderDueBy", 0x8502, 0x0040),
        ("item:reminderisset", "t:ReminderIsSet", 0x8503, 0x000B),
        ("item:remindernexttime", "t:ReminderNextTime", 0x8560, 0x0040),
        ("item:reminderminutesbeforestart", "t:ReminderMinutesBeforeStart", 0x8501, 0x0003),
    ];
    if !MEMBERS.iter().any(|m| shape.has(m.0, false)) {
        return;
    }
    let overlay = ctx.store().item_overlay(ctx.aid(), item.id).await.unwrap_or_default();
    if overlay.is_empty() {
        return;
    }
    let keys = MEMBERS.map(|m| ex_store::NamedPropKey::Lid { guid: PSETID_COMMON, lid: m.2 });
    let Ok(ids) = ctx.store().named_property_ids(ctx.aid(), &keys, false).await else { return };
    for ((field, element, _, ptype), id) in MEMBERS.into_iter().zip(ids) {
        let Some(id) = id else { continue };
        if !shape.has(field, false) {
            continue;
        }
        match crate::extprops::value_in(&overlay, id, ptype) {
            Some(ex_rules::props::PropValue::Bool(v)) => o.bool_el(element, v),
            Some(ex_rules::props::PropValue::I32(v)) => o.el(element, &v.to_string()),
            Some(ex_rules::props::PropValue::SysTime(v)) => {
                if let Some(t) = crate::extprops::datetime_of(v) {
                    o.el(element, &ctx.tz.xsd(t));
                }
            }
            _ => {}
        }
    }
}

const PSETID_COMMON: uuid::Uuid = uuid::Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046);

async fn write_message(ctx: &Ctx, o: &mut Out, item: &Item, shape: &Shape, eff: Option<(u32, bool)>) -> R<()> {
    let own_shape;
    let shape = match meeting_default(&item.item_class) {
        Some(list) if !shape.bag && shape.base == Base::Default => {
            own_shape = Shape { only: Some(list), ..shape.clone() };
            &own_shape
        }
        _ => shape,
    };
    let need_mime = shape.mime
        || !shape.indexes("item:internetmessageheader").is_empty()
        || shape.ext.iter().any(|e| e.uri.as_ref().is_ok_and(|u| u.tag_id() == Some(0x007D)))
        || [
            "item:body",
            "item:attachments",
            "item:hasattachments",
            "item:uniquebody",
            "item:normalizedbody",
            "item:preview",
            "item:textbody",
            "item:mimecontentutf8",
            "item:importance",
            "item:sensitivity",
            "item:displayto",
            "item:displaycc",
            "item:inreplyto",
            "item:internetmessageheaders",
            "message:from",
            "message:sender",
            "message:torecipients",
            "message:ccrecipients",
            "message:bccrecipients",
            "message:isreadreceiptrequested",
            "message:isdeliveryreceiptrequested",
            "message:references",
            "message:replyto",
        ]
        .iter()
        .any(|u| {
            // Defaults of the live Default shape (see below): bodies and recipients only for single-item reads.
            let def = match *u {
                "item:body" | "message:torecipients" | "message:ccrecipients" | "message:bccrecipients" | "message:isreadreceiptrequested"
                | "message:isdeliveryreceiptrequested" => !shape.bag,
                "message:from" | "item:attachments" | "item:hasattachments" => true,
                _ => false,
            };
            shape.has(u, def)
        });
    let raw = if need_mime && item.blob.is_some() {
        Some(ctx.store().item_content(item).await.map_err(|_| EwsError::new("ErrorItemCorrupt"))?)
    } else {
        None
    };
    let mut doc = raw.as_deref().map(|r| mime::parse_opened(r, &item.item_class, false, ctx.opens_signed())).unwrap_or_default();
    let has_doc = raw.is_some();
    let mut rtf_native = false;
    if has_doc {
        resolve_local_names(ctx, &mut doc).await;
        rtf_native = rtf_body_into(ctx, item, &mut doc).await;
    }
    let draft = item.flags.contains(Flags::DRAFT);

    if shape.mime
        && let Some(r) = &raw
    {
        o.el_attrs("t:MimeContent", &[("CharacterSet", "UTF-8")], &B64.encode(r));
    }
    write_item_id(ctx, o, "t:ItemId", item);
    if shape.has("item:parentfolderid", false) {
        write_parent_id(ctx, o, item.folder_id);
    }
    if shape.has("item:itemclass", false) {
        o.el("t:ItemClass", &item.item_class);
    }
    if shape.has("item:subject", true) {
        o.el("t:Subject", &item.subject);
    }
    if shape.has("item:sensitivity", true) {
        o.el("t:Sensitivity", sensitivity_name(doc.sensitivity.as_deref()));
    }
    if has_doc && shape.has_bag("item:body", !shape.bag, shape.bag) {
        write_body(o, &doc, shape.body);
    }
    // Lab: FindItem and SyncFolderItems (property-bag reads) never return the attachments, not even in AllProperties.
    if has_doc && shape.has_bag("item:attachments", true, shape.bag) && !doc.attachments.is_empty() {
        o.start("t:Attachments", &[]);
        // Lab: a file attachment of a message carries the time the message was last changed (its attachment table was).
        let att_modified = ctx.store().item_times(ctx.aid(), item.id).await.map_or(item.received_at, |t| t.modified);
        for (i, a) in doc.attachments.iter().enumerate() {
            o.start("t:FileAttachment", &[]);
            o.empty("t:AttachmentId", &[("Id", &attachment_id(ctx, item, i))]);
            o.el("t:Name", &a.name);
            o.el("t:ContentType", &a.content_type);
            if let Some(c) = &a.content_id {
                o.el("t:ContentId", c);
            }
            if let Some(c) = &a.content_location {
                o.el("t:ContentLocation", c);
            }
            o.el("t:Size", &a.size.to_string());
            o.el("t:LastModifiedTime", &iso(att_modified));
            o.bool_el("t:IsInline", a.inline);
            o.bool_el("t:IsContactPhoto", false);
            o.end("t:FileAttachment");
        }
        o.end("t:Attachments");
    }
    if shape.has("item:datetimereceived", false) {
        o.el("t:DateTimeReceived", &ctx.tz.xsd(item.received_at));
    }
    if shape.has("item:size", true) {
        o.el("t:Size", &stored_size(ctx, item).await.to_string());
    }
    if shape.has("item:categories", true) {
        write_categories(o, &visible_categories(item));
    }
    if shape.has("item:importance", false) {
        o.el("t:Importance", doc.importance.as_deref().unwrap_or("Normal"));
    }
    if shape.has("item:inreplyto", false)
        && let Some(v) = &doc.in_reply_to
    {
        o.el("t:InReplyTo", v);
    }
    if shape.has("item:issubmitted", false) {
        o.bool_el("t:IsSubmitted", false);
    }
    if shape.has("item:isdraft", false) {
        o.bool_el("t:IsDraft", draft);
    }
    if shape.has("item:isfromme", false) {
        let me = item.from_addr.eq_ignore_ascii_case(&ctx.acct.primary_address);
        o.bool_el("t:IsFromMe", me);
    }
    if shape.has("item:isresend", false) {
        o.bool_el("t:IsResend", false);
    }
    if shape.has("item:isunmodified", false) {
        // A message the mailbox sent to itself was delivered too: it holds the transport's `Received` stamps (a Sent Items copy does not).
        let own = item.from_addr.eq_ignore_ascii_case(&ctx.acct.primary_address);
        let transported = own
            && !draft
            && match &raw {
                Some(r) => mime::header_value(r, "Received").is_some(),
                None if item.blob.is_some() => ctx.store().item_content(item).await.is_ok_and(|r| mime::header_value(&r, "Received").is_some()),
                None => false,
            };
        let delivered = !draft && (!own || transported);
        let meeting_msg = ex_assist::info_of(item).is_some();
        let unmodified = delivered && (meeting_msg || ctx.store().item_times(ctx.aid(), item.id).await.map_or(true, |t| t.modified <= item.received_at + chrono::Duration::seconds(5)));
        o.bool_el("t:IsUnmodified", unmodified);
    }
    // Lab: a message that was never transported (a draft) has no transport headers.
    let header_names = shape.indexes("item:internetmessageheader");
    // Lab: AllProperties on a message that went through the transport (it holds the `Received` stamps) answers its headers too.
    let transported = |r: &[u8]| mime::header_value(r, "Received").is_some();
    if (shape.explicit("item:internetmessageheaders") || !header_names.is_empty() || (shape.base == Base::All && raw.as_deref().is_some_and(transported)))
        && !shape.bag
        && !draft
        && let Some(r) = &raw
    {
        let mut hs = mime::all_headers(r);
        if is_store_submitted(&hs) {
            let cal = calendar_headers(item, &hs);
            let languages: Vec<String> = ctx.store().get_config(ctx.aid(), "owa.culture").await.ok().flatten().and_then(|v| v.as_str().map(str::to_owned)).into_iter().collect();
            hs = tnef_headers(hs, cal, &languages);
        }
        hs = mime::shown_headers(hs);
        // `IndexedFieldURI item:InternetMessageHeader`: only the headers named by the index.
        if !shape.explicit("item:internetmessageheaders") && !header_names.is_empty() {
            hs.retain(|(k, _)| header_names.iter().any(|n| n.eq_ignore_ascii_case(k)));
        }
        if !hs.is_empty() {
            o.start("t:InternetMessageHeaders", &[]);
            for (k, v) in hs {
                o.el_attrs("t:InternetMessageHeader", &[("HeaderName", &k)], &v);
            }
            o.end("t:InternetMessageHeaders");
        }
    }
    if shape.has("item:datetimesent", true) {
        o.el("t:DateTimeSent", &ctx.tz.xsd(item.sent_at.unwrap_or(item.received_at)));
    }
    if shape.has("item:datetimecreated", true) {
        o.el("t:DateTimeCreated", &ctx.tz.xsd(item.received_at));
    }
    if shape.has_bag("item:responseobjects", !shape.bag, shape.bag) && !item.item_class.to_ascii_lowercase().starts_with("rpmsg.message") {
        o.start("t:ResponseObjects", &[]);
        if let Some(info) = ex_assist::info_of(item) {
            let class = item.item_class.to_ascii_lowercase();
            let mine = info.organizer.eq_ignore_ascii_case(&ctx.acct.primary_address);
            if class.starts_with("ipm.schedule.meeting.request") && !mine && !info.out_of_date {
                o.empty("t:AcceptItem", &[]);
                o.empty("t:TentativelyAcceptItem", &[]);
                o.empty("t:DeclineItem", &[]);
                if ctx.ver >= crate::Ver::EXCHANGE2013_SP1 && !info.is_recurring {
                    o.empty("t:ProposeNewTime", &[]);
                }
            } else if class.starts_with("ipm.schedule.meeting.canceled") && !mine {
                o.empty("t:RemoveItem", &[]);
            }
        }
        if !draft {
            o.empty("t:ReplyToItem", &[]);
            o.empty("t:ReplyAllToItem", &[]);
        }
        o.empty("t:ForwardItem", &[]);
        o.end("t:ResponseObjects");
    }
    // Lab: a meeting message carries the reminder of its meeting (the request all four members, a response or cancellation the
    // two times); the default reminder is 15 minutes before the start (the calendar configuration's `ReminderTimeInMinutes`).
    if let Some(info) = ex_assist::info_of(item)
        && let Some(start) = info.start_whole
    {
        let request = item.item_class.to_ascii_lowercase().starts_with("ipm.schedule.meeting.request");
        if shape.has("item:reminderdueby", false) {
            o.el("t:ReminderDueBy", &ctx.tz.xsd(start));
        }
        if request && shape.has("item:reminderisset", false) {
            o.bool_el("t:ReminderIsSet", true);
        }
        if shape.has("item:remindernexttime", false) {
            o.el("t:ReminderNextTime", &ctx.tz.xsd(start - chrono::Duration::minutes(15)));
        }
        if request && shape.has("item:reminderminutesbeforestart", false) {
            o.el("t:ReminderMinutesBeforeStart", "15");
        }
    } else {
        write_stored_reminder(ctx, o, item, shape).await;
    }
    // Lab: DisplayCc and DisplayTo are written (empty) when the message has no such recipients.
    if has_doc && shape.has("item:displaycc", false) {
        o.el("t:DisplayCc", &display_names(&doc.cc));
    }
    if has_doc && shape.has("item:displayto", false) {
        o.el("t:DisplayTo", &display_names(&doc.to));
    }
    // Lab: asking for the Attachments also answers HasAttachments.
    if shape.has("item:hasattachments", true) || (shape.explicit("item:attachments") && !shape.bag) {
        // Lab: next to the opened attachments of a signed message this says whether there are any of those.
        let of = if shape.has_bag("item:attachments", true, shape.bag) { &doc } else { doc.outer.as_deref().unwrap_or(&doc) };
        o.bool_el("t:HasAttachments", has_doc && of.has_visible_attachments());
    }
    let ext_state = ExtState { headers: raw.as_deref().map(transport_headers), native_body: has_doc.then(|| if rtf_native { 2 } else if doc.html.is_some() { 3 } else { 1 }), verb: last_verb_state(ctx, item, shape).await };
    write_ext_props(ctx, o, shape, item, &ext_state).await?;
    if shape.has("item:culture", false) {
        o.el("t:Culture", "en-US");
    }
    if let Some((r, vp)) = eff {
        effective_rights(o, r, vp);
    }
    if shape.has("item:lastmodifiedname", false) {
        // Lab: the last modifier of a meeting message is its sender (the organizer, or the attendee who answered).
        let sender = ex_assist::info_of(item).and_then(|_| doc.from.as_ref().or(doc.sender.as_ref())).map(|p| if p.name.is_empty() { p.email.clone() } else { p.name.clone() });
        o.el("t:LastModifiedName", sender.as_deref().unwrap_or(&ctx.acct.display_name));
    }
    if shape.has("item:lastmodifiedtime", false) {
        let modified = ctx.store().item_times(ctx.aid(), item.id).await.map_or(item.received_at, |t| t.modified);
        o.el("t:LastModifiedTime", &ctx.tz.xsd(modified));
    }
    if shape.has("item:isassociated", true) {
        o.bool_el("t:IsAssociated", false);
    }
    if shape.has("item:webclientreadformquerystring", false) {
        o.el("t:WebClientReadFormQueryString", &web_client_query(ctx, item, ItemKind::Message));
    }
    if shape.has("item:conversationid", false) {
        write_conversation_id(ctx, o, "t:ConversationId", item);
    }
    if has_doc && shape.has("item:uniquebody", false) {
        let (kind, content) = unique_body(&doc, shape.body);
        // Lab: a message stored as text answers its unique body as HTML in the editor's wrapper unless text is asked for.
        if kind == "Text" && shape.body == BodyPref::Best {
            // Lab: a message without body text has an empty unique body (the editor's wrapper only shows in NormalizedBody).
            let inner = if content.is_empty() { String::new() } else { normalized_html(&content, "text") };
            o.el_attrs("t:UniqueBody", &[("BodyType", "HTML"), ("IsTruncated", "false")], &format!("<html><body>{inner}</body></html>"));
        } else {
            o.el_attrs("t:UniqueBody", &[("BodyType", kind), ("IsTruncated", "false")], &content);
        }
    }
    if shape.has("item:flag", false) {
        write_flag(ctx, o, item).await;
    }
    if shape.has("item:storeentryid", false) {
        o.el("t:StoreEntryId", &B64.encode(store_entry_id(ctx)));
    }
    if shape.has("item:instancekey", false) {
        o.el("t:InstanceKey", &B64.encode(instance_key(item)));
    }
    if has_doc && shape.has("item:normalizedbody", false) {
        let (kind, content) = body_of(&doc, shape.body);
        if kind == "Text" && shape.body == BodyPref::Best {
            o.el_attrs("t:NormalizedBody", &[("BodyType", "HTML"), ("IsTruncated", "false")], &normalized_html(&content, "text"));
        } else {
            o.el_attrs("t:NormalizedBody", &[("BodyType", kind), ("IsTruncated", "false")], &content);
        }
    }
    // Lab: AllProperties of a single-item read ends the item block with an empty EntityExtractionResult (after the
    // normalized body when that is asked for too).
    if !shape.bag && shape.has("item:entityextractionresult", false) {
        o.empty("t:EntityExtractionResult", &[]);
    }
    crate::ops::retention_tag::write_item(ctx, item.id, o, shape).await?;
    if has_doc && shape.has("item:preview", false) {
        o.el("t:Preview", &preview_of(doc.outer.as_deref().unwrap_or(&doc)));
    }
    let text_body = has_doc.then(|| body_of(&doc, BodyPref::Text).1);
    write_after_preview(ctx, o, item, shape, text_body.as_deref(), raw.as_deref(), true);
    // Lab: AllProperties of a single-item read leaves the icon of a meeting message out; asked for one by one it is there.
    let meeting_msg = ex_assist::info_of(item).is_some();
    // Lab: the FindItem rows of the meeting messages (request, response, cancellation) hold no icon.
    if shape.has("item:iconindex", false) && !(shape.bag && meeting_msg) && (!meeting_msg || shape.bag || shape.explicit("item:iconindex") || shape.base != Base::All) {
        let meeting = item.item_class.to_ascii_lowercase().starts_with("ipm.schedule.meeting.request");
        let mut icon = icon_index(item.flags, draft);
        // Lab: a meeting response shows the answer (`AppointmentMeetYes` / `Maybe` / `No`).
        let answer = if item.item_class.to_ascii_lowercase().starts_with("ipm.schedule.meeting.resp") {
            ex_assist::info_of(item).and_then(|i| match i.response_status {
                Some(3) => Some("AppointmentMeetYes"),
                Some(2) => Some("AppointmentMeetMaybe"),
                Some(4) => Some("AppointmentMeetNo"),
                _ => None,
            })
        } else {
            None
        };
        if item.item_class.to_ascii_lowercase().starts_with("ipm.schedule.meeting.canceled") && !draft {
            icon = "AppointmentMeetCancel";
        } else if let Some(a) = answer {
            icon = a;
        } else if meeting && !draft {
            icon = "AppointmentMeet";
        } else if icon != "Default"
            && let Some(v) = last_verb_of(ctx, item.id).await
        {
            icon = if v == ex_store::last_verb::VERB_FORWARD { "MailForwarded" } else { "MailReplied" };
        }
        if icon != "Default" {
            o.el("t:IconIndex", icon);
        }
    }
    // MessageType
    let wants_from = has_doc && (shape.has("message:sender", false) || shape.has("message:from", true));
    let wants_delivery = has_doc && shape.has("message:isdeliveryreceiptrequested", !shape.bag);
    let origin_report = if wants_from || wants_delivery { delivery_report_of(ctx, item.id).await } else { None };
    let originated_prop = wants_from && origin_report.is_some();
    let sent_copy = originated_prop && !draft;
    // Lab: a message the mailbox sent to itself is a delivered one (it holds the transport's `Received` stamps).
    let self_delivered = raw.as_deref().is_some_and(|r| mime::header_value(r, "Received").is_some());
    let delivered_row = shape.bag && !draft && !sent_copy && (!item.from_addr.eq_ignore_ascii_case(&ctx.acct.primary_address) || self_delivered);
    if has_doc && shape.has("message:sender", false)
        && let Some(s) = doc.sender.as_ref().or(doc.from.as_ref())
    {
        o.start("t:Sender", &[]);
        write_sender(ctx, o, s, sent_copy, delivered_row).await;
        o.end("t:Sender");
    }
    if has_doc && shape.has("message:torecipients", !shape.bag) {
        write_recipients(ctx, o, "t:ToRecipients", &doc.to);
    }
    if has_doc && shape.has("message:ccrecipients", !shape.bag) {
        write_recipients(ctx, o, "t:CcRecipients", &doc.cc);
    }
    if has_doc && shape.has("message:bccrecipients", !shape.bag) {
        write_recipients(ctx, o, "t:BccRecipients", &doc.bcc);
    }
    if has_doc && shape.has("message:isreadreceiptrequested", !shape.bag) {
        o.bool_el("t:IsReadReceiptRequested", doc.read_receipt_to.is_some());
    }
    if wants_delivery {
        let requested = doc.delivery_receipt_to.is_some() || origin_report == Some(true);
        // The copy delivered to a local recipient of a message written through EWS keeps the property in Exchange; exmail's
        // delivery does not carry overlay values over, so such a message is recognised by the Message-ID it was given.
        // Lab: the requests and answers the calendar assistants write do not carry the property; a cancellation written by
        // `CancelCalendarItem` (a response object, `MessageItem.Create`) does.
        let calendar_made = {
            let c = item.item_class.to_ascii_lowercase();
            c.starts_with("ipm.schedule.meeting.request") || c.starts_with("ipm.schedule.meeting.resp")
        };
        let originated = origin_report.is_some()
            || (!draft && !calendar_made
                && item.message_id.as_deref().is_some_and(|m| m.trim_matches(['<', '>']).rsplit_once('@').is_some_and(|(_, h)| h.eq_ignore_ascii_case(&ctx.state.config.hostname))));
        if requested || originated {
            o.bool_el("t:IsDeliveryReceiptRequested", requested);
        }
    }
    if shape.has("message:conversationindex", false) {
        o.el("t:ConversationIndex", &B64.encode(conversation_index(item)));
    }
    if shape.has("message:conversationtopic", false) {
        // Lab: the conversation of a meeting response or cancellation is the one of the meeting (the thread topic of the
        // message is the original subject, without the `Accepted: ` / `Canceled: ` prefix of the answer).
        let subject = meeting_topic_subject(item);
        o.el("t:ConversationTopic", &ex_store::conversation::topic(subject));
    }
    if has_doc && shape.has("message:from", true)
        && let Some(f) = &doc.from
    {
        o.start("t:From", &[]);
        write_sender(ctx, o, f, sent_copy, delivered_row).await;
        o.end("t:From");
    }
    if shape.has("message:internetmessageid", false)
        && let Some(m) = &item.message_id
    {
        o.el("t:InternetMessageId", &format!("<{}>", m.trim_matches(['<', '>'])));
    }
    if shape.has("message:isread", true) {
        o.bool_el("t:IsRead", item.flags.contains(Flags::SEEN));
    }
    if !shape.bag && shape.explicit("message:tailoredxpcalendareventids") {
        o.empty("t:TailoredXpCalendarEventIds", &[]);
    }
    // Lab: a meeting request and a cancellation ask for an answer (PidTagResponseRequested), a response does not.
    if let Some(info) = ex_assist::info_of(item) {
        let c = item.item_class.to_ascii_lowercase();
        if (c.starts_with("ipm.schedule.meeting.request") || c.starts_with("ipm.schedule.meeting.canceled")) && shape.has("message:isresponserequested", false) {
            o.bool_el("t:IsResponseRequested", info.response_requested);
        }
    }
    if has_doc && shape.has("message:references", false)
        && let Some(r) = &doc.references
    {
        o.el("t:References", r);
    }
    if has_doc && shape.has("message:replyto", false) {
        write_recipients(ctx, o, "t:ReplyTo", &doc.reply_to);
    }
    // Delivery sets `ReceivedBy` and `ReceivedRepresenting` (PidTagReceivedBy*, PidTagReceivedRepresenting*) to the
    // mailbox the message was delivered to; they follow `ReplyTo` in `MessageSchema`.
    if !draft && (!item.from_addr.eq_ignore_ascii_case(&ctx.acct.primary_address) || self_delivered) {
        let me = Person { name: ctx.acct.display_name.clone(), email: ctx.acct.primary_address.clone() };
        // Lab: a FindItem row holds the delivery entry of the mailbox, an EX one-off: `ReceivedBy` is the name and the routing
        // type only, `ReceivedRepresenting` adds the legacy DN (upper case) as its address.
        let dn = ex_core::ids::legacy_dn(&me.email).to_ascii_uppercase();
        let name = if me.name.is_empty() { me.email.as_str() } else { me.name.as_str() };
        if shape.has("message:receivedby", false) {
            o.start("t:ReceivedBy", &[]);
            if shape.bag {
                o.start("t:Mailbox", &[]);
                o.el("t:Name", name);
                o.el("t:RoutingType", "EX");
                o.el("t:MailboxType", "OneOff");
                o.end("t:Mailbox");
            } else {
                write_mailbox(ctx, o, &me);
            }
            o.end("t:ReceivedBy");
        }
        if shape.has("message:receivedrepresenting", false) {
            o.start("t:ReceivedRepresenting", &[]);
            if shape.bag {
                o.start("t:Mailbox", &[]);
                o.el("t:Name", name);
                o.el("t:EmailAddress", &dn);
                o.el("t:RoutingType", "EX");
                o.el("t:MailboxType", "OneOff");
                o.end("t:Mailbox");
            } else {
                write_mailbox(ctx, o, &me);
            }
            o.end("t:ReceivedRepresenting");
        }
    }
    if item.item_class.get(..35).is_some_and(|c| c.eq_ignore_ascii_case("IPM.Note.Microsoft.Approval.Request"))
        && (shape.has("message:approvalrequestdata", false) || shape.has("message:votinginformation", false))
        && let Some(options) = ex_smtp::item_option_data(&ctx.state, ctx.aid(), item.id).await
    {
        if options.len() == 2 && shape.has("message:approvalrequestdata", false) {
            let stamped = ex_smtp::item_decision(&ctx.state, ctx.aid(), item.id).await;
            let decided = matches!(ctx.store().last_verb(ctx.aid(), item.id).await, Ok(Some((v, _))) if (1..100).contains(&v))
                || stamped.as_ref().is_some_and(|d| (1..100).contains(&d.decision));
            o.start("t:ApprovalRequestData", &[]);
            o.bool_el("t:IsUndecidedApprovalRequest", !decided);
            o.el("t:ApprovalDecision", &stamped.as_ref().map_or(0, |d| d.decision).to_string());
            if let Some(d) = &stamped {
                if let Some(m) = d.maker.as_deref().filter(|m| !m.is_empty()) {
                    o.el("t:ApprovalDecisionMaker", m);
                }
                if let Some(t) = d.time.and_then(|t| chrono::DateTime::from_timestamp(t, 0)) {
                    o.el("t:ApprovalDecisionTime", &iso(t));
                }
            }
            o.end("t:ApprovalRequestData");
        }
        if shape.has("message:votinginformation", false) {
            o.start("t:VotingInformation", &[]);
            o.start("t:UserOptions", &[]);
            for (name, prompt) in &options {
                o.start("t:VotingOptionData", &[]);
                o.el("t:DisplayName", name);
                o.el("t:SendPrompt", match prompt { 0 => "None", 1 => "Send", _ => "VotingOption" });
                o.end("t:VotingOptionData");
            }
            o.end("t:UserOptions");
            o.end("t:VotingInformation");
        }
    }
    if let Some(info) = ex_assist::info_of(item) {
        write_meeting(ctx, o, item, &info, shape).await;
    }
    Ok(())
}

/// The name a mailbox of this server is known by (the directory entry), else the given one, else the address.
async fn directory_name(ctx: &Ctx, email: &str, given: &str) -> String {
    if let Ok(Some(a)) = ctx.store().account_by_address(email).await
        && !a.display_name.is_empty()
    {
        return a.display_name;
    }
    if given.is_empty() { email.to_owned() } else { given.to_owned() }
}

/// `{name, email, type}` of a person as the calendar writers take it (`props::write_prop`, `K::Person` / `K::Attendees`).
async fn person_json(ctx: &Ctx, email: &str, given: &str) -> Value {
    json!({"name": directory_name(ctx, email, given).await, "email": email, "type": mbox_type(ctx, email)})
}

/// The meeting this mailbox's calendar holds for a meeting message (the item the assistant applied the message to).
async fn associated_item(ctx: &Ctx, info: &ex_assist::MeetingInfo) -> Option<Item> {
    ctx.store().item(ctx.aid(), info.calendar_item?).await.ok()
}

/// `ConflictingMeetingCount` and `AdjacentMeetingCount`: the other appointments of the default calendar that overlap the meeting
/// and the ones that end where it starts or start where it ends.
async fn adjacent_and_conflicting(ctx: &Ctx, info: &ex_assist::MeetingInfo) -> (u32, u32) {
    let (Some(start), Some(end)) = (info.start_whole, info.end_whole) else { return (0, 0) };
    let Ok((_, entries)) = ex_assist::calendar::entries(ctx.store(), ctx.aid()).await else { return (0, 0) };
    let own_uid = ex_cal::goid::GlobalObjectId::from_base64(&info.global_object_id).map(|g| g.uid()).ok();
    let (mut conflicts, mut adjacent) = (0, 0);
    for e in entries {
        if Some(e.item.id) == info.calendar_item || (own_uid.is_some() && own_uid.as_deref() == Some(e.cal.uid.as_str())) {
            continue;
        }
        let (Some(s), Some(t)) = (e.cal.start, e.cal.end) else { continue };
        if s == end || t == start {
            adjacent += 1;
        } else if s <= end && t >= start {
            conflicts += 1;
        }
    }
    (conflicts, adjacent)
}

/// The counts of an appointment: the same rules as for a meeting message, over the other appointments of the calendar.
async fn adjacent_and_conflicting_of(ctx: &Ctx, item: &Item) -> (u32, u32) {
    let cal = ex_pim::CalendarItem::from_props(&item.props);
    let (Some(start), Some(end)) = (cal.start, cal.end) else { return (0, 0) };
    let Ok((_, entries)) = ex_assist::calendar::entries(ctx.store(), ctx.aid()).await else { return (0, 0) };
    let (mut conflicts, mut adjacent) = (0, 0);
    for e in entries {
        if e.item.id == item.id || e.cal.uid == cal.uid {
            continue;
        }
        let (Some(s), Some(t)) = (e.cal.start, e.cal.end) else { continue };
        if s == end || t == start {
            adjacent += 1;
        } else if s <= end && t >= start {
            conflicts += 1;
        }
    }
    (conflicts, adjacent)
}

/// The elements of `MeetingMessageType` and its request / response / cancellation types, in the order of the schemas.
async fn write_meeting(ctx: &Ctx, o: &mut Out, item: &Item, info: &ex_assist::MeetingInfo, shape: &Shape) {
    let class = item.item_class.to_ascii_lowercase();
    let request = class.starts_with("ipm.schedule.meeting.request");
    let response = class.starts_with("ipm.schedule.meeting.resp");
    let cancellation = class.starts_with("ipm.schedule.meeting.canceled");
    let me = ctx.acct.primary_address.clone();
    let mine = info.organizer.eq_ignore_ascii_case(&me);
    // Lab: the FindItem rows of the meeting messages hold none of the members that need the calendar item (its id,
    // `IsDelegated`, `IsOutOfDate`, `IsOrganizer`, `ResponseType`), nor the request type, the attendee lists and the counts.
    let row_only = shape.bag;
    // The id and change key of the calendar item the message is correlated to.
    if shape.has("meeting:associatedcalendaritemid", false)
        && !row_only
        && let Some(cal) = associated_item(ctx, info).await
    {
        write_item_id(ctx, o, "t:AssociatedCalendarItemId", &cal);
    }
    if shape.has("meeting:isdelegated", false) && !row_only {
        o.bool_el("t:IsDelegated", info.represents.is_some());
    }
    if shape.has("meeting:isoutofdate", false) && !row_only {
        o.bool_el("t:IsOutOfDate", info.out_of_date);
    }
    if shape.has("meeting:hasbeenprocessed", false) {
        o.bool_el("t:HasBeenProcessed", info.calendar_processed);
    }
    // Lab: a request nobody answered reads `NoResponseReceived`; a cancellation holds no response status.
    if shape.has("meeting:responsetype", false) && !(row_only && !response) {
        let name = match info.response_status {
            Some(3) => Some("Accept"),
            Some(4) => Some("Decline"),
            Some(2) => Some("Tentative"),
            _ if request => Some("NoResponseReceived"),
            _ if cancellation => None,
            _ => Some("Unknown"),
        };
        if let Some(n) = name {
            o.el("t:ResponseType", n);
        }
    }
    if shape.has("calendar:uid", false)
        && let Ok(g) = ex_cal::goid::GlobalObjectId::from_base64(&info.global_object_id)
    {
        o.el("t:UID", &g.uid());
    }
    if shape.has("calendar:datetimestamp", false) {
        o.el("t:DateTimeStamp", &iso(item.sent_at.unwrap_or(item.received_at)));
    }
    if shape.has("calendar:isorganizer", false) && !row_only {
        // Lab: the answer to a meeting reaches its organizer.
        o.bool_el("t:IsOrganizer", mine || response);
    }
    if !(request || response || cancellation) {
        return;
    }
    let zone = associated_item(ctx, info).await.and_then(|c| c.props.get("StartTimeZone").and_then(Value::as_str).map(str::to_owned)).unwrap_or_else(|| "UTC".into());
    if request {
        if (shape.has("meetingrequest:meetingrequesttype", false) || shape.has("meeting:meetingrequesttype", false)) && !row_only {
            let t = info.meeting_type;
            o.el(
                "t:MeetingRequestType",
                if t & 0x8_0000 != 0 {
                    "Outdated"
                } else if t & 0x10_0000 != 0 {
                    "PrincipalWantsCopy"
                } else if t & 0x4_0000 != 0 {
                    "SilentUpdate"
                } else if t & 0x2_0000 != 0 {
                    "InformationalUpdate"
                } else if t & 0x1_0000 != 0 {
                    "FullUpdate"
                } else {
                    "NewMeetingRequest"
                },
            );
        }
        if shape.has("meetingrequest:intendedfreebusystatus", false) || shape.has("meeting:intendedfreebusystatus", false) {
            o.el("t:IntendedFreeBusyStatus", "Busy");
        }
    }
    if shape.has("calendar:start", false)
        && let Some(s) = info.start_whole
    {
        o.el("t:Start", &ctx.tz.xsd(s));
    }
    if shape.has("calendar:end", false)
        && let Some(e) = info.end_whole
    {
        o.el("t:End", &ctx.tz.xsd(e));
    }
    if request {
        // Lab: the request holds no all-day flag for an ordinary meeting and never a busy status of its own.
        if info.is_all_day && shape.has("calendar:isalldayevent", false) {
            o.bool_el("t:IsAllDayEvent", true);
        }
    }
    if shape.has("calendar:location", false) && !info.location.is_empty() {
        o.el("t:Location", &info.location);
    }
    if request {
        if shape.has("calendar:ismeeting", false) {
            o.bool_el("t:IsMeeting", true);
        }
        if shape.has("calendar:iscancelled", false) {
            o.bool_el("t:IsCancelled", false);
        }
        if shape.has("calendar:isrecurring", false) {
            o.bool_el("t:IsRecurring", info.is_recurring);
        }
        if shape.has("calendar:meetingrequestwassent", false) {
            o.bool_el("t:MeetingRequestWasSent", true);
        }
    }
    if shape.has("calendar:calendaritemtype", false) {
        o.el("t:CalendarItemType", if info.is_recurring { "RecurringMaster" } else { "Single" });
    }
    if request {
        if shape.has("calendar:organizer", false) && !info.organizer.is_empty() {
            let given = associated_item(ctx, info).await.map(|c| ex_pim::CalendarItem::from_props(&c.props)).and_then(|c| c.organizer).map(|p| p.name).unwrap_or_default();
            let mut org = person_json(ctx, &info.organizer, &given).await;
            // Lab: a FindItem row names the organizer by its directory entry (EX, legacy DN), a GetItem by the SMTP address.
            if shape.bag && let Ok(Some(a)) = ctx.store().account_by_address(&info.organizer).await {
                org = json!({"name": org.get("name").cloned().unwrap_or(json!("")), "email": ex_core::ids::legacy_dn(&a.primary_address).to_ascii_uppercase(), "routing": "EX", "type": "OneOff"});
            }
            props::write_prop(o, "Organizer", props::K::Person, &org, &ctx.tz);
        }
        let want = [("RequiredAttendees", ex_pim::AttendeeKind::Required), ("OptionalAttendees", ex_pim::AttendeeKind::Optional), ("Resources", ex_pim::AttendeeKind::Resource)];
        if !row_only && want.iter().any(|(n, _)| shape.has(&format!("calendar:{}", n.to_ascii_lowercase()), false)) {
            // The organizer is an attendee of its own meeting (the first required one); a request names every
            // attendee as not having answered (`ResponseType` Unknown).
            let cal = associated_item(ctx, info).await.map(|c| ex_pim::CalendarItem::from_props(&c.props));
            let mut lists: [Vec<Value>; 3] = [vec![], vec![], vec![]];
            if !info.organizer.is_empty() {
                let mut v = person_json(ctx, &info.organizer, "").await;
                v["response"] = json!("Unknown");
                lists[0].push(v);
            }
            for a in cal.iter().flat_map(|c| c.attendees.iter()) {
                if a.email.eq_ignore_ascii_case(&info.organizer) {
                    continue;
                }
                let mut v = person_json(ctx, &a.email, &a.name).await;
                v["response"] = json!("Unknown");
                let slot = want.iter().position(|(_, k)| *k == a.kind).unwrap_or(0);
                lists[slot].push(v);
            }
            for ((name, _), list) in want.iter().zip(lists) {
                if shape.has(&format!("calendar:{}", name.to_ascii_lowercase()), false) {
                    props::write_prop(o, name, props::K::Attendees, &Value::Array(list), &ctx.tz);
                }
            }
        }
        let counts = !row_only && (shape.has("calendar:conflictingmeetingcount", false) || shape.has("calendar:adjacentmeetingcount", false));
        if counts {
            let (conflicts, adjacent) = adjacent_and_conflicting(ctx, info).await;
            if shape.has("calendar:conflictingmeetingcount", false) {
                o.el("t:ConflictingMeetingCount", &conflicts.to_string());
            }
            if shape.has("calendar:adjacentmeetingcount", false) {
                o.el("t:AdjacentMeetingCount", &adjacent.to_string());
            }
        }
        if shape.has("calendar:duration", false)
            && let (Some(s), Some(e)) = (info.start_whole, info.end_whole)
        {
            o.el("t:Duration", &xs_duration(e - s));
        }
        if shape.has("calendar:timezone", false) {
            if zone.eq_ignore_ascii_case("UTC") {
                o.el("t:TimeZone", &zone);
            } else {
                o.el("t:TimeZone", &crate::tzdef::id_and_name(&zone).1);
            }
        }
        if shape.has("calendar:appointmentsequencenumber", false) {
            o.el("t:AppointmentSequenceNumber", &info.appointment_sequence.to_string());
        }
        if shape.has("calendar:appointmentstate", false) {
            o.el("t:AppointmentState", "3");
        }
        // Lab: the zone definitions come only when asked for one by one.
        for (name, uri) in [("StartTimeZone", "calendar:starttimezone"), ("EndTimeZone", "calendar:endtimezone")] {
            if shape.explicit(uri) {
                crate::tzdef::write_definition(o, name, &zone, None);
            }
        }
        if shape.has("calendar:isonlinemeeting", false) {
            o.bool_el("t:IsOnlineMeeting", false);
        }
        if request && ctx.ver >= crate::Ver::EXCHANGE2012 && shape.explicit("meetingrequest:changehighlights") && !row_only {
            o.start("t:ChangeHighlights", &[]);
            o.bool_el("t:HasLocationChanged", false);
            o.bool_el("t:HasStartTimeChanged", false);
            o.bool_el("t:HasEndTimeChanged", false);
            o.end("t:ChangeHighlights");
        }
        let utc =zone.eq_ignore_ascii_case("UTC");
        let wall = |t: DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
        if shape.has("calendar:startwallclock", false)
            && let Some(s) = info.start_whole
        {
            o.el("t:StartWallClock", &wall(s));
        }
        if shape.has("calendar:endwallclock", false)
            && let Some(e) = info.end_whole
        {
            o.el("t:EndWallClock", &wall(e));
        }
        let zone_id = if utc { "tzone://Microsoft/Utc".to_owned() } else { crate::tzdef::id_and_name(&zone).0 };
        if shape.has("calendar:starttimezoneid", false) {
            o.el("t:StartTimeZoneId", &zone_id);
        }
        if shape.has("calendar:endtimezoneid", false) {
            o.el("t:EndTimeZoneId", &zone_id);
        }
    }
    if response && info.counter_proposal {
        if shape.has("meeting:proposedstart", false)
            && let Some(s) = info.proposed_start
        {
            o.el("t:ProposedStart", &ctx.tz.xsd(s));
        }
        if shape.has("meeting:proposedend", false)
            && let Some(e) = info.proposed_end
        {
            o.el("t:ProposedEnd", &ctx.tz.xsd(e));
        }
    }
}

/// The subject a meeting message's conversation topic is made from.
fn meeting_topic_subject(item: &Item) -> &str {
    let c = item.item_class.to_ascii_lowercase();
    let prefixes: &[&str] = if c.starts_with("ipm.schedule.meeting.resp") {
        &["Accepted: ", "Declined: ", "Tentative: ", "Tentatively accepted: "]
    } else if c.starts_with("ipm.schedule.meeting.canceled") {
        &["Canceled: ", "Cancelled: "]
    } else {
        &[]
    };
    prefixes.iter().find_map(|p| item.subject.strip_prefix(p)).unwrap_or(&item.subject)
}

fn sensitivity_name(s: Option<&str>) -> &'static str {
    match s.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("personal") => "Personal",
        Some("private") => "Private",
        Some("company-confidential" | "confidential") => "Confidential",
        _ => "Normal",
    }
}

/// The HTML of an item's `NormalizedBody` for a body stored as text or HTML.
// Lab: a text body is wrapped in the document of the editor's defaults (`<div><font size="2"><span style="font-size:10pt;">`);
// an empty one is a non-breaking space; a line break is `<br>` followed by the break.
fn normalized_html(body: &str, stored: &str) -> String {
    let inner = if body.is_empty() {
        "&nbsp;".to_owned()
    } else if stored.eq_ignore_ascii_case("html") {
        let lower = body.to_ascii_lowercase();
        let from = lower.find("<body").and_then(|i| lower[i..].find('>').map(|j| i + j + 1)).unwrap_or(0);
        let to = lower.rfind("</body>").filter(|t| *t >= from).unwrap_or(body.len());
        body[from..to].to_owned()
    } else {
        let esc = body.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        esc.replace("\r\n", "\n").replace('\n', "<br>\r\n\r\n")
    };
    format!("<div>\r\n<div><font size=\"2\"><span style=\"font-size:10pt;\">{inner}</span></font></div>\r\n</div>\r\n")
}

/// A calendar item is exported as iCalendar
/// (`CalendarItemBase.ExportAsICAL` -> `CalendarDocument.ItemToICal`), a contact as vCard
/// (`Contact.ExportVCard` -> `OutboundVCardConverter`). Messages carry their stored MIME (see `write_message`);
/// the other item types are converted by `ItemConversion.ConvertItemToMime`, which exmail does not model.
fn item_mime_content(item: &Item, kind: ItemKind, modified: Option<DateTime<Utc>>) -> Option<Vec<u8>> {
    match kind {
        ItemKind::Contact => Some(contact_vcard(&item.props, &item.subject).into_bytes()),
        ItemKind::Calendar => {
            let mut c = ex_pim::CalendarItem::from_props(&item.props);
            c.last_modified = modified;
            let mut opts = ex_cal::ical::ExportOptions::new(Utc::now());
            opts.method = None;
            // Exchange writes Windows `TZID` names with the embedded VTIMEZONE components.
            opts.tzid_style = ex_cal::ical::TzidStyle::Windows;
            Some(ex_cal::ical::calendar_from_item(&c, &opts).to_text().into_bytes())
        }
        _ => None,
    }
}

/// vCard text: `\\`, CR LF, `;` and `,` are escaped (RFC 2426).
fn vcard_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\r' => {}
            '\n' => out.push_str("\\n"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            c => out.push(c),
        }
    }
    out
}

/// A vCard 3.0 of a contact, the shape `OutboundVCardConverter` writes for `MimeContent`.
fn contact_vcard(props: &Value, subject: &str) -> String {
    use std::fmt::Write as _;
    let c = ex_pim::Contact::from_props(props);
    let mut v = String::from("BEGIN:VCARD\r\nVERSION:3.0\r\n");
    let _ = write!(v, "N:{};{};{};{};{}\r\n", vcard_escape(&c.surname), vcard_escape(&c.given_name), vcard_escape(&c.middle_name), vcard_escape(&c.prefix), vcard_escape(&c.suffix));
    let display = if c.display_name.is_empty() { if c.file_as.is_empty() { subject } else { &c.file_as } } else { &c.display_name };
    let _ = write!(v, "FN:{}\r\n", vcard_escape(display));
    if !c.company_name.is_empty() || !c.department.is_empty() {
        let _ = write!(v, "ORG:{};{}\r\n", vcard_escape(&c.company_name), vcard_escape(&c.department));
    }
    if !c.job_title.is_empty() {
        let _ = write!(v, "TITLE:{}\r\n", vcard_escape(&c.job_title));
    }
    for email in c.emails.values().filter(|e| !e.is_empty()) {
        let _ = write!(v, "EMAIL;TYPE=INTERNET:{}\r\n", vcard_escape(email));
    }
    for (key, phone) in &c.phones {
        let kind = match key.as_str() {
            "BusinessPhone" => "WORK,VOICE",
            "BusinessFax" => "WORK,FAX",
            "HomePhone" => "HOME,VOICE",
            "MobilePhone" => "CELL,VOICE",
            "Pager" => "PAGER",
            _ => "VOICE",
        };
        let _ = write!(v, "TEL;TYPE={kind}:{}\r\n", vcard_escape(phone));
    }
    if let Some(a) = c.addresses.get("Business") {
        let _ = write!(
            v,
            "ADR;TYPE=WORK:;;{};{};{};{};{}\r\n",
            vcard_escape(&a.street),
            vcard_escape(&a.city),
            vcard_escape(&a.state),
            vcard_escape(&a.postal_code),
            vcard_escape(&a.country)
        );
    }
    if !c.web_page.is_empty() {
        let _ = write!(v, "URL:{}\r\n", vcard_escape(&c.web_page));
    }
    if let Some(b) = c.birthday {
        let _ = write!(v, "BDAY:{}\r\n", b.format("%Y-%m-%d"));
    }
    if let Some(body) = c.body.as_ref().filter(|b| !b.text.is_empty()) {
        let _ = write!(v, "NOTE:{}\r\n", vcard_escape(&body.text));
    }
    v.push_str("END:VCARD\r\n");
    v
}

/// Calendar items, contacts, tasks and other non-MIME items (props based).
///
/// The members and their order follow the live server: the item block of `ItemSchema` (also written for messages), then the
/// members of the type (`CalendarItemSchema`, `ContactSchema`, `TaskSchema`). The Default shape is the list of the type's
/// `Shape` class (`CalendarItemShape`, `ContactShape`, `TaskShape`): it has no ItemClass, Size or (for contacts) Subject.
async fn write_other(ctx: &Ctx, o: &mut Out, item: &Item, shape: &Shape, kind: ItemKind, eff: Option<(u32, bool)>) -> R<()> {
    let item_modified = if shape.has("item:lastmodifiedtime", false) { ctx.store().item_times(ctx.aid(), item.id).await.ok().map(|t| t.modified) } else { None };
    let view = props::view(item);
    let mime_modified = if kind == ItemKind::Calendar && (shape.mime || shape.explicit("item:mimecontentutf8")) {
        match item_modified {
            Some(t) => Some(t),
            None => ctx.store().item_times(ctx.aid(), item.id).await.ok().map(|t| t.modified),
        }
    } else {
        None
    };
    let p: &Value = &view;
    let (cal, contact, task) = (kind == ItemKind::Calendar, kind == ItemKind::Contact, kind == ItemKind::Task);
    let (def_table, defaults): (&[(&str, props::K)], &[&str]) = match kind {
        ItemKind::Calendar => (
            props::CAL,
            &[
                "Start", "End", "OriginalStart", "LegacyFreeBusyStatus", "Location", "CalendarItemType", "Organizer", "RequiredAttendees",
                "OptionalAttendees", "Resources", "AllowNewTimeProposal",
            ],
        ),
        ItemKind::Contact => (
            props::CONTACT,
            &[
                "FileAs", "DisplayName", "GivenName", "MiddleName", "Nickname", "CompanyName", "EmailAddresses", "PhysicalAddresses",
                "PhoneNumbers", "Department", "ImAddresses", "JobTitle", "OfficeLocation", "Surname", "Initials",
                "AssistantName", "Birthday", "BusinessHomePage", "Manager", "Profession", "SpouseName",
            ],
        ),
        ItemKind::Task => (props::TASK, &["DueDate", "PercentComplete", "StartDate", "Status"]),
        _ => (&[], &[]),
    };
    let prefix = match kind {
        ItemKind::Calendar => "calendar",
        ItemKind::Task => "task",
        _ => "contacts",
    };
    if shape.mime
        && let Some(bytes) = item_mime_content(item, kind, mime_modified)
    {
        o.el_attrs("t:MimeContent", &[("CharacterSet", "UTF-8")], &B64.encode(bytes));
    }
    write_item_id(ctx, o, "t:ItemId", item);
    if shape.has("item:parentfolderid", false) {
        write_parent_id(ctx, o, item.folder_id);
    }
    if shape.has("item:itemclass", false) {
        o.el("t:ItemClass", &item.item_class);
    }
    if shape.has("item:subject", !contact) {
        o.el("t:Subject", &item.subject);
    }
    if shape.has("item:sensitivity", false) {
        o.el("t:Sensitivity", p.get("Sensitivity").and_then(Value::as_str).unwrap_or("Normal"));
    }
    // An appointment, contact and task always has a body, an empty one included.
    let body_text = p.get("Body").and_then(Value::as_str).or(if kind != ItemKind::Other { Some("") } else { None });
    if shape.has("item:body", false)
        && let Some(b) = body_text
    {
        // The body is answered in the requested `BodyType` (a text body converts to HTML and back).
        let stored = p.get("BodyType").and_then(Value::as_str).unwrap_or("Text");
        let (kind, text) = match (shape.body, stored) {
            (BodyPref::Html, "Text") => ("HTML", mime::text_to_html(b)),
            (BodyPref::Text, "HTML") => ("Text", mime::html_to_text(b)),
            _ => (stored, b.to_owned()),
        };
        o.el_attrs("t:Body", &[("BodyType", kind), ("IsTruncated", "false")], &text);
    }
    let pim_atts = props::pim_attachments(&item.item_class, &item.props);
    if shape.has("item:attachments", true) && !pim_atts.is_empty() {
        write_pim_attachments(ctx, o, item, &pim_atts);
    }
    if shape.has("item:datetimereceived", false) {
        o.el("t:DateTimeReceived", &ctx.tz.xsd(item.received_at));
    }
    if shape.has("item:size", false) {
        o.el("t:Size", &stored_size(ctx, item).await.to_string());
    }
    // Lab: the Default shape of a task has no categories (`TaskShape.defaultProperties`).
    if shape.has("item:categories", !task) {
        write_categories(o, &visible_categories(item));
    }
    if shape.has("item:importance", false) {
        o.el("t:Importance", p.get("Importance").and_then(Value::as_str).unwrap_or("Normal"));
    }
    // Lab: the submit state of an item that was never sent; a contact is saved with the unsent bit (IsDraft).
    if shape.has("item:issubmitted", false) {
        o.bool_el("t:IsSubmitted", false);
    }
    if shape.has("item:isdraft", false) {
        o.bool_el("t:IsDraft", contact);
    }
    if shape.has("item:isfromme", false) {
        o.bool_el("t:IsFromMe", false);
    }
    if shape.has("item:isresend", false) {
        o.bool_el("t:IsResend", false);
    }
    if shape.has("item:isunmodified", false) {
        o.bool_el("t:IsUnmodified", false);
    }
    if shape.has("item:datetimesent", false) {
        o.el("t:DateTimeSent", &ctx.tz.xsd(item.received_at));
    }
    if shape.has("item:datetimecreated", false) {
        o.el("t:DateTimeCreated", &ctx.tz.xsd(item.received_at));
    }
    // An appointment can be forwarded; a property-bag read cannot return it.
    if cal && shape.has_bag("item:responseobjects", !shape.bag, shape.bag) {
        o.start("t:ResponseObjects", &[]);
        o.empty("t:ForwardItem", &[]);
        o.end("t:ResponseObjects");
    }
    // Lab: an appointment always has a reminder; the other types carry the members only when it is set.
    let reminder = p.get("ReminderIsSet").and_then(Value::as_bool).unwrap_or(false);
    // Lab: a completed task writes ReminderIsSet false (`Task.SetStatusCompletedAsSingle`), with the time it had.
    if cal || reminder || (task && p.get("ReminderIsSet").is_some()) {
        if shape.has("item:reminderdueby", false)
            && let Some(d) = p.get("ReminderDueBy").and_then(Value::as_str)
        {
            o.el("t:ReminderDueBy", &ctx.tz.xsd_text(d));
        }
        if shape.has("item:reminderisset", false) {
            o.bool_el("t:ReminderIsSet", reminder);
        }
        if shape.has("item:remindernexttime", false)
            && let Some(d) = p.get("ReminderDueBy").and_then(Value::as_str)
        {
            o.el("t:ReminderNextTime", &ctx.tz.xsd_text(d));
        }
        if shape.has("item:reminderminutesbeforestart", false)
            && let Some(m) = p.get("ReminderMinutesBeforeStart").and_then(Value::as_i64).or(if cal { Some(15) } else if task && reminder { Some(0) } else { None })
        {
            o.el("t:ReminderMinutesBeforeStart", &m.to_string());
        }
    }
    // Lab: DisplayCc and DisplayTo are written (empty) for every item type.
    if shape.has("item:displaycc", false) {
        o.el("t:DisplayCc", "");
    }
    if shape.has("item:displayto", false) {
        o.el("t:DisplayTo", "");
    }
    // Lab: asking for the Attachments of an appointment, contact or task answers HasAttachments only for an item that has some.
    if shape.has("item:hasattachments", true) || (shape.explicit("item:attachments") && !shape.bag && !pim_atts.is_empty()) {
        o.bool_el("t:HasAttachments", !pim_atts.is_empty());
    }
    // PidTagNativeBody of an appointment: 0 without a body, 1 plain text, 2 rich text, 3 HTML.
    let native = cal.then(|| match (p.get("Body").and_then(Value::as_str), p.get("BodyType").and_then(Value::as_str)) {
        // Lab: a meeting that was received keeps the sender's rich text body (2).
        _ if p.get("is_received").and_then(Value::as_bool) == Some(true) => 2,
        (None | Some(""), _) => 0,
        (_, Some("HTML")) => 3,
        _ => 1,
    });
    write_ext_props(ctx, o, shape, item, &ExtState { native_body: native, ..ExtState::default() }).await?;
    if shape.has("item:culture", contact) {
        o.el("t:Culture", "en-US");
    }
    if let Some((r, vp)) = eff {
        effective_rights(o, r, vp);
    }
    if shape.has("item:lastmodifiedname", false) {
        o.el("t:LastModifiedName", &ctx.acct.display_name);
    }
    if shape.has("item:lastmodifiedtime", false) {
        o.el("t:LastModifiedTime", &ctx.tz.xsd(item_modified.unwrap_or(item.received_at)));
    }
    if shape.has("item:isassociated", cal) {
        o.bool_el("t:IsAssociated", false);
    }
    if shape.has("item:webclientreadformquerystring", false) {
        o.el("t:WebClientReadFormQueryString", &web_client_query(ctx, item, kind));
    }
    // The conversation of an appointment is the one of its subject.
    if shape.has("item:conversationid", false) {
        write_conversation_id(ctx, o, "t:ConversationId", item);
    }
    // Lab: the unique body of a contact or task is its body as the editor's HTML (an appointment has none).
    if shape.explicit("item:uniquebody") && (contact || task) {
        let stored = p.get("BodyType").and_then(Value::as_str).unwrap_or("Text");
        let text = p.get("Body").and_then(Value::as_str).unwrap_or("");
        let html = format!("<html><body>{}</body></html>", if text.is_empty() { String::new() } else { normalized_html(text, stored) });
        o.el_attrs("t:UniqueBody", &[("BodyType", "HTML"), ("IsTruncated", "false")], &html);
    }
    if shape.has("item:flag", false) {
        o.start("t:Flag", &[]);
        // Lab: the completed copy a recurring task leaves behind is not flagged complete.
        if task && p.get("IsComplete").and_then(Value::as_bool) == Some(true) && p.get("FlagStatus").and_then(Value::as_str) != Some("NotFlagged") {
            o.el("t:FlagStatus", "Complete");
            if let Some(d) = p.get("CompleteDate").and_then(Value::as_str) {
                o.el("t:CompleteDate", &ctx.tz.xsd_text(d));
            }
        } else {
            let info = ctx.store().follow_up_info(ctx.aid(), item).await;
            write_flag_members(ctx, o, &info);
        }
        o.end("t:Flag");
    }
    if shape.has("item:storeentryid", false) {
        o.el("t:StoreEntryId", &B64.encode(store_entry_id(ctx)));
    }
    if shape.has("item:instancekey", false) {
        o.el("t:InstanceKey", &B64.encode(instance_key(item)));
    }
    // Lab: the normalized body of an appointment, contact or task is always HTML.
    if shape.has("item:normalizedbody", false) && kind != ItemKind::Other {
        let stored = p.get("BodyType").and_then(Value::as_str).unwrap_or("Text");
        o.el_attrs("t:NormalizedBody", &[("BodyType", "HTML"), ("IsTruncated", "false")], &normalized_html(p.get("Body").and_then(Value::as_str).unwrap_or(""), stored));
    }
    if !shape.bag && shape.has("item:entityextractionresult", false) {
        o.empty("t:EntityExtractionResult", &[]);
    }
    crate::ops::retention_tag::write_item(ctx, item.id, o, shape).await?;
    // Preview (the start of the body text) is a member only a request names (AllProperties leaves it out).
    if shape.has("item:preview", false) {
        let body = ex_pim::Body { kind: if p.get("BodyType").and_then(Value::as_str) == Some("HTML") { ex_pim::BodyKind::Html } else { ex_pim::BodyKind::Text }, text: p.get("Body").and_then(Value::as_str).unwrap_or("").to_owned() };
        o.el("t:Preview", &body.as_plain().chars().take(255).collect::<String>());
    }
    {
        let stored_html = p.get("BodyType").and_then(Value::as_str) == Some("HTML");
        let raw_body = p.get("Body").and_then(Value::as_str).unwrap_or("");
        let text = if stored_html { mime::html_to_text(raw_body) } else { raw_body.to_owned() };
        let mime_utf8 = shape.explicit("item:mimecontentutf8").then(|| item_mime_content(item, kind, mime_modified)).flatten();
        // Lab: asking an appointment for its ConversationThreadId in a single-item read is an internal error; the other types
        // and every property-bag row answer it.
        write_after_preview(ctx, o, item, shape, kind.ne(&ItemKind::Other).then_some(text.as_str()), mime_utf8.as_deref(), !(cal && !shape.bag));
    }
    // Type specific fields in table order, with defaults for the values clients rely on.
    let mut merged = p.clone();
    let m = merged.as_object_mut().expect("props is an object");
    if cal {
        let location = p.get("Location").and_then(Value::as_str).unwrap_or_default().to_owned();
        m.insert("EnhancedLocation".into(), Value::String(location));
        let occurrence = item.props.get(props::OCCURRENCE_KEY).and_then(|v| v.get("type")).and_then(Value::as_str);
        m.entry("CalendarItemType").or_insert_with(|| {
            Value::String(occurrence.unwrap_or(if p.get("Recurrence").is_some() { "RecurringMaster" } else { "Single" }).into())
        });
        if let Some(t) = props::occurrence_start(item).and_then(|t| chrono::DateTime::from_timestamp(t, 0)) {
            m.insert("OriginalStart".into(), Value::String(props::fmt_dt(t)));
        }
        m.entry("LegacyFreeBusyStatus").or_insert_with(|| Value::String("Busy".into()));
        m.entry("IsAllDayEvent").or_insert(Value::Bool(false));
        m.entry("IsMeeting").or_insert(Value::Bool(false));
        m.entry("IsCancelled").or_insert(Value::Bool(false));
        m.entry("IsRecurring").or_insert(Value::Bool(p.get("Recurrence").is_some()));
        m.entry("IsResponseRequested").or_insert(Value::Bool(true));
        calendar_members(ctx, item, shape, m, &view).await;
        if !shape.bag {
            if shape.explicit("calendar:conflictingmeetingcount") || shape.explicit("calendar:adjacentmeetingcount") {
                let (conflicts, adjacent) = adjacent_and_conflicting_of(ctx, item).await;
                m.insert("ConflictingMeetingCount".into(), json!(conflicts));
                m.insert("AdjacentMeetingCount".into(), json!(adjacent));
            }
            if shape.explicit("meetingrequest:intendedfreebusystatus") {
                m.entry("IntendedFreeBusyStatus").or_insert(json!("NoData"));
            }
        }
        // Lab: an appointment without a time zone of its own is in UTC (the definition is written when asked for).
        // AllProperties leaves them out for such an item.
        if shape.explicit("calendar:starttimezone") {
            m.entry("StartTimeZone").or_insert(json!("UTC"));
        }
        if shape.explicit("calendar:endtimezone") {
            m.entry("EndTimeZone").or_insert(json!("UTC"));
        }
    }
    if task {
        // Lab: TaskSchema.ChangeCount (the number of changes of the task; one for a task as created).
        m.entry("ChangeCount").or_insert(json!(1));
        // The time of the reminder when it is set, else the due date, else the
        // creation time.
        let set = p.get("ReminderIsSet").and_then(Value::as_bool) == Some(true);
        let doit = if set { p.get("ReminderDueBy").cloned() } else { None }.or_else(|| p.get("DueDate").cloned()).unwrap_or_else(|| json!(iso(item.received_at)));
        // Lab: a task saved through EWS holds no DoItTime (the property rule runs for the OWA task form only), not even when
        // `task:DoItTime` is asked for.
        if ctx.owa {
            m.insert("DoItTime".into(), doit);
        }
    }
    if contact {
        let mut indexed_dicts: Vec<&str> = Vec::new();
        // Lab: a property-bag read (FindItem) answers the name and file-as of a contact even when they are empty.
        if shape.bag {
            for k in ["DisplayName", "FileAs"] {
                m.entry(k).or_insert(json!(""));
            }
        }
        if !shape.bag
            && let Some(Value::Object(emails)) = m.get_mut("EmailAddresses")
        {
            for v in emails.values_mut() {
                if let Some(a) = v.as_str().map(str::to_owned) {
                    *v = json!({"Address": a});
                }
            }
        }
        // `IndexedFieldURI`: only the entries asked for of a dictionary the request does not name as a whole (lab).
        for (name, dict) in [("EmailAddresses", "contacts:emailaddress"), ("PhoneNumbers", "contacts:phonenumber"), ("ImAddresses", "contacts:imaddress")] {
            let keys = shape.indexes(dict);
            if keys.is_empty() || shape.explicit(&format!("contacts:{}", name.to_ascii_lowercase())) {
                continue;
            }
            if let Some(Value::Object(entries)) = m.get_mut(name) {
                entries.retain(|k, _| keys.iter().any(|x| x.eq_ignore_ascii_case(k)));
                if entries.is_empty() {
                    m.remove(name);
                } else {
                    indexed_dicts.push(name);
                }
            }
        }
        // Lab: a contact saved with a FileAs of its own has FileAsMapping None.
        if p.get("FileAs").and_then(Value::as_str).is_some_and(|f| !f.is_empty()) {
            m.entry("FileAsMapping").or_insert(json!("None"));
        }
        let has_picture = pim_atts.iter().any(|(_, photo)| *photo);
        let want = |n: &str| {
            let uri = format!("{prefix}:{}", n.to_ascii_lowercase());
            if matches!(n, "EmailAddresses" | "PhoneNumbers" | "PhysicalAddresses" | "ImAddresses") {
                return indexed_dicts.contains(&n) || shape.has_from_base(&uri, defaults.contains(&n));
            }
            shape.has(&uri, defaults.contains(&n))
        };
        if shape.has("contacts:completename", true) {
            // CompleteName sits after the given name; write the fields before it, then it, then the rest.
            let split = def_table.iter().position(|(n, _)| *n == "CompanyName").unwrap_or(0);
            props::write_table(o, &def_table[..split], &merged, &want, &ctx.tz);
            props::write_complete_name(o, &merged);
            props::write_table(o, &def_table[split..], &merged, &want, &ctx.tz);
        } else {
            props::write_table(o, def_table, &merged, &want, &ctx.tz);
        }
        if has_picture && shape.has("contacts:haspicture", false) {
            o.bool_el("t:HasPicture", true);
        }
        return Ok(());
    }
    if cal {
        // Schema order: Recurrence, FirstOccurrence ... DeletedOccurrences, then the time zones.
        let split = def_table.iter().position(|(n, _)| *n == "StartTimeZone").unwrap_or(def_table.len());
        // The meeting request's IntendedFreeBusyStatus is asked for as `meetingRequest:IntendedFreeBusyStatus`.
        let want = |n: &str| {
            let uri = if n == "IntendedFreeBusyStatus" { "meetingrequest:intendedfreebusystatus".to_owned() } else { format!("{prefix}:{}", n.to_ascii_lowercase()) };
            shape.has(&uri, defaults.contains(&n))
        };
        props::write_table(o, &def_table[..split], &merged, &want, &ctx.tz);
        let c = ex_pim::CalendarItem::from_props(&item.props);
        if c.recurrence.is_some() {
            write_series_occurrences(ctx, o, item, shape, &c);
        }
        props::write_table(o, &def_table[split..], &merged, &want, &ctx.tz);
        return Ok(());
    }
    if kind == ItemKind::Other && is_distlist(&item.item_class) {
        write_distlist(o, item, shape);
        return Ok(());
    }
    props::write_table(o, def_table, &merged, &|n| shape.has(&format!("{prefix}:{}", n.to_ascii_lowercase()), defaults.contains(&n)), &ctx.tz);
    Ok(())
}

pub fn is_distlist(class: &str) -> bool {
    class.to_ascii_lowercase().starts_with("ipm.distlist")
}

/// `t:DistributionList`: `DisplayName`, `FileAs`, `ContactSource` and `Members` (stored format: see `distlist`).
fn write_distlist(o: &mut Out, item: &Item, shape: &Shape) {
    let name = item.props.get("display_name").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(&item.subject);
    if shape.has("contacts:displayname", true) {
        o.el("t:DisplayName", name);
    }
    if shape.has("contacts:fileas", true) {
        o.el("t:FileAs", item.props.get("file_as").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(name));
    }
    // Lab: FindItem answers ContactSource (Store) for a list when asked.
    if shape.bag || shape.has("contacts:contactsource", false) {
        o.el("t:ContactSource", "Store");
    }
    if shape.has_bag("distributionlist:members", true, shape.bag) {
        let members = crate::distlist::members_of(&item.props);
        if !members.is_empty() {
            o.start("t:Members", &[]);
            for m in &members {
                o.start("t:Member", &[("Key", &m.key())]);
                o.start("t:Mailbox", &[]);
                o.el("t:Name", &m.name);
                o.el("t:EmailAddress", &m.email);
                o.el("t:RoutingType", &m.routing_type);
                o.el("t:MailboxType", &m.mailbox_type);
                o.end("t:Mailbox");
                o.el("t:Status", "Normal");
                o.end("t:Member");
            }
            o.end("t:Members");
        }
    }
}

/// The members of a calendar item the model does not store but Exchange computes (lab, AllProperties): the organizer of an
/// appointment nobody invited to is its owner, `MyResponseType` is then Organizer, and the times, duration and flags that
/// follow from the start, end and time zone.
async fn calendar_members(ctx: &Ctx, item: &Item, shape: &Shape, m: &mut serde_json::Map<String, Value>, view: &Value) {
    let me = ctx.acct.primary_address.clone();
    let organizer = view.get("Organizer").and_then(|o| o.get("email")).and_then(Value::as_str).filter(|e| !e.is_empty()).map(str::to_owned);
    let mine = organizer.as_deref().is_none_or(|e| e.eq_ignore_ascii_case(&me));
    if let Some(org) = view.get("Organizer").filter(|_| organizer.is_some()) {
        let mut org = org.clone();
        org["type"] = json!(mbox_type(ctx, organizer.as_deref().unwrap_or_default()));
        m.insert("Organizer".into(), org);
    }
    if organizer.is_none() {
        // Lab: a property-bag read (FindItem) names the organizer by its directory entry, a GetItem by the SMTP address.
        if shape.bag {
            m.insert("Organizer".into(), json!({"name": ctx.acct.display_name, "email": ex_core::ids::legacy_dn(&me).to_ascii_uppercase(), "routing": "EX", "type": "OneOff"}));
        } else {
            m.insert("Organizer".into(), json!({"name": ctx.acct.display_name, "email": me, "type": "Mailbox"}));
        }
    }
    if mine {
        m.entry("MyResponseType").or_insert(json!("Organizer"));
    }
    m.insert("IsOrganizer".into(), json!(mine));
    m.insert("DateTimeStamp".into(), json!(iso(item.received_at)));
    let (s, e) = (props::dt_prop(view, "Start"), props::dt_prop(view, "End"));
    if let (Some(s), Some(e)) = (s, e) {
        m.insert("Duration".into(), json!(xs_duration(e - s)));
    }
    let zone_id = view.get("StartTimeZone").and_then(Value::as_str).unwrap_or("UTC").to_owned();
    if zone_id.eq_ignore_ascii_case("UTC") {
        m.insert("TimeZone".into(), json!(zone_id));
    } else {
        let (start, name) = crate::tzdef::id_and_name(&zone_id);
        let end = view.get("EndTimeZone").and_then(Value::as_str).map_or_else(|| start.clone(), |z| crate::tzdef::id_and_name(z).0);
        m.insert("TimeZone".into(), json!(name));
        m.insert("StartTimeZoneId".into(), json!(start));
        m.insert("EndTimeZoneId".into(), json!(end));
    }
    m.insert("AppointmentState".into(), json!(
        i64::from(view.get("IsMeeting").and_then(Value::as_bool).unwrap_or(false))
            | if view.get("is_received").and_then(Value::as_bool) == Some(true) { 2 } else { 0 }
            | if view.get("IsCancelled").and_then(Value::as_bool).unwrap_or(false) { 4 } else { 0 }
    ));
    m.insert("IsOnlineMeeting".into(), json!(false));
    let zone = ex_cal::Zone::resolve(&zone_id);
    let wall = |t: Option<DateTime<Utc>>| t.map(|t| zone.as_ref().map_or(t.naive_utc(), |z| z.to_local(t)).format("%Y-%m-%dT%H:%M:%S").to_string());
    if let Some(w) = wall(s) {
        m.insert("StartWallClock".into(), json!(w));
    }
    if let Some(w) = wall(e) {
        m.insert("EndWallClock".into(), json!(w));
    }
    if zone_id.eq_ignore_ascii_case("UTC") {
        m.insert("StartTimeZoneId".into(), json!("tzone://Microsoft/Utc"));
        m.insert("EndTimeZoneId".into(), json!("tzone://Microsoft/Utc"));
    }
    m.insert("IntendedFreeBusyStatus".into(), json!("NoData"));
}

/// `System.Xml.XmlConvert.ToString(TimeSpan)`: `PT1H`, `P1D`, `P1DT2H30M`.
fn xs_duration(d: chrono::Duration) -> String {
    let neg = d < chrono::Duration::zero();
    let secs = d.num_seconds().unsigned_abs();
    let (days, h, m, s) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    let mut out = format!("{}P", if neg { "-" } else { "" });
    if days > 0 {
        out.push_str(&format!("{days}D"));
    }
    if h + m + s > 0 || days == 0 {
        out.push('T');
        if h > 0 {
            out.push_str(&format!("{h}H"));
        }
        if m > 0 {
            out.push_str(&format!("{m}M"));
        }
        if s > 0 || h + m == 0 {
            out.push_str(&format!("{s}S"));
        }
    }
    out
}

/// Parses a `t:Mailbox`-style recipient list (`ToRecipients` etc.) into people.
pub fn parse_recipients(n: &Node) -> Vec<Person> {
    n.children
        .iter()
        .filter_map(|c| {
            let mb = if c.name == "Mailbox" { c } else { c.t("Mailbox").unwrap_or(c) };
            let email = mb.t_text("EmailAddress")?.to_owned();
            if email.is_empty() {
                return None;
            }
            Some(Person { name: mb.t_text("Name").unwrap_or_default().to_owned(), email })
        })
        .collect()
}

// Small boxed futures keep the large render futures (and the stack of deep call chains) small.
pub(crate) fn last_verb_of<'a>(ctx: &'a Ctx, id: i64) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<i32>> + Send + 'a>> {
    Box::pin(async move { ctx.store().last_verb(ctx.aid(), id).await.ok().flatten().map(|(v, _)| v) })
}

/// The stored `PidTagOriginatorDeliveryReportRequested` of an item: `None` when the property is absent, else its value.
fn delivery_report_of<'a>(ctx: &'a Ctx, id: i64) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<bool>> + Send + 'a>> {
    Box::pin(async move {
        ctx.store()
            .item_overlay(ctx.aid(), id)
            .await
            .ok()?
            .into_iter()
            .find(|b| b.tag == crate::send::ORIGINATOR_DELIVERY_REPORT)
            .map(|b| b.value.first().is_some_and(|v| *v != 0))
    })
}

#[cfg(test)]
mod attachment_size_tests {
    use super::attachment_size;

    /// Values of `GetItem FullCalendarItem` of `tests/live/owa_compare_calendar.py` and of probe attachments on the lab.
    #[test]
    fn lab_sizes() {
        assert_eq!(attachment_size("note.txt", "text/plain", 5), 163);
        assert_eq!(attachment_size("note.txt", "text/plain", 0), 158);
        assert_eq!(attachment_size("note.txt", "text/plain", 6), 164);
        assert_eq!(attachment_size("note.txt", "text/html", 5), 161);
        assert_eq!(attachment_size("note.txt", "text/xml", 5), 159);
        assert_eq!(attachment_size("note.txt", "application/octet-stream", 5), 191);
        assert_eq!(attachment_size("n100.txt", "text/plain", 100), 258);
        assert_eq!(attachment_size("n100.txt", "text/plain", 200), 358);
        assert_eq!(attachment_size("a", "text/plain", 5), 113);
        assert_eq!(attachment_size("ab", "text/plain", 5), 119);
        assert_eq!(attachment_size("a.b", "text/plain", 5), 129);
        assert_eq!(attachment_size("a.b.c.d", "text/plain", 5), 153);
        assert_eq!(attachment_size("image.png", "text/plain", 5), 169);
        assert_eq!(attachment_size("note tx", "text/plain", 5), 151);
        assert_eq!(attachment_size("a+b", "text/plain", 5), 129);
    }
}

#[cfg(test)]
mod tnef_language_tests {
    use super::tnef_headers;

    fn lang(hs: &[(&str, &str)], languages: &[&str]) -> Vec<(String, String)> {
        let hs = hs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        let l: Vec<String> = languages.iter().map(|s| (*s).to_owned()).collect();
        tnef_headers(hs, Vec::new(), &l).into_iter().filter(|(k, _)| k.ends_with("-Language")).collect()
    }

    #[test]
    fn accept_language_is_the_messages_own_else_the_mailbox_cultures() {
        let own = lang(&[("Accept-Language", "fr-FR"), ("Content-Language", "fr-FR")], &["de-DE"]);
        assert_eq!(own, vec![("Accept-Language".into(), "fr-FR".into()), ("Content-Language".into(), "fr-FR".into())]);
        let mailbox = lang(&[], &["de-DE"]);
        assert_eq!(mailbox, vec![("Accept-Language".into(), "de-DE, en-US".into()), ("Content-Language".into(), "en-US".into())]);
        let fallback = lang(&[], &[]);
        assert_eq!(fallback[0].1, "en-US");
    }
}
