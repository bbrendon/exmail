//! Messaging records management: the retention cmdlets, and a Managed Folder Assistant pass over a store with dated items.
#![allow(dead_code)]

use ex_directory::shell::{Env, run};
use ex_directory::{Directory, Options};
use ex_store::Store;
use std::time::Duration;

struct Lab {
    _dir: tempfile::TempDir,
    store: Store,
    env: Env,
}

async fn lab() -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let env = Env {
        hostname: "dc1.contoso.com".into(),
        domains: vec!["contoso.com".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: dir.path().to_path_buf(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    Lab {
        _dir: dir,
        store,
        env,
    }
}

impl Lab {
    fn data(&self) -> &std::path::Path {
        self._dir.path()
    }
    /// Runs `cmd`, returns `(stdout, stderr)` or the error text.
    async fn try_run(&self, line: &str) -> Result<(String, String), String> {
        let args: Vec<String> = shlex(line);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(&self.store, &self.env, &args, &mut out, &mut err)
            .await
            .map_err(|e| e.0)?;
        Ok((
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        ))
    }
    async fn ok(&self, line: &str) -> String {
        match self.try_run(line).await {
            Ok((o, _)) => o,
            Err(e) => panic!("{line}: {e}"),
        }
    }
    async fn err(&self, line: &str) -> String {
        self.try_run(line).await.expect_err(line)
    }
    async fn warn(&self, line: &str) -> String {
        self.try_run(line).await.unwrap().1
    }
    async fn id(&self, address: &str) -> i64 {
        self.store
            .account_by_address(address)
            .await
            .unwrap()
            .unwrap()
            .id
    }
    async fn snap(&self) -> std::sync::Arc<ex_directory::Snapshot> {
        Directory::with_options(
            self.store.clone(),
            Options {
                poll_interval: Duration::ZERO,
            },
        )
        .snapshot()
        .await
        .unwrap()
    }
}

/// Collapses runs of white space: the values of a Format-List output without the column alignment.
fn sq(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Splits like a shell: spaces separate, single and double quotes group.
fn shlex(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut q, mut any) = (Vec::new(), String::new(), None, false);
    for c in s.chars() {
        match (q, c) {
            (Some(x), c) if c == x => q = None,
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                q = Some(c);
                any = true;
            }
            (None, ' ') => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            (None, c) => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}


#[tokio::test]
async fn default_tags_and_policies_match_the_lab() {
    let l = lab().await;
    let t = l.ok("Get-RetentionPolicyTag").await;
    assert!(t.contains("1 Week Delete") && t.contains("Personal") && t.contains("Managed Content Settings"), "{t}");
    assert!(!t.contains("ModeratedRecipients"), "system tags need -IncludeSystemTags");
    assert!(l.ok("Get-RetentionPolicyTag -IncludeSystemTags").await.contains("ModeratedRecipients"));
    let o = sq(&l.ok("Get-RetentionPolicyTag 'Default 2 year move to archive' --fl").await);
    for want in ["RetentionAction : MoveToArchive", "AgeLimitForRetention : 730.00:00:00", "Type : All", "RetentionId : 9acbb441-faf8-40dd-b967-b3867bdf399c"] {
        assert!(o.contains(want), "{want} in {o}");
    }
    let p = sq(&l.ok("Get-RetentionPolicy").await);
    assert!(p.contains("Default MRM Policy") && p.contains("ArbitrationMailbox"), "{p}");
    assert!(l.err("Get-RetentionPolicyTag Nope").await.contains("couldn't be found on 'dc1.contoso.com'"));
}

#[tokio::test]
async fn tag_validation_follows_the_task() {
    let l = lab().await;
    assert!(l.err("New-RetentionPolicyTag t1 -Type Personal -RetentionEnabled $true").await.contains("The retention age limit must be specified when retention is enabled."));
    assert!(l.err("New-RetentionPolicyTag t1 -Type Personal -MessageClass Foo").await.contains("The message class 'Foo' is not in a valid message class"));
    assert!(l.err("New-RetentionPolicyTag t1 -Type Inbox -RetentionAction MoveToArchive -AgeLimitForRetention 10 -RetentionEnabled $true").await.contains("MoveToArchive can only be applied to tags of type default"));
    assert!(l.err("New-RetentionPolicyTag t1 -Type RecoverableItems -RetentionAction PermanentlyDelete -AgeLimitForRetention 10 -RetentionEnabled $true").await.contains("only valid RetentionAction is MoveToArchive"));
    assert!(l.err("New-RetentionPolicyTag t1 -Type Inbox -MessageClass VoiceMail").await.contains("Only default tag (Type equals 'ALL') can have a custom MessageClass"));
    assert!(l.err("New-RetentionPolicyTag t1 -Type Personal -AgeLimitForRetention 00:00:10").await.contains("is out of range. The valid range is from 1.00:00:00 to 24855.03:14:07."));
    assert!(l.err("New-RetentionPolicyTag t1 -RetentionId 9acbb441-faf8-40dd-b967-b3867bdf399c").await.contains("is already in use by retention policy tag 'Default 2 year move to archive'"));
    assert!(l.err("New-RetentionPolicyTag t1 -Type Bogus").await.contains("Unable to match the identifier name Bogus"));
    l.ok("New-RetentionPolicyTag t1 -Type ManagedCustomFolder -RetentionEnabled $true -AgeLimitForRetention 30").await;
    let o = sq(&l.ok("Get-RetentionPolicyTag t1 --fl Type,RetentionEnabled,AgeLimitForRetention").await);
    assert_eq!(o, "Type : Personal RetentionEnabled : True AgeLimitForRetention : 30.00:00:00");
    assert!(l.err("New-RetentionPolicyTag t1").await.contains("already exists"));
    assert!(l.err("Set-RetentionPolicyTag t1 -RetentionAction MoveToFolder").await.contains("Retention action 'MoveToFolder' is not allowed"));
    l.ok("Set-RetentionPolicyTag t1 -AgeLimitForRetention 45 -Comment hello").await;
    assert!(sq(&l.ok("Get-RetentionPolicyTag t1 --fl AgeLimitForRetention,Comment").await).contains("45.00:00:00 Comment : hello"));
}

#[tokio::test]
async fn policy_validation_and_links() {
    let l = lab().await;
    l.ok("New-RetentionPolicyTag in7 -Type Inbox -RetentionEnabled $true -AgeLimitForRetention 7").await;
    l.ok("New-RetentionPolicyTag in9 -Type Inbox -RetentionEnabled $true -AgeLimitForRetention 9").await;
    assert!(l.err("New-RetentionPolicy p1 -RetentionPolicyTagLinks nope").await.contains("No retention policy tag with name 'nope' was found"));
    assert!(l.err("New-RetentionPolicy p1 -RetentionPolicyTagLinks in7,in9").await.contains("has multiple tags with Type 'Inbox'"));
    // Duplicate links collapse.
    l.ok("New-RetentionPolicy p1 -RetentionPolicyTagLinks in7,in7,'1 Week Delete'").await;
    let o = sq(&l.ok("Get-RetentionPolicy p1 --fl RetentionPolicyTagLinks").await);
    assert_eq!(o, "RetentionPolicyTagLinks : {in7, 1 Week Delete}");
    assert!(l.err("New-RetentionPolicy p1").await.contains("already exists"));
    assert!(l.err("Remove-RetentionPolicy nope").await.contains("couldn't be found"));
    l.ok("Set-RetentionPolicy p1 -RetentionPolicyTagLinks @{Remove='1 Week Delete'}").await;
    assert_eq!(sq(&l.ok("Get-RetentionPolicy p1 --fl RetentionPolicyTagLinks").await), "RetentionPolicyTagLinks : {in7}");
    l.ok("Set-RetentionPolicy p1 -IsDefault $true").await;
    assert!(l.err("Remove-RetentionPolicy p1").await.contains("can't be removed"));
    l.ok("Set-RetentionPolicy p1 -IsDefault $false").await;
    // A tag is renamed in the links, and removed from them.
    l.ok("Set-RetentionPolicyTag in7 -Name in7b").await;
    assert!(sq(&l.ok("Get-RetentionPolicy p1 --fl RetentionPolicyTagLinks").await).contains("in7b"));
    l.ok("Remove-RetentionPolicyTag in7b").await;
    assert_eq!(sq(&l.ok("Get-RetentionPolicy p1 --fl RetentionPolicyTagLinks").await), "RetentionPolicyTagLinks : {}");
    l.ok("Remove-RetentionPolicy p1").await;
}

#[tokio::test]
async fn mailbox_policy_assignment() {
    let l = lab().await;
    l.store.create_account("ann@contoso.com", "Ann", None).await.unwrap();
    assert!(l.err("Set-Mailbox ann -RetentionPolicy Nope").await.contains("The retention policy \"Nope\" was not found."));
    assert!(sq(&l.ok("Get-Mailbox ann --fl RetentionPolicy").await).ends_with("RetentionPolicy :"));
    l.ok("Set-Mailbox ann -RetentionPolicy 'Default MRM Policy'").await;
    assert!(sq(&l.ok("Get-Mailbox ann --fl RetentionPolicy").await).contains("RetentionPolicy : Default MRM Policy"));
    l.ok("Set-Mailbox ann -RetentionPolicy $null").await;
    assert!(sq(&l.ok("Get-Mailbox ann --fl RetentionPolicy").await).ends_with("RetentionPolicy :"));
    assert!(l.err("Start-ManagedFolderAssistant nobody").await.contains("The specified mailbox \"nobody\" doesn't exist."));
}

async fn inbox_count(l: &Lab, id: i64, role: ex_store::FolderRole) -> usize {
    let f = l.store.folder_by_role(id, role).await.unwrap();
    l.store.items(id, f.id).await.unwrap().len()
}

#[tokio::test]
async fn assistant_expires_items_by_folder_tag() {
    let l = lab().await;
    l.store.create_account("ann@contoso.com", "Ann", None).await.unwrap();
    l.store.create_account("bob@contoso.com", "Bob", None).await.unwrap();
    let (ann, bob) = (l.id("ann@contoso.com").await, l.id("bob@contoso.com").await);
    l.ok("New-RetentionPolicyTag inbox7 -Type Inbox -RetentionEnabled $true -AgeLimitForRetention 7 -RetentionAction DeleteAndAllowRecovery").await;
    l.ok("New-RetentionPolicyTag drafts7 -Type Drafts -RetentionEnabled $true -AgeLimitForRetention 7 -RetentionAction PermanentlyDelete").await;
    l.ok("New-RetentionPolicy p1 -RetentionPolicyTagLinks inbox7,drafts7,'1 Week Delete'").await;
    let msg = b"Subject: x\r\n\r\nbody\r\n";
    let old = chrono::Utc::now() - chrono::Duration::days(30);
    let fresh = chrono::Utc::now() - chrono::Duration::days(2);
    let mut ids = Vec::new();
    for id in [ann, bob] {
        for role in [ex_store::FolderRole::Inbox, ex_store::FolderRole::Drafts, ex_store::FolderRole::SentItems] {
            let f = l.store.folder_by_role(id, role).await.unwrap();
            for when in [old, fresh] {
                let it = l.store.append_message(id, f.id, msg, ex_store::Flags::default(), &[], Some(when)).await.unwrap();
                ids.push((id, role, it.id));
            }
        }
    }
    // Bob has no policy: nothing happens to him.
    l.ok("Set-Mailbox ann -RetentionPolicy p1").await;
    l.ok("Start-ManagedFolderAssistant ann").await;
    l.ok("Start-ManagedFolderAssistant bob").await;
    assert_eq!(inbox_count(&l, ann, ex_store::FolderRole::Inbox).await, 1, "the old inbox item expired");
    assert_eq!(inbox_count(&l, ann, ex_store::FolderRole::Drafts).await, 1, "the old draft is gone");
    assert_eq!(inbox_count(&l, ann, ex_store::FolderRole::SentItems).await, 2, "Sent Items has no tag of its type");
    assert_eq!(inbox_count(&l, bob, ex_store::FolderRole::Inbox).await, 2);
    assert!(l.store.mrm_config(bob).await.unwrap().is_none());
    // The old inbox item went to Recoverable Items; the old draft was destroyed.
    let stats = sq(&l.ok("Get-MailboxStatistics ann --fl DeletedItemCount").await);
    assert!(stats.contains("DeletedItemCount : 1"), "{stats}");
    // The configuration the clients read lists the policy's tags, and the folder and a kept item carry the tag.
    let cfg = l.store.mrm_config(ann).await.unwrap().expect("MRM configuration");
    assert!(cfg.tags.iter().any(|t| t.name == "inbox7") && cfg.tags.iter().any(|t| t.name == "1 Week Delete"));
    let inbox = l.store.folder_by_role(ann, ex_store::FolderRole::Inbox).await.unwrap();
    let fr = l.store.folder_retention(ann, inbox.id).await.unwrap();
    assert!(fr.policy_tag.is_some() && fr.period == Some(7));
    let kept = l.store.items(ann, inbox.id).await.unwrap();
    let ir = ex_store::mrm::RetentionProps::from_overlay(&l.store.item_overlay(ann, kept[0].id).await.unwrap());
    assert_eq!(ir.policy_tag, fr.policy_tag);
    assert!(ir.retention_date.is_some_and(|d| d > chrono::Utc::now()), "a fresh item expires in the future");
    // The pass is idempotent.
    let again = ex_directory::mrm::run_mailbox(&l.store, ann, chrono::Utc::now()).await.unwrap();
    assert_eq!((again.items_updated, again.items_soft_deleted, again.items_hard_deleted, again.folders_tagged), (0, 0, 0, 0));
    // Removing the policy removes the configuration.
    l.ok("Set-Mailbox ann -RetentionPolicy $null").await;
    l.ok("Start-ManagedFolderAssistant ann").await;
    assert!(l.store.mrm_config(ann).await.unwrap().is_none());
    let _ = ids;
}
