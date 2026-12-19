//! Rule wire forms (MS-OXORULE): the property rows of RopModifyRules / RopGetRulesTable, `RuleActions` and
//! rule state flags.

use crate::ids::StoreId;
use crate::props::{PropTag, PropValue, Style, pt};
use crate::restrict::Restriction;
use crate::wire::{Reader, WireError, WireResult, Writer};
use uuid::Uuid;

pub const RULE_ID: u16 = 0x6674;
pub const RULE_SEQUENCE: u16 = 0x6676;
pub const RULE_STATE: u16 = 0x6677;
pub const RULE_USER_FLAGS: u16 = 0x6678;
pub const RULE_CONDITION: u16 = 0x6679;
pub const RULE_ACTIONS: u16 = 0x6680;
pub const RULE_PROVIDER: u16 = 0x6681;
pub const RULE_NAME: u16 = 0x6682;
pub const RULE_LEVEL: u16 = 0x6683;
pub const RULE_PROVIDER_DATA: u16 = 0x6684;

/// `RuleStateFlags`.
pub mod state {
    pub const ENABLED: i32 = 0x01;
    pub const ERROR: i32 = 0x02;
    pub const ONLY_WHEN_OOF: i32 = 0x04;
    pub const KEEP_OOF_HISTORY: i32 = 0x08;
    pub const EXIT_AFTER_EXECUTION: i32 = 0x10;
    pub const SKIP_IF_SCL_IS_SAFE: i32 = 0x20;
    pub const PARSE_ERROR: i32 = 0x40;
    pub const LEGACY_OOF_RULE: i32 = 0x80;
    pub const ONLY_WHEN_OOF_EX: i32 = 0x100;
    pub const TEMP_DISABLED: i32 = 0x4000_0000;
}

/// Most action blocks / forward recipients accepted in one rule.
pub const MAX_ACTIONS: usize = 256;
pub const MAX_RECIPIENTS: usize = 1000;
/// Largest condition blob kept.
pub const MAX_BLOB: usize = 256 * 1024;

/// A rule row of a ModifyRules request: the properties the client gave.
#[derive(Debug, Clone, Default)]
pub struct RuleProps {
    pub id: Option<i64>,
    pub sequence: Option<i32>,
    pub state: Option<i32>,
    pub user_flags: Option<i32>,
    pub level: Option<i32>,
    pub provider: Option<String>,
    pub name: Option<String>,
    pub provider_data: Option<Vec<u8>>,
    /// The restriction exactly as sent.
    pub condition: Option<Vec<u8>>,
    /// The `RuleActions` exactly as sent.
    pub actions: Option<Vec<u8>>,
    /// Properties that are not rule properties.
    pub extra: usize,
}

/// Reads `n` tagged values of one rule row (restrictions and actions are kept in wire form).
pub fn read_rule_props(r: &mut Reader<'_>, n: usize) -> WireResult<RuleProps> {
    r.check_count(n, 4)?;
    let mut p = RuleProps::default();
    for _ in 0..n {
        let tag = PropTag(r.u32()?);
        match tag.ptype() {
            pt::SRESTRICTION => {
                let start = r.pos();
                Restriction::read(r)?;
                let raw = r.slice_from(start).to_vec();
                if raw.len() > MAX_BLOB {
                    return Err(WireError::Invalid("rule condition too large"));
                }
                if tag.id() == RULE_CONDITION {
                    p.condition = Some(raw);
                } else {
                    p.extra += 1;
                }
            }
            pt::ACTIONS => {
                let start = r.pos();
                parse_actions_reader(r)?;
                let raw = r.slice_from(start).to_vec();
                if tag.id() == RULE_ACTIONS {
                    p.actions = Some(raw);
                } else {
                    p.extra += 1;
                }
            }
            t => {
                let v = PropValue::read(r, t, Style::Rop)?;
                match (tag.id(), v) {
                    (RULE_ID, PropValue::I64(x)) => p.id = Some(x),
                    (RULE_SEQUENCE, PropValue::I32(x)) => p.sequence = Some(x),
                    (RULE_STATE, PropValue::I32(x)) => p.state = Some(x),
                    (RULE_USER_FLAGS, PropValue::I32(x)) => p.user_flags = Some(x),
                    (RULE_LEVEL, PropValue::I32(x)) => p.level = Some(x),
                    (RULE_PROVIDER, PropValue::Unicode(x)) => p.provider = Some(x),
                    (RULE_PROVIDER, PropValue::Str8(x)) => p.provider = Some(String::from_utf8_lossy(&x).into_owned()),
                    (RULE_NAME, PropValue::Unicode(x)) => p.name = Some(x),
                    (RULE_NAME, PropValue::Str8(x)) => p.name = Some(String::from_utf8_lossy(&x).into_owned()),
                    (RULE_PROVIDER_DATA, PropValue::Binary(x)) => p.provider_data = Some(x),
                    _ => p.extra += 1,
                }
            }
        }
    }
    Ok(p)
}

/// `RuleActionType`.
pub mod op {
    pub const MOVE: u8 = 1;
    pub const COPY: u8 = 2;
    pub const REPLY: u8 = 3;
    pub const OOF_REPLY: u8 = 4;
    pub const DEFER: u8 = 5;
    pub const BOUNCE: u8 = 6;
    pub const FORWARD: u8 = 7;
    pub const DELEGATE: u8 = 8;
    pub const TAG: u8 = 9;
    pub const DELETE: u8 = 10;
    pub const MARK_AS_READ: u8 = 11;
}

/// Forward flavor flags.
pub const FWD_PRESERVE_SENDER: u32 = 1;
pub const FWD_DO_NOT_MUNGE: u32 = 2;
pub const FWD_AS_ATTACHMENT: u32 = 4;
/// Reply flavor flags.
pub const REPLY_DO_NOT_SEND_TO_ORIGINATOR: u32 = 1;
pub const REPLY_STOCK_TEMPLATE: u32 = 2;

/// One recipient of a forward or delegate action: its address properties.
pub type RuleRecipient = Vec<(PropTag, PropValue)>;

#[derive(Debug, Clone, PartialEq)]
pub enum ActionData {
    /// Move and copy: whether the folder is in this store, the store entry id and the folder id (a 21-byte ServerEID here).
    Folder { in_store: bool, store_eid: Vec<u8>, folder: Vec<u8> },
    Reply { folder: StoreId, message: StoreId, guid: Uuid },
    Defer(Vec<u8>),
    Bounce(u32),
    Recipients(Vec<RuleRecipient>),
    Tag(PropTag, PropValue),
    None,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RuleAction {
    pub kind: u8,
    pub flavor: u32,
    pub flags: u32,
    pub data: ActionData,
}

impl RuleAction {
    /// The folder row an in-store move or copy names.
    pub fn folder_row(&self) -> Option<i64> {
        match &self.data {
            ActionData::Folder { in_store: true, folder, .. } => {
                let sid = crate::props::ServerId::decode(folder).ok()?;
                crate::ids::folder_from_fid(sid.fid)
            }
            _ => None,
        }
    }

    /// An in-store move or copy to the folder `row`.
    pub fn to_folder(kind: u8, row: i64) -> Self {
        let sid = crate::props::ServerId { fid: crate::ids::fid_for_folder_row(row), mid: StoreId::new(1, 0), instance: 0 };
        Self { kind, flavor: 0, flags: 0, data: ActionData::Folder { in_store: true, store_eid: vec![0], folder: sid.encode() } }
    }
}

/// Parses `RuleActions` (u16 count, then per block a u16 length and the block).
pub fn parse_actions(bytes: &[u8]) -> WireResult<Vec<RuleAction>> {
    parse_actions_reader(&mut Reader::new(bytes))
}

fn parse_actions_reader(r: &mut Reader<'_>) -> WireResult<Vec<RuleAction>> {
    let n = r.u16()? as usize;
    if n > MAX_ACTIONS {
        return Err(WireError::Invalid("too many rule actions"));
    }
    r.check_count(n, 11)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let len = r.u16()? as usize;
        let mut b = r.sub(len)?;
        let kind = b.u8()?;
        let flavor = b.u32()?;
        let flags = b.u32()?;
        let data = match kind {
            op::MOVE | op::COPY => {
                let in_store = b.u8()? != 0;
                let sl = b.u16()? as usize;
                let store_eid = b.bytes(sl)?.to_vec();
                let fl = b.u16()? as usize;
                let folder = b.bytes(fl)?.to_vec();
                ActionData::Folder { in_store, store_eid, folder }
            }
            op::REPLY | op::OOF_REPLY => ActionData::Reply { folder: StoreId::read(&mut b)?, message: StoreId::read(&mut b)?, guid: b.guid()? },
            op::DEFER => ActionData::Defer(b.rest().to_vec()),
            op::BOUNCE => ActionData::Bounce(b.u32()?),
            op::FORWARD | op::DELEGATE => {
                let rc = b.u16()? as usize;
                if rc > MAX_RECIPIENTS {
                    return Err(WireError::Invalid("too many rule recipients"));
                }
                b.check_count(rc, 3)?;
                let mut list = Vec::with_capacity(rc);
                for _ in 0..rc {
                    let _reserved = b.u8()?;
                    let pc = b.u16()? as usize;
                    b.check_count(pc, 4)?;
                    let mut row = Vec::with_capacity(pc);
                    for _ in 0..pc {
                        row.push(PropValue::read_tagged(&mut b, Style::Rop)?);
                    }
                    list.push(row);
                }
                ActionData::Recipients(list)
            }
            op::TAG => {
                let (t, v) = PropValue::read_tagged(&mut b, Style::Rop)?;
                ActionData::Tag(t, v)
            }
            op::DELETE | op::MARK_AS_READ => ActionData::None,
            _ => return Err(WireError::Invalid("invalid rule action type")),
        };
        out.push(RuleAction { kind, flavor, flags, data });
    }
    Ok(out)
}

/// Writes one action block.
pub fn write_action(w: &mut Writer, a: &RuleAction) {
    let mut b = Writer::new();
    b.u8(a.kind).u32(a.flavor).u32(a.flags);
    match &a.data {
        ActionData::Folder { in_store, store_eid, folder } => {
            b.u8(u8::from(*in_store)).u16(store_eid.len() as u16).bytes(store_eid).u16(folder.len() as u16).bytes(folder);
        }
        ActionData::Reply { folder, message, guid } => {
            folder.write(&mut b);
            message.write(&mut b);
            b.guid(guid);
        }
        ActionData::Defer(d) => {
            b.bytes(d);
        }
        ActionData::Bounce(c) => {
            b.u32(*c);
        }
        ActionData::Recipients(list) => {
            b.u16(list.len() as u16);
            for row in list {
                b.u8(0).u16(row.len() as u16);
                for (t, v) in row {
                    b.u32(t.0);
                    v.write(&mut b, Style::Rop);
                }
            }
        }
        ActionData::Tag(t, v) => {
            b.u32(t.0);
            v.write(&mut b, Style::Rop);
        }
        ActionData::None => {}
    }
    let body = b.into_vec();
    w.u16(body.len() as u16).bytes(&body);
}

/// Encodes a whole `RuleActions` value.
pub fn encode_actions(list: &[RuleAction]) -> Vec<u8> {
    let mut w = Writer::new();
    w.u16(list.len() as u16);
    for a in list {
        write_action(&mut w, a);
    }
    w.into_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_action_round_trip() {
        let a = RuleAction::to_folder(op::MOVE, 7);
        let bytes = encode_actions(std::slice::from_ref(&a));
        let back = parse_actions(&bytes).unwrap();
        assert_eq!(back, vec![a]);
        assert_eq!(back[0].folder_row(), Some(7));
    }

    #[test]
    fn tag_forward_delete_round_trip() {
        let list = vec![
            RuleAction { kind: op::TAG, flavor: 0, flags: 0, data: ActionData::Tag(PropTag::new(0x0017, pt::LONG), PropValue::I32(2)) },
            RuleAction {
                kind: op::FORWARD,
                flavor: FWD_PRESERVE_SENDER,
                flags: 0,
                data: ActionData::Recipients(vec![vec![(PropTag::new(0x39FE, pt::UNICODE), PropValue::Unicode("a@b.c".into()))]]),
            },
            RuleAction { kind: op::DELETE, flavor: 0, flags: 0, data: ActionData::None },
        ];
        assert_eq!(parse_actions(&encode_actions(&list)).unwrap(), list);
    }

    #[test]
    fn hostile_actions_are_rejected() {
        assert!(parse_actions(&[0xFF, 0xFF]).is_err());
        assert!(parse_actions(&[1, 0, 0xFF, 0xFF, 1]).is_err());
        let mut w = Writer::new();
        w.u16(1).u16(9).u8(99).u32(0).u32(0);
        assert!(parse_actions(&w.into_vec()).is_err());
    }

    #[test]
    fn row_keeps_wire_forms() {
        let mut w = Writer::new();
        w.u32(PropTag::new(RULE_NAME, pt::UNICODE).0).bytes(&[b'r', 0, 0, 0]);
        w.u32(PropTag::new(RULE_CONDITION, pt::SRESTRICTION).0).u8(8).u32(PropTag::new(0x0037, pt::UNICODE).0);
        w.u32(PropTag::new(RULE_ACTIONS, pt::ACTIONS).0).bytes(&encode_actions(&[RuleAction { kind: op::DELETE, flavor: 0, flags: 0, data: ActionData::None }]));
        let bytes = w.into_vec();
        let mut r = Reader::new(&bytes);
        let p = read_rule_props(&mut r, 3).unwrap();
        assert_eq!(p.name.as_deref(), Some("r"));
        assert_eq!(p.condition.as_deref().map(<[u8]>::len), Some(5));
        assert!(p.actions.is_some());
        assert!(r.is_empty());
    }
}
