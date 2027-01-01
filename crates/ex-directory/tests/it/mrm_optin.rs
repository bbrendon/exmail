//! Personal retention tags a user opts in to (`Set-RetentionPolicyTag -Mailbox -OptionalInMailbox`) and what the Managed
//! Folder Assistant does with them: nothing changes for a mailbox whose user opted in to none, and a tag chosen as one that
//! deletes nothing never deletes.

use chrono::{Duration, TimeZone, Utc};
use ex_directory::shell::{Env, run};
use ex_store::mrm::{MrmConfig, RetentionProps, StoreContent, StoreTag};
use ex_store::{FolderRole, Store};
use uuid::Uuid;

/// Seeded tags.
const WEEK: &str = "2d26745c-8566-4dc3-85b7-a88f56443b7b";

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
    /// A policy whose default tag deletes after 30 days.
    async fn policy(&self) {
        self.ok(&["New-RetentionPolicyTag", "all30", "-Type", "All", "-RetentionEnabled", "$true", "-AgeLimitForRetention", "30", "-RetentionAction", "DeleteAndAllowRecovery"]).await;
        self.ok(&["New-RetentionPolicy", "p", "-RetentionPolicyTagLinks", "all30"]).await;
        self.ok(&["Set-Mailbox", "ann", "-RetentionPolicy", "p"]).await;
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
    /// The tag stamped on an item as a client or a migration leaves it, expired.
    async fn stamp(&self, item: i64, tag: &str, days: i32) {
        let start = Utc::now() - Duration::days(10);
        let p = RetentionProps {
            policy_tag: Some(Uuid::parse_str(tag).unwrap()),
            period: Some(days),
            retention_date: Some(start + Duration::days(i64::from(days))),
            start_date_etc: Some((days, Some(start))),
            ..Default::default()
        };
        self.store.set_item_retention(self.ann, item, &p).await.unwrap();
    }
    async fn tags(&self) -> Vec<StoreTag> {
        self.store.mrm_config(self.ann).await.unwrap().map(|c| c.tags).unwrap_or_default()
    }
    async fn retention_id(&self, name: &str) -> String {
        ex_directory::retention::load_tags(&self.store).await.unwrap().into_iter().find(|t| t.name == name).unwrap().retention_id
    }
}

/// What an `MRM` configuration of a migrated mailbox, or of a client, may hold: a tag the policy does not link, opted in.
fn old_config() -> MrmConfig {
    MrmConfig {
        tags: vec![StoreTag {
            object_guid: Uuid::parse_str(WEEK).unwrap(),
            retention_id: Uuid::parse_str(WEEK).unwrap(),
            name: "1 Week Delete".into(),
            comment: String::new(),
            kind: "Personal".into(),
            is_archive: false,
            default_archive: false,
            must_display_comment: false,
            is_visible: true,
            opted_into: true,
            localized_names: vec![],
            localized_comments: vec![],
            content: vec![StoreContent { guid: Uuid::nil(), age_days: 7.0, message_class: "*".into(), action: "DeleteAndAllowRecovery".into() }],
        }],
        ..Default::default()
    }
}

/// An item stamped with a tag the policy does not link keeps that tag and expires by its own period, as in Exchange. The
/// stored list keeps the tag, not visible: an `OptedInto` that another writer put there is no choice of the user.
#[tokio::test]
async fn a_stamped_item_with_an_unlinked_tag_expires_by_that_tag() {
    let l = lab().await;
    l.policy().await;
    l.store.set_mrm_config(l.ann, &old_config()).await.unwrap();
    let young = l.item(FolderRole::Inbox, 3).await;
    let old = l.item(FolderRole::Inbox, 10).await;
    l.stamp(young, WEEK, 7).await;
    l.stamp(old, WEEK, 7).await;
    // `stamp` leaves a start date ten days back; the young item's is the day it arrived.
    let mut p = l.store.item_retention(l.ann, young).await.unwrap();
    let start = Utc::now() - Duration::days(3);
    p.start_date_etc = Some((7, Some(start)));
    p.retention_date = Some(start + Duration::days(7));
    l.store.set_item_retention(l.ann, young, &p).await.unwrap();
    l.pass().await;
    l.pass().await;
    assert!(l.exists(young).await && !l.exists(old).await);
    let p = l.store.item_retention(l.ann, young).await.unwrap();
    assert_eq!((p.policy_tag, p.period), (Some(Uuid::parse_str(WEEK).unwrap()), Some(7)), "{p:?}");
    let cfg = l.store.mrm_config(l.ann).await.unwrap().unwrap();
    let got: Vec<_> = cfg.tags.iter().map(|t| (t.name.as_str(), t.is_visible, t.opted_into)).collect();
    assert_eq!(got, [("all30", false, false), ("1 Week Delete", false, false)]);
}

/// A mailbox whose user opted in to nothing gets, byte for byte, what it got before the change: the expected file was
/// written by the assistant and the cmdlet as they were (`EX_WRITE_EXPECTED=1`).
#[tokio::test]
async fn a_mailbox_without_opted_in_tags_gets_the_same_answers() {
    let l = lab().await;
    l.ok(&["Set-Mailbox", "ann", "-RetentionPolicy", "Default MRM Policy"]).await;
    l.store.set_mrm_config(l.ann, &old_config()).await.unwrap();
    let now = Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap();
    let inbox = l.store.folder_by_role(l.ann, FolderRole::Inbox).await.unwrap().id;
    let mut ids = Vec::new();
    for (tag, days) in [(None, 0), (Some(WEEK), 7), (Some("414c6a14-3ed5-432e-9edb-c6620a8278f0"), 0), (Some("00000000-0000-0000-0000-000000000001"), 7)] {
        let when = now - Duration::days(40);
        let id = l.store.append_message(l.ann, inbox, b"Subject: x\r\n\r\nbody\r\n", ex_store::Flags::default(), &[], Some(when)).await.unwrap().id;
        if let Some(t) = tag {
            let p = RetentionProps {
                policy_tag: Some(Uuid::parse_str(t).unwrap()),
                period: Some(days),
                start_date_etc: Some((days, Some(when))),
                retention_date: (days > 0).then(|| when + Duration::days(i64::from(days))),
                ..Default::default()
            };
            l.store.set_item_retention(l.ann, id, &p).await.unwrap();
        }
        ids.push(id);
    }
    let stats = ex_directory::mrm::run_mailbox(&l.store, l.ann, now).await.unwrap();
    let cfg = l.store.mrm_config(l.ann).await.unwrap().unwrap();
    let mut got = format!("{stats:?}\n{}\n", cfg.to_xml());
    for id in ids {
        got.push_str(&format!("{:?}\n", l.store.item_retention(l.ann, id).await.unwrap()));
    }
    got.push_str(&l.ok(&["Get-RetentionPolicyTag", "-Mailbox", "ann"]).await);
    // The tags' object ids are made anew with every store.
    for t in ex_directory::retention::load_tags(&l.store).await.unwrap() {
        let guid = Uuid::parse_str(&t.guid).unwrap();
        got = got.replace(&t.guid, &format!("guid of {}", t.name)).replace(&Uuid::new_v5(&guid, b"content").to_string(), &format!("content of {}", t.name));
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/mrm-without-opt-in.txt");
    if std::env::var_os("EX_WRITE_EXPECTED").is_some() {
        std::fs::write(&path, &got).unwrap();
    }
    assert_eq!(got, std::fs::read_to_string(&path).unwrap());
}

#[tokio::test]
async fn opting_in_enforces_and_opting_out_hides() {
    let l = lab().await;
    l.policy().await;
    l.pass().await;
    let kept = l.item(FolderRole::Inbox, 10).await;
    l.stamp(kept, WEEK, 7).await;
    assert!(matches!(l.assign(l.item(FolderRole::Inbox, 1).await, WEEK).await, Err(ex_directory::mrm::AssignError::TypeMismatch)));

    l.ok(&["Set-RetentionPolicyTag", "-Mailbox", "ann", "-OptionalInMailbox", "1 Week Delete"]).await;
    let listed = l.ok(&["Get-RetentionPolicyTag", "-Mailbox", "ann", "-OptionalInMailbox"]).await;
    assert!(listed.contains("1 Week Delete") && !listed.contains("all30"), "{listed}");
    let week = l.tags().await.into_iter().find(|t| t.name == "1 Week Delete").unwrap();
    assert!(week.is_visible && week.opted_into);
    let tagged = l.item(FolderRole::Inbox, 1).await;
    l.assign(tagged, WEEK).await.unwrap();
    l.pass().await;
    assert!(l.exists(tagged).await, "not yet 7 days old");
    assert!(!l.exists(kept).await, "once opted in, an item that already carries the tag expires by it");

    l.ok(&["Set-RetentionPolicyTag", "-Mailbox", "ann", "-OptionalInMailbox", "$null"]).await;
    assert!(!l.ok(&["Get-RetentionPolicyTag", "-Mailbox", "ann", "-OptionalInMailbox"]).await.contains("1 Week Delete"));
    let week = l.tags().await.into_iter().find(|t| t.name == "1 Week Delete").unwrap();
    assert!(!week.is_visible && week.opted_into, "hidden, not gone");
    assert!(matches!(l.assign(l.item(FolderRole::Inbox, 1).await, WEEK).await, Err(ex_directory::mrm::AssignError::Invisible)));
    l.pass().await;
    assert_eq!(l.store.item_retention(l.ann, tagged).await.unwrap().policy_tag, Some(Uuid::parse_str(WEEK).unwrap()), "the item keeps the tag");

    // The administrator removes the tag: its items go back to the default tag, as Exchange does.
    l.ok(&["Remove-RetentionPolicyTag", "1 Week Delete"]).await;
    l.pass().await;
    assert!(!l.tags().await.iter().any(|t| t.name == "1 Week Delete"));
    assert_eq!(l.store.item_retention(l.ann, tagged).await.unwrap().policy_tag, Some(Uuid::parse_str(&l.retention_id("all30").await).unwrap()));
}

#[tokio::test]
async fn only_personal_tags_and_nothing_written_on_an_error() {
    let l = lab().await;
    l.policy().await;
    l.pass().await;
    let before = l.tags().await;
    let e = l.try_run(&["Set-RetentionPolicyTag", "-Mailbox", "ann", "-OptionalInMailbox", "1 Week Delete,all30"]).await.unwrap_err();
    assert_eq!(e, "Optional Retention Policy Tags must be personal tags. The tag all30 is of type All. Please choose a personal tag.");
    let e = l.try_run(&["Set-RetentionPolicyTag", "-Mailbox", "ann", "-OptionalInMailbox", "nothing"]).await.unwrap_err();
    assert!(e.starts_with("No retention policy tag with name 'nothing' was found"), "{e}");
    assert_eq!(l.tags().await, before);
    assert!(ex_directory::mrm::opted_in(&l.store, l.ann).await.unwrap().is_empty());
    l.ok(&["Set-Mailbox", "ann", "-RetentionPolicy", "$null"]).await;
    let e = l.try_run(&["Set-RetentionPolicyTag", "-Mailbox", "ann", "-OptionalInMailbox", "1 Week Delete"]).await.unwrap_err();
    assert_eq!(e, "No retention policies have been applied to this mailbox.");
}

/// A tag chosen as one that deletes nothing never deletes, whatever the administrator or the user does with it later.
#[tokio::test]
async fn never_delete_never_ends_in_a_deletion() {
    for change in ["shorten", "retype", "remove"] {
        let l = lab().await;
        l.policy().await;
        l.ok(&["New-RetentionPolicyTag", "keep", "-Type", "Personal", "-RetentionEnabled", "$false", "-RetentionAction", "DeleteAndAllowRecovery"]).await;
        let id = l.retention_id("keep").await;
        l.ok(&["Set-RetentionPolicyTag", "-Mailbox", "ann", "-OptionalInMailbox", "keep"]).await;
        let archive = l.store.create_folder(l.ann, l.store.folder_by_role(l.ann, FolderRole::Inbox).await.unwrap().id, "Keep", "IPF.Note").await.unwrap();
        ex_directory::mrm::assign_folder_tag(&l.store, l.ann, archive.id, Some(Uuid::parse_str(&id).unwrap())).await.unwrap();
        let tagged = l.item(FolderRole::Inbox, 100).await;
        l.assign(tagged, &id).await.unwrap();
        let when = Utc::now() - Duration::days(100);
        let inside = l.store.append_message(l.ann, archive.id, b"Subject: y\r\n\r\nbody\r\n", ex_store::Flags::default(), &[], Some(when)).await.unwrap().id;
        l.pass().await;
        assert!(l.exists(tagged).await && l.exists(inside).await, "{change}: the choice holds against the default tag");
        match change {
            "shorten" => {
                l.ok(&["Set-RetentionPolicyTag", "keep", "-RetentionEnabled", "$true", "-AgeLimitForRetention", "1"]).await;
            }
            "retype" => {
                l.ok(&["Set-RetentionPolicyTag", "keep", "-Type", "DeletedItems", "-RetentionEnabled", "$true", "-AgeLimitForRetention", "1"]).await;
            }
            _ => {
                l.ok(&["Remove-RetentionPolicyTag", "keep"]).await;
            }
        }
        l.pass().await;
        l.pass().await;
        assert!(l.exists(tagged).await && l.exists(inside).await, "{change}");
        // Opting out and in again changes nothing about it.
        l.ok(&["Set-RetentionPolicyTag", "-Mailbox", "ann", "-OptionalInMailbox", "$null"]).await;
        if change != "remove" && change != "retype" {
            l.ok(&["Set-RetentionPolicyTag", "-Mailbox", "ann", "-OptionalInMailbox", "keep"]).await;
        }
        l.pass().await;
        assert!(l.exists(tagged).await && l.exists(inside).await, "{change}: after opting out");
    }
}

/// A setting that cannot be read is not an empty list: the pass leaves the mailbox alone and the task does not write over it.
#[tokio::test]
async fn an_unreadable_choice_stops_the_pass_and_is_not_overwritten() {
    let l = lab().await;
    l.policy().await;
    l.ok(&["New-RetentionPolicyTag", "never", "-Type", "Personal", "-RetentionAction", "DeleteAndAllowRecovery", "-RetentionEnabled", "$false"]).await;
    l.ok(&["Set-RetentionPolicyTag", "-Mailbox", "ann", "-OptionalInMailbox", "never"]).await;
    let never = l.retention_id("never").await;
    let item = l.item(FolderRole::Inbox, 100).await;
    l.assign(item, &never).await.unwrap();

    let broken = serde_json::json!([{ "retention_id": never }]);
    l.store.set_config(l.ann, ex_directory::mrm::OPTED_IN_KEY, Some(&broken)).await.unwrap();
    let before = l.store.item_retention(l.ann, item).await.unwrap();
    assert!(ex_directory::mrm::run_mailbox(&l.store, l.ann, Utc::now()).await.is_err());
    assert!(l.exists(item).await);
    assert_eq!(l.store.item_retention(l.ann, item).await.unwrap(), before);
    assert!(l.try_run(&["Set-RetentionPolicyTag", "-Mailbox", "ann", "-OptionalInMailbox", "never"]).await.is_err());
    assert!(l.try_run(&["Get-RetentionPolicyTag", "-Mailbox", "ann"]).await.is_err());
    assert_eq!(l.store.get_config(l.ann, ex_directory::mrm::OPTED_IN_KEY).await.unwrap(), Some(broken));
}
