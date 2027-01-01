//! `Remove-Mailbox`, `Disable-Mailbox`, `Connect-Mailbox`, `Remove-StoreMailbox` and the disconnected rows of
//! `Get-MailboxStatistics` (analysis/124): the parameters, the errors with Exchange's texts, and what comes back.

use ex_directory::shell::{Env, run};
use ex_store::{Flags, FolderRole, Store};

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
    Lab { _dir: dir, store, env }
}

/// Splits at spaces; `DB` stands for the database's name.
fn words(line: &str) -> Vec<&str> {
    line.split(' ').map(|w| if w == "DB" { "Mailbox Database" } else { w }).collect()
}

impl Lab {
    async fn try_run(&self, args: &[&str]) -> Result<String, String> {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(&self.store, &self.env, &args, &mut out, &mut err).await.map_err(|e| e.0)?;
        Ok(String::from_utf8(out).unwrap())
    }
    /// Runs a command line without quoted arguments.
    async fn ok(&self, line: &str) -> String {
        self.try_run(&words(line)).await.unwrap_or_else(|e| panic!("{line}: {e}"))
    }
    async fn err(&self, line: &str) -> String {
        self.try_run(&words(line)).await.expect_err(line)
    }

    /// A mailbox with one message.
    async fn mailbox(&self, name: &str) -> i64 {
        self.ok(&format!("New-Mailbox -Name {name} -UserPrincipalName {name}@contoso.com -Password secret")).await;
        let a = self.store.account_by_address(&format!("{name}@contoso.com")).await.unwrap().unwrap();
        let inbox = self.store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap().id;
        self.store.append_message(a.id, inbox, b"Subject: kept\r\n\r\nx\r\n", Flags::default(), &[], None).await.unwrap();
        a.id
    }

    async fn there(&self, address: &str) -> bool {
        self.store.account_by_address(address).await.unwrap().is_some()
    }

    /// The GUID of the one disconnected mailbox of this address that is not an archive.
    async fn guid(&self, address: &str) -> String {
        let m = self.store.disconnected_mailboxes().await.unwrap();
        m.iter().find(|m| m.address == address && m.kind != "archive").expect("disconnected").guid.to_string()
    }

    async fn items(&self, address: &str) -> usize {
        let a = self.store.account_by_address(address).await.unwrap().unwrap();
        let inbox = self.store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap().id;
        self.store.items(a.id, inbox).await.unwrap().len()
    }
}

/// The database (its name has a space).
const DB: &str = "-Database DB";

#[tokio::test]
async fn disable_and_connect_give_the_user_the_mailbox_back() {
    let l = lab().await;
    l.mailbox("ann").await;
    l.ok("New-DistributionGroup -Name staff").await;
    l.ok("Add-DistributionGroupMember -Identity staff -Member ann").await;
    let what = l.ok("Disable-Mailbox ann -WhatIf").await;
    assert!(what.starts_with("What if: Disabling mailbox \"ann\" will remove the Exchange properties"), "{what}");
    assert!(l.there("ann@contoso.com").await);

    l.ok("Disable-Mailbox ann").await;
    assert!(!l.there("ann@contoso.com").await);
    assert!(!l.ok("Get-DistributionGroupMember staff").await.contains("ann"));
    assert!(l.err("Get-Mailbox ann").await.contains("couldn't be found"));
    assert_eq!(l.err("Get-MailboxStatistics ann").await, "The specified mailbox \"ann\" doesn't exist.");
    let guid = l.guid("ann@contoso.com").await;
    let listed = l.ok(&format!("Get-MailboxStatistics {DB} --fl DisplayName,ItemCount,DisconnectReason,MailboxGuid")).await;
    assert!(listed.contains("Disabled") && listed.contains(&guid), "{listed}");
    let one = l.ok(&format!("Get-MailboxStatistics {DB} -StoreMailboxIdentity {guid}")).await;
    assert!(one.contains("ann"), "{one}");

    assert_eq!(
        l.err(&format!("Connect-Mailbox {guid} {DB}")).await,
        "A command that prompts the user failed because the host program or the command type does not support user interaction. The host was attempting to request confirmation with the following message: Do you want to connect this mailbox to the user account \"contoso.com/Users/ann\" and use the alias \"ann\"?"
    );
    l.ok(&format!("Connect-Mailbox {guid} {DB} -Force")).await;
    assert_eq!(l.items("ann@contoso.com").await, 1);
    let a = l.store.account_by_address("ann@contoso.com").await.unwrap().unwrap();
    assert_eq!(a.password_hash.as_deref(), Some("hash:secret"));
    assert!(l.ok("Get-DistributionGroupMember staff").await.contains("ann"));
    assert!(l.store.disconnected_mailboxes().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_removed_mailbox_needs_a_user_and_brings_nothing_of_the_old_one() {
    let l = lab().await;
    l.mailbox("ann").await;
    l.mailbox("bob").await;
    l.ok("Remove-Mailbox ann").await;
    let guid = l.guid("ann@contoso.com").await;
    assert_eq!(
        l.err(&format!("Connect-Mailbox {guid} {DB}")).await,
        "Couldn't find any matching users. Use the -User parameter to specify the user to which this mailbox should be connected."
    );
    assert_eq!(
        l.err(&format!("Connect-Mailbox {guid} {DB} -User bob")).await,
        "This task expects mail-disabled recipients of type User. The specified recipient bob is mail-enabled or is the type UserMailbox. Please make sure that this recipient matches the required recipient type for this task."
    );
    assert_eq!(
        l.err(&format!("Connect-Mailbox {guid} {DB} -User nobody")).await,
        "Couldn't find object \"nobody\". Please make sure that it was spelled correctly or specify a different object."
    );
    let bob = l.err(&format!("Connect-Mailbox bob {DB}")).await;
    assert!(bob.starts_with("The mailbox that you specified is connected to \"bob\"."), "{bob}");
    assert_eq!(l.err(&format!("Connect-Mailbox ghost {DB}")).await, "Mailbox \"ghost\" doesn't exist on database \"Mailbox Database\".");

    // The address is free: a new mailbox takes it, and the old one goes to another.
    l.ok("New-Mailbox -Name ann2 -PrimarySmtpAddress ann@contoso.com -UserPrincipalName ann2@contoso.com -Password x").await;
    assert_eq!(l.items("ann@contoso.com").await, 0);
    l.ok(&format!("Connect-Mailbox {guid} {DB} -User carol@contoso.com -Alias carol")).await;
    assert_eq!(l.items("carol@contoso.com").await, 1);
    let c = l.store.account_by_address("carol@contoso.com").await.unwrap().unwrap();
    assert_eq!(c.password_hash, None);
}

/// The account of a shared mailbox is disabled: `-User` needs the switch of its kind, and without `-User` no user is offered
/// to a plain `Connect-Mailbox`.
#[tokio::test]
async fn the_kind_switch_goes_with_the_users_account() {
    let l = lab().await;
    l.ok("New-Mailbox -Name desk -Shared -PrimarySmtpAddress desk@contoso.com").await;
    l.mailbox("ann").await;
    l.ok("Disable-Mailbox desk").await;
    l.ok("Disable-Mailbox ann").await;
    let (desk, ann) = (l.guid("desk@contoso.com").await, l.guid("ann@contoso.com").await);
    let off = "The user's Active Directory account must be logon-disabled for linked, shared, or resource mailbox.";
    assert_eq!(l.err(&format!("Connect-Mailbox {ann} {DB} -User ann@contoso.com -Shared")).await, off);
    let on = "The user's Active Directory account must be logon-enabled for the user's mailbox.";
    assert_eq!(l.err(&format!("Connect-Mailbox {desk} {DB} -User desk@contoso.com")).await, on);
    assert!(l.err(&format!("Connect-Mailbox {desk} {DB}")).await.starts_with("Couldn't find any matching users."));
    l.ok(&format!("Connect-Mailbox {desk} {DB} -Shared -User desk@contoso.com")).await;
}

#[tokio::test]
async fn permanent_removal_and_the_store_cmdlets() {
    let l = lab().await;
    for name in ["ann", "bob", "cy"] {
        l.mailbox(name).await;
    }
    l.ok("Remove-Mailbox ann -Permanent $true").await;
    assert!(!l.there("ann@contoso.com").await);
    assert!(l.store.disconnected_mailboxes().await.unwrap().is_empty());

    l.ok("Remove-Mailbox bob").await;
    l.ok("Remove-Mailbox cy -Permanent $false").await;
    let (bob, cy) = (l.guid("bob@contoso.com").await, l.guid("cy@contoso.com").await);
    assert_eq!(
        l.err(&format!("Remove-StoreMailbox {DB} -Identity {bob} -MailboxState SoftDeleted")).await,
        format!("The operation could not be performed because mailbox {bob} was in state Disabled, which is different from the requested state SoftDeleted.")
    );
    assert!(l.err(&format!("Remove-StoreMailbox {DB} -Identity {bob}")).await.contains("MailboxState"));
    l.ok(&format!("Remove-StoreMailbox {DB} -Identity {bob} -MailboxState Disabled")).await;
    l.ok(&format!("Remove-Mailbox {DB} -StoreMailboxIdentity {cy}")).await;
    assert!(l.store.disconnected_mailboxes().await.unwrap().is_empty());
    assert_eq!(
        l.err(&format!("Get-MailboxStatistics -StoreMailboxIdentity {cy}")).await,
        "Parameter set cannot be resolved using the specified named parameters."
    );
    assert_eq!(l.err(&format!("Get-MailboxStatistics {DB} -StoreMailboxIdentity cy")).await, "The Guid format of StoreMailboxIdentity is invalid.");

    l.mailbox("di").await;
    let connected = l.ok(&format!("Get-MailboxStatistics {DB} --fl MailboxGuid")).await;
    let di = connected.lines().find_map(|line| line.split_once(':')).unwrap().1.trim().to_owned();
    assert_eq!(l.err(&format!("Remove-StoreMailbox {DB} -Identity {di} -MailboxState Disabled")).await, format!("The mailbox {di} isn't disconnected."));
    assert!(l.there("di@contoso.com").await);
}

#[tokio::test]
async fn a_held_mailbox_is_refused_and_with_the_switch_kept() {
    let l = lab().await;
    l.mailbox("ann").await;
    l.ok("Set-Mailbox ann -LitigationHoldEnabled $true").await;
    for (line, verb) in [("Disable-Mailbox ann", "disable"), ("Remove-Mailbox ann", "remove"), ("Remove-Mailbox ann -Permanent $true", "remove")] {
        let e = l.err(line).await;
        assert!(e.starts_with(&format!("Exchange can't {verb} the mailbox \"")) && e.ends_with("\" because it is on litigation hold."), "{line}: {e}");
    }
    assert!(l.there("ann@contoso.com").await);
    l.ok("Remove-Mailbox ann -IgnoreLegalHold").await;
    let m = l.store.disconnected_mailboxes().await.unwrap().remove(0);
    assert!(m.held);
    assert_eq!(m.items, 1);
}

#[tokio::test]
async fn an_archive_is_kept_with_its_mailbox_and_connected_again() {
    let l = lab().await;
    let ann = l.mailbox("ann").await;
    l.ok("Enable-Mailbox ann -Archive").await;
    let archive = l.store.archive_of(ann).await.unwrap().unwrap().archive_id;
    let inbox = l.store.folder_by_role(archive, FolderRole::Root).await.unwrap().id;
    l.store.append_message(archive, inbox, b"Subject: old\r\n\r\nx\r\n", Flags::default(), &[], None).await.unwrap();

    l.ok("Disable-Mailbox ann").await;
    let all = l.store.disconnected_mailboxes().await.unwrap();
    let kept = all.iter().find(|m| m.kind == "archive").expect("the archive is disconnected too").guid.to_string();
    let guid = l.guid("ann@contoso.com").await;
    assert_eq!(
        l.err(&format!("Connect-Mailbox {kept} {DB} -User ann@contoso.com")).await,
        format!("The disconnected mailbox '{kept}' cannot be connected as the mailbox for 'ann@contoso.com'.")
    );
    l.ok(&format!("Connect-Mailbox {guid} {DB} -Force")).await;
    let ann = l.store.account_by_address("ann@contoso.com").await.unwrap().unwrap().id;
    assert!(l.store.archive_of(ann).await.unwrap().is_none());
    l.ok(&format!("Connect-Mailbox {kept} {DB} -Archive")).await;
    let link = l.store.archive_of(ann).await.unwrap().expect("connected archive");
    assert_eq!(link.guid.to_string(), kept);
    assert_eq!(l.store.usage(link.archive_id).await.unwrap().items, 1);

}

/// `Disable-Mailbox -Archive`: a disconnected mailbox, which `Enable-Mailbox -Archive` brings back while it is kept.
#[tokio::test]
async fn a_disabled_archive_is_disconnected_and_comes_back_within_the_retention_time() {
    let l = lab().await;
    let ann = l.mailbox("ann").await;
    l.ok("Enable-Mailbox ann -Archive").await;
    let link = l.store.archive_of(ann).await.unwrap().unwrap();
    let root = l.store.folder_by_role(link.archive_id, FolderRole::Root).await.unwrap().id;
    l.store.append_message(link.archive_id, root, b"Subject: old\r\n\r\nx\r\n", Flags::default(), &[], None).await.unwrap();
    let guid = link.guid.to_string();

    l.ok("Disable-Mailbox ann -Archive").await;
    assert!(l.store.archive_of(ann).await.unwrap().is_none());
    let listed = l.ok(&format!("Get-MailboxStatistics {DB} --fl MailboxGuid,DisconnectReason")).await;
    assert!(listed.contains(&guid), "{listed}");
    // As in Exchange on premises: no role has the parameter the task class declares.
    assert!(l.err("Disable-Mailbox ann -Archive -PreventRecordingPreviousDatabase").await.contains("PreventRecordingPreviousDatabase"));

    l.ok("Enable-Mailbox ann -Archive").await;
    let back = l.store.archive_of(ann).await.unwrap().unwrap();
    assert_eq!(back.guid.to_string(), guid);
    assert_eq!(l.store.usage(back.archive_id).await.unwrap().items, 1);
    assert!(l.store.disconnected_mailboxes().await.unwrap().is_empty());

    // Past MailboxRetention it is destroyed, and the next one is new and empty.
    l.ok("Disable-Mailbox ann -Archive").await;
    let mut d = l.store.database_defaults().await.unwrap();
    d.mailbox_retention = Default::default();
    l.store.set_database_defaults(&d).await.unwrap();
    assert_eq!(l.store.purge_disconnected(std::time::SystemTime::now().into()).await.unwrap(), 1);
    assert!(l.store.disconnected_mailboxes().await.unwrap().is_empty());
    l.ok("Enable-Mailbox ann -Archive").await;
    let new = l.store.archive_of(ann).await.unwrap().unwrap();
    assert_ne!(new.guid.to_string(), guid);
    assert_eq!(l.store.usage(new.archive_id).await.unwrap().items, 0);
}

#[tokio::test]
async fn the_archive_of_a_held_mailbox_is_disabled_only_with_ignore_legal_hold() {
    let l = lab().await;
    let ann = l.mailbox("ann").await;
    l.ok("Enable-Mailbox ann -Archive").await;
    l.ok("Set-Mailbox ann -LitigationHoldEnabled $true").await;
    let e = l.err("Disable-Mailbox ann -Archive").await;
    assert!(e.contains("because it is on litigation hold"), "{e}");
    assert!(l.store.archive_of(ann).await.unwrap().is_some());
    l.ok("Disable-Mailbox ann -Archive -IgnoreLegalHold").await;
    let m = l.store.disconnected_mailboxes().await.unwrap().remove(0);
    assert!(m.held && m.kind == "archive");
}

/// Exchange keeps `DisabledArchiveGuid` on a disabled user.
#[tokio::test]
async fn a_disabled_archive_still_belongs_to_a_mailbox_disabled_and_connected_again() {
    let l = lab().await;
    for disable_archive_first in [true, false] {
        let name = if disable_archive_first { "ann" } else { "bob" };
        let id = l.mailbox(name).await;
        l.ok(&format!("Enable-Mailbox {name} -Archive")).await;
        let kept = l.store.archive_of(id).await.unwrap().unwrap().guid;
        if disable_archive_first {
            l.ok(&format!("Disable-Mailbox {name} -Archive")).await;
        }
        l.ok(&format!("Disable-Mailbox {name}")).await;
        let guid = l.guid(&format!("{name}@contoso.com")).await;
        l.ok(&format!("Connect-Mailbox {guid} {DB} -Force")).await;
        l.ok(&format!("Enable-Mailbox {name} -Archive")).await;
        let id = l.store.account_by_address(&format!("{name}@contoso.com")).await.unwrap().unwrap().id;
        assert_eq!(l.store.archive_of(id).await.unwrap().unwrap().guid, kept, "{name}");
    }
}
