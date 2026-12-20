//! The MS-OXMSG layout of a message: one storage per message with a property stream, a stream for every variable-length
//! property, one storage per recipient and attachment, and the named property mapping in `__nameid_version1.0`.
//!
//! Port of Exchange's own writer (`Microsoft.Exchange.Data.MsgStorage.Internal`): `MsgStorageWriter`, `MsgSubStorageWriter`,
//! `MsgStoragePropertyPrefix`, `MsgStoragePropertyData`, `MsgStorageRulesTable` and `NamedPropertyList`. Where it differs from
//! the specification the Exchange behaviour is kept:
//! * the optional per-name hash streams of `__nameid_version1.0` are not written (Exchange does not write them either);
//! * a variable-length property entry carries 3 (the stream object type) after its size, an attached message 1;
//! * 8-bit strings are written as Unicode strings (`MsgStorageRulesTable.WriteString8`).

use crate::Error;
use crate::cfb::{self, Storage};
use std::collections::HashMap;

/// PS_MAPI and PS_PUBLIC_STRINGS, the property sets `NamedPropertyList` knows without listing them (`StandardGuids`).
const PS_MAPI: [u8; 16] = [0x28, 0x03, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46];
const PS_PUBLIC_STRINGS: [u8; 16] = [0x29, 0x03, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46];
/// `Util.ClassIdMessage`, the class of the root storage and of an attached message.
const CLSID_MESSAGE: [u8; 16] = [0x0B, 0x0D, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46];
/// Entries of a message's named property tables a client could use (`EntriesStreamLengthLimit` / 8).
const MAX_NAMED: usize = 262_144 / 8;
/// An attached message inside an attached message, and so on (the depth of `write_message_content` is 5).
const MAX_NESTING: usize = 8;
const MAX_ITEMS: usize = 100_000;

/// The name of a named property.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Name {
    Lid { guid: [u8; 16], lid: u32 },
    Str { guid: [u8; 16], name: String },
}

/// A property value. The property type is in [`Prop::ptype`]; the variant says how the value is stored.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// 2, 4 and 8-byte values (little endian, zero padded to 8): short, long, float, double, currency, app time, error, boolean, i8, time.
    Fixed([u8; 8]),
    /// PtypString and PtypString8 (written as Unicode).
    Str(String),
    /// PtypBinary and PtypGuid (16 bytes).
    Bin(Vec<u8>),
    /// A multi-valued property of fixed-size elements: the elements one after the other.
    MvFixed(Vec<u8>),
    MvStr(Vec<String>),
    MvBin(Vec<Vec<u8>>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Prop {
    /// The property id; for a named property (`name` is set) only decides the order, the writer assigns the id.
    pub id: u16,
    pub ptype: u16,
    pub name: Option<Name>,
    pub value: Value,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Attachment {
    pub props: Vec<Prop>,
    /// The attached message (attach method 5): stored as PidTagAttachDataObject.
    pub embedded: Option<Box<Message>>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Message {
    pub props: Vec<Prop>,
    pub recipients: Vec<Vec<Prop>>,
    pub attachments: Vec<Attachment>,
}

#[derive(Default)]
struct Names {
    index: HashMap<Name, u16>,
    list: Vec<Name>,
}

impl Names {
    /// `NamedPropertyList.Add`: the first name gets 0x8000, the next 0x8001, ...
    fn id(&mut self, n: &Name) -> Result<u16, Error> {
        if let Some(i) = self.index.get(n) {
            return Ok(*i);
        }
        if self.list.len() >= MAX_NAMED {
            return Err(Error::TooMany);
        }
        let id = 0x8000 + self.list.len() as u16;
        self.list.push(n.clone());
        self.index.insert(n.clone(), id);
        Ok(id)
    }
}

fn utf16z(s: &str) -> Vec<u8> {
    let mut v = Vec::with_capacity(s.len() * 2 + 2);
    for u in s.encode_utf16() {
        v.extend_from_slice(&u.to_le_bytes());
    }
    v.extend_from_slice(&[0, 0]);
    v
}

fn stream_name(tag: u32) -> String {
    format!("__substg1.0_{tag:08X}")
}

fn index_name(tag: u32, i: usize) -> String {
    format!("__substg1.0_{tag:08X}-{i:08X}")
}

/// `MsgStoragePropertyData.WriteStream`: tag, flags (readable | writable), stream size, object type.
fn entry_stream(out: &mut Vec<u8>, tag: u32, size: usize) {
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&6u32.to_le_bytes());
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&[0; 2]);
}

/// Writes the properties of one storage: the entries into `props` and the streams into `st`.
fn write_props(st: &mut Storage, props: &mut Vec<u8>, list: &[Prop], names: &mut Names) -> Result<(), Error> {
    let mut seen = std::collections::HashSet::new();
    for p in list {
        let id = match &p.name {
            Some(n) => names.id(n)?,
            None => p.id,
        };
        // PtypString8 is stored as Unicode (MsgStorageRulesTable.WriteString8: propertyTag.ToUnicode()).
        let ptype = match p.ptype {
            0x001E => 0x001F,
            0x101E => 0x101F,
            t => t,
        };
        let tag = (u32::from(id) << 16) | u32::from(ptype);
        if !seen.insert(tag) {
            continue;
        }
        match &p.value {
            Value::Fixed(b) => {
                props.extend_from_slice(&tag.to_le_bytes());
                props.extend_from_slice(&6u32.to_le_bytes());
                props.extend_from_slice(b);
            }
            Value::Str(s) => {
                let d = utf16z(s);
                entry_stream(props, tag, d.len());
                st.add_stream(stream_name(tag), d);
            }
            Value::Bin(b) | Value::MvFixed(b) => {
                entry_stream(props, tag, b.len());
                st.add_stream(stream_name(tag), b.clone());
            }
            Value::MvStr(l) => {
                let mut lens = Vec::with_capacity(l.len() * 4);
                for (i, s) in l.iter().enumerate() {
                    let d = utf16z(s);
                    lens.extend_from_slice(&(d.len() as u32).to_le_bytes());
                    st.add_stream(index_name(tag, i), d);
                }
                entry_stream(props, tag, lens.len());
                st.add_stream(stream_name(tag), lens);
            }
            Value::MvBin(l) => {
                let mut lens = Vec::with_capacity(l.len() * 8);
                for (i, b) in l.iter().enumerate() {
                    lens.extend_from_slice(&(b.len() as u32).to_le_bytes());
                    lens.extend_from_slice(&[0; 4]);
                    st.add_stream(index_name(tag, i), b.clone());
                }
                entry_stream(props, tag, lens.len());
                st.add_stream(stream_name(tag), lens);
            }
        }
    }
    Ok(())
}

/// A message storage (the root, or the one of an attached message).
fn message_storage(m: &Message, names: &mut Names, depth: usize) -> Result<Storage, Error> {
    if depth > MAX_NESTING || m.recipients.len() > MAX_ITEMS || m.attachments.len() > MAX_ITEMS {
        return Err(Error::TooMany);
    }
    let mut st = Storage::new(CLSID_MESSAGE);
    let mut props = Vec::new();
    write_props(&mut st, &mut props, &m.props, names)?;
    for (i, r) in m.recipients.iter().enumerate() {
        let mut rs = Storage::default();
        let mut rp = vec![0u8; 8];
        write_props(&mut rs, &mut rp, r, names)?;
        rs.add_stream("__properties_version1.0", rp);
        st.add_storage(format!("__recip_version1.0_#{i:08X}"), rs);
    }
    for (i, a) in m.attachments.iter().enumerate() {
        let mut at = Storage::default();
        let mut ap = vec![0u8; 8];
        write_props(&mut at, &mut ap, &a.props, names)?;
        if let Some(e) = &a.embedded {
            // MsgStoragePropertyData.WriteObject(AttachDataObj, Message); the storage is named like a property stream.
            let tag = 0x3701_000Du32;
            ap.extend_from_slice(&tag.to_le_bytes());
            ap.extend_from_slice(&6u32.to_le_bytes());
            ap.extend_from_slice(&u32::MAX.to_le_bytes());
            ap.extend_from_slice(&1u16.to_le_bytes());
            ap.extend_from_slice(&[0; 2]);
            at.add_storage(stream_name(tag), message_storage(e, names, depth + 1)?);
        }
        at.add_stream("__properties_version1.0", ap);
        st.add_storage(format!("__attach_version1.0_#{i:08X}"), at);
    }
    // MsgStoragePropertyPrefix: top level 32 bytes, attached message 24 (8 reserved, the next ids and the counts).
    let mut head = vec![0u8; 8];
    let (r, a) = (m.recipients.len() as u32, m.attachments.len() as u32);
    for v in [r, a, r, a] {
        head.extend_from_slice(&v.to_le_bytes());
    }
    if depth == 0 {
        head.extend_from_slice(&[0; 8]);
    }
    head.extend_from_slice(&props);
    st.add_stream("__properties_version1.0", head);
    Ok(st)
}

/// `NamedPropertyList.WriteTo`: the GUID stream, the entry stream and the string stream.
fn name_storage(names: &Names) -> Storage {
    let mut guids: Vec<[u8; 16]> = Vec::new();
    let mut guid_index = |g: &[u8; 16]| -> u16 {
        if *g == [0; 16] {
            0
        } else if *g == PS_MAPI {
            1
        } else if *g == PS_PUBLIC_STRINGS {
            2
        } else if let Some(i) = guids.iter().position(|x| x == g) {
            i as u16 + 3
        } else {
            guids.push(*g);
            guids.len() as u16 + 2
        }
    };
    let mut entries = Vec::with_capacity(names.list.len() * 8);
    let mut strings: Vec<u8> = Vec::new();
    for (i, n) in names.list.iter().enumerate() {
        let (guid, is_string, value) = match n {
            Name::Lid { guid, lid } => (guid, false, *lid),
            Name::Str { guid, name } => {
                // WriteName: pad to 4 bytes, then the byte length and the UTF-16 characters (no terminator).
                while !strings.len().is_multiple_of(4) {
                    strings.push(0);
                }
                let at = strings.len() as u32;
                let units: Vec<u16> = name.encode_utf16().collect();
                strings.extend_from_slice(&((units.len() * 2) as u32).to_le_bytes());
                for u in units {
                    strings.extend_from_slice(&u.to_le_bytes());
                }
                (guid, true, at)
            }
        };
        let gi = guid_index(guid);
        entries.extend_from_slice(&value.to_le_bytes());
        entries.extend_from_slice(&(((i as u32) << 16) | (u32::from(gi) << 1) | u32::from(is_string)).to_le_bytes());
    }
    let mut st = Storage::default();
    st.add_stream("__substg1.0_00030102", entries);
    st.add_stream("__substg1.0_00040102", strings);
    st.add_stream("__substg1.0_00020102", guids.concat());
    st
}

/// The bytes of the `.msg` file of `m`; `limit` bounds the size of the file.
pub fn write(m: &Message, limit: usize) -> Result<Vec<u8>, Error> {
    let mut names = Names::default();
    let mut root = message_storage(m, &mut names, 0)?;
    root.add_storage("__nameid_version1.0", name_storage(&names));
    cfb::write(&root, limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cfb::reader;

    fn s(id: u16, v: &str) -> Prop {
        Prop { id, ptype: 0x1F, name: None, value: Value::Str(v.into()) }
    }
    fn l(id: u16, v: i32) -> Prop {
        let mut b = [0u8; 8];
        b[..4].copy_from_slice(&v.to_le_bytes());
        Prop { id, ptype: 3, name: None, value: Value::Fixed(b) }
    }
    fn bin(id: u16, v: Vec<u8>) -> Prop {
        Prop { id, ptype: 0x102, name: None, value: Value::Bin(v) }
    }
    fn u16s(f: &reader::File, k: &str) -> String {
        let b = &f.streams[k];
        String::from_utf16(&b[..b.len() - 2].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn message_with_recipients_attachments_and_names() {
        let guid = [9u8; 16];
        let m = Message {
            props: vec![
                s(0x001A, "IPM.Note"),
                s(0x0037, "Quarterly numbers"),
                l(0x0E07, 1),
                Prop { id: 0x8001, ptype: 3, name: Some(Name::Lid { guid, lid: 0x8502 }), value: l(0, 7).value },
                Prop { id: 0x8002, ptype: 0x1F, name: Some(Name::Str { guid: PS_PUBLIC_STRINGS, name: "Keywords".into() }), value: Value::Str("x".into()) },
                Prop { id: 0x8003, ptype: 0x101F, name: Some(Name::Str { guid: PS_PUBLIC_STRINGS, name: "Keywords2".into() }), value: Value::MvStr(vec!["a".into(), "bc".into()]) },
                bin(0x1013, vec![1; 5000]),
            ],
            recipients: vec![vec![s(0x3001, "Bob"), s(0x39FE, "bob@example.com")], vec![s(0x3001, "Eve")]],
            attachments: vec![Attachment { props: vec![s(0x3707, "a.txt"), bin(0x3701, vec![2; 6000]), l(0x3705, 1)], embedded: None }],
        };
        let out = write(&m, 1 << 22).unwrap();
        let f = reader::read(&out).unwrap();
        assert_eq!(u16s(&f, "__substg1.0_0037001F"), "Quarterly numbers");
        assert_eq!(f.streams["__substg1.0_10130102"].len(), 5000);
        assert_eq!(u16s(&f, "__recip_version1.0_#00000000/__substg1.0_3001001F"), "Bob");
        assert_eq!(u16s(&f, "__recip_version1.0_#00000001/__substg1.0_3001001F"), "Eve");
        assert_eq!(f.streams["__attach_version1.0_#00000000/__substg1.0_37010102"].len(), 6000);
        let head = &f.streams["__properties_version1.0"];
        assert_eq!(u32::from_le_bytes(head[8..12].try_into().unwrap()), 2); // next recipient id
        assert_eq!(u32::from_le_bytes(head[12..16].try_into().unwrap()), 1); // next attachment id
        assert_eq!(u32::from_le_bytes(head[16..20].try_into().unwrap()), 2); // recipients
        assert_eq!(u32::from_le_bytes(head[20..24].try_into().unwrap()), 1); // attachments
        // The first named property is 0x8000: the entry stream lists three names in order of first use.
        let entries = &f.streams["__nameid_version1.0/__substg1.0_00030102"];
        assert_eq!(entries.len(), 24);
        assert_eq!(u32::from_le_bytes(entries[0..4].try_into().unwrap()), 0x8502);
        let info = u32::from_le_bytes(entries[4..8].try_into().unwrap());
        assert_eq!((info >> 16, (info >> 1) & 0x7FFF, info & 1), (0, 3, 0)); // index 0, first listed GUID, by number
        let info1 = u32::from_le_bytes(entries[12..16].try_into().unwrap());
        assert_eq!((info1 >> 16, (info1 >> 1) & 0x7FFF, info1 & 1), (1, 2, 1)); // PS_PUBLIC_STRINGS, by name
        assert_eq!(f.streams["__nameid_version1.0/__substg1.0_00020102"], guid.to_vec());
        let strings = &f.streams["__nameid_version1.0/__substg1.0_00040102"];
        assert_eq!(u32::from_le_bytes(strings[0..4].try_into().unwrap()), 16);
        // The named property tags carry the assigned ids.
        assert!(f.streams.contains_key("__substg1.0_8001001F"));
        assert_eq!(f.streams["__substg1.0_8002101F"].len(), 8);
        assert_eq!(u16s(&f, "__substg1.0_8002101F-00000001"), "bc");
    }

    #[test]
    fn embedded_message_has_its_own_property_stream() {
        let inner = Message { props: vec![s(0x0037, "Inner"), bin(0x1013, vec![3; 9000])], recipients: vec![vec![s(0x3001, "Zed")]], attachments: vec![] };
        let m = Message {
            props: vec![s(0x0037, "Outer")],
            recipients: vec![],
            attachments: vec![Attachment { props: vec![l(0x3705, 5), s(0x3001, "Inner")], embedded: Some(Box::new(inner)) }],
        };
        let f = reader::read(&write(&m, 1 << 22).unwrap()).unwrap();
        let base = "__attach_version1.0_#00000000/__substg1.0_3701000D";
        assert_eq!(u16s(&f, &format!("{base}/__substg1.0_0037001F")), "Inner");
        assert_eq!(f.streams[&format!("{base}/__substg1.0_10130102")].len(), 9000);
        assert_eq!(u16s(&f, &format!("{base}/__recip_version1.0_#00000000/__substg1.0_3001001F")), "Zed");
        // 24-byte prefix for an attached message: one recipient, no attachments.
        let p = &f.streams[&format!("{base}/__properties_version1.0")];
        assert_eq!(u32::from_le_bytes(p[16..20].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(p[20..24].try_into().unwrap()), 0);
        assert_eq!(p[24..28], [0x1F, 0x00, 0x37, 0x00], "first entry follows the 24-byte prefix");
        // The object entry of the attachment.
        let ap = &f.streams["__attach_version1.0_#00000000/__properties_version1.0"];
        assert!(ap[8..].chunks(16).any(|e| e[..4] == [0x0D, 0x00, 0x01, 0x37] && e[8..12] == [0xFF; 4]));
        assert_eq!(f.clsids["__attach_version1.0_#00000000/__substg1.0_3701000D"], CLSID_MESSAGE);
    }

    #[test]
    fn nesting_and_size_are_bounded() {
        let mut m = Message::default();
        for _ in 0..20 {
            m = Message { props: vec![], recipients: vec![], attachments: vec![Attachment { props: vec![], embedded: Some(Box::new(m)) }] };
        }
        assert_eq!(write(&m, 1 << 20), Err(Error::TooMany));
        let big = Message { props: vec![bin(0x1013, vec![0; 200_000])], ..Default::default() };
        assert_eq!(write(&big, 100_000), Err(Error::TooLarge));
    }
}
