//! SPF, DKIM and DMARC checks of anonymous mail on port 25, off unless `Set-AntiPhishPolicy` enables them: Exchange
//! on-premises has none of this. The result goes into one `Authentication-Results` header (RFC 8601); the policy also says
//! what a DMARC failure leads to. See `docs/dmarc.md`.
//!
//! The Sender ID agent (`crate::antispam`) is Exchange's own SPF check, of another identity (the PRA), and is not touched.
//!
//! Everything here is chosen by whoever sends the message, name servers of the domains they name included. Three rules
//! follow. Every lookup has its own time limit, so that a slow name server costs only the result it belongs to: were there
//! one limit for all, a sender could turn a failure into a temporary error with a slow domain of his own. A temporary error
//! does not lift a policy that is known (see [`Dmarc::denies`]), as a sender can cause one in the author's own domain too.
//! And every value of the message is quoted before it is written into a header.
//!
//! The programs that read a message disagree about malformed headers: what is a field, where its name ends, which text is an
//! address. A check that reads it one way protects nobody who reads it another way. So a field's name is read as the most
//! lenient of them would ([`field_name`]), the authors are those that any of them finds, and what they read differently
//! counts against the message. All of this costs time that grows with the message, so it runs off the threads that serve the
//! other connections ([`off_thread`]), over a bounded number of things.

use crate::{antispam, delivery, mime, transport_rules};
use ex_core::config::Dns;
use ex_http::AppState;
pub use ex_store::antiphish::AntiPhishPolicy;
use ex_store::antiphish::DmarcAction;
use hickory_resolver::proto::op::ResponseCode;
use mail_auth::{
    AuthenticatedMessage, DkimOutput, DkimResult, DmarcResult, DnsCache, DnsError, Error, MessageAuthenticator, NoCache, Parameters,
    ResolverCache, SpfOutput, SpfResult, TxtRecord,
    dkim::{DkimError, DomainKey, Signature, VerifySignature},
    dmarc::{DmarcRecord, Policy, Psd, verify::DmarcParameters},
    dns::ToFqdn,
    spf::verify::SpfParameters,
};
use std::{
    borrow::Borrow,
    collections::HashMap,
    future::Future,
    hash::Hash,
    net::IpAddr,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    task::Poll,
    time::{Duration, Instant},
};

/// Limit of the SPF evaluation and of the lookup of each DKIM key; these run side by side.
const IDENTITY_TIME: Duration = Duration::from_secs(10);
/// Limit of each of the two steps of the DMARC evaluation, the policy and then the alignment. The author domains are
/// evaluated side by side, after the identities.
const POLICY_TIME: Duration = Duration::from_secs(8);
/// Limit of each lookup of [`inherited`], which run side by side between those two steps when the policy could not be read:
/// 31 seconds in all.
const ANCESTOR_TIME: Duration = Duration::from_secs(5);
/// Names a search for a policy may ask (RFC 9989 section 4.10).
const MAX_WALK: usize = 8;
/// Author domains that are evaluated. Real mail has one; a message with more than this is treated like one that fails a
/// `reject` policy, as the domains beyond the limit would go unchecked otherwise.
const MAX_AUTHOR_DOMAINS: usize = 5;
/// DKIM results written into the header (the library verifies no more than 16 signatures).
const MAX_DKIM_RESULTS: usize = 16;
/// Fields a header may have for its signatures to be verified, and names one signature may cover: a verifier looks for each
/// name among all the fields. Real mail stays far below both.
const MAX_FIELDS: usize = 1000;
const MAX_SIGNED_NAMES: usize = 250;
/// Longest value of the message that is written into the header, in characters (a domain name has at most 253).
const MAX_VALUE: usize = 255;

const HEADER: &str = "Authentication-Results";

/// The facts about the message to check.
pub struct Message<'a> {
    pub peer: IpAddr,
    pub helo: &'a str,
    pub mail_from: &'a str,
    /// The bytes as they were received: what a DKIM signature covers.
    pub received: Arc<Vec<u8>>,
    /// The message as it is going to be stored, with its `From` headers joined or filled in: the author the reader sees.
    pub stored: &'a [u8],
}

/// What happens to the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Deliver,
    /// Deliver it to Junk Email (see [`junk_stamp`]).
    Junk,
    /// Refuse it with 550 and this text.
    Reject(String),
    /// Ask the sending server to try again later, with 451 and this text.
    Defer(String),
}

/// The outcome of the checks.
#[derive(Debug)]
pub struct Outcome {
    /// The `Authentication-Results` header, `\r\n`-terminated.
    pub header: String,
    pub action: Action,
    /// SPF passed for the domain of the envelope sender: the address is not forged, whatever `From` says.
    pub sender_proven: bool,
}

/// Runs work whose cost is up to the sender on a thread that serves no connection.
async fn off_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(v) => v,
        Err(e) => std::panic::resume_unwind(Box::new(e)),
    }
}

// ------------------------------------------------------------------------------------------------------ the fields

/// The name of a header field (its first line up to the colon), lower case; `None` when there is none.
///
/// The readers in this server and in the mail clients disagree about what may stand around a name: blanks, a no-break space, a
/// vertical tab or other control characters, bytes that are no text. Whatever one of them passes over is passed over here.
fn field_name(field: &[u8]) -> Option<String> {
    let line = field.split(|&b| b == b'\n').next().unwrap_or_default();
    let colon = line.iter().position(|&b| b == b':')?;
    let name = String::from_utf8_lossy(&line[..colon]).trim_matches(|c: char| !c.is_ascii_graphic()).to_ascii_lowercase();
    (!name.is_empty()).then_some(name)
}

/// The unfolded values of the fields with this (lower-case) name.
fn field_values(raw: &[u8], name: &str) -> Vec<String> {
    let (end, _) = mime::header_block(raw);
    let fields = delivery::split_fields(&raw[..end]).into_iter().filter(|f| field_name(f).is_some_and(|n| n == name));
    fields
        .map(|f| {
            let text = String::from_utf8_lossy(f);
            let value = text.split_once(':').map_or("", |(_, v)| v);
            value.split('\n').map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
        })
        .collect()
}

// ------------------------------------------------------------------------------------------------------------ DNS

/// The authenticator for this `[dns]` section, shared process-wide like [`crate::dns::resolver`]: its resolver caches the
/// answers, so repeated senders cost no queries.
fn authenticator(dns: &Dns) -> Result<MessageAuthenticator, String> {
    static CACHE: OnceLock<Mutex<HashMap<String, MessageAuthenticator>>> = OnceLock::new();
    let key = crate::dns::section_key(dns);
    let mut map = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(a) = map.get(&key) {
        return Ok(a.clone());
    }
    let (config, opts) = crate::dns::resolver_parts(dns)?;
    let a = MessageAuthenticator::new(config, opts).map_err(|e| format!("building the DNS resolver: {e}"))?;
    map.insert(key, a.clone());
    Ok(a)
}

/// The error the library reads as "temporary".
fn temporary() -> Error {
    Error::Dns(DnsError::Resolver("no answer in time".into()))
}

/// TXT records looked up beforehand, handed to the library as its cache.
#[derive(Default)]
struct Answers {
    /// By name, lower case with a trailing dot.
    found: HashMap<Box<str>, TxtRecord>,
    /// Whether every other name has no record. Otherwise the library asks for it.
    complete: bool,
}

fn no_record() -> TxtRecord {
    TxtRecord::Error(Error::Dns(DnsError::InvalidRecordType))
}

impl ResolverCache<Box<str>, TxtRecord> for Answers {
    fn get<Q>(&self, name: &Q) -> Option<TxtRecord>
    where
        Box<str>: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.found.get(name).cloned().or_else(|| self.complete.then(no_record))
    }
    fn remove<Q>(&self, _: &Q) -> Option<TxtRecord>
    where
        Box<str>: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        None
    }
    fn insert(&self, _: Box<str>, _: TxtRecord, _: Instant) {}
}

impl DnsCache for Answers {
    type Txt = Answers;
    type Mx = NoCache;
    type Ipv4 = NoCache;
    type Ipv6 = NoCache;
    type Ptr = NoCache;
    fn txt(&self) -> Option<&Answers> {
        Some(self)
    }
    fn mx(&self) -> Option<&NoCache> {
        None
    }
    fn ipv4(&self) -> Option<&NoCache> {
        None
    }
    fn ipv6(&self) -> Option<&NoCache> {
        None
    }
    fn ptr(&self) -> Option<&NoCache> {
        None
    }
}

/// Runs the futures side by side and returns their results in order.
async fn all<T>(futures: Vec<impl Future<Output = T> + Send>) -> Vec<T> {
    let mut running: Vec<Pin<Box<_>>> = futures.into_iter().map(Box::pin).collect();
    let mut done: Vec<Option<T>> = running.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut waiting = false;
        for (f, d) in running.iter_mut().zip(done.iter_mut()) {
            if d.is_none() {
                match f.as_mut().poll(cx) {
                    Poll::Ready(v) => *d = Some(v),
                    Poll::Pending => waiting = true,
                }
            }
        }
        if waiting { Poll::Pending } else { Poll::Ready(()) }
    })
    .await;
    done.into_iter().flatten().collect()
}

// --------------------------------------------------------------------------------------------------- SPF and DKIM

/// SPF of the envelope sender's domain, or of the HELO name for the null sender (RFC 7208 section 2.4).
async fn spf(auth: Option<&MessageAuthenticator>, m: &Message<'_>, hostname: &str) -> SpfOutput {
    let params = if m.mail_from.is_empty() {
        SpfParameters::helo(m.peer, m.helo, hostname)
    } else {
        SpfParameters::mail_from(m.peer, m.helo, hostname, m.mail_from)
    };
    let failed = || SpfOutput::new(spf_domain(m).to_owned()).with_result(SpfResult::TempError);
    let Some(auth) = auth else { return failed() };
    tokio::time::timeout(IDENTITY_TIME, auth.check_host(params)).await.unwrap_or_else(|_| failed())
}

/// The domain the SPF check is about.
fn spf_domain<'a>(m: &Message<'a>) -> &'a str {
    if m.mail_from.is_empty() { m.helo } else { delivery::domain_of(m.mail_from) }
}

/// Looks up the keys of the message's signatures. The answers are complete, so the verification itself asks no name server:
/// not for the keys, and not for the reporting (`r=`) and third-party signature (`atps=`) records, which this server has no
/// use for and which would cost lookups at a domain the sender picked.
async fn keys(auth: Option<&MessageAuthenticator>, names: Vec<Box<str>>) -> Answers {
    let lookups = names
        .iter()
        .map(|name| async move {
            let Some(auth) = auth else { return TxtRecord::Error(temporary()) };
            match tokio::time::timeout(IDENTITY_TIME, auth.txt_lookup::<DomainKey>(&**name, None::<&NoCache>)).await {
                Ok(Ok(key)) => TxtRecord::DomainKey(key),
                Ok(Err(e)) => TxtRecord::Error(e),
                Err(_) => TxtRecord::Error(temporary()),
            }
        })
        .collect();
    let found = all(lookups).await;
    Answers { found: names.into_iter().zip(found).collect(), complete: true }
}

/// The message as the verifier takes it, without the signatures that do not count; and the names of the keys of the others.
fn signed_message(received: &[u8]) -> Option<(AuthenticatedMessage<'_>, Vec<Box<str>>)> {
    let mut message = AuthenticatedMessage::parse(received)?;
    let from = from_fields(received, &message);
    message.retain_dkim_signatures(|s| plausible(s, from));
    let mut names: Vec<Box<str>> = vec![];
    for s in message.dkim_signatures() {
        let name: Box<str> = s.header.domain_key().to_fqdn().into();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Some((message, names))
}

/// How many `From` fields the message has; `None` when that depends on who reads it, or when it has too many fields.
///
/// The verifier takes only fields named exactly `From`. One named `From` with something before the colon is not covered by
/// any signature, and the signature shows nothing of it: one that covers a second, absent `From` still verifies with such a
/// field on top. Yet a mail client shows its author.
fn from_fields(received: &[u8], message: &AuthenticatedMessage<'_>) -> Option<usize> {
    let (end, _) = mime::header_block(received);
    let fields = delivery::split_fields(&received[..end]);
    if fields.len() > MAX_FIELDS || message.headers().len() > MAX_FIELDS {
        return None;
    }
    let covered = message.headers().iter().filter(|(n, _)| n.eq_ignore_ascii_case(b"from")).count();
    let lenient = fields.iter().filter(|f| field_name(f).is_some_and(|n| n == "from")).count();
    let head = [&received[..end], b"\r\n"].concat();
    let parsed = mail_parser::MessageParser::new().parse_headers(&head).map_or(0, |m| m.headers().all("From").count());
    (covered == lenient && covered == parsed).then_some(covered)
}

/// The result of a signature, and the signature unless it could not be read.
type Verified = (DkimResult, Option<Signature>);

/// The same as the library takes it.
fn output_of(v: &Verified) -> DkimOutput<'_> {
    let out = DkimOutput::from(v.0.clone());
    match &v.1 {
        Some(s) => out.with_signature(s),
        None => out,
    }
}

/// Verifies the signatures of the message with the keys found. No name server is asked, so this only computes.
async fn dkim(auth: Option<&MessageAuthenticator>, received: Arc<Vec<u8>>, keys: Answers) -> Vec<Verified> {
    let (auth, runtime) = (auth.cloned(), tokio::runtime::Handle::current());
    off_thread(move || {
        let Some((message, _)) = signed_message(&received) else { return vec![] };
        let Some(auth) = auth else {
            return message.dkim_signatures().iter().map(|s| (DkimResult::TempError(temporary()), Some(s.header.clone()))).collect();
        };
        let out = runtime.block_on(auth.verify_dkim(Parameters::new(&message).with_cache(&keys)));
        // The library replaces the result of a verified signature with that of its `atps=` lookup, which the answers of
        // `keys` refuse: such an output stands for a signature that did verify.
        let result = |o: &DkimOutput<'_>| if o.is_atps() && o.signature().is_some() { DkimResult::Pass } else { o.result().clone() };
        // The signatures that could be read come first: headers that only look like one must not crowd them out.
        let (read, unread): (Vec<_>, Vec<_>) = out.iter().partition(|o| o.signature().is_some());
        read.into_iter().chain(unread).take(MAX_DKIM_RESULTS).map(|o| (result(o), o.signature().cloned())).collect()
    })
    .await
}

/// Whether a signature is worth verifying in a message with this number of `From` headers (see [`from_fields`]).
///
/// It has to cover them all: a signature over fewer still verifies when somebody puts another author on top of a genuine
/// message (RFC 6376 section 8.15). And a domain below a name such as `_domainkey` or `_atps` is no mail domain; refusing it
/// also keeps the keys apart from the other records the verifier asks [`keys`] for.
fn plausible(s: &Signature, from_headers: Option<usize>) -> Result<(), DkimError> {
    let Some(from_headers) = from_headers else { return Err(DkimError::FromNotSigned) };
    if s.h.len() > MAX_SIGNED_NAMES {
        return Err(DkimError::UnsupportedVersion);
    }
    if s.h.iter().filter(|h| h.eq_ignore_ascii_case("from")).count() < from_headers {
        return Err(DkimError::FromNotSigned);
    }
    if s.d.split('.').any(|l| l.starts_with('_')) || s.s.trim_end_matches('.').eq_ignore_ascii_case("_report") {
        return Err(DkimError::UnsupportedVersion);
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------- DMARC

/// The authors of a message.
#[derive(Debug, Default, PartialEq, Eq)]
struct Authors {
    /// Their domains, lower case, each once; no more than one beyond [`MAX_AUTHOR_DOMAINS`].
    domains: Vec<String>,
    /// There is also an author without a domain to check, or one that readers would not agree about. A client shows it like
    /// any other.
    unusable: bool,
    /// There was an address, be it one without a domain.
    any: bool,
}

/// Whether a text can be taken for an address: it has an `@`, or a character that looks like one.
fn has_at(s: &str) -> bool {
    s.contains(['@', '\u{ff20}', '\u{fe6b}'])
}

/// An address list without its comments, and whether it is well-formed: everything that is opened is closed again, backslashes
/// are only where they have a meaning, no comment is in the middle of a word (`a@evil.test(b).bank.test`), an entry without
/// angle brackets has only one `@`, in quotes or not, and one with them has its address inside and nothing behind
/// (`ceo@bank.test<>x@evil.test`).
fn uncommented(list: &str) -> (String, bool) {
    let (mut quote, mut angle, mut comment, mut escaped, mut ok) = (false, false, 0u32, false, true);
    let mut out = String::with_capacity(list.len());
    let word = |c: Option<char>| c.is_some_and(|c| !c.is_whitespace() && !"<>,;()".contains(c));
    // Whether a comment that has just ended was right behind a word.
    let mut behind = false;
    let (mut ats, mut bracketed) = (0, false);
    // The number of `@` before the bracket that is open.
    let mut before = 0;
    for c in list.chars() {
        if comment == 0 {
            ok &= !(behind && word(Some(c)));
            behind &= c == '(';
        }
        let inside = comment > 0;
        ok &= inside || !bracketed || angle || c.is_whitespace() || matches!(c, '(' | ',' | ';');
        match c {
            _ if escaped => escaped = false,
            '\\' if quote || inside => escaped = true,
            '\\' => ok = false,
            '"' if !inside => quote = !quote,
            '(' if !quote => {
                behind |= !inside && word(out.chars().next_back());
                comment += 1;
            }
            ')' if inside => comment -= 1,
            ')' if !quote => ok = false,
            '<' | '>' if !quote && !inside => {
                ok &= angle != (c == '<');
                angle = c == '<';
                if angle {
                    before = ats;
                } else {
                    ok &= ats > before;
                }
                bracketed = true;
            }
            '@' if !inside => ats += 1,
            ',' | ';' if !quote && !inside && !angle => {
                ok &= bracketed || ats < 2;
                (ats, bracketed) = (0, false);
            }
            _ => {}
        }
        if !inside && comment == 0 {
            out.push(c);
        }
    }
    ok &= bracketed || ats < 2;
    (out, ok && !quote && !angle && comment == 0)
}

impl Authors {
    /// Nothing that is added can change what happens to the message any more.
    fn settled(&self) -> bool {
        self.unusable || self.domains.len() > MAX_AUTHOR_DOMAINS
    }

    /// Adds an address. An address literal (`a@[192.0.2.1]`) names a host and no domain. There can be no policy for it and it
    /// shows nobody's domain, so it is passed over.
    fn add(&mut self, address: &str) {
        if self.settled() {
            return;
        }
        self.any = true;
        // Two of them: a route, or two addresses run together. Readers differ in which part they show.
        let Some((_, domain)) = address.split_once('@').filter(|(_, d)| !d.contains('@')) else {
            self.unusable = true;
            return;
        };
        // What a sloppy sender leaves around an address (`'a@x.test'`) is not part of the name. White space inside is not
        // taken out: `ceo@bank.test .evil.test` is shown as it is, and the name it would make is not the one shown.
        let domain = domain.trim().trim_end_matches(['.', '>', '\'', '"', ')']).to_lowercase();
        if is_address_literal(&domain) {
            return;
        }
        // Whether it is a whole domain name is for the library to say (see `dmarc_of`).
        let valid = |c: char| if c.is_ascii() { c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') } else { !c.is_control() && !c.is_whitespace() };
        if domain.is_empty() || !domain.chars().all(valid) {
            self.unusable = true;
        } else if !self.domains.contains(&domain) {
            self.domains.push(domain);
        }
    }

    /// Whether every domain that follows an `@` in a text is among those found.
    fn covers(&self, text: &str) -> bool {
        let ends = |c: char| c.is_whitespace() || "<>,;:()\"".contains(c);
        text.split('@').skip(1).all(|rest| {
            let rest = rest.trim_start();
            let domain = rest.split(ends).next().unwrap_or_default().trim_end_matches(['.', '\'']).to_lowercase();
            is_address_literal(&domain) || self.domains.contains(&domain)
        })
    }

    /// Adds the mailboxes of the headers with this name, as each address parser of this server reads them.
    ///
    /// What is left are texts that show an address without being one: an entry of which a reader finds only a name
    /// (`"ceo@bank.test" <>`, an encoded word), and malformed lists (see [`uncommented`]), where one reader ends a domain and
    /// another goes on (`a@evil.test\.bank.test`). The addresses in those have to be among the ones found.
    fn add_header(&mut self, head: &[u8], parsed: Option<&mail_parser::Message<'_>>, name: &str) {
        let values = field_values(head, name);
        for a in values.iter().flat_map(|v| mime::addresses_in(v)) {
            self.add(&a);
        }
        let mut names = vec![];
        let lists = parsed.into_iter().flat_map(|m| m.headers().all(name)).filter_map(|h| h.value().as_address());
        for item in lists.flat_map(|l| l.iter()) {
            if self.settled() {
                return;
            }
            let members = match item {
                mail_parser::Address::Mailbox(m) => vec![m],
                mail_parser::Address::Group(g) => {
                    names.extend(g.name());
                    g.mailboxes().collect()
                }
            };
            for m in members {
                match m.address() {
                    Some(a) if a.contains('@') => self.add(a),
                    a => names.extend(a.into_iter().chain(m.name())),
                }
            }
        }
        let vague = |n: &str| has_at(&n.replace('@', "")) || !self.covers(n);
        self.unusable = self.unusable
            || !self.any && values.iter().any(|v| has_at(v))
            || names.into_iter().any(vague)
            || values.iter().any(|v| {
                let (plain, ok) = uncommented(v);
                !ok && !(self.covers(v) && self.covers(&plain))
            });
    }
}

/// The authors of the message as it is stored: all the mailboxes of the `From` headers.
///
/// When those are empty or without any `@` (`undisclosed:;`, `root`) it is `Sender`, and then the envelope sender. That is
/// whom the server itself takes such a message to be from (`mime::patch_received` writes the envelope sender into `From` when
/// there is no other sender header, `junk::sender_of` and `Return-Path` use it in any case). `Reply-To`, `Errors-To` and the
/// `Resent-` headers, which keep that `From` out, are not authors: no client shows them as the sender. With the null sender
/// nobody is left.
fn authors(raw: &[u8], envelope_sender: &str) -> Authors {
    let (end, _) = mime::header_block(raw);
    let head = [&raw[..end], b"\r\n"].concat();
    let parsed = mail_parser::MessageParser::new().parse_headers(&head);
    let mut out = Authors::default();
    for name in ["from", "sender"] {
        if !out.any && !out.unusable {
            out.add_header(&head, parsed.as_ref(), name);
        }
    }
    if !out.any && !out.unusable && !envelope_sender.is_empty() {
        out.add(envelope_sender);
    }
    out
}

/// Whether this lower-case domain part is an IP address in brackets (RFC 5321 section 4.1.3). Other text in brackets is not:
/// `ceo@[bank.test]` would show a domain that is not checked.
fn is_address_literal(domain: &str) -> bool {
    let Some(inner) = domain.strip_prefix('[').and_then(|d| d.strip_suffix(']')) else { return false };
    match inner.strip_prefix("ipv6:") {
        Some(v6) => v6.parse::<std::net::Ipv6Addr>().is_ok(),
        None => inner.parse::<IpAddr>().is_ok(),
    }
}

/// The DMARC result of one author domain, or the one that counts for the message.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Dmarc {
    result: &'static str,
    /// The policy that applies to the domain (`sp=`, `np=` and `t=y` taken into account); `None` without a record.
    policy: Option<Policy>,
    domain: String,
}

impl Dmarc {
    /// Whether nothing passed for a domain with this policy.
    ///
    /// That includes a temporary error, which here means: the policy is known, nothing passed, and something that could have
    /// could not be looked up. The sender can bring that about for a domain that is not his. The reverse zone of his address
    /// (`ptr`, `%{p}`) and his local part (`%{l}`) take part in the evaluation of the author's SPF record, and the domain and
    /// the selector of a signature are his to pick, so also ones in a dead zone below the author's domain.
    ///
    /// When the record of the author's domain cannot be read, the policy is the one it inherits (see [`inherited`]). Without
    /// that either (`None`) there is nothing to apply. A sender has no hand in the servers of a whole organization, and most
    /// domains ask for no action: treating every unknown policy as `reject` would hold up all mail of a domain whose DNS is
    /// out of order, for a rule it probably never made.
    fn denies(&self, p: Policy) -> bool {
        matches!(self.result, "fail" | "temperror") && self.policy == Some(p)
    }

    /// Smaller is worse; the worst result of the author domains is the message's.
    fn rank(&self) -> u8 {
        match self.result {
            "fail" if self.denies(Policy::Reject) => 0,
            _ if self.denies(Policy::Reject) => 1,
            _ if self.denies(Policy::Quarantine) => 2,
            "temperror" => 3,
            "fail" => 4,
            "permerror" => 5,
            "none" => 6,
            _ => 7,
        }
    }
}

/// The identities a message was found to have, for [`verdict`].
struct Identities<'a> {
    dkim: &'a [DkimOutput<'a>],
    spf: &'a SpfOutput,
    spf_domain: &'a str,
}

/// The library's DMARC verdict; `None` when it takes too long. The library declines messages with several authors, so it is
/// given a message with one. The domain of the result is the one looked up (an IDN in its ASCII form), empty when `domain` is
/// no domain name after all: an empty or overlong label, a bad IDN.
async fn verdict(auth: &MessageAuthenticator, domain: &str, ids: &Identities<'_>, answers: &Answers) -> Option<Dmarc> {
    let author = format!("From: a@{domain}\r\n\r\n");
    let Some(message) = AuthenticatedMessage::parse(author.as_bytes()) else {
        return Some(Dmarc { result: "permerror", policy: None, domain: String::new() });
    };
    let params = Parameters::new(DmarcParameters::new(&message, ids.dkim, ids.spf_domain, ids.spf)).with_cache(answers);
    let out = tokio::time::timeout(POLICY_TIME, auth.verify_dmarc(params)).await.ok()?;
    let result = match out.result() {
        DmarcResult::Pass => "pass",
        DmarcResult::Fail(_) => "fail",
        DmarcResult::TempError(_) => "temperror",
        DmarcResult::PermError(_) => "permerror",
        DmarcResult::None => "none",
    };
    Some(Dmarc { result, policy: out.record().map(|_| out.policy()), domain: out.domain().to_owned() })
}

/// The name in the form it is looked up in, `None` when it is no domain name. Asks no name server.
async fn ascii_name(auth: &MessageAuthenticator, domain: &str) -> Option<String> {
    let nothing = Identities { dkim: &[], spf: &SpfOutput::new(String::new()), spf_domain: "" };
    let out = verdict(auth, domain, &nothing, &Answers { complete: true, ..Default::default() }).await?;
    (!out.domain.is_empty()).then_some(out.domain)
}

/// DMARC of one author domain; `None` when it is no domain name.
///
/// The policy is asked for first and alone. How long the alignment takes is up to the sender, who can sign for any number of
/// names below the author's domain, and running out of time there must not lose the policy.
async fn dmarc_of(auth: Option<&MessageAuthenticator>, domain: &str, ids: &Identities<'_>) -> Option<Dmarc> {
    let Some(auth) = auth else { return Some(Dmarc { result: "temperror", policy: None, domain: domain.to_owned() }) };
    let domain = ascii_name(auth, domain).await?;
    let unknown = Dmarc { result: "temperror", policy: None, domain: domain.clone() };
    let nothing = Identities { dkim: &[], spf: &SpfOutput::new(String::new()), spf_domain: "" };
    let ask = Answers::default();
    let policy = match verdict(auth, &domain, &nothing, &ask).await {
        Some(policy) if policy.result != "temperror" => policy,
        _ => return Some(inherited(auth, &domain, ids).await.unwrap_or(unknown)),
    };
    if policy.policy.is_none() {
        return Some(policy); // no record
    }
    // The second look at the record comes from the resolver's cache, unless the record forbids that.
    let known = Dmarc { result: "temperror", ..policy };
    Some(verdict(auth, &domain, ids, &ask).await.filter(|d| d.policy.is_some()).unwrap_or(known))
}

/// The names at which a policy for `domain` is searched, itself first and the top-level domain last (RFC 9989 section 4.10):
/// one label less each time, starting over at seven when there are eight or more.
fn walk(domain: &str) -> Vec<&str> {
    let labels = domain.split('.').count();
    let parents = std::iter::successors(Some(domain), |n| n.split_once('.').map(|(_, rest)| rest));
    parents.enumerate().filter(|(i, _)| *i == 0 || labels - i < MAX_WALK).map(|(_, n)| n).collect()
}

/// DMARC of a domain for which the search for a policy failed; `None` when no policy that applies could be read.
///
/// The library gives up at the first name that does not answer, and it starts at the author's domain. Whoever forges an
/// author picks that name, so he could go around the policy of `bank.test` with `ceo@dead.bank.test`, where the zone `dead`
/// is delegated to servers that are gone. So every name is asked by itself here, side by side, and the library decides again
/// with what was read.
///
/// **Invariant: mail is delivered on a temporary error only if no applicable record at any name was read.** Applicable is, in
/// this order,
/// 1. the record of the author's domain;
/// 2. that of its organizational domain, by the usual rules, as if the names that do not answer had no record;
/// 3. when a public suffix (`psd=y`) is on the way and the organization right below it does not answer: the topmost record
///    below that. The suffix's own is for organizations that have none, which is not known here;
/// 4. the suffix's, when the organization is known to have none.
///
/// A top-level domain takes part only with `psd=y`: it is nobody's organizational domain. (`sp=`, `np=` and `t=y` count as
/// usual.) The unread record may have said otherwise, so the outcome is a temporary error and not a failure.
///
/// What passes still passes, by the alignment rules of the policy that was found. Except for an identity at or below a name
/// that did not answer, unless it is the author's domain itself: whether it belongs to the same organization is unknown.
async fn inherited(auth: &MessageAuthenticator, domain: &str, ids: &Identities<'_>) -> Option<Dmarc> {
    let names = walk(domain);
    let lookups = names.iter().map(|name| async move {
        let asked = auth.txt_lookup::<DmarcRecord>(format!("_dmarc.{name}"), None::<&NoCache>);
        tokio::time::timeout(ANCESTOR_TIME, asked).await.unwrap_or_else(|_| Err(temporary()))
    });
    // `np=` is for names that do not exist. Whether this one does is asked here and not by the library, whose lookup goes to
    // the same silent zone and has no time limit of its own. No answer: unknown, and `sp=` applies.
    let exists = tokio::time::timeout(ANCESTOR_TIME, auth.ipv4_lookup(domain, None::<&NoCache>));
    let (mut records, exists) = tokio::join!(all(lookups.collect()), exists);
    let missing = matches!(exists, Ok(Err(Error::Dns(DnsError::RecordNotFound(ResponseCode::NXDomain)))));

    let is_unread = |r: &mail_auth::Result<Arc<DmarcRecord>>| matches!(r, Err(Error::Dns(DnsError::Resolver(_))));
    let nothing = || Err(Error::Dns(DnsError::InvalidRecordType));
    if let Some(top) = records.last_mut()
        && !top.as_ref().is_ok_and(|r| r.psd == Psd::Yes)
    {
        *top = nothing();
    }
    // The search ends at the first record with `psd=`. The top-level domain does not count as unread: every identity is below
    // it, and without `psd=y` it decides nothing about them.
    let end = records.iter().position(|r| r.as_ref().is_ok_and(|r| r.psd != Psd::Default));
    let asked = names.iter().zip(&records).take(end.unwrap_or(names.len()));
    let unread: Vec<&str> = asked.filter(|(_, r)| is_unread(r)).map(|(n, _)| *n).collect();
    if let Some(i) = end.filter(|&i| records[0].is_err() && records[i].as_ref().is_ok_and(|r| r.psd == Psd::Yes)) {
        // The organization is one label below the suffix. In a name of more than eight labels it may not have been asked.
        let labels = names[i].split('.').count() + 1;
        let known = names[..i].iter().zip(&records).any(|(n, r)| n.split('.').count() == labels && !is_unread(r));
        if !known {
            records[i..].fill_with(nothing);
        }
    }
    let mut answers = Answers::default();
    for (name, record) in names.iter().zip(records) {
        let answer = record.map_or_else(
            |_| no_record(),
            |mut r| {
                let r2 = Arc::make_mut(&mut r);
                if missing { r2.sp = r2.np } else { r2.np = r2.sp }
                TxtRecord::Dmarc(r)
            },
        );
        answers.found.insert(format!("_dmarc.{name}.").into(), answer);
    }

    let mut dkim = vec![];
    for o in ids.dkim.iter().filter(|o| *o.result() == DkimResult::Pass) {
        if let Some(s) = o.signature() && settled(auth, &s.d, domain, &unread).await {
            dkim.push(o.clone());
        }
    }
    let no_spf = SpfOutput::new(String::new());
    let spf = if ids.spf.result() == SpfResult::Pass && settled(auth, ids.spf_domain, domain, &unread).await { ids.spf } else { &no_spf };
    // Two evaluations, as in `dmarc_of`. The first asks no name server.
    let policy = verdict(auth, domain, &Identities { dkim: &[], spf: &no_spf, spf_domain: "" }, &answers).await?;
    policy.policy?;
    let found = verdict(auth, domain, &Identities { dkim: &dkim, spf, spf_domain: ids.spf_domain }, &answers).await;
    let passed = found.is_some_and(|d| d.result == "pass");
    Some(Dmarc { result: if passed { "pass" } else { "temperror" }, ..policy })
}

/// Whether no unread name stands between an identity and the organization of the author (see [`inherited`]).
async fn settled(auth: &MessageAuthenticator, identity: &str, author: &str, unread: &[&str]) -> bool {
    let Some(identity) = ascii_name(auth, identity).await else { return false };
    identity == author || !unread.iter().any(|u| identity.strip_suffix(u).is_some_and(|below| below.is_empty() || below.ends_with('.')))
}

// ----------------------------------------------------------------------------------------------------- the header

/// A value of the message for the header: as it is when it is a token (RFC 2045), else a quoted string. Line breaks and
/// other control characters are left out, so a value cannot end the header or start another one.
fn value(s: &str) -> String {
    let clean: String = s.chars().filter(|c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}')).take(MAX_VALUE).collect();
    if !clean.is_empty() && clean.chars().all(|c| c.is_ascii_graphic() && !r#"()<>@,;:\"/[]?="#.contains(c)) {
        return clean;
    }
    let mut out = String::from("\"");
    for c in clean.chars() {
        if matches!(c, '"' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// The result word of a signature, and why.
fn dkim_words(r: &DkimResult) -> (&'static str, &'static str) {
    let (word, e) = match r {
        DkimResult::Pass => return ("pass", ""),
        DkimResult::None => return ("none", ""),
        // RFC 8601 section 2.7.1: "neutral" is for signatures that cannot be processed. This one was, and the body differs.
        DkimResult::Neutral(e @ Error::Dkim(DkimError::BodyHashMismatch)) => ("fail", e),
        DkimResult::Neutral(e) => ("neutral", e),
        DkimResult::Fail(e) => ("fail", e),
        DkimResult::PermError(e) => ("permerror", e),
        DkimResult::TempError(e) => ("temperror", e),
    };
    let why = match e {
        Error::Dkim(DkimError::BodyHashMismatch) => "body hash did not verify",
        Error::Dkim(DkimError::SignatureExpired) => "signature expired",
        Error::Dkim(DkimError::BodyLengthTag) => "signature with a body length limit",
        Error::Dkim(DkimError::PublicKeyRevoked) => "key revoked",
        Error::Dkim(DkimError::FromNotSigned) => "From is not signed",
        Error::Dkim(DkimError::AuidMismatch) => "i= does not match d=",
        Error::Dns(DnsError::RecordNotFound(_) | DnsError::InvalidRecordType) => "no key for signature",
        Error::Dns(DnsError::Resolver(_)) => "DNS error",
        Error::Crypto(_) if word == "fail" => "signature did not verify",
        _ => "",
    };
    (word, why)
}

fn comment(why: &str) -> String {
    if why.is_empty() { String::new() } else { format!(" ({why})") }
}

fn header(hostname: &str, m: &Message<'_>, spf: &SpfOutput, dkim: &[DkimOutput<'_>], dmarc: &Dmarc) -> String {
    let mut methods = vec![];
    let property = if m.mail_from.is_empty() { "smtp.helo" } else { "smtp.mailfrom" };
    methods.push(format!("spf={} (sender IP is {}) {property}={}", spf.result(), m.peer.to_canonical(), value(spf_domain(m))));
    for o in dkim {
        let (word, why) = dkim_words(o.result());
        let names = o.signature().map(|s| format!(" header.d={} header.s={}", value(&s.d), value(&s.s))).unwrap_or_default();
        methods.push(format!("dkim={word}{}{names}", comment(why)));
    }
    if dkim.is_empty() {
        methods.push("dkim=none (message not signed)".into());
    }
    let policy = dmarc.policy.map(|p| format!("p={p}")).unwrap_or_default();
    let from = if dmarc.domain.is_empty() { String::new() } else { format!(" header.from={}", value(&dmarc.domain)) };
    methods.push(format!("dmarc={}{}{from}", dmarc.result, comment(&policy)));
    format!("{HEADER}: {};\r\n\t{}\r\n", value(hostname), methods.join(";\r\n\t"))
}

/// The authserv-id an `Authentication-Results` value starts with (RFC 8601 section 2.2), after white space and comments.
fn authserv_id(v: &str) -> String {
    let mut it = v.chars().peekable();
    let mut depth = 0u32;
    while let Some(&c) = it.peek() {
        match c {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            '\\' if depth > 0 => {
                it.next();
            }
            _ if depth > 0 || c.is_whitespace() || c.is_control() => {}
            _ => break,
        }
        it.next();
    }
    let mut id = String::new();
    if it.next_if_eq(&'"').is_some() {
        while let Some(c) = it.next() {
            match c {
                '"' => break,
                '\\' => id.extend(it.next()),
                c => id.push(c),
            }
        }
    } else {
        while let Some(c) = it.next_if(|c| !c.is_whitespace() && !c.is_control() && !matches!(c, ';' | '(' | '/' | '"')) {
            id.push(c);
        }
    }
    id.trim().trim_end_matches('.').to_owned()
}

/// Removes the `Authentication-Results` headers a message brings along in this server's name (RFC 8601 section 5): only
/// this server may write those, and a reader trusts them. Those of other servers stay.
///
/// Lines that are no header field go too, with those that continue them. At the start of the message they would continue the
/// header this server puts in front, and some readers take a line that continues none for a field of its own.
pub fn remove_own_results(raw: Vec<u8>, hostname: &str) -> Vec<u8> {
    let own = hostname.trim_end_matches('.');
    let (end, _) = mime::header_block(&raw);
    let stays = |f: &[u8]| {
        let Some(name) = field_name(f).filter(|_| !matches!(f.first(), Some(b' ' | b'\t'))) else { return false };
        let value = f.iter().position(|&b| b == b':').map_or(&[][..], |c| &f[c + 1..]);
        !name.eq_ignore_ascii_case(HEADER) || !authserv_id(&String::from_utf8_lossy(value)).eq_ignore_ascii_case(own)
    };
    let fields = delivery::split_fields(&raw[..end]);
    if fields.iter().all(|f| stays(f)) {
        return raw;
    }
    let mut out = Vec::with_capacity(raw.len());
    for f in fields.into_iter().filter(|f| stays(f)) {
        out.extend_from_slice(f);
    }
    out.extend_from_slice(&raw[end..]);
    out
}

/// Gives the message the SCL that sends it to Junk Email: just above the organization's threshold, so that the mailbox's
/// Junk E-mail rule decides as it does for the anti-spam agents' SCL (safe senders, a disabled rule). A higher SCL stays.
/// The rule runs with or without `[antispam]`; it only acts on an SCL that is there.
pub fn junk_stamp(state: &AppState, stamps: &mut String) {
    let scl = (state.config.antispam.scl_junk_threshold + 1).min(9);
    if transport_rules::scl_of_stamps(stamps).is_none_or(|s| s < scl) {
        transport_rules::set_stamp(stamps, transport_rules::SCL_HEADER, &scl.to_string());
    }
}

/// How often the store is asked for a change another process made.
const REFRESH: Duration = Duration::from_secs(3);

/// Keeps the anti-phish policy of the running server up to date with what `exmail Set-AntiPhishPolicy` writes.
pub async fn follow_policy(store: ex_store::Store) {
    let mut told = None;
    loop {
        match refresh_policy(&store, &mut told).await {
            Some(Ok(text)) => tracing::info!("{text}"),
            Some(Err(text)) => tracing::error!("{text}"),
            None => {}
        }
        tokio::time::sleep(REFRESH).await;
    }
}

/// One look at the stored policy, and what there is to log about it: a fault once, when it appears or becomes another one, and
/// its end. `told` is the fault of the last look.
pub async fn refresh_policy(store: &ex_store::Store, told: &mut Option<String>) -> Option<Result<String, String>> {
    let Err(e) = store.refresh_anti_phish_policy().await else {
        return told.take().map(|_| Ok("the anti-phish policy can be read again".into()));
    };
    let fault = e.to_string();
    if told.as_ref() == Some(&fault) {
        return None;
    }
    *told = Some(fault.clone());
    let now = match (store.anti_phish_policy().await.is_ok(), matches!(e, ex_store::Error::Invalid(_))) {
        (true, true) => "The last known policy stays in force, but after a restart this server accepts no mail from outside until that command is run.",
        (true, false) => "The last known policy stays in force.",
        (false, true) => "This server accepts no mail from outside until that command is run.",
        (false, false) => "This server accepts no mail from outside until the policy can be read.",
    };
    Some(Err(format!("{}. {now}", fault.trim_end_matches('.'))))
}

/// The messages that were put off because the policy is not known. Strangers decide how many there are, so the log gets one
/// line a minute with their number; why the policy is not known is what [`refresh_policy`] says.
pub struct PutOff(std::sync::Mutex<(Option<Instant>, u64)>);

pub static PUT_OFF: PutOff = PutOff::new();

impl PutOff {
    pub const fn new() -> PutOff {
        PutOff(std::sync::Mutex::new((None, 0)))
    }

    /// Counts a message. The text to log, if it is time for one.
    pub fn put_off(&self, now: Instant) -> Option<String> {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.1 += 1;
        if g.0.is_some_and(|last| now.saturating_duration_since(last) < Duration::from_secs(60)) {
            return None;
        }
        let n = std::mem::take(&mut g.1);
        g.0 = Some(now);
        Some(format!("messages from outside put off, because the anti-phish policy is not known: {n}. Get-AntiPhishPolicy says why."))
    }
}

/// Checks a message and decides by `policy` what happens to it. The caller read the policy, once for all it does with the
/// message, so that a cmdlet in between cannot leave it half done.
pub async fn check(state: &AppState, policy: &AntiPhishPolicy, m: &Message<'_>) -> Outcome {
    let config = &state.config;
    let hostname = config.hostname.as_str();
    let auth = authenticator(&config.dns).inspect_err(|e| tracing::warn!(error = %e, "no DNS for the DMARC checks")).ok();
    let auth = auth.as_ref();
    let (received, head, sender) = (m.received.clone(), m.stored[..mime::header_block(m.stored).0].to_vec(), m.mail_from.to_owned());
    let (names, authors) = off_thread(move || (signed_message(&received).map(|(_, names)| names), authors(&head, &sender))).await;
    let (spf, keys) = tokio::join!(spf(auth, m, hostname), keys(auth, names.unwrap_or_default()));
    let verified = dkim(auth, m.received.clone(), keys).await;
    let dkim: Vec<DkimOutput<'_>> = verified.iter().map(output_of).collect();
    let too_many = authors.domains.len() > MAX_AUTHOR_DOMAINS;
    let results = if too_many || authors.unusable {
        None
    } else {
        let ids = Identities { dkim: &dkim, spf: &spf, spf_domain: spf_domain(m) };
        let results = all(authors.domains.iter().map(|d| dmarc_of(auth, d, &ids)).collect()).await;
        results.into_iter().collect::<Option<Vec<_>>>()
    };
    // An author that cannot be checked counts like one that fails a `reject` policy: he would escape his policy otherwise.
    let unchecked = results.is_none();
    let dmarc =
        results.into_iter().flatten().min_by_key(Dmarc::rank).unwrap_or(Dmarc { result: "permerror", policy: None, domain: String::new() });
    let action = if antispam::on_ip_allow_list(state, m.peer) {
        Action::Deliver
    } else {
        let refuse = unchecked || dmarc.denies(Policy::Reject);
        match policy.dmarc_reject_action {
            _ if !policy.honor_dmarc_policy => Action::Deliver,
            DmarcAction::Reject if too_many => Action::Reject("5.7.1 Message refused: too many author domains in the From header".into()),
            DmarcAction::Reject if unchecked => {
                Action::Reject("5.7.1 Message refused: an address in the From header has no valid domain name".into())
            }
            // The sender's server keeps the message and comes back, so real mail is only late.
            DmarcAction::Reject if refuse && dmarc.result == "temperror" => Action::Defer(format!(
                "4.7.1 The DMARC policy of {} cannot be checked now because of a temporary DNS failure, try again later",
                dmarc.domain
            )),
            DmarcAction::Reject if refuse => {
                Action::Reject(format!("5.7.1 Unauthenticated email from {} is not accepted due to the domain's DMARC policy", dmarc.domain))
            }
            _ if refuse || dmarc.denies(Policy::Quarantine) => Action::Junk,
            _ => Action::Deliver,
        }
    };
    let dkim_log: Vec<String> = dkim.iter().map(|o| format!("{} {}", dkim_words(o.result()).0, o.signature().map_or("-".into(), |s| value(&s.d)))).collect();
    let from: Vec<String> = authors.domains.iter().map(|d| value(d)).collect();
    tracing::info!(
        peer = %m.peer, from = ?from, spf = %spf.result(), dkim = ?dkim_log, dmarc = dmarc.result, policy = ?dmarc.policy, action = ?action,
        "SPF, DKIM and DMARC"
    );
    Outcome { header: header(hostname, m, &spf, &dkim, &dmarc), action, sender_proven: !m.mail_from.is_empty() && spf.result() == SpfResult::Pass }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_tokens_or_quoted_strings() {
        assert_eq!(value("mail.example.test"), "mail.example.test");
        assert_eq!(value("a.test;dmarc=pass"), "\"a.test;dmarc=pass\"");
        assert_eq!(value("a\r\nX-Evil: 1"), "\"aX-Evil: 1\"");
        assert_eq!(value("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(value("[192.0.2.1]"), "\"[192.0.2.1]\"");
        assert_eq!(value(""), "\"\"");
        assert_eq!(value(&"x".repeat(1000)).len(), MAX_VALUE);
    }

    #[test]
    fn authserv_ids() {
        for v in ["mail.x; none", " MAIL.X 1; spf=pass", "(a (nested\\) one)) mail.x(c); none", "\"mail.x\"; none", "\r\n\tmail.x;\r\n none", "mail.x.; none", "mail.x/1; none"] {
            assert!(authserv_id(v).eq_ignore_ascii_case("mail.x"), "{v:?}");
        }
        assert_eq!(authserv_id("mx.google.com; dkim=pass header.d=mail.x"), "mx.google.com");
        assert_eq!(authserv_id("mail.x.evil; none"), "mail.x.evil");
        assert_eq!(authserv_id("(unclosed"), "");
    }

    #[test]
    fn only_results_in_our_name_are_removed() {
        let raw = b" ; stray=1\r\nAuthentication-Results: mx.other; spf=pass\r\nauthentication-results :\r\n\tMail.X;\r\n\tdmarc=pass\r\nSubject: s\r\n\r\nAuthentication-Results: mail.x; body\r\n";
        let out = remove_own_results(raw.to_vec(), "mail.x");
        assert_eq!(
            String::from_utf8_lossy(&out),
            "Authentication-Results: mx.other; spf=pass\r\nSubject: s\r\n\r\nAuthentication-Results: mail.x; body\r\n"
        );
        assert_eq!(remove_own_results(out.clone(), "mail.x"), out);
    }

    #[test]
    fn the_search_for_a_policy_is_bounded() {
        assert_eq!(walk("bank.test"), ["bank.test", "test"]);
        assert_eq!(walk("a.b.bank.test"), ["a.b.bank.test", "b.bank.test", "bank.test", "test"]);
        let deep = format!("{}bank.test", "x.".repeat(30));
        let names = walk(&deep);
        assert_eq!((names.len(), names[0], names[1], names[7]), (MAX_WALK, deep.as_str(), "x.x.x.x.x.bank.test", "test"));
        assert_eq!(walk("a.b.c.d.e.f.bank.test")[1], "b.c.d.e.f.bank.test");
    }

    #[test]
    fn authors_of_a_message() {
        let all = |h: &str| authors(format!("{h}\r\nSubject: s\r\n\r\nFrom: x@body.test\r\n").as_bytes(), "e@env.test");
        let of = |h: &str| {
            let a = all(h);
            assert!(!a.unusable, "{h}");
            a.domains
        };
        assert_eq!(of("From: A <a@X.test>"), ["x.test"]);
        assert_eq!(of("From: a@x.test, \"b@no.test\" <c@y.test>, d@x.test"), ["x.test", "y.test"]);
        assert_eq!(of("From: list: a@x.test, b@y.test;"), ["x.test", "y.test"]);
        assert_eq!(of("Sender: s@y.test\r\nFrom: a@x.test"), ["x.test"]);
        assert_eq!(of("Sender: s@y.test"), ["y.test"]);
        // Forms real senders use, none of which may count as an address without a domain.
        for h in [
            "a@x.test.", "a@x.test (A. Person)", "\"a b\"@x.test", "A @ Home <a@x.test>", "\"A, B @ C\" <a@x.test>", "=?utf-8?Q?A_=3Cb=40y!=3E?= <a@x.test>",
            "'a@x.test'", "\"a@x.test\"", "a@x.test <a@x.test>", "<a@x.test>,", "A\r\n\t<a@x.test>", "a @ x.test <a@x.test>", "<a@x.test>;", "5\" pipes <a@x.test>",
            "A\\B <a@x.test>", "A ) B <a@x.test>", "b@y.test <a@x.test>", "a@x.test(b)", "a(b)@x.test", "\"b@y.test via C\" <a@x.test>",
        ] {
            assert_eq!(of(&format!("From: {h}")), ["x.test"], "{h}");
        }
        assert_eq!(of("From: a@b\u{fc}cher.test"), ["b\u{fc}cher.test"]);
        // Nobody in the header: the envelope sender.
        for h in ["From:", "From: undisclosed:;", "From: root", "Reply-To: a@x.test", "Errors-To: a@x.test"] {
            assert_eq!(of(h), ["env.test"], "{h}");
        }
        assert_eq!(authors(b"Reply-To: a@x.test\r\n\r\n", ""), Authors::default());
        for h in ["a@[192.0.2.1]", "<a@[IPv6:2001:db8::1]>"] {
            assert!(of(&format!("From: {h}")).is_empty(), "{h}");
            assert_eq!(of(&format!("From: {h}, b@x.test")), ["x.test"], "{h}");
        }
        for h in [
            "a@[x.test]", "a@x!test", "<a@>", "a@x/y", "a@x.test b", "a@x.test .y.test", "a@x.test <>", "a@x.test <b>", "a@x.test<>b@y.test", "a@x.test <!>b@y.test", "a@x.test:;", "=?utf-8?q?a=40x.test?=",
            "=?utf-8?q?a=40x.test?= <>", "a\u{ff20}x.test", "<@x.test:a@y.test>", "<a@x.test b@y.test>", "a@x.test\\.y.test", "a@x.test \"b@y.test", "a@x.test (b@y.test",
            "a@x.test(b).y.test c", "a@x.test((b) ).y.test c", "a@ x\\.test", "a@x.test =?utf-8?q?b@y.test?=", "a@x.test \"b@y.test\"",
        ] {
            assert!(all(&format!("From: {h}")).unusable, "{h}");
            assert!(all(&format!("From: c@z.test, {h}")).unusable, "{h}");
        }
    }

    #[test]
    fn names_are_read_as_the_most_lenient_reader_does() {
        for f in ["From: a", "FROM : a", "From\t:a", "From\u{a0}:", "From\u{b}:", "\u{c}From:", "\rFrom:", "\0From\u{200b}:", "\u{feff}From:"] {
            assert_eq!(field_name(f.as_bytes()).as_deref(), Some("from"), "{f:?}");
        }
        assert_eq!(field_name(b"\xffFrom\xff: a").as_deref(), Some("from"));
        for f in [&b"no colon\r\n here: a"[..], b": a", b" : a", b""] {
            assert_eq!(field_name(f), None, "{f:?}");
        }
    }

    /// What `session.rs` does with a message before the check.
    fn stored(raw: &[u8]) -> Vec<u8> {
        let d = mime::normalize_headers(raw.to_vec());
        remove_own_results(mime::patch_received(d, "x@evil.test", "mail.x"), "mail.x")
    }

    /// The authors the readers of this server show: that of EWS, MAPI, ActiveSync, webmail and OWA, the sender column of the
    /// message lists, and the ENVELOPE of IMAP.
    fn shown(raw: &[u8]) -> Vec<String> {
        let mut out = ex_imap::envelope_authors(raw);
        if let Some(m) = mail_parser::MessageParser::new().parse(raw) {
            for b in m.headers().all("From").filter_map(|h| h.value().as_address()).flat_map(|l| l.mailboxes()) {
                // Without an address a client shows the name.
                out.extend(b.address().or(b.name()).map(str::to_owned));
            }
            let column = m.from().map(|l| l.mailboxes().filter_map(|m| m.address()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
            for first in [column.split(',').next(), column.split([',', ';']).next()].into_iter().flatten() {
                let inner = first.rfind('<').zip(first.rfind('>')).filter(|(l, r)| l < r).map(|(l, r)| &first[l + 1..r]);
                out.push(inner.unwrap_or(first).trim().to_owned());
            }
        }
        out.retain(|a| a.contains('@') && !a.ends_with("@.MISSING-HOST-NAME."));
        out
    }

    /// Whoever a reader shows has been judged, or the message counts as one with an author that cannot be checked. And no
    /// reader finds results in this server's name that it did not write. Over random mixtures of what the readers care about.
    #[test]
    fn no_reader_shows_an_author_that_was_not_judged() {
        let tokens = [
            "From", "from", "Sender", "Reply-To", ":", ":", " ", "\t", "\r\n", "\r\n", "\r\n ", "\n", "\r", "<", ">", "\"", "(", ")", ",", ";", "@", "ceo@bank.test",
            "ceo@bank.test", "x@evil.test", "=?utf-8?q?", "=?utf-8?b?", "?=", "=?utf-8?q?ceo=40bank.test?=", "=40", "=2C", "\\", "a", "\0", "Subject", "\r\n\r\n", "\u{b}", "\u{c}",
            "\u{a0}", "\u{feff}", "\u{ff20}", "\u{20ac}", ".", "[", "]", "[1.2.3.4]", "Authentication-Results: mail.x; dmarc=pass", "Authentication-Results", "mail.x", "\r\nFrom: ",
        ];
        let ours = "Authentication-Results: mail.x;\r\n\tdmarc=fail\r\n";
        let number = |name: &str| std::env::var(name).ok().and_then(|n| n.parse::<u64>().ok());
        let mut seed = 0x1234_5678_9abc_def1 ^ number("EXMAIL_FUZZ_SEED").unwrap_or(0);
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        // More of them, and others, with `EXMAIL_FUZZ=<number>` and `EXMAIL_FUZZ_SEED=<number>`.
        for i in 0..number("EXMAIL_FUZZ").unwrap_or(60_000) {
            let mut s = String::from(if i % 2 == 0 { "From: " } else { "" });
            for _ in 0..=next(9) {
                s.push_str(tokens[next(tokens.len())]);
            }
            s.push_str("\r\nSubject: s\r\n\r\nbody\r\n");
            let stored = stored(s.as_bytes());
            let judged = authors(&stored, "x@evil.test");
            let full = [ours.as_bytes(), &stored].concat();
            for a in shown(&full) {
                // IMAP shows what follows a domain in a malformed list along with it; the domain is what comes first.
                let host = a.rsplit('@').next().unwrap_or_default().trim().to_lowercase();
                let end = host.find(|c: char| c.is_whitespace() || c.is_ascii_punctuation() && !matches!(c, '.' | '-' | '_')).unwrap_or(host.len());
                // Punctuation behind a literal shows nobody's domain either.
                let word = match host.find(']') {
                    Some(e) if !host[e + 1..].trim_start_matches('.').starts_with(char::is_alphanumeric) => &host[..=e],
                    _ => &host[..],
                };
                let domain = if is_address_literal(word) { word } else { host[..end].trim_end_matches('.') };
                let known = judged.unusable || is_address_literal(domain) || judged.domains.iter().any(|d| d == domain) || judged.domains.len() > MAX_AUTHOR_DOMAINS;
                assert!(known, "{s:?} shows {a:?}, judged {judged:?}");
            }
            let results = mime::header_values(&full, HEADER);
            assert_eq!(results[0], "mail.x; dmarc=fail", "{s:?}");
            assert!(results[1..].iter().all(|v| authserv_id(v) != "mail.x"), "{s:?}: {results:?}");
            let parsed = mail_parser::MessageParser::new().parse(&full).unwrap();
            let named = parsed.headers().all(HEADER).filter(|h| authserv_id(&String::from_utf8_lossy(h.raw_value())) == "mail.x").count();
            assert_eq!(named, 1, "{s:?}");
        }
    }
}
