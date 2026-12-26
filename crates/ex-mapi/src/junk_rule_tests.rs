//! The Junk E-mail Rule message of the Inbox over real MAPI/HTTP requests: what Outlook's Junk E-mail Options read and write.

use crate::ids::mid_for_item_row;
use crate::junk_rule::{self, Lists};
use crate::props::{Cell, PropTag, PropValue, pt};
use crate::ropids as id;
use crate::scenario_tests::*;
use crate::tests::env;
use crate::wire::{Reader, Writer};
use ex_smtp::antispam::junk::{self, JunkConfig};
use ex_store::FolderRole;

const CLASS: PropTag = PropTag::new(0x001A, pt::UNICODE);
const PROVIDER: PropTag = PropTag::new(0x65EB, pt::UNICODE);
const NAME: PropTag = PropTag::new(0x65EC, pt::UNICODE);
const STATE: PropTag = PropTag::new(0x65E9, pt::LONG);
const LEVEL: PropTag = PropTag::new(0x65ED, pt::LONG);
const SEQUENCE: PropTag = PropTag::new(0x65F3, pt::LONG);
const CONDITION: PropTag = PropTag::new(0x0E9A, pt::BINARY);
const ACTIONS: PropTag = PropTag::new(0x0E99, pt::BINARY);
const INCLUDE_CONTACTS: PropTag = PropTag::new(0x6100, pt::LONG);
const THRESHOLD: PropTag = PropTag::new(0x6101, pt::LONG);
const PERMANENTLY_DELETE: PropTag = PropTag::new(0x6102, pt::LONG);
const PHISHING_LINKS: PropTag = PropTag::new(0x6107, pt::BOOLEAN);
const COLS: [PropTag; 8] = [CLASS, PROVIDER, NAME, STATE, INCLUDE_CONTACTS, THRESHOLD, CONDITION, ACTIONS];

/// What Outlook does at start-up: opens the Inbox's associated contents table and reads the rule messages.
async fn rule_rows(ol: &mut Ol<'_>) -> Vec<Vec<Cell>> {
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(contents_table(1, 3, 0x02));
    req.extend(set_columns(3, &COLS));
    req.extend(query_rows(3, true, 50));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    Rsp::next(&mut r, id::GET_CONTENTS_TABLE);
    r.skip(4).unwrap();
    Rsp::next(&mut r, id::SET_COLUMNS);
    r.skip(1).unwrap();
    let (_, rows) = parse_rows(r.rest(), &COLS);
    rows.into_iter().filter(|r| matches!(&r[0], Cell::Value(PropValue::Unicode(c)) if c == junk_rule::CLASS)).collect()
}

fn int(c: &Cell) -> Option<i32> {
    match c {
        Cell::Value(PropValue::I32(v)) => Some(*v),
        _ => None,
    }
}

fn bin(c: &Cell) -> Vec<u8> {
    match val(c) {
        PropValue::Binary(b) => b.clone(),
        o => panic!("{o:?}"),
    }
}

async fn config(e: &crate::tests::Env, acct: i64) -> JunkConfig {
    junk::load(&e.state, acct).await.config
}

async fn junk_message(e: &crate::tests::Env, acct: i64) -> Option<ex_store::Item> {
    let inbox = e.state.store.folder_by_role(acct, FolderRole::Inbox).await.unwrap().id;
    e.state.store.items_filtered(acct, inbox, Some(true)).await.unwrap().into_iter().find(|i| i.item_class == junk_rule::CLASS)
}

fn lists_of(c: &Cell) -> Lists {
    Lists::from_condition(&junk_rule::decode_condition(&bin(c)).unwrap()).unwrap()
}

async fn set_cfg(e: &crate::tests::Env, acct: i64, c: &JunkConfig) {
    e.state.store.set_config(acct, junk::KEY, Some(&serde_json::to_value(c).unwrap())).await.unwrap();
}

#[tokio::test]
async fn outlook_finds_the_junk_rule_with_the_defaults() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    assert!(junk_message(&e, acct).await.is_none(), "nothing before a client looks");
    let mut ol = Ol::start(&e, ALICE).await;
    let rows = rule_rows(&mut ol).await;
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!((text(&r[1]).as_str(), text(&r[2]).as_str()), ("JunkEmailRule", "Junk E-mail Rule"));
    // Enabled | ExitAfterExecution | SkipIfSCLIsSafe; contacts not trusted; no threshold until the mode was touched.
    assert_eq!(int(&r[3]), Some(0x31));
    assert_eq!(int(&r[4]), Some(0));
    assert_eq!(int(&r[5]), None);
    assert_eq!(lists_of(&r[6]), Lists::default());
    assert!(!bin(&r[7]).is_empty());
    // The message is the same one on the next look, not a second one.
    assert_eq!(rule_rows(&mut ol).await.len(), 1);
    // The rule message holds a sequence and level of 0 (`JunkEmailRule.Save`).
    let m = junk_message(&e, acct).await.unwrap();
    let overlay = crate::pv::from_blobs(&e.state.store.item_overlay(acct, m.id).await.unwrap());
    assert_eq!(overlay.get(&LEVEL.id()), Some(&PropValue::I32(0)));
    assert_eq!(overlay.get(&SEQUENCE.id()), Some(&PropValue::I32(0)));
    assert!(config(&e, acct).await.enabled);
}

#[tokio::test]
async fn a_change_of_the_configuration_shows_in_outlook() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    rule_rows(&mut ol).await;
    let cfg = JunkConfig {
        enabled: true,
        trusted_lists_only: true,
        contacts_trusted: false,
        trusted_senders_and_domains: vec!["friend@ok.test".into(), "ok.test".into()],
        blocked_senders_and_domains: vec!["spam@bad.test".into(), "junk.test".into()],
        trusted_recipients_and_domains: vec!["list@ok.test".into()],
    };
    set_cfg(&e, acct, &cfg).await;
    let rows = rule_rows(&mut ol).await;
    assert_eq!(rows.len(), 1);
    let lists = lists_of(&rows[0][6]);
    assert_eq!(lists.blocked_emails, ["spam@bad.test"]);
    assert_eq!(lists.blocked_domains, ["@junk.test"]);
    assert_eq!(lists.trusted_sender_emails, ["friend@ok.test"]);
    assert_eq!(lists.trusted_sender_domains, ["@ok.test"]);
    assert_eq!(lists.trusted_recipient_emails, ["list@ok.test"]);
    assert!(lists.trusted_lists_only);
    // The safe-lists-only mode is also the threshold (`SpamFilteringTrustedOnly`).
    assert_eq!(int(&rows[0][5]), Some(i32::MIN));
    // Switched off again: the threshold goes back to the default level, the filter to the SCL.
    let off = JunkConfig { trusted_lists_only: false, enabled: false, ..cfg };
    set_cfg(&e, acct, &off).await;
    let rows = rule_rows(&mut ol).await;
    assert_eq!((int(&rows[0][3]), int(&rows[0][5])), (Some(0x30), Some(6)));
    assert!(!lists_of(&rows[0][6]).trusted_lists_only);
}

#[tokio::test]
async fn what_outlook_saves_into_the_rule_is_what_delivery_follows() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    rule_rows(&mut ol).await;
    let m = junk_message(&e, acct).await.unwrap();
    let mid = mid_for_item_row(m.id);
    let lists = Lists {
        blocked_emails: vec!["spam@bad.test".into()],
        blocked_domains: vec!["@junk.test".into()],
        trusted_sender_emails: vec!["friend@ok.test".into()],
        trusted_recipient_emails: vec!["list@ok.test".into()],
        ..Lists::default()
    };
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(open_message_mode(0, 2, ol.inbox(), mid, 1));
    req.extend(set_props(2, &[
        (CONDITION, PropValue::Binary(junk_rule::encode_condition(&lists.condition()))),
        (INCLUDE_CONTACTS, PropValue::I32(1)),
        // The client's own options (Junk E-mail Options dialog): kept on the message as written.
        (PERMANENTLY_DELETE, PropValue::I32(1)),
        (PHISHING_LINKS, PropValue::Bool(true)),
    ]));
    req.extend(save_changes(2, 2));
    let out = ol.exec(req).await;
    assert!(!out.is_empty());
    let c = config(&e, acct).await;
    assert!(c.enabled && c.contacts_trusted && !c.trusted_lists_only);
    assert_eq!(c.blocked_senders_and_domains, ["spam@bad.test", "junk.test"]);
    assert_eq!(c.trusted_senders_and_domains, ["friend@ok.test"]);
    assert_eq!(c.trusted_recipients_and_domains, ["list@ok.test"]);
    // Delivery by the config: the blocked address and domain are junk, the trusted sender is not.
    let l = junk::load(&e.state, acct).await;
    assert!(l.moves_to_junk(Some(0), 5, "spam@bad.test", &[]));
    assert!(l.moves_to_junk(Some(0), 5, "x@junk.test", &[]));
    assert!(!l.moves_to_junk(Some(9), 5, "friend@ok.test", &[]));
    // Looking again does not regenerate the message over Outlook's: the lists and the options are still there.
    let rows = rule_rows(&mut ol).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(lists_of(&rows[0][6]), lists);
    assert_eq!(int(&rows[0][4]), Some(1));
    let overlay = crate::pv::from_blobs(&e.state.store.item_overlay(acct, m.id).await.unwrap());
    assert_eq!(overlay.get(&PERMANENTLY_DELETE.id()), Some(&PropValue::I32(1)));
    assert_eq!(overlay.get(&PHISHING_LINKS.id()), Some(&PropValue::Bool(true)));

    // Outlook switches the filter off (the rule's Enabled bit) and to safe lists only (the template's other tag and the threshold).
    let only = Lists { trusted_lists_only: true, ..lists };
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(open_message_mode(0, 2, ol.inbox(), mid, 1));
    req.extend(set_props(2, &[
        (STATE, PropValue::I32(0x30)),
        (CONDITION, PropValue::Binary(junk_rule::encode_condition(&only.condition()))),
        (THRESHOLD, PropValue::I32(i32::MIN)),
    ]));
    req.extend(save_changes(2, 2));
    ol.exec(req).await;
    let c = config(&e, acct).await;
    assert!(!c.enabled && c.trusted_lists_only);
    assert!(!junk::load(&e.state, acct).await.moves_to_junk(Some(9), 5, "spam@bad.test", &[]), "a disabled rule moves nothing");
}

#[tokio::test]
async fn a_condition_that_cannot_be_read_leaves_the_lists_alone() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    set_cfg(&e, acct, &JunkConfig { blocked_senders_and_domains: vec!["spam@bad.test".into()], ..JunkConfig::default() }).await;
    let mut ol = Ol::start(&e, ALICE).await;
    rule_rows(&mut ol).await;
    let mid = mid_for_item_row(junk_message(&e, acct).await.unwrap().id);
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(open_message_mode(0, 2, ol.inbox(), mid, 1));
    req.extend(set_props(2, &[
        (CONDITION, PropValue::Binary(vec![0xFF, 0xFF, 0xFF])),
        (THRESHOLD, PropValue::I32(i32::MIN)),
        (STATE, PropValue::I32(0x30)),
    ]));
    req.extend(save_changes(2, 2));
    ol.exec(req).await;
    let c = config(&e, acct).await;
    // The scalar settings are taken, the lists stay; only the threshold decides the safe-lists-only mode then.
    assert_eq!(c.blocked_senders_and_domains, ["spam@bad.test"]);
    assert!(!c.enabled && c.trusted_lists_only);
}

#[tokio::test]
async fn deleting_the_rule_turns_the_filter_off_and_it_stays_gone() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    set_cfg(&e, acct, &JunkConfig { blocked_senders_and_domains: vec!["spam@bad.test".into()], ..JunkConfig::default() }).await;
    let mut ol = Ol::start(&e, ALICE).await;
    rule_rows(&mut ol).await;
    let mid = mid_for_item_row(junk_message(&e, acct).await.unwrap().id);
    let mut dm = Writer::new();
    hdr(&mut dm, id::HARD_DELETE_MESSAGES, 1, None);
    dm.u8(0).u8(0).bytes(&mid_list(&[mid]));
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(dm.into_vec());
    ol.exec(req).await;
    assert!(junk_message(&e, acct).await.is_none());
    let c = config(&e, acct).await;
    assert!(!c.enabled && c.blocked_senders_and_domains.is_empty());
    assert!(rule_rows(&mut ol).await.is_empty(), "not made again while the configuration is as the deletion left it");
    // A cmdlet turning the filter on again makes the rule (JunkEmailRule.Save with isNew).
    set_cfg(&e, acct, &JunkConfig::default()).await;
    assert_eq!(rule_rows(&mut ol).await.len(), 1);
}

/// Outlook saves `cond` (and the threshold, when given) into the junk rule message.
async fn outlook_saves(ol: &mut Ol<'_>, e: &crate::tests::Env, acct: i64, cond: &ex_rules::restrict::Restriction, threshold: Option<i32>) {
    let mid = mid_for_item_row(junk_message(e, acct).await.unwrap().id);
    let mut props = vec![(CONDITION, PropValue::Binary(junk_rule::encode_condition(cond)))];
    if let Some(t) = threshold {
        props.push((THRESHOLD, PropValue::I32(t)));
    }
    let mut req = open_folder(0, 1, ol.inbox());
    req.extend(open_message_mode(0, 2, ol.inbox(), mid, 1));
    req.extend(set_props(2, &props));
    req.extend(save_changes(2, 2));
    ol.exec(req).await;
}

#[tokio::test]
async fn a_long_condition_is_whole_in_the_table_up_to_25600_bytes() {
    // The extended rule condition is not cut to 510 bytes like other binaries,
    // and is ecNotEnoughMemory (a client opens the stream) above 25600.
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    rule_rows(&mut ol).await;
    let many = |n: usize| (0..n).map(|i| format!("sender{i:04}@bad.test")).collect::<Vec<_>>();
    set_cfg(&e, acct, &JunkConfig { blocked_senders_and_domains: many(40), ..JunkConfig::default() }).await;
    let rows = rule_rows(&mut ol).await;
    assert!(bin(&rows[0][6]).len() > 510);
    assert_eq!(lists_of(&rows[0][6]).blocked_emails, many(40));
    set_cfg(&e, acct, &JunkConfig { blocked_senders_and_domains: many(700), ..JunkConfig::default() }).await;
    let rows = rule_rows(&mut ol).await;
    assert!(matches!(rows[0][6], Cell::Error(0x8007_000E)), "{:?}", rows[0][6]);
}

#[tokio::test]
async fn a_condition_of_another_shape_is_read_by_path() {
    // Each list from its own path, empty when the path is missing.
    use ex_rules::restrict::Restriction;
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    set_cfg(&e, acct, &JunkConfig { trusted_senders_and_domains: vec!["friend@ok.test".into()], blocked_senders_and_domains: vec!["old@bad.test".into()], ..JunkConfig::default() }).await;
    let mut ol = Ol::start(&e, ALICE).await;
    rule_rows(&mut ol).await;
    let blocked = Restriction::Or(vec![Restriction::Content { fuzzy: 0x10000, tag: PropTag::new(0x0C1F, pt::UNICODE), value: PropValue::Unicode("new@bad.test".into()) }]);
    // Only the blocked senders have their place: And(Or(Or(blocked))).
    let cond = Restriction::And(vec![Restriction::Or(vec![blocked])]);
    outlook_saves(&mut ol, &e, acct, &cond, Some(i32::MIN)).await;
    let c = config(&e, acct).await;
    assert_eq!(c.blocked_senders_and_domains, ["new@bad.test"]);
    assert!(c.trusted_senders_and_domains.is_empty());
    // The mode is the threshold's, as the template's own tag was not there.
    assert!(c.trusted_lists_only);
}

#[tokio::test]
async fn the_mailbox_own_address_and_the_accepted_domains_are_left_out_of_the_lists() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    rule_rows(&mut ol).await;
    let domain = e.state.config.domains[0].clone();
    let lists = Lists {
        blocked_emails: vec![ALICE.to_ascii_uppercase(), "spam@bad.test".into()],
        blocked_domains: vec![format!("@{domain}"), "@junk.test".into()],
        trusted_sender_domains: vec![domain.clone()],
        ..Lists::default()
    };
    outlook_saves(&mut ol, &e, acct, &lists.condition(), None).await;
    let c = config(&e, acct).await;
    assert_eq!(c.blocked_senders_and_domains, ["spam@bad.test", "junk.test"]);
    assert!(c.trusted_senders_and_domains.is_empty());
}

#[tokio::test]
async fn a_change_of_the_configuration_is_written_into_the_message_at_once() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    rule_rows(&mut ol).await;
    let before = junk_message(&e, acct).await.unwrap();
    let cfg = JunkConfig { blocked_senders_and_domains: vec!["spam@bad.test".into()], trusted_senders_and_domains: vec!["friend@ok.test".into()], trusted_recipients_and_domains: vec!["friend@ok.test".into()], ..JunkConfig::default() };
    set_cfg(&e, acct, &cfg).await;
    junk_rule::sync_account(&e.state, acct).await;
    // The message was rewritten without any client reading the table: its content and its change number moved (an FAI change is
    // not a store event for other protocols; the client's content sync of the Inbox, FAI included, downloads it).
    let after = junk_message(&e, acct).await.unwrap();
    assert_eq!(after.id, before.id);
    assert!(after.modseq > before.modseq);
    let overlay = crate::pv::from_blobs(&e.state.store.item_overlay(acct, after.id).await.unwrap());
    let Some(PropValue::Binary(b)) = overlay.get(&CONDITION.id()) else { panic!("no condition") };
    let lists = Lists::from_condition(&junk_rule::decode_condition(b).unwrap()).unwrap();
    assert_eq!((lists.blocked_emails.as_slice(), lists.trusted_sender_emails.as_slice(), lists.trusted_recipient_emails.as_slice()), (&["spam@bad.test".to_owned()][..], &["friend@ok.test".to_owned()][..], &["friend@ok.test".to_owned()][..]));
    // Nothing changed since: a second write is not made.
    junk_rule::sync_account(&e.state, acct).await;
    assert_eq!(junk_message(&e, acct).await.unwrap().modseq, after.modseq);
}

#[tokio::test]
async fn the_watcher_writes_a_change_made_by_another_process() {
    // The admin shell is a process of its own: its write to the config reaches the message of the running server.
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    rule_rows(&mut ol).await;
    let state = e.state.clone();
    let watcher = tokio::spawn(async move { junk_rule::watch(state).await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    set_cfg(&e, acct, &JunkConfig { blocked_senders_and_domains: vec!["spam@bad.test".into()], ..JunkConfig::default() }).await;
    let mut found = false;
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let m = junk_message(&e, acct).await.unwrap();
        let overlay = crate::pv::from_blobs(&e.state.store.item_overlay(acct, m.id).await.unwrap());
        if let Some(PropValue::Binary(b)) = overlay.get(&CONDITION.id())
            && Lists::from_condition(&junk_rule::decode_condition(b).unwrap()).unwrap().blocked_emails == ["spam@bad.test"]
        {
            found = true;
            break;
        }
    }
    watcher.abort();
    assert!(found, "the rule message did not follow the configuration");
}

#[tokio::test]
async fn safe_senders_saved_by_outlook_stay_apart_from_safe_recipients() {
    // What Outlook
    // saves to Safe Senders alone is not in Safe Recipients, and removing it there removes it from the configuration.
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    rule_rows(&mut ol).await;
    let added = Lists { trusted_sender_emails: vec!["zzsafe@example.com".into()], ..Lists::default() };
    outlook_saves(&mut ol, &e, acct, &added.condition(), None).await;
    let c = config(&e, acct).await;
    assert_eq!(c.trusted_senders_and_domains, ["zzsafe@example.com"]);
    assert!(c.trusted_recipients_and_domains.is_empty());
    let rows = rule_rows(&mut ol).await;
    assert_eq!(lists_of(&rows[0][6]), added, "not regenerated over what Outlook saved");
    outlook_saves(&mut ol, &e, acct, &Lists::default().condition(), None).await;
    let c = config(&e, acct).await;
    assert!(c.trusted_senders_and_domains.is_empty() && c.trusted_recipients_and_domains.is_empty());
    assert_eq!(lists_of(&rule_rows(&mut ol).await[0][6]), Lists::default());
    // A cmdlet write puts the address in both lists of the rule, so Outlook's Safe Recipients tab shows it too.
    let both = JunkConfig { trusted_senders_and_domains: vec!["zzsafe@example.com".into()], trusted_recipients_and_domains: vec!["zzsafe@example.com".into()], ..JunkConfig::default() };
    set_cfg(&e, acct, &both).await;
    let lists = lists_of(&rule_rows(&mut ol).await[0][6]);
    assert_eq!((lists.trusted_sender_emails, lists.trusted_recipient_emails), (vec!["zzsafe@example.com".to_owned()], vec!["zzsafe@example.com".to_owned()]));
}

#[tokio::test]
async fn the_filter_level_is_the_threshold_the_client_wrote_and_survives_a_cmdlet_change() {
    // The level Outlook wrote (here 3, high) is kept on the message when a list changes.
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    assert_eq!(int(&rule_rows(&mut ol).await[0][5]), None);
    outlook_saves(&mut ol, &e, acct, &Lists::default().condition(), Some(3)).await;
    assert_eq!(config(&e, acct).await, JunkConfig::default());
    set_cfg(&e, acct, &JunkConfig { blocked_senders_and_domains: vec!["spam@bad.test".into()], ..JunkConfig::default() }).await;
    let rows = rule_rows(&mut ol).await;
    assert_eq!(int(&rows[0][5]), Some(3));
    assert_eq!(lists_of(&rows[0][6]).blocked_emails, ["spam@bad.test"]);
}

#[tokio::test]
async fn a_change_made_while_the_server_was_down_is_written_at_start() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    rule_rows(&mut ol).await;
    set_cfg(&e, acct, &JunkConfig { blocked_senders_and_domains: vec!["spam@bad.test".into()], ..JunkConfig::default() }).await;
    let state = e.state.clone();
    let watcher = tokio::spawn(async move { junk_rule::watch(state).await });
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    watcher.abort();
    let m = junk_message(&e, acct).await.unwrap();
    let overlay = crate::pv::from_blobs(&e.state.store.item_overlay(acct, m.id).await.unwrap());
    let Some(PropValue::Binary(b)) = overlay.get(&CONDITION.id()) else { panic!("no condition") };
    assert_eq!(Lists::from_condition(&junk_rule::decode_condition(b).unwrap()).unwrap().blocked_emails, ["spam@bad.test"]);
}
