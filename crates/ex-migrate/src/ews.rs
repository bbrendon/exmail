//! EWS client: SOAP envelope, throttling back-off and the **read-only operation allowlist**.
//!
//! Every request goes through [`EwsClient::call`], which takes an [`Op`]. `Op` lists the operations the
//! migration may use; none of them modifies the source mailbox, and there is no way to name another one.
//! (`GetItem`, `SyncFolderItems`, `GetAttachment` ... do not even change read state.)

use crate::{
    transport::{Transport, TransportError},
    xml::{self, Node, esc},
};
use hyper::StatusCode;
use std::{sync::Arc, time::Duration};

pub const NS_M: &str = "http://schemas.microsoft.com/exchange/services/2006/messages";
pub const NS_T: &str = "http://schemas.microsoft.com/exchange/services/2006/types";
const NS_S: &str = "http://schemas.xmlsoap.org/soap/envelope/";

/// The operations the tool is allowed to send. All of them are reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    GetFolder,
    FindFolder,
    SyncFolderHierarchy,
    SyncFolderItems,
    GetItem,
    FindItem,
    GetAttachment,
    ResolveNames,
    GetUserOofSettings,
    GetInboxRules,
    GetUserConfiguration,
    GetServerTimeZones,
    ExpandDL,
    GetDelegate,
}

impl Op {
    pub const ALL: [Op; 14] = [
        Op::GetFolder,
        Op::FindFolder,
        Op::SyncFolderHierarchy,
        Op::SyncFolderItems,
        Op::GetItem,
        Op::FindItem,
        Op::GetAttachment,
        Op::ResolveNames,
        Op::GetUserOofSettings,
        Op::GetInboxRules,
        Op::GetUserConfiguration,
        Op::GetServerTimeZones,
        Op::ExpandDL,
        Op::GetDelegate,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Op::GetFolder => "GetFolder",
            Op::FindFolder => "FindFolder",
            Op::SyncFolderHierarchy => "SyncFolderHierarchy",
            Op::SyncFolderItems => "SyncFolderItems",
            Op::GetItem => "GetItem",
            Op::FindItem => "FindItem",
            Op::GetAttachment => "GetAttachment",
            Op::ResolveNames => "ResolveNames",
            Op::GetUserOofSettings => "GetUserOofSettings",
            Op::GetInboxRules => "GetInboxRules",
            Op::GetUserConfiguration => "GetUserConfiguration",
            Op::GetServerTimeZones => "GetServerTimeZones",
            Op::ExpandDL => "ExpandDL",
            Op::GetDelegate => "GetDelegate",
        }
    }

    /// The SOAP body element: the OOF operation's request element carries a `Request` suffix on the wire.
    fn request_element(self) -> &'static str {
        match self {
            Op::GetUserOofSettings => "GetUserOofSettingsRequest",
            other => other.name(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EwsError {
    #[error(transparent)]
    Transport(#[from] TransportError),
    /// SOAP fault or whole-request failure.
    #[error("EWS fault {code}: {text}")]
    Fault { code: String, text: String },
    /// One response message reported an error.
    #[error("{op} failed: {code}: {text}")]
    Response { op: &'static str, code: String, text: String },
    #[error("unexpected HTTP status {0}")]
    Status(u16),
    #[error("unparseable response: {0}")]
    Parse(String),
}

impl EwsError {
    /// The EWS response code, when the server named one.
    pub fn code(&self) -> Option<&str> {
        match self {
            EwsError::Fault { code, .. } | EwsError::Response { code, .. } => Some(code),
            _ => None,
        }
    }
    pub fn is_not_found(&self) -> bool {
        matches!(self.code(), Some("ErrorItemNotFound" | "ErrorFolderNotFound" | "ErrorAttachmentNotFound"))
    }
    /// Hints for the errors every first-time admin hits.
    pub fn hint(&self) -> Option<&'static str> {
        match self.code()? {
            "ErrorImpersonateUserDenied" | "ErrorImpersonationDenied" | "ErrorImpersonationFailed" => {
                Some("the admin account lacks the ApplicationImpersonation role: New-ManagementRoleAssignment -Role ApplicationImpersonation -User <admin>")
            }
            "ErrorNonExistentMailbox" => Some("the mailbox does not exist on the source server (check the address)"),
            // The account's
            // default public folder mailbox is used unless the request names one (`X-PublicFolderMailbox`).
            "ErrorNoPublicFolderReplicaAvailable" => Some("the account has no public folder mailbox to read: give --pf-mailbox-guid (and --pf-mailbox) of the public folder mailbox"),
            "ErrorAccessDenied" => Some("access denied: the account may not open this mailbox (impersonation role missing, or wrong user)"),
            _ => None,
        }
    }
}

pub type EwsResult<T> = Result<T, EwsError>;

#[derive(Debug, Clone)]
pub struct Throttle {
    /// Pause between requests (a polite client on a busy production server).
    pub min_interval: Duration,
    /// How many times a busy / transient answer is retried before giving up.
    pub max_retries: u32,
    /// Upper bound for one back-off sleep.
    pub max_backoff: Duration,
}

impl Default for Throttle {
    fn default() -> Self {
        // Exchange's own throttling asks for waits of up to a few minutes (BackOffMilliseconds); 15 minutes leaves room
        // for a longer request without coming back early.
        Self { min_interval: Duration::ZERO, max_retries: 8, max_backoff: Duration::from_secs(900) }
    }
}

/// A client bound to one mailbox (impersonated or logged-in) over a shared transport.
#[derive(Clone)]
pub struct EwsClient {
    transport: Arc<Transport>,
    impersonate: Option<String>,
    throttle: Throttle,
    last_request: Arc<tokio::sync::Mutex<Option<tokio::time::Instant>>>,
    /// Requests sent (diagnostics, tests).
    pub requests: Arc<std::sync::atomic::AtomicU64>,
}

impl EwsClient {
    pub fn new(transport: Arc<Transport>, impersonate: Option<String>, throttle: Throttle) -> Self {
        Self { transport, impersonate, throttle, last_request: Default::default(), requests: Default::default() }
    }

    /// The same transport, impersonating another mailbox.
    pub fn for_mailbox(&self, impersonate: Option<String>) -> Self {
        Self { impersonate, ..self.clone() }
    }

    pub fn impersonating(&self) -> Option<&str> {
        self.impersonate.as_deref()
    }

    fn envelope(&self, op: Op, attrs: &str, inner: &str) -> Vec<u8> {
        let imp = match &self.impersonate {
            Some(a) => format!(
                "<t:ExchangeImpersonation><t:ConnectingSID><t:PrimarySmtpAddress>{}</t:PrimarySmtpAddress></t:ConnectingSID></t:ExchangeImpersonation>",
                esc(a)
            ),
            None => String::new(),
        };
        let el = op.request_element();
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><s:Envelope xmlns:s=\"{NS_S}\" xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\">\
             <s:Header><t:RequestServerVersion Version=\"Exchange2016\"/>{imp}</s:Header>\
             <s:Body><m:{el}{attrs}>{inner}</m:{el}></s:Body></s:Envelope>"
        )
        .into_bytes()
    }

    /// `GET` below the EWS URL (`/s/GetUserPhoto?...`): the one EWS read that is not a SOAP operation.
    pub async fn get(&self, suffix: &str) -> EwsResult<crate::transport::Response> {
        self.pace().await;
        self.requests.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(self.transport.get(suffix).await?)
    }

    /// Sends `op` and returns its response element (`<m:{Op}Response>`). Retries throttling answers.
    pub async fn call(&self, op: Op, attrs: &str, inner: &str) -> EwsResult<Node> {
        let body = self.envelope(op, attrs, inner);
        let mut attempt = 0u32;
        loop {
            self.pace().await;
            self.requests.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let resp = self.transport.post(body.clone()).await?;
            let busy: Option<Duration> = match resp.status {
                StatusCode::OK | StatusCode::INTERNAL_SERVER_ERROR | StatusCode::BAD_REQUEST => None,
                StatusCode::SERVICE_UNAVAILABLE | StatusCode::TOO_MANY_REQUESTS => {
                    let ra = resp.headers.get(hyper::header::RETRY_AFTER).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok());
                    Some(Duration::from_secs(ra.unwrap_or(5 << attempt.min(6))))
                }
                StatusCode::UNAUTHORIZED => return Err(TransportError::Auth.into()),
                s => return Err(EwsError::Status(s.as_u16())),
            };
            if let Some(wait) = busy {
                self.back_off(&mut attempt, Some(wait), "HTTP busy").await?;
                continue;
            }
            let doc = xml::parse(&resp.body).map_err(|e| {
                if resp.status == StatusCode::BAD_REQUEST { EwsError::Status(400) } else { EwsError::Parse(e) }
            })?;
            let Some(body_el) = doc.c("Body") else { return Err(EwsError::Parse("no SOAP body".into())) };
            if let Some(fault) = body_el.c("Fault") {
                let code = fault.find("ResponseCode").map(|n| n.trimmed().to_owned()).or_else(|| fault.c("faultcode").map(|n| n.trimmed().rsplit(':').next().unwrap_or("").to_owned())).unwrap_or_default();
                let text = fault.c("faultstring").map(|n| n.trimmed().to_owned()).unwrap_or_default();
                if code == "ErrorServerBusy" {
                    self.back_off(&mut attempt, backoff_of(fault), "ErrorServerBusy").await?;
                    continue;
                }
                return Err(EwsError::Fault { code, text });
            }
            let Some(resp_el) = body_el.children.first() else { return Err(EwsError::Parse("empty SOAP body".into())) };
            // A busy / transient answer inside the messages.
            if let Some(msg) = messages(resp_el).into_iter().find(|m| matches!(m.text_of("ResponseCode"), Some("ErrorServerBusy" | "ErrorInternalServerTransientError" | "ErrorTimeoutExpired" | "ErrorMailboxStoreUnavailable" | "ErrorConnectionFailed"))) {
                let code = msg.text_of("ResponseCode").unwrap_or("").to_owned();
                if attempt < self.throttle.max_retries {
                    self.back_off(&mut attempt, backoff_of(msg), &code).await?;
                    continue;
                }
            }
            return Ok(resp_el.clone());
        }
    }

    async fn back_off(&self, attempt: &mut u32, hint: Option<Duration>, why: &str) -> EwsResult<()> {
        *attempt += 1;
        if *attempt > self.throttle.max_retries {
            return Err(EwsError::Fault { code: "ErrorServerBusy".into(), text: format!("server still busy after {} retries ({why})", self.throttle.max_retries) });
        }
        let wait = backoff_wait(hint, *attempt, self.throttle.max_backoff);
        // A human line and a countdown in the status line (a log line when no progress display runs).
        let _announced = crate::progress::announce_wait(wait, why, *attempt);
        tokio::time::sleep(wait).await;
        Ok(())
    }

    async fn pace(&self) {
        if self.throttle.min_interval.is_zero() {
            return;
        }
        let mut last = self.last_request.lock().await;
        if let Some(t) = *last {
            let next = t + self.throttle.min_interval;
            if next > tokio::time::Instant::now() {
                tokio::time::sleep_until(next).await;
            }
        }
        *last = Some(tokio::time::Instant::now());
    }
}

/// How long to wait: what the server asked for (`BackOffMilliseconds`), else an exponential delay; at least a second
/// and at most `max`.
fn backoff_wait(hint: Option<Duration>, attempt: u32, max: Duration) -> Duration {
    hint.unwrap_or_else(|| Duration::from_secs(2u64 << attempt.min(6))).clamp(Duration::from_secs(1), max)
}

/// `BackOffMilliseconds` from a throttling answer's `MessageXml`.
fn backoff_of(n: &Node) -> Option<Duration> {
    let mut vals = Vec::new();
    n.find_all("Value", &mut vals);
    vals.into_iter().find(|v| v.attr("Name") == Some("BackOffMilliseconds")).and_then(|v| v.trimmed().parse::<u64>().ok()).map(Duration::from_millis)
}

/// The response messages (children of `ResponseMessages`, or the element itself for single-message responses).
pub fn messages(resp: &Node) -> Vec<&Node> {
    match resp.c("ResponseMessages") {
        Some(rm) => rm.children.iter().collect(),
        None if resp.attr("ResponseClass").is_some() => vec![resp],
        None => Vec::new(),
    }
}

/// `Ok(())` for `Success` / `Warning` messages, otherwise the error.
pub fn check(op: Op, msg: &Node) -> EwsResult<()> {
    if msg.attr("ResponseClass") == Some("Error") {
        return Err(EwsError::Response {
            op: op.name(),
            code: msg.text_of("ResponseCode").unwrap_or("Unknown").to_owned(),
            text: msg.text_of("MessageText").unwrap_or_default().to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_only_contains_reads() {
        // Nothing that creates, changes, moves, deletes or sends can be named.
        for op in Op::ALL {
            let n = op.name();
            assert!(
                n.starts_with("Get") || n.starts_with("Find") || n.starts_with("Sync") || n == "ResolveNames" || n == "ExpandDL",
                "{n} does not look read-only"
            );
            for bad in ["Create", "Update", "Delete", "Move", "Copy", "Send", "Set", "Empty", "Mark", "Subscribe", "Upload", "Apply", "Archive"] {
                assert!(!n.starts_with(bad), "{n}");
            }
        }
        // No duplicate wire elements.
        let mut els: Vec<_> = Op::ALL.iter().map(|o| o.request_element()).collect();
        els.sort();
        els.dedup();
        assert_eq!(els.len(), Op::ALL.len());
    }

    #[test]
    fn envelope_names_the_operation_and_impersonation() {
        let t = Arc::new(
            Transport::new(crate::transport::TransportConfig {
                url: "http://127.0.0.1:1/EWS/Exchange.asmx".into(),
                auth: Default::default(),
                creds: crate::transport::Credentials { user: "u".into(), password: "p".into() },
                insecure: false,
                ca_file: None,
                timeout: Duration::from_secs(1),
            })
            .unwrap(),
        );
        let c = EwsClient::new(t, Some("a&b@x.test".into()), Throttle::default());
        let e = String::from_utf8(c.envelope(Op::GetUserOofSettings, "", "<t:Mailbox/>")).unwrap();
        assert!(e.contains("<m:GetUserOofSettingsRequest><t:Mailbox/></m:GetUserOofSettingsRequest>"));
        assert!(e.contains("<t:PrimarySmtpAddress>a&amp;b@x.test</t:PrimarySmtpAddress>"));
        let e = String::from_utf8(c.for_mailbox(None).envelope(Op::GetItem, " X=\"1\"", "")).unwrap();
        assert!(e.contains("<m:GetItem X=\"1\"></m:GetItem>") && !e.contains("Impersonation"));
    }

    #[test]
    fn the_wait_follows_the_servers_hint_within_bounds() {
        let max = Duration::from_secs(900);
        assert_eq!(backoff_wait(Some(Duration::from_millis(299_984)), 1, max), Duration::from_millis(299_984));
        assert_eq!(backoff_wait(Some(Duration::from_millis(10)), 1, max), Duration::from_secs(1));
        assert_eq!(backoff_wait(Some(Duration::from_secs(3600)), 1, max), max);
        assert_eq!(backoff_wait(None, 1, max), Duration::from_secs(4));
        assert_eq!(backoff_wait(None, 30, max), Duration::from_secs(128));
    }

    #[test]
    fn backoff_hint_is_read() {
        let n = xml::parse(br#"<m:R xmlns:m="x" xmlns:t="y"><m:MessageXml><t:Value Name="BackOffMilliseconds">1500</t:Value></m:MessageXml></m:R>"#).unwrap();
        assert_eq!(backoff_of(&n), Some(Duration::from_millis(1500)));
    }
}
