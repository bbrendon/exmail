//! Storage that exists for MAPI clients (and is generic enough for EWS extended properties later):
//!
//! * the per-mailbox named property map (`GUID + LID/name <-> 0x8000..0xFFFE`),
//! * the property overlay of items and folders: typed values that neither the MIME message nor the summary
//!   columns can hold, keyed by the 32-bit property tag,
//! * internal ("special") folders Outlook expects, created hidden so no other protocol lists them,
//! * message create/update calls that change class, MIME, summary, flags and overlay in one transaction,
//!   with one change number (modseq) and one change event.
//!
//! # Change numbers
//!
//! The mailbox `modseq` doubles as the MAPI change number (CN): it is allocated once per committed change,
//! strictly increasing, and stamped on the changed row (`item.modseq`, `folder.modseq`), with
//! `item.created_modseq` for "added". A change key is derived from it (replica GUID + CN) by the caller, so no
//! extra counters are stored. ICS (M3) additionally needs, per folder, the CNs of changes (the `modseq` of rows
//! plus `tombstone.modseq`), which this schema already has; what M3 adds is a per-client "given" idset kept
//! by the client in its state stream.

use crate::calendar_log::Trigger;
use crate::store::{
    Summary, add_tombstone, current_modseq, insert_folder_raw, next_modseq, orphan_candidates,
    take_uid,
};
use crate::{Error, Flags, Folder, Item, Result, Store};
use chrono::{DateTime, Utc};

use std::collections::HashMap;
use uuid::Uuid;

/// The name of a named property: a property set GUID plus a numeric id (LID) or a string.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NamedPropKey {
    Lid { guid: Uuid, lid: u32 },
    Name { guid: Uuid, name: String },
}

/// One overlay value: the property tag (`id << 16 | type`) and the MS-OXCDATA serialisation of the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropBlob {
    pub tag: u32,
    pub value: Vec<u8>,
}

/// Item, unread and size counts of a folder's FAI messages (binds: folder id, account id). Exchange keeps the count in
/// the folder row (`PropertySchemaPopulation`: AssociatedMessageCount64 is the Folder table's HiddenItemCount column), so
/// reading it costs nothing; a hierarchy download reads it for every folder (`IcsHierarchyDownloadContext.FolderChange`).
/// Counted here through the (folder_id, flags) index: `+account_id` keeps SQLite from walking every item of the
/// mailbox through an account_id index instead (0.6 s per folder in a 100 000 item mailbox).
pub const FAI_COUNTS_SQL: &str = "SELECT COUNT(*), COALESCE(SUM((flags & 1) = 0), 0), COALESCE(SUM(size), 0) FROM item \
     WHERE folder_id = ? AND +account_id = ? AND (flags & 64) != 0";

/// First property id of the named range.
pub const NAMED_ID_FIRST: u16 = 0x8000;
/// Last property id of the named range.
pub const NAMED_ID_LAST: u16 = 0xFFFE;

/// Internal folders, in creation order: `(special key, display name, folder class, parent)`. A parent that
/// starts with `@` is a well-known role (`@root`, `@msgfolderroot`), any other parent is a special key.
pub const SPECIAL_FOLDERS: &[(&str, &str, &str, &str)] = &[
    ("deferredaction", "Deferred Action", "", "@root"),
    ("spoolerqueue", "Spooler Queue", "", "@root"),
    ("commonviews", "Common Views", "", "@root"),
    ("finder", "Finder", "", "@root"),
    ("schedule", "Schedule", "", "@root"),
    ("views", "Views", "", "@root"),
    ("shortcuts", "Shortcuts", "", "@root"),
    // Exchange does not create "Reminders" and "To-Do Search" with a mailbox (lab: a fresh mailbox has neither); Outlook
    // creates them as search folders (CreateFolder type 2 + SetSearchCriteria).
    (
        "trackedmail",
        "Tracked Mail Processing",
        "IPF.Note",
        "@root",
    ),
    // Exchange does not create the Sync Issues tree (Sync Issues, Conflicts, Local Failures, Server Failures) either:
    // `DefaultFoldersCatalog` gives all four `FolderNoCreator.Instance` and no `CreateIfMissing`; Outlook creates them with
    // CreateFolder and records them in PidTagAdditionalRenEntryIds ([`Store::register_sync_issue_folders`]).
    (
        "convactionsettings",
        "Conversation Action Settings",
        "IPF.Configuration",
        "@msgfolderroot",
    ),
    // The Recoverable Items tree (the "dumpster"): hidden from every protocol but MAPI and EWS' distinguished
    // folders.
    ("recoverableitems", "Recoverable Items", "", "@root"),
    ("rdeletions", "Deletions", "", "recoverableitems"),
    ("rpurges", "Purges", "", "recoverableitems"),
    ("rversions", "Versions", "", "recoverableitems"),
    // The copy-on-write
    // session creates it with the rest of the tree (`DumpsterFolderHelper.CheckAndCreateFolder`: `dumpsterFoldersTypes` is Root, Deletions,
    // Versions, Purges, CalendarLogging, the order `COWSession` binds them in); lab: `Get-MailboxFolderStatistics` of a fresh mailbox lists it.
    (
        "rcalendarlogging",
        "Calendar Logging",
        "",
        "recoverableitems",
    ),
    // The people folders of an Exchange mailbox (lab: `GetFolder` of the distinguished folder names; the client reads their
    // ids from `SessionSettings.DefaultFolderIds`). Under Contacts: the Recipient Cache (`recipientcache`), the Skype for
    // Business lists (`quickcontacts`, `imcontactlist`, named by a GUID), Companies (`companycontacts`), the GAL and
    // organization contact caches and the conversation buddies. `ExternalContacts` is in the mailbox root folder; the
    // search folders (`relevantcontacts`, `allcontacts`, `mycontacts`, `favorites`, `fromfavoritesenders`,
    // `allpersonmetadata`) are in the root of the mailbox (the same level as Finder).
    (
        "recipientcache",
        "Recipient Cache",
        "IPF.Contact.RecipientCache",
        "@contacts",
    ),
    (
        "quickcontacts",
        "{06967759-274D-40B2-A3EB-D7F9E73727D7}",
        "IPF.Contact.MOC.QuickContacts",
        "@contacts",
    ),
    (
        "imcontactlist",
        "{A9E2BC46-B3A0-4243-B315-60D991004455}",
        "IPF.Contact.MOC.ImContactList",
        "@contacts",
    ),
    (
        "companycontacts",
        "Companies",
        "IPF.Contact.Company",
        "@contacts",
    ),
    (
        "galcontacts",
        "GAL Contacts",
        "IPF.Contact.GalContacts",
        "@contacts",
    ),
    (
        "orgcontacts",
        "Organizational Contacts",
        "IPF.Contact.OrganizationalContacts",
        "@contacts",
    ),
    (
        "peoplecentricconversationbuddies",
        "PeopleCentricConversation Buddies",
        "IPF.Contact.PeopleCentricConversationBuddies",
        "@contacts",
    ),
    (
        "externalcontacts",
        "ExternalContacts",
        "IPF.Contact",
        "@msgfolderroot",
    ),
    ("relevantcontacts", "RelevantContacts", "IPF.Note", "@root"),
    ("allcontacts", "AllContacts", "IPF.Note", "@root"),
    ("mycontacts", "My Contacts", "IPF.Note", "@root"),
    ("favorites", "Favorites", "IPF.Note", "@root"),
    ("fromfavoritesenders", "People I Know", "IPF.Note", "@root"),
    (
        "allpersonmetadata",
        "AllPersonMetadata",
        "IPF.Note",
        "@root",
    ),
    // Default folders Exchange creates for a mailbox (Microsoft.Exchange.Data.Storage.DefaultFoldersCatalog; the lab has them
    // once a client has logged on). `DefaultFolderCreator` sets a container class only when the catalog names one, so the
    // class of the non-IPM folders is empty.
    // Yammer*: `HiddenFolderCreator(Root)` (Root is the IPM subtree) sets `FolderSchema.IsHidden`; class `IPF` (lab).
    ("yammerroot", "Yammer Root", "IPF", "@msgfolderroot"),
    ("yammerinbound", "Inbound", "IPF", "yammerroot"),
    ("yammeroutbound", "Outbound", "IPF", "yammerroot"),
    ("yammerfeeds", "Feeds", "IPF", "yammerroot"),
    // Files: `FilesDefaultFolderCreator(Root)`, `StoreObjectType.FilesFolder` (class `IPF.Files`, lab).
    ("files", "Files", "IPF.Files", "@msgfolderroot"),
    // The folders of the non-IPM subtree that DefaultFolderManager stamps into the Inbox (PidTagSyncRootFolderEntryId,
    // PidTagSharingFolderEntryId, PidTagSystemFolderEntryId, PidTagFreeBusyEntryIds): `DefaultFolderCreator(Configuration)`.
    ("syncroot", "ExchangeSyncData", "", "@root"),
    ("sharing", "Sharing", "IPF.Note", "@root"),
    ("system", "System", "", "@root"),
    ("freebusydata", "Freebusy Data", "", "@root"),
    // The rest of the default folders `DefaultFoldersCatalog` creates when a mailbox session is first opened (`CreateIfMissing`
    // without `AlwaysDeferInitialization`; `DefaultFolderCreator(Configuration)`, so in the root). Lab (a mailbox no feature
    // has touched): the same names, with no container class unless the catalog's validator sets one.
    ("brokersubscriptions", "BrokerSubscriptions", "", "@root"),
    (
        "calendaritemsnapshots",
        "CalendarItemSnapshots",
        "",
        "@root",
    ),
    (
        "calendarsharingcache",
        "CalendarSharingCacheCollection",
        "",
        "@root",
    ),
    ("filecollectioncache", "FileCollectionCache", "", "@root"),
    ("foldermemberships", "Folder Memberships", "", "@root"),
    ("graphstore", "GraphStore", "", "@root"),
    ("graphedges", "GraphEdges", "", "graphstore"),
    ("graphnodes", "GraphNodes", "", "graphstore"),
    (
        "graphnonsecuredrafts",
        "GraphNonSecureDrafts",
        "",
        "graphstore",
    ),
    (
        "graphnonsecuretransactions",
        "GraphNonSecureTransactions",
        "",
        "graphstore",
    ),
    ("graphrelations", "GraphRelations", "", "graphstore"),
    ("inference", "Inference", "", "@root"),
    ("location", "Location", "", "@root"),
    ("mailboxassociation", "MailboxAssociations", "", "@root"),
    // The catalog's own spelling.
    ("meetingspaces", "MeetingSapces", "", "@root"),
    (
        "o365suitenotifications",
        "O365 Suite Notifications",
        "",
        "@root",
    ),
    ("o365suitestorage", "O365 Suite Storage", "", "@root"),
    ("orionnotes", "Orion Notes", "IPF.Task", "@root"),
    ("pace", "PACE", "", "@root"),
    ("delvenotifications", "DelveNotifications", "", "pace"),
    ("parkedmessages", "ParkedMessages", "", "@root"),
    (
        "passthroughsearch",
        "Pass-Through Search Results",
        "IPF.StoreItem.PassThroughSearchResults",
        "@root",
    ),
    ("pdpprofile", "PdpProfile", "", "@root"),
    ("pdpprofilev2", "PdpProfileV2", "", "@root"),
    ("peopleconnect", "PeopleConnect", "", "@root"),
    ("peopleinsights", "PeopleInsights", "", "@root"),
    ("shardrelevancy", "ShardRelevancyFolder", "", "@root"),
    (
        "smsandchatssync",
        "SmsAndChatsSync",
        "IPF.SmsAndChatsSync",
        "@root",
    ),
    ("temporarysaves", "TemporarySaves", "", "@root"),
    (
        "usersocialactivity",
        "UserSocialActivityNotifications",
        "",
        "@root",
    ),
    (
        "xrmactivityclient",
        "XrmActivityClientInstrumentation",
        "",
        "@root",
    ),
    (
        "xrmactivityserver",
        "XrmActivityServerInstrumentation",
        "",
        "@root",
    ),
    ("xrmactivitystream", "XrmActivityStream", "", "@root"),
    ("xrmdeleteditems", "XrmDeletedItems", "", "@root"),
    ("xrminsights", "XrmInsights", "", "@root"),
    ("xrmprojects", "XrmProjects", "", "@root"),
    // `CreateIfMissing | AlwaysDeferInitialization`: Exchange creates them when a feature first asks (lab: present once a client has
    // used them), so like the people search folders they are found by distinguished id only (not in `EWS_LISTED_SPECIALS`).
    // TeamChatHistory: `TeamChatHistoryFolderCreator` (Configuration), `HiddenFolderValidator("IPF")`.
    ("teamchathistory", "TeamChatHistory", "IPF", "@root"),
    // SharePointNotifications: `DefaultFolderCreator(Configuration)`, no container class (lab).
    (
        "sharepointnotifications",
        "SharePointNotifications",
        "",
        "@root",
    ),
    // DefaultFolderManager's history log (`IDefaultFolderHistoryLogger`): created with the first default folder.
    (
        "defaultfolderhistory",
        "DefaultFoldersChangeHistory",
        "IPM.DefaultFolderHistoryItem",
        "@root",
    ),
];

/// The special folders EWS lists (FindFolder, SyncFolderHierarchy, GetFolder by id) although they are internal for IMAP and
/// ActiveSync: the ones Exchange has in a mailbox no feature has touched (`CreateIfMissing` without `AlwaysDeferInitialization`
/// in `DefaultFoldersCatalog`, plus the folders the store itself provides). Lab (reatest2): FindFolder of `root` lists all of
/// them, including the ones PidTagAttributeHidden hides in Outlook. The other internal folders here (the people search
/// folders, Companies, ...) are created by Exchange when a feature first asks for them, and are found by distinguished id only.
pub const EWS_LISTED_SPECIALS: &[&str] = &[
    "deferredaction",
    "spoolerqueue",
    "commonviews",
    "finder",
    "schedule",
    "views",
    "shortcuts",
    "syncroot",
    "sharing",
    "system",
    "freebusydata",
    "convactionsettings",
    "recipientcache",
    "galcontacts",
    "externalcontacts",
    "files",
    "yammerroot",
    "yammerinbound",
    "yammeroutbound",
    "yammerfeeds",
    "brokersubscriptions",
    "calendaritemsnapshots",
    "calendarsharingcache",
    "filecollectioncache",
    "foldermemberships",
    "graphstore",
    "graphedges",
    "graphnodes",
    "graphnonsecuredrafts",
    "graphnonsecuretransactions",
    "graphrelations",
    "inference",
    "location",
    "mailboxassociation",
    "meetingspaces",
    "o365suitenotifications",
    "o365suitestorage",
    "orionnotes",
    "pace",
    "delvenotifications",
    "parkedmessages",
    "passthroughsearch",
    "pdpprofile",
    "pdpprofilev2",
    "peopleconnect",
    "peopleinsights",
    "shardrelevancy",
    "smsandchatssync",
    "temporarysaves",
    "usersocialactivity",
    "xrmactivityclient",
    "xrmactivityserver",
    "xrmactivitystream",
    "xrmdeleteditems",
    "xrminsights",
    "xrmprojects",
    "defaultfolderhistory",
];

/// Of [`EWS_LISTED_SPECIALS`], the ones that have PidTagAttributeHidden set in Exchange (lab: the Yammer folders, Files,
/// ExternalContacts, GAL Contacts, Recipient Cache, Conversation Action Settings, SmsAndChatsSync; the rest of the root is not hidden).
const ATTR_HIDDEN_SPECIALS: &[&str] = &[
    "yammerroot",
    "yammerinbound",
    "yammeroutbound",
    "yammerfeeds",
    "files",
    "externalcontacts",
    "galcontacts",
    "recipientcache",
    "convactionsettings",
    "smsandchatssync",
];

/// Whether EWS lists the internal folder `key` (see [`EWS_LISTED_SPECIALS`]).
pub fn special_listed_by_ews(key: &str) -> bool {
    EWS_LISTED_SPECIALS.contains(&key)
}

/// PidTagAttributeHidden of an internal folder as Exchange has it: false for the folders Exchange has in a fresh mailbox unless
/// listed in [`ATTR_HIDDEN_SPECIALS`]; true for the ones this server keeps hidden until a feature asks for them.
pub fn special_attr_hidden(key: &str) -> bool {
    !special_listed_by_ews(key) || ATTR_HIDDEN_SPECIALS.contains(&key)
}

/// Default folders Exchange creates the first time something asks for them by distinguished folder id (EWS
/// `GetFolder` runs `MailboxSession.GetOrCreateDefaultFolder`, `UseGetOrCreateDefaultFolderInsteadOfGetDefaultFolderId`):
/// `CanCreate` types that no mailbox session creates by itself: `(special key, display name, class, parent)`. The folders are
/// ordinary visible folders of the IPM subtree once they exist (lab: Scheduled and Clutter are listed by IMAP and ActiveSync).
pub const DEMAND_FOLDERS: &[(&str, &str, &str, &str)] = &[
    // DefaultFolderType.Scheduled: DefaultFolderCreator(Root), MessageFolderGenericTypeValidator (class IPF.Note).
    ("scheduled", "Scheduled", "IPF.Note", "@msgfolderroot"),
    // DefaultFolderType.Clutter: DefaultFolderCreator(Root), validator class IPF.Note.
    ("clutter", "Clutter", "IPF.Note", "@msgfolderroot"),
];

/// Recoverable Items children Exchange creates only when a feature first writes to them, never with the mailbox:
/// `(name for `Store::default_folder_on_demand`, special key, display name)`. All are `DefaultFolderCreator(RecoverableItemsRoot)`,
/// no container class, `CanCreate | AlwaysDeferInitialization` and not in `DumpsterFolderHelper.dumpsterFoldersTypes` (Root,
/// Deletions, Versions, Purges, CalendarLogging), so a fresh lab mailbox's Recoverable Items tree has five folders. DiscoveryHolds:
/// `COWSession.CheckAndCreateDiscoveryHoldsFolder` (copy-on-write under an in-place hold only); Audits:
/// `COWSession.CheckAndCreateAuditsFolder` (the mailbox audit logger); AdminAuditLogs:
/// `AdminAuditLogHelper.GetOrCreateAdminAuditLogsFolderId` (in the tenant arbitration mailbox). exmail has none of those writers yet; this is the `GetOrCreateDefaultFolder` they would call.
pub(crate) const DEMAND_DUMPSTER_FOLDERS: &[(&str, &str, &str)] = &[
    ("recoverableitemsdiscoveryholds", "rdiscoveryholds", "DiscoveryHolds"),
    ("audits", "raudits", "Audits"),
    ("adminauditlogs", "radminauditlogs", "AdminAuditLogs"),
];

/// Properties Exchange stores on the default folders above (lab, PropertyDefinitions): `(special key, tag, MS-OXCDATA value)`.
/// 0x36DE (a LONG, 0x10000000) is on the Yammer folders and Files; 0x36F6 (PidTagSystemUse, `FilesDefaultFolderCreator.
/// SetQuotaToSystem` when OfficeGraphCreateFilesFolderInSystemQuota is on) on Files.
const SPECIAL_PROPS: &[(&str, u32, &[u8])] = &[
    ("yammerroot", 0x36DE_0003, &[0, 0, 0, 0x10]),
    ("yammerinbound", 0x36DE_0003, &[0, 0, 0, 0x10]),
    ("yammeroutbound", 0x36DE_0003, &[0, 0, 0, 0x10]),
    ("yammerfeeds", 0x36DE_0003, &[0, 0, 0, 0x10]),
    ("files", 0x36DE_0003, &[0, 0, 0, 0x10]),
    ("files", 0x36F6_000B, &[1]),
];

/// Folders an earlier build created as hidden internal folders although Exchange does not have them in a fresh mailbox: the
/// client creates them when it first needs them (lab: Quick Step Settings has PidTagAttributeHidden false and no container
/// class). They become ordinary folders in place, so what a client stored in them stays.
const RELEASED_SPECIAL_FOLDERS: &[&str] = &["quickstepsettings"];

/// The EWS `DistinguishedFolderIdName`s that name one of the people folders above (the special key is the name).
pub const PEOPLE_DISTINGUISHED: &[&str] = &[
    "recipientcache",
    "quickcontacts",
    "imcontactlist",
    "companycontacts",
    "peoplecentricconversationbuddies",
    "externalcontacts",
    "relevantcontacts",
    "allcontacts",
    "mycontacts",
    "favorites",
    "fromfavoritesenders",
    "allpersonmetadata",
];

/// Creates the missing internal folders of an account inside `tx`. They get the account's current modseq
/// (no change number is consumed: they are part of the mailbox's initial state).
pub(crate) async fn ensure_special_folders_tx(
    tx: &mut sqlx::SqliteConnection,
    account_id: i64,
) -> Result<()> {
    let existing: Vec<(i64, Option<String>, Option<String>)> =
        sqlx::query_as("SELECT id, special, role FROM folder WHERE account_id = ? AND deleted = 0 AND (special IS NOT NULL OR role IN ('root', 'msgfolderroot', 'contacts'))")
            .bind(account_id)
            .fetch_all(&mut *tx)
            .await?;
    let mut ids: HashMap<String, i64> = HashMap::new();
    for (id, special, role) in existing {
        if let Some(s) = special {
            ids.insert(s, id);
        } else if let Some(r) = role {
            ids.insert(format!("@{r}"), id);
        }
    }
    for key in RELEASED_SPECIAL_FOLDERS {
        if let Some(id) = ids.remove(*key) {
            let modseq = next_modseq(tx, account_id).await?;
            sqlx::query("UPDATE folder SET special = NULL, hidden = 0, folder_class = '', modseq = ? WHERE id = ?").bind(modseq).bind(id).execute(&mut *tx).await?;
        }
    }
    // A folder a client hid with PidTagAttributeHidden before the folder row followed that property (Outlook hides the
    // Quick Step Settings folder it creates) is hidden for every protocol.
    sqlx::query(
        "UPDATE folder SET hidden = 1 WHERE account_id = ? AND hidden = 0 AND deleted = 0 \
         AND id IN (SELECT folder_id FROM folder_prop WHERE tag = ? AND value = x'01')",
    )
    .bind(account_id)
    .bind(ATTR_HIDDEN as i64)
    .execute(&mut *tx)
    .await?;
    // Folders of an earlier build whose container class differed from Exchange's (lab: Common Views, Finder, Views, Shortcuts,
    // Schedule, Deferred Action and Spooler Queue have none; `DefaultFolderValidator.MessageFolderGenericTypeValidator` gives
    // Sharing IPF.Note). Only the exact old value is replaced: a class a client wrote stays.
    for (key, old_class, new_class) in CLASS_FIXES {
        if let Some(id) = ids.get(*key) {
            sqlx::query("UPDATE folder SET folder_class = ? WHERE id = ? AND folder_class = ?")
                .bind(new_class)
                .bind(id)
                .bind(old_class)
                .execute(&mut *tx)
                .await?;
        }
    }
    let modseq = current_modseq(tx, account_id).await?;
    for (key, name, class, parent) in SPECIAL_FOLDERS {
        if ids.contains_key(*key) {
            continue;
        }
        let Some(parent_id) = ids.get(*parent).copied() else {
            // The public folder mailbox has no Contacts folder, so none of the people folders under it.
            if *parent == "@contacts" {
                continue;
            }
            return Err(Error::Invalid(format!(
                "account {account_id} has no folder {parent}"
            )));
        };
        let Some(id) =
            place_default_folder(tx, account_id, parent_id, name, class, key, modseq).await?
        else {
            continue;
        };
        for (_, tag, value) in SPECIAL_PROPS.iter().filter(|(k, _, _)| k == key) {
            sqlx::query(
                "INSERT OR IGNORE INTO folder_prop (folder_id, tag, value) VALUES (?, ?, ?)",
            )
            .bind(id)
            .bind(*tag as i64)
            .bind(*value)
            .execute(&mut *tx)
            .await?;
        }
        ids.insert((*key).to_owned(), id);
    }
    crate::receive_folder::seed_defaults_tx(tx, account_id).await?;
    Ok(())
}

/// Container classes an earlier build gave internal folders: `(special key, old class, class Exchange has)`.
const CLASS_FIXES: &[(&str, &str, &str)] = &[
    ("deferredaction", "IPF.Note", ""),
    ("spoolerqueue", "IPF.Note", ""),
    ("commonviews", "IPF.Note", ""),
    ("finder", "IPF.Note", ""),
    ("schedule", "IPF.Note", ""),
    ("views", "IPF.Note", ""),
    ("shortcuts", "IPF.Note", ""),
    ("sharing", "", "IPF.Note"),
    // Lab: FindFolder lists the Recoverable Items tree without a container class.
    ("recoverableitems", "IPF.Note", ""),
    ("rdeletions", "IPF.Note", ""),
    ("rpurges", "IPF.Note", ""),
    ("rversions", "IPF.Note", ""),
];

/// The largest numeric suffix tried when a default folder's name is taken.
const MAX_NAME_SUFFIX: usize = 100;

/// Creates the folder row of a default folder under `parent_id`, the way `DefaultFolderHelper.CreateDefaultFolder` names it: the
/// plain display name, and when a folder of that name is already there, the name with 1, 2, ... appended (lab: a mailbox
/// where a client had made "Quick Step Settings" has the default folder "Quick Step Settings1"). Exchange adopts the existing
/// folder when it passes the default folder's validator; here the internal folders live outside the folder lists of IMAP, EWS
/// and ActiveSync, so adopting a folder a user made would hide it from them: it is left alone and the default folder gets
/// the next free name. `None` when every candidate name is taken.
async fn place_default_folder(
    tx: &mut sqlx::SqliteConnection,
    account_id: i64,
    parent_id: i64,
    name: &str,
    class: &str,
    key: &str,
    modseq: i64,
) -> Result<Option<i64>> {
    for i in 0..=MAX_NAME_SUFFIX {
        let candidate = if i == 0 {
            name.to_owned()
        } else {
            format!("{name}{i}")
        };
        let taken: Option<i64> = sqlx::query_scalar("SELECT id FROM folder WHERE account_id = ? AND parent_id = ? AND deleted = 0 AND display_name = ? COLLATE NOCASE")
            .bind(account_id)
            .bind(parent_id)
            .bind(&candidate)
            .fetch_optional(&mut *tx)
            .await?;
        if taken.is_none() {
            return Ok(Some(
                insert_folder_raw(
                    tx,
                    account_id,
                    Some(parent_id),
                    &candidate,
                    class,
                    None,
                    Some(key),
                    modseq,
                )
                .await?,
            ));
        }
    }
    Ok(None)
}

fn guid_text(g: &Uuid) -> String {
    g.hyphenated().to_string()
}

fn key_from_row(guid: String, lid: Option<i64>, name: Option<String>) -> Option<NamedPropKey> {
    let guid = Uuid::parse_str(&guid).ok()?;
    match (lid, name) {
        (Some(l), _) => Some(NamedPropKey::Lid {
            guid,
            lid: l as u32,
        }),
        (None, Some(name)) => Some(NamedPropKey::Name { guid, name }),
        _ => None,
    }
}

/// A new message or FAI message.
#[derive(Debug, Clone, Default)]
pub struct NewMessage {
    pub item_class: String,
    /// Subject of a non-MIME item (for MIME items it is derived from the message).
    pub subject: String,
    /// Folder-associated (hidden) message.
    pub associated: bool,
    pub flags: Flags,
    pub keywords: Vec<String>,
    /// The MIME message, `None` for non-MIME items (calendar, contact, task, note, FAI).
    pub raw: Option<Vec<u8>>,
    /// `item.props` JSON of a non-MIME item.
    pub props: serde_json::Value,
    pub received_at: Option<DateTime<Utc>>,
    pub sent_at: Option<DateTime<Utc>>,
    pub overlay: Vec<PropBlob>,
}

/// Changes to an existing message; `None` fields stay as they are.
#[derive(Debug, Clone, Default)]
pub struct MessageUpdate {
    pub item_class: Option<String>,
    pub subject: Option<String>,
    pub raw: Option<Vec<u8>>,
    pub props: Option<serde_json::Value>,
    pub flags: Option<Flags>,
    pub keywords: Option<Vec<String>>,
    pub received_at: Option<DateTime<Utc>>,
    pub sent_at: Option<DateTime<Utc>>,
    /// Overlay values to set (replaces any value with the same property id).
    pub overlay_set: Vec<PropBlob>,
    /// Property ids to remove from the overlay (any type).
    pub overlay_delete: Vec<u16>,
}

pub(crate) async fn set_overlay_tx(
    tx: &mut sqlx::SqliteConnection,
    table: Table,
    owner: i64,
    set: &[PropBlob],
    delete: &[u16],
) -> Result<()> {
    let (del, ins) = match table {
        Table::Item => (
            "DELETE FROM item_prop WHERE item_id = ? AND (tag >> 16) = ?",
            "INSERT OR REPLACE INTO item_prop (item_id, tag, value) VALUES (?, ?, ?)",
        ),
        Table::Folder => (
            "DELETE FROM folder_prop WHERE folder_id = ? AND (tag >> 16) = ?",
            "INSERT OR REPLACE INTO folder_prop (folder_id, tag, value) VALUES (?, ?, ?)",
        ),
    };
    for id in delete {
        sqlx::query(del)
            .bind(owner)
            .bind(*id as i64)
            .execute(&mut *tx)
            .await?;
    }
    for p in set {
        sqlx::query(del)
            .bind(owner)
            .bind((p.tag >> 16) as i64)
            .execute(&mut *tx)
            .await?;
        sqlx::query(ins)
            .bind(owner)
            .bind(p.tag as i64)
            .bind(&p.value)
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

/// PidTagAttributeHidden (PtypBoolean).
const ATTR_HIDDEN: u32 = 0x10F4_000B;

#[derive(Clone, Copy)]
pub(crate) enum Table {
    Item,
    Folder,
}

impl Store {
    // ------------------------------------------------------------------ special folders

    /// Creates the internal folders MAPI clients expect (Common Views, Finder, the Recoverable Items tree, ...) if they are
    /// missing. Idempotent; called for every account when the store is opened and at account creation.
    pub async fn ensure_special_folders(&self, account_id: i64) -> Result<()> {
        let mut tx = self.begin_write().await?;
        ensure_special_folders_tx(&mut tx, account_id).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The Sync Issues tree is not created with the mailbox (`DefaultFoldersCatalog`: SyncIssues, Conflicts, LocalFailures and
    /// ServerFailures use `FolderNoCreator.Instance` and are not `CreateIfMissing`); Outlook creates the four folders with
    /// CreateFolder and then writes their entry ids into PidTagAdditionalRenEntryIds of the root and the Inbox
    /// (`Ex12MultivalueEntryIdStrategy` indices 0 Conflicts, 1 SyncIssues (`...ForSyncIssue`), 2 LocalFailures, 3 ServerFailures).
    /// This is that write: the folders become the default folders `syncissues`, `conflicts`, `localfailures` and `serverfailures`
    /// (what EWS `DistinguishedFolderId` and the To-Do exclusion look up), found by id and not by the localized name. Only a live
    /// non-internal folder below the expected parent is adopted (the IPM subtree for Sync Issues, the Sync Issues folder for the
    /// other three) and a key that is already taken is kept; anything else is ignored, like Exchange's default folder resolution,
    /// which validates the folder (`MessageFolderGenericTypeValidator`) before using the pointer. `entries`: `(special key, folder
    /// id)`. Returns whether a folder changed.
    pub async fn register_sync_issue_folders(
        &self,
        account_id: i64,
        entries: &[(&str, i64)],
    ) -> Result<bool> {
        const ORDER: [&str; 4] = ["syncissues", "conflicts", "localfailures", "serverfailures"];
        let mut tx = self.begin_write().await?;
        let mut modseq = None;
        for key in ORDER {
            let Some((_, id)) = entries.iter().find(|(k, _)| *k == key) else {
                continue;
            };
            let taken: Option<i64> = sqlx::query_scalar(
                "SELECT id FROM folder WHERE account_id = ? AND special = ? AND deleted = 0",
            )
            .bind(account_id)
            .bind(key)
            .fetch_optional(&mut *tx)
            .await?;
            if taken.is_some() {
                continue;
            }
            let row: Option<(Option<i64>, Option<String>, Option<String>)> =
                sqlx::query_as("SELECT parent_id, special, role FROM folder WHERE account_id = ? AND id = ? AND deleted = 0").bind(account_id).bind(id).fetch_optional(&mut *tx).await?;
            let Some((Some(parent), None, None)) = row else {
                continue;
            };
            let parent_row: Option<(Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT special, role FROM folder WHERE account_id = ? AND id = ? AND deleted = 0",
            )
            .bind(account_id)
            .bind(parent)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((parent_special, parent_role)) = parent_row else {
                continue;
            };
            let parent_ok = if key == "syncissues" {
                parent_role.as_deref() == Some("msgfolderroot")
            } else {
                parent_special.as_deref() == Some("syncissues")
            };
            if !parent_ok {
                continue;
            }
            let m = match modseq {
                Some(m) => m,
                None => {
                    let m = next_modseq(&mut tx, account_id).await?;
                    modseq = Some(m);
                    m
                }
            };
            sqlx::query("UPDATE folder SET special = ?, modseq = ? WHERE id = ?")
                .bind(key)
                .bind(m)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        if let Some(m) = modseq {
            self.emit(account_id, None, m);
        }
        Ok(modseq.is_some())
    }

    /// What a mailbox looks like to IMAP once a MAPI client has logged on: Conversation History becomes visible (Exchange creates
    /// it at that logon without PidTagAttributeHidden, and the IMAP folder list shows every folder whose
    /// `FolderSchema.IsHidden` is not true, `Imap4Mailbox` folder query). The Sync Issues tree is NOT created here: Exchange never
    /// creates it (`DefaultFoldersCatalog`: `FolderNoCreator`), Outlook creates the four folders itself and records their ids in
    /// PidTagAdditionalRenEntryIds ([`Store::register_sync_issue_folders`]). The query still unhides rows an earlier build created
    /// eagerly (an upgrade, so they stay usable); a folder a client hid with PidTagAttributeHidden stays hidden. Idempotent;
    /// returns whether a folder changed.
    pub async fn reveal_logon_folders(&self, account_id: i64) -> Result<bool> {
        let mut tx = self.begin_write().await?;
        let ids: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM folder WHERE account_id = ? AND deleted = 0 AND hidden = 1 \
             AND (role = 'conversationhistory' OR special IN ('syncissues', 'conflicts', 'localfailures', 'serverfailures')) \
             AND id NOT IN (SELECT folder_id FROM folder_prop WHERE tag = ? AND value = x'01')",
        )
        .bind(account_id)
        .bind(ATTR_HIDDEN as i64)
        .fetch_all(&mut *tx)
        .await?;
        if ids.is_empty() {
            return Ok(false);
        }
        let modseq = next_modseq(&mut tx, account_id).await?;
        for id in ids {
            sqlx::query("UPDATE folder SET hidden = 0, modseq = ? WHERE id = ?")
                .bind(modseq)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        self.emit(account_id, None, modseq);
        Ok(true)
    }

    /// `MailboxSession.GetOrCreateDefaultFolder` for the distinguished folder names EWS creates on request (`GetFolder`,
    /// `UseGetOrCreateDefaultFolderInsteadOfGetDefaultFolderId`) and a fresh mailbox does not have yet: `conversationhistory`
    /// (the hidden role folder becomes visible), `scheduled` and `clutter` ([`DEMAND_FOLDERS`]), `voicemail` (the "Voice Mail"
    /// search folder, `DefaultFolderCreator(SearchFolders)`), the default search folders of `search.rs` and the Recoverable Items
    /// children of `DEMAND_DUMPSTER_FOLDERS`. `Ok(None)`: not one of these names. Idempotent. A folder of the same
    /// name that is already there is the default folder when its container class is the one Exchange's validator wants, else the
    /// folder is created as "Name1", "Name2", ... (`DefaultFolderHelper.GetDefaultFolderNameCandidates`).
    pub async fn default_folder_on_demand(
        &self,
        account_id: i64,
        distinguished: &str,
    ) -> Result<Option<Folder>> {
        let name = distinguished.to_ascii_lowercase();
        if name == "conversationhistory" {
            // DefaultFolderType.CommunicatorHistory: `CanCreate`, class none.
            let folder = self
                .folder_by_role(account_id, crate::FolderRole::ConversationHistory)
                .await?;
            if folder.hidden {
                self.set_folder_hidden(account_id, folder.id, false).await?;
            }
            return Ok(Some(self.folder(account_id, folder.id).await?));
        }
        if name == "voicemail" {
            // DefaultFolderType.UMVoicemail: an Outlook search folder in the Finder folder; its criteria (voice mail classes) match
            // nothing in a mailbox without voice mail, so it lists nothing here.
            let finder = self.special_folder(account_id, "finder").await?;
            let found = self.folders_all(account_id).await?.into_iter().find(|f| {
                f.parent_id == Some(finder.id)
                    && f.is_search()
                    && f.display_name.eq_ignore_ascii_case("Voice Mail")
            });
            return Ok(Some(match found {
                Some(f) => f,
                None => {
                    self.create_search_folder(account_id, finder.id, "Voice Mail")
                        .await?
                }
            }));
        }
        if let Some(folder) = self
            .default_search_folder_on_demand(account_id, &name)
            .await?
        {
            return Ok(Some(folder));
        }
        if let Some((_, key, display)) = DEMAND_DUMPSTER_FOLDERS.iter().find(|(n, ..)| *n == name) {
            return self.dumpster_folder_on_demand(account_id, key, display).await.map(Some);
        }
        let Some((_, display, class, _)) = DEMAND_FOLDERS.iter().find(|(k, ..)| *k == name) else {
            return Ok(None);
        };
        let top = self
            .folder_by_role(account_id, crate::FolderRole::MsgFolderRoot)
            .await?;
        let siblings = self.folders(account_id).await?;
        for i in 0..=MAX_NAME_SUFFIX {
            let candidate = if i == 0 {
                (*display).to_owned()
            } else {
                format!("{display}{i}")
            };
            match siblings.iter().find(|f| {
                f.parent_id == Some(top.id) && f.display_name.eq_ignore_ascii_case(&candidate)
            }) {
                Some(f) if f.folder_class == *class => return Ok(Some(f.clone())),
                Some(_) => continue,
                None => {
                    return Ok(Some(
                        self.create_folder(account_id, top.id, &candidate, class)
                            .await?,
                    ));
                }
            }
        }
        Err(Error::Conflict((*display).to_owned()))
    }

    /// Creates one of `DEMAND_DUMPSTER_FOLDERS` under Recoverable Items unless it is there.
    async fn dumpster_folder_on_demand(&self, account_id: i64, key: &str, display: &str) -> Result<Folder> {
        let mut tx = self.begin_write().await?;
        let existing: Option<i64> =
            sqlx::query_scalar("SELECT id FROM folder WHERE account_id = ? AND special = ? AND deleted = 0")
                .bind(account_id)
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some(id) = existing {
            drop(tx);
            return self.folder(account_id, id).await;
        }
        let parent: i64 =
            sqlx::query_scalar("SELECT id FROM folder WHERE account_id = ? AND special = 'recoverableitems' AND deleted = 0")
                .bind(account_id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(Error::NotFound)?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        let id = place_default_folder(&mut tx, account_id, parent, display, "", key, modseq)
            .await?
            .ok_or_else(|| Error::Conflict(display.to_owned()))?;
        tx.commit().await?;
        self.emit(account_id, None, modseq);
        self.folder(account_id, id).await
    }

    /// An internal folder by its key (see [`SPECIAL_FOLDERS`]).
    pub async fn special_folder(&self, account_id: i64, key: &str) -> Result<Folder> {
        let folders = self.folders_all(account_id).await?;
        folders
            .into_iter()
            .find(|f| f.special.as_deref() == Some(key))
            .ok_or(Error::NotFound)
    }

    /// Sets the container class (`IPF.*`) of a folder.
    pub async fn set_folder_class(
        &self,
        account_id: i64,
        folder_id: i64,
        class: &str,
    ) -> Result<Folder> {
        let hidden = self.folder(account_id, folder_id).await?.hidden;
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        sqlx::query("UPDATE folder SET folder_class = ?, modseq = ? WHERE id = ?")
            .bind(class)
            .bind(modseq)
            .bind(folder_id)
            .execute(&mut *tx)
            .await?;
        crate::events::folder_changed(&mut tx, folder_id, hidden).await?;
        tx.commit().await?;
        self.emit(account_id, None, modseq);
        self.folder(account_id, folder_id).await
    }

    // ------------------------------------------------------------------ named properties

    /// Looks up (and with `create`, allocates) property ids for names. `None` entries: unknown name and not
    /// created, or the id range is full.
    ///
    /// Exchange registers a name on first use (`NamedPropertyMap.GetNumberFromName` with `create`), so a fresh
    /// mailbox has no named properties: `GetPropertyIdsFromNames` without the create flag answers 0.
    pub async fn named_property_ids(
        &self,
        account_id: i64,
        keys: &[NamedPropKey],
        create: bool,
    ) -> Result<Vec<Option<u16>>> {
        let mut tx = self.begin_write().await?;
        let mut out = Vec::with_capacity(keys.len());
        for key in keys {
            let (guid, lid, name) = match key {
                NamedPropKey::Lid { guid, lid } => (guid_text(guid), Some(*lid as i64), None),
                NamedPropKey::Name { guid, name } => (guid_text(guid), None, Some(name.as_str())),
            };
            let found: Option<i64> = match (lid, name) {
                (Some(l), _) => sqlx::query_scalar(
                    "SELECT id FROM named_prop WHERE account_id = ? AND guid = ? AND lid = ?",
                )
                .bind(account_id)
                .bind(&guid)
                .bind(l),
                (None, Some(n)) => sqlx::query_scalar(
                    "SELECT id FROM named_prop WHERE account_id = ? AND guid = ? AND name = ?",
                )
                .bind(account_id)
                .bind(&guid)
                .bind(n),
                _ => unreachable!(),
            }
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(id) = found {
                out.push(Some(id as u16));
                continue;
            }
            if !create {
                out.push(None);
                continue;
            }
            let next: i64 = sqlx::query_scalar(
                "SELECT COALESCE(MAX(id), ?) + 1 FROM named_prop WHERE account_id = ?",
            )
            .bind(NAMED_ID_FIRST as i64 - 1)
            .bind(account_id)
            .fetch_one(&mut *tx)
            .await?;
            if next > NAMED_ID_LAST as i64 {
                out.push(None);
                continue;
            }
            sqlx::query(
                "INSERT INTO named_prop (account_id, id, guid, lid, name) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(account_id)
            .bind(next)
            .bind(&guid)
            .bind(lid)
            .bind(name)
            .execute(&mut *tx)
            .await?;
            out.push(Some(next as u16));
        }
        tx.commit().await?;
        Ok(out)
    }

    /// The names behind property ids; `None` for ids that are not named properties of this mailbox.
    pub async fn named_property_names(
        &self,
        account_id: i64,
        ids: &[u16],
    ) -> Result<Vec<Option<NamedPropKey>>> {
        let all = self.named_properties(account_id).await?;
        let map: HashMap<u16, NamedPropKey> = all.into_iter().collect();
        Ok(ids.iter().map(|id| map.get(id).cloned()).collect())
    }

    /// Every named property of the mailbox, ordered by id.
    pub async fn named_properties(&self, account_id: i64) -> Result<Vec<(u16, NamedPropKey)>> {
        let rows: Vec<(i64, String, Option<i64>, Option<String>)> = sqlx::query_as(
            "SELECT id, guid, lid, name FROM named_prop WHERE account_id = ? ORDER BY id",
        )
        .bind(account_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, g, l, n)| key_from_row(g, l, n).map(|k| (id as u16, k)))
            .collect())
    }

    // ------------------------------------------------------------------ property overlays

    /// The overlay values of an item.
    pub async fn item_overlay(&self, account_id: i64, item_id: i64) -> Result<Vec<PropBlob>> {
        let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT p.tag, p.value FROM item_prop p JOIN item i ON i.id = p.item_id WHERE i.account_id = ? AND p.item_id = ? ORDER BY p.tag",
        )
        .bind(account_id)
        .bind(item_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(tag, value)| PropBlob {
                tag: tag as u32,
                value,
            })
            .collect())
    }

    /// The overlay values of every item in a folder, by item id (for building tables in one query).
    pub async fn folder_item_overlays(
        &self,
        account_id: i64,
        folder_id: i64,
    ) -> Result<HashMap<i64, Vec<PropBlob>>> {
        let rows: Vec<(i64, i64, Vec<u8>)> = sqlx::query_as(
            "SELECT p.item_id, p.tag, p.value FROM item_prop p JOIN item i ON i.id = p.item_id \
             WHERE i.account_id = ? AND i.folder_id = ? ORDER BY p.item_id, p.tag",
        )
        .bind(account_id)
        .bind(folder_id)
        .fetch_all(self.pool())
        .await?;
        let mut out: HashMap<i64, Vec<PropBlob>> = HashMap::new();
        for (item, tag, value) in rows {
            out.entry(item).or_default().push(PropBlob {
                tag: tag as u32,
                value,
            });
        }
        Ok(out)
    }

    /// Sets and removes overlay values of an item (one change number, one event).
    pub async fn set_item_overlay(
        &self,
        account_id: i64,
        item_id: i64,
        set: &[PropBlob],
        delete: &[u16],
    ) -> Result<Item> {
        self.update_message(
            account_id,
            item_id,
            MessageUpdate {
                overlay_set: set.to_vec(),
                overlay_delete: delete.to_vec(),
                ..Default::default()
            },
        )
        .await
    }

    /// The overlay values of a folder.
    pub async fn folder_overlay(&self, account_id: i64, folder_id: i64) -> Result<Vec<PropBlob>> {
        self.folder(account_id, folder_id).await?;
        let rows: Vec<(i64, Vec<u8>)> =
            sqlx::query_as("SELECT tag, value FROM folder_prop WHERE folder_id = ? ORDER BY tag")
                .bind(folder_id)
                .fetch_all(self.pool())
                .await?;
        Ok(rows
            .into_iter()
            .map(|(tag, value)| PropBlob {
                tag: tag as u32,
                value,
            })
            .collect())
    }

    /// The overlay values of every folder of the mailbox, by folder id (for building a hierarchy table in one query
    /// instead of one per folder).
    pub async fn folder_overlays(&self, account_id: i64) -> Result<HashMap<i64, Vec<PropBlob>>> {
        let rows: Vec<(i64, i64, Vec<u8>)> = sqlx::query_as(
            "SELECT p.folder_id, p.tag, p.value FROM folder_prop p JOIN folder f ON f.id = p.folder_id \
             WHERE f.account_id = ? ORDER BY p.folder_id, p.tag",
        )
        .bind(account_id)
        .fetch_all(self.pool())
        .await?;
        let mut out: HashMap<i64, Vec<PropBlob>> = HashMap::new();
        for (folder, tag, value) in rows {
            out.entry(folder).or_default().push(PropBlob {
                tag: tag as u32,
                value,
            });
        }
        Ok(out)
    }

    /// Sets and removes overlay values of a folder; bumps the folder's change number.
    pub async fn set_folder_overlay(
        &self,
        account_id: i64,
        folder_id: i64,
        set: &[PropBlob],
        delete: &[u16],
    ) -> Result<()> {
        let was_hidden = self.folder(account_id, folder_id).await?.hidden;
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        set_overlay_tx(&mut tx, Table::Folder, folder_id, set, delete).await?;
        // PidTagAttributeHidden is an ordinary stored folder property in Exchange (XSO FolderSchema.IsHidden reads it):
        // a client that hides a folder hides it for every protocol, so the folder row follows the written value.
        let hidden = set
            .iter()
            .rev()
            .find(|p| p.tag == ATTR_HIDDEN)
            .map(|p| p.value.first().is_some_and(|b| *b != 0));
        let hidden = hidden.or_else(|| {
            delete
                .contains(&((ATTR_HIDDEN >> 16) as u16))
                .then_some(false)
        });
        if let Some(h) = hidden {
            sqlx::query("UPDATE folder SET hidden = ? WHERE id = ?")
                .bind(h)
                .bind(folder_id)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("UPDATE folder SET modseq = ? WHERE id = ?")
            .bind(modseq)
            .bind(folder_id)
            .execute(&mut *tx)
            .await?;
        crate::events::folder_changed(&mut tx, folder_id, was_hidden).await?;
        tx.commit().await?;
        self.emit(account_id, None, modseq);
        Ok(())
    }

    // ------------------------------------------------------------------ messages

    /// Items of a folder, optionally only folder-associated ones (`Some(true)`), only normal ones
    /// (`Some(false)`) or both (`None`), in UID order.
    pub async fn items_filtered(
        &self,
        account_id: i64,
        folder_id: i64,
        associated: Option<bool>,
    ) -> Result<Vec<Item>> {
        let all: Vec<Item> = sqlx::query_as("SELECT id, account_id, folder_id, uid, item_class, subject, from_addr, to_addrs, message_id, sent_at, received_at, size, flags, keywords, blob, props, modseq, created_modseq, conv_id, conv_index FROM item WHERE account_id = ? AND folder_id = ? ORDER BY uid")
        .bind(account_id)
        .bind(folder_id)
        .fetch_all(self.pool())
        .await?;
        crate::store::count_rows(all.len());
        Ok(all
            .into_iter()
            .filter(|i| associated.is_none_or(|a| i.flags.contains(Flags::ASSOCIATED) == a))
            .collect())
    }

    /// Item, unread and size counts of a folder, for normal (`associated == false`) or FAI messages.
    pub async fn folder_counts_filtered(
        &self,
        account_id: i64,
        folder_id: i64,
        associated: bool,
    ) -> Result<crate::FolderCounts> {
        if !associated {
            return self.folder_counts(account_id, folder_id).await;
        }
        let (total, unread, size): (i64, i64, i64) = sqlx::query_as(FAI_COUNTS_SQL)
            .bind(folder_id)
            .bind(account_id)
            .fetch_one(self.pool())
            .await?;
        Ok(crate::FolderCounts {
            total,
            unread,
            size,
        })
    }

    /// `QuickLog.WriteLogEntry`: puts `entry` in front of the text of the single-instance log message of `class` in `folder_id`
    /// (`SingleInstanceItemHandler`, `DefaultFolderType.Configuration`) and keeps at most `max_entries` lines of it
    /// (`QuickLog.DefaultMaxLogEntries` is 40). The log message is created when there is none.
    pub async fn append_quick_log(
        &self,
        account_id: i64,
        folder_id: i64,
        class: &str,
        entry: &str,
        max_entries: usize,
    ) -> Result<Item> {
        let current = self
            .items_filtered(account_id, folder_id, Some(true))
            .await?
            .into_iter()
            .filter(|i| i.item_class.eq_ignore_ascii_case(class))
            .max_by_key(|i| (i.modseq, i.id));
        let mut text = String::new();
        if let Some(cur) = current
            && let Some(b) = self
                .item_overlay(account_id, cur.id)
                .await?
                .into_iter()
                .find(|b| b.tag == 0x1000_001F)
        {
            let units: Vec<u16> = b
                .value
                .chunks(2)
                .filter(|c| c.len() == 2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            text = String::from_utf16_lossy(units.strip_suffix(&[0]).unwrap_or(&units));
        }
        // The entry counts its own lines; older text is cut after the line that reaches the limit.
        let mut lines = entry.matches('\n').count() + 1;
        let mut keep = text.len();
        for (i, c) in text.char_indices() {
            if c == '\n' {
                lines += 1;
                if lines >= max_entries {
                    keep = i + 1;
                    break;
                }
            }
        }
        let body = format!("{entry}\r\n{}", &text[..keep]);
        self.set_single_instance_message(account_id, folder_id, class, &body)
            .await
    }

    /// `SingleInstanceItemHandler.SetItemContent`: the one folder-associated message of `class` in `folder_id` holds `body` as its
    /// plain text body (PidTagBody). The message is created when there is none, the most recently modified one is updated when
    /// there are several, and the others are deleted (`UpdateRetryable` hard-deletes the duplicates). Returns the message.
    pub async fn set_single_instance_message(
        &self,
        account_id: i64,
        folder_id: i64,
        class: &str,
        body: &str,
    ) -> Result<Item> {
        let mut found: Vec<Item> = self
            .items_filtered(account_id, folder_id, Some(true))
            .await?
            .into_iter()
            .filter(|i| i.item_class.eq_ignore_ascii_case(class))
            .collect();
        found.sort_by_key(|i| (i.modseq, i.id));
        // PidTagBody, PtypString: UTF-16LE with its terminator.
        let value: Vec<u8> = body
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        let blob = PropBlob {
            tag: 0x1000_001F,
            value,
        };
        let item = match found.pop() {
            Some(newest) => {
                self.set_item_overlay(account_id, newest.id, &[blob], &[])
                    .await?
            }
            None => {
                self.create_message(
                    account_id,
                    folder_id,
                    NewMessage {
                        item_class: class.to_owned(),
                        associated: true,
                        props: serde_json::json!({}),
                        overlay: vec![blob],
                        ..Default::default()
                    },
                )
                .await?
            }
        };
        for duplicate in found {
            self.delete_item(account_id, duplicate.id).await?;
        }
        Ok(item)
    }

    /// Creates a message (or FAI message, or non-MIME item) with its overlay in one transaction.
    pub async fn create_message(
        &self,
        account_id: i64,
        folder_id: i64,
        new: NewMessage,
    ) -> Result<Item> {
        self.folder(account_id, folder_id).await?;
        let class = if new.item_class.is_empty() {
            "IPM.Note".to_owned()
        } else {
            new.item_class.clone()
        };
        let mut flags = new.flags;
        if new.associated {
            flags = flags.with(Flags::ASSOCIATED);
        }
        let (summary, hash, size) = match &new.raw {
            Some(raw) => (
                Some(Summary::parse(raw)),
                Some(self.blobs().put(raw).await?),
                raw.len() as i64,
            ),
            None => (None, None, new.props.to_string().len() as i64),
        };
        let index = match &summary {
            Some(s) => self.index_text(&s.subject, &s.from, &s.to, new.raw.as_deref()),
            None => self.index_text(&new.subject, "", "", None),
        };
        self.check_public_save(folder_id, &class, size.max(0) as u64).await?;
        let msg_size = match &new.raw {
            Some(raw) => crate::msgsize::mime_base(raw, &class),
            None => crate::msgsize::props_base(&new.subject, &new.props),
        };
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        let uid = take_uid(&mut tx, folder_id).await?;
        let (subject, from, to, mid, date) = match &summary {
            Some(s) => (
                s.subject.clone(),
                s.from.clone(),
                s.to.clone(),
                s.message_id.clone(),
                s.date,
            ),
            None => (
                new.subject.clone(),
                String::new(),
                String::new(),
                None,
                new.sent_at,
            ),
        };
        let props = if new.props.is_null() {
            serde_json::json!({})
        } else {
            new.props.clone()
        };
        let received = new.received_at.unwrap_or_else(Utc::now);
        let conv = crate::conversation::id(&subject).to_vec();
        // A message with MIME takes the conversation index of its `Thread-Index`; a non-MIME item gets a new one
        let conv_index = match &summary {
            Some(s) => crate::conversation::index(s.thread_index.as_deref(), received),
            None => crate::conversation::store_index(received),
        };
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO item (account_id, folder_id, uid, item_class, subject, from_addr, to_addrs, message_id, sent_at, received_at, \
             size, flags, keywords, blob, props, modseq, created_modseq, conv_id, conv_index) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?16, ?17, ?18) RETURNING id",
        )
        .bind(account_id)
        .bind(folder_id)
        .bind(uid)
        .bind(&class)
        .bind(subject)
        .bind(from)
        .bind(to)
        .bind(mid)
        .bind(new.sent_at.or(date))
        .bind(received)
        .bind(size)
        .bind(flags.0)
        .bind(serde_json::to_string(&new.keywords)?)
        .bind(hash)
        .bind(props.to_string())
        .bind(modseq)
        .bind(conv)
        .bind(&conv_index)
        .fetch_one(&mut *tx)
        .await?;
        crate::msgsize::put(&mut tx, id, msg_size).await?;
        set_overlay_tx(&mut tx, Table::Item, id, &new.overlay, &[]).await?;
        if let Some(t) = &index {
            Self::index_put(&mut tx, id, t).await?;
        }
        crate::events::item_event(&mut tx, crate::events::CREATED, id, None).await?;
        tx.commit().await?;
        if !new.associated {
            self.emit(account_id, Some(folder_id), modseq);
        }
        self.item(account_id, id).await
    }

    /// Applies a [`MessageUpdate`] in one transaction: one change number, one event.
    pub async fn update_message(
        &self,
        account_id: i64,
        item_id: i64,
        up: MessageUpdate,
    ) -> Result<Item> {
        let item = self.item(account_id, item_id).await?;
        let (summary, hash) = match &up.raw {
            Some(raw) => {
                if item.blob.is_none() {
                    return Err(Error::Invalid("item has no MIME content".into()));
                }
                (
                    Some(Summary::parse(raw)),
                    Some(self.blobs().put(raw).await?),
                )
            }
            None => (None, None),
        };
        // A save (not a read flag flip) of a meeting item logs the version it replaces.
        let dirty = up.raw.is_some()
            || up.props.as_ref().is_some_and(|p| *p != item.props)
            || up.subject.as_ref().is_some_and(|s| *s != item.subject)
            || up
                .item_class
                .as_ref()
                .is_some_and(|c| *c != item.item_class)
            || up.keywords.as_ref().is_some_and(|k| *k != item.keywords)
            || up.sent_at.is_some()
            || up.received_at.is_some()
            || !up.overlay_set.is_empty()
            || !up.overlay_delete.is_empty();
        let plan = if dirty {
            self.calendar_log_plan(&item, Trigger::Update, up.props.as_ref())
                .await?
        } else {
            None
        };
        if dirty {
            let size = match (&up.raw, &up.props) {
                (Some(raw), _) => raw.len() as u64,
                (None, Some(p)) if item.blob.is_none() => p.to_string().len() as u64,
                _ => item.size.max(0) as u64,
            };
            self.check_public_item_size(item.folder_id, up.item_class.as_deref().unwrap_or(&item.item_class), size).await?;
        }
        let change = crate::versions::Proposed {
            subject: up.subject.as_deref(),
            raw: up.raw.as_deref(),
            props: up.props.as_ref(),
            overlay_set: &up.overlay_set,
            overlay_delete: &up.overlay_delete,
            dates: up.sent_at.is_some_and(|t| Some(t) != item.sent_at) || up.received_at.is_some_and(|t| t != item.received_at),
            untracked: up.item_class.as_ref().is_some_and(|c| *c != item.item_class)
                || up.keywords.as_ref().is_some_and(|k| *k != item.keywords)
                || up.flags.is_some_and(|f| (f.0 ^ item.flags.0) & !(Flags::SEEN.0 | Flags::ASSOCIATED.0) != 0),
        };
        let version = self.hold_change(&item, &change).await?;
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        if let Some(plan) = &plan {
            Self::calendar_log_before_tx(&mut tx, &item, plan, modseq).await?;
        }
        if let Some(v) = version {
            Self::save_version_tx(&mut tx, &item, v, modseq).await?;
        }
        let prev_change_cn: i64 = sqlx::query_scalar("SELECT change_cn FROM item WHERE id = ?")
            .bind(item_id)
            .fetch_one(&mut *tx)
            .await?;
        if let (Some(s), Some(h)) = (&summary, &hash) {
            orphan_candidates(&mut tx, "id", item_id).await?;
            let size = up.raw.as_ref().map_or(0, |r| r.len() as i64);
            let conv_index = crate::conversation::index(s.thread_index.as_deref(), Utc::now());
            sqlx::query("UPDATE item SET subject = ?, from_addr = ?, to_addrs = ?, message_id = ?, sent_at = COALESCE(?, sent_at), size = ?, blob = ?, conv_index = ?, msg_size = ? WHERE id = ?")
                .bind(&s.subject)
                .bind(&s.from)
                .bind(&s.to)
                .bind(&s.message_id)
                .bind(up.sent_at.or(s.date))
                .bind(size)
                .bind(h)
                .bind(&conv_index)
                .bind(crate::msgsize::mime_base(up.raw.as_deref().unwrap_or_default(), &item.item_class))
                .bind(item_id)
                .execute(&mut *tx)
                .await?;
        } else if let Some(t) = up.sent_at {
            sqlx::query("UPDATE item SET sent_at = ? WHERE id = ?")
                .bind(t)
                .bind(item_id)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(sub) = &up.subject
            && item.blob.is_none()
        {
            sqlx::query("UPDATE item SET subject = ? WHERE id = ?")
                .bind(sub)
                .bind(item_id)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(c) = &up.item_class {
            sqlx::query("UPDATE item SET item_class = ? WHERE id = ?")
                .bind(c)
                .bind(item_id)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(p) = &up.props {
            sqlx::query("UPDATE item SET props = ?, size = CASE WHEN blob IS NULL THEN ? ELSE size END, msg_size = CASE WHEN blob IS NULL THEN ? ELSE msg_size END WHERE id = ?")
                .bind(p.to_string())
                .bind(p.to_string().len() as i64)
                .bind(crate::msgsize::props_base(&up.subject.clone().unwrap_or_else(|| item.subject.clone()), p))
                .bind(item_id)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(f) = up.flags {
            // The FAI bit belongs to the item, not to the caller.
            let f = if item.flags.contains(Flags::ASSOCIATED) {
                f.with(Flags::ASSOCIATED)
            } else {
                f.without(Flags::ASSOCIATED)
            };
            sqlx::query("UPDATE item SET flags = ? WHERE id = ?")
                .bind(f.0)
                .bind(item_id)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(k) = &up.keywords {
            sqlx::query("UPDATE item SET keywords = ? WHERE id = ?")
                .bind(serde_json::to_string(k)?)
                .bind(item_id)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(t) = up.received_at {
            sqlx::query("UPDATE item SET received_at = ? WHERE id = ?")
                .bind(t)
                .bind(item_id)
                .execute(&mut *tx)
                .await?;
        }
        set_overlay_tx(
            &mut tx,
            Table::Item,
            item_id,
            &up.overlay_set,
            &up.overlay_delete,
        )
        .await?;
        // `PidTagRenewTime` written or deleted (a pin from any protocol): the index bit follows it.
        let renew = up.overlay_set.iter().find(|b| b.tag == crate::pin::RENEW_TIME);
        if renew.is_some() || up.overlay_delete.contains(&0x0F01) {
            let pinned = renew.is_some_and(|b| crate::pin::is_pinned(std::slice::from_ref(b)));
            sqlx::query("UPDATE item SET flags = (flags & ~?) | ? WHERE id = ?")
                .bind(Flags::PINNED.0)
                .bind(if pinned { Flags::PINNED.0 } else { 0 })
                .bind(item_id)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("UPDATE item SET modseq = ? WHERE id = ?")
            .bind(modseq)
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
        // The change-number triggers only see this last statement, so the ICS change numbers are set here: a
        // pure read-flag flip moves `read_cn` alone, everything else is a content change.
        let seen_changed = up
            .flags
            .is_some_and(|f| f.contains(Flags::SEEN) != item.flags.contains(Flags::SEEN));
        let read_only = seen_changed
            && up.raw.is_none()
            && up.subject.is_none()
            && up.item_class.is_none()
            && up.props.is_none()
            && up.keywords.is_none()
            && up.sent_at.is_none()
            && up.received_at.is_none()
            && up.overlay_set.is_empty()
            && up.overlay_delete.is_empty()
            && up
                .flags
                .is_some_and(|f| (f.0 ^ item.flags.0) & !1 & !Flags::ASSOCIATED.0 == 0);
        if read_only {
            sqlx::query("UPDATE item SET change_cn = ?, read_cn = ? WHERE id = ?")
                .bind(prev_change_cn)
                .bind(modseq)
                .bind(item_id)
                .execute(&mut *tx)
                .await?;
        } else {
            sqlx::query("UPDATE item SET change_cn = ?1, read_cn = CASE WHEN ?2 THEN ?1 ELSE read_cn END WHERE id = ?3")
                .bind(modseq)
                .bind(seen_changed)
                .bind(item_id)
                .execute(&mut *tx)
                .await?;
        }
        crate::events::item_event(&mut tx, crate::events::MODIFIED, item_id, None).await?;
        tx.commit().await?;
        if !item.flags.contains(Flags::ASSOCIATED) {
            self.emit(account_id, Some(item.folder_id), modseq);
        }
        self.item(account_id, item_id).await
    }

    /// Deletes a message permanently (like `delete_item`, but FAI removals stay out of other protocols' feeds
    /// and their events are not broadcast).
    pub async fn delete_message(&self, account_id: i64, item_id: i64) -> Result<()> {
        let item = self.item(account_id, item_id).await?;
        if !item.flags.contains(Flags::ASSOCIATED) {
            return self.delete_item(account_id, item_id).await;
        }
        if self.hold(account_id).await?.any() {
            return self.purge_item(account_id, item_id).await;
        }
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        add_tombstone(&mut tx, &item, modseq).await?;
        orphan_candidates(&mut tx, "id", item_id).await?;
        sqlx::query("DELETE FROM item WHERE id = ?")
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
