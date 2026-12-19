//! Additive helpers for the MAPI public folder logon.

use crate::store::{current_modseq, insert_folder_raw};
use crate::{Folder, FolderRole, Result, Store};

/// Internal folders of the public store the logon response names besides the IPM subtree:
/// `(special key, display name)`. Both hang below the root folder.
const PUBLIC_SYSTEM_FOLDERS: &[(&str, &str, &str)] = &[
    ("nonipm", "NON_IPM_SUBTREE", "@root"),
    ("eforms", "EFORMS REGISTRY", "nonipm"),
];

/// The organization setting `MapiHttpEnabled`, kept as a
/// directory setting.
const ORG_MAPI_HTTP_ENABLED: &str = "org.MapiHttpEnabled";

impl Store {
    /// Is MAPI over HTTP enabled for the organization? Like Exchange 2016/2019 it defaults to `true`.
    pub async fn org_mapi_http_enabled(&self) -> Result<bool> {
        Ok(self
            .dir_meta(ORG_MAPI_HTTP_ENABLED)
            .await?
            .is_none_or(|v| !v.eq_ignore_ascii_case("false")))
    }

    /// Sets the organization's `MapiHttpEnabled`.
    pub async fn set_org_mapi_http_enabled(&self, enabled: bool) -> Result<()> {
        self.set_dir_meta(
            ORG_MAPI_HTTP_ENABLED,
            Some(if enabled { "True" } else { "False" }),
        )
        .await
    }

    /// Creates the NON_IPM_SUBTREE and EFORMS REGISTRY folders of the public folder store when missing
    /// (idempotent). Returns `(non-IPM subtree, EForms registry)`.
    pub async fn ensure_public_system_folders(&self) -> Result<(Folder, Folder)> {
        let acct = self.public_account().await?;
        self.ensure_special_folders(acct.id).await?;
        let mut tx = self.begin_write().await?;
        let mut have: Vec<(i64, Option<String>)> = sqlx::query_as("SELECT id, special FROM folder WHERE account_id = ? AND deleted = 0 AND special IN ('nonipm', 'eforms')")
            .bind(acct.id)
            .fetch_all(&mut *tx)
            .await?;
        let root: i64 = sqlx::query_scalar(
            "SELECT id FROM folder WHERE account_id = ? AND deleted = 0 AND role = ?",
        )
        .bind(acct.id)
        .bind(FolderRole::Root.as_str())
        .fetch_one(&mut *tx)
        .await?;
        let modseq = current_modseq(&mut tx, acct.id).await?;
        for (key, name, parent) in PUBLIC_SYSTEM_FOLDERS {
            if have.iter().any(|(_, s)| s.as_deref() == Some(*key)) {
                continue;
            }
            let parent_id = if *parent == "@root" {
                root
            } else {
                have.iter()
                    .find(|(_, s)| s.as_deref() == Some(*parent))
                    .map_or(root, |(id, _)| *id)
            };
            let id = insert_folder_raw(
                &mut tx,
                acct.id,
                Some(parent_id),
                name,
                "IPF.Note",
                None,
                Some(key),
                modseq,
            )
            .await?;
            have.push((id, Some((*key).to_owned())));
        }
        tx.commit().await?;
        let non_ipm = self.special_folder(acct.id, "nonipm").await?;
        let eforms = self.special_folder(acct.id, "eforms").await?;
        Ok((non_ipm, eforms))
    }
}
