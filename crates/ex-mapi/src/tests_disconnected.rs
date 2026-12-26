//! A disabled or removed mailbox can't be opened or found over MAPI (analysis/124).

use super::*;
use crate::{props::ec, ropids as id, scenario_tests::*, wire::{Reader, Writer}};
use ex_core::ids::legacy_dn;
use ex_store::{Disconnect, Trustee, mailbox_rights};

const ALICE: &str = "alice@example.test";
const BOB: &str = "bob@example.test";

fn logon(essdn: &str) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(id::LOGON).u8(1).u8(5).u8(1).u32(0x0100_0000).u32(0);
    w.u16(essdn.len() as u16 + 1).cstr(essdn);
    w.into_vec()
}

fn code_of(out: &[u8]) -> u32 {
    Rsp::next(&mut Reader::new(out), id::LOGON).code
}

#[tokio::test]
async fn a_disconnected_mailbox_cannot_be_opened() {
    let e = env().await;
    let s = e.state.store.clone();
    let alice = s.account_by_address(ALICE).await.unwrap().unwrap().id;
    let bob = s.account_by_address(BOB).await.unwrap().unwrap().id;
    s.grant_mailbox_rights(bob, Trustee::Account(alice), mailbox_rights::FULL_ACCESS, None).await.unwrap();
    let mut ol = Ol::start(&e, ALICE).await;
    assert_eq!(code_of(&ol.exec(logon(&legacy_dn(BOB))).await), 0);
    let (ctx, seq) = connect(&e, BOB).await;

    s.disconnect_mailbox(bob, Disconnect::Disable).await.unwrap();

    // Neither Full Access, which had opened it, nor its own user and session reach it.
    assert_eq!(code_of(&ol.exec(logon(&legacy_dn(BOB))).await), ec::UNKNOWN_USER);
    let exec = execute_body(vec![], vec![], 0, Encoding::PLAIN);
    let r = mapi(&e, BOB, EMSMDB, "Execute", &[("MapiContext", &ctx), ("MapiSequence", &seq)], exec).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = mapi(&e, BOB, EMSMDB, "Connect", &[], connect_body("")).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}
