//! RopModifyRules / RopGetRulesTable over real MAPI/HTTP requests (MS-OXORULE).

use crate::props::{Cell, PropTag, PropValue, Style, ec, pt, read_row};
use crate::ropids as id;
use crate::scenario_tests::*;
use crate::tests::env;
use crate::wire::{Reader, Writer};
use ex_rules::rule::{self, ActionData, RuleAction, op};
use crate::ids::StoreId;
use ex_store::FolderRole;

fn code_of(out: &[u8], rop: u8) -> u32 {
    Rsp::next(&mut Reader::new(out), rop).code
}

/// One ModifyRules row: flags, then name / sequence / state / provider, a condition `Exist(PR_SUBJECT)` and the actions.
fn rule_row(flag: u8, rule_id: Option<i64>, name: &str, sequence: i32, actions: Option<&[RuleAction]>) -> Vec<u8> {
    let mut w = Writer::new();
    let mut n = 4;
    if rule_id.is_some() {
        n += 1;
    }
    if actions.is_some() {
        n += 2;
    }
    w.u8(flag).u16(n as u16);
    if let Some(i) = rule_id {
        PropValue::I64(i).write_tagged(&mut w, rule::RULE_ID, Style::Rop);
    }
    PropValue::Unicode(name.into()).write_tagged(&mut w, rule::RULE_NAME, Style::Rop);
    PropValue::I32(sequence).write_tagged(&mut w, rule::RULE_SEQUENCE, Style::Rop);
    PropValue::I32(1).write_tagged(&mut w, rule::RULE_STATE, Style::Rop);
    PropValue::Unicode("RuleOrganizer".into()).write_tagged(&mut w, rule::RULE_PROVIDER, Style::Rop);
    if let Some(a) = actions {
        w.u32(PropTag::new(rule::RULE_CONDITION, pt::SRESTRICTION).0).u8(8).u32(PropTag::new(0x0037, pt::UNICODE).0);
        w.u32(PropTag::new(rule::RULE_ACTIONS, pt::ACTIONS).0).bytes(&rule::encode_actions(a));
    }
    w.into_vec()
}

fn modify_rules(idx: u8, flags: u8, rows: &[Vec<u8>]) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(id::MODIFY_RULES).u8(0).u8(idx).u8(flags).u16(rows.len() as u16);
    for r in rows {
        w.bytes(r);
    }
    w.into_vec()
}

async fn rules_table(ol: &mut Ol<'_>, folder_idx: u8, table_idx: u8) -> Vec<(i64, i32, i32, String, String)> {
    let mut w = Writer::new();
    hdr(&mut w, id::GET_RULES_TABLE, folder_idx, Some(table_idx));
    w.u8(0x40);
    let out = ol.exec(w.into_vec()).await;
    assert_eq!(code_of(&out, id::GET_RULES_TABLE), 0);
    let cols = [
        PropTag::new(rule::RULE_ID, pt::I8),
        PropTag::new(rule::RULE_SEQUENCE, pt::LONG),
        PropTag::new(rule::RULE_STATE, pt::LONG),
        PropTag::new(rule::RULE_NAME, pt::UNICODE),
        PropTag::new(rule::RULE_PROVIDER, pt::UNICODE),
    ];
    let mut req = set_columns(table_idx, &cols);
    req.extend(query_rows(table_idx, true, 100));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::SET_COLUMNS);
    r.skip(1).unwrap();
    let (_, rows) = parse_rows(r.rest(), &cols);
    rows.iter()
        .map(|r| {
            let i = |c| match val(c) {
                PropValue::I32(n) => *n,
                o => panic!("{o:?}"),
            };
            let id = match val(&r[0]) {
                PropValue::I64(n) => *n,
                o => panic!("{o:?}"),
            };
            (id, i(&r[1]), i(&r[2]), text(&r[3]), text(&r[4]))
        })
        .collect()
}

/// Opens the Inbox at `out_idx` and returns the `(HasRules, IsGhosted)` bytes of the RopOpenFolder reply
async fn open_inbox_flags(ol: &mut Ol<'_>, out_idx: u8) -> (u8, u8) {
    let out = ol.exec(open_folder(0, out_idx, ol.inbox())).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::OPEN_FOLDER);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    (b.u8().unwrap(), b.u8().unwrap())
}

/// PidTagHasRules over ROP GetPropertiesSpecific; `None` when the property is not there (Exchange keeps it only on folders
/// that have had rules).
async fn has_rules_prop(ol: &mut Ol<'_>, idx: u8) -> Option<bool> {
    let out = ol.exec(get_props(idx, &[crate::ptags::HAS_RULES])).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    match &read_row(&mut b, &[crate::ptags::HAS_RULES], Style::Rop).unwrap()[0] {
        Cell::Value(PropValue::Bool(v)) => Some(*v),
        Cell::Error(e) if *e == ec::NOT_FOUND => None,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn has_rules_follows_the_rule_table_in_open_folder_and_the_folder_property() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let inbox_row = inbox_row(&e, alice).await;
    let mut ol = Ol::start(&e, ALICE).await;

    // A folder without rules: OpenFolder reports HasRules=0 and PidTagHasRules is absent (lab: absent, not False).
    assert_eq!(open_inbox_flags(&mut ol, 1).await, (0, 0));
    assert_eq!(has_rules_prop(&mut ol, 1).await, None);

    // After RopModifyRules adds a rule both reflect the stored table.
    let del = [RuleAction { kind: op::MARK_AS_READ, flavor: 0, flags: 0, data: ActionData::None }];
    assert_eq!(code_of(&ol.exec(modify_rules(1, 0, &[rule_row(1, None, "ruletest", 1, Some(&del))])).await, id::MODIFY_RULES), 0);
    assert_eq!(open_inbox_flags(&mut ol, 2).await, (1, 0));
    assert_eq!(has_rules_prop(&mut ol, 2).await, Some(true));

    // Removing the last rule clears the flag.
    let rid = e.state.store.rules(alice, inbox_row).await.unwrap()[0].id;
    let mut remove = Writer::new();
    remove.u8(4).u16(1);
    PropValue::I64(rid).write_tagged(&mut remove, rule::RULE_ID, Style::Rop);
    assert_eq!(code_of(&ol.exec(modify_rules(2, 0, &[remove.into_vec()])).await, id::MODIFY_RULES), 0);
    assert_eq!(open_inbox_flags(&mut ol, 3).await, (0, 0));
}

#[tokio::test]
async fn modify_rules_then_get_rules_table_round_trip() {
    let e = env().await;
    let s = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let inbox_row = inbox_row(&e, alice).await;
    let junk = s.folder_by_role(alice, FolderRole::JunkEmail).await.unwrap().id;
    let mut ol = Ol::start(&e, ALICE).await;
    let fid = ol.inbox();
    let out = ol.exec(open_folder(0, 1, fid)).await;
    assert_eq!(code_of(&out, id::OPEN_FOLDER), 0);

    let mv = [RuleAction::to_folder(op::MOVE, junk)];
    let del = [RuleAction { kind: op::MARK_AS_READ, flavor: 0, flags: 0, data: ActionData::None }];
    let out = ol.exec(modify_rules(1, 0, &[rule_row(1, None, "second", 20, Some(&mv)), rule_row(1, None, "first", 10, Some(&del))])).await;
    assert_eq!(code_of(&out, id::MODIFY_RULES), 0);

    // Read: ordered by sequence; the stored wire forms are kept as sent.
    let rows = rules_table(&mut ol, 1, 2).await;
    assert_eq!(rows.iter().map(|r| r.3.as_str()).collect::<Vec<_>>(), ["first", "second"]);
    assert_eq!((rows[0].1, rows[0].2, rows[0].4.as_str()), (10, 1, "RuleOrganizer"));
    let stored = s.rules(alice, inbox_row).await.unwrap();
    assert_eq!(stored[1].actions.as_deref(), Some(rule::encode_actions(&mv).as_slice()));
    assert_eq!(rule::parse_actions(stored[1].actions.as_deref().unwrap()).unwrap()[0].folder_row(), Some(junk));

    // Modify keeps what the row does not carry; remove drops a rule.
    let first_id = rows[0].0;
    let second_id = rows[1].0;
    let mut modify = rule_row(2, Some(second_id), "second renamed", 30, None);
    // A modify row without actions leaves them alone.
    let out = ol.exec(modify_rules(1, 0, &[std::mem::take(&mut modify), { let mut w = Writer::new(); w.u8(4).u16(1); PropValue::I64(first_id).write_tagged(&mut w, rule::RULE_ID, Style::Rop); w.into_vec() }])).await;
    assert_eq!(code_of(&out, id::MODIFY_RULES), 0);
    let rows = rules_table(&mut ol, 1, 3).await;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].0, rows[0].1, rows[0].3.as_str()), (second_id, 30, "second renamed"));
    assert!(s.rules(alice, inbox_row).await.unwrap()[0].actions.is_some());

    // Unknown rule id, a combined row flag, replace together with remove, an add without actions, and a bad action.
    let gone = { let mut w = Writer::new(); w.u8(4).u16(1); PropValue::I64(first_id).write_tagged(&mut w, rule::RULE_ID, Style::Rop); w.into_vec() };
    let out = ol.exec(modify_rules(1, 0, std::slice::from_ref(&gone))).await;
    assert_eq!(code_of(&out, id::MODIFY_RULES), crate::rop::EC_NOT_FOUND);
    let out = ol.exec(modify_rules(1, 0, &[rule_row(3, None, "x", 1, Some(&del))])).await;
    assert_eq!(code_of(&out, id::MODIFY_RULES), ec::INVALID_PARAMETER);
    let out = ol.exec(modify_rules(1, 1, &[gone])).await;
    assert_eq!(code_of(&out, id::MODIFY_RULES), ec::INVALID_PARAMETER);
    let out = ol.exec(modify_rules(1, 0, &[rule_row(1, None, "x", 1, None)])).await;
    assert_eq!(code_of(&out, id::MODIFY_RULES), ec::INVALID_PARAMETER);
    let nowhere = [RuleAction::to_folder(op::MOVE, 999_999)];
    let out = ol.exec(modify_rules(1, 0, &[rule_row(1, None, "x", 1, Some(&nowhere))])).await;
    assert_eq!(code_of(&out, id::MODIFY_RULES), ec::INVALID_PARAMETER);
    let out = ol.exec(modify_rules(1, 2, &[])).await;
    assert_eq!(code_of(&out, id::MODIFY_RULES), ec::INVALID_PARAMETER);
    assert_eq!(s.rules(alice, inbox_row).await.unwrap().len(), 1, "failed requests change nothing");

    // Replace swaps the whole table.
    let out = ol.exec(modify_rules(1, 1, &[rule_row(1, None, "only", 5, Some(&del))])).await;
    assert_eq!(code_of(&out, id::MODIFY_RULES), 0);
    let rows = rules_table(&mut ol, 1, 4).await;
    assert_eq!(rows.iter().map(|r| r.3.as_str()).collect::<Vec<_>>(), ["only"]);
    assert_eq!(s.folders_with_rules(alice).await.unwrap(), vec![inbox_row]);
}

/// The value of PidTagRuleActions of every row of the rules table, raw.
async fn rule_actions_column(ol: &mut Ol<'_>, folder_idx: u8, table_idx: u8) -> Vec<Vec<u8>> {
    let mut w = Writer::new();
    hdr(&mut w, id::GET_RULES_TABLE, folder_idx, Some(table_idx));
    w.u8(0x40);
    assert_eq!(code_of(&ol.exec(w.into_vec()).await, id::GET_RULES_TABLE), 0);
    let cols = [PropTag::new(rule::RULE_ACTIONS, pt::ACTIONS)];
    let mut req = set_columns(table_idx, &cols);
    req.extend(query_rows(table_idx, true, 100));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::SET_COLUMNS);
    r.skip(1).unwrap();
    // The test reader cannot decode action values: with the one column, a row is its flag byte and the RuleActions bytes.
    let mut r = Rsp::next(&mut r, id::QUERY_ROWS).r;
    r.u8().unwrap();
    assert_eq!(r.u16().unwrap(), 1);
    assert_eq!(r.u8().unwrap(), 0, "StandardPropertyRow");
    vec![r.rest().to_vec()]
}

// A folder a client created offline keeps the id it gave it (its FID is that id); a rule that names it is stored and
// read back with that FID, and delivery finds the folder.
#[tokio::test]
async fn rule_move_to_a_client_allocated_folder_id() {
    let e = env().await;
    let s = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let inbox_row = inbox_row(&e, alice).await;
    let target = s.create_folder(alice, inbox_row, "RuleTarget", "IPF.Note").await.unwrap();
    let identity = crate::ids::MailboxIdentity::new(alice, ALICE, "Alice Example", "mail.example.test");
    // The folder as Outlook uploaded it: SourceKey = this replica's GUID + GLOBCNT 0x1E.
    let client_fid = StoreId::new(crate::ids::LOCAL_REPLID, 0x1E);
    let key = crate::ids::client_source_key(&identity.repl_guid, client_fid).unwrap();
    s.set_folder_identity(alice, target.id, &key, &[1; 22], &[]).await.unwrap();

    let mut ol = Ol::start(&e, ALICE).await;
    let fid = ol.inbox();
    ol.exec(open_folder(0, 1, fid)).await;
    // The action as Outlook sends it: the 21-byte ServerEid names the client FID.
    let sid = ex_rules::props::ServerId { fid: client_fid, mid: StoreId::new(1, 0), instance: 0 };
    let sent = RuleAction { kind: op::MOVE, flavor: 0, flags: 0, data: ActionData::Folder { in_store: true, store_eid: vec![7; 258], folder: sid.encode() } };
    let out = ol.exec(modify_rules(1, 0, &[rule_row(1, None, "to target", 10, Some(std::slice::from_ref(&sent)))])).await;
    assert_eq!(code_of(&out, id::MODIFY_RULES), 0);

    // Stored with the row-derived FID, the store EID as sent.
    let stored = s.rules(alice, inbox_row).await.unwrap();
    let list = rule::parse_actions(stored[0].actions.as_deref().unwrap()).unwrap();
    assert_eq!(list[0].folder_row(), Some(target.id));
    assert!(matches!(&list[0].data, ActionData::Folder { store_eid, .. } if *store_eid == vec![7; 258]));

    // Read back with the client's FID, byte for byte what was written.
    let read = rule_actions_column(&mut ol, 1, 2).await;
    assert_eq!(read[0], rule::encode_actions(std::slice::from_ref(&sent)));

    // Modify with the same actions works too.
    let rid = rules_table(&mut ol, 1, 3).await[0].0;
    let out = ol.exec(modify_rules(1, 0, &[rule_row(2, Some(rid), "renamed", 10, Some(std::slice::from_ref(&sent)))])).await;
    assert_eq!(code_of(&out, id::MODIFY_RULES), 0);

    // Delivery: the stored rule moves a message into the folder.
    let input = ex_rules::eval::RuleInput { id: rid, name: String::new(), state: 1, condition: None, actions: s.rules(alice, inbox_row).await.unwrap()[0].actions.clone() };
    let src: Vec<(PropTag, PropValue)> = Vec::new();
    let o = ex_rules::eval::evaluate_folder(inbox_row, &[input], &ex_rules::restrict::MapSource(&src), &ex_rules::eval::MessageFacts::default(), &|f| f == target.id);
    assert!(matches!(o.fate, ex_rules::eval::Fate::Move(t) if t == target.id));

    // An unknown client FID is still InvalidParam.
    let unknown_sid = ex_rules::props::ServerId { fid: StoreId::new(1, 0x1F), mid: StoreId::new(1, 0), instance: 0 };
    let unknown = RuleAction { data: ActionData::Folder { in_store: true, store_eid: vec![7; 258], folder: unknown_sid.encode() }, ..sent.clone() };
    let out = ol.exec(modify_rules(1, 0, &[rule_row(1, None, "x", 1, Some(&[unknown]))])).await;
    assert_eq!(code_of(&out, id::MODIFY_RULES), ec::INVALID_PARAMETER);
    assert_eq!(s.rules(alice, inbox_row).await.unwrap().len(), 1);
}

#[tokio::test]
async fn hostile_rule_rows_are_rejected_without_a_panic() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let fid = ol.inbox();
    ol.exec(open_folder(0, 1, fid)).await;
    // An action block longer than the buffer, and a huge restriction width.
    let mut w = Writer::new();
    w.u8(id::MODIFY_RULES).u8(0).u8(1).u8(0).u16(1);
    w.u8(1).u16(1).u32(PropTag::new(rule::RULE_ACTIONS, pt::ACTIONS).0).u16(1).u16(0xFFFF).u8(1);
    let out = ol.exec(w.into_vec()).await;
    assert!(out.is_empty() || code_of(&out, id::MODIFY_RULES) != 0);
}

/// The ROP buffer Outlook for Windows sent when the Rules and Alerts dialog opened (GetRulesTable on the Inbox at handle index 0,
/// then SetColumns with PidTagRuleCondition 0x667900FD and PidTagRuleActions 0x668000FE, SetRestriction on the provider,
/// SetColumns, QueryPosition, QueryRows). Captured from a real session; the first SetColumns answered ecInvalidParam before.
const OUTLOOK_RULES_DIALOG: &str = "3f00000140120001000a0014007466030076660201846603007766fd007966fe0080661f008166030083661f0082661f00826614000100290003020001001f0081661f008166520075006c0065004f007200670061006e0069007a0065007200000014000100290003020001001f0081661f008166520075006c0065004f007200670061006e0069007a00650072000000120001000400140074661f008266030077660201846618000100000000000015000100013200";

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

#[tokio::test]
async fn outlook_rules_dialog_buffer_sets_columns_and_lists_the_rules() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let fid = ol.inbox();
    assert_eq!(code_of(&ol.exec(open_folder(0, 1, fid)).await, id::OPEN_FOLDER), 0);
    // Outlook addresses the folder at index 0.
    ol.hs[0] = ol.hs[1];
    // A rule first, so the rows are not empty.
    let del = [RuleAction { kind: op::MARK_AS_READ, flavor: 0, flags: 0, data: ActionData::None }];
    assert_eq!(code_of(&ol.exec(modify_rules(0, 0, &[rule_row(1, None, "ruletest", 1, Some(&del))])).await, id::MODIFY_RULES), 0);

    let out = ol.exec(unhex(OUTLOOK_RULES_DIALOG)).await;
    let mut r = Reader::new(&out);
    for rop in [id::GET_RULES_TABLE, id::SET_COLUMNS, id::RESTRICT, id::RESTRICT, id::SET_COLUMNS] {
        let rsp = Rsp::next(&mut r, rop);
        assert_eq!(rsp.code, 0, "rop {rop:#x}");
        r = rsp.r;
        if rop != id::GET_RULES_TABLE {
            r.skip(1).unwrap();
        }
    }
}

#[tokio::test]
async fn rules_table_rows_carry_condition_and_actions_columns() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let fid = ol.inbox();
    assert_eq!(code_of(&ol.exec(open_folder(0, 1, fid)).await, id::OPEN_FOLDER), 0);
    let del = [RuleAction { kind: op::MARK_AS_READ, flavor: 0, flags: 0, data: ActionData::None }];
    assert_eq!(code_of(&ol.exec(modify_rules(1, 0, &[rule_row(1, None, "ruletest", 1, Some(&del))])).await, id::MODIFY_RULES), 0);
    let mut w = Writer::new();
    hdr(&mut w, id::GET_RULES_TABLE, 1, Some(2));
    w.u8(0x40);
    assert_eq!(code_of(&ol.exec(w.into_vec()).await, id::GET_RULES_TABLE), 0);
    let cols = [
        PropTag::new(rule::RULE_ID, pt::I8),
        PropTag::new(rule::RULE_CONDITION, pt::SRESTRICTION),
        PropTag::new(rule::RULE_ACTIONS, pt::ACTIONS),
    ];
    let mut req = set_columns(2, &cols);
    req.extend(query_rows(2, true, 10));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::SET_COLUMNS);
    r.skip(1).unwrap();
    // The test reader cannot decode restriction values: check the QueryRows header and that the row is not an error row.
    let rsp = Rsp::next(&mut r, id::QUERY_ROWS);
    assert_eq!(rsp.code, 0);
    let mut r = rsp.r;
    r.u8().unwrap();
    assert_eq!(r.u16().unwrap(), 1);
    assert_eq!(r.u8().unwrap(), 0, "StandardPropertyRow, not a flagged row");
    assert_ne!(r.u64().unwrap(), 0);
}
