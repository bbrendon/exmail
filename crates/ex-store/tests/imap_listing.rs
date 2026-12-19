//! The counts IMAP STATUS reads equal what the full listing gives, over a generated mailbox with moves, deletions
//! and flag changes.

use ex_store::{Flags, FolderRole, Item, NewItem, NewMessage, Store};

fn mime(i: usize) -> Vec<u8> {
    format!("From: A <a{i}@example.com>\r\nTo: b@example.com\r\nSubject: Message {i}\r\nMessage-ID: <{i}@example.com>\r\nDate: Thu, 03 Dec 2026 10:00:00 +0000\r\n\r\nBody {i}\r\n").into_bytes()
}

/// `pim_item::listed` of ex-imap: a message with MIME, or an appointment, contact, task or note item.
fn listed(i: &Item) -> bool {
    let c = i.item_class.to_ascii_lowercase();
    let is = |p: &str| c == p || c.starts_with(&format!("{p}."));
    i.blob.is_some()
        || [
            "ipm.appointment",
            "ipm.contact",
            "ipm.distlist",
            "ipm.task",
            "ipm.stickynote",
        ]
        .iter()
        .any(|p| is(p))
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[tokio::test]
async fn imap_counts_equal_the_full_listing() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap().id;
    let archive = s
        .folder_by_role(a.id, FolderRole::Archive)
        .await
        .unwrap()
        .id;
    let calendar = s
        .folder_by_role(a.id, FolderRole::Calendar)
        .await
        .unwrap()
        .id;
    let mut r = Rng(0x9e37_79b9_7f4a_7c15);
    let mut ids: Vec<i64> = Vec::new();
    for i in 0..300 {
        let folder = if r.below(3) == 0 { archive } else { inbox };
        let it = match r.below(8) {
            0 => {
                let class = [
                    "IPM.Appointment",
                    "IPM.Contact",
                    "IPM.Task",
                    "IPM.StickyNote",
                    "IPM.Appointment.Occurrence",
                    "IPM.Activity",
                    "IPM.Note",
                ][r.below(7)];
                s.create_item(
                    a.id,
                    calendar,
                    NewItem {
                        item_class: class.into(),
                        subject: format!("item {i}"),
                        props: serde_json::json!({ "start": "2026-12-01T10:00:00Z", "n": i }),
                        flags: Flags::default(),
                        keywords: vec![],
                    },
                )
                .await
                .unwrap()
            }
            1 => s
                .create_message(
                    a.id,
                    folder,
                    NewMessage {
                        item_class: "IPM.Configuration.Test".into(),
                        subject: "fai".into(),
                        associated: true,
                        ..Default::default()
                    },
                )
                .await
                .unwrap(),
            2 => s
                .append_imap_message(
                    a.id,
                    folder,
                    &mime(i),
                    Flags::default(),
                    &[],
                    chrono::Utc::now(),
                )
                .await
                .unwrap(),
            _ => {
                let flags = if r.below(2) == 0 {
                    Flags::SEEN
                } else {
                    Flags::default()
                };
                s.append_message(a.id, folder, &mime(i), flags, &["$Label1".to_owned()], None)
                    .await
                    .unwrap()
            }
        };
        ids.push(it.id);
    }
    // Flag changes, moves between the two mail folders, deletions (soft and hard).
    for _ in 0..120 {
        let id = ids[r.below(ids.len())];
        let Ok(it) = s.item(a.id, id).await else {
            continue;
        };
        match r.below(4) {
            0 => {
                let _ = s
                    .set_flags(a.id, id, it.flags.with(Flags::SEEN), None)
                    .await;
            }
            1 if it.folder_id != calendar => {
                let to = if it.folder_id == inbox {
                    archive
                } else {
                    inbox
                };
                let _ = s.move_item(a.id, id, to).await;
            }
            2 => {
                let _ = s.delete_item(a.id, id).await;
            }
            _ => {
                let _ = s.purge_item(a.id, id).await;
            }
        }
    }
    for folder in [inbox, archive, calendar] {
        let full: Vec<Item> = s
            .items(a.id, folder)
            .await
            .unwrap()
            .into_iter()
            .filter(listed)
            .collect();
        assert!(!full.is_empty());
        for after in [0i64, 3, 1_000_000] {
            let c = s.imap_counts(a.id, folder, after).await.unwrap();
            assert_eq!(c.messages, full.len() as i64);
            assert_eq!(
                c.unseen,
                full.iter()
                    .filter(|i| !i.flags.contains(Flags::SEEN))
                    .count() as i64
            );
            assert_eq!(
                c.recent,
                full.iter().filter(|i| i.uid > after).count() as i64
            );
            assert_eq!(c.max_uid, full.last().map_or(0, |i| i.uid));
        }
    }
    // An empty folder.
    let drafts = s.folder_by_role(a.id, FolderRole::Drafts).await.unwrap().id;
    let c = s.imap_counts(a.id, drafts, 0).await.unwrap();
    assert_eq!((c.messages, c.unseen, c.recent, c.max_uid), (0, 0, 0, 0));
}

/// IMAP `SELECT`'s narrow listing of the items without MIME gives the same rows as reading them whole; only the
/// notes (whose message carries their body) come from their own query.
#[tokio::test]
async fn imap_other_listing_matches_the_whole_items() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let calendar = s
        .folder_by_role(a.id, FolderRole::Calendar)
        .await
        .unwrap()
        .id;
    let mut made = Vec::new();
    for (i, class) in [
        "IPM.Appointment",
        "IPM.Contact",
        "IPM.Task",
        "IPM.StickyNote",
        "IPM.Activity",
        "IPM.Appointment.Occurrence",
    ]
    .iter()
    .enumerate()
    {
        let flags = if i % 2 == 0 {
            Flags::SEEN
        } else {
            Flags::default()
        };
        made.push(
            s.create_item(
                a.id,
                calendar,
                NewItem {
                    item_class: (*class).into(),
                    subject: format!("Item {i}"),
                    props: serde_json::json!({ "n": i }),
                    flags,
                    keywords: vec!["Blue category".to_owned()],
                },
            )
            .await
            .unwrap(),
        );
    }
    // A message with MIME in the same folder is not part of the no-MIME listing.
    made.push(
        s.append_message(a.id, calendar, &mime(1), Flags::default(), &[], None)
            .await
            .unwrap(),
    );
    let full: Vec<Item> = s.imap_other_items(a.id, calendar).await.unwrap();
    let narrow = s.imap_other_index(a.id, calendar).await.unwrap();
    let notes = s.imap_other_notes(a.id, calendar).await.unwrap();
    let is_note = |c: &str| c.to_ascii_lowercase().starts_with("ipm.stickynote");
    let want_whole: Vec<&Item> = full.iter().filter(|i| is_note(&i.item_class)).collect();
    let want_narrow: Vec<&Item> = full.iter().filter(|i| !is_note(&i.item_class)).collect();
    assert_eq!(notes.len(), want_whole.len());
    assert_eq!(narrow.len(), want_narrow.len());
    // Both listings are by UID, and every field `SELECT` keeps is the item's.
    assert!(narrow.windows(2).all(|w| w[0].uid < w[1].uid));
    assert!(notes.windows(2).all(|w| w[0].uid < w[1].uid));
    for (row, it) in narrow.iter().zip(want_narrow) {
        assert_eq!(
            (row.id, row.uid, row.flags, row.size),
            (it.id, it.uid, it.flags, it.size)
        );
        assert_eq!(row.received_at, it.received_at);
        assert_eq!(row.keywords, it.keywords);
        assert_eq!(
            (&row.item_class, &row.subject, &row.from_addr),
            (&it.item_class, &it.subject, &it.from_addr)
        );
        assert_eq!(row.sent_at, it.sent_at);
        assert_eq!(row.internal_date, it.has_imap_internal_date());
        assert!(listed(it) && !is_note(&it.item_class));
    }
    for (it, whole) in notes.iter().zip(want_whole) {
        assert_eq!(
            (it.id, it.uid, it.flags),
            (whole.id, whole.uid, whole.flags)
        );
    }
    // The unlisted class (`IPM.Activity`) is in neither listing.
    assert!(narrow.iter().all(|r| r.uid != made[4].uid));
    assert!(notes.iter().all(|r| r.uid != made[4].uid));
}
