//! Request context, reply types and small element-building helpers shared by all commands.

use crate::{db, db::EasDb, http::Query};
use axum::http::StatusCode;
use ex_http::AppState;
use ex_store::Account;
use ex_wbxml::{Element, Tag};

/// Everything a command handler needs.
pub struct Ctx {
    pub state: AppState,
    pub db: EasDb,
    pub dev: db::Dev,
    pub account: Account,
    /// Protocol version as `major*10+minor`, e.g. 141.
    pub version: u16,
    pub query: Query,
    #[allow(dead_code)]
    pub user_agent: Option<String>,
    #[allow(dead_code)]
    pub raw_len: usize,
    /// `MS-ASAcceptMultiPart: T` - ItemOperations may answer in the multipart form.
    pub accept_multipart: bool,
    /// The device is in quarantine (or device discovery): Sync, GetItemEstimate and Ping see no server changes.
    // Its own commands are refused too: see `sync::quarantine_block` and `itemops`.
    pub quarantined: bool,
    /// `X-MS-PolicyKey` (or the binary query's policy key).
    pub header_policy_key: Option<u32>,
}

impl Ctx {
    pub fn store(&self) -> &ex_store::Store {
        &self.state.store
    }
    pub fn aid(&self) -> i64 {
        self.account.id
    }
}

/// A successful command result.
pub enum Reply {
    Xml(Element),
    /// HTTP 200 without a body (SendMail success).
    Empty,
    Binary(Vec<u8>, String),
}

/// A failed command: an HTTP status plus the EAS status code Exchange attaches to it.
///
/// `AirSyncResponse.SetErrorResponse` decides at the end whether the failure travels as a bare HTTP error or
/// as `HTTP 200` with `<Command><Status>n</Status></Command>` (see [`Fail::in_body`]); handlers only name
/// both values, exactly like `new AirSyncPermanentException(httpStatus, statusCode)`.
#[derive(Debug)]
pub struct Fail {
    pub http: StatusCode,
    /// `StatusCode.None` (0) when Exchange raises the error without an EAS status.
    pub eas: u16,
}

pub type Res = Result<Reply, Fail>;

impl Fail {
    /// `StatusCode.None`: always a bare HTTP error.
    pub const fn http(http: StatusCode) -> Fail {
        Fail { http, eas: 0 }
    }
    pub const fn new(http: StatusCode, eas: u16) -> Fail {
        Fail { http, eas }
    }
    /// HTTP 400 with status 101 (`First140Error`), what a null request root produces.
    pub const BAD_REQUEST: Fail = Fail { http: StatusCode::BAD_REQUEST, eas: 101 };
    /// HTTP 500 without an EAS status.
    pub const SERVER_ERROR: Fail = Fail::http(StatusCode::INTERNAL_SERVER_ERROR);

    /// Whether Exchange puts this status in the response body (HTTP 200) for the protocol version and command.
    pub fn in_body(&self, version: u16, has_xml_root: bool) -> bool {
        let s = self.eas;
        let by_version = match version {
            v if v < 140 => s < 101,
            140 => s <= 163,
            141 => s <= 177,
            160 => s <= 184,
            _ => true,
        };
        s != 0 && by_version && has_xml_root && self.http.as_u16() != 441 && self.http.as_u16() != 451
    }
}

impl From<sqlx::Error> for Fail {
    fn from(e: sqlx::Error) -> Self {
        tracing::error!(error = %e, "ActiveSync state database error");
        Fail::SERVER_ERROR
    }
}

impl From<ex_store::Error> for Fail {
    fn from(e: ex_store::Error) -> Self {
        match e {
            ex_store::Error::NotFound => Fail::http(StatusCode::NOT_FOUND),
            other => {
                tracing::error!(error = %other, "store error");
                Fail::SERVER_ERROR
            }
        }
    }
}

/// The request root element, or the reply Exchange gives without one: no document at all is HTTP 400 with
/// status 101; a document with another root is the command's own validation-error reply (`invalid`).
pub fn take_root(body: Option<Element>, tag: Tag, invalid: impl FnOnce() -> Reply) -> Result<Element, Res> {
    match body {
        None => Err(Err(Fail::BAD_REQUEST)),
        Some(e) if e.tag == tag => Ok(e),
        Some(_) => Err(Ok(invalid())),
    }
}

/// `<Root><Status>n</Status></Root>` with the status tag of the command's own page.
pub fn status_only(root: Tag, status: Tag, n: i64) -> Reply {
    Reply::Xml(Element::new(root).with(Element::text(status, n)))
}

/// A folder-command SyncKey and whether the previous key may be accepted as the recovery key.
/// A `{GUID}n` key (the `}` neither first nor last) is read after the last `}` and turns recovery off.
pub fn parse_folder_key(s: &str) -> Option<(i64, bool)> {
    let (text, allow) = match s.rfind('}') {
        Some(i) if i > 0 && i < s.len() - 1 => (&s[i + 1..], false),
        _ => (s, true),
    };
    let v: i64 = text.trim().parse().ok()?;
    (0..=u32::MAX as i64).contains(&v).then_some((v, allow))
}

/// Formats an `Email` date: `2026-12-03T10:00:00.000Z`.
pub fn email_date(t: chrono::DateTime<chrono::Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%S.000Z").to_string()
}

/// Formats a punctuated EAS date (`AirSyncDateFormat.Punctuate`: Tasks, Contacts, Notes, Email): `2026-12-03T10:00:00.000Z`.
pub fn punct_date(t: chrono::DateTime<chrono::Utc>) -> String {
    email_date(t)
}

/// Formats a compact EAS date: `20261203T100000Z`.
pub fn compact_date(t: chrono::DateTime<chrono::Utc>) -> String {
    t.format("%Y%m%dT%H%M%SZ").to_string()
}

/// Parses `20261203T100000Z` or an ISO 8601 date-time.
pub fn parse_date(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::{NaiveDateTime, TimeZone, Utc};
    let s = s.trim();
    if let Ok(n) = NaiveDateTime::parse_from_str(s, "%Y%m%dT%H%M%SZ") {
        return Some(Utc.from_utc_datetime(&n));
    }
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(d.with_timezone(&Utc));
    }
    NaiveDateTime::parse_from_str(s.trim_end_matches('Z'), "%Y-%m-%dT%H:%M:%S%.f").ok().map(|n| Utc.from_utc_datetime(&n))
}

/// A random non-zero 32-bit value (policy keys).
pub fn random_nonzero() -> u32 {
    loop {
        let v: u32 = rand::random();
        if v != 0 {
            return v;
        }
    }
}

/// `int.Parse(s, InvariantCulture)`: `NumberStyles.Integer` (surrounding white space, a sign), 32 bit.
pub(crate) fn dotnet_int(s: &str) -> Option<i32> {
    let t = s.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    if t.is_empty() || !t.bytes().skip(1).all(|b| b.is_ascii_digit()) || !t.bytes().next().is_some_and(|b| b.is_ascii_digit() || b == b'+' || b == b'-') {
        return None;
    }
    t.parse().ok()
}

/// Why a `Range` option is refused.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RangeError {
    /// Not `digits-digits`: the request schema's refusal (the command's status 2; lab: a GAL `Range` of `abc`).
    Schema,
    /// Digits that do not fit an `int`: `int.Parse` throws OverflowException, which nothing catches (HTTP 500).
    Overflow,
}

/// A `Range` option (attachment Fetch, mailbox and GAL Search): `s.Split('-')`, then `int.Parse` of the first two
/// pieces. Text that is not `digits-digits` never gets that far (assumed to be the request schema's pattern, as the lab
/// answers a GAL `Range` of `abc` with status 2); digits past `int.MaxValue` are an OverflowException.
pub(crate) fn dotnet_range(s: &str) -> Result<(i32, i32), RangeError> {
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let (a, b) = s.split_once('-').filter(|(a, b)| digits(a) && digits(b)).ok_or(RangeError::Schema)?;
    let int = |p: &str| p.parse::<i32>().map_err(|_| RangeError::Overflow);
    Ok((int(a)?, int(b)?))
}
