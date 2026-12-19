//! HTTP-level helpers: query-string forms (plain and the base64 "binary" form), headers, responses.

use axum::{
    body::Body,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::Response,
};
use base64::Engine;
use ex_wbxml::Tag;

pub const SERVER_VERSION: &str = "15.2";
/// What Exchange 15.2.2562.57 advertises (analysis/11-activesync.md 1.3).
pub const PROTOCOL_VERSIONS: &str = "2.0,2.1,2.5,12.0,12.1,14.0,14.1,16.0,16.1";
pub const PROTOCOL_COMMANDS: &str = "Sync,SendMail,SmartForward,SmartReply,GetAttachment,GetHierarchy,CreateCollection,DeleteCollection,MoveCollection,FolderSync,FolderCreate,FolderDelete,FolderUpdate,MoveItems,GetItemEstimate,MeetingResponse,Search,Settings,Ping,ItemOperations,Provision,ResolveRecipients,ValidateCert,Find";
pub const WBXML: &str = "application/vnd.ms-sync.wbxml";

/// Protocol versions this crate implements (all of 12.0 .. 16.1 as integers `major*10+minor`).
pub const IMPLEMENTED: [u16; 6] = [120, 121, 140, 141, 160, 161];

/// Parses a `MS-ASProtocolVersion` value into `major*10+minor`; only the strings Exchange knows are accepted.
pub fn parse_version(s: &str) -> Option<u16> {
    Some(match s.trim() {
        "1.0" => 10,
        "2.0" => 20,
        "2.1" => 21,
        "2.5" => 25,
        "12.0" => 120,
        "12.1" => 121,
        "14.0" => 140,
        "14.1" => 141,
        "16.0" => 160,
        "16.1" => 161,
        _ => return None,
    })
}

/// Commands, as named in the `Cmd` query parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    Sync,
    SendMail,
    SmartForward,
    SmartReply,
    GetAttachment,
    FolderSync,
    FolderCreate,
    FolderDelete,
    FolderUpdate,
    MoveItems,
    GetItemEstimate,
    MeetingResponse,
    Search,
    Settings,
    Ping,
    ItemOperations,
    Provision,
    ResolveRecipients,
    ValidateCert,
    Find,
    /// Known to Exchange but not implemented here (GetHierarchy, CreateCollection, ...).
    Legacy,
}

impl Cmd {
    pub fn parse(name: &str) -> Option<Cmd> {
        Some(match name.to_ascii_lowercase().as_str() {
            "sync" => Cmd::Sync,
            "sendmail" => Cmd::SendMail,
            "smartforward" => Cmd::SmartForward,
            "smartreply" => Cmd::SmartReply,
            "getattachment" => Cmd::GetAttachment,
            "foldersync" => Cmd::FolderSync,
            "foldercreate" => Cmd::FolderCreate,
            "folderdelete" => Cmd::FolderDelete,
            "folderupdate" => Cmd::FolderUpdate,
            "moveitems" => Cmd::MoveItems,
            "getitemestimate" => Cmd::GetItemEstimate,
            "meetingresponse" => Cmd::MeetingResponse,
            "search" => Cmd::Search,
            "settings" => Cmd::Settings,
            "ping" => Cmd::Ping,
            "itemoperations" => Cmd::ItemOperations,
            "provision" => Cmd::Provision,
            "resolverecipients" => Cmd::ResolveRecipients,
            "validatecert" => Cmd::ValidateCert,
            "find" => Cmd::Find,
            "gethierarchy" | "createcollection" | "deletecollection" | "movecollection" | "proxylogin"
            | "registernotification" => Cmd::Legacy,
            _ => return None,
        })
    }

    /// Binary-query command codes (MS-ASHTTP 2.2.1.1.1.1.1).
    fn from_code(code: u8) -> Option<Cmd> {
        Some(match code {
            0 => Cmd::Sync,
            1 => Cmd::SendMail,
            2 => Cmd::SmartForward,
            3 => Cmd::SmartReply,
            4 => Cmd::GetAttachment,
            9 => Cmd::FolderSync,
            10 => Cmd::FolderCreate,
            11 => Cmd::FolderDelete,
            12 => Cmd::FolderUpdate,
            13 => Cmd::MoveItems,
            14 => Cmd::GetItemEstimate,
            15 => Cmd::MeetingResponse,
            16 => Cmd::Search,
            17 => Cmd::Settings,
            18 => Cmd::Ping,
            19 => Cmd::ItemOperations,
            20 => Cmd::Provision,
            21 => Cmd::ResolveRecipients,
            22 => Cmd::ValidateCert,
            23 => Cmd::Find,
            5..=8 => Cmd::Legacy,
            _ => return None,
        })
    }
}

impl Cmd {
    /// The root element and `Status` tag of the command's XML, `None` for commands without one.
    pub fn root(self) -> Option<(Tag, Tag)> {
        use ex_wbxml::tags::{
            airsync, composemail, folderhierarchy as fh, getitemestimate, itemoperations, meetingresponse, move_, ping,
            provision, resolverecipients, search, settings, validatecert,
        };
        Some(match self {
            Cmd::Sync => (airsync::SYNC, airsync::STATUS),
            Cmd::GetItemEstimate => (getitemestimate::GET_ITEM_ESTIMATE, getitemestimate::STATUS),
            Cmd::FolderSync => (fh::FOLDER_SYNC, fh::STATUS),
            Cmd::FolderCreate => (fh::FOLDER_CREATE, fh::STATUS),
            Cmd::FolderUpdate => (fh::FOLDER_UPDATE, fh::STATUS),
            Cmd::FolderDelete => (fh::FOLDER_DELETE, fh::STATUS),
            Cmd::MoveItems => (move_::MOVE_ITEMS, move_::STATUS),
            Cmd::MeetingResponse => (meetingresponse::MEETING_RESPONSE, meetingresponse::STATUS),
            Cmd::SendMail => (composemail::SEND_MAIL, composemail::STATUS),
            Cmd::SmartReply => (composemail::SMART_REPLY, composemail::STATUS),
            Cmd::SmartForward => (composemail::SMART_FORWARD, composemail::STATUS),
            Cmd::Search => (search::SEARCH, search::STATUS),
            Cmd::Settings => (settings::SETTINGS, settings::STATUS),
            Cmd::Ping => (ping::PING, ping::STATUS),
            Cmd::ItemOperations => (itemoperations::ITEM_OPERATIONS, itemoperations::STATUS),
            Cmd::Provision => (provision::PROVISION, provision::STATUS),
            Cmd::ResolveRecipients => (resolverecipients::RESOLVE_RECIPIENTS, resolverecipients::STATUS),
            Cmd::ValidateCert => (validatecert::VALIDATE_CERT, validatecert::STATUS),
            Cmd::GetAttachment | Cmd::Find | Cmd::Legacy => return None,
        })
    }
}

/// Everything the request line carries, from either query form.
#[derive(Debug, Default, Clone)]
pub struct Query {
    pub cmd: Option<String>,
    pub cmd_parsed: Option<Cmd>,
    pub device_id: String,
    pub device_type: String,
    pub user: Option<String>,
    /// Protocol version / policy key when the binary form carried them.
    pub version: Option<u16>,
    pub policy_key: Option<u32>,
    /// The request line was in the base64 form (`binary`), and it could not be decoded (`binary_invalid`).
    pub binary: bool,
    pub binary_invalid: bool,
    pub save_in_sent: bool,
    pub collection_id: Option<String>,
    pub item_id: Option<String>,
    pub attachment_name: Option<String>,
    pub long_id: Option<String>,
    pub parent_id: Option<String>,
    pub occurrence: Option<String>,
}

pub fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let h = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
                match h {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

fn percent_decode_str(s: &str) -> String {
    String::from_utf8_lossy(&percent_decode(s)).into_owned()
}

impl Query {
    /// Parses the raw query string (plain `Cmd=...&User=...` form or the base64 binary form).
    pub fn parse(raw: &str) -> Query {
        let lower = raw.to_ascii_lowercase();
        let looks_plain = lower.starts_with("cmd=") || lower.contains("&cmd=") || lower.contains("deviceid=") || lower.is_empty();
        if !looks_plain {
            // Lab: a request line that is neither form, or a malformed base64 one, is a bare 400.
            return Query::parse_binary(raw).unwrap_or(Query { binary: true, binary_invalid: true, ..Query::default() });
        }
        let mut q = Query::default();
        for pair in raw.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let v = percent_decode_str(v);
            match k.to_ascii_lowercase().as_str() {
                "cmd" => {
                    q.cmd_parsed = Cmd::parse(&v);
                    q.cmd = Some(v);
                }
                "user" => q.user = Some(v),
                "deviceid" => q.device_id = v,
                "devicetype" => q.device_type = v,
                "saveinsent" => q.save_in_sent = v.eq_ignore_ascii_case("t"),
                "collectionid" => q.collection_id = Some(v),
                "itemid" => q.item_id = Some(v),
                "attachmentname" => q.attachment_name = Some(v),
                "longid" => q.long_id = Some(v),
                "parentid" => q.parent_id = Some(v),
                "occurrence" => q.occurrence = Some(v),
                _ => {}
            }
        }
        q
    }

    /// MS-ASHTTP 2.2.1.1.1.1: `[version][command][locale:2][devid len][devid][policy len][policy][devtype len][devtype]`
    /// followed by `{tag, length, value}` records (0 AttachmentName, 1 CollectionId, 2 CollectionName, 3 ItemId,
    /// 4 LongId, 5 ParentId, 6 Occurrence, 7 Options, 8 User). `None` for anything the lab answers with a bare 400:
    /// an unknown command, an empty device id, a policy key that is not 4 bytes, an unknown tag, a truncated record.
    fn parse_binary(raw: &str) -> Option<Query> {
        let decoded = percent_decode(raw);
        let text = std::str::from_utf8(&decoded).ok()?.trim();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(text)
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(text.trim_end_matches('=')))
            .ok()?;
        let mut r = bytes.as_slice();
        let take = |r: &mut &[u8], n: usize| -> Option<Vec<u8>> {
            if r.len() < n {
                return None;
            }
            let (a, b) = r.split_at(n);
            *r = b;
            Some(a.to_vec())
        };
        let head = take(&mut r, 4)?;
        let (version, code) = (head[0], head[1]);
        let n = take(&mut r, 1)?[0] as usize;
        let dev = take(&mut r, n)?;
        let n = take(&mut r, 1)?[0] as usize;
        let policy = take(&mut r, n)?;
        let n = take(&mut r, 1)?[0] as usize;
        let dtype = take(&mut r, n)?;
        if dev.is_empty() || !matches!(policy.len(), 0 | 4) {
            return None;
        }
        let mut q = Query { version: Some(u16::from(version)), cmd_parsed: Some(Cmd::from_code(code)?), binary: true, ..Query::default() };
        q.cmd = Some(format!("{code}"));
        // Device ids are opaque bytes in this form; use them as text when they are plain, else as hex.
        q.device_id = match std::str::from_utf8(&dev) {
            Ok(s) if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric()) => s.to_owned(),
            _ => dev.iter().map(|b| format!("{b:02X}")).collect(),
        };
        q.device_type = String::from_utf8_lossy(&dtype).into_owned();
        if policy.len() == 4 {
            let k = u32::from_le_bytes([policy[0], policy[1], policy[2], policy[3]]);
            q.policy_key = Some(k);
        }
        while !r.is_empty() {
            let tag = take(&mut r, 1)?[0];
            let len = take(&mut r, 1)?[0] as usize;
            let val = take(&mut r, len)?;
            let s = String::from_utf8_lossy(&val).into_owned();
            match tag {
                0 => q.attachment_name = Some(s),
                1 => q.collection_id = Some(s),
                2 => {}
                3 => q.item_id = Some(s),
                4 => q.long_id = Some(s),
                5 => q.parent_id = Some(s),
                6 => q.occurrence = Some(s),
                7 => q.save_in_sent = val.first().is_some_and(|b| b & 1 != 0),
                8 => q.user = Some(s),
                _ => return None,
            }
        }
        Some(q)
    }

    /// `DeviceId`: 1..32 alphanumeric characters.
    pub fn device_id_valid(&self) -> bool {
        (1..=32).contains(&self.device_id.chars().count()) && self.device_id.chars().all(char::is_alphanumeric)
    }

    /// `DeviceType`: 1..32 characters, no `-`.
    pub fn device_type_valid(&self) -> bool {
        (1..=32).contains(&self.device_type.chars().count()) && !self.device_type.contains('-')
    }
}

pub fn content_type_is(headers: &HeaderMap, wanted: &str) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case(wanted))
}

fn hv(s: &str) -> HeaderValue {
    HeaderValue::from_str(s).unwrap_or_else(|_| HeaderValue::from_static(""))
}

/// Whether the request's `Accept-Encoding` allows a gzip answer (a `q=0` for gzip does not).
pub fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers.get_all(header::ACCEPT_ENCODING).iter().filter_map(|v| v.to_str().ok()).any(|v| {
        v.split(',').any(|part| {
            let mut params = part.trim().split(';');
            let name = params.next().unwrap_or("").trim();
            name.eq_ignore_ascii_case("gzip") && !params.any(|p| p.trim().replace(' ', "").eq_ignore_ascii_case("q=0"))
        })
    })
}

/// IIS dynamic compression, which Exchange setup enables for `*/*` (Management.Metabase.Gzip.SetIisGzipMimeTypes):
/// a successful answer with a body is gzip-compressed when the client accepts it. The lab's ActiveSync answers carry
/// `Content-Encoding: gzip` and the compressed length; they carry no `Vary`.
pub async fn gzip_response(r: Response, limit: usize) -> Response {
    use axum::body::HttpBody;
    // Every answer here is built from an in-memory buffer, so the exact size is known; a body above the limit (an
    // attachment) is sent as is rather than dropped.
    if r.body().size_hint().exact().is_none_or(|n| n > limit as u64) {
        return r;
    }
    let (mut parts, body) = r.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, limit).await else {
        return Response::from_parts(parts, Body::empty());
    };
    if bytes.is_empty() {
        return Response::from_parts(parts, Body::from(bytes));
    }
    use std::io::Write;
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let zipped = enc.write_all(&bytes).and_then(|()| enc.finish());
    match zipped {
        Ok(z) => {
            parts.headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
            parts.headers.remove(header::CONTENT_LENGTH);
            Response::from_parts(parts, Body::from(z))
        }
        Err(_) => Response::from_parts(parts, Body::from(bytes)),
    }
}

/// The version/command advertisement Exchange adds after a hierarchy sync that starts from key 0
/// (`SendServerUpgradeHeaderInitialFolderSync`): `X-MS-RP`, `MS-ASProtocolVersions`, `MS-ASProtocolCommands`.
pub fn add_upgrade_headers(r: &mut Response) {
    let h = r.headers_mut();
    h.insert(HeaderName::from_static("x-ms-rp"), hv(PROTOCOL_VERSIONS));
    h.insert(HeaderName::from_static("ms-asprotocolversions"), hv(PROTOCOL_VERSIONS));
    h.insert(HeaderName::from_static("ms-asprotocolcommands"), hv(PROTOCOL_COMMANDS));
}

/// `OPTIONS` reply: exactly the headers Exchange sends, no body.
pub fn options_response(request_version: Option<&str>) -> Response {
    let mut r = Response::new(Body::empty());
    let h = r.headers_mut();
    h.insert(HeaderName::from_static("ms-server-activesync"), hv(SERVER_VERSION));
    h.insert(HeaderName::from_static("ms-asprotocolversions"), hv(PROTOCOL_VERSIONS));
    h.insert(HeaderName::from_static("ms-asprotocolcommands"), hv(PROTOCOL_COMMANDS));
    h.insert(HeaderName::from_static("public"), hv("OPTIONS,POST"));
    h.insert(header::ALLOW, hv("OPTIONS,POST"));
    // Live capture: Exchange also labels the empty OPTIONS reply as WBXML and marks it private.
    h.insert(header::CONTENT_TYPE, hv(WBXML));
    h.insert(header::CACHE_CONTROL, hv("private"));
    if request_version.is_some_and(|v| v.trim() == "12.0") {
        h.insert(HeaderName::from_static("ms-asseamlessupgradeversions"), hv("12.1"));
    }
    r
}

/// A bare HTTP error. Live capture: IIS/ASP.NET error pages carry `Cache-Control: private` and an HTML
/// content type, and a 400 or 449 from the handler also names `MS-Server-ActiveSync`; none of the
/// `MS-AS*`/`X-MS-RP` advertisement headers is present.
pub fn error_response(code: StatusCode) -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = code;
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, hv("text/html; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, hv("private"));
    if code == StatusCode::BAD_REQUEST || code.as_u16() == 449 {
        h.insert(HeaderName::from_static("ms-server-activesync"), hv(SERVER_VERSION));
    }
    r
}

/// A 400 the front end writes itself, before any request reaches the back end: the lab's answer to a request line
/// that is not the plain query form and does not decode as the binary form (only `Content-Type` survives there; no
/// `Cache-Control` and no `MS-Server-ActiveSync`).
pub fn front_end_error(code: StatusCode) -> Response {
    // HTTP.sys's own error page (the 411 page of analysis/live/http-activesync.txt has this shape).
    let body = b"<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01//EN\"\"http://www.w3.org/TR/html4/strict.dtd\">\r\n\
<HTML><HEAD><TITLE>Bad Request</TITLE>\r\n\
<META HTTP-EQUIV=\"Content-Type\" Content=\"text/html; charset=us-ascii\"></HEAD>\r\n\
<BODY><h2>Bad Request - Invalid URL</h2>\r\n<hr><p>HTTP Error 400. The request URL is invalid.</p>\r\n\
</BODY></HTML>\r\n";
    let mut r = Response::new(Body::from(body.to_vec()));
    *r.status_mut() = code;
    r.headers_mut().insert(header::CONTENT_TYPE, hv("text/html; charset=us-ascii"));
    r
}

/// `Cache-Control` and the server version, which the lab adds to 12.0 answers.
pub fn add_legacy_headers(r: &mut Response) {
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, hv("private"));
    h.insert(HeaderName::from_static("ms-server-activesync"), hv(SERVER_VERSION));
}

/// A command response: `Content-Type` only (live capture of 14.1 and 16.1 replies).
pub fn wbxml_response(bytes: Vec<u8>) -> Response {
    let mut r = Response::new(Body::from(bytes));
    r.headers_mut().insert(header::CONTENT_TYPE, hv(WBXML));
    r
}

/// An answer with no body (a null Sync, SendMail): the lab still names the WBXML content type.
pub fn empty_ok() -> Response {
    let mut r = Response::new(Body::empty());
    r.headers_mut().insert(header::CONTENT_TYPE, hv(WBXML));
    r
}

pub fn binary_response(bytes: Vec<u8>, content_type: &str) -> Response {
    let mut r = Response::new(Body::from(bytes));
    r.headers_mut().insert(header::CONTENT_TYPE, hv(content_type));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_query() {
        let q = Query::parse("Cmd=Sync&User=bob%40example.com&DeviceId=ABC123&DeviceType=iPhone");
        assert_eq!(q.cmd_parsed, Some(Cmd::Sync));
        assert_eq!(q.user.as_deref(), Some("bob@example.com"));
        assert!(q.device_id_valid() && q.device_type_valid());
        assert!(!Query::parse("cmd=Sync&DeviceId=a-b&DeviceType=x").device_id_valid());
        assert!(!Query::parse("cmd=Sync&DeviceId=a&DeviceType=x-y").device_type_valid());
        assert!(!Query::parse("cmd=Sync").device_id_valid());
    }

    #[test]
    fn binary_query() {
        // version 14.1, FolderSync (9), locale 0x0409, device "ABC", policy key 0x01020304, type "iPhone"
        let mut b = vec![141, 9, 0x09, 0x04, 3];
        b.extend_from_slice(b"ABC");
        b.push(4);
        b.extend_from_slice(&[4, 3, 2, 1]);
        b.push(6);
        b.extend_from_slice(b"iPhone");
        b.extend_from_slice(&[1, 1, b'5']); // CollectionId 5
        b.extend_from_slice(&[7, 1, 1]); // Options: SaveInSent (MS-ASHTTP tag 7, bit 0)
        let enc = base64::engine::general_purpose::STANDARD.encode(&b);
        let q = Query::parse(&enc);
        assert_eq!(q.cmd_parsed, Some(Cmd::FolderSync));
        assert_eq!(q.version, Some(141));
        assert_eq!(q.device_id, "ABC");
        assert_eq!(q.device_type, "iPhone");
        assert_eq!(q.policy_key, Some(0x01020304));
        assert_eq!(q.collection_id.as_deref(), Some("5"));
        assert!(q.save_in_sent);
        // Same thing, percent-encoded as it travels in a URL.
        let q2 = Query::parse(&enc.replace('=', "%3D").replace('+', "%2B").replace('/', "%2F"));
        assert_eq!(q2.cmd_parsed, Some(Cmd::FolderSync));
    }

    #[test]
    fn versions() {
        assert_eq!(parse_version("14.1"), Some(141));
        assert_eq!(parse_version("16.0"), Some(160));
        assert_eq!(parse_version("x"), None);
        // Exchange only knows ten strings.
        assert_eq!(parse_version("2.5"), Some(25));
        assert_eq!(parse_version("1.0"), Some(10));
        assert_eq!(parse_version("15.0"), None);
        assert_eq!(parse_version("14"), None);
        assert_eq!(parse_version("14.10"), None);
    }
}
