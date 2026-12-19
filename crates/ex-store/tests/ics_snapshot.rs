//! `Store::ics_snapshot` (the narrowed, folded plan read) gives exactly what the folder listing and the ICS
//! bookkeeping say: every id, every imported SourceKey, and the narrow rows at or above the floor.

use ex_store::{Flags, FolderRole, IcsLite, Store};

#[tokio::test]
async fn snapshot_matches_the_folder_listing_at_every_floor() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let mut ids = Vec::new();
    for i in 0..30 {
        let raw = format!(
            "From: A{i} <a{i}@example.com>\r\nTo: b@example.com\r\nSubject: Message {i}\r\nMessage-ID: <{i}@example.com>\r\n\r\nBody {i}\r\n"
        );
        let flags = if i % 3 == 0 {
            Flags::SEEN
        } else {
            Flags::default()
        };
        ids.push(
            s.append_message(a.id, inbox.id, raw.as_bytes(), flags, &[], None)
                .await
                .unwrap()
                .id,
        );
    }
    // Imported identities (the client's SourceKey): the snapshot's alias list.
    for (i, id) in ids.iter().take(5).enumerate() {
        let key = vec![i as u8 + 1; 22];
        s.set_item_identity(a.id, *id, &key, b"change-key", b"pcl")
            .await
            .unwrap();
    }
    // Move some rows above a mid floor with more changes.
    for id in ids.iter().skip(10).take(8) {
        s.set_flags(a.id, *id, Flags::SEEN.with(Flags::FLAGGED), None)
            .await
            .unwrap();
    }
    let top = s.modseq(a.id).await.unwrap();
    for floor in [0, 1, top / 2, top, top + 10] {
        let snap = s.ics_snapshot(a.id, inbox.id, floor).await.unwrap();
        let (modseq, items) = s.ics_items(a.id, inbox.id, None).await.unwrap();
        assert_eq!(snap.modseq, modseq, "floor {floor}");
        let mut all: Vec<i64> = snap.all_ids.clone();
        all.sort_unstable();
        let mut want: Vec<i64> = items.iter().map(|i| i.item.id).collect();
        want.sort_unstable();
        assert_eq!(all, want, "all ids, floor {floor}");
        let mut aliased: Vec<(i64, Vec<u8>)> = snap.aliased.clone();
        aliased.sort();
        let mut want_aliased: Vec<(i64, Vec<u8>)> = items
            .iter()
            .filter_map(|i| i.meta.src_key.clone().map(|k| (i.item.id, k)))
            .collect();
        want_aliased.sort();
        assert_eq!(aliased, want_aliased, "aliases, floor {floor}");
        let want_changed: Vec<IcsLite> = items
            .iter()
            .filter(|i| i.item.modseq >= floor)
            .map(|i| IcsLite {
                id: i.item.id,
                uid: i.item.uid,
                flags: i.item.flags,
                size: i.item.size,
                received_at: i.item.received_at,
                change_cn: i.meta.change_cn,
                read_cn: i.meta.read_cn,
                src_key: i.meta.src_key.clone(),
            })
            .collect();
        assert_eq!(snap.changed, want_changed, "changed rows, floor {floor}");
    }
}
