//! A contents download planned from the narrow rows of the messages the client may lack (`plan_contents_lean`) produces
//! the same stream and the same final state as the one planned from every message of the folder
//! (`plan_contents_full`), over generated folders with additions, modifications, read-flag changes, moves, soft and
//! hard deletions, FAI messages and imported identities, for several synchronization flags and client states.

use crate::env::{Env, Folders};
use crate::fx::{Atom, AtomQueue};
use crate::ics::{IcsState, Idset};
use crate::ics_sync::{self, SyncCfg};
use crate::ids::{LOCAL_REPLID, MailboxIdentity, StoreId, client_source_key};
use crate::named::NamedMap;
use crate::rights::Access;
use crate::scenario_tests::mail;
use crate::tests::env;
use ex_store::{Flags, FolderRole, MessageUpdate, NewMessage};
use std::sync::Arc;

const ALICE: &str = "alice@example.test";

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

async fn session_env(e: &crate::tests::Env, acct: i64) -> Env {
    let identity = Arc::new(MailboxIdentity::new(acct, ALICE, "Alice Example", "mail.example.test"));
    let named = NamedMap::default();
    named.load(&e.state.store, acct).await;
    let folders = Arc::new(Folders::load(&e.state.store, acct).await.unwrap());
    let access = Arc::new(Access::owner(acct, "Alice Example".into(), identity.address_book_entry_id()));
    Env { state: e.state.clone(), identity, named: Arc::new(named), folders, cpid: 1252, access, public: false }
}

fn flat(atoms: &[Atom]) -> Vec<(Vec<u8>, usize)> {
    atoms.iter().map(|a| (a.data.clone(), a.fixed)).collect()
}

/// The whole stream of a planned download: the head, then what every step produces.
async fn run(env: &Env, planned: Result<(ics_sync::Gen, Vec<Atom>, IcsState), u32>) -> (Vec<(Vec<u8>, usize)>, Vec<Vec<u8>>, IcsState, u32) {
    let (mut g, head, st) = planned.expect("planned");
    let total = g.steps_total();
    let mut steps = Vec::new();
    loop {
        let mut q = AtomQueue::default();
        let fin = g.step(env, &mut q).await;
        steps.push(q.take(usize::MAX));
        if fin {
            break;
        }
        assert!(steps.len() < 10_000);
    }
    (flat(&head), steps, st, total)
}

#[tokio::test]
async fn a_download_planned_from_the_changes_equals_one_planned_from_every_message() {
    let e = env().await;
    let acct = e.state.store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let store = e.state.store.clone();
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap().id;
    let archive = store.folder_by_role(acct, FolderRole::Archive).await.unwrap().id;
    let deleted = store.folder_by_role(acct, FolderRole::DeletedItems).await.unwrap().id;
    let env = session_env(&e, acct).await;
    let guid = env.identity.repl_guid;
    let mut r = Rng(0x1234_5678_9abc_def1);
    let base = chrono::Utc::now() - chrono::Duration::days(30);
    let mut ids: Vec<i64> = Vec::new();
    let mut next_alias = 0x7_0000u64;
    let mut n = 0usize;
    let mut client: Vec<IcsState> = vec![IcsState::default(); 3];
    let mut compared = 0usize;
    let mut sent_some = 0usize;
    for round in 0..40 {
        // Changes since the last download.
        let changes = if round == 0 { 120 } else { 1 + r.below(10) };
        for _ in 0..changes {
            n += 1;
            match if round == 0 { r.below(2) } else { r.below(11) } {
                0 | 1 => {
                    let raw = mail("Dave <dave@example.test>", "alice@example.test", &format!("Message {n}"), "body");
                    // Several messages share a delivery time.
                    let at = base + chrono::Duration::hours(r.below(30) as i64);
                    let flags = if r.below(3) == 0 { Flags::SEEN } else { Flags::default() };
                    ids.push(store.append_message(acct, inbox, &raw, flags, &[], Some(at)).await.unwrap().id);
                }
                2 => {
                    let id = ids[r.below(ids.len())];
                    if let Ok(it) = store.item(acct, id).await {
                        let f = if it.flags.contains(Flags::SEEN) { it.flags.without(Flags::SEEN) } else { it.flags.with(Flags::SEEN) };
                        let _ = store.set_flags(acct, id, f, None).await;
                    }
                }
                3 => {
                    let id = ids[r.below(ids.len())];
                    let _ = store.update_message(acct, id, MessageUpdate { subject: Some(format!("Edited {n}")), ..Default::default() }).await;
                }
                4 => {
                    let id = ids[r.below(ids.len())];
                    if let Ok(it) = store.item(acct, id).await {
                        let to = if it.folder_id == inbox { archive } else { inbox };
                        let _ = store.move_item(acct, id, to).await;
                    }
                }
                5 => {
                    let id = ids[r.below(ids.len())];
                    let _ = store.move_item(acct, id, deleted).await;
                }
                6 => {
                    let _ = store.purge_item(acct, ids[r.below(ids.len())]).await;
                }
                7 => {
                    let m = store
                        .create_message(acct, inbox, NewMessage { item_class: "IPM.Configuration.Test".into(), subject: format!("cfg {n}"), associated: true, ..Default::default() })
                        .await
                        .unwrap();
                    ids.push(m.id);
                }
                8 => {
                    // A message a client created: it keeps the id the client gave it.
                    let id = ids[r.below(ids.len())];
                    next_alias += 1;
                    let key = client_source_key(&guid, StoreId::new(LOCAL_REPLID, next_alias)).unwrap();
                    let _ = store.set_item_identity(acct, id, &key, &[1, 2, 3], &[4, 5]).await;
                }
                9 => {
                    // Only the read flag of a message in a long-lived state.
                    let id = ids[r.below(ids.len())];
                    let _ = store.set_flags(acct, id, Flags::SEEN, None).await;
                }
                _ => {
                    let id = ids[r.below(ids.len())];
                    let _ = store.update_message(acct, id, MessageUpdate { received_at: Some(base + chrono::Duration::hours(r.below(30) as i64)), ..Default::default() }).await;
                }
            }
        }
        // Three clients with different needs, each continuing from its own state.
        for (c, state) in client.iter_mut().enumerate() {
            let mut flags = ics_sync::SYNC_UNICODE | ics_sync::SYNC_NORMAL;
            if c != 1 || r.below(2) == 0 {
                flags |= ics_sync::SYNC_READ_STATE;
            }
            if c != 2 || r.below(3) != 0 {
                flags |= ics_sync::SYNC_FAI;
            }
            if r.below(6) == 0 {
                flags |= ics_sync::SYNC_NO_DELETIONS;
            }
            if r.below(3) == 0 {
                flags |= ics_sync::SYNC_PROGRESS;
            }
            if r.below(10) == 0 {
                flags &= !ics_sync::SYNC_NORMAL;
            }
            let mut extra = ics_sync::EXTRA_EID | ics_sync::EXTRA_CN;
            if r.below(2) == 0 {
                extra |= ics_sync::EXTRA_ORDER_BY_DELIVERY;
            }
            let cfg = SyncCfg { contents: true, folder: inbox, flags, extra, send_options: ics_sync::SEND_UNICODE, restriction: None, tags: Vec::new() };
            // Now and then the client's state has holes (a download that was cut short, or a restricted one).
            if round > 0 && r.below(5) == 0 {
                let seen = state.seen.entry(guid).or_default();
                let top = seen.ranges().last().map_or(1, |x| x.1).max(2);
                let lo = 1 + r.next() % top;
                *seen = seen.subtract(&Idset::from_ranges([(lo, lo + r.next() % 8)]));
            }
            if round > 0 && r.below(7) == 0 {
                state.read.remove(&guid);
            }
            let full = run(&env, ics_sync::plan_contents_full(&env, cfg.clone(), state).await).await;
            let lean = run(&env, ics_sync::plan_contents_lean(&env, cfg.clone(), state).await).await;
            assert_eq!(lean.0, full.0, "round {round} client {c}: head");
            assert_eq!(lean.3, full.3, "round {round} client {c}: steps");
            assert_eq!(lean.1, full.1, "round {round} client {c}: stream");
            assert_eq!(lean.2, full.2, "round {round} client {c}: state");
            compared += 1;
            if full.3 > 1 {
                sent_some += 1;
            }
            // The client keeps the state it ended with (sometimes it does not: it lost its download).
            if r.below(8) != 0 {
                *state = full.2;
            }
        }
    }
    assert_eq!(compared, 120);
    assert!(sent_some > 30, "downloads carried messages ({sent_some})");
}

/// An incremental download of a large folder with one change reads the narrow row of that one message and sends only
/// it; the initial download plans every message as an id, its content is read as the transfer reaches it.
#[tokio::test]
async fn an_incremental_download_of_a_large_folder_reads_only_the_change() {
    const N: usize = 600;
    let e = env().await;
    let acct = e.state.store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let store = e.state.store.clone();
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap().id;
    let env = session_env(&e, acct).await;
    let mut ids = Vec::new();
    for i in 0..N {
        let raw = mail("Dave <dave@example.test>", "alice@example.test", &format!("Message {i}"), "body");
        ids.push(store.append_message(acct, inbox, &raw, Flags::default(), &[], None).await.unwrap().id);
    }
    let cfg = SyncCfg {
        contents: true,
        folder: inbox,
        flags: ics_sync::SYNC_UNICODE | ics_sync::SYNC_NORMAL | ics_sync::SYNC_FAI,
        extra: ics_sync::EXTRA_EID | ics_sync::EXTRA_CN,
        send_options: ics_sync::SEND_UNICODE,
        restriction: None,
        tags: Vec::new(),
    };
    let (g1, _head, state) = ics_sync::plan_contents_lean(&env, cfg.clone(), &IcsState::default()).await.unwrap();
    assert!(g1.steps_total() as usize > N, "every message is planned");
    drop(g1);
    store.update_message(acct, ids[N / 2], MessageUpdate { subject: Some("Edited".into()), ..Default::default() }).await.unwrap();
    let seen = state.seen.get(&env.identity.repl_guid).cloned().unwrap_or_default();
    let floor = i64::try_from(seen.ranges().first().map_or(1, |r| r.1 + 1)).unwrap();
    let snap = store.ics_snapshot(acct, inbox, floor).await.unwrap();
    assert_eq!(snap.changed.len(), 1, "only the changed message is read as a plan row");
    assert_eq!(snap.changed[0].id, ids[N / 2]);
    let (g2, _, _) = ics_sync::plan_contents_lean(&env, cfg, &state).await.unwrap();
    assert_eq!(g2.steps_total(), 2, "one message and the tail");
}
