//! Calendar items as Exchange 2016 returns them (all-day events with and without a time zone, series with deleted and
//! modified occurrences, items without a start), and what the migration stores for them and shows on the target.
//!
//! The source is exmail's own EWS (it lists the items); a layer in front of it answers `GetItem` for the calendar items
//! with the element Exchange 2016 sends (`analysis/live/ews-diff.txt`, the `CalendarItem` of `GetItem` with the
//! calendar properties: `StartTimeZone` with `Id` and `Name`, UTC instants for `Start` / `End`, `tzone://Microsoft/Utc`
//! for an item without a stored zone) and `GetUserConfiguration` for `OWA.UserOptions` with its `timezone` entry.

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use chrono::{DateTime, NaiveTime, TimeZone, Utc};
use ex_cal::Zone;
use ex_core::Config;
use ex_http::AppState;
use ex_migrate::{
    ews::{EwsClient, Throttle},
    migrate::{MailboxSpec, Migrator, Options, Report},
    source::Source,
    transport::{AuthMode, Credentials, Transport, TransportConfig},
};
use ex_pim::CalendarItem;
use ex_store::{Flags, FolderRole, NewItem, Store};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

const PW: &str = "s3cret";
const ADDR: &str = "alice@example.test";
const NS_M: &str = "http://schemas.microsoft.com/exchange/services/2006/messages";
const NS_T: &str = "http://schemas.microsoft.com/exchange/services/2006/types";

#[derive(Default)]
struct Fake {
    /// Subject -> what follows the `ItemId` in the `CalendarItem` the source answers with.
    items: HashMap<String, String>,
    /// Item id of a modified occurrence -> its complete `CalendarItem` element.
    occurrences: HashMap<String, String>,
    /// Attachment id -> (name, content type, base64 content) the source answers `GetAttachment` with.
    attachments: HashMap<String, (String, String, String)>,
    /// `timezone` of `OWA.UserOptions`; none: the mailbox has no such configuration.
    mailbox_zone: Option<String>,
}

type Shared = Arc<Mutex<Fake>>;

fn soap(body: &str) -> String {
    format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body>{body}</s:Body></s:Envelope>")
}

fn xml_response(body: String) -> Response {
    Response::builder().status(200).header("content-type", "text/xml; charset=utf-8").body(Body::from(body)).unwrap()
}

fn between<'a>(s: &'a str, from: &str, to: &str) -> Option<&'a str> {
    let a = s.find(from)? + from.len();
    let b = s[a..].find(to)? + a;
    Some(&s[a..b])
}

async fn rewrite(State(fake): State<Shared>, req: Request, next: Next) -> Response {
    let (mut parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 64 << 20).await.unwrap();
    parts.headers.remove("accept-encoding");
    let text = String::from_utf8_lossy(&bytes).into_owned();
    {
        let f = fake.lock().unwrap();
        if text.contains("<m:GetUserConfiguration") && text.contains("OWA.UserOptions") {
            let msg = match &f.mailbox_zone {
                Some(z) => format!(
                    "<m:GetUserConfigurationResponseMessage ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode><m:UserConfiguration>\
                     <t:UserConfigurationName Name=\"OWA.UserOptions\"><t:DistinguishedFolderId Id=\"root\"/></t:UserConfigurationName>\
                     <t:Dictionary><t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>dateformat</t:Value></t:DictionaryKey>\
                     <t:DictionaryValue><t:Type>String</t:Type><t:Value>M/d/yyyy</t:Value></t:DictionaryValue></t:DictionaryEntry>\
                     <t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>timezone</t:Value></t:DictionaryKey>\
                     <t:DictionaryValue><t:Type>String</t:Type><t:Value>{z}</t:Value></t:DictionaryValue></t:DictionaryEntry></t:Dictionary></m:UserConfiguration>\
                     </m:GetUserConfigurationResponseMessage>"
                ),
                None => "<m:GetUserConfigurationResponseMessage ResponseClass=\"Error\"><m:MessageText>The specified object was not found in the store.</m:MessageText>\
                         <m:ResponseCode>ErrorItemNotFound</m:ResponseCode></m:GetUserConfigurationResponseMessage>"
                    .to_owned(),
            };
            return xml_response(soap(&format!(
                "<m:GetUserConfigurationResponse xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\"><m:ResponseMessages>{msg}</m:ResponseMessages></m:GetUserConfigurationResponse>"
            )));
        }
        if text.contains("<m:GetItem") {
            let ids: Vec<&str> = text.split("<t:ItemId Id=\"").skip(1).filter_map(|r| r.split('"').next()).collect();
            if !ids.is_empty() && ids.iter().all(|i| f.occurrences.contains_key(*i)) {
                let msgs: String = ids
                    .iter()
                    .map(|i| format!("<m:GetItemResponseMessage ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode><m:Items>{}</m:Items></m:GetItemResponseMessage>", f.occurrences[*i]))
                    .collect();
                return xml_response(soap(&format!("<m:GetItemResponse xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\"><m:ResponseMessages>{msgs}</m:ResponseMessages></m:GetItemResponse>")));
            }
        }
        if text.contains("<m:GetAttachment") {
            let ids: Vec<&str> = text.split("<t:AttachmentId Id=\"").skip(1).filter_map(|r| r.split('"').next()).collect();
            if !ids.is_empty() && ids.iter().all(|i| f.attachments.contains_key(*i)) {
                let msgs: String = ids
                    .iter()
                    .map(|i| {
                        let (name, content_type, content) = &f.attachments[*i];
                        format!(
                            "<m:GetAttachmentResponseMessage ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode><m:Attachments>\
                             <t:FileAttachment><t:AttachmentId Id=\"{i}\"/><t:Name>{name}</t:Name><t:ContentType>{content_type}</t:ContentType>\
                             <t:Size>{}</t:Size><t:IsInline>false</t:IsInline><t:Content>{content}</t:Content></t:FileAttachment>\
                             </m:Attachments></m:GetAttachmentResponseMessage>",
                            content.len() / 4 * 3
                        )
                    })
                    .collect();
                return xml_response(soap(&format!(
                    "<m:GetAttachmentResponse xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\"><m:ResponseMessages>{msgs}</m:ResponseMessages></m:GetAttachmentResponse>"
                )));
            }
        }
    }
    let resp = next.run(Request::from_parts(parts, Body::from(bytes))).await;
    if !text.contains("<m:GetItem") || !text.contains("item:Body") {
        return resp;
    }
    let (mut rp, rb) = resp.into_parts();
    let out = String::from_utf8_lossy(&axum::body::to_bytes(rb, 256 << 20).await.unwrap()).into_owned();
    let f = fake.lock().unwrap();
    let mut res = String::new();
    let mut rest = out.as_str();
    while let Some(a) = rest.find("<t:CalendarItem>") {
        let b = rest[a..].find("</t:CalendarItem>").map(|b| a + b + "</t:CalendarItem>".len()).unwrap();
        let block = &rest[a..b];
        res.push_str(&rest[..a]);
        let subject = between(block, "<t:Subject>", "</t:Subject>").unwrap_or_default();
        match f.items.get(subject) {
            Some(inner) => {
                let id = &block[block.find("<t:ItemId ").unwrap()..];
                let id = &id[..id.find("/>").unwrap() + 2];
                res.push_str(&format!("<t:CalendarItem>{id}{inner}</t:CalendarItem>"));
            }
            None => res.push_str(block),
        }
        rest = &rest[b..];
    }
    res.push_str(rest);
    rp.headers.remove("content-length");
    Response::from_parts(rp, Body::from(res))
}

struct Server {
    store: Store,
    fake: Shared,
    url: String,
    _dir: tempfile::TempDir,
}

async fn serve(store: Store, dir: &std::path::Path, domain: &str, layer: Option<Shared>) -> String {
    let config = Config::from_toml(&format!("hostname = \"mail.{domain}\"\ndomains = [\"{domain}\"]\ndata_dir = {dir:?}\n")).unwrap();
    let state = AppState { config: Arc::new(config), store, tls: None };
    let mut app = Router::new().fallback(|State(st): State<AppState>, req: axum::extract::Request| async move { ex_ews::handle(st, req).await });
    if let Some(f) = layer {
        app = app.layer(axum::middleware::from_fn_with_state(f, rewrite));
    }
    let app = app.with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/EWS/Exchange.asmx", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

async fn start_source() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    store.create_account(ADDR, "Alice Example", Some(&ex_auth::hash_password(PW))).await.unwrap();
    crate::grant_impersonation(&store, ADDR).await;
    let fake: Shared = Default::default();
    let url = serve(store.clone(), dir.path(), "example.test", Some(fake.clone())).await;
    Server { store, fake, url, _dir: dir }
}

fn source_for(server: &Server) -> Source {
    let t = Transport::new(TransportConfig {
        url: server.url.clone(),
        auth: AuthMode::Basic,
        creds: Credentials { user: ADDR.into(), password: PW.into() },
        insecure: false,
        ca_file: None,
        timeout: Duration::from_secs(60),
    })
    .unwrap();
    Source::new(EwsClient::new(Arc::new(t), Some(ADDR.into()), Throttle::default()))
}

fn spec() -> MailboxSpec {
    MailboxSpec { source: ADDR.into(), target: "alice@new.test".into(), password: Some("newpw".into()), ..Default::default() }
}

async fn migrate_with(src: &Source, target: &Store, state_dir: &std::path::Path, tweak: impl FnOnce(&mut Options)) -> Report {
    let mut o = Options { state_dir: state_dir.to_path_buf(), quiet: true, ..Default::default() };
    tweak(&mut o);
    let rep = Migrator::new(Some(target.clone()), o).migrate_mailbox(src, &spec()).await;
    rep.print();
    rep
}

async fn migrate(src: &Source, target: &Store, state_dir: &std::path::Path) -> Report {
    migrate_with(src, target, state_dir, |_| {}).await
}

// ------------------------------------------------------------------ what Exchange 2016 sends

fn utc(y: i32, mo: u32, d: u32, h: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, h, 0, 0).unwrap()
}

fn z(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

const OWNER: &str = "<t:Organizer><t:Mailbox><t:Name>Alice Example</t:Name><t:EmailAddress>alice@example.test</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType><t:MailboxType>Mailbox</t:MailboxType></t:Mailbox></t:Organizer>";

/// `StartTimeZone` / `EndTimeZone` of a named zone, as Exchange renders it (`Id` and `Name`, then the definition).
fn zone_el(tag: &str, id: &str, name: &str) -> String {
    format!("<t:{tag} Id=\"{id}\" Name=\"{name}\"><t:Periods><t:Period Bias=\"PT8H\" Name=\"Standard\" Id=\"Std\"/></t:Periods></t:{tag}>")
}

const PACIFIC: (&str, &str) = ("Pacific Standard Time", "(UTC-08:00) Pacific Time (US &amp; Canada)");
const SYDNEY: (&str, &str) = ("AUS Eastern Standard Time", "(UTC+10:00) Canberra, Melbourne, Sydney");
const UTC_ZONE: (&str, &str) = ("tzone://Microsoft/Utc", "UTC");

struct Cal {
    subject: String,
    start: Option<String>,
    end: Option<String>,
    all_day: bool,
    zone: Option<(&'static str, &'static str)>,
    recurrence: String,
    deleted: Vec<DateTime<Utc>>,
    modified: String,
    reminder: Option<u32>,
    busy: &'static str,
    extra: String,
}

impl Cal {
    fn new(subject: &str) -> Cal {
        Cal { subject: subject.into(), start: None, end: None, all_day: false, zone: None, recurrence: String::new(), deleted: vec![], modified: String::new(), reminder: None, busy: "Busy", extra: String::new() }
    }
    fn times(mut self, s: DateTime<Utc>, e: DateTime<Utc>) -> Self {
        self.start = Some(z(s));
        self.end = Some(z(e));
        self
    }
    fn all_day(mut self) -> Self {
        self.all_day = true;
        self
    }
    fn zone(mut self, zn: (&'static str, &'static str)) -> Self {
        self.zone = Some(zn);
        self
    }
    fn xml_inner(&self, kind: &str) -> String {
        let mut x = format!("<t:ItemClass>IPM.Appointment</t:ItemClass><t:Subject>{}</t:Subject><t:Sensitivity>Normal</t:Sensitivity><t:Body BodyType=\"Text\"/>", self.subject);
        x.push_str("<t:Importance>Normal</t:Importance>");
        x.push_str(&format!("<t:ReminderIsSet>{}</t:ReminderIsSet>", self.reminder.is_some()));
        x.push_str(&format!("<t:ReminderMinutesBeforeStart>{}</t:ReminderMinutesBeforeStart>", self.reminder.unwrap_or(0)));
        x.push_str(&format!("<t:UID>040000008200E00074C5B7101A82E008{}</t:UID>", self.subject.len()));
        x.push_str(&format!("<t:DateTimeStamp>{}</t:DateTimeStamp>", z(utc(2026, 1, 1, 0))));
        if let Some(s) = &self.start {
            x.push_str(&format!("<t:Start>{s}</t:Start>"));
        }
        if let Some(e) = &self.end {
            x.push_str(&format!("<t:End>{e}</t:End>"));
        }
        x.push_str(&format!("<t:IsAllDayEvent>{}</t:IsAllDayEvent><t:LegacyFreeBusyStatus>{}</t:LegacyFreeBusyStatus>", self.all_day, self.busy));
        x.push_str("<t:Location></t:Location><t:IsMeeting>false</t:IsMeeting><t:IsCancelled>false</t:IsCancelled>");
        x.push_str(&format!("<t:IsRecurring>{}</t:IsRecurring>", !self.recurrence.is_empty()));
        x.push_str("<t:MeetingRequestWasSent>false</t:MeetingRequestWasSent><t:IsResponseRequested>true</t:IsResponseRequested>");
        x.push_str(&format!("<t:CalendarItemType>{kind}</t:CalendarItemType><t:MyResponseType>Organizer</t:MyResponseType>{OWNER}"));
        if !self.recurrence.is_empty() {
            x.push_str(&format!("<t:Recurrence>{}</t:Recurrence>", self.recurrence));
        }
        x.push_str(&self.modified);
        if !self.deleted.is_empty() {
            x.push_str("<t:DeletedOccurrences>");
            for d in &self.deleted {
                x.push_str(&format!("<t:DeletedOccurrence><t:Start>{}</t:Start></t:DeletedOccurrence>", z(*d)));
            }
            x.push_str("</t:DeletedOccurrences>");
        }
        x.push_str("<t:AppointmentSequenceNumber>0</t:AppointmentSequenceNumber><t:AppointmentState>0</t:AppointmentState>");
        if let Some((id, name)) = self.zone {
            x.push_str(&zone_el("StartTimeZone", id, name));
            x.push_str(&zone_el("EndTimeZone", id, name));
        }
        x.push_str(&self.extra);
        x
    }
}

/// The source lists a plain placeholder; what it answers `GetItem` with is the element Exchange 2016 sends.
async fn add(server: &Server, c: Cal) {
    let a = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let cal = server.store.folder_by_role(a, FolderRole::Calendar).await.unwrap().id;
    let placeholder = CalendarItem { subject: c.subject.clone(), start: Some(utc(2026, 1, 1, 0)), end: Some(utc(2026, 1, 1, 1)), ..Default::default() };
    server
        .store
        .create_item(a, cal, NewItem { item_class: "IPM.Appointment".into(), subject: c.subject.clone(), props: placeholder.to_props(), flags: Flags(0), keywords: vec![] })
        .await
        .unwrap();
    server.fake.lock().unwrap().items.insert(c.subject.clone(), c.xml_inner("Single"));
}

async fn add_series(server: &Server, c: Cal) {
    let a = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let cal = server.store.folder_by_role(a, FolderRole::Calendar).await.unwrap().id;
    let placeholder = CalendarItem { subject: c.subject.clone(), start: Some(utc(2026, 1, 1, 0)), end: Some(utc(2026, 1, 1, 1)), ..Default::default() };
    server
        .store
        .create_item(a, cal, NewItem { item_class: "IPM.Appointment".into(), subject: c.subject.clone(), props: placeholder.to_props(), flags: Flags(0), keywords: vec![] })
        .await
        .unwrap();
    server.fake.lock().unwrap().items.insert(c.subject.clone(), c.xml_inner("RecurringMaster"));
}

fn item_id(id: &str) -> String {
    format!("<t:ItemId Id=\"{id}\" ChangeKey=\"ck-{id}\"/>")
}

async fn target_calendar(target: &Store) -> HashMap<String, (ex_store::Item, CalendarItem)> {
    let a = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let cal = target.folder_by_role(a, FolderRole::Calendar).await.unwrap().id;
    target.items(a, cal).await.unwrap().into_iter().map(|i| (i.subject.clone(), (i.clone(), CalendarItem::from_props(&i.props)))).collect()
}

/// The day an occurrence shows on, in the zone the item stores: the local date of its start, which must be a midnight.
fn all_day_dates(c: &CalendarItem, from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<String> {
    let zone = Zone::for_item(c);
    ex_cal::expand(c, from, to)
        .into_iter()
        .map(|o| {
            let (s, e) = (zone.to_local(o.start), zone.to_local(o.end));
            assert_eq!(s.time(), NaiveTime::MIN, "{:?} starts at {s} local: not a day", o.start);
            assert_eq!(e.time(), NaiveTime::MIN, "{:?} ends at {e} local: not a day", o.end);
            assert!(o.all_day);
            s.date().to_string()
        })
        .collect()
}

// ------------------------------------------------------------------ tests

#[tokio::test(flavor = "multi_thread")]
async fn all_day_events_are_stored_in_the_zone_they_are_midnight_in() {
    let server = start_source().await;
    server.fake.lock().unwrap().mailbox_zone = Some("Pacific Standard Time".into());
    // Exchange 2016: Start / End are the UTC instants of the local midnights of StartTimeZone.
    add(&server, Cal::new("PST named").times(utc(2002, 12, 31, 8), utc(2003, 1, 1, 8)).all_day().zone(PACIFIC)).await;
    add(&server, Cal::new("PDT named").times(utc(2026, 7, 4, 7), utc(2026, 7, 5, 7)).all_day().zone(PACIFIC)).await;
    add(&server, Cal::new("Sydney named").times(utc(2026, 12, 31, 13), utc(2027, 1, 1, 13)).all_day().zone(SYDNEY)).await;
    // Without a stored zone Exchange reports UTC (`tzone://Microsoft/Utc`) or sends no zone at all.
    add(&server, Cal::new("Holiday utc zone").times(utc(2002, 12, 31, 8), utc(2003, 1, 1, 8)).all_day().zone(UTC_ZONE)).await;
    add(&server, Cal::new("Holiday no zone").times(utc(2002, 12, 31, 8), utc(2003, 1, 1, 8)).all_day()).await;
    add(&server, Cal::new("Summer no zone").times(utc(2003, 7, 3, 7), utc(2003, 7, 4, 7)).all_day()).await;
    // Midnight UTC (what an ActiveSync device sends) is a day in UTC.
    add(&server, Cal::new("UTC midnight").times(utc(2026, 5, 1, 0), utc(2026, 5, 2, 0)).all_day()).await;
    // Midnight in no zone we know.
    add(&server, Cal::new("Odd hours").times(utc(2026, 5, 1, 3), utc(2026, 5, 2, 3)).all_day()).await;
    // Timed items keep their instants; the zone is the source's.
    add(&server, Cal::new("Timed named").times(utc(2026, 12, 10, 17), utc(2026, 12, 10, 18)).zone(PACIFIC)).await;
    add(&server, Cal::new("Timed utc zone").times(utc(2026, 12, 10, 17), utc(2026, 12, 10, 18)).zone(UTC_ZONE)).await;
    add(&server, Cal::new("Timed no zone").times(utc(2026, 12, 10, 17), utc(2026, 12, 10, 18))).await;
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();

    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    let cal = target_calendar(&target).await;
    let get = |n: &str| cal[n].1.clone();

    let c = get("PST named");
    assert!(c.all_day);
    assert_eq!((c.start, c.end), (Some(utc(2002, 12, 31, 8)), Some(utc(2003, 1, 1, 8))));
    assert_eq!(c.timezone.as_deref(), Some("Pacific Standard Time"));
    assert_eq!(all_day_dates(&c, utc(2002, 12, 1, 0), utc(2003, 2, 1, 0)), vec!["2002-12-31"]);
    assert_eq!(get("PDT named").timezone.as_deref(), Some("Pacific Standard Time"));
    assert_eq!(all_day_dates(&get("PDT named"), utc(2026, 7, 1, 0), utc(2026, 7, 10, 0)), vec!["2026-07-04"]);
    assert_eq!(get("Sydney named").timezone.as_deref(), Some("AUS Eastern Standard Time"));
    assert_eq!(all_day_dates(&get("Sydney named"), utc(2026, 12, 1, 0), utc(2027, 1, 10, 0)), vec!["2027-01-01"]);

    // The zone the source calls UTC (or none) does not make 08:00Z a day: the mailbox's zone does (what Exchange evaluated
    // `IsAllDayEvent` in), and so the item is Dec 31 for every reader.
    for n in ["Holiday utc zone", "Holiday no zone"] {
        let c = get(n);
        assert_eq!(c.timezone.as_deref(), Some("Pacific Standard Time"), "{n}");
        assert_eq!((c.start, c.end), (Some(utc(2002, 12, 31, 8)), Some(utc(2003, 1, 1, 8))), "{n}");
        assert_eq!(all_day_dates(&c, utc(2002, 12, 1, 0), utc(2003, 2, 1, 0)), vec!["2002-12-31"], "{n}");
    }
    let c = get("Summer no zone");
    assert_eq!(c.timezone.as_deref(), Some("Pacific Standard Time"));
    assert_eq!(all_day_dates(&c, utc(2003, 7, 1, 0), utc(2003, 7, 10, 0)), vec!["2003-07-03"]);

    // A UTC midnight is a day in UTC; the item says nothing else.
    let c = get("UTC midnight");
    assert_eq!(c.timezone, None);
    assert_eq!(all_day_dates(&c, utc(2026, 4, 25, 0), utc(2026, 5, 10, 0)), vec!["2026-05-01"]);
    // Nothing fits: stored as sent, and the item is named.
    assert_eq!((get("Odd hours").start, get("Odd hours").timezone), (Some(utc(2026, 5, 1, 3)), None));
    assert!(rep.warnings.iter().any(|w| w.contains("\"Odd hours\"") && w.contains("not midnights")), "{:?}", rep.warnings);

    assert_eq!(get("Timed named").timezone.as_deref(), Some("Pacific Standard Time"));
    assert_eq!(get("Timed utc zone").timezone.as_deref(), Some("UTC"), "tzone://Microsoft/Utc is stored as a zone name readers know");
    assert_eq!(get("Timed no zone").timezone, None);
    for n in ["Timed named", "Timed utc zone", "Timed no zone"] {
        assert_eq!((get(n).start, get(n).end), (Some(utc(2026, 12, 10, 17)), Some(utc(2026, 12, 10, 18))), "{n}");
        assert!(!get(n).all_day);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_all_day_item_without_a_zone_and_a_mailbox_without_one_is_read_in_utc_as_before() {
    let server = start_source().await;
    add(&server, Cal::new("No zone anywhere").times(utc(2002, 12, 31, 8), utc(2003, 1, 1, 8)).all_day()).await;
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    let c = target_calendar(&target).await["No zone anywhere"].1.clone();
    assert_eq!((c.timezone, c.start), (None, Some(utc(2002, 12, 31, 8))));
    assert!(rep.warnings.iter().any(|w| w.contains("\"No zone anywhere\"") && w.contains("not midnights")), "{:?}", rep.warnings);

    // The option gives the zone when the source has none.
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate_with(&src, &target, state_dir.path(), |o| o.calendar_time_zone = Some("Pacific Standard Time".into())).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    let c = target_calendar(&target).await["No zone anywhere"].1.clone();
    assert_eq!(c.timezone.as_deref(), Some("Pacific Standard Time"));
}

#[tokio::test(flavor = "multi_thread")]
async fn all_day_series_keep_their_days_across_dst_changes_in_the_west_and_the_east() {
    let server = start_source().await;
    server.fake.lock().unwrap().mailbox_zone = Some("Pacific Standard Time".into());
    // Mondays, 26 Oct 2026 (PDT) on; DST ends on 1 Nov: the 2 Nov Monday is at 08:00Z.
    let weekly = "<t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Monday</t:DaysOfWeek><t:FirstDayOfWeek>Sunday</t:FirstDayOfWeek></t:WeeklyRecurrence>\
                  <t:EndDateRecurrence><t:StartDate>2026-10-26-07:00</t:StartDate><t:EndDate>2026-11-30-08:00</t:EndDate></t:EndDateRecurrence>";
    let mut c = Cal::new("Mondays west").times(utc(2026, 10, 26, 7), utc(2026, 10, 27, 7)).all_day().zone(PACIFIC);
    c.recurrence = weekly.into();
    add_series(&server, c).await;
    // The same series, as an item without a zone (old items): the mailbox's zone is what makes the days.
    let mut c = Cal::new("Mondays west no zone").times(utc(2026, 10, 26, 7), utc(2026, 10, 27, 7)).all_day();
    c.recurrence = weekly.into();
    add_series(&server, c).await;
    // Saturdays in Sydney from 28 Mar 2026 (AEDT, +11); DST ends on 5 Apr (+10).
    let sat = "<t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Saturday</t:DaysOfWeek><t:FirstDayOfWeek>Sunday</t:FirstDayOfWeek></t:WeeklyRecurrence>\
               <t:EndDateRecurrence><t:StartDate>2026-03-28+11:00</t:StartDate><t:EndDate>2026-04-25+10:00</t:EndDate></t:EndDateRecurrence>";
    let mut c = Cal::new("Saturdays east").times(utc(2026, 3, 27, 13), utc(2026, 3, 28, 13)).all_day().zone(SYDNEY);
    c.recurrence = sat.into();
    add_series(&server, c).await;
    // A yearly birthday, with an end date, a deleted occurrence and a modified one (moved by two days).
    let birthday = "<t:AbsoluteYearlyRecurrence><t:DayOfMonth>31</t:DayOfMonth><t:Month>December</t:Month></t:AbsoluteYearlyRecurrence>\
                    <t:EndDateRecurrence><t:StartDate>2020-12-31-08:00</t:StartDate><t:EndDate>2030-12-31-08:00</t:EndDate></t:EndDateRecurrence>";
    let mut c = Cal::new("Birthday").times(utc(2020, 12, 31, 8), utc(2021, 1, 1, 8)).all_day().zone(PACIFIC);
    c.recurrence = birthday.into();
    c.deleted = vec![utc(2022, 12, 31, 8)];
    c.modified = format!(
        "<t:ModifiedOccurrences><t:Occurrence>{}<t:Start>{}</t:Start><t:End>{}</t:End><t:OriginalStart>{}</t:OriginalStart></t:Occurrence></t:ModifiedOccurrences>",
        item_id("OCC-BDAY"),
        z(utc(2025, 1, 2, 8)),
        z(utc(2025, 1, 3, 8)),
        z(utc(2024, 12, 31, 8))
    );
    add_series(&server, c).await;
    // What the occurrence item answers: the moved day, its own zone element, the same people and categories.
    let occ = Cal::new("Birthday").times(utc(2025, 1, 2, 8), utc(2025, 1, 3, 8)).all_day().zone(PACIFIC);
    let occ_xml = format!(
        "<t:CalendarItem>{}{}<t:OriginalStart>{}</t:OriginalStart></t:CalendarItem>",
        item_id("OCC-BDAY"),
        occ.xml_inner("Exception"),
        z(utc(2024, 12, 31, 8))
    );
    server.fake.lock().unwrap().occurrences.insert("OCC-BDAY".into(), occ_xml);
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();

    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    let cal = target_calendar(&target).await;
    let get = |n: &str| cal[n].1.clone();

    let expect = ["2026-10-26", "2026-11-02", "2026-11-09", "2026-11-16", "2026-11-23", "2026-11-30"];
    for n in ["Mondays west", "Mondays west no zone"] {
        let c = get(n);
        assert_eq!(c.timezone.as_deref(), Some("Pacific Standard Time"), "{n}");
        assert_eq!(all_day_dates(&c, utc(2026, 10, 1, 0), utc(2027, 1, 1, 0)), expect, "{n}");
    }
    // The occurrence after the DST change is at 08:00Z: the zone is what makes it.
    let after = ex_cal::expand(&get("Mondays west no zone"), utc(2026, 11, 1, 12), utc(2026, 11, 3, 12));
    assert_eq!(after.iter().map(|o| o.start).collect::<Vec<_>>(), vec![utc(2026, 11, 2, 8)]);

    let c = get("Saturdays east");
    assert_eq!(c.timezone.as_deref(), Some("AUS Eastern Standard Time"));
    assert_eq!(all_day_dates(&c, utc(2026, 3, 1, 0), utc(2026, 5, 30, 0)), ["2026-03-28", "2026-04-04", "2026-04-11", "2026-04-18", "2026-04-25"]);
    let after = ex_cal::expand(&c, utc(2026, 4, 10, 0), utc(2026, 4, 12, 0));
    assert_eq!(after[0].start, utc(2026, 4, 10, 14), "after DST ends in Sydney the Saturday starts at 14:00Z on Friday");

    let c = get("Birthday");
    assert_eq!(c.deleted_occurrences, vec![utc(2022, 12, 31, 8)]);
    assert_eq!(c.exceptions.len(), 1);
    assert_eq!(c.exceptions[0].original_start, Some(utc(2024, 12, 31, 8)));
    assert_eq!((c.exceptions[0].start, c.exceptions[0].end, c.exceptions[0].all_day), (Some(utc(2025, 1, 2, 8)), Some(utc(2025, 1, 3, 8)), true));
    // What the exception shares with the series is not repeated in it.
    assert!(c.exceptions[0].attendees.is_empty() && c.exceptions[0].categories.is_empty() && c.exceptions[0].body.is_none());
    // Every year on 31 Dec to the end date, no 2022, 2024 moved to 2 Jan 2025.
    let days = all_day_dates(&c, utc(2020, 1, 1, 0), utc(2032, 1, 1, 0));
    assert_eq!(
        days,
        ["2020-12-31", "2021-12-31", "2023-12-31", "2025-01-02", "2025-12-31", "2026-12-31", "2027-12-31", "2028-12-31", "2029-12-31", "2030-12-31"]
    );

    // The EWS read path of the target shows the same days: a calendar view in UTC over the Mondays.
    let tdir = tempfile::tempdir().unwrap();
    let url = serve(target.clone(), tdir.path(), "new.test", None).await;
    let xml = ews_call(
        &url,
        "alice@new.test",
        "newpw",
        r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:CalendarView StartDate="2026-10-30T00:00:00Z" EndDate="2026-11-12T00:00:00Z"/><m:ParentFolderIds><t:DistinguishedFolderId Id="calendar"/></m:ParentFolderIds></m:FindItem>"#,
    )
    .await;
    let starts: Vec<&str> = xml.split("<t:Start>").skip(1).filter_map(|r| r.split("</t:Start>").next()).collect();
    assert!(starts.iter().filter(|s| **s == "2026-11-02T08:00:00Z").count() >= 2, "{starts:?}");
    assert!(!starts.contains(&"2026-11-02T07:00:00Z"), "{starts:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn attachments_of_a_modified_occurrence_are_kept_on_the_exception() {
    let server = start_source().await;
    // A weekly series whose second occurrence moved and carries an attachment of its own. Exchange's master names
    // only the occurrence item id in `ModifiedOccurrences`; the occurrence's own `GetItem` has the attachments.
    let weekly = "<t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Monday</t:DaysOfWeek><t:FirstDayOfWeek>Monday</t:FirstDayOfWeek></t:WeeklyRecurrence>\
                  <t:EndDateRecurrence><t:StartDate>2026-12-07+01:00</t:StartDate><t:EndDate>2027-01-31+01:00</t:EndDate></t:EndDateRecurrence>";
    let mut c = Cal::new("Weekly with attachment").times(utc(2026, 12, 7, 8), utc(2026, 12, 7, 9)).zone(PACIFIC);
    c.recurrence = weekly.into();
    c.modified = format!(
        "<t:ModifiedOccurrences><t:Occurrence>{}<t:Start>{}</t:Start><t:End>{}</t:End><t:OriginalStart>{}</t:OriginalStart></t:Occurrence></t:ModifiedOccurrences>",
        item_id("OCC-ATT"),
        z(utc(2026, 12, 14, 10)),
        z(utc(2026, 12, 14, 11)),
        z(utc(2026, 12, 14, 8))
    );
    add_series(&server, c).await;
    let mut occ = Cal::new("Weekly with attachment").times(utc(2026, 12, 14, 10), utc(2026, 12, 14, 11)).zone(PACIFIC);
    occ.extra = "<t:Attachments><t:FileAttachment><t:AttachmentId Id=\"ATT-OCC\"/><t:Name>occurrence.txt</t:Name>\
                 <t:ContentType>text/plain</t:ContentType><t:Size>2</t:Size><t:IsInline>false</t:IsInline></t:FileAttachment></t:Attachments>"
        .into();
    let occ_xml = format!("<t:CalendarItem>{}{}<t:OriginalStart>{}</t:OriginalStart></t:CalendarItem>", item_id("OCC-ATT"), occ.xml_inner("Exception"), z(utc(2026, 12, 14, 8)));
    {
        let mut f = server.fake.lock().unwrap();
        f.occurrences.insert("OCC-ATT".into(), occ_xml);
        f.attachments.insert("ATT-OCC".into(), ("occurrence.txt".into(), "text/plain".into(), "aGk=".into()));
    }
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();

    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    let c = target_calendar(&target).await["Weekly with attachment"].1.clone();
    assert!(c.attachments.is_empty(), "the series has no attachment of its own");
    assert_eq!(c.exceptions.len(), 1);
    let e = &c.exceptions[0];
    assert_eq!(e.original_start, Some(utc(2026, 12, 14, 8)));
    assert_eq!(e.start, Some(utc(2026, 12, 14, 10)));
    // The attachment of the modified occurrence survived the copy.
    assert_eq!(e.attachments.len(), 1, "{e:?}");
    assert_eq!((e.attachments[0].name.as_str(), e.attachments[0].content_type.as_str(), e.attachments[0].data.as_str()), ("occurrence.txt", "text/plain", "aGk="));
    // A second run changes nothing.
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok() && rep.totals().created == 0, "{:?}", rep.totals());
    let c = target_calendar(&target).await["Weekly with attachment"].1.clone();
    assert_eq!(c.exceptions[0].attachments.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_without_a_start_is_reported_by_subject_and_not_written() {
    let server = start_source().await;
    // No Start / End at all (the store property is missing: EWS leaves the element out), and a Start that is no date.
    add(&server, Cal::new("Lost start")).await;
    let mut bad = Cal::new("Garbled start");
    bad.start = Some("not-a-date".into());
    bad.end = Some(z(utc(2026, 5, 1, 1)));
    add(&server, bad).await;
    add(&server, Cal::new("Fine").times(utc(2026, 5, 1, 0), utc(2026, 5, 1, 1))).await;
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();

    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    assert_eq!(target_calendar(&target).await.keys().cloned().collect::<Vec<_>>(), vec!["Fine".to_owned()]);
    assert!(rep.warnings.iter().any(|w| w.contains("\"Lost start\"") && w.contains("no Start")), "{:?}", rep.warnings);
    assert!(rep.warnings.iter().any(|w| w.contains("\"Garbled start\"") && w.contains("\"not-a-date\" is not a date")), "{:?}", rep.warnings);
    assert_eq!(rep.skipped.values().sum::<u64>(), 2);
    assert_eq!(rep.failed_items, 0);
    // A second run does not copy them either, nor does it fail.
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok() && rep.totals().created == 0, "{:?}", rep.totals());
    assert_eq!(target_calendar(&target).await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn plain_fields_a_client_shows_survive() {
    let server = start_source().await;
    let mut a = Cal::new("Reminder 15");
    a = a.times(utc(2026, 12, 10, 9), utc(2026, 12, 10, 10)).zone(PACIFIC);
    a.reminder = Some(15);
    a.busy = "Free";
    a.extra = "<t:AllowNewTimeProposal>false</t:AllowNewTimeProposal>".into();
    add(&server, a).await;
    let mut b = Cal::new("No reminder").times(utc(2026, 12, 11, 9), utc(2026, 12, 11, 10)).zone(PACIFIC);
    b.busy = "OOF";
    add(&server, b).await;
    let mut c = Cal::new("Cancelled").times(utc(2026, 12, 12, 9), utc(2026, 12, 12, 10)).zone(PACIFIC);
    c.extra = "<t:Sensitivity>Private</t:Sensitivity>".into();
    // A cancelled received meeting: AppointmentState 1 (meeting) | 2 (received) | 4 (cancelled), no IsCancelled sent.
    let mut x = c.xml_inner("Single").replace("<t:IsMeeting>false</t:IsMeeting><t:IsCancelled>false</t:IsCancelled>", "<t:IsMeeting>true</t:IsMeeting>");
    x = x.replace("<t:AppointmentState>0</t:AppointmentState>", "<t:AppointmentState>7</t:AppointmentState>").replace("<t:MyResponseType>Organizer</t:MyResponseType>", "<t:MyResponseType>Accept</t:MyResponseType>");
    let a_id = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let cal = server.store.folder_by_role(a_id, FolderRole::Calendar).await.unwrap().id;
    let ph = CalendarItem { subject: "Cancelled".into(), start: Some(utc(2026, 1, 1, 0)), ..Default::default() };
    server.store.create_item(a_id, cal, NewItem { item_class: "IPM.Appointment".into(), subject: "Cancelled".into(), props: ph.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    server.fake.lock().unwrap().items.insert("Cancelled".into(), x);
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    let cal = target_calendar(&target).await;
    let a = &cal["Reminder 15"].1;
    assert_eq!((a.reminder_minutes, a.busy, a.allow_new_time_proposal), (Some(15), ex_pim::BusyStatus::Free, Some(false)));
    assert_eq!(a.my_response, Some(ex_pim::ResponseStatus::Organizer));
    let b = &cal["No reminder"].1;
    assert_eq!((b.reminder_minutes, b.busy, b.allow_new_time_proposal), (None, ex_pim::BusyStatus::OutOfOffice, None));
    let c = &cal["Cancelled"].1;
    assert!(c.is_meeting && c.is_received && c.is_cancelled, "{c:?}");
    assert_eq!(c.my_response, Some(ex_pim::ResponseStatus::Accepted));
}

// ------------------------------------------------------------------ repair

async fn state_exec(state_dir: &std::path::Path, sql: &'static str) {
    use sqlx::{Connection, Executor};
    let db = ex_migrate::migrate::mailbox_dir(state_dir, ADDR).join("state.db");
    let mut c = sqlx::SqliteConnection::connect(&format!("sqlite://{}", db.display())).await.unwrap();
    c.execute(sql).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn items_written_by_the_older_version_are_repaired_once_and_what_the_user_changed_is_left_alone() {
    let server = start_source().await;
    server.fake.lock().unwrap().mailbox_zone = Some("Pacific Standard Time".into());
    add(&server, Cal::new("Zoneless one").times(utc(2002, 12, 31, 8), utc(2003, 1, 1, 8)).all_day()).await;
    add(&server, Cal::new("Zoneless changed").times(utc(2003, 12, 31, 8), utc(2004, 1, 1, 8)).all_day()).await;
    add(&server, Cal::new("Zoneless deleted").times(utc(2004, 12, 31, 8), utc(2005, 1, 1, 8)).all_day()).await;
    add(&server, Cal::new("Utc zone").times(utc(2005, 12, 31, 8), utc(2006, 1, 1, 8)).all_day().zone(UTC_ZONE)).await;
    add(&server, Cal::new("Fine already").times(utc(2026, 12, 10, 17), utc(2026, 12, 10, 18)).zone(PACIFIC)).await;
    add(&server, Cal::new("Lost start")).await;
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();

    // The older version: no revisions in the state, nothing checked (the item without a start is written with start: null).
    let rep = migrate_with(&src, &target, state_dir.path(), |o| o.legacy_calendar_conversion = true).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    state_exec(state_dir.path(), "ALTER TABLE item DROP COLUMN conv_rev").await;
    state_exec(state_dir.path(), "ALTER TABLE item DROP COLUMN tgt_modseq").await;
    let old = target_calendar(&target).await;
    assert_eq!(old.len(), 6);
    assert_eq!(old["Zoneless one"].1.timezone, None);
    assert_eq!(old["Utc zone"].1.timezone.as_deref(), Some("tzone://Microsoft/Utc"));
    assert_eq!(old["Lost start"].1.start, None);

    // The user changes one item on the new server (a reminder), and deletes another.
    let a = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let mut changed = old["Zoneless changed"].1.clone();
    changed.reminder_minutes = Some(30);
    target.update_props(a, old["Zoneless changed"].0.id, "Zoneless changed", &changed.to_props()).await.unwrap();
    target.delete_item(a, old["Zoneless deleted"].0.id).await.unwrap();

    // The next run repairs what is untouched: the zone is stored, the instants are not changed.
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    let r = &rep.calendar_repair;
    assert_eq!((r.repaired, r.unchanged, r.deleted_on_target), (2, 1, 1), "{r:?}");
    assert_eq!(r.changed_on_target.len(), 1);
    assert!(r.changed_on_target[0].contains("Zoneless changed"), "{r:?}");
    assert_eq!(r.not_repaired.len(), 1);
    assert!(r.not_repaired[0].contains("Lost start") && r.not_repaired[0].contains("no Start"), "{r:?}");
    let now = target_calendar(&target).await;
    assert_eq!(now.len(), 5, "the deleted item is not created again, nothing is duplicated");
    for n in ["Zoneless one", "Utc zone"] {
        let (before, after) = (&old[n].1, &now[n].1);
        assert_eq!(after.timezone.as_deref(), Some("Pacific Standard Time"), "{n}");
        assert_eq!((after.start, after.end), (before.start, before.end), "{n}");
        assert!(after.all_day);
    }
    assert_eq!(all_day_dates(&now["Zoneless one"].1, utc(2002, 12, 1, 0), utc(2003, 2, 1, 0)), vec!["2002-12-31"]);
    assert_eq!(now["Zoneless changed"].1.timezone, None, "left alone");
    assert_eq!(now["Zoneless changed"].1.reminder_minutes, Some(30));
    assert_eq!(now["Fine already"].1, old["Fine already"].1);
    assert_eq!(now["Lost start"].1.start, None, "left as it is, and reported");
    assert_eq!(now["Fine already"].0.modseq, old["Fine already"].0.modseq, "an item the new conversion agrees with is not written");

    // Once: the third run repairs nothing, reports nothing and writes nothing.
    let modseqs: Vec<i64> = ["Zoneless one", "Utc zone", "Zoneless changed", "Lost start"].iter().map(|n| now[*n].0.modseq).collect();
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    let r = &rep.calendar_repair;
    assert_eq!((r.repaired, r.unchanged, r.deleted_on_target, r.changed_on_target.len(), r.not_repaired.len()), (0, 0, 0, 0, 0), "{r:?}");
    let again = target_calendar(&target).await;
    assert_eq!(["Zoneless one", "Utc zone", "Zoneless changed", "Lost start"].iter().map(|n| again[*n].0.modseq).collect::<Vec<_>>(), modseqs);
    assert_eq!(rep.totals().created + rep.totals().updated, 0);

    // A repaired item that the user changes afterwards is not touched by a later run either: the recorded modseq tells.
    let mut c = again["Zoneless one"].1.clone();
    c.location = "Home".into();
    target.update_props(a, again["Zoneless one"].0.id, "Zoneless one", &c.to_props()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok() && rep.calendar_repair.repaired == 0, "{:?}", rep.calendar_repair);
    assert_eq!(target_calendar(&target).await["Zoneless one"].1.location, "Home");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_normal_import_records_the_revision_so_a_later_run_has_nothing_to_repair() {
    let server = start_source().await;
    server.fake.lock().unwrap().mailbox_zone = Some("Pacific Standard Time".into());
    add(&server, Cal::new("Zoneless one").times(utc(2002, 12, 31, 8), utc(2003, 1, 1, 8)).all_day()).await;
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    // Nothing for the repair to do after a normal import, whatever time passes.
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    assert_eq!((rep.calendar_repair.repaired, rep.calendar_repair.unchanged), (0, 0));
    assert_eq!(target_calendar(&target).await["Zoneless one"].1.timezone.as_deref(), Some("Pacific Standard Time"));
}

// ------------------------------------------------------------------ native form

async fn ews_call(url: &str, user: &str, password: &str, body: &str) -> String {
    use base64::{Engine, engine::general_purpose::STANDARD as B64};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let envelope = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><soap:Envelope xmlns:soap=\"http://schemas.xmlsoap.org/soap/envelope/\" xmlns:t=\"{NS_T}\" xmlns:m=\"{NS_M}\">\
         <soap:Header><t:RequestServerVersion Version=\"Exchange2016\"/></soap:Header><soap:Body>{body}</soap:Body></soap:Envelope>"
    );
    let addr = url.trim_start_matches("http://").split('/').next().unwrap().to_owned();
    let mut s = tokio::net::TcpStream::connect(&addr).await.unwrap();
    let req = format!(
        "POST /EWS/Exchange.asmx HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Basic {}\r\nContent-Type: text/xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{envelope}",
        B64.encode(format!("{user}:{password}")),
        envelope.len()
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

/// What an all-day event created through exmail's own EWS (naive local midnights and a `StartTimeZone`, like OWA and
/// Outlook send them) looks like in the store: the form the migration writes.
#[tokio::test(flavor = "multi_thread")]
async fn the_native_form_of_an_all_day_event() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    store.create_account("alice@new.test", "Alice", Some(&ex_auth::hash_password("newpw"))).await.unwrap();
    let url = serve(store.clone(), dir.path(), "new.test", None).await;
    let resp = ews_call(
        &url,
        "alice@new.test",
        "newpw",
        r#"<m:CreateItem SendMeetingInvitations="SendToNone"><m:Items><t:CalendarItem><t:Subject>Native</t:Subject><t:Start>2026-12-24T00:00:00</t:Start><t:End>2026-12-25T00:00:00</t:End><t:IsAllDayEvent>true</t:IsAllDayEvent><t:StartTimeZone Id="Pacific Standard Time"/><t:EndTimeZone Id="Pacific Standard Time"/></t:CalendarItem></m:Items></m:CreateItem>"#,
    )
    .await;
    assert!(resp.contains("NoError"), "{resp}");
    let a = store.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let cal = store.folder_by_role(a, FolderRole::Calendar).await.unwrap().id;
    let c = CalendarItem::from_props(&store.items(a, cal).await.unwrap()[0].props);
    assert!(c.all_day);
    assert_eq!((c.start, c.end), (Some(utc(2026, 12, 24, 8)), Some(utc(2026, 12, 25, 8))));
    assert_eq!(c.timezone.as_deref(), Some("Pacific Standard Time"));
}
