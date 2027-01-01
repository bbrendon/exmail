//! MS-OXCDATA property tags, property values and property rows.
//!
//! Two wire styles exist (see MS-OXCDATA 2.11.1 and MS-OXCMAPIHTTP 2.2.1):
//! * [`Style::Rop`]: ROP buffers. Binary byte counts are 16 bits, multi-value counts are 32 bits.
//! * [`Style::Nspi`]: MAPI/HTTP address-book bodies. Binary byte counts and multi-value counts are
//!   32 bits and every string, binary and GUID value (also as multi-value elements) is preceded by a
//!   `HasValue` byte (0xFF present, 0x00 absent).

use crate::wire::{Reader, WireError, WireResult, Writer};
use uuid::Uuid;

/// Property data type values (low 16 bits of a property tag).
pub mod pt {
    pub const UNSPECIFIED: u16 = 0x0000;
    pub const NULL: u16 = 0x0001;
    pub const I2: u16 = 0x0002;
    pub const LONG: u16 = 0x0003;
    pub const R4: u16 = 0x0004;
    pub const DOUBLE: u16 = 0x0005;
    pub const CURRENCY: u16 = 0x0006;
    pub const APPTIME: u16 = 0x0007;
    pub const ERROR: u16 = 0x000A;
    pub const BOOLEAN: u16 = 0x000B;
    pub const OBJECT: u16 = 0x000D;
    pub const I8: u16 = 0x0014;
    pub const STRING8: u16 = 0x001E;
    pub const UNICODE: u16 = 0x001F;
    pub const SYSTIME: u16 = 0x0040;
    pub const CLSID: u16 = 0x0048;
    pub const SVREID: u16 = 0x00FB;
    pub const SRESTRICTION: u16 = 0x00FD;
    pub const ACTIONS: u16 = 0x00FE;
    pub const BINARY: u16 = 0x0102;
    /// Multi-value flag.
    pub const MV: u16 = 0x1000;
    /// Multi-value instance flag (table columns only).
    pub const MVI: u16 = 0x2000;
}

/// A 32-bit property tag: property id in the high 16 bits, property type in the low 16 bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PropTag(pub u32);

impl PropTag {
    pub const fn new(id: u16, ptype: u16) -> Self {
        Self(((id as u32) << 16) | ptype as u32)
    }

    pub const fn id(self) -> u16 {
        (self.0 >> 16) as u16
    }

    pub const fn ptype(self) -> u16 {
        self.0 as u16
    }

    /// The same tag with a different type.
    pub const fn with_type(self, ptype: u16) -> Self {
        Self::new(self.id(), ptype)
    }

    /// Replaces the multi-value-instance flag by the plain multi-value flag.
    pub const fn without_mvi(self) -> Self {
        if self.ptype() & pt::MVI != 0 { Self::new(self.id(), (self.ptype() & !pt::MVI) | pt::MV) } else { self }
    }
}

impl std::fmt::Display for PropTag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:08X}", self.0)
    }
}

/// Well-known property tags used by this crate (MS-OXPROPS).
pub mod tags {
    use super::{PropTag, pt};
    pub const DISPLAY_NAME: PropTag = PropTag::new(0x3001, pt::UNICODE);
    pub const ADDRTYPE: PropTag = PropTag::new(0x3002, pt::UNICODE);
    pub const EMAIL_ADDRESS: PropTag = PropTag::new(0x3003, pt::UNICODE);
    pub const SEARCH_KEY: PropTag = PropTag::new(0x300B, pt::BINARY);
    pub const ENTRYID: PropTag = PropTag::new(0x0FFF, pt::BINARY);
    pub const OBJECT_TYPE: PropTag = PropTag::new(0x0FFE, pt::LONG);
    pub const MAPPING_SIGNATURE: PropTag = PropTag::new(0x0FF8, pt::BINARY);
    pub const ACCOUNT: PropTag = PropTag::new(0x3A00, pt::UNICODE);
    pub const DISPLAY_TYPE: PropTag = PropTag::new(0x3900, pt::LONG);
    pub const DISPLAY_TYPE_EX: PropTag = PropTag::new(0x3905, pt::LONG);
    pub const SMTP_ADDRESS: PropTag = PropTag::new(0x39FE, pt::UNICODE);
    pub const COMMENT: PropTag = PropTag::new(0x3004, pt::UNICODE);
    pub const SURNAME: PropTag = PropTag::new(0x3A11, pt::UNICODE);
    pub const GIVEN_NAME: PropTag = PropTag::new(0x3A06, pt::UNICODE);
    pub const INSTANCE_KEY: PropTag = PropTag::new(0x0FF6, pt::BINARY);
    // Store (logon object) properties, MS-OXCSTOR 2.2.2.
    pub const MESSAGE_SIZE: PropTag = PropTag::new(0x0E08, pt::LONG);
    pub const MESSAGE_SIZE_EXTENDED: PropTag = PropTag::new(0x0E08, pt::I8);
    pub const CONTENT_COUNT: PropTag = PropTag::new(0x3602, pt::LONG);
    pub const MAILBOX_OWNER_ENTRYID: PropTag = PropTag::new(0x661B, pt::BINARY);
    pub const MAILBOX_OWNER_NAME: PropTag = PropTag::new(0x661C, pt::UNICODE);
    pub const USER_ENTRYID: PropTag = PropTag::new(0x6619, pt::BINARY);
    pub const STORE_ENTRYID: PropTag = PropTag::new(0x0FFB, pt::BINARY);
    pub const STORE_RECORD_KEY: PropTag = PropTag::new(0x0FFA, pt::BINARY);
    pub const RECORD_KEY: PropTag = PropTag::new(0x0FF9, pt::BINARY);
    pub const STORE_STATE: PropTag = PropTag::new(0x340E, pt::LONG);
    pub const STORE_SUPPORT_MASK: PropTag = PropTag::new(0x340D, pt::LONG);
    pub const LOCALE_ID: PropTag = PropTag::new(0x66A1, pt::LONG);
    pub const SORT_LOCALE_ID: PropTag = PropTag::new(0x6705, pt::LONG);
    pub const CODE_PAGE_ID: PropTag = PropTag::new(0x66C3, pt::LONG);
    pub const MAX_SUBMIT_MESSAGE_SIZE: PropTag = PropTag::new(0x666D, pt::LONG);
    pub const PROHIBIT_SEND_QUOTA: PropTag = PropTag::new(0x666E, pt::LONG);
    pub const EXTENDED_RULE_SIZE_LIMIT: PropTag = PropTag::new(0x0E9B, pt::LONG);
    pub const SERIALIZED_REPLID_GUID_MAP: PropTag = PropTag::new(0x6638, pt::BINARY);
    pub const OOF_STATE: PropTag = PropTag::new(0x661D, pt::BOOLEAN);
    pub const TEST_LINE_SPEED: PropTag = PropTag::new(0x662B, pt::BINARY);
}

/// MS-OXCDATA 2.4 error codes used here.
pub mod ec {
    pub const SUCCESS: u32 = 0;
    pub const GENERAL_FAILURE: u32 = 0x8000_4005;
    pub const OUT_OF_MEMORY: u32 = 0x8007_000E;
    pub const INVALID_PARAMETER: u32 = 0x8007_0057;
    pub const ACCESS_DENIED: u32 = 0x8007_0005;
    pub const NOT_SUPPORTED: u32 = 0x8004_0102;
    pub const INVALID_OBJECT: u32 = 0x8004_0108;
    pub const NOT_FOUND: u32 = 0x8004_010F;
    /// ecSyncObjectDeleted: the object an ICS import names is gone.
    pub const SYNC_OBJECT_DELETED: u32 = 0x8004_0800;
    /// ecSyncConflict: both sides changed the object and the client asked to be told (FailOnConflict).
    pub const SYNC_CONFLICT: u32 = 0x8004_0802;
    /// MAPI_W_PARTIAL_COMPLETION: some of the objects the operation names were not handled.
    pub const PARTIAL_COMPLETION: u32 = 0x0004_0680;
    /// ecSyncIgnore: the server already holds the imported change.
    pub const SYNC_IGNORE: u32 = 0x8004_0801;
    /// ecSyncNoParent: the parent folder an ICS import names is not there.
    pub const SYNC_NO_PARENT: u32 = 0x8004_0803;
    /// ecSyncClientChangeNewer (a warning): the import was done, but the client holds changes the server's copy lacks.
    pub const SYNC_CLIENT_CHANGE_NEWER: u32 = 0x0004_0821;
    pub const VERSION_MISMATCH: u32 = 0x8004_0110;
    pub const LOGON_FAILED: u32 = 0x8004_0111;
    pub const RPC_FAILED: u32 = 0x8004_0115;
    pub const NOT_IMPLEMENTED: u32 = 0x8004_0FFF;
    pub const NOT_ENOUGH_MEMORY: u32 = 0x8007_000E;
    pub const BAD_BUFFER: u32 = 0x8007_0057;
    pub const UNKNOWN_USER: u32 = 0x0000_03EB;
    pub const LOGIN_PERM: u32 = 0x0000_03F2;
    pub const RPC_FORMAT: u32 = 0x0000_04B6;
    pub const WRONG_SERVER: u32 = 0x0000_0478;
    pub const BUFFER_TOO_SMALL: u32 = 0x0000_047D;
    pub const ERRORS_RETURNED: u32 = 0x0004_0380;
}

/// Which of the two wire dialects to use for property values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Rop,
    Nspi,
}

/// A decoded property value of any MS-OXCDATA type.
#[derive(Debug, Clone, PartialEq)]
pub enum PropValue {
    /// PtypNull, or an absent value in [`Style::Nspi`].
    Null,
    I16(i16),
    I32(i32),
    F32(f32),
    F64(f64),
    Currency(i64),
    AppTime(f64),
    /// PtypErrorCode.
    Error(u32),
    Bool(bool),
    I64(i64),
    /// PtypString8: bytes in the session code page, without terminator.
    Str8(Vec<u8>),
    Unicode(String),
    /// PtypTime: 100 ns intervals since 1601-01-01.
    SysTime(u64),
    Guid(Uuid),
    /// PtypServerId (21-byte structure, see [`ServerId`]).
    ServerId(Vec<u8>),
    /// PtypRestriction: already encoded restriction bytes (decoding is not implemented).
    Restriction(Vec<u8>),
    /// PtypRuleAction: already encoded action bytes (decoding is not implemented).
    Actions(Vec<u8>),
    Binary(Vec<u8>),
    MvI16(Vec<i16>),
    MvI32(Vec<i32>),
    MvF32(Vec<f32>),
    MvF64(Vec<f64>),
    MvCurrency(Vec<i64>),
    MvAppTime(Vec<f64>),
    MvI64(Vec<i64>),
    MvStr8(Vec<Vec<u8>>),
    MvUnicode(Vec<String>),
    MvSysTime(Vec<u64>),
    MvGuid(Vec<Uuid>),
    MvBinary(Vec<Vec<u8>>),
}

/// Largest multi-value count accepted from the wire (MS-OXCMAPIHTTP: 100,000).
const MAX_MV: usize = 100_000;

impl PropValue {
    /// The property type this value is written as.
    pub fn ptype(&self) -> u16 {
        match self {
            Self::Null => pt::NULL,
            Self::I16(_) => pt::I2,
            Self::I32(_) => pt::LONG,
            Self::F32(_) => pt::R4,
            Self::F64(_) => pt::DOUBLE,
            Self::Currency(_) => pt::CURRENCY,
            Self::AppTime(_) => pt::APPTIME,
            Self::Error(_) => pt::ERROR,
            Self::Bool(_) => pt::BOOLEAN,
            Self::I64(_) => pt::I8,
            Self::Str8(_) => pt::STRING8,
            Self::Unicode(_) => pt::UNICODE,
            Self::SysTime(_) => pt::SYSTIME,
            Self::Guid(_) => pt::CLSID,
            Self::ServerId(_) => pt::SVREID,
            Self::Restriction(_) => pt::SRESTRICTION,
            Self::Actions(_) => pt::ACTIONS,
            Self::Binary(_) => pt::BINARY,
            Self::MvI16(_) => pt::MV | pt::I2,
            Self::MvI32(_) => pt::MV | pt::LONG,
            Self::MvF32(_) => pt::MV | pt::R4,
            Self::MvF64(_) => pt::MV | pt::DOUBLE,
            Self::MvCurrency(_) => pt::MV | pt::CURRENCY,
            Self::MvAppTime(_) => pt::MV | pt::APPTIME,
            Self::MvI64(_) => pt::MV | pt::I8,
            Self::MvStr8(_) => pt::MV | pt::STRING8,
            Self::MvUnicode(_) => pt::MV | pt::UNICODE,
            Self::MvSysTime(_) => pt::MV | pt::SYSTIME,
            Self::MvGuid(_) => pt::MV | pt::CLSID,
            Self::MvBinary(_) => pt::MV | pt::BINARY,
        }
    }

    /// Writes the value only (no tag, no type), as in a PropertyValue structure.
    pub fn write(&self, w: &mut Writer, style: Style) {
        let nspi = style == Style::Nspi;
        let has = |w: &mut Writer| {
            if nspi {
                w.u8(0xFF);
            }
        };
        // Exchange (Writer.WritePropertyValueInternal, TryWriteHasValue) puts a HasValue byte before every multi-valued
        // value in the Nspi style too, then one before each string, binary or GUID element.
        if nspi && self.ptype() & pt::MV != 0 {
            w.u8(0xFF);
        }
        let bin = |w: &mut Writer, b: &[u8]| {
            if nspi {
                w.u32(b.len() as u32);
            } else {
                w.u16(b.len().min(u16::MAX as usize) as u16);
            }
            w.bytes(if nspi { b } else { &b[..b.len().min(u16::MAX as usize)] });
        };
        match self {
            Self::Null => {}
            Self::I16(v) => {
                w.i16(*v);
            }
            Self::I32(v) => {
                w.i32(*v);
            }
            Self::F32(v) => {
                w.f32(*v);
            }
            Self::F64(v) | Self::AppTime(v) => {
                w.f64(*v);
            }
            Self::Currency(v) | Self::I64(v) => {
                w.i64(*v);
            }
            Self::Error(v) => {
                w.u32(*v);
            }
            Self::Bool(v) => {
                w.u8(u8::from(*v));
            }
            Self::Str8(b) => {
                has(w);
                w.bytes(b).u8(0);
            }
            Self::Unicode(s) => {
                has(w);
                w.utf16z(s);
            }
            Self::SysTime(v) => {
                w.u64(*v);
            }
            Self::Guid(g) => {
                has(w);
                w.guid(g);
            }
            Self::ServerId(b) | Self::Binary(b) => {
                has(w);
                bin(w, b);
            }
            Self::Restriction(b) | Self::Actions(b) => {
                // Pre-encoded: restrictions are written as-is, actions carry a 16-bit length in ROP buffers.
                has(w);
                w.bytes(b);
            }
            Self::MvI16(v) => {
                w.u32(v.len() as u32);
                v.iter().for_each(|x| {
                    w.i16(*x);
                });
            }
            Self::MvI32(v) => {
                w.u32(v.len() as u32);
                v.iter().for_each(|x| {
                    w.i32(*x);
                });
            }
            Self::MvF32(v) => {
                w.u32(v.len() as u32);
                v.iter().for_each(|x| {
                    w.f32(*x);
                });
            }
            Self::MvF64(v) | Self::MvAppTime(v) => {
                w.u32(v.len() as u32);
                v.iter().for_each(|x| {
                    w.f64(*x);
                });
            }
            Self::MvCurrency(v) | Self::MvI64(v) => {
                w.u32(v.len() as u32);
                v.iter().for_each(|x| {
                    w.i64(*x);
                });
            }
            Self::MvSysTime(v) => {
                w.u32(v.len() as u32);
                v.iter().for_each(|x| {
                    w.u64(*x);
                });
            }
            Self::MvStr8(v) => {
                w.u32(v.len() as u32);
                for b in v {
                    has(w);
                    w.bytes(b).u8(0);
                }
            }
            Self::MvUnicode(v) => {
                w.u32(v.len() as u32);
                for s in v {
                    has(w);
                    w.utf16z(s);
                }
            }
            Self::MvGuid(v) => {
                w.u32(v.len() as u32);
                for g in v {
                    has(w);
                    w.guid(g);
                }
            }
            Self::MvBinary(v) => {
                w.u32(v.len() as u32);
                for b in v {
                    has(w);
                    bin(w, b);
                }
            }
        }
    }

    /// Writes tag then value (a TaggedPropertyValue).
    pub fn write_tagged(&self, w: &mut Writer, id: u16, style: Style) {
        w.u32(PropTag::new(id, self.ptype()).0);
        self.write(w, style);
    }

    /// Reads a value of the given (concrete) type.
    pub fn read(r: &mut Reader<'_>, ptype: u16, style: Style) -> WireResult<Self> {
        let nspi = style == Style::Nspi;
        let ptype = ptype & !pt::MVI | if ptype & pt::MVI != 0 { pt::MV } else { 0 };
        // HasValue prefix: false means no value.
        let has = |r: &mut Reader<'_>| -> WireResult<bool> { if nspi { Ok(r.u8()? != 0) } else { Ok(true) } };
        let read_bin = |r: &mut Reader<'_>| -> WireResult<Vec<u8>> {
            let n = if nspi { r.u32()? as usize } else { r.u16()? as usize };
            Ok(r.bytes(n)?.to_vec())
        };
        let read_count = |r: &mut Reader<'_>, min_elem: usize| -> WireResult<usize> {
            let n = r.u32()? as usize;
            if n > MAX_MV {
                return Err(WireError::Invalid("too many multi-value entries"));
            }
            r.check_count(n, min_elem)?;
            Ok(n)
        };
        // Exchange (Reader.ReadPropertyValueForType, TryReadHasValue): a multi-valued value has a HasValue byte first.
        if ptype & pt::MV != 0 && !has(r)? {
            return Ok(Self::Null);
        }
        Ok(match ptype {
            pt::NULL | pt::UNSPECIFIED => Self::Null,
            pt::I2 => Self::I16(r.i16()?),
            pt::LONG => Self::I32(r.i32()?),
            pt::R4 => Self::F32(r.f32()?),
            pt::DOUBLE => Self::F64(r.f64()?),
            pt::CURRENCY => Self::Currency(r.i64()?),
            pt::APPTIME => Self::AppTime(r.f64()?),
            pt::ERROR => Self::Error(r.u32()?),
            pt::BOOLEAN => Self::Bool(r.u8()? != 0),
            pt::I8 => Self::I64(r.i64()?),
            pt::SYSTIME => Self::SysTime(r.u64()?),
            pt::STRING8 => {
                if has(r)? {
                    Self::Str8(r.cstr()?.to_vec())
                } else {
                    Self::Null
                }
            }
            pt::UNICODE => {
                if has(r)? {
                    Self::Unicode(r.utf16z()?)
                } else {
                    Self::Null
                }
            }
            pt::CLSID => {
                if has(r)? {
                    Self::Guid(r.guid()?)
                } else {
                    Self::Null
                }
            }
            pt::BINARY => {
                if has(r)? {
                    Self::Binary(read_bin(r)?)
                } else {
                    Self::Null
                }
            }
            pt::SVREID => {
                if has(r)? {
                    Self::ServerId(read_bin(r)?)
                } else {
                    Self::Null
                }
            }
            pt::SRESTRICTION => return Err(WireError::Unsupported("PtypRestriction values")),
            pt::ACTIONS => return Err(WireError::Unsupported("PtypRuleAction values")),
            pt::OBJECT => return Err(WireError::Unsupported("PtypObject values are accessed through streams")),
            t if t == pt::MV | pt::I2 => {
                let n = read_count(r, 2)?;
                Self::MvI16((0..n).map(|_| r.i16()).collect::<WireResult<_>>()?)
            }
            t if t == pt::MV | pt::LONG => {
                let n = read_count(r, 4)?;
                Self::MvI32((0..n).map(|_| r.i32()).collect::<WireResult<_>>()?)
            }
            t if t == pt::MV | pt::R4 => {
                let n = read_count(r, 4)?;
                Self::MvF32((0..n).map(|_| r.f32()).collect::<WireResult<_>>()?)
            }
            t if t == pt::MV | pt::DOUBLE => {
                let n = read_count(r, 8)?;
                Self::MvF64((0..n).map(|_| r.f64()).collect::<WireResult<_>>()?)
            }
            t if t == pt::MV | pt::APPTIME => {
                let n = read_count(r, 8)?;
                Self::MvAppTime((0..n).map(|_| r.f64()).collect::<WireResult<_>>()?)
            }
            t if t == pt::MV | pt::CURRENCY => {
                let n = read_count(r, 8)?;
                Self::MvCurrency((0..n).map(|_| r.i64()).collect::<WireResult<_>>()?)
            }
            t if t == pt::MV | pt::I8 => {
                let n = read_count(r, 8)?;
                Self::MvI64((0..n).map(|_| r.i64()).collect::<WireResult<_>>()?)
            }
            t if t == pt::MV | pt::SYSTIME => {
                let n = read_count(r, 8)?;
                Self::MvSysTime((0..n).map(|_| r.u64()).collect::<WireResult<_>>()?)
            }
            t if t == pt::MV | pt::STRING8 => {
                let n = read_count(r, 1)?;
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    v.push(if has(r)? { r.cstr()?.to_vec() } else { Vec::new() });
                }
                Self::MvStr8(v)
            }
            t if t == pt::MV | pt::UNICODE => {
                let n = read_count(r, 1)?;
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    v.push(if has(r)? { r.utf16z()? } else { String::new() });
                }
                Self::MvUnicode(v)
            }
            t if t == pt::MV | pt::CLSID => {
                let n = read_count(r, 1)?;
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    v.push(if has(r)? { r.guid()? } else { Uuid::nil() });
                }
                Self::MvGuid(v)
            }
            t if t == pt::MV | pt::BINARY => {
                let n = read_count(r, 1)?;
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    v.push(if has(r)? { read_bin(r)? } else { Vec::new() });
                }
                Self::MvBinary(v)
            }
            _ => return Err(WireError::Unsupported("property type")),
        })
    }

    /// Reads tag then value (a TaggedPropertyValue).
    pub fn read_tagged(r: &mut Reader<'_>, style: Style) -> WireResult<(PropTag, Self)> {
        let tag = PropTag(r.u32()?);
        let v = Self::read(r, tag.ptype(), style)?;
        Ok((tag, v))
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Unicode(s) => Some(s),
            _ => None,
        }
    }
}

/// A PtypServerId structure (MS-OXCDATA 2.11.1.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerId {
    pub fid: crate::ids::StoreId,
    pub mid: crate::ids::StoreId,
    pub instance: u32,
}

impl ServerId {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u8(1);
        self.fid.write(&mut w);
        self.mid.write(&mut w);
        w.u32(self.instance);
        w.into_vec()
    }

    pub fn decode(b: &[u8]) -> WireResult<Self> {
        let mut r = Reader::new(b);
        if r.u8()? != 1 {
            return Err(WireError::Unsupported("client-defined server id"));
        }
        Ok(Self { fid: crate::ids::StoreId::read(&mut r)?, mid: crate::ids::StoreId::read(&mut r)?, instance: r.u32()? })
    }
}

/// One cell of a property row.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Value(PropValue),
    /// The value is not present (flag 0x01, type PtypNull).
    NoValue,
    /// The value could not be produced (flag 0x0A + error code).
    Error(u32),
}

impl Cell {
    pub fn not_found() -> Self {
        Cell::Error(ec::NOT_FOUND)
    }
}

/// Writes a PropertyRow for `cols`. Uses a StandardPropertyRow (flag 0) when every cell has a value and a
/// FlaggedPropertyRow (flag 1) otherwise. Columns of type PtypUnspecified carry the actual type.
pub fn write_row(w: &mut Writer, cols: &[PropTag], cells: &[Cell], style: Style) {
    let flagged = cells.iter().any(|c| !matches!(c, Cell::Value(_)));
    w.u8(u8::from(flagged));
    for (col, cell) in cols.iter().zip(cells) {
        let actual = match cell {
            Cell::Value(v) => v.ptype(),
            Cell::NoValue => pt::NULL,
            Cell::Error(_) => pt::ERROR,
        };
        if col.ptype() == pt::UNSPECIFIED {
            w.u16(actual);
        }
        if flagged {
            w.u8(match cell {
                Cell::Value(_) => 0,
                Cell::NoValue => 1,
                Cell::Error(_) => 0x0A,
            });
        }
        match cell {
            Cell::Value(v) => v.write(w, style),
            Cell::NoValue => {}
            Cell::Error(e) => {
                w.u32(*e);
            }
        }
    }
}

/// Reads a PropertyRow for `cols` (the inverse of [`write_row`]; used by tests and future clients).
pub fn read_row(r: &mut Reader<'_>, cols: &[PropTag], style: Style) -> WireResult<Vec<Cell>> {
    let flagged = r.u8()? != 0;
    let mut out = Vec::with_capacity(cols.len().min(r.remaining()));
    for col in cols {
        let col = col.without_mvi();
        let mut ptype = col.ptype();
        if ptype == pt::UNSPECIFIED {
            ptype = r.u16()?;
        }
        let flag = if flagged { r.u8()? } else { 0 };
        out.push(match flag {
            0 => Cell::Value(PropValue::read(r, ptype, style)?),
            1 => Cell::NoValue,
            0x0A => Cell::Error(r.u32()?),
            _ => return Err(WireError::Invalid("property value flag")),
        });
    }
    Ok(out)
}

/// A PropertyTagArray with a 16-bit count (ROP buffers).
pub fn read_tag_array16(r: &mut Reader<'_>) -> WireResult<Vec<PropTag>> {
    let n = r.u16()? as usize;
    r.check_count(n, 4)?;
    (0..n).map(|_| r.u32().map(PropTag)).collect()
}

pub fn write_tag_array16(w: &mut Writer, tags: &[PropTag]) {
    w.u16(tags.len().min(u16::MAX as usize) as u16);
    for t in tags.iter().take(u16::MAX as usize) {
        w.u32(t.0);
    }
}

/// A LargePropertyTagArray with a 32-bit count (MAPI/HTTP address-book bodies), limited to 100,000 tags.
pub fn read_tag_array32(r: &mut Reader<'_>) -> WireResult<Vec<PropTag>> {
    let n = r.u32()? as usize;
    if n > MAX_MV {
        return Err(WireError::Invalid("too many property tags"));
    }
    r.check_count(n, 4)?;
    (0..n).map(|_| r.u32().map(PropTag)).collect()
}

pub fn write_tag_array32(w: &mut Writer, tags: &[PropTag]) {
    w.u32(tags.len() as u32);
    for t in tags {
        w.u32(t.0);
    }
}

/// Seconds between 1601-01-01 and 1970-01-01.
const FILETIME_UNIX_EPOCH_SECS: u64 = 11_644_473_600;

/// A Unix timestamp in seconds as a PtypTime value (100 ns ticks since 1601).
pub fn filetime_from_unix(secs: i64) -> u64 {
    (secs.max(-(FILETIME_UNIX_EPOCH_SECS as i64)) + FILETIME_UNIX_EPOCH_SECS as i64) as u64 * 10_000_000
}

/// Encodes text as PtypString8 bytes in the given Windows code page. UTF-8 (65001) and 7-bit US-ASCII/Latin-1
/// family pages are exact; anything unrepresentable becomes `?`.
// TODO(live): map the remaining Windows code pages (932, 936, 949, 950, 125x) with a proper table.
pub fn encode_string8(s: &str, cpid: u32) -> Vec<u8> {
    match cpid {
        65001 => s.as_bytes().to_vec(),
        20127 => s.chars().map(|c| if c.is_ascii() { c as u8 } else { b'?' }).collect(),
        _ => s.chars().map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?')).collect(),
    }
}

/// Decodes PtypString8 bytes (the inverse of [`encode_string8`]).
pub fn decode_string8(b: &[u8], cpid: u32) -> String {
    match cpid {
        65001 => String::from_utf8_lossy(b).into_owned(),
        _ => b.iter().map(|&c| char::from(c)).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt(v: PropValue, style: Style) {
        let mut w = Writer::new();
        v.write(&mut w, style);
        let bytes = w.into_vec();
        let mut r = Reader::new(&bytes);
        let back = PropValue::read(&mut r, v.ptype(), style).unwrap();
        assert!(r.is_empty(), "{v:?} left {} bytes", r.remaining());
        assert_eq!(back, v, "{style:?}");
    }

    fn all_values() -> Vec<PropValue> {
        let g = Uuid::parse_str("00112233-4455-6677-8899-aabbccddeeff").unwrap();
        vec![
            PropValue::I16(-5),
            PropValue::I32(-70000),
            PropValue::F32(1.25),
            PropValue::F64(-2.5),
            PropValue::Currency(123456),
            PropValue::AppTime(36526.5),
            PropValue::Error(ec::NOT_FOUND),
            PropValue::Bool(true),
            PropValue::I64(-1 << 40),
            PropValue::Str8(b"hello".to_vec()),
            PropValue::Unicode("héllo €".into()),
            PropValue::SysTime(133_000_000_000_000_000),
            PropValue::Guid(g),
            PropValue::ServerId(vec![1; 21]),
            PropValue::Binary(vec![1, 2, 3]),
            PropValue::Binary(vec![]),
            PropValue::MvI16(vec![1, -2]),
            PropValue::MvI32(vec![1, -2, 3]),
            PropValue::MvF32(vec![0.5]),
            PropValue::MvF64(vec![0.5, 1.5]),
            PropValue::MvCurrency(vec![7]),
            PropValue::MvAppTime(vec![8.0]),
            PropValue::MvI64(vec![i64::MIN, i64::MAX]),
            PropValue::MvStr8(vec![b"a".to_vec(), b"".to_vec()]),
            PropValue::MvUnicode(vec!["x".into(), "yz".into()]),
            PropValue::MvSysTime(vec![1, 2]),
            PropValue::MvGuid(vec![g, Uuid::nil()]),
            PropValue::MvBinary(vec![vec![1], vec![], vec![2, 3]]),
            PropValue::MvI32(vec![]),
        ]
    }

    #[test]
    fn every_type_roundtrips_in_both_styles() {
        for v in all_values() {
            rt(v.clone(), Style::Rop);
            rt(v, Style::Nspi);
        }
    }

    #[test]
    fn rop_binary_uses_16bit_count_and_nspi_32bit_with_hasvalue() {
        let mut w = Writer::new();
        PropValue::Binary(vec![9, 8]).write(&mut w, Style::Rop);
        assert_eq!(w.as_slice(), &[2, 0, 9, 8]);
        let mut w = Writer::new();
        PropValue::Binary(vec![9, 8]).write(&mut w, Style::Nspi);
        assert_eq!(w.as_slice(), &[0xFF, 2, 0, 0, 0, 9, 8]);
        // Multi-value counts are 32 bits in both styles.
        let mut w = Writer::new();
        PropValue::MvI32(vec![1]).write(&mut w, Style::Rop);
        assert_eq!(w.as_slice(), &[1, 0, 0, 0, 1, 0, 0, 0]);
        // Multi-values carry a HasValue byte before the count in the Nspi style (lab: PR_EMS_AB_PROXY_ADDRESSES is
        // ff 01000000 ff "SMTP:...").
        let mut w = Writer::new();
        PropValue::MvUnicode(vec!["a".into()]).write(&mut w, Style::Nspi);
        assert_eq!(w.as_slice(), &[0xFF, 1, 0, 0, 0, 0xFF, b'a', 0, 0, 0]);
        let mut w = Writer::new();
        PropValue::MvI32(vec![1]).write(&mut w, Style::Nspi);
        assert_eq!(w.as_slice(), &[0xFF, 1, 0, 0, 0, 1, 0, 0, 0]);
        let mut r = Reader::new(&[0x00]);
        assert_eq!(PropValue::read(&mut r, pt::MV | pt::UNICODE, Style::Nspi).unwrap(), PropValue::Null);
        // A false HasValue yields no value.
        let mut r = Reader::new(&[0x00]);
        assert_eq!(PropValue::read(&mut r, pt::UNICODE, Style::Nspi).unwrap(), PropValue::Null);
    }

    #[test]
    fn strings_are_nul_terminated() {
        let mut w = Writer::new();
        PropValue::Unicode("ab".into()).write(&mut w, Style::Rop);
        assert_eq!(w.as_slice(), &[b'a', 0, b'b', 0, 0, 0]);
        let mut w = Writer::new();
        PropValue::Str8(b"ab".to_vec()).write(&mut w, Style::Rop);
        assert_eq!(w.as_slice(), &[b'a', b'b', 0]);
    }

    #[test]
    fn hostile_input_errors_without_panic() {
        // Huge multi-value count with no data.
        let mut r = Reader::new(&[0xFF, 0xFF, 0xFF, 0x7F]);
        assert!(PropValue::read(&mut r, pt::MV | pt::BINARY, Style::Rop).is_err());
        let mut r = Reader::new(&[0xFF, 0xFF, 0xFF, 0xFF]);
        assert!(PropValue::read(&mut r, pt::MV | pt::LONG, Style::Nspi).is_err());
        // Binary longer than the buffer.
        let mut r = Reader::new(&[0xFF, 0xFF, 1]);
        assert!(PropValue::read(&mut r, pt::BINARY, Style::Rop).is_err());
        // Unterminated strings, unknown types, object.
        assert!(PropValue::read(&mut Reader::new(b"abc"), pt::STRING8, Style::Rop).is_err());
        assert!(PropValue::read(&mut Reader::new(&[]), pt::UNICODE, Style::Rop).is_err());
        assert!(PropValue::read(&mut Reader::new(&[0; 8]), 0x00FF, Style::Rop).is_err());
        assert!(PropValue::read(&mut Reader::new(&[0; 8]), pt::OBJECT, Style::Rop).is_err());
        assert!(PropValue::read(&mut Reader::new(&[0; 8]), pt::SRESTRICTION, Style::Rop).is_err());
    }

    #[test]
    fn mvi_columns_read_as_multivalue() {
        let t = PropTag::new(0x3001, pt::MVI | pt::UNICODE);
        assert_eq!(t.without_mvi(), PropTag::new(0x3001, pt::MV | pt::UNICODE));
        let mut r = Reader::new(&[1, 0, 0, 0, b'a', 0, 0, 0]);
        assert_eq!(PropValue::read(&mut r, t.ptype(), Style::Rop).unwrap(), PropValue::MvUnicode(vec!["a".into()]));
    }

    #[test]
    fn server_id_roundtrip() {
        let s = ServerId { fid: crate::ids::StoreId::new(1, 0x1234), mid: crate::ids::StoreId::new(1, 0x5678), instance: 3 };
        let b = s.encode();
        assert_eq!(b.len(), 21);
        assert_eq!(ServerId::decode(&b).unwrap(), s);
        assert!(ServerId::decode(&b[..20]).is_err());
        let mut bad = b.clone();
        bad[0] = 0;
        assert!(ServerId::decode(&bad).is_err());
    }

    /// MS-OXCPRPT 4.3.1: RopGetPropertiesSpecific request tags and 4.3.2 response row.
    #[test]
    fn oxcprpt_example_row() {
        let req = [0x03u8, 0x00, 0x0B, 0x00, 0x3E, 0x86, 0x03, 0x00, 0x3F, 0x86, 0x02, 0x01, 0xE2, 0x65];
        let tags = read_tag_array16(&mut Reader::new(&req)).unwrap();
        assert_eq!(tags, vec![PropTag(0x863E000B), PropTag(0x863F0003), PropTag(0x65E20102)]);
        let cells = vec![Cell::Value(PropValue::Bool(false)), Cell::Value(PropValue::I32(98)), Cell::not_found()];
        let mut w = Writer::new();
        write_row(&mut w, &tags, &cells, Style::Rop);
        // Row flag 1, then P1 flag 0 + 00 | P2 flag 0 + 62 00 00 00 | P3 flag 0A + 0F 01 04 80.
        let full = [0x01u8, 0x00, 0x00, 0x00, 0x62, 0x00, 0x00, 0x00, 0x0A, 0x0F, 0x01, 0x04, 0x80];
        assert_eq!(w.as_slice(), &full[..]);
        let back = read_row(&mut Reader::new(w.as_slice()), &tags, Style::Rop).unwrap();
        assert_eq!(back, cells);
    }

    #[test]
    fn standard_row_when_all_values_present_and_unspecified_columns_typed() {
        let cols = [tags::DISPLAY_NAME, PropTag::new(0x3001, pt::UNSPECIFIED)];
        let cells = vec![Cell::Value(PropValue::Unicode("A".into())), Cell::Value(PropValue::I32(7))];
        let mut w = Writer::new();
        write_row(&mut w, &cols, &cells, Style::Rop);
        assert_eq!(w.as_slice(), &[0, b'A', 0, 0, 0, 3, 0, 7, 0, 0, 0]);
        assert_eq!(read_row(&mut Reader::new(w.as_slice()), &cols, Style::Rop).unwrap(), cells);
        // Flagged row with an unspecified column holding an error: type is PtypErrorCode.
        let cells = vec![Cell::NoValue, Cell::Error(ec::NOT_FOUND)];
        let mut w = Writer::new();
        write_row(&mut w, &cols, &cells, Style::Rop);
        assert_eq!(w.as_slice(), &[1, 1, 0x0A, 0, 0x0A, 0x0F, 0x01, 0x04, 0x80]);
        assert_eq!(read_row(&mut Reader::new(w.as_slice()), &cols, Style::Rop).unwrap(), cells);
    }

    #[test]
    fn filetime_and_string8() {
        assert_eq!(filetime_from_unix(0), 116_444_736_000_000_000);
        assert_eq!(encode_string8("aé€", 1252), vec![b'a', 0xE9, b'?']);
        assert_eq!(encode_string8("aé", 65001), "aé".as_bytes());
        assert_eq!(decode_string8(&[b'a', 0xE9], 1252), "aé");
    }
}
