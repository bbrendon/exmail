//! The Managed Folder Assistant in the archive mailbox: the owner's delete tags and holds there, the folder tags it takes
//! from the primary mailbox, and what it leaves alone.

use chrono::{Duration, Utc};
use ex_directory::mrm::{self, Stats};
use ex_directory::shell::{Env, run};
use ex_store::{DumpsterFolder, Flags, FolderRole, Store};
use uuid::Uuid;

const WEEK_DELETE: &str = "2d26745c-8566-4dc3-85b7-a88f56443b7b";
const FIVE_YEAR_DELETE: &str = "1d128b50-14f2-4417-87a4-dbcb7d015fd7";
const NEVER_DELETE: &str = "414c6a14-3ed5-432e-9edb-c6620a8278f0";

fn tag(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap()
}

struct Lab {
    dir: tempfile::TempDir,
    store: Store,
    env: Env,
    ann: i64,
    archive: i64,
}

impl Lab {
    /// A mailbox with an archive and the Default MRM Policy, after its first pass.
    async fn new() -> Lab {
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
        let mut l = Lab { dir, store, env, ann: 0, archive: 0 };
        l.ok(&["New-Mailbox", "-Name", "ann", "-UserPrincipalName", "ann@contoso.com", "-Password", "secret1"]).await;
        l.ann = l.store.account_by_address("ann@contoso.com").await.unwrap().unwrap().id;
        l.ok(&["Enable-Mailbox", "ann", "-Archive"]).await;
        l.archive = l.store.archive_of(l.ann).await.unwrap().unwrap().archive_id;
        l.pass().await;
        l
    }

    async fn try_run(&self, args: &[&str]) -> Result<String, String> {
        let args: Vec<String> = args.iter().map(|x| (*x).to_owned()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(&self.store, &self.env, &args, &mut out, &mut err).await.map_err(|e| e.0)?;
        Ok(String::from_utf8(out).unwrap())
    }

    async fn ok(&self, args: &[&str]) -> String {
        self.try_run(args).await.unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }

    /// A pass `days` from now; returns what it did in the primary mailbox and in the archive.
    async fn pass_in(&self, days: i64) -> (Stats, Stats) {
        let mut s = mrm::run_mailbox(&self.store, self.ann, Utc::now() + Duration::days(days)).await.unwrap();
        let archive = s.archive.take().map(|a| *a).unwrap_or_default();
        (s, archive)
    }

    async fn pass(&self) -> (Stats, Stats) {
        self.pass_in(0).await
    }

    async fn role(&self, account: i64, role: FolderRole) -> i64 {
        self.store.folder_by_role(account, role).await.unwrap().id
    }

    async fn folder(&self, account: i64, name: &str) -> i64 {
        let root = self.role(account, FolderRole::MsgFolderRoot).await;
        self.store.create_folder(account, root, name, "IPF.Note").await.unwrap().id
    }

    async fn item(&self, account: i64, folder: i64, subject: &str, days: i64) -> i64 {
        let raw = format!("Subject: {subject}\r\n\r\nbody\r\n");
        let when = Utc::now() - Duration::days(days);
        self.store.append_message(account, folder, raw.as_bytes(), Flags::default(), &[], Some(when)).await.unwrap().id
    }

    async fn item_tag(&self, account: i64, item: i64, t: &str) {
        mrm::assign_item_tag(&self.store, account, item, Some(tag(t))).await.unwrap();
    }

    async fn folder_tag(&self, account: i64, folder: i64, t: &str) {
        mrm::assign_folder_tag(&self.store, account, folder, Some(tag(t))).await.unwrap();
    }

    /// The messages of the folders a user sees, as `folder/subject`.
    async fn held(&self, account: i64) -> Vec<String> {
        let mut out = Vec::new();
        for f in self.store.folders(account).await.unwrap().iter().filter(|f| !f.hidden) {
            for i in self.store.items(account, f.id).await.unwrap() {
                if i.item_class.starts_with("IPM.Note") {
                    out.push(format!("{}/{}", f.display_name, i.subject));
                }
            }
        }
        out.sort();
        out
    }

    async fn dumpster(&self, account: i64, folder: DumpsterFolder) -> Vec<String> {
        let mut out: Vec<String> = self.store.dumpster_items(account, folder).await.unwrap().into_iter().map(|d| d.item.subject).collect();
        out.sort();
        out
    }

    async fn deleted(&self, account: i64) -> Vec<String> {
        self.dumpster(account, DumpsterFolder::Deletions).await
    }

    /// A policy whose default tag deletes (or destroys) everything after 30 days, with the personal tags of the tests.
    async fn default_tag_policy(&self, action: &str) {
        self.ok(&["New-RetentionPolicyTag", "all30", "-Type", "All", "-RetentionEnabled", "$true", "-AgeLimitForRetention", "30", "-RetentionAction", action]).await;
        self.ok(&["New-RetentionPolicy", "thirty", "-RetentionPolicyTagLinks", "all30,Default 2 year move to archive,1 Week Delete,5 Year Delete,Never Delete"]).await;
        self.ok(&["Set-Mailbox", "ann", "-RetentionPolicy", "thirty"]).await;
        // The archive gets the new configuration.
        self.pass().await;
    }
}

#[tokio::test]
async fn own_inherited_and_default_tags_delete_in_the_archive() {
    let l = Lab::new().await;
    l.default_tag_policy("DeleteAndAllowRecovery").await;
    let a = l.folder(l.archive, "plain").await;
    let own = l.item(l.archive, a, "own", 10).await;
    let never = l.item(l.archive, a, "never", 800).await;
    let five = l.item(l.archive, a, "five", 800).await;
    l.item(l.archive, a, "default-old", 40).await;
    l.item(l.archive, a, "default-young", 20).await;
    let tagged = l.folder(l.archive, "week").await;
    let sub = l.store.create_folder(l.archive, tagged, "sub", "IPF.Note").await.unwrap().id;
    l.item(l.archive, tagged, "inherited", 10).await;
    l.item(l.archive, sub, "inherited-sub", 10).await;
    let kept = l.item(l.archive, tagged, "never-in-week", 800).await;
    l.item_tag(l.archive, own, WEEK_DELETE).await;
    l.item_tag(l.archive, never, NEVER_DELETE).await;
    l.item_tag(l.archive, kept, NEVER_DELETE).await;
    l.item_tag(l.archive, five, FIVE_YEAR_DELETE).await;
    l.folder_tag(l.archive, tagged, WEEK_DELETE).await;
    let (primary, archive) = l.pass().await;
    assert_eq!((primary.items_soft_deleted, archive.items_archived, archive.items_hard_deleted), (0, 0, 0));
    assert_eq!(l.held(l.archive).await, ["plain/default-young", "plain/five", "plain/never", "week/never-in-week"]);
    // Into the archive's own Recoverable Items.
    assert_eq!(l.deleted(l.archive).await, ["default-old", "inherited", "inherited-sub", "own"]);
    assert!(l.deleted(l.ann).await.is_empty());
    let (_, again) = l.pass().await;
    assert_eq!((again.items_soft_deleted, again.items_updated, again.items_archived), (0, 0, 0), "{again:?}");
}

#[tokio::test]
async fn an_archived_item_keeps_its_tag_start_date_and_expiry() {
    let l = Lab::new().await;
    let inbox = l.role(l.ann, FolderRole::Inbox).await;
    let own = l.item(l.ann, inbox, "own", 800).await;
    let work = l.folder(l.ann, "work").await;
    l.item(l.ann, work, "inherited", 800).await;
    l.item_tag(l.ann, own, FIVE_YEAR_DELETE).await;
    l.folder_tag(l.ann, work, FIVE_YEAR_DELETE).await;
    let before = l.store.item_retention(l.ann, own).await.unwrap();
    let (primary, archive) = l.pass().await;
    assert_eq!(primary.items_archived, 2);
    assert_eq!((archive.items_soft_deleted, archive.items_hard_deleted), (0, 0));
    assert_eq!(l.held(l.archive).await, ["Inbox/own", "work/inherited"]);
    // The folder the move made carries the source folder's tag.
    let archived = l.store.folders(l.archive).await.unwrap().into_iter().find(|f| f.display_name == "work").unwrap();
    assert_eq!(l.store.folder_retention(l.archive, archived.id).await.unwrap().policy_tag, Some(tag(FIVE_YEAR_DELETE)));
    for f in l.store.folders(l.archive).await.unwrap().iter().filter(|f| !f.hidden) {
        for i in l.store.items(l.archive, f.id).await.unwrap() {
            let p = l.store.item_retention(l.archive, i.id).await.unwrap();
            assert_eq!(p.policy_tag, Some(tag(FIVE_YEAR_DELETE)), "{}", i.subject);
            if i.subject == "own" {
                // The first half of the start date property is the default tag's age, of which the archive has none either.
                let day = |p: &ex_store::mrm::RetentionProps| p.start_date_etc.and_then(|s| s.1);
                assert_eq!((p.period, day(&p), p.retention_date), (before.period, day(&before), before.retention_date));
            }
        }
    }
    // Five years after they arrived, the archive deletes them.
    let (_, later) = l.pass_in(1100).await;
    assert_eq!(later.items_soft_deleted, 2, "{later:?}");
    assert_eq!(l.deleted(l.archive).await, ["inherited", "own"]);
}

/// The lab: an archive folder named like a folder of the primary takes its tags, which adds them and removes them; a folder
/// only the archive has keeps its own.
#[tokio::test]
async fn archive_folders_take_the_tags_of_the_primary_folder_of_their_name() {
    let l = Lab::new().await;
    let tagged = l.folder(l.ann, "Tagged").await;
    l.folder(l.ann, "Plain").await;
    let a_tagged = l.folder(l.archive, "tagged").await;
    let a_plain = l.folder(l.archive, "Plain").await;
    let a_only = l.folder(l.archive, "Only").await;
    l.item(l.archive, a_tagged, "gets-the-tag", 30).await;
    l.item(l.archive, a_plain, "loses-the-tag", 30).await;
    l.item(l.archive, a_only, "own-folder", 30).await;
    l.folder_tag(l.ann, tagged, WEEK_DELETE).await;
    l.folder_tag(l.archive, a_plain, WEEK_DELETE).await;
    l.folder_tag(l.archive, a_only, WEEK_DELETE).await;
    let (_, archive) = l.pass().await;
    assert_eq!(archive.items_soft_deleted, 2, "{archive:?}");
    assert_eq!(l.held(l.archive).await, ["Plain/loses-the-tag"]);
    assert_eq!(l.deleted(l.archive).await, ["gets-the-tag", "own-folder"]);
    assert_eq!(l.store.folder_retention(l.archive, a_plain).await.unwrap().policy_tag, None);
}

#[tokio::test]
async fn the_owners_litigation_hold_keeps_what_the_archive_deletes() {
    let l = Lab::new().await;
    l.default_tag_policy("PermanentlyDelete").await;
    l.ok(&["Set-Mailbox", "ann", "-LitigationHoldEnabled", "$true", "-RetainDeletedItemsFor", "0.00:00:00"]).await;
    let a = l.folder(l.archive, "plain").await;
    l.item(l.archive, a, "destroyed", 40).await;
    let soft = l.item(l.archive, a, "soft", 10).await;
    l.pass().await;
    l.item_tag(l.archive, soft, WEEK_DELETE).await;
    l.pass().await;
    assert!(l.held(l.archive).await.is_empty());
    assert_eq!(l.dumpster(l.archive, DumpsterFolder::Purges).await, ["destroyed"]);
    assert_eq!(l.deleted(l.archive).await, ["soft"]);
    l.store.purge_expired(Utc::now() + Duration::days(400)).await.unwrap();
    assert_eq!(l.dumpster(l.archive, DumpsterFolder::Purges).await, ["destroyed", "soft"]);
}

/// Recoverable Items of the archive follow the user's `RetainDeletedItemsFor`, not the database's.
#[tokio::test]
async fn the_archives_recoverable_items_follow_the_owners_retention_window() {
    let l = Lab::new().await;
    let a = l.folder(l.archive, "plain").await;
    let i = l.item(l.archive, a, "x", 30).await;
    l.item_tag(l.archive, i, WEEK_DELETE).await;
    l.pass().await;
    l.ok(&["Set-Mailbox", "ann", "-UseDatabaseRetentionDefaults", "$false", "-RetainDeletedItemsFor", "20.00:00:00"]).await;
    l.store.purge_expired(Utc::now() + Duration::days(16)).await.unwrap();
    assert_eq!(l.deleted(l.archive).await, ["x"]);
    l.store.purge_expired(Utc::now() + Duration::days(21)).await.unwrap();
    assert!(l.deleted(l.archive).await.is_empty());
}

#[tokio::test]
async fn a_retention_hold_stops_expiry_and_moves_in_both_mailboxes() {
    let l = Lab::new().await;
    let inbox = l.role(l.ann, FolderRole::Inbox).await;
    let a = l.folder(l.archive, "plain").await;
    let expired = l.item(l.archive, a, "arch", 30).await;
    let primary = l.item(l.ann, inbox, "expired", 30).await;
    l.item(l.ann, inbox, "old", 800).await;
    for (args, message) in [
        (vec!["Set-Mailbox", "ann", "-StartDateForRetentionHold", "2026-01-01"], "Retention hold must be enabled"),
        (vec!["Set-Mailbox", "ann", "-RetentionHoldEnabled", "$true", "-StartDateForRetentionHold", "2030-01-02", "-EndDateForRetentionHold", "2030-01-01"], "must be before the end date"),
    ] {
        let e = l.try_run(&args).await.unwrap_err();
        assert!(e.contains(message), "{e}");
    }
    l.ok(&["Set-Mailbox", "ann", "-RetentionHoldEnabled", "$true"]).await;
    l.item_tag(l.archive, expired, WEEK_DELETE).await;
    l.item_tag(l.ann, primary, WEEK_DELETE).await;
    let (p, arch) = l.pass().await;
    assert_eq!((p.items_soft_deleted, p.items_archived, arch.items_soft_deleted), (0, 0, 0));
    assert!(l.store.mrm_config(l.archive).await.unwrap().unwrap().hold_enabled);
    // A hold that ended: the assistant works again.
    l.ok(&["Set-Mailbox", "ann", "-StartDateForRetentionHold", "2020-01-01", "-EndDateForRetentionHold", "2020-02-01"]).await;
    let (p, arch) = l.pass().await;
    assert_eq!((p.items_soft_deleted, p.items_archived, arch.items_soft_deleted), (1, 1, 1));
    // Turning the hold off needs the dates gone too.
    assert!(l.try_run(&["Set-Mailbox", "ann", "-RetentionHoldEnabled", "$false"]).await.is_err());
    l.ok(&["Set-Mailbox", "ann", "-RetentionHoldEnabled", "$false", "-StartDateForRetentionHold", "$null", "-EndDateForRetentionHold", "$null"]).await;
}

#[tokio::test]
async fn disabled_archives_and_missing_users_archives_are_left_alone() {
    for missing in [false, true] {
        let l = Lab::new().await;
        let a = l.folder(l.archive, "plain").await;
        let i = l.item(l.archive, a, "x", 30).await;
        l.item_tag(l.archive, i, WEEK_DELETE).await;
        let archive = if missing {
            l.store.disconnect_mailbox(l.ann, ex_store::Disconnect::Missing).await.unwrap();
            None
        } else {
            l.ok(&["Disable-Mailbox", "ann", "-Archive", "-Confirm:$false"]).await;
            Some(())
        };
        for (_, r) in mrm::run_due(&l.store, Utc::now(), true).await {
            assert!(r.unwrap().archive.is_none());
        }
        // The data is still there: in a folder, not in Recoverable Items.
        let left: i64 = count_items(&l, "x").await;
        assert_eq!(left, 1, "{missing} {archive:?}");
    }
}

/// How many items with this subject are still in a folder of any mailbox, connected or not.
async fn count_items(l: &Lab, subject: &str) -> i64 {
    let db = sqlx::SqlitePool::connect(&format!("sqlite://{}", l.dir.path().join("store.db").display())).await.unwrap();
    sqlx::query_scalar("SELECT count(*) FROM item WHERE subject = ? AND id NOT IN (SELECT item_id FROM item_dumpster)")
        .bind(subject)
        .fetch_one(&db)
        .await
        .unwrap()
}

/// A pass that could not finish (here: Recoverable Items over quota) leaves the items, and a later pass finishes.
#[tokio::test]
async fn a_pass_that_stops_halfway_is_finished_by_the_next() {
    let l = Lab::new().await;
    let a = l.folder(l.archive, "plain").await;
    let i = l.item(l.archive, a, "x", 30).await;
    l.item_tag(l.archive, i, WEEK_DELETE).await;
    l.ok(&["Set-Mailbox", "ann", "-RecoverableItemsWarningQuota", "0", "-RecoverableItemsQuota", "0"]).await;
    let (_, s) = l.pass().await;
    assert_eq!((s.items_soft_deleted, s.items_skipped), (0, 1));
    assert_eq!(l.held(l.archive).await, ["plain/x"]);
    l.ok(&["Set-Mailbox", "ann", "-RecoverableItemsQuota", "1GB"]).await;
    let (_, s) = l.pass().await;
    assert_eq!(s.items_soft_deleted, 1);
}
