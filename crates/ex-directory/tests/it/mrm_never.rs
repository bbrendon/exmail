//! "Never Delete": a personal tag with retention disabled or without an age limit, assigned to one item or folder, keeps
//! it from the folder's and the default tag.

use chrono::{Duration, Utc};
use ex_directory::shell::{Env, run};
use ex_store::{FolderRole, Store};
use uuid::Uuid;

struct Lab {
    _dir: tempfile::TempDir,
    store: Store,
    env: Env,
    ann: i64,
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
    store.create_account("ann@contoso.com", "Ann", None).await.unwrap();
    let ann = store.account_by_address("ann@contoso.com").await.unwrap().unwrap().id;
    Lab { _dir: dir, store, env, ann }
}

impl Lab {
    async fn try_run(&self, args: &[&str]) -> Result<String, String> {
        let args: Vec<String> = args.iter().map(|x| (*x).to_owned()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(&self.store, &self.env, &args, &mut out, &mut err).await.map_err(|e| e.0)?;
        Ok(String::from_utf8(out).unwrap())
    }
    async fn ok(&self, args: &[&str]) -> String {
        self.try_run(args).await.unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }
    async fn item(&self, role: FolderRole, days_old: i64) -> i64 {
        let f = self.store.folder_by_role(self.ann, role).await.unwrap();
        let when = Utc::now() - Duration::days(days_old);
        self.store.append_message(self.ann, f.id, b"Subject: x\r\n\r\nbody\r\n", ex_store::Flags::default(), &[], Some(when)).await.unwrap().id
    }
    /// Still in a folder the user sees (an expired item goes to Recoverable Items or is destroyed).
    async fn exists(&self, item: i64) -> bool {
        for f in self.store.folders(self.ann).await.unwrap().iter().filter(|f| !f.hidden) {
            if self.store.items(self.ann, f.id).await.unwrap().iter().any(|x| x.id == item) {
                return true;
            }
        }
        false
    }
    async fn pass(&self) {
        ex_directory::mrm::run_mailbox(&self.store, self.ann, Utc::now()).await.unwrap();
    }
    async fn assign(&self, item: i64, tag: &str) -> Result<(), ex_directory::mrm::AssignError> {
        ex_directory::mrm::assign_item_tag(&self.store, self.ann, item, Some(Uuid::parse_str(tag).unwrap())).await
    }
    async fn retention_id(&self, name: &str) -> String {
        ex_directory::retention::load_tags(&self.store).await.unwrap().into_iter().find(|t| t.name == name).unwrap().retention_id
    }
}

/// The default tag deletes after 30 days; the policy links two tags with retention disabled, one with an age limit.
async fn never_lab() -> (Lab, Vec<String>) {
    let l = lab().await;
    l.ok(&["New-RetentionPolicyTag", "all30", "-Type", "All", "-RetentionEnabled", "$true", "-AgeLimitForRetention", "30", "-RetentionAction", "DeleteAndAllowRecovery"]).await;
    l.ok(&["New-RetentionPolicyTag", "keep", "-Type", "Personal", "-RetentionEnabled", "$false", "-RetentionAction", "DeleteAndAllowRecovery"]).await;
    l.ok(&["New-RetentionPolicyTag", "unlimited", "-Type", "Personal", "-RetentionEnabled", "$false", "-AgeLimitForRetention", "5", "-RetentionAction", "PermanentlyDelete"]).await;
    l.ok(&["New-RetentionPolicy", "p", "-RetentionPolicyTagLinks", "all30,keep,unlimited"]).await;
    l.ok(&["Set-Mailbox", "ann", "-RetentionPolicy", "p"]).await;
    l.pass().await;
    let ids = vec![l.retention_id("keep").await, l.retention_id("unlimited").await];
    (l, ids)
}

#[tokio::test]
async fn a_never_delete_tag_on_an_item_keeps_it() {
    let (l, never) = never_lab().await;
    for tag in &never {
        let item = l.item(FolderRole::Inbox, 100).await;
        let other = l.item(FolderRole::Inbox, 100).await;
        l.assign(item, tag).await.unwrap();
        l.pass().await;
        l.pass().await;
        assert!(l.exists(item).await, "the item stays");
        assert!(!l.exists(other).await, "an untagged one expires by the default tag");
        let p = l.store.item_retention(l.ann, item).await.unwrap();
        assert_eq!((p.policy_tag, p.period, p.retention_date), (Some(Uuid::parse_str(tag).unwrap()), Some(0), None));
    }
}

/// The tag on a folder: its items inherit it, and lose it again when they are moved out (they are implicitly tagged).
#[tokio::test]
async fn a_never_delete_tag_on_a_folder_keeps_its_items_and_a_tagged_item_stays_tagged_elsewhere() {
    let (l, never) = never_lab().await;
    let id = Uuid::parse_str(&never[0]).unwrap();
    let inbox = l.store.folder_by_role(l.ann, FolderRole::Inbox).await.unwrap();
    let kept = l.store.create_folder(l.ann, inbox.id, "Kept", "IPF.Note").await.unwrap();
    let sub = l.store.create_folder(l.ann, kept.id, "Below", "IPF.Note").await.unwrap();
    ex_directory::mrm::assign_folder_tag(&l.store, l.ann, kept.id, Some(id)).await.unwrap();
    let old = Utc::now() - Duration::days(100);
    let mut items = Vec::new();
    for f in [kept.id, sub.id] {
        items.push(l.store.append_message(l.ann, f, b"Subject: x\r\n\r\nbody\r\n", ex_store::Flags::default(), &[], Some(old)).await.unwrap().id);
    }
    // An item that had the default tag already and then gets its own; moved and copied it keeps it.
    let mine = l.item(FolderRole::Inbox, 10).await;
    l.pass().await;
    l.assign(mine, &never[0]).await.unwrap();
    l.pass().await;
    assert!(l.exists(items[0]).await && l.exists(items[1]).await);
    let drafts = l.store.folder_by_role(l.ann, FolderRole::Drafts).await.unwrap();
    let copy = l.store.copy_item(l.ann, mine, drafts.id).await.unwrap().id;
    let moved = l.store.move_item(l.ann, mine, drafts.id).await.unwrap().id;
    l.pass().await;
    for i in [moved, copy] {
        let p = l.store.item_retention(l.ann, i).await.unwrap();
        assert_eq!((p.policy_tag, p.period), (Some(id), Some(0)), "{i}");
    }
}

/// The policy changes to one that does not link the tag (or the mailbox gets another policy): what carries it keeps it.
#[tokio::test]
async fn a_never_delete_tag_stays_when_the_policy_no_longer_links_it() {
    let (l, never) = never_lab().await;
    let inbox = l.store.folder_by_role(l.ann, FolderRole::Inbox).await.unwrap();
    let kept = l.store.create_folder(l.ann, inbox.id, "Kept", "IPF.Note").await.unwrap().id;
    ex_directory::mrm::assign_folder_tag(&l.store, l.ann, kept, Some(Uuid::parse_str(&never[1]).unwrap())).await.unwrap();
    let old = Utc::now() - Duration::days(100);
    let in_folder = l.store.append_message(l.ann, kept, b"Subject: x\r\n\r\nbody\r\n", ex_store::Flags::default(), &[], Some(old)).await.unwrap().id;
    let item = l.item(FolderRole::Inbox, 100).await;
    l.assign(item, &never[0]).await.unwrap();
    l.pass().await;
    l.ok(&["New-RetentionPolicy", "other", "-RetentionPolicyTagLinks", "all30"]).await;
    l.ok(&["Set-Mailbox", "ann", "-RetentionPolicy", "other"]).await;
    l.pass().await;
    l.pass().await;
    assert!(l.exists(item).await && l.exists(in_folder).await);
    assert_eq!(l.store.item_retention(l.ann, item).await.unwrap().policy_tag, Some(Uuid::parse_str(&never[0]).unwrap()));
}

/// Under a litigation hold a permanent delete of the assistant keeps the item in Recoverable Items.
#[tokio::test]
async fn a_litigation_hold_keeps_what_a_permanent_delete_tag_expires() {
    let l = lab().await;
    l.ok(&["New-RetentionPolicyTag", "gone", "-Type", "All", "-RetentionEnabled", "$true", "-AgeLimitForRetention", "30", "-RetentionAction", "PermanentlyDelete"]).await;
    l.ok(&["New-RetentionPolicy", "p", "-RetentionPolicyTagLinks", "gone"]).await;
    l.ok(&["Set-Mailbox", "ann", "-RetentionPolicy", "p", "-LitigationHoldEnabled", "$true"]).await;
    let item = l.item(FolderRole::Inbox, 100).await;
    l.pass().await;
    l.pass().await;
    assert!(!l.exists(item).await, "expired");
    assert!(l.store.item(l.ann, item).await.is_ok(), "kept in Recoverable Items");
}

/// A tag that deletes, set on an item or folder, keeps its own period when the policy no longer links it: the default tag
/// does not take over, neither sooner nor later. The mailbox's tag list keeps it, not visible.
#[tokio::test]
async fn an_unlinked_delete_tag_stays_in_force_with_its_own_period() {
    let l = lab().await;
    l.ok(&["New-RetentionPolicyTag", "all30", "-Type", "All", "-RetentionEnabled", "$true", "-AgeLimitForRetention", "30", "-RetentionAction", "DeleteAndAllowRecovery"]).await;
    for (name, days) in [("week", "7"), ("half", "180")] {
        l.ok(&["New-RetentionPolicyTag", name, "-Type", "Personal", "-RetentionEnabled", "$true", "-AgeLimitForRetention", days, "-RetentionAction", "DeleteAndAllowRecovery"]).await;
    }
    l.ok(&["New-RetentionPolicy", "p", "-RetentionPolicyTagLinks", "all30,week,half"]).await;
    l.ok(&["New-RetentionPolicy", "other", "-RetentionPolicyTagLinks", "all30"]).await;
    l.ok(&["Set-Mailbox", "ann", "-RetentionPolicy", "p"]).await;
    l.pass().await;
    let (week, half) = (l.retention_id("week").await, l.retention_id("half").await);
    // 100 days: past the default's 30, within the 180 of "half". 10 days: past the 7 of "week", within the default's 30.
    let long = l.item(FolderRole::Inbox, 100).await;
    let short = l.item(FolderRole::Inbox, 5).await;
    l.assign(long, &half).await.unwrap();
    l.assign(short, &week).await.unwrap();
    l.pass().await;
    l.ok(&["Set-Mailbox", "ann", "-RetentionPolicy", "other"]).await;
    l.pass().await;
    l.pass().await;
    assert!(l.exists(long).await && l.exists(short).await);
    let p = l.store.item_retention(l.ann, long).await.unwrap();
    assert_eq!((p.policy_tag, p.period), (Some(Uuid::parse_str(&half).unwrap()), Some(180)));
    let p = l.store.item_retention(l.ann, short).await.unwrap();
    assert_eq!((p.policy_tag, p.period), (Some(Uuid::parse_str(&week).unwrap()), Some(7)));
    let listed = l.store.mrm_config(l.ann).await.unwrap().unwrap().tags;
    for name in ["week", "half"] {
        assert!(listed.iter().any(|t| t.name == name && !t.is_visible), "{name} {listed:?}");
    }
    // Removed from the directory it leaves the list.
    l.ok(&["Remove-RetentionPolicyTag", "half", "-Confirm:$false"]).await;
    l.pass().await;
    assert!(!l.store.mrm_config(l.ann).await.unwrap().unwrap().tags.iter().any(|t| t.name == "half"));
}
