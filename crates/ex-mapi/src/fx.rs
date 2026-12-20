//! FastTransfer streams (MS-OXCFXICS 2.2.4): the lexical layer.
//!
//! * [`FxWriter`] serializes markers and property values into *atoms*. A stream may only be cut between
//!   atoms or inside the payload of a variable-size value, so every atom remembers how many leading bytes
//!   must stay together ([`Atom::fixed`]).
//! * [`AtomQueue`] hands out the stream in buffers of a given size, honouring those cut rules.
//! * [`FxParser`] is the incremental tokenizer for uploads: it consumes whole elements from the bytes it
//!   has and waits for more when an element is incomplete.

use crate::props::{PropTag, PropValue, pt};
use crate::wire::{Reader, WireError, WireResult, Writer};
use ex_store::NamedPropKey;
use std::collections::VecDeque;
use uuid::Uuid;

/// Markers (2.2.4.1.4). Their numeric value is a PtypInteger32 tag.
pub mod mk {
    pub const START_TOP_FLD: u32 = 0x4009_0003;
    pub const START_SUB_FLD: u32 = 0x400A_0003;
    pub const END_FOLDER: u32 = 0x400B_0003;
    pub const START_MESSAGE: u32 = 0x400C_0003;
    pub const END_MESSAGE: u32 = 0x400D_0003;
    pub const START_FAI_MSG: u32 = 0x4010_0003;
    pub const START_EMBED: u32 = 0x4001_0003;
    pub const END_EMBED: u32 = 0x4002_0003;
    pub const START_RECIP: u32 = 0x4003_0003;
    pub const END_TO_RECIP: u32 = 0x4004_0003;
    pub const NEW_ATTACH: u32 = 0x4000_0003;
    pub const END_ATTACH: u32 = 0x400E_0003;
    pub const INCR_SYNC_CHG: u32 = 0x4012_0003;
    pub const INCR_SYNC_CHG_PARTIAL: u32 = 0x407D_0003;
    pub const INCR_SYNC_DEL: u32 = 0x4013_0003;
    pub const INCR_SYNC_END: u32 = 0x4014_0003;
    pub const INCR_SYNC_READ: u32 = 0x402F_0003;
    pub const INCR_SYNC_STATE_BEGIN: u32 = 0x403A_0003;
    pub const INCR_SYNC_STATE_END: u32 = 0x403B_0003;
    pub const INCR_SYNC_PROGRESS_MODE: u32 = 0x4074_000B;
    pub const INCR_SYNC_PROGRESS_PER_MSG: u32 = 0x4075_000B;
    pub const INCR_SYNC_MESSAGE: u32 = 0x4015_0003;
    pub const INCR_SYNC_GROUP_INFO: u32 = 0x407B_0102;
    pub const FX_ERROR_INFO: u32 = 0x4018_0003;
    // Meta-properties (2.2.4.1.5).
    pub const FX_DEL_PROP: u32 = 0x4016_0003;
    pub const EC_WARNING: u32 = 0x400F_0003;
    pub const NEW_FX_FOLDER: u32 = 0x4011_0003;
    pub const INCR_SYNC_GROUP_ID: u32 = 0x407C_0003;
    pub const INCR_SYNC_MESSAGE_PARTIAL: u32 = 0x407A_0003;
    pub const DN_PREFIX: u32 = 0x4008_001E;

    /// Every marker the tokenizer recognises as such.
    pub const ALL: &[u32] = &[
        START_TOP_FLD, START_SUB_FLD, END_FOLDER, START_MESSAGE, END_MESSAGE, START_FAI_MSG, START_EMBED, END_EMBED, START_RECIP, END_TO_RECIP, NEW_ATTACH, END_ATTACH, INCR_SYNC_CHG,
        INCR_SYNC_CHG_PARTIAL, INCR_SYNC_DEL, INCR_SYNC_END, INCR_SYNC_READ, INCR_SYNC_STATE_BEGIN, INCR_SYNC_STATE_END, INCR_SYNC_PROGRESS_MODE, INCR_SYNC_PROGRESS_PER_MSG, INCR_SYNC_MESSAGE,
        INCR_SYNC_GROUP_INFO, FX_ERROR_INFO,
    ];
}

/// One indivisible unit of a stream, plus a payload that may be cut anywhere.
#[derive(Debug, Clone)]
pub struct Atom {
    pub data: Vec<u8>,
    /// The first `fixed` bytes are never separated from each other.
    pub fixed: usize,
}

/// Builds the atoms of a stream.
pub struct FxWriter {
    pub atoms: Vec<Atom>,
    /// Strings are sent as PtypString (true) or as code-page strings.
    pub unicode: bool,
    pub cpid: u32,
    /// Use `0x8000 | cpid` property types for 8-bit strings (SendOptions UseCpid).
    pub use_cpid: bool,
    /// When set, markers and properties are recorded here instead of being encoded (the `.msg` export reads a message's
    /// content through the same code that writes a transfer, so both offer the same properties).
    pub capture: Option<Vec<Captured>>,
}

/// A marker or a property as the writer was given it.
#[derive(Debug, Clone)]
pub enum Captured {
    Marker(u32),
    Prop(PropTag, PropValue, Option<NamedPropKey>),
}

/// Names of the named properties the writer has to spell out.
pub trait NameLookup {
    fn name_of(&self, id: u16) -> Option<NamedPropKey>;
}

impl NameLookup for crate::named::NamedMap {
    fn name_of(&self, id: u16) -> Option<NamedPropKey> {
        self.key_of(id)
    }
}

impl FxWriter {
    pub fn new(unicode: bool, cpid: u32, use_cpid: bool) -> Self {
        Self { atoms: Vec::new(), unicode, cpid, use_cpid, capture: None }
    }

    pub fn is_empty(&self) -> bool {
        self.atoms.is_empty()
    }

    pub fn take(&mut self) -> Vec<Atom> {
        std::mem::take(&mut self.atoms)
    }

    pub fn marker(&mut self, tag: u32) {
        if let Some(c) = self.capture.as_mut() {
            c.push(Captured::Marker(tag));
            return;
        }
        self.atoms.push(Atom { data: tag.to_le_bytes().to_vec(), fixed: 4 });
    }

    fn push_fixed(&mut self, data: Vec<u8>) {
        let n = data.len();
        self.atoms.push(Atom { data, fixed: n });
    }

    fn push_var(&mut self, mut head: Vec<u8>, payload: &[u8]) {
        let fixed = head.len();
        head.extend_from_slice(payload);
        self.atoms.push(Atom { data: head, fixed });
    }

    /// A meta-property with an Integer32 value (for example `FXDelProp`).
    pub fn meta_u32(&mut self, tag: u32, v: u32) {
        let mut d = tag.to_le_bytes().to_vec();
        d.extend_from_slice(&v.to_le_bytes());
        self.push_fixed(d);
    }

    /// A variable-length value under an arbitrary property definition (state properties, progress info).
    pub fn raw_var(&mut self, tag: u32, payload: &[u8]) {
        let mut head = tag.to_le_bytes().to_vec();
        head.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        self.push_var(head, payload);
    }

    /// A fixed-size value under an arbitrary property definition.
    pub fn raw_fixed(&mut self, tag: u32, value: &[u8]) {
        let mut d = tag.to_le_bytes().to_vec();
        d.extend_from_slice(value);
        self.push_fixed(d);
    }

    /// Writes one property: definition (spelling out the name of a named property), then its value.
    pub fn prop(&mut self, tag: PropTag, v: &PropValue, names: &dyn NameLookup) {
        if self.capture.is_some() {
            let name = if tag.id() >= 0x8000 { names.name_of(tag.id()) } else { None };
            // An id nobody can name is not recorded either.
            if tag.id() < 0x8000 || name.is_some() {
                self.capture.get_or_insert_with(Vec::new).push(Captured::Prop(tag, v.clone(), name));
            }
            return;
        }
        let mut t = tag;
        // String8 values travel as code-page strings when asked to; Unicode ones are demoted to String8 when
        // the client does not take Unicode.
        let v = match v {
            PropValue::Unicode(s) if !self.unicode => PropValue::Str8(crate::props::encode_string8(s, self.cpid)),
            PropValue::MvUnicode(l) if !self.unicode => PropValue::MvStr8(l.iter().map(|s| crate::props::encode_string8(s, self.cpid)).collect()),
            other => other.clone(),
        };
        let ptype = v.ptype();
        let wire_type = if self.use_cpid && (ptype == pt::STRING8 || ptype == pt::MV | pt::STRING8) && ptype & pt::MV == 0 { 0x8000 | self.cpid as u16 } else { ptype };
        t = PropTag::new(t.id(), wire_type);
        let mut head = t.0.to_le_bytes().to_vec();
        if t.id() >= 0x8000 {
            match names.name_of(t.id()) {
                Some(NamedPropKey::Lid { guid, lid }) => {
                    head.extend_from_slice(&guid.to_bytes_le());
                    head.push(0);
                    head.extend_from_slice(&lid.to_le_bytes());
                }
                Some(NamedPropKey::Name { guid, name }) => {
                    head.extend_from_slice(&guid.to_bytes_le());
                    head.push(1);
                    for u in name.encode_utf16().chain(std::iter::once(0)) {
                        head.extend_from_slice(&u.to_le_bytes());
                    }
                }
                // An id nobody can name must not be sent.
                None => return,
            }
        }
        self.value(head, &v);
    }

    fn value(&mut self, mut head: Vec<u8>, v: &PropValue) {
        let fx = |w: &mut Writer, v: &PropValue| {
            match v {
                PropValue::Bool(b) => {
                    w.u16(u16::from(*b));
                }
                other => other.write(w, crate::props::Style::Rop),
            };
        };
        match v {
            PropValue::Null => self.push_fixed(head),
            PropValue::I16(_)
            | PropValue::I32(_)
            | PropValue::F32(_)
            | PropValue::F64(_)
            | PropValue::Currency(_)
            | PropValue::AppTime(_)
            | PropValue::Error(_)
            | PropValue::Bool(_)
            | PropValue::I64(_)
            | PropValue::SysTime(_)
            | PropValue::Guid(_) => {
                let mut w = Writer::new();
                fx(&mut w, v);
                head.extend_from_slice(w.as_slice());
                self.push_fixed(head);
            }
            PropValue::Unicode(s) => {
                let mut p = Vec::with_capacity(s.len() * 2 + 2);
                for u in s.encode_utf16().chain(std::iter::once(0)) {
                    p.extend_from_slice(&u.to_le_bytes());
                }
                head.extend_from_slice(&(p.len() as u32).to_le_bytes());
                self.push_var(head, &p);
            }
            PropValue::Str8(b) => {
                head.extend_from_slice(&(b.len() as u32 + 1).to_le_bytes());
                let mut p = b.clone();
                p.push(0);
                self.push_var(head, &p);
            }
            PropValue::Binary(b) | PropValue::ServerId(b) | PropValue::Restriction(b) | PropValue::Actions(b) => {
                head.extend_from_slice(&(b.len() as u32).to_le_bytes());
                self.push_var(head, b);
            }
            PropValue::MvI16(_) | PropValue::MvI32(_) | PropValue::MvF32(_) | PropValue::MvF64(_) | PropValue::MvCurrency(_) | PropValue::MvAppTime(_) | PropValue::MvI64(_) | PropValue::MvSysTime(_) | PropValue::MvGuid(_) => {
                // MV values of fixed-size elements: count, then the elements (the ROP encoding without the
                // per-element presence bytes, which only the NSPI style adds).
                let mut w = Writer::new();
                v.write(&mut w, crate::props::Style::Rop);
                head.extend_from_slice(w.as_slice());
                self.push_fixed(head);
            }
            PropValue::MvStr8(l) => {
                head.extend_from_slice(&(l.len() as u32).to_le_bytes());
                self.push_fixed(head);
                for b in l {
                    let mut p = (b.len() as u32 + 1).to_le_bytes().to_vec();
                    let fixed = p.len();
                    p.extend_from_slice(b);
                    p.push(0);
                    self.atoms.push(Atom { data: p, fixed });
                }
            }
            PropValue::MvUnicode(l) => {
                head.extend_from_slice(&(l.len() as u32).to_le_bytes());
                self.push_fixed(head);
                for s in l {
                    let mut body = Vec::with_capacity(s.len() * 2 + 2);
                    for u in s.encode_utf16().chain(std::iter::once(0)) {
                        body.extend_from_slice(&u.to_le_bytes());
                    }
                    let mut p = (body.len() as u32).to_le_bytes().to_vec();
                    let fixed = p.len();
                    p.extend_from_slice(&body);
                    self.atoms.push(Atom { data: p, fixed });
                }
            }
            PropValue::MvBinary(l) => {
                head.extend_from_slice(&(l.len() as u32).to_le_bytes());
                self.push_fixed(head);
                for b in l {
                    let mut p = (b.len() as u32).to_le_bytes().to_vec();
                    let fixed = p.len();
                    p.extend_from_slice(b);
                    self.atoms.push(Atom { data: p, fixed });
                }
            }
        }
    }
}

/// The unread part of a stream, handed out in buffers.
#[derive(Debug, Default)]
pub struct AtomQueue {
    atoms: VecDeque<Atom>,
    /// Bytes of the front atom already sent (only ever inside its payload).
    off: usize,
    /// Bytes of all queued atoms (whole, `off` not subtracted).
    queued: usize,
}

impl AtomQueue {
    pub fn push_all(&mut self, atoms: Vec<Atom>) {
        self.queued += atoms.iter().map(|a| a.data.len()).sum::<usize>();
        self.atoms.extend(atoms);
    }

    pub fn is_empty(&self) -> bool {
        self.atoms.is_empty()
    }

    pub fn pending_bytes(&self) -> usize {
        self.queued - self.off
    }

    /// Takes up to `max` bytes. Cuts fall between atoms or inside a payload. If not even the first atom's
    /// indivisible part fits, nothing is returned (the caller may retry with a larger buffer).
    pub fn take(&mut self, max: usize) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(front) = self.atoms.front() {
            let room = max - out.len();
            let rest = front.data.len() - self.off;
            if rest <= room {
                out.extend_from_slice(&front.data[self.off..]);
                self.queued -= front.data.len();
                self.atoms.pop_front();
                self.off = 0;
                continue;
            }
            // The atom does not fit as a whole: cut inside the payload, provided its head goes out with it.
            if self.off == 0 && room < front.fixed {
                break;
            }
            out.extend_from_slice(&front.data[self.off..self.off + room]);
            self.off += room;
            break;
        }
        out
    }

    /// Size of the indivisible head of the next atom (what a buffer must be able to hold at least).
    pub fn next_head(&self) -> usize {
        self.atoms.front().map_or(0, |a| a.fixed.saturating_sub(self.off))
    }
}

// ---- parsing --------------------------------------------------------------------------------------------------

/// A value of the stream with the identity of its property.
#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Marker(u32),
    Prop { tag: PropTag, name: Option<NamedPropKey>, value: PropValue },
}

/// Incremental tokenizer.
#[derive(Debug, Default)]
pub struct FxParser {
    buf: Vec<u8>,
    pos: usize,
}

impl FxParser {
    pub fn push(&mut self, data: &[u8]) {
        if self.pos > 0 && self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        }
        self.buf.extend_from_slice(data);
    }

    pub fn pending(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// The next complete element, `Ok(None)` when more bytes are needed, an error when the stream is invalid.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> WireResult<Option<Tok>> {
        if self.pos == self.buf.len() {
            return Ok(None);
        }
        let mut r = Reader::new(&self.buf[self.pos..]);
        match read_element(&mut r) {
            Ok(t) => {
                self.pos += r.pos();
                if self.pos > (1 << 20) && self.pos * 2 > self.buf.len() {
                    self.buf.drain(..self.pos);
                    self.pos = 0;
                }
                Ok(Some(t))
            }
            Err(WireError::Eof { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

fn read_element(r: &mut Reader<'_>) -> WireResult<Tok> {
    let raw = r.u32()?;
    if mk::ALL.contains(&raw) {
        return Ok(Tok::Marker(raw));
    }
    let tag = PropTag(raw);
    let mut ptype = tag.ptype();
    let mut name = None;
    if tag.id() >= 0x8000 && tag.id() != 0xFFFF {
        let guid = r.guid()?;
        match r.u8()? {
            0 => name = Some(NamedPropKey::Lid { guid, lid: r.u32()? }),
            1 => {
                let mut units = Vec::new();
                loop {
                    let u = r.u16()?;
                    if u == 0 {
                        break;
                    }
                    units.push(u);
                }
                name = Some(NamedPropKey::Name { guid, name: String::from_utf16_lossy(&units) })
            }
            _ => return Err(WireError::Invalid("named property kind")),
        }
    }
    // Code-page strings are 8-bit strings in a given code page.
    let cp_string = ptype & 0x8000 != 0;
    if cp_string {
        ptype = pt::STRING8;
    }
    let mv = ptype & pt::MV != 0;
    let base = ptype & !pt::MV;
    let value = if mv {
        let n = r.u32()? as usize;
        r.check_count(n, 1)?;
        match base {
            pt::I2 => PropValue::MvI16((0..n).map(|_| r.i16()).collect::<WireResult<_>>()?),
            pt::LONG => PropValue::MvI32((0..n).map(|_| r.i32()).collect::<WireResult<_>>()?),
            pt::R4 => PropValue::MvF32((0..n).map(|_| r.f32()).collect::<WireResult<_>>()?),
            pt::DOUBLE => PropValue::MvF64((0..n).map(|_| r.f64()).collect::<WireResult<_>>()?),
            pt::APPTIME => PropValue::MvAppTime((0..n).map(|_| r.f64()).collect::<WireResult<_>>()?),
            pt::CURRENCY => PropValue::MvCurrency((0..n).map(|_| r.i64()).collect::<WireResult<_>>()?),
            pt::I8 => PropValue::MvI64((0..n).map(|_| r.i64()).collect::<WireResult<_>>()?),
            pt::SYSTIME => PropValue::MvSysTime((0..n).map(|_| r.u64()).collect::<WireResult<_>>()?),
            pt::CLSID => PropValue::MvGuid((0..n).map(|_| r.guid()).collect::<WireResult<_>>()?),
            pt::STRING8 => PropValue::MvStr8((0..n).map(|_| var_bytes(r).map(strip_nul)).collect::<WireResult<_>>()?),
            pt::UNICODE => PropValue::MvUnicode((0..n).map(|_| var_bytes(r).map(|b| utf16_text(&b))).collect::<WireResult<_>>()?),
            pt::BINARY => PropValue::MvBinary((0..n).map(|_| var_bytes(r)).collect::<WireResult<_>>()?),
            _ => return Err(WireError::Unsupported("multi-value type in FastTransfer stream")),
        }
    } else {
        match base {
            pt::NULL => PropValue::Null,
            pt::I2 => PropValue::I16(r.i16()?),
            pt::LONG => PropValue::I32(r.i32()?),
            pt::R4 => PropValue::F32(r.f32()?),
            pt::DOUBLE => PropValue::F64(r.f64()?),
            pt::APPTIME => PropValue::AppTime(r.f64()?),
            pt::CURRENCY => PropValue::Currency(r.i64()?),
            pt::ERROR => PropValue::Error(r.u32()?),
            pt::BOOLEAN => PropValue::Bool(r.u16()? != 0),
            pt::I8 => PropValue::I64(r.i64()?),
            pt::SYSTIME => PropValue::SysTime(r.u64()?),
            pt::CLSID => PropValue::Guid(r.guid()?),
            pt::STRING8 => PropValue::Str8(strip_nul(var_bytes(r)?)),
            pt::UNICODE => PropValue::Unicode(utf16_text(&var_bytes(r)?)),
            pt::BINARY | pt::OBJECT | pt::SVREID => {
                let b = var_bytes(r)?;
                if base == pt::SVREID { PropValue::ServerId(b) } else { PropValue::Binary(b) }
            }
            _ => return Err(WireError::Unsupported("property type in FastTransfer stream")),
        }
    };
    // IdsetGiven is announced as Integer32 but carries a binary value (3.2.5.2.1).
    let (tag, value) = if raw == 0x4017_0003 {
        // Re-read as binary: the Int32 we just took is the length.
        let PropValue::I32(n) = value else { return Err(WireError::Invalid("IdsetGiven")) };
        (PropTag(0x4017_0102), PropValue::Binary(r.bytes(n.max(0) as usize)?.to_vec()))
    } else {
        (PropTag::new(tag.id(), ptype), value)
    };
    Ok(Tok::Prop { tag, name, value })
}

fn var_bytes(r: &mut Reader<'_>) -> WireResult<Vec<u8>> {
    let n = r.u32()? as usize;
    Ok(r.bytes(n)?.to_vec())
}

fn strip_nul(mut b: Vec<u8>) -> Vec<u8> {
    if b.last() == Some(&0) {
        b.pop();
    }
    b
}

fn utf16_text(b: &[u8]) -> String {
    let mut units: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    if units.last() == Some(&0) {
        units.pop();
    }
    String::from_utf16_lossy(&units)
}

/// A GUID spelled the way named property definitions carry it (for tests).
pub fn guid_bytes(g: &Uuid) -> [u8; 16] {
    g.to_bytes_le()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoNames;
    impl NameLookup for NoNames {
        fn name_of(&self, _: u16) -> Option<NamedPropKey> {
            None
        }
    }

    struct OneName(NamedPropKey);
    impl NameLookup for OneName {
        fn name_of(&self, id: u16) -> Option<NamedPropKey> {
            (id == 0x8123).then(|| self.0.clone())
        }
    }

    fn flatten(w: &mut FxWriter) -> Vec<u8> {
        w.atoms.iter().flat_map(|a| a.data.clone()).collect()
    }

    #[test]
    fn spec_example_encodings() {
        let mut w = FxWriter::new(true, 1252, false);
        w.marker(mk::INCR_SYNC_CHG);
        assert_eq!(flatten(&mut w), [0x03, 0x00, 0x12, 0x40]);
        let mut w = FxWriter::new(true, 1252, false);
        // Bool is two bytes, binary has a u32 length, times are raw FILETIME.
        w.prop(PropTag(0x67AA_000B), &PropValue::Bool(false), &NoNames);
        assert_eq!(flatten(&mut w), [0x0B, 0x00, 0xAA, 0x67, 0x00, 0x00]);
        let mut w = FxWriter::new(true, 1252, false);
        w.prop(PropTag(0x65E0_0102), &PropValue::Binary(vec![1, 2, 3]), &NoNames);
        assert_eq!(flatten(&mut w), [0x02, 0x01, 0xE0, 0x65, 3, 0, 0, 0, 1, 2, 3]);
        let mut w = FxWriter::new(true, 1252, false);
        w.prop(PropTag(0x674A_0014), &PropValue::I64(0x2100_7800_0000_0001), &NoNames);
        assert_eq!(flatten(&mut w), [0x14, 0x00, 0x4A, 0x67, 1, 0, 0, 0, 0, 0x78, 0, 0x21]);
        let mut w = FxWriter::new(true, 1252, false);
        w.prop(PropTag(0x3001_001F), &PropValue::Unicode("Hi".into()), &NoNames);
        assert_eq!(flatten(&mut w), [0x1F, 0x00, 0x01, 0x30, 6, 0, 0, 0, b'H', 0, b'i', 0, 0, 0]);
    }

    #[test]
    fn strings_follow_the_client_choice() {
        let mut w = FxWriter::new(false, 1252, false);
        w.prop(PropTag(0x3001_001F), &PropValue::Unicode("é".into()), &NoNames);
        assert_eq!(flatten(&mut w), [0x1E, 0x00, 0x01, 0x30, 2, 0, 0, 0, 0xE9, 0]);
        let mut w = FxWriter::new(false, 1252, true);
        w.prop(PropTag(0x3001_001F), &PropValue::Unicode("a".into()), &NoNames);
        assert_eq!(&flatten(&mut w)[..4], &[0xE4, 0x84, 0x01, 0x30]);
    }

    #[test]
    fn named_properties_are_spelled_out() {
        let g = Uuid::parse_str("00062008-0000-0000-c000-000000000046").unwrap();
        let mut w = FxWriter::new(true, 1252, false);
        w.prop(PropTag(0x8123_0003), &PropValue::I32(7), &OneName(NamedPropKey::Lid { guid: g, lid: 0x8514 }));
        let b = flatten(&mut w);
        assert_eq!(&b[..4], &[0x03, 0x00, 0x23, 0x81]);
        assert_eq!(&b[4..20], &g.to_bytes_le());
        assert_eq!(b[20], 0);
        assert_eq!(&b[21..25], &0x8514u32.to_le_bytes());
        assert_eq!(&b[25..], &7i32.to_le_bytes());
        let mut w = FxWriter::new(true, 1252, false);
        w.prop(PropTag(0x8123_0003), &PropValue::I32(7), &OneName(NamedPropKey::Name { guid: g, name: "ab".into() }));
        let b = flatten(&mut w);
        assert_eq!(b[20], 1);
        assert_eq!(&b[21..27], &[b'a', 0, b'b', 0, 0, 0]);
        // An unnamed named-range id is dropped rather than sent.
        let mut w = FxWriter::new(true, 1252, false);
        w.prop(PropTag(0x8124_0003), &PropValue::I32(7), &NoNames);
        assert!(w.is_empty());
    }

    #[test]
    fn parser_roundtrips_what_the_writer_writes() {
        let g = Uuid::parse_str("00062008-0000-0000-c000-000000000046").unwrap();
        let named = OneName(NamedPropKey::Name { guid: g, name: "Keywords".into() });
        let mut w = FxWriter::new(true, 1252, false);
        w.marker(mk::START_MESSAGE);
        w.prop(PropTag(0x0037_001F), &PropValue::Unicode("Subject é".into()), &NoNames);
        w.prop(PropTag(0x0E07_0003), &PropValue::I32(1), &NoNames);
        w.prop(PropTag(0x0E69_000B), &PropValue::Bool(true), &NoNames);
        w.prop(PropTag(0x3008_0040), &PropValue::SysTime(123456789), &NoNames);
        w.prop(PropTag(0x8123_101F), &PropValue::MvUnicode(vec!["a".into(), "bb".into()]), &named);
        w.prop(PropTag(0x6001_1102), &PropValue::MvBinary(vec![vec![1], vec![2, 3]]), &NoNames);
        w.prop(PropTag(0x6002_1003), &PropValue::MvI32(vec![5, 6]), &NoNames);
        w.prop(PropTag(0x3701_0102), &PropValue::Binary(vec![9; 100]), &NoNames);
        w.raw_var(0x4017_0003, &[1, 2, 3]);
        w.marker(mk::END_MESSAGE);
        let bytes = flatten(&mut w);
        // Feed it in awkward pieces.
        for piece in [1usize, 3, 7, 64, bytes.len()] {
            let mut p = FxParser::default();
            let mut toks = Vec::new();
            for c in bytes.chunks(piece) {
                p.push(c);
                while let Some(t) = p.next().unwrap() {
                    toks.push(t);
                }
            }
            assert_eq!(p.pending(), 0, "piece {piece}");
            assert_eq!(toks.len(), 11);
            assert_eq!(toks[0], Tok::Marker(mk::START_MESSAGE));
            assert_eq!(toks[1], Tok::Prop { tag: PropTag(0x0037_001F), name: None, value: PropValue::Unicode("Subject é".into()) });
            assert_eq!(toks[3], Tok::Prop { tag: PropTag(0x0E69_000B), name: None, value: PropValue::Bool(true) });
            assert_eq!(toks[5], Tok::Prop { tag: PropTag(0x8123_101F), name: Some(NamedPropKey::Name { guid: g, name: "Keywords".into() }), value: PropValue::MvUnicode(vec!["a".into(), "bb".into()]) });
            assert_eq!(toks[9], Tok::Prop { tag: PropTag(0x4017_0102), name: None, value: PropValue::Binary(vec![1, 2, 3]) });
            assert_eq!(toks[10], Tok::Marker(mk::END_MESSAGE));
        }
        let mut bad = FxParser::default();
        bad.push(&[0x99, 0x00, 0x01, 0x30, 0, 0, 0, 0]);
        assert!(bad.next().is_err());
    }

    #[test]
    fn queue_cuts_between_atoms_or_inside_payloads_only() {
        let mut w = FxWriter::new(true, 1252, false);
        w.marker(mk::INCR_SYNC_CHG);
        w.prop(PropTag(0x3701_0102), &PropValue::Binary((0..50u8).collect()), &NoNames);
        w.prop(PropTag(0x0E07_0003), &PropValue::I32(1), &NoNames);
        let whole = flatten(&mut w);
        for size in [8usize, 9, 10, 11, 13, 20, 1000] {
            let mut q = AtomQueue::default();
            q.push_all(w.atoms.clone());
            let mut got = Vec::new();
            let mut guard = 0;
            while !q.is_empty() {
                let chunk = q.take(size);
                assert!(chunk.len() <= size);
                assert!(!chunk.is_empty(), "size {size} stalls");
                got.extend(chunk);
                guard += 1;
                assert!(guard < 200);
            }
            assert_eq!(got, whole, "size {size}");
        }
        // A buffer smaller than the head of the next atom yields nothing.
        let mut q = AtomQueue::default();
        q.push_all(w.atoms.clone());
        assert!(q.take(3).is_empty());
        assert_eq!(q.next_head(), 4);
    }
}
