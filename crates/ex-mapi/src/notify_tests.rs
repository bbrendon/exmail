//! The notification pump after a mass change: the store is read in bounded pages, and every notification is
//! delivered exactly once, in change order, across the collections the client makes.

use crate::env::{Env as MapiEnv, Folders};
use crate::ids::{MailboxIdentity, mid_for_item_row};
use crate::named::NamedMap;
use crate::notify::{self, FNEV_OBJECT_MODIFIED, MAX_EVENTS, NotifyShared, Registration, Scope};
use crate::rights::Access;
use crate::wire::{Reader, Writer};
use ex_store::Flags;
use std::collections::HashMap;
use std::sync::Arc;

const ALICE: &str = "alice@example.test";
const MESSAGE: &[u8] = b"From: A <a@example.test>\r\nTo: alice@example.test\r\nSubject: Hi\r\nMessage-ID: <m@example.test>\r\n\r\nBody\r\n";

async fn session_env(e: &crate::tests::Env, acct: i64) -> MapiEnv {
    let identity = Arc::new(MailboxIdentity::new(
        acct,
        ALICE,
        "Alice Example",
        "mail.example.test",
    ));
    let named = NamedMap::default();
    named.load(&e.state.store, acct).await;
    let folders = Arc::new(Folders::load(&e.state.store, acct).await.unwrap());
    let access = Arc::new(Access::owner(
        acct,
        "Alice Example".into(),
        identity.address_book_entry_id(),
    ));
    MapiEnv {
        state: e.state.clone(),
        identity,
        named: Arc::new(named),
        folders,
        cpid: 1252,
        access,
        public: false,
    }
}

/// The message events (`FNEV_OBJECT_MODIFIED` on an item) of one RopNotify buffer, as the 8-byte MIDs they name.
fn message_events(bytes: &[u8]) -> Vec<[u8; 8]> {
    let mut r = Reader::new(bytes);
    let mut out = Vec::new();
    while !r.is_empty() {
        assert_eq!(
            r.u8().unwrap(),
            crate::ropids::NOTIFY,
            "a RopNotify response"
        );
        let _handle = r.u32().unwrap();
        let _logon = r.u8().unwrap();
        let flags = r.u16().unwrap();
        if flags & 0x8000 != 0 {
            // A message event: FID, MID and (except for a deletion) a 16-bit reserved field.
            let _fid = r.bytes(8).unwrap();
            let mut mid = [0u8; 8];
            mid.copy_from_slice(r.bytes(8).unwrap());
            if flags & 0x7fff != notify::FNEV_OBJECT_DELETED {
                assert_eq!(r.u16().unwrap(), 0);
            }
            if flags & 0x7fff == FNEV_OBJECT_MODIFIED {
                out.push(mid);
            }
        } else if flags & notify::FNEV_SEARCH_COMPLETE != 0 {
            let _fid = r.bytes(8).unwrap();
        } else {
            // The folder's counts (FNEV_OBJECT_MODIFIED | 0x1000 | 0x2000).
            let _fid = r.bytes(8).unwrap();
            let _reserved = r.u16().unwrap();
            let _total = r.u32().unwrap();
            let _unread = r.u32().unwrap();
        }
    }
    out
}

#[tokio::test]
async fn a_mass_change_is_batched_without_lost_or_duplicated_notifications() {
    mass_change(usize::MAX).await;
}

/// Exchange hands the collector the room the response has left: a small response carries fewer notifications,
/// none is thrown away, and the rest follow in the next responses (`NotificationCollector.TryAddNotification`).
#[tokio::test]
async fn a_small_response_carries_what_fits_and_the_rest_follows() {
    mass_change(1000).await;
}

async fn mass_change(budget: usize) {
    const N: usize = 1000;
    let e = crate::tests::env().await;
    let acct = crate::scenario_tests::account_id(&e, ALICE).await;
    let inbox = e
        .state
        .store
        .folder_by_role(acct, ex_store::FolderRole::Inbox)
        .await
        .unwrap()
        .id;
    let mut ids = Vec::with_capacity(N);
    for _ in 0..N {
        ids.push(
            e.state
                .store
                .append_message(acct, inbox, MESSAGE, Flags::default(), &[], None)
                .await
                .unwrap()
                .id,
        );
    }
    let env = session_env(&e, acct).await;
    // The baseline a session has after logon; the changes below are the ones it must hear about.
    let since = e.state.store.modseq(acct).await.unwrap();
    let shared = NotifyShared::default();
    shared.watch(&e.state.store, acct).await;
    // One transaction, one change number per item, in this order.
    let updates: Vec<(i64, Flags)> = ids
        .iter()
        .map(|id| (*id, Flags::SEEN.with(Flags::FLAGGED)))
        .collect();
    assert_eq!(
        e.state.store.set_flags_many(acct, &updates).await.unwrap(),
        N
    );

    shared.poke(Some(inbox));
    let regs = [Registration {
        handle: 7,
        logon_id: 0,
        types: FNEV_OBJECT_MODIFIED,
        scope: Scope::Store,
    }];
    let mut got: Vec<[u8; 8]> = Vec::new();
    let mut batches: Vec<usize> = Vec::new();
    let mut baseline = since;
    for call in 0..200 {
        let mut out = Writer::new();
        let mut objects = HashMap::new();
        let next = notify::collect(&env, &regs, &mut objects, &shared, baseline, budget, &mut out).await;
        assert!(next >= baseline);
        baseline = next;
        let events = message_events(out.as_slice());
        assert!(
            events.len() <= MAX_EVENTS,
            "batch {call} carried {} events",
            events.len()
        );
        assert!(budget == usize::MAX || out.len() <= budget, "batch {call} wrote {} bytes into {budget}", out.len());
        batches.push(events.len());
        got.extend(events);
        if !shared.is_pending() {
            break;
        }
    }
    // Exchange (`NotificationDataQueue.AddNotificationData`): the queue holds 128; the older notifications are dropped.
    let want: Vec<[u8; 8]> = ids[N - MAX_EVENTS..]
        .iter()
        .map(|id| mid_for_item_row(*id).to_wire())
        .collect();
    assert_eq!(got, want, "the newest 128 changed items once each, in change order");
    // 1000 changes: the queue keeps the newest 128, none of those lost.
    if budget == usize::MAX {
        assert_eq!(batches, vec![MAX_EVENTS]);
    } else {
        assert!(batches.len() > 1 && batches.iter().all(|b| *b > 0 && *b < MAX_EVENTS), "{batches:?}");
    }
}

/// The session queue holds 128
/// (`NotificationQueue`), so 1000 new messages are one response of the newest 128 and the queue is empty after it.
#[tokio::test]
async fn execute_ends_with_rop_pending_while_notifications_are_queued() {
    use crate::scenario_tests::{Ol, account_id, mail};
    use crate::session::{Endpoint, SESSIONS};
    const N: usize = 1000;
    let e = crate::tests::env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = e.state.store.folder_by_role(acct, ex_store::FolderRole::Inbox).await.unwrap().id;
    let mut ol = Ol::start(&e, ALICE).await;
    let mut w = Writer::new();
    w.u8(crate::ropids::REGISTER_NOTIFICATION).u8(0).u8(0).u8(1).u16(0x0004).u8(1);
    let out = ol.exec(w.into_vec()).await;
    assert!(!out.ends_with(&[crate::ropids::PENDING]), "nothing queued yet");
    let session_id = {
        let s = SESSIONS.lookup(&ol.ctx, Endpoint::Emsmdb, acct).unwrap();
        s.emsmdb.lock().await.session_id
    };
    let raw = mail("Dave <dave@example.test>", ALICE, "Bulk", "hello");
    for _ in 0..N {
        e.state.store.append_message(acct, inbox, &raw, Flags::default(), &[], None).await.unwrap();
    }
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let suffix = [crate::ropids::PENDING, session_id as u8, (session_id >> 8) as u8];
    let mut pendings = 0;
    let mut last = Vec::new();
    for _ in 0..50 {
        last = ol.exec(vec![]).await;
        if !last.ends_with(&suffix) {
            break;
        }
        pendings += 1;
    }
    assert_eq!(pendings, 0, "the 128 queued notifications fit one response");
    assert!(!last.ends_with(&suffix), "the response that drained the queue carries no RopPending");
    assert!(!last.is_empty(), "and it carries the notifications");
}
