//! The Exchange Management Shell commands, end to end on a store: the parameters bind like PowerShell binds them, the
//! output is the cmdlet's default view, the errors have Exchange's texts, and the directory behaves as configured.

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

use ex_directory::SenderContext;

async fn setup(l: &Lab) {
    for n in ["alice", "bob", "carol", "dave"] {
        l.ok(&format!("New-Mailbox -Name {n} -UserPrincipalName {n}@contoso.com -Password secret1")).await;
    }
    l.ok("New-DistributionGroup -Name sales -PrimarySmtpAddress sales@contoso.com").await;
    l.ok("Add-DistributionGroupMember -Identity sales -Member carol@contoso.com").await;
}

fn ctx(account: i64) -> SenderContext {
    SenderContext { account: Some(account), authenticated: true, ..Default::default() }
}

#[tokio::test]
async fn moderation_settings_validate_and_show() {
    let l = lab().await;
    setup(&l).await;
    assert_eq!(l.err("Set-Mailbox bob -ModerationEnabled $true").await, "You need to add at least one moderator when message approval is turned on.");
    l.ok("Set-Mailbox bob -ModerationEnabled $true -ModeratedBy alice@contoso.com -SendModerationNotifications Internal").await;
    let out = sq(&l.ok("Get-Mailbox bob --fl ModerationEnabled,ModeratedBy,SendModerationNotifications").await);
    assert!(out.contains("ModerationEnabled : True") && out.contains("alice") && out.contains("SendModerationNotifications : Internal"), "{out}");
    assert!(l.err("Set-Mailbox bob -SendModerationNotifications Sometimes").await.contains("TransportModerationNotificationFlags"));
    // Duplicates are dropped silently.
    l.ok("Set-Mailbox bob -ModeratedBy alice@contoso.com,alice@contoso.com").await;
    let snap = l.snap().await;
    assert_eq!(snap.moderation(ex_directory::Target::Account(l.id("bob@contoso.com").await)).moderated_by.len(), 1);
    // A group without ModeratedBy and without owners needs moderators; ManagedBy stands in for them.
    assert!(l.err("Set-DistributionGroup sales -ModerationEnabled $true").await.contains("at least one moderator"));
    l.ok("Set-DistributionGroup sales -ManagedBy alice@contoso.com").await;
    l.ok("Set-DistributionGroup sales -ModerationEnabled $true -BypassModerationFromSendersOrMembers dave@contoso.com").await;
    let out = sq(&l.ok("Get-DistributionGroup sales --fl ModerationEnabled,BypassModerationFrom").await);
    assert!(out.contains("ModerationEnabled : True") && out.contains("BypassModerationFrom : {contoso.com/Users/dave}"), "{out}");
    // Null clears both lists.
    l.ok("Set-DistributionGroup sales -BypassModerationFromSendersOrMembers $null").await;
    let snap = l.snap().await;
    let g = snap.resolve("sales@contoso.com").unwrap();
    let ex_directory::Recipient::Group(g) = g else { panic!() };
    assert!(snap.moderation(ex_directory::Target::Group(g.id)).bypass.is_empty());
}

#[tokio::test]
async fn moderated_recipients_are_held_unless_exempt() {
    let l = lab().await;
    setup(&l).await;
    l.ok("Set-DistributionGroup sales -ManagedBy alice@contoso.com -ModerationEnabled $true -ModeratedBy bob@contoso.com").await;
    l.ok("Set-Mailbox carol -ModerationEnabled $true -ModeratedBy bob@contoso.com -BypassModerationFromSendersOrMembers sales@contoso.com").await;
    let snap = l.snap().await;
    let (alice, bob, carol, dave) = (l.id("alice@contoso.com").await, l.id("bob@contoso.com").await, l.id("carol@contoso.com").await, l.id("dave@contoso.com").await);
    // Dave is on no list: the group is held (and not expanded), carol (a member) is not reached through it.
    let cat = snap.categorize(ctx(dave), &["sales@contoso.com"]);
    assert!(cat.delivery.accounts.is_empty(), "{cat:?}");
    assert_eq!(cat.moderated.len(), 1);
    assert_eq!(cat.moderated[0].moderators, ["bob@contoso.com"]);
    // The owner and the moderator are exempt.
    let cat = snap.categorize(ctx(bob), &["sales@contoso.com"]);
    assert!(cat.moderated.is_empty() && cat.delivery.accounts.contains(&carol));
    // The group's owner passes the group, but carol (a moderated mailbox of her own) holds the copy for her.
    let cat = snap.categorize(ctx(alice), &["sales@contoso.com"]);
    assert!(cat.delivery.accounts.is_empty() && cat.moderated.len() == 1 && cat.moderated[0].address == "carol@contoso.com");
    // An external sender is held.
    let cat = snap.categorize(SenderContext { account: None, authenticated: true, ..Default::default() }, &["sales@contoso.com"]);
    assert_eq!(cat.moderated.len(), 1);
    // The mailbox: a member of the bypass group goes through, dave does not.
    assert_eq!(snap.categorize(ctx(dave), &["carol@contoso.com"]).moderated.len(), 1);
    // A recipient the moderator approved is not held again.
    let state = ex_directory::MessageState { approved: vec!["carol@contoso.com".into()], ..Default::default() };
    let cat = snap.categorize_with(ctx(dave), &["carol@contoso.com"], &state);
    assert!(cat.moderated.is_empty() && cat.delivery.accounts == [carol]);
    // Moderation off again: delivered.
    l.ok("Set-Mailbox carol -ModerationEnabled $false").await;
    let snap = l.snap().await;
    assert!(snap.categorize(ctx(dave), &["carol@contoso.com"]).moderated.is_empty());
}

#[tokio::test]
async fn new_distribution_group_takes_the_moderation_parameters() {
    let l = lab().await;
    setup(&l).await;
    l.ok("New-DistributionGroup -Name board -PrimarySmtpAddress board@contoso.com -ModerationEnabled $true -ModeratedBy alice@contoso.com -SendModerationNotifications Internal").await;
    let out = sq(&l.ok("Get-DistributionGroup board --fl ModerationEnabled,ModeratedBy,SendModerationNotifications").await);
    assert!(out.contains("ModerationEnabled : True") && out.contains("alice") && out.contains("SendModerationNotifications : Internal"), "{out}");
    // Moderation without moderators or owners is refused, and no group is left behind.
    assert!(l.err("New-DistributionGroup -Name club -PrimarySmtpAddress club@contoso.com -ModerationEnabled $true").await.contains("at least one moderator"));
    assert!(l.snap().await.resolve("club@contoso.com").is_none());
    // The owners moderate when ModeratedBy is empty.
    l.ok("New-DistributionGroup -Name staff -PrimarySmtpAddress staff@contoso.com -ManagedBy alice@contoso.com -ModerationEnabled $true").await;
    let out = sq(&l.ok("Get-DistributionGroup staff --fl ModerationEnabled").await);
    assert!(out.contains("ModerationEnabled : True"), "{out}");
}

#[tokio::test]
async fn transport_rules_take_the_moderation_actions() {
    let l = lab().await;
    setup(&l).await;
    l.ok("New-TransportRule -Name Budget -SubjectContainsWords Budget -ModerateMessageByUser carol@contoso.com,dave@contoso.com").await;
    let out = sq(&l.ok("Get-TransportRule Budget --fl ModerateMessageByUser,ModerateMessageByManager").await);
    assert!(out.contains("carol") && out.contains("dave") && out.contains("ModerateMessageByManager : False"), "{out}");
    l.ok("Set-TransportRule Budget -ModerateMessageByUser $null -ModerateMessageByManager $true").await;
    let out = sq(&l.ok("Get-TransportRule Budget --fl ModerateMessageByUser,ModerateMessageByManager").await);
    assert!(out.contains("ModerateMessageByManager : True") && !out.contains("carol"), "{out}");
    let rules = ex_directory::transport::rules::load_all(&l.store).await.unwrap();
    assert!(rules.iter().all(|r| r.actions.windows(2).all(|w| w[0].rank() <= w[1].rank())));
}
