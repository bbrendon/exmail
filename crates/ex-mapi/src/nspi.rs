//! Address book (NSPI over MAPI/HTTP) request bodies, MS-OXCMAPIHTTP 2.2.5 and MS-OXNSPI.
//!
//! Bind/Unbind/URL bodies, the STAT structure and the properties of a directory entry. The address list itself
//! (all accounts of the server) and the other request types are in [`crate::gal`]. All parsers are bounds
//! checked and return [`crate::wire::WireError`] on malformed bodies.

use crate::ids::{MailboxIdentity, address_book_entry_id};
use crate::props::{Cell, PropTag, PropValue, ec, encode_string8, pt, tags};
use crate::wire::{Reader, WireResult, Writer};
use uuid::Uuid;

/// MS-OXNSPI 2.2.1.8: positioning Minimal Entry IDs.
pub const MID_BEGINNING_OF_TABLE: u32 = 0;
pub const MID_CURRENT: u32 = 1;
pub const MID_END_OF_TABLE: u32 = 2;
/// Name resolution results (MS-OXNSPI 2.2.1.7).
pub const MID_UNRESOLVED: u32 = 0;
pub const MID_AMBIGUOUS: u32 = 1;
pub const MID_RESOLVED: u32 = 2;
/// MS-OXCDATA 2.4: UnbindSuccess.
pub const UNBIND_SUCCESS: u32 = 1;
/// Most explicit table entries / names accepted from a client.
pub const MAX_ENTRIES: usize = 100_000;
/// Smallest MId of a real object (MS-OXNSPI: values below 0x10 are reserved).
pub const MIN_MID: u32 = 0x10;

/// The NSPI-visible state of a session. Nothing is kept yet beyond the client's code page.
#[derive(Debug, Default)]
pub struct NspiSession {
    pub codepage: u32,
}

/// The MId of the directory object of an account.
pub fn mid_for_account(account_id: i64) -> u32 {
    MIN_MID.saturating_add(u32::try_from(account_id).unwrap_or(0).min(u32::MAX - MIN_MID))
}

/// The GUID returned by Bind: one per deployment, so it is stable across restarts.
pub fn server_guid(hostname: &str) -> Uuid {
    Uuid::new_v5(&ex_core::ids::deployment_id(hostname), b"nspi-server")
}

/// STAT (MS-OXNSPI 2.2.8), 36 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stat {
    pub sort_type: u32,
    pub container_id: u32,
    pub current_rec: u32,
    pub delta: i32,
    pub num_pos: u32,
    pub total_recs: u32,
    pub code_page: u32,
    pub template_locale: u32,
    pub sort_locale: u32,
}

impl Stat {
    pub const LEN: usize = 36;

    pub fn read(r: &mut Reader<'_>) -> WireResult<Self> {
        Ok(Self {
            sort_type: r.u32()?,
            container_id: r.u32()?,
            current_rec: r.u32()?,
            delta: r.i32()?,
            num_pos: r.u32()?,
            total_recs: r.u32()?,
            code_page: r.u32()?,
            template_locale: r.u32()?,
            sort_locale: r.u32()?,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.sort_type).u32(self.container_id).u32(self.current_rec).i32(self.delta);
        w.u32(self.num_pos).u32(self.total_recs).u32(self.code_page).u32(self.template_locale).u32(self.sort_locale);
    }
}

fn read_opt_stat(r: &mut Reader<'_>) -> WireResult<Option<Stat>> {
    if r.u8()? != 0 { Ok(Some(Stat::read(r)?)) } else { Ok(None) }
}

/// Reads the trailing AuxiliaryBufferSize + AuxiliaryBuffer and returns the buffer.
pub fn read_aux<'a>(r: &mut Reader<'a>) -> WireResult<&'a [u8]> {
    let n = r.u32()? as usize;
    r.bytes(n)
}

/// Writes the trailing empty auxiliary buffer.
pub fn write_empty_aux(w: &mut Writer) {
    w.u32(0);
}

/// Response body that starts `StatusCode(0) ErrorCode(code)`.
fn ok_body(code: u32) -> Writer {
    let mut w = Writer::new();
    w.u32(0).u32(code);
    w
}

/// Bind request body: (flags, state, aux).
pub fn parse_bind(body: &[u8]) -> WireResult<(u32, Option<Stat>)> {
    let mut r = Reader::new(body);
    let flags = r.u32()?;
    let state = read_opt_stat(&mut r)?;
    read_aux(&mut r)?;
    Ok((flags, state))
}

pub fn bind_response(guid: &Uuid) -> Vec<u8> {
    let mut w = ok_body(ec::SUCCESS);
    w.guid(guid);
    write_empty_aux(&mut w);
    w.into_vec()
}

/// Bind refused with `NspiStatus.AccessDenied`.
pub fn bind_refusal(guid: &Uuid) -> Vec<u8> {
    let mut w = ok_body(0x8007_0005);
    w.guid(guid);
    write_empty_aux(&mut w);
    w.into_vec()
}

pub fn parse_unbind(body: &[u8]) -> WireResult<()> {
    let mut r = Reader::new(body);
    r.u32()?;
    read_aux(&mut r)?;
    Ok(())
}

pub fn unbind_response() -> Vec<u8> {
    let mut w = ok_body(UNBIND_SUCCESS);
    write_empty_aux(&mut w);
    w.into_vec()
}

/// GetMailboxUrl / GetAddressBookUrl request: the DN is a null-terminated Unicode string.
pub fn parse_url_request(body: &[u8]) -> WireResult<String> {
    let mut r = Reader::new(body);
    r.u32()?;
    let dn = r.utf16z()?;
    read_aux(&mut r)?;
    Ok(dn)
}

/// Builds the response for GetMailboxUrl (`path` = `/mapi/emsmdb/`) or GetAddressBookUrl (`/mapi/nspi/`).
pub fn url_response(hostname: &str, path: &str, id: &MailboxIdentity) -> Vec<u8> {
    let domain = id.address.rsplit_once('@').map_or("", |(_, d)| d);
    let url = format!("https://{hostname}{path}?MailboxId={}@{domain}", id.mailbox_guid);
    let mut w = ok_body(ec::SUCCESS);
    w.utf16z(&url);
    write_empty_aux(&mut w);
    w.into_vec()
}

/// Does `dn` name this user (or a server-qualified form of it)? Used to decide whether to answer for it.
pub fn dn_is_ours(dn: &str, id: &MailboxIdentity) -> bool {
    let dn = dn.to_ascii_lowercase();
    let own = id.legacy_dn.to_ascii_lowercase();
    dn == own || dn.ends_with(&own)
}

/// Properties returned when the client does not name any (a typical address-book column set).
pub fn default_tags() -> Vec<PropTag> {
    vec![
        tags::DISPLAY_NAME,
        tags::ENTRYID,
        tags::ADDRTYPE,
        tags::EMAIL_ADDRESS,
        tags::SMTP_ADDRESS,
        tags::OBJECT_TYPE,
        tags::DISPLAY_TYPE,
        tags::ACCOUNT,
    ]
}

/// A property of the user's directory object.
pub fn user_property(id: &MailboxIdentity, mid: u32, cpid: u32, tag: PropTag) -> Cell {
    let alias = id.address.split('@').next().unwrap_or(&id.address).to_owned();
    let v = match tag.id() {
        0x3001 | 0x3A20 => PropValue::Unicode(id.display_name.clone()),
        0x0FFF | 0x6619 => PropValue::Binary(address_book_entry_id(&id.legacy_dn)),
        0x3002 => PropValue::Unicode("EX".into()),
        0x3003 => PropValue::Unicode(id.legacy_dn.clone()),
        0x39FE | 0x403E => PropValue::Unicode(id.address.clone()),
        0x3A00 => PropValue::Unicode(alias),
        0x0FFE => PropValue::I32(6),            // MAPI_MAILUSER
        0x3900 => PropValue::I32(0),            // DT_MAILUSER
        0x3905 => PropValue::I32(0x4000_0000), // DT_MAILUSER | DTE_FLAG_ACL_CAPABLE
        0x300B => {
            let mut k = b"EX:".to_vec();
            k.extend_from_slice(id.legacy_dn.to_ascii_uppercase().as_bytes());
            k.push(0);
            PropValue::Binary(k)
        }
        0x0FF6 => PropValue::Binary(mid.to_le_bytes().to_vec()),
        0x3A0F => PropValue::Unicode(alias), // PidTagMessageHandlingSystemCommonName
        0x39FF => PropValue::Unicode(alias),
        0x0FF8 => PropValue::Binary(crate::ids::PROVIDER_UID_ADDRESS_BOOK.to_vec()),
        // PidTagSendInternetEncoding: 0 on the lab.
        0x3A71 => PropValue::I32(0),
        0x8C6D => PropValue::Binary(id.mailbox_guid.to_bytes_le().to_vec()), // PidTagAddressBookObjectGuid
        // msExchMailboxGuid (mapi id 0x8C73): the lab's OAB lists it for every mailbox record
        0x8C73 => PropValue::Binary(id.mailbox_guid.to_bytes_le().to_vec()),
        _ => return Cell::not_found(),
    };
    finish_cell(v, tag, cpid)
}

/// Converts a directory value to the type the client asked for (Unicode to String8 on request).
pub fn finish_cell(v: PropValue, tag: PropTag, cpid: u32) -> Cell {
    match (&v, tag.ptype()) {
        (PropValue::Unicode(s), pt::STRING8) => Cell::Value(PropValue::Str8(encode_string8(s, cpid))),
        (PropValue::MvUnicode(v), t) if t == (pt::STRING8 | pt::MV) => Cell::Value(PropValue::MvStr8(v.iter().map(|s| encode_string8(s, cpid)).collect())),
        (_, t) if t == v.ptype() || t == pt::UNSPECIFIED => Cell::Value(v),
        _ => Cell::not_found(),
    }
}

/// Does `name` identify the user (display name, address, alias, DN; case-insensitive, optional `SMTP:`)?
pub fn name_matches(name: &str, id: &MailboxIdentity) -> bool {
    let n = name.trim();
    let n = n.strip_prefix("SMTP:").or_else(|| n.strip_prefix("smtp:")).unwrap_or(n);
    let alias = id.address.split('@').next().unwrap_or(&id.address);
    !n.is_empty()
        && [id.display_name.as_str(), id.address.as_str(), alias, id.legacy_dn.as_str()]
            .iter()
            .any(|c| c.eq_ignore_ascii_case(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> MailboxIdentity {
        MailboxIdentity::new(3, "alice@example.test", "Alice Example", "mail.example.test")
    }

    fn utf16z_bytes(s: &str) -> Vec<u8> {
        let mut w = Writer::new();
        w.utf16z(s);
        w.into_vec()
    }

    #[test]
    fn stat_roundtrip_is_36_bytes() {
        let s = Stat { current_rec: 0x10, delta: -3, code_page: 1252, ..Default::default() };
        let mut w = Writer::new();
        s.write(&mut w);
        assert_eq!(w.len(), Stat::LEN);
        assert_eq!(Stat::read(&mut Reader::new(w.as_slice())).unwrap(), s);
    }

    #[test]
    fn bind_and_unbind_bodies() {
        // No state, empty aux.
        let (flags, state) = parse_bind(&[0x20, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!((flags, state), (0x20, None));
        // With state.
        let mut b = vec![0, 0, 0, 0, 1];
        b.extend_from_slice(&[0; 36]);
        b.extend_from_slice(&[0; 4]);
        assert!(parse_bind(&b).unwrap().1.is_some());
        // Truncated state and aux longer than the body are errors.
        assert!(parse_bind(&b[..20]).is_err());
        assert!(parse_bind(&[0, 0, 0, 0, 0, 0xFF, 0xFF, 0, 0]).is_err());
        let g = server_guid("mail.example.test");
        let resp = bind_response(&g);
        assert_eq!(&resp[..8], &[0; 8]);
        assert_eq!(Reader::new(&resp[8..24]).guid().unwrap(), g);
        assert_eq!(&resp[24..], &[0; 4]);
        assert_eq!(unbind_response(), [0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        assert!(parse_unbind(&[0; 8]).is_ok());
        assert!(parse_unbind(&[0; 7]).is_err());
    }

    #[test]
    fn url_requests_and_responses() {
        let mut body = vec![0, 0, 0, 0];
        body.extend(utf16z_bytes("/o=First Organization/cn=Servers/cn=x"));
        body.extend_from_slice(&[0; 4]);
        assert_eq!(parse_url_request(&body).unwrap(), "/o=First Organization/cn=Servers/cn=x");
        let resp = url_response("mail.example.test", "/mapi/emsmdb/", &id());
        let mut r = Reader::new(&resp);
        assert_eq!((r.u32().unwrap(), r.u32().unwrap()), (0, 0));
        let url = r.utf16z().unwrap();
        assert_eq!(url, format!("https://mail.example.test/mapi/emsmdb/?MailboxId={}@example.test", id().mailbox_guid));
        assert_eq!(r.u32().unwrap(), 0);
        assert!(r.is_empty());
        assert!(parse_url_request(&[0, 0, 0, 0, b'a', 0]).is_err());
    }

    #[test]
    fn mids_are_above_the_reserved_range() {
        assert!(mid_for_account(0) >= MIN_MID);
        assert!(mid_for_account(-5) >= MIN_MID);
        assert!(mid_for_account(i64::MAX) >= MIN_MID);
        assert_ne!(mid_for_account(1), mid_for_account(2));
    }
}
