//! The lists a lazily loaded MAPI contents table is built from: ids in index order, the place of an id in that list, the
//! messages and overlays of a few ids, and the ids with flags a bulk flag change reads.

use ex_store::fixture::{self, FixtureSpec};
use ex_store::{Flags, NewMessage, PropBlob, Store};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_lists_of_a_lazy_table_agree_with_the_full_listing() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let f = fixture::populate(&s, a.id, "bob@example.com", &FixtureSpec::small())
        .await
        .unwrap();
    let raw = b"From: x@example.test\r\nSubject: s\r\nMessage-ID: <a@t>\r\n\r\nb\r\n";
    // Several messages at one instant: the id breaks the tie.
    let same_time = chrono::Utc::now();
    let mut fai = Vec::new();
    for _ in 0..6 {
        s.append_message(a.id, f.inbox, raw, Flags(0), &[], Some(same_time))
            .await
            .unwrap();
    }
    for k in 0..3 {
        fai.push(
            s.create_message(
                a.id,
                f.inbox,
                NewMessage {
                    item_class: "IPM.Configuration.T".into(),
                    subject: format!("cfg {k}"),
                    associated: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .id,
        );
    }
    let items = s.items(a.id, f.inbox).await.unwrap();
    let other = s.items(a.id, f.sent).await.unwrap()[0].id;
    for desc in [true, false] {
        let mut want = items.clone();
        want.sort_by(|x, y| {
            let o = x.received_at.cmp(&y.received_at).then(x.id.cmp(&y.id));
            if desc { o.reverse() } else { o }
        });
        let want: Vec<i64> = want.iter().map(|i| i.id).collect();
        assert_eq!(
            s.listed_ids_by_received(a.id, f.inbox, desc).await.unwrap(),
            want,
            "desc={desc}"
        );
        // The place of an id in the list; FAI, an item of another folder and a missing id have none.
        let mut ask: Vec<i64> = want.iter().copied().step_by(7).collect();
        ask.extend([want[0], *want.last().unwrap(), fai[0], other, 999_999_999]);
        let ranks = s
            .listed_ranks_by_received(a.id, f.inbox, desc, &ask)
            .await
            .unwrap();
        for id in &ask {
            assert_eq!(
                ranks.get(id).copied(),
                want.iter().position(|w| w == id).map(|p| p as i64),
                "desc={desc} id={id}"
            );
        }
        assert!(
            s.listed_ranks_by_received(a.id, f.inbox, desc, &[])
                .await
                .unwrap()
                .is_empty()
        );
    }
    // The listed items with these ids: not the FAI, not another folder's, not a missing one.
    let ids: Vec<i64> = vec![items[0].id, items[3].id, fai[1], other, 999_999_999];
    let got = s.listed_items_by_ids(a.id, f.inbox, &ids).await.unwrap();
    let mut got_ids: Vec<i64> = got.keys().copied().collect();
    got_ids.sort();
    let mut exp = vec![items[0].id, items[3].id];
    exp.sort();
    assert_eq!(got_ids, exp);
    assert_eq!(
        (
            got[&items[3].id].subject.as_str(),
            got[&items[3].id].flags,
            got[&items[3].id].modseq
        ),
        (items[3].subject.as_str(), items[3].flags, items[3].modseq)
    );
    s.set_item_overlay(
        a.id,
        items[3].id,
        &[PropBlob {
            tag: 0x6001_001F,
            value: b"x\0".to_vec(),
        }],
        &[],
    )
    .await
    .unwrap();
    let ov = s.item_overlays_by_ids(a.id, &ids).await.unwrap();
    assert_eq!(ov.keys().copied().collect::<Vec<_>>(), vec![items[3].id]);
    assert_eq!(ov[&items[3].id][0].tag, 0x6001_001F);
    // Ids and flags in UID order, as `items` gives them.
    s.set_flags(a.id, items[2].id, Flags::SEEN, None)
        .await
        .unwrap();
    let want: Vec<(i64, Flags)> = s
        .items(a.id, f.inbox)
        .await
        .unwrap()
        .iter()
        .map(|i| (i.id, i.flags))
        .collect();
    assert_eq!(s.listed_id_flags(a.id, f.inbox).await.unwrap(), want);
}
