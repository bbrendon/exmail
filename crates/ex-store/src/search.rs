//! Search folders: the criteria a client set with RopSetSearchCriteria. The contents are evaluated by the protocol layer
//! (it owns the restriction evaluator); this module keeps the folder, its restriction, scope and state.

use crate::error::{Error, Result};
use crate::model::Folder;
use crate::store::{Store, insert_folder_raw, next_modseq};

/// The `special` key search folders carry in the folder table.
pub const SEARCH_SPECIAL: &str = "search";

/// SearchState bits.
pub mod state {
    pub const RUNNING: u32 = 0x0000_0001;
    pub const REBUILD: u32 = 0x0000_0002;
    pub const RECURSIVE: u32 = 0x0000_0004;
    pub const FOREGROUND: u32 = 0x0000_0010;
    pub const STATIC: u32 = 0x0001_0000;
    pub const STATISTICS_ONLY: u32 = 0x0008_0000;
    pub const CI_TOTALLY: u32 = 0x0100_0000;
    pub const TWIR_TOTALLY: u32 = 0x0800_0000;
}

/// The criteria of a search folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchCriteria {
    pub folder_id: i64,
    /// The restriction as the client sent it (`None`: the default, always true).
    pub restriction: Option<Vec<u8>>,
    /// The folders searched, ascending.
    pub scope: Vec<i64>,
    pub state: u32,
    pub set_flags: u32,
    /// A static search keeps the messages it found when it was populated (`None`: a dynamic search).
    pub frozen: Option<Vec<i64>>,
}

impl SearchCriteria {
    pub fn recursive(&self) -> bool {
        self.state & state::RECURSIVE != 0
    }
    pub fn is_static(&self) -> bool {
        self.state & state::STATIC != 0
    }
}

fn parse_scope(s: &str) -> Vec<i64> {
    s.split(',').filter_map(|p| p.trim().parse().ok()).collect()
}

fn format_scope(ids: &[i64]) -> String {
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

type Row = (i64, Option<Vec<u8>>, String, i64, i64, Option<String>);

fn from_row(r: Row) -> SearchCriteria {
    SearchCriteria {
        folder_id: r.0,
        restriction: r.1,
        scope: parse_scope(&r.2),
        state: r.3 as u32,
        set_flags: r.4 as u32,
        frozen: r.5.as_deref().map(parse_scope),
    }
}

/// `SetSearchCriteriaFlags` of `SearchFolder.ApplyContinuousSearch` (`CalculateSearchCriteriaFlags`): Recursive or Shallow,
/// NonContentIndexed (continuous, not eDiscovery) and Restart.
const CONTINUOUS_DEEP: u32 = 0x4 | 0x2_0000 | 0x2;
const CONTINUOUS_SHALLOW: u32 = 0x8 | 0x2_0000 | 0x2;

/// One Exchange default search folder.
struct DefaultSearchFolder {
    /// The distinguished folder name.
    name: &'static str,
    display: &'static str,
    class: &'static str,
    /// `DefaultFolderCreator(Configuration)` is the mailbox root, `DefaultFolderCreator(SearchFolders)` the Finder folder.
    parent: &'static str,
}

/// Search folders `DefaultFoldersCatalog` has with `AlwaysDeferInitialization`: a mailbox session does not create them, the feature
/// that needs one asks `GetOrCreateDefaultFolder` (lab: OWA's `GetFolder` of `allitems` creates AllItems). Not here: the cloud-only
/// Xrm families.
const DEFAULT_SEARCH_FOLDERS: &[DefaultSearchFolder] = &[
    // `AllItemsFolderValidation`: class IPF, Exists(ItemClass) deep over the IPM subtree root.
    DefaultSearchFolder {
        name: "allitems",
        display: "AllItems",
        class: "IPF",
        parent: "root",
    },
    // `UnifiedInboxFolderValidation` (`ClientStrings.UnifiedInbox`).
    DefaultSearchFolder {
        name: "unifiedinbox",
        display: "Unified Inbox",
        class: "IPF.Note",
        parent: "root",
    },
    // `UMFaxValidation`: an `OutlookSearchFolder` in Finder with the class IPF.Note.Microsoft.Fax (`ClientStrings.UMFaxFolderName`).
    DefaultSearchFolder {
        name: "umfax",
        display: "Fax",
        class: "IPF.Note.Microsoft.Fax",
        parent: "finder",
    },
    // `AllTaggedItemsFolderValidation`: only `MatchMapiFolderType(Search)`, so the container class stays the search folder default.
    DefaultSearchFolder {
        name: "alltaggeditems",
        display: "AllTaggedItems",
        class: "IPF.Note",
        parent: "root",
    },
    // `DocumentCentricConversationsFolderValidation`: `DefaultFolderCreator(Configuration)`, `CreateIfMissing |
    // AlwaysDeferInitialization`, only `MatchMapiFolderType(Search)`.
    DefaultSearchFolder {
        name: "documentcentricconversations",
        display: "Document Centric Conversations",
        class: "IPF.Note",
        parent: "root",
    },
];

/// `AllTaggedItemsFolderValidation.ExcludedFolders` (static array data `306323BB...`, read from the assembly:
/// 13 3 4 6 15 78 9 16 14 55): Conflicts, DeletedItems, Drafts, JunkEmail, LocalFailures, PersonMetadata, Outbox,
/// ServerFailures, SyncIssues, DocumentSyncIssues. `SearchFolderValidation.GetSearchExclusionFoldersFilter` skips the ones the
/// mailbox does not have.
const TAGGED_EXCLUDED: &[&str] = &[
    "conflicts",
    "deleteditems",
    "drafts",
    "junkemail",
    "localfailures",
    "personmetadata",
    "outbox",
    "serverfailures",
    "syncissues",
    "documentsyncissues",
];

const PS_PUBLIC_STRINGS: uuid::Uuid = uuid::Uuid::from_u128(0x0002032900000000c000000000000046);
const PSETID_COMMON: uuid::Uuid = uuid::Uuid::from_u128(0x0006200800000000c000000000000046);

fn restriction_bytes(r: &ex_rules::restrict::Restriction) -> Vec<u8> {
    let mut w = ex_rules::wire::Writer::new();
    r.write(&mut w);
    w.into_vec()
}

impl Store {
    /// `MailboxSession.GetOrCreateDefaultFolder` for the default search folders above: created once with the criteria
    /// `*FolderValidation.SetPropertiesInternal` applies (`ApplyContinuousSearch`). `Ok(None)`: not one of them.
    pub(crate) async fn default_search_folder_on_demand(
        &self,
        account_id: i64,
        name: &str,
    ) -> Result<Option<Folder>> {
        use crate::FolderRole;
        use ex_rules::{
            props::{PropTag, PropValue},
            restrict::{RELOP_EQ, RELOP_NE, Restriction as R},
        };
        let Some(def) = DEFAULT_SEARCH_FOLDERS.iter().find(|d| d.name == name) else {
            return Ok(None);
        };
        let parent = if def.parent == "finder" {
            self.special_folder(account_id, "finder").await?
        } else {
            self.folder_by_role(account_id, FolderRole::Root).await?
        };
        let found = self.folders_all(account_id).await?.into_iter().find(|f| {
            f.parent_id == Some(parent.id)
                && f.is_search()
                && f.display_name.eq_ignore_ascii_case(def.display)
        });
        if let Some(f) = found {
            return Ok(Some(f));
        }
        let message_class = PropTag(0x001A_001F);
        let subject_prefix = PropTag(0x003D_001F);
        let message_flags = PropTag(0x0E07_0003);
        let (restriction, scope, deep): (R, Vec<i64>, bool) = match def.name {
            "allitems" => (
                R::Exist(message_class),
                vec![
                    self.folder_by_role(account_id, FolderRole::MsgFolderRoot)
                        .await?
                        .id,
                ],
                true,
            ),
            "unifiedinbox" => {
                // `UnifiedMailboxHelper`: IsDraft (MSGFLAG_UNSENT) is false, or it is a draft without a subject prefix (a new conversation).
                let draft = |nez| R::Bitmask {
                    nez,
                    tag: message_flags,
                    mask: 8,
                };
                let no_prefix = R::Or(vec![
                    R::Not(Box::new(R::Exist(subject_prefix))),
                    R::Property {
                        op: RELOP_EQ,
                        tag: subject_prefix,
                        value: PropValue::Unicode(String::new()),
                    },
                ]);
                let inbox = self.folder_by_role(account_id, FolderRole::Inbox).await?.id;
                let drafts = self
                    .folder_by_role(account_id, FolderRole::Drafts)
                    .await?
                    .id;
                (
                    R::Or(vec![draft(false), R::And(vec![draft(true), no_prefix])]),
                    vec![inbox, drafts],
                    false,
                )
            }
            "alltaggeditems" => {
                // ParentItemId is PidTagParentSvrId (as Outlook's own Reminders search).
                let mut parts = Vec::new();
                for key in TAGGED_EXCLUDED {
                    let Some(id) = self.excluded_folder_id(account_id, key).await? else {
                        continue;
                    };
                    let sid = ex_rules::props::ServerId {
                        fid: ex_rules::ids::fid_for_folder_row(id),
                        mid: ex_rules::ids::StoreId::new(0, 0),
                        instance: 0,
                    }
                    .encode();
                    let r = R::Property {
                        op: RELOP_NE,
                        tag: PropTag(0x0E09_00FB),
                        value: PropValue::ServerId(sid),
                    };
                    if !parts.contains(&r) {
                        parts.push(r);
                    }
                }
                // Hashtags: PS_PUBLIC_STRINGS "Hashtags", string[] (`InternalSchema.Hashtags`).
                let key = crate::NamedPropKey::Name {
                    guid: PS_PUBLIC_STRINGS,
                    name: "Hashtags".to_owned(),
                };
                let id = self
                    .named_property_ids(account_id, &[key], true)
                    .await?
                    .first()
                    .copied()
                    .flatten()
                    .ok_or_else(|| Error::Invalid("no named property id".into()))?;
                parts.push(R::Exist(PropTag(((id as u32) << 16) | 0x101F)));
                (
                    R::And(parts),
                    vec![
                        self.folder_by_role(account_id, FolderRole::MsgFolderRoot)
                            .await?
                            .id,
                    ],
                    true,
                )
            }
            "documentcentricconversations" => {
                // ExchangeApplicationFlags: PSETID_Common "ExchangeApplicationFlags", PT_LONG.
                let key = crate::NamedPropKey::Name {
                    guid: PSETID_COMMON,
                    name: "ExchangeApplicationFlags".to_owned(),
                };
                let id = self
                    .named_property_ids(account_id, &[key], true)
                    .await?
                    .first()
                    .copied()
                    .flatten()
                    .ok_or_else(|| Error::Invalid("no named property id".into()))?;
                let flags = PropTag(((id as u32) << 16) | 0x0003);
                let bit = |mask| R::Bitmask {
                    nez: true,
                    tag: flags,
                    mask,
                };
                let inbox = self.folder_by_role(account_id, FolderRole::Inbox).await?.id;
                (
                    R::And(vec![
                        R::Exist(flags),
                        R::Or(vec![bit(0x0040_0000), bit(0x0080_0000)]),
                    ]),
                    vec![inbox],
                    true,
                )
            }
            _ => {
                let inbox = self.folder_by_role(account_id, FolderRole::Inbox).await?.id;
                (
                    R::Property {
                        op: RELOP_EQ,
                        tag: message_class,
                        value: PropValue::Unicode("IPM.Note.Microsoft.Fax.CA".into()),
                    },
                    vec![inbox],
                    true,
                )
            }
        };
        let folder = match self
            .create_search_folder(account_id, parent.id, def.display)
            .await
        {
            Ok(f) => f,
            Err(Error::Conflict(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        let folder = if def.class == "IPF.Note" {
            folder
        } else {
            self.set_folder_class(account_id, folder.id, def.class)
                .await?
        };
        let crit = SearchCriteria {
            folder_id: folder.id,
            restriction: Some(restriction_bytes(&restriction)),
            scope,
            state: if deep { state::RECURSIVE } else { 0 },
            set_flags: if deep {
                CONTINUOUS_DEEP
            } else {
                CONTINUOUS_SHALLOW
            },
            frozen: None,
        };
        self.save_search_criteria(account_id, &crit).await?;
        Ok(Some(self.folder(account_id, folder.id).await?))
    }

    /// The folder row of a default folder the criteria of a default search folder exclude (`context[DefaultFolderType]`), if the
    /// mailbox has it.
    async fn excluded_folder_id(&self, account_id: i64, key: &str) -> Result<Option<i64>> {
        use crate::FolderRole;
        let role = match key {
            "deleteditems" => Some(FolderRole::DeletedItems),
            "drafts" => Some(FolderRole::Drafts),
            "junkemail" => Some(FolderRole::JunkEmail),
            "outbox" => Some(FolderRole::Outbox),
            _ => None,
        };
        if let Some(role) = role {
            return Ok(self
                .folder_by_role(account_id, role)
                .await
                .ok()
                .map(|f| f.id));
        }
        Ok(self
            .special_folder(account_id, key)
            .await
            .ok()
            .map(|f| f.id))
    }

    /// Creates a search folder below `parent_id`. No scope and the
    /// restriction "true" until the client sets its criteria. The caller checks the parent is not a search folder.
    pub async fn create_search_folder(
        &self,
        account_id: i64,
        parent_id: i64,
        name: &str,
    ) -> Result<Folder> {
        self.folder(account_id, parent_id).await?;
        if name.is_empty() {
            return Err(Error::Invalid("empty folder name".into()));
        }
        let siblings: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM folder WHERE account_id = ? AND parent_id = ? AND deleted = 0 AND display_name = ? COLLATE NOCASE")
            .bind(account_id)
            .bind(parent_id)
            .bind(name)
            .fetch_one(self.pool())
            .await?;
        if siblings > 0 {
            return Err(Error::Conflict(name.to_owned()));
        }
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        // Lab: a search folder created over MAPI has the container class IPF.Note.
        let id = insert_folder_raw(
            &mut tx,
            account_id,
            Some(parent_id),
            name,
            "IPF.Note",
            None,
            Some(SEARCH_SPECIAL),
            modseq,
        )
        .await?;
        sqlx::query("INSERT INTO search_folder (folder_id, account_id) VALUES (?, ?)")
            .bind(id)
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let folder = self.folder(account_id, id).await?;
        self.notify(account_id, None, folder.modseq);
        Ok(folder)
    }

    /// The criteria of every search folder of the mailbox.
    pub async fn search_folders(&self, account_id: i64) -> Result<Vec<SearchCriteria>> {
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT s.folder_id, s.restriction, s.scope, s.state, s.set_flags, s.frozen FROM search_folder s JOIN folder f ON f.id = s.folder_id \
             WHERE s.account_id = ? AND f.deleted = 0 ORDER BY s.folder_id",
        )
        .bind(account_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows.into_iter().map(from_row).collect())
    }

    /// The criteria of one search folder (`None`: not a search folder).
    pub async fn search_criteria(
        &self,
        account_id: i64,
        folder_id: i64,
    ) -> Result<Option<SearchCriteria>> {
        let row: Option<Row> = sqlx::query_as("SELECT folder_id, restriction, scope, state, set_flags, frozen FROM search_folder WHERE account_id = ? AND folder_id = ?")
            .bind(account_id)
            .bind(folder_id)
            .fetch_optional(self.pool())
            .await?;
        Ok(row.map(from_row))
    }

    /// Stores the criteria of a search folder. `scope` is sorted and deduplicated here. The change number of the mailbox
    /// advances so open tables of the folder reload.
    pub async fn save_search_criteria(&self, account_id: i64, c: &SearchCriteria) -> Result<()> {
        let mut scope = c.scope.clone();
        scope.sort_unstable();
        scope.dedup();
        let mut tx = self.begin_write().await?;
        let r = sqlx::query("UPDATE search_folder SET restriction = ?, scope = ?, state = ?, set_flags = ?, frozen = ? WHERE account_id = ? AND folder_id = ?")
            .bind(c.restriction.as_deref())
            .bind(format_scope(&scope))
            .bind(i64::from(c.state))
            .bind(i64::from(c.set_flags))
            .bind(c.frozen.as_deref().map(format_scope))
            .bind(account_id)
            .bind(c.folder_id)
            .execute(&mut *tx)
            .await?;
        if r.rows_affected() == 0 {
            return Err(Error::NotFound);
        }
        let modseq = next_modseq(&mut tx, account_id).await?;
        tx.commit().await?;
        self.notify(account_id, Some(c.folder_id), modseq);
        Ok(())
    }

    /// Forgets the criteria of deleted folders and removes them from the scope of the dynamic searches.
    pub(crate) async fn forget_search_folders(
        &self,
        account_id: i64,
        deleted: &[i64],
    ) -> Result<()> {
        let mut tx = self.begin_write().await?;
        for id in deleted {
            sqlx::query("DELETE FROM search_folder WHERE account_id = ? AND folder_id = ?")
                .bind(account_id)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        let rows: Vec<(i64, String, i64)> = sqlx::query_as(
            "SELECT folder_id, scope, state FROM search_folder WHERE account_id = ?",
        )
        .bind(account_id)
        .fetch_all(&mut *tx)
        .await?;
        for (id, scope, st) in rows {
            if st as u32 & state::STATIC != 0 {
                continue;
            }
            let ids = parse_scope(&scope);
            let kept: Vec<i64> = ids
                .iter()
                .copied()
                .filter(|i| !deleted.contains(i))
                .collect();
            if kept.len() != ids.len() {
                sqlx::query("UPDATE search_folder SET scope = ? WHERE folder_id = ?")
                    .bind(format_scope(&kept))
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }
}
