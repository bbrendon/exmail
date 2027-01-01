//! Personal archive tags in the Managed Folder Assistant, with the tags of the Default MRM Policy.

use chrono::{Duration, Utc};
use ex_directory::mrm::{self, Stats};
use ex_directory::shell::{Env, run};
use ex_store::{Flags, FolderRole, Store};
use uuid::Uuid;

const ONE_YEAR: &str = "66904d6f-bf73-4460-9abe-8ebfad894a0f";
const FIVE_YEARS: &str = "790300f2-2ffd-4380-95d8-962daadc05c8";
const NEVER: &str = "c6c9ad12-9e46-4b29-a053-e1ea189ab0cc";
const DEFAULT_ARCHIVE: &str = "9acbb441-faf8-40dd-b967-b3867bdf399c";
const WEEK_DELETE: &str = "2d26745c-8566-4dc3-85b7-a88f56443b7b";

fn tag(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap()
}

struct Lab {
    dir: tempfile::TempDir,
    store: Store,
    env: Env,
    ann: i64,
}

impl Lab {
    async fn cmd(&self, line: &str) {
        let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
        run(&self.store, &self.env, &args, &mut Vec::new(), &mut Vec::new()).await.unwrap_or_else(|e| panic!("{line}: {}", e.0));
    }

    /// A mailbox with the Default MRM Policy (`Enable-Mailbox -Archive` assigns it), with or without its archive.
    async fn new(archive: bool) -> Lab {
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
        let mut l = Lab { dir, store, env, ann: 0 };
        l.cmd("New-Mailbox -Name ann -UserPrincipalName ann@contoso.com -Password secret1").await;
        l.ann = l.store.account_by_address("ann@contoso.com").await.unwrap().unwrap().id;
        l.cmd("Enable-Mailbox ann -Archive").await;
        if !archive {
            l.cmd("Disable-Mailbox ann -Archive -Confirm:$false").await;
        }
        l.pass().await;
        l
    }

    async fn pass(&self) -> Stats {
        mrm::run_mailbox(&self.store, self.ann, Utc::now()).await.unwrap()
    }

    async fn role(&self, role: FolderRole) -> i64 {
        self.store.folder_by_role(self.ann, role).await.unwrap().id
    }

    async fn inbox(&self) -> i64 {
        self.role(FolderRole::Inbox).await
    }

    async fn folder(&self, parent: i64, name: &str) -> i64 {
        self.store.create_folder(self.ann, parent, name, "IPF.Note").await.unwrap().id
    }

    async fn item(&self, folder: i64, subject: &str, days: i64) -> i64 {
        let raw = format!("Subject: {subject}\r\n\r\nbody\r\n");
        let when = Utc::now() - Duration::days(days);
        self.store.append_message(self.ann, folder, raw.as_bytes(), Flags::default(), &[], Some(when)).await.unwrap().id
    }

    /// The subjects in the mailbox (`false`) or in its archive, sorted, each as `folder/subject`.
    async fn held(&self, archive: bool) -> Vec<String> {
        let account = if archive { self.store.archive_of(self.ann).await.unwrap().unwrap().archive_id } else { self.ann };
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

    async fn item_tag(&self, item: i64, t: &str) {
        mrm::assign_item_archive_tag(&self.store, self.ann, item, Some(tag(t))).await.unwrap();
    }

    async fn folder_tag(&self, folder: i64, t: Option<&str>) {
        mrm::assign_folder_archive_tag(&self.store, self.ann, folder, t.map(tag)).await.unwrap();
    }
}

#[tokio::test]
async fn an_item_tag_decides_before_the_default_archive_tag_and_delete_tags_win() {
    let l = Lab::new(true).await;
    let inbox = l.inbox().await;
    let sent = l.role(FolderRole::SentItems).await;
    let one = l.item(inbox, "one-year", 400).await;
    let five = l.item(inbox, "five-years", 800).await;
    let never = l.item(inbox, "never", 800).await;
    l.item(inbox, "untagged-old", 800).await;
    l.item(inbox, "untagged-young", 400).await;
    let week = l.item(inbox, "expired", 800).await;
    let keep = l.item(inbox, "never-delete", 800).await;
    let out = l.item(sent, "sent", 400).await;
    for (i, t) in [(one, ONE_YEAR), (five, FIVE_YEARS), (never, NEVER), (out, ONE_YEAR)] {
        l.item_tag(i, t).await;
    }
    mrm::assign_item_tag(&l.store, l.ann, week, Some(tag(WEEK_DELETE))).await.unwrap();
    mrm::assign_item_tag(&l.store, l.ann, keep, Some(tag("414c6a14-3ed5-432e-9edb-c6620a8278f0"))).await.unwrap();
    let s = l.pass().await;
    assert_eq!((s.items_archived, s.items_soft_deleted), (4, 1), "{s:?}");
    assert_eq!(l.held(false).await, ["Inbox/five-years", "Inbox/never", "Inbox/untagged-young"]);
    assert_eq!(l.held(true).await, ["Inbox/never-delete", "Inbox/one-year", "Inbox/untagged-old", "Sent Items/sent"]);
    let p = l.store.item_retention(l.ann, never).await.unwrap();
    assert_eq!((p.archive_tag, p.archive_period, p.archive_date), (Some(tag(NEVER)), Some(0), None));
    // Another pass changes nothing.
    let s = l.pass().await;
    assert_eq!((s.items_archived, s.items_updated), (0, 0), "{s:?}");
}

/// The lab moves old mail out of Sent Items, Drafts, Junk Email and Deleted Items by the default archive tag as well.
#[tokio::test]
async fn the_default_archive_tag_covers_every_mail_folder() {
    let l = Lab::new(true).await;
    for (role, subject) in
        [(FolderRole::SentItems, "s"), (FolderRole::Drafts, "d"), (FolderRole::JunkEmail, "j"), (FolderRole::DeletedItems, "x")]
    {
        let f = l.role(role).await;
        l.item(f, subject, 800).await;
    }
    assert_eq!(l.pass().await.items_archived, 4);
    assert!(l.held(false).await.is_empty());
}

#[tokio::test]
async fn folders_pass_their_tag_down_and_never_holds_against_the_default() {
    let l = Lab::new(true).await;
    let inbox = l.inbox().await;
    let never = l.folder(inbox, "Keep").await;
    let never_sub = l.folder(never, "Sub").await;
    let yearly = l.folder(inbox, "Yearly").await;
    let yearly_sub = l.folder(yearly, "Deep").await;
    l.folder_tag(never, Some(NEVER)).await;
    l.folder_tag(yearly, Some(ONE_YEAR)).await;
    l.item(never, "a", 800).await;
    l.item(never_sub, "b", 800).await;
    let own = l.item(never, "own-one-year", 400).await;
    l.item(yearly, "c", 400).await;
    let young = l.item(yearly_sub, "young", 30).await;
    l.item(yearly_sub, "d", 400).await;
    let own5 = l.item(yearly, "own-five", 400).await;
    l.item_tag(own, ONE_YEAR).await;
    l.item_tag(own5, FIVE_YEARS).await;
    assert_eq!(l.pass().await.items_archived, 3);
    assert_eq!(l.held(false).await, ["Deep/young", "Keep/a", "Sub/b", "Yearly/own-five"]);
    assert_eq!(l.held(true).await, ["Deep/d", "Keep/own-one-year", "Yearly/c"]);
    // An inherited tag has a date but no period: it is not a tag set on the item.
    let p = l.store.item_retention(l.ann, young).await.unwrap();
    assert_eq!((p.archive_tag, p.archive_period), (Some(tag(ONE_YEAR)), None));
    assert!(p.archive_date.is_some());
    // The archive has the same path.
    let a = l.store.archive_of(l.ann).await.unwrap().unwrap().archive_id;
    let all = l.store.folders(a).await.unwrap();
    let deep = all.iter().find(|f| f.display_name == "Deep").unwrap();
    assert_eq!(all.iter().find(|f| Some(f.id) == deep.parent_id).unwrap().display_name, "Yearly");
    // "Use parent folder policy": the inherited tag leaves the items again.
    l.folder_tag(yearly, None).await;
    l.pass().await;
    let p = l.store.item_retention(l.ann, young).await.unwrap();
    assert_eq!((p.archive_tag, p.archive_date), (None, None));
    assert_eq!(l.store.folder_retention(l.ann, yearly).await.unwrap().archive_tag, None);
}

/// A tag without a period on the item is not one set on it (the lab: the assistant takes it off).
#[tokio::test]
async fn a_tag_without_a_period_that_no_folder_gives_is_removed() {
    let l = Lab::new(true).await;
    let inbox = l.inbox().await;
    let id = l.item(inbox, "x", 400).await;
    let mut p = l.store.item_retention(l.ann, id).await.unwrap();
    p.archive_tag = Some(tag(ONE_YEAR));
    l.store.set_item_retention(l.ann, id, &p).await.unwrap();
    assert_eq!(l.pass().await.items_archived, 0);
    assert_eq!(l.store.item_retention(l.ann, id).await.unwrap().archive_tag, None);
}

#[tokio::test]
async fn without_an_archive_or_with_a_disabled_one_tags_move_nothing() {
    let l = Lab::new(false).await;
    let inbox = l.inbox().await;
    let id = l.item(inbox, "one-year", 400).await;
    l.item(inbox, "old", 800).await;
    l.item_tag(id, ONE_YEAR).await;
    let s = l.pass().await;
    assert_eq!(s.items_archived, 0, "{s:?}");
    assert_eq!(l.held(false).await.len(), 2);
    assert!(l.store.item_retention(l.ann, id).await.unwrap().archive_date.is_some());
    // The archive is back: both move.
    l.cmd("Enable-Mailbox ann -Archive").await;
    assert_eq!(l.pass().await.items_archived, 2);
}

/// A copy that fails keeps the source; a pass stopped between copy and delete is finished by the next one.
#[tokio::test]
async fn a_move_stopped_halfway_loses_nothing() {
    let l = Lab::new(true).await;
    let inbox = l.inbox().await;
    l.item(inbox, "a", 800).await;
    let b = l.item(inbox, "b", 800).await;
    let c = l.item(inbox, "c", 800).await;
    let archive = l.store.archive_of(l.ann).await.unwrap().unwrap().archive_id;
    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(l.dir.path().join("store.db"));
    let db = sqlx::SqlitePool::connect_with(options).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER zz_stop BEFORE INSERT ON item WHEN NEW.account_id = {archive} AND NEW.subject = 'b' \
         BEGIN SELECT RAISE(ABORT, 'stopped'); END"
    )))
    .execute(&db)
    .await
    .unwrap();
    let s = l.pass().await;
    assert_eq!((s.items_archived, s.items_skipped), (2, 1), "{s:?}");
    assert_eq!(l.held(false).await, ["Inbox/b"]);
    sqlx::query("DROP TRIGGER zz_stop").execute(&db).await.unwrap();
    // As after a stop between the copy and the delete: the archive has the copy, the source is still there.
    let target = l.store.folders(archive).await.unwrap().into_iter().find(|f| f.display_name == "Inbox" && f.role.0.is_none()).unwrap().id;
    l.store.copy_item_across(l.ann, b, archive, target).await.unwrap();
    assert_eq!(l.pass().await.items_archived, 1);
    assert!(l.held(false).await.is_empty());
    assert_eq!(l.held(true).await, ["Inbox/a", "Inbox/b", "Inbox/b", "Inbox/c"]);
    assert!(l.store.item(l.ann, c).await.is_err());
}

/// Under a litigation hold the source is deleted all the same (`TemporaryDisableHold`): the item is in the archive.
#[tokio::test]
async fn a_hold_does_not_keep_a_second_copy() {
    let l = Lab::new(true).await;
    l.cmd("Set-Mailbox ann -LitigationHoldEnabled $true").await;
    let inbox = l.inbox().await;
    l.item(inbox, "a", 800).await;
    assert_eq!(l.pass().await.items_archived, 1);
    assert_eq!(l.held(true).await, ["Inbox/a"]);
    for f in l.store.folders(l.ann).await.unwrap() {
        assert!(l.store.items(l.ann, f.id).await.unwrap().iter().all(|i| i.subject != "a"), "{}", f.display_name);
    }
}

/// Only a visible archive tag of the mailbox's list may be chosen for archiving.
#[tokio::test]
async fn which_tags_may_be_chosen() {
    let l = Lab::new(true).await;
    let inbox = l.inbox().await;
    let id = l.item(inbox, "a", 1).await;
    for (t, want) in [(WEEK_DELETE, "TypeMismatch"), (DEFAULT_ARCHIVE, "Invisible"), ("00000000-0000-0000-0000-000000000001", "TypeMismatch")] {
        let e = mrm::assign_item_archive_tag(&l.store, l.ann, id, Some(tag(t))).await.unwrap_err();
        assert_eq!(format!("{e:?}"), want, "{t}");
    }
    let e = mrm::assign_item_tag(&l.store, l.ann, id, Some(tag(ONE_YEAR))).await.unwrap_err();
    assert_eq!(format!("{e:?}"), "TypeMismatch");
}
