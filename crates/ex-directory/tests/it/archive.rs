//! In-Place Archive cmdlets (analysis/105-archive-trace.md).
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


fn sq(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[tokio::test]
async fn enable_disable_archive_and_get_mailbox_fields() {
    let l = lab().await;
    l.ok("New-Mailbox -Name ann -UserPrincipalName ann@contoso.com -Password secret1").await;
    let before = sq(&l.ok("Get-Mailbox ann --fl ArchiveGuid,ArchiveName,ArchiveDatabase,ArchiveQuota,ArchiveWarningQuota,ArchiveStatus,ArchiveState").await);
    assert!(before.contains("ArchiveGuid : 00000000-0000-0000-0000-000000000000"), "{before}");
    assert!(before.contains("ArchiveName : {}"), "{before}");
    assert!(before.contains("ArchiveQuota : 100 GB (107,374,182,400 bytes)"), "{before}");
    assert!(before.contains("ArchiveWarningQuota : 90 GB (96,636,764,160 bytes)"), "{before}");
    assert!(before.contains("ArchiveState : None") && before.contains("ArchiveStatus : None"), "{before}");
    l.ok("Disable-Mailbox ann -Archive").await;
    let out = l.ok("Enable-Mailbox ann -Archive").await;
    assert!(out.contains("ArchiveGuid"), "{out}");
    let after = sq(&l.ok("Get-Mailbox ann --fl ArchiveGuid,ArchiveName,ArchiveDatabase,ArchiveState").await);
    assert!(after.contains("ArchiveState : Local"), "{after}");
    assert!(after.contains("ArchiveName : {In-Place Archive -ann}"), "{after}");
    assert!(after.contains("ArchiveDatabase : Mailbox Database"), "{after}");
    assert!(!after.contains("ArchiveGuid : 00000000"), "{after}");
    // ErrorArchiveAlreadyPresent
    let e = l.err("Enable-Mailbox ann -Archive").await;
    assert!(e.contains("already has an archive. This task doesn't support multiple archives per recipient."), "{e}");
    let guid = ex_directory_guid(&l, "ann").await;
    // The archive is invisible to the directory: one mailbox.
    assert_eq!(l.store.accounts().await.unwrap().len(), 1);
    let link = l.store.archive_of(l.id("ann@contoso.com").await).await.unwrap().unwrap();
    assert_eq!(link.guid.to_string(), guid);
    // Disable keeps the GUID for the next enable.
    l.ok("Disable-Mailbox ann -Archive").await;
    let off = sq(&l.ok("Get-Mailbox ann --fl ArchiveGuid,ArchiveState").await);
    assert!(off.contains("ArchiveGuid : 00000000") && off.contains("ArchiveState : None"), "{off}");
    l.ok("Enable-Mailbox ann -Archive").await;
    assert_eq!(ex_directory_guid(&l, "ann").await, guid);
}

async fn ex_directory_guid(l: &Lab, who: &str) -> String {
    let o = sq(&l.ok(&format!("Get-Mailbox {who} --fl ArchiveGuid")).await);
    o.rsplit(' ').next().unwrap().to_owned()
}

#[tokio::test]
async fn archive_name_guid_and_quota_rules() {
    let l = lab().await;
    l.ok("New-Mailbox -Name ann -UserPrincipalName ann@contoso.com -Password secret1").await;
    l.ok("New-Mailbox -Name bob -UserPrincipalName bob@contoso.com -Password secret1").await;
    l.ok("Enable-Mailbox ann -Archive -ArchiveName 'Ann Old Mail' -ArchiveGuid 11111111-2222-3333-4444-555555555555").await;
    let o = sq(&l.ok("Get-Mailbox ann --fl ArchiveGuid,ArchiveName").await);
    assert!(o.contains("11111111-2222-3333-4444-555555555555") && o.contains("{Ann Old Mail}"), "{o}");
    // a GUID of another archive is refused
    let e = l.err("Enable-Mailbox bob -Archive -ArchiveGuid 11111111-2222-3333-4444-555555555555").await;
    assert!(e.contains("already used"), "{e}");
    l.ok("Set-Mailbox ann -ArchiveName 'Renamed'").await;
    assert!(sq(&l.ok("Get-Mailbox ann --fl ArchiveName").await).contains("{Renamed}"));
    // quotas: the order is checked while the mailbox's own limits apply
    l.ok("Set-Mailbox ann -UseDatabaseQuotaDefaults $false -ArchiveQuota 5GB -ArchiveWarningQuota 4GB").await;
    let e = l.err("Set-Mailbox ann -ArchiveWarningQuota 6GB").await;
    assert!(e.contains("The value of property 'ArchiveWarningQuota' must be less than or equal to that of property 'ArchiveQuota'"), "{e}");
    l.ok("Set-Mailbox ann -ArchiveQuota Unlimited").await;
    assert!(sq(&l.ok("Get-Mailbox ann --fl ArchiveQuota").await).contains("ArchiveQuota : Unlimited"));
    // removing the mailbox removes its archive
    l.ok("Remove-Mailbox ann -Confirm:$false").await;
    let n: i64 = {
        // the archive account is gone: no archive link is left
        l.store.archive_by_guid("11111111-2222-3333-4444-555555555555".parse().unwrap()).await.unwrap().is_some() as i64
    };
    assert_eq!(n, 0);
}

#[tokio::test]
async fn mailbox_statistics_archive() {
    let l = lab().await;
    l.ok("New-Mailbox -Name ann -UserPrincipalName ann@contoso.com -Password secret1").await;
    let e = l.err("Get-MailboxStatistics ann -Archive").await;
    assert!(e.contains("The Archive Mailbox is not enabled for"), "{e}");
    l.ok("Enable-Mailbox ann -Archive").await;
    // a never-used archive has no data and a warning
    let (o, w) = l.try_run("Get-MailboxStatistics ann -Archive").await.unwrap();
    assert!(o.trim().is_empty(), "{o}");
    assert!(w.contains("hasn't logged on to mailbox"), "{w}");
    let id = l.id("ann@contoso.com").await;
    l.store.archive_mark_active(id).await.unwrap();
    let archive = l.store.archive_of(id).await.unwrap().unwrap().archive_id;
    l.store.record_logon(archive).await.unwrap();
    let o = sq(&l.ok("Get-MailboxStatistics ann -Archive --fl ItemCount,IsArchiveMailbox,DisplayName").await);
    assert!(sq(&l.ok("Get-Mailbox ann --fl ArchiveStatus").await).contains("ArchiveStatus : None"), "lab: None even in use");
    assert!(o.contains("ItemCount : 0") && o.contains("IsArchiveMailbox : True") && o.contains("DisplayName : In-Place Archive -"), "{o}");
    // A disabled archive that comes back is still one that was opened (`DisableMailbox` clears `ArchiveStatus`, the store keeps its row).
    l.ok("Disable-Mailbox ann -Archive").await;
    l.ok("Enable-Mailbox ann -Archive").await;
    let (_, w) = l.try_run("Get-MailboxStatistics ann -Archive").await.unwrap();
    assert!(!w.contains("hasn't logged on"), "{w}");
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

async fn count(l: &Lab, acct: i64, folder: i64) -> usize {
    let _ = acct;
    l.store.items(acct, folder).await.unwrap().len()
}

#[tokio::test]
async fn assistant_moves_old_items_to_the_archive() {
    use ex_store::{Flags, FolderRole};
    let l = lab().await;
    l.ok("New-Mailbox -Name ann -UserPrincipalName ann@contoso.com -Password secret1").await;
    let ann = l.id("ann@contoso.com").await;
    let msg = b"Subject: x\r\n\r\nbody\r\n";
    let old = chrono::Utc::now() - chrono::Duration::days(800);
    let fresh = chrono::Utc::now() - chrono::Duration::days(30);
    let inbox = l.store.folder_by_role(ann, FolderRole::Inbox).await.unwrap();
    let sent = l.store.folder_by_role(ann, FolderRole::SentItems).await.unwrap();
    let ipm = l.store.folder_by_role(ann, FolderRole::MsgFolderRoot).await.unwrap();
    let proj = l.store.create_folder(ann, ipm.id, "Projects", "IPF.Note").await.unwrap();
    let q1 = l.store.create_folder(ann, proj.id, "Q1", "IPF.Note").await.unwrap();
    for (f, when) in [(inbox.id, old), (inbox.id, fresh), (sent.id, old), (q1.id, old)] {
        l.store.append_message(ann, f, msg, Flags::default(), &[], Some(when)).await.unwrap();
    }
    l.ok("Set-Mailbox ann -RetentionPolicy 'Default MRM Policy'").await;
    // No archive: nothing is moved, nothing fails (ElcTagSubAssistant.MapPolicyForArchive returns early).
    let s = ex_directory::mrm::run_mailbox(&l.store, ann, chrono::Utc::now()).await.unwrap();
    assert_eq!(s.items_archived, 0);
    assert_eq!(count(&l, ann, inbox.id).await, 2);
    l.ok("Enable-Mailbox ann -Archive").await;
    let s = ex_directory::mrm::run_mailbox(&l.store, ann, chrono::Utc::now()).await.unwrap();
    assert_eq!(s.items_archived, 3, "{s:?}");
    // The source copies are gone for good (hard delete: nothing in Recoverable Items).
    assert_eq!(count(&l, ann, inbox.id).await, 1);
    assert_eq!(count(&l, ann, sent.id).await, 0, "the lab moves Sent Items too");
    assert_eq!(count(&l, ann, q1.id).await, 0);
    assert_eq!(l.store.usage(ann).await.unwrap().deleted_items, 0);
    // The archive has the folder path below its IPM root, plain folders, the items copied.
    let link = l.store.archive_of(ann).await.unwrap().unwrap();
    let a = link.archive_id;
    let aipm = l.store.folder_by_role(a, FolderRole::MsgFolderRoot).await.unwrap();
    let all = l.store.folders(a).await.unwrap();
    let child = |p: i64, n: &str| all.iter().find(|f| f.parent_id == Some(p) && f.display_name == n).map(|f| f.id);
    let a_inbox = child(aipm.id, "Inbox").expect("Inbox below the archive's IPM root");
    assert_ne!(Some(a_inbox), Some(l.store.folder_by_role(a, FolderRole::Inbox).await.unwrap().id));
    let a_proj = child(aipm.id, "Projects").expect("Projects");
    let a_q1 = child(a_proj, "Q1").expect("Projects/Q1");
    assert_eq!((count(&l, a, a_inbox).await, count(&l, a, a_q1).await), (1, 1));
    // The next pass finds nothing to do.
    let s = ex_directory::mrm::run_mailbox(&l.store, ann, chrono::Utc::now()).await.unwrap();
    assert_eq!(s.items_archived, 0);
    assert_eq!(count(&l, a, a_inbox).await, 1);
}

/// A mailbox on litigation hold is removed or disabled only with -IgnoreLegalHold (the lab's texts).
#[tokio::test]
async fn a_litigation_hold_refuses_remove_and_disable() {
    let l = lab().await;
    l.ok("New-Mailbox -Name held -UserPrincipalName held@contoso.com -Password x").await;
    l.ok("Enable-Mailbox held -Archive").await;
    l.ok("Set-Mailbox held -LitigationHoldEnabled $true").await;
    let e = l.err("Disable-Mailbox held -Archive -Confirm:$false").await;
    assert!(e.contains("Exchange can't disable the mailbox \"") && e.contains("because it is on litigation hold."), "{e}");
    let e = l.err("Remove-Mailbox held -Confirm:$false").await;
    assert!(e.contains("Exchange can't remove the mailbox \"") && e.contains("because it is on litigation hold."), "{e}");
    l.ok("Disable-Mailbox held -Archive -IgnoreLegalHold -Confirm:$false").await;
    l.ok("Remove-Mailbox held -IgnoreLegalHold -Confirm:$false").await;
    assert!(l.store.account_by_address("held@contoso.com").await.unwrap().is_none());
}
