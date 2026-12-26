//! Delivery reports: `/ecp/PersonalSettings/{MessageTrackingSearch,MessageTrackingReport,RecipientTrackingDetails}.svc`.
//!
//!
//! Every call runs the cmdlet as the caller first: its role check, parameter check, access check and errors are the
//! answer. Only a run that succeeded is read again for the typed values.

use super::{Args, Results, Row, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::Fault;
use ex_directory::shell::Value;
use ex_directory::shell::tracking_report::{self, DeliveryReport, Get, Search, Typed};
use ex_directory::transport::report::{EventType, Shown, Status};

const SEARCH: &str = "/ecp/personalsettings/messagetrackingsearch.svc";
const REPORT: &str = "/ecp/personalsettings/messagetrackingreport.svc";
const DETAILS: &str = "/ecp/personalsettings/recipienttrackingdetails.svc";

const SEARCH_ROLE: &str = "Search-MessageTrackingReport?ResultSize&Identity&MessageId&Subject&Sender&Recipients@R:Self";
const LIST_ROLE: &str = "Get-MessageTrackingReport?ResultSize&Identity&Status&Recipients@R:Self";
const OBJECT_ROLE: &str = "Get-MessageTrackingReport?ResultSize&Identity&Recipients@R:Self";
const DETAILS_ROLE: &str = "Get-MessageTrackingReport?Identity&ReportTemplate&RecipientPathFilter@R:Self";

/// `MessageTrackingReports.MaxResultSize`.
const MAX_IN_LIST: usize = 30;

pub fn is_path(path: &str) -> bool {
    [SEARCH, REPORT, DETAILS].contains(&path)
}

pub async fn call(host: &LiveHost, path: &str, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    let (role, m): (&str, &str) = match (path, method.to_ascii_lowercase().as_str()) {
        (SEARCH, "getlist") => (SEARCH_ROLE, "GetList"),
        (REPORT, "getlist") => (LIST_ROLE, "GetList"),
        (REPORT, "getobject") => (OBJECT_ROLE, "GetObject"),
        (DETAILS, "getobject") => (DETAILS_ROLE, "GetObject"),
        _ => return Ok(None),
    };
    let args = parse_args(m, body)?;
    if !host.is_in_role(role) {
        return Err(Fault::denied());
    }
    match (path, m) {
        (SEARCH, _) => search(host, &args).await,
        (REPORT, "GetList") => status_list(host, &args).await,
        (REPORT, _) => report_object(host, &args).await,
        _ => details(host, &args).await.map(|(json, _)| json),
    }
    .map(Some)
}

fn member<'a>(v: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
    v.as_object()?.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)
}

fn text<'a>(v: &'a serde_json::Value, name: &str) -> Option<&'a str> {
    member(v, name)?.as_str()
}

/// `Identity.RawIdentity` of a request's identity object.
fn raw_identity(v: &serde_json::Value) -> Option<&str> {
    text(v, "RawIdentity")
}

/// `ToArrayOfStrings`: the addresses of a picker's text.
fn addresses(s: &str) -> Vec<String> {
    s.split([',', ';']).map(str::trim).filter(|a| !a.is_empty()).map(str::to_owned).collect()
}

/// `WebServiceParameters.CanSetParameter`.
fn can_set(host: &LiveHost, cmdlet: &str, parameter: &str) -> bool {
    host.is_in_role(&format!("{cmdlet}?{parameter}"))
}

async fn search(host: &LiveHost, args: &Args) -> Result<String, Fault> {
    const CMDLET: &str = "Search-MessageTrackingReport";
    let null = serde_json::Value::Null;
    let filter = args.get("filter").unwrap_or(&null);
    let mut r = Results::new("MessageTrackingSearchResultRow");
    // `OnDeserializing`: the mailbox searched is the executing user unless the client names another (the picker of the
    // administrators' page); `ResultSizeFilter`'s default.
    let identity = match member(filter, "Identity") {
        Some(v) => raw_identity(v).unwrap_or_default().to_owned(),
        None => host.executing_guid().await.unwrap_or_default(),
    };
    let size = member(filter, "ResultSize").and_then(serde_json::Value::as_i64).unwrap_or(500);
    let bypass = can_set(host, CMDLET, "BypassDelegateChecking");
    let given = |n: &str| text(filter, n).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let s = Search {
        identity,
        sender: given("Sender"),
        recipients: given("Recipients").map(|v| addresses(&v)).unwrap_or_default(),
        subject: given("Subject"),
        message_id: None,
        result_size: usize::try_from(size).ok(),
        bypass,
        do_not_resolve: false,
    };
    let mut params = vec![("Identity".to_owned(), Value::Str(s.identity.clone())), ("ResultSize".to_owned(), Value::Int(size))];
    if let Some(v) = &s.sender {
        params.push(("Sender".to_owned(), Value::Str(v.clone())));
    }
    if !s.recipients.is_empty() {
        params.push(("Recipients".to_owned(), Value::List(s.recipients.clone())));
    }
    if let Some(v) = &s.subject {
        params.push(("Subject".to_owned(), Value::Str(v.clone())));
    }
    if let Some(v) = given("MessageEntryId") {
        params.push(("MessageEntryId".to_owned(), Value::Str(v)));
    }
    if bypass {
        params.push(("BypassDelegateChecking".to_owned(), Value::Bool(true)));
    }
    let (ran, typed) = tracking_report::typed(r.run(host, CMDLET, params)).await;
    if ran.is_none() {
        return Ok(r.json());
    }
    let time = host.user_time().await;
    let shown = |t: chrono::DateTime<chrono::Utc>| V::Str(time.as_ref().map_or_else(String::new, |u| u.show_naive(t.naive_utc())));
    let mut found = match typed {
        Some(Typed::Search(found)) => found,
        _ => Vec::new(),
    };
    // `SortOptions.GetSortFunction` over the row's properties.
    if let Some(sort) = args.get("sort").filter(|s| s.is_object()) {
        let property = text(sort, "PropertyName").unwrap_or_default().to_ascii_lowercase();
        let key = match property.as_str() {
            "subject" => Some(0),
            "fromdisplayname" => Some(1),
            "recipientdisplaynames" => Some(2),
            "submitteddatetime" | "submittedutcdatetime" => Some(3),
            "" => None,
            _ => return Err(Fault::Fault("The server can't sort by the requested property.".to_owned())),
        };
        if let Some(key) = key {
            let of = |f: &ex_directory::shell::tracking_report::Found| match key {
                0 => f.subject.to_lowercase(),
                1 => f.from_name.to_lowercase(),
                2 => f.recipient_names.join(";").to_lowercase(),
                _ => f.submitted.format("%Y%m%d%H%M%S%.9f").to_string(),
            };
            found.sort_by_cached_key(of);
            if member(sort, "Direction").and_then(serde_json::Value::as_i64) == Some(1) {
                found.reverse();
            }
        }
    }
    r.output = found
        .into_iter()
        .map(|f| {
            let fields = vec![
                ("FromDisplayName".to_owned(), V::Str(f.from_name)),
                ("RecipientDisplayNames".to_owned(), V::Str(f.recipient_names.join(";"))),
                ("Subject".to_owned(), V::Str(f.subject.clone())),
                ("SubmittedDateTime".to_owned(), shown(f.submitted)),
            ];
            ("MessageTrackingSearchResultRow:ECP".to_owned(), V::Id { raw: f.id, display: f.subject }, fields)
        })
        .collect();
    Ok(r.json())
}

/// Runs `Get-MessageTrackingReport` and reads the report of a successful run.
async fn run_report(host: &LiveHost, r: &mut Results, g: &Get) -> Option<DeliveryReport> {
    let mut params = vec![("Identity".to_owned(), Value::Str(g.identity.clone()))];
    if let Some(n) = g.result_size {
        params.push(("ResultSize".to_owned(), Value::Int(n as i64)));
    }
    if g.bypass {
        params.push(("BypassDelegateChecking".to_owned(), Value::Bool(true)));
    }
    if g.verbose {
        params.push(("DetailLevel".to_owned(), Value::Str("Verbose".to_owned())));
    }
    if !g.recipients.is_empty() {
        params.push(("Recipients".to_owned(), Value::List(g.recipients.clone())));
    }
    if let Some(s) = g.status {
        let name = match s {
            Status::Unsuccessful => "Unsuccessful",
            Status::Pending => "Pending",
            Status::Delivered => "Delivered",
            Status::Transferred => "Transferred",
            Status::Read => "Read",
        };
        params.push(("Status".to_owned(), Value::Str(name.to_owned())));
    }
    if g.path {
        params.push(("ReportTemplate".to_owned(), Value::Str("RecipientPath".to_owned())));
    }
    if let Some(a) = &g.path_filter {
        params.push(("RecipientPathFilter".to_owned(), Value::Str(a.clone())));
    }
    let (ran, typed) = tracking_report::typed(r.run(host, "Get-MessageTrackingReport", params)).await;
    ran?;
    match typed {
        Some(Typed::Report(report)) => Some(*report),
        _ => None,
    }
}

/// The filter's and the parameters' common part: bypass and verbose where the caller's roles allow them.
fn report_parameters(host: &LiveHost, identity: &str) -> Get {
    const CMDLET: &str = "Get-MessageTrackingReport";
    Get {
        identity: identity.to_owned(),
        bypass: can_set(host, CMDLET, "BypassDelegateChecking"),
        verbose: can_set(host, CMDLET, "DetailLevel"),
        ..Get::default()
    }
}

/// `LocalizedDescriptionAttribute.FromEnumForOwaOption(typeof(_DeliveryStatus), ..)`: the string id of the value's
/// `TrackingStringsLocDescription` in `OwaOptionEnumStrings`.
fn status_text(host: &LiveHost, s: Status) -> String {
    let id = match s {
        Status::Unsuccessful => "StatusUnsuccessFul",
        Status::Pending => "StatusPending",
        Status::Delivered => "StatusDelivered",
        Status::Transferred => "StatusTransferred",
        Status::Read => "StatusRead",
    };
    host.table_string("OwaOptionEnumStrings", id).unwrap_or_default()
}

/// `MessageTrackingReportRow.CreateRecipientStatusRows`: sorted by `RecipientDeliveryStatus`.
async fn status_rows(host: &LiveHost, report: &DeliveryReport) -> Vec<Row> {
    let time = host.user_time().await;
    let mut events: Vec<&Shown> = report.events.iter().collect();
    events.sort_by_key(|s| match s.event.status {
        Status::Unsuccessful => 0,
        Status::Pending => 1,
        Status::Delivered => 2,
        Status::Transferred => 3,
        Status::Read => 4,
    });
    events
        .into_iter()
        .map(|s| {
            let e = &s.event;
            let fields = vec![
                ("Date".to_owned(), V::Str(time.as_ref().map_or_else(String::new, |u| u.show_naive(e.date.naive_utc())))),
                ("DeliveryStatus".to_owned(), V::Str(status_text(host, e.status))),
                ("RecipientDisplayName".to_owned(), V::Str(e.display_name.clone())),
                ("RecipientEmail".to_owned(), V::Str(e.recipient.clone())),
            ];
            let id = V::Id { raw: format!("{},Recip={}", report.id, e.recipient), display: e.recipient.clone() };
            ("RecipientStatusRow:ECP".to_owned(), id, fields)
        })
        .collect()
}

fn object_value(r: &Row) -> V {
    let mut members = vec![("__type".to_owned(), V::Str(r.0.clone())), ("Identity".to_owned(), r.1.clone())];
    members.extend(r.2.iter().cloned());
    V::Obj(members)
}

async fn status_list(host: &LiveHost, args: &Args) -> Result<String, Fault> {
    let null = serde_json::Value::Null;
    let filter = args.get("filter").unwrap_or(&null);
    let mut r = Results::new("RecipientStatusRow");
    let mut g = report_parameters(host, text(filter, "Identity").unwrap_or_default());
    g.result_size = Some(member(filter, "ResultSize").and_then(serde_json::Value::as_i64).and_then(|n| usize::try_from(n).ok()).unwrap_or(MAX_IN_LIST));
    // `RecipientDeliveryStatus.All` (99) sets no status.
    g.status = match member(filter, "RecipientStatus").and_then(serde_json::Value::as_i64) {
        Some(0) => Some(Status::Unsuccessful),
        Some(1) => Some(Status::Pending),
        Some(2) => Some(Status::Delivered),
        Some(4) => Some(Status::Read),
        Some(3) => Some(Status::Transferred),
        _ => None,
    };
    g.recipients = text(filter, "SearchText").or_else(|| text(filter, "Recipients")).map(addresses).unwrap_or_default();
    let Some(report) = run_report(host, &mut r, &g).await else { return Ok(r.json()) };
    r.output = status_rows(host, &report).await;
    if let Some(sort) = args.get("sort").filter(|s| s.is_object()) {
        let property = text(sort, "PropertyName").unwrap_or_default();
        let name = ["RecipientDisplayName", "RecipientEmail", "DeliveryStatus", "Date"].into_iter().find(|n| n.eq_ignore_ascii_case(property));
        if let Some(name) = name {
            r.output.sort_by_cached_key(|row| row.2.iter().find(|(k, _)| k == name).map(|(_, v)| v.to_text().to_lowercase()));
            if member(sort, "Direction").and_then(serde_json::Value::as_i64) == Some(1) {
                r.output.reverse();
            }
        }
    }
    Ok(r.json())
}

/// `RecipientMessageTrackingReportId.ParseRawIdentity`.
fn split_recipient(raw: &str) -> (&str, Option<&str>) {
    match raw.rfind(",Recip=") {
        Some(at) if at > 0 => (&raw[..at], Some(&raw[at + ",Recip=".len()..])),
        _ => (raw, None),
    }
}

async fn report_object(host: &LiveHost, args: &Args) -> Result<String, Fault> {
    let raw = args.get("identity").and_then(raw_identity).ok_or_else(|| super::fault_if_null("identity"))?;
    let (id, recipient) = split_recipient(raw);
    let mut r = Results::new("MessageTrackingReportRow");
    let mut g = report_parameters(host, id);
    g.result_size = Some(MAX_IN_LIST);
    g.recipients = recipient.filter(|a| !a.is_empty()).map(|a| vec![a.to_owned()]).unwrap_or_default();
    let Some(report) = run_report(host, &mut r, &g).await else { return Ok(r.json()) };
    let time = host.user_time().await;
    let count = |n: usize| V::Int(n as i64);
    let counts = V::Obj(vec![
        ("__type".to_owned(), V::Str("RecipientCounts:ECP".to_owned())),
        ("Delivered".to_owned(), count(report.delivered)),
        ("MaxRecipientsInList".to_owned(), count(MAX_IN_LIST)),
        ("Pending".to_owned(), count(report.pending)),
        ("Total".to_owned(), count(report.delivered + report.pending + report.transferred + report.unsuccessful)),
        ("Transferred".to_owned(), count(report.transferred)),
        ("Unsuccessful".to_owned(), count(report.unsuccessful)),
    ]);
    let statuses = status_rows(host, &report).await.iter().map(object_value).collect();
    let fields = vec![
        ("FromDisplayName".to_owned(), V::Str(report.from_name.clone())),
        ("RecipientCounts".to_owned(), counts),
        ("RecipientDisplayNames".to_owned(), V::Str(report.recipient_names.join(";"))),
        ("RecipientStatuses".to_owned(), V::List(statuses)),
        ("Subject".to_owned(), V::Str(report.subject.clone())),
        ("SubmittedDateTime".to_owned(), V::Str(time.as_ref().map_or_else(String::new, |u| u.show_naive(report.submitted.naive_utc())))),
    ];
    let title = host.table_string("OwaOptionStrings", "DeliveryReport").unwrap_or_default();
    r.output = vec![("MessageTrackingReportRow:ECP".to_owned(), V::Id { raw: report.id, display: title }, fields)];
    Ok(r.json())
}

/// `TrackingEventType` of the event and `RecipientTrackingEventRow.GetLocalizedStringForEventType`.
fn event_kind(t: EventType) -> (i64, &'static str) {
    match t {
        EventType::Submit => (7, "MessageTrackingSubmitEvent"),
        EventType::Expand => (5, "MessageTrackingDLExpandedEvent"),
        EventType::Deliver => (3, "MessageTrackingDeliveredEvent"),
        EventType::Fail => (2, "MessageTrackingFailedEvent"),
        EventType::Pending => (12, "MessageTrackingPendingEvent"),
        EventType::Transferred => (13, "MessageTrackingTransferredEvent"),
    }
}

/// The answer of `GetObject` for the report page (`{"Json":..,"Servers":[..]}`): `TrackingEventRow.Server` is read by
/// the page only. The same role and access checks as the service. `None`: the service faults.
pub async fn detail_page(host: &LiveHost, identity: &str) -> Option<String> {
    if !host.is_in_role(DETAILS_ROLE) {
        return None;
    }
    let body = serde_json::json!({"identity": {"RawIdentity": identity, "DisplayName": identity}}).to_string();
    let args = parse_args("GetObject", body.as_bytes()).ok()?;
    let (json, servers) = details(host, &args).await.ok()?;
    let groups = owned_groups(host, &json).await;
    Some(serde_json::json!({"Json": json, "Servers": servers, "OwnedGroups": groups}).to_string())
}

/// `DeliveryReportDetailProperties.AddEditGroupLink`: the roles it asks for.
const EDIT_GROUPS_ROLE: &str = "Get-DistributionGroup@R:MyDistributionGroups+Get-Group@R:MyDistributionGroups";
const OWNED_GROUP_ROLE: &str = "Get-Recipient?Identity&Filter@R:MyDistributionGroups";
const EXPAND: i64 = 5;

/// `RecipientTrackingDetails.GetOwnedDistributionGroup` for each event: for an expansion of a group the caller owns, the
/// group's identity; else `null`. `Get-Recipient -Filter "ManagedBy -eq '<the caller's DN>'"`, run as the caller.
async fn owned_groups(host: &LiveHost, json: &str) -> Vec<Option<String>> {
    let answer: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let Some(events) = answer.pointer("/Output/0/Events").and_then(serde_json::Value::as_array) else { return Vec::new() };
    let expanded = |e: &serde_json::Value| (e["TrackingEvent"] == EXPAND).then(|| e["EventData"][0].as_str().map(str::to_owned)).flatten();
    let none = vec![None; events.len()];
    if !events.iter().any(|e| expanded(e).is_some()) || !host.is_in_role(EDIT_GROUPS_ROLE) || !host.is_in_role(OWNED_GROUP_ROLE) {
        return none;
    }
    let (dn, _) = super::groups::executing_recipient(host).await;
    if dn.is_empty() {
        return none;
    }
    // (the filter alone: this server's `Get-Recipient` does not apply a filter beside an `Identity`)
    let params = vec![
        ("Filter".to_owned(), Value::Str(format!("ManagedBy -eq '{}'", dn.replace('\'', "''")))),
        ("ResultSize".to_owned(), Value::Str("Unlimited".to_owned())),
    ];
    let mut r = Results::new("RecipientRow");
    let Some(owned) = r.run(host, "Get-Recipient", params).await else { return none };
    events
        .iter()
        .map(|e| {
            let address = expanded(e)?;
            let group = owned.iter().find(|o| super::groups::field(o, "PrimarySmtpAddress").to_text().eq_ignore_ascii_case(&address))?;
            Some(super::groups::field(group, "Guid").to_text()).filter(|g| !g.is_empty())
        })
        .collect()
}

async fn details(host: &LiveHost, args: &Args) -> Result<(String, Vec<String>), Fault> {
    let raw = args.get("identity").and_then(raw_identity).ok_or_else(|| super::fault_if_null("identity"))?;
    let (id, recipient) = split_recipient(raw);
    // `throw new FaultException(new ArgumentException("Identity").Message)`
    let Some(recipient) = recipient.filter(|a| !a.is_empty()) else { return Err(Fault::Fault("Identity".to_owned())) };
    let mut r = Results::new("RecipientTrackingEventRow");
    let mut g = report_parameters(host, id);
    g.path = true;
    g.path_filter = Some(recipient.to_owned());
    let Some(report) = run_report(host, &mut r, &g).await else { return Ok((r.json(), Vec::new())) };
    let Some(last) = report.events.last() else { return Ok((r.json(), Vec::new())) };
    let time = host.user_time().await;
    let events = report
        .events
        .iter()
        .map(|s| {
            let e = &s.event;
            let (kind, string) = event_kind(e.desc.event_type());
            let data = if e.data.is_empty() { V::Null } else { V::List(e.data.iter().map(|d| V::Str(d.clone())).collect()) };
            V::Obj(vec![
                ("__type".to_owned(), V::Str("TrackingEventRow:ECP".to_owned())),
                ("EventData".to_owned(), data),
                ("EventDateTime".to_owned(), V::Str(time.as_ref().map_or_else(String::new, |u| u.show_naive(e.date.naive_utc())))),
                ("EventDescription".to_owned(), V::Str(s.description.clone())),
                ("EventTypeDescription".to_owned(), V::Str(host.table_string("OwaOptionStrings", string).unwrap_or_default())),
                ("TrackingEvent".to_owned(), V::Int(kind)),
            ])
        })
        .collect();
    // `RtlUtil.ConvertToDecodedBidiString` of "name (address)" (lab: marks around the parenthesis).
    let name = format!("{} \u{200e}({})\u{200e}", last.event.display_name, last.event.recipient);
    let fields = vec![("Events".to_owned(), V::List(events)), ("RecipientDisplayNameAndEmail".to_owned(), V::Str(name))];
    r.output = vec![("RecipientTrackingEventRow:ECP".to_owned(), V::Null, fields)];
    let servers = report.events.iter().map(|s| s.event.server.clone()).collect();
    Ok((r.json(), servers))
}
