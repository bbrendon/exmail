//! MeetingResponse (the attendee answers a meeting request or a calendar item) and the `MeetingRequest`
//! element of meeting messages in `Sync` / `ItemOperations`.
//!
//! The attendee's side itself is `ex_assist::respond`.

use crate::{Ctx, Fail, Reply, Res, compact_date, email_date, pim, take_root};
use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use ex_assist::{
    Error as AssistError, Host,
    calendar,
    meeting::{self, MeetingInfo},
    respond::{self, Answer, Disposition},
};
use ex_cal::{
    Zone,
    goid::GlobalObjectId,
    ical::{ImportOptions, items_from_calendar},
    imip,
    itip::meeting_type,
    series::Series,
};
use ex_pim::{CalendarItem, RecurrencePattern, RecurrenceRange, ResponseStatus, Weekday};
use ex_store::{Flags, Item};
use ex_wbxml::{
    Element,
    tags::{airsyncbase as ab, email as em, email2 as em2, meetingresponse as mr, search as se},
};

/// A request that Exchange refuses before it looks at the item (`RequestParsingException`): `Result` with
/// status 2 (`MeetingResponse_InvalidMeetingRequest`).
struct Invalid;

/// `SendResponse` and what hangs off it (16.0+).
#[derive(Default, Clone)]
struct Params {
    send: bool,
    comment: Option<String>,
    proposed: Option<(DateTime<Utc>, DateTime<Utc>)>,
    /// `Importance` of the response message (0 low, 1 normal, 2 high).
    importance: Option<u8>,
}

#[derive(Clone)]
struct Request {
    user_response: String,
    request_id: String,
    instance: Option<DateTime<Utc>>,
    params: Params,
}

/// `yyyy-MM-ddTHH:mm:ss.fffZ`, the format of `InstanceId`.
fn parse_instance(s: &str) -> Option<DateTime<Utc>> {
    NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.3fZ").ok().filter(|_| s.len() == 24).map(|n| Utc.from_utc_datetime(&n))
}

/// `yyyyMMddTHHmmssZ`, the format of `ProposedStartTime` / `ProposedEndTime`.
fn parse_proposed(s: &str) -> Option<DateTime<Utc>> {
    NaiveDateTime::parse_from_str(s, "%Y%m%dT%H%M%SZ").ok().filter(|_| s.len() == 16).map(|n| Utc.from_utc_datetime(&n))
}

fn parse_params(req: &Element) -> Result<Params, Invalid> {
    let Some(send) = req.find(mr::SEND_RESPONSE) else { return Ok(Params::default()) };
    let mut p = Params { send: true, ..Params::default() };
    if let Some(i) = send.find(mr::IMPORTANCE) {
        match i.as_str().and_then(|v| v.trim().parse::<u8>().ok()) {
            Some(v @ 0..=2) => p.importance = Some(v),
            _ => return Err(Invalid),
        }
    }
    if let Some(body) = send.find(ab::BODY) {
        if body.children.is_empty() {
            return Err(Invalid);
        }
        match body.text_of(ab::TYPE).filter(|t| !t.is_empty()).map(|t| t.trim().parse::<i64>()) {
            None | Some(Err(_)) => return Err(Invalid),
            Some(Ok(0)) => {}
            Some(Ok(1 | 2)) => match body.text_of(ab::DATA).filter(|d| !d.is_empty()) {
                Some(d) => p.comment = Some(d.to_owned()),
                None => return Err(Invalid),
            },
            Some(Ok(_)) => return Err(Invalid),
        }
    }
    let time = |tag| -> Result<Option<DateTime<Utc>>, Invalid> {
        match send.find(tag) {
            None => Ok(None),
            Some(e) => parse_proposed(e.as_str().unwrap_or("")).map(Some).ok_or(Invalid),
        }
    };
    let (start, end) = (time(mr::PROPOSED_START_TIME)?, time(mr::PROPOSED_END_TIME)?);
    if let (Some(s), Some(e)) = (start, end) {
        p.proposed = Some((s, e));
    }
    Ok(p)
}

/// The request document against the command's schema (`Validator`, meetingresponse-request.xsd). A request that
/// breaks it is answered with the validation reply (one `Result` with status 2) and nothing is processed.
// Live: `InstanceId` is not in the
// schema before 14.1, `SendResponse` not before 16.0.
fn schema_ok(req: &Element, version: u16) -> bool {
    let len_ok = |e: &Element, min: usize, max: usize| {
        let n = e.as_str().map_or(0, |s| s.chars().count());
        (min..=max).contains(&n)
    };
    let mut seen = Vec::new();
    for c in &req.children {
        if seen.contains(&c.tag) {
            return false;
        }
        seen.push(c.tag);
        let ok = match c.tag {
            t if t == mr::COLLECTION_ID || t == mr::REQUEST_ID => len_ok(c, 0, 64),
            t if t == se::LONG_ID => len_ok(c, 1, 256),
            t if t == mr::INSTANCE_ID => version >= 141 && len_ok(c, 24, 24),
            t if t == mr::USER_RESPONSE => matches!(c.as_str().and_then(|s| s.trim().parse::<u8>().ok()), Some(1..=3)),
            t if t == mr::SEND_RESPONSE => version >= 160 && send_response_schema_ok(c),
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    seen.contains(&mr::USER_RESPONSE)
}

fn send_response_schema_ok(e: &Element) -> bool {
    let mut seen = Vec::new();
    for c in &e.children {
        if seen.contains(&c.tag) {
            return false;
        }
        seen.push(c.tag);
        let time = |c: &Element| c.as_str().is_some_and(|s| s.chars().count() == 16);
        let ok = match c.tag {
            t if t == mr::IMPORTANCE => matches!(c.as_str().and_then(|s| s.trim().parse::<u8>().ok()), Some(0..=2)),
            t if t == mr::PROPOSED_START_TIME || t == mr::PROPOSED_END_TIME => time(c),
            t if t == ab::BODY => {
                matches!(c.text_of(ab::TYPE).and_then(|s| s.trim().parse::<u8>().ok()), Some(0..=4)) && c.children.iter().all(|x| x.tag == ab::TYPE || x.tag == ab::DATA)
            }
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    true
}

/// The result of one `Request`.
enum Outcome {
    /// Status 1 with the calendar item id.
    Done(Option<String>),
    Status(i64),
}

fn result_element(long_id: bool, id: &str, status: i64, cal_id: Option<&str>, user_response: &str) -> Element {
    let mut r = Element::new(mr::RESULT).with(Element::text(if long_id { se::LONG_ID } else { mr::REQUEST_ID }, id)).with(Element::text(mr::STATUS, status));
    if status == 1 && user_response != "3" {
        r.push(Element::text(mr::CAL_ID, cal_id.unwrap_or("")));
    }
    r
}

/// `AirSyncUtility`/`ProcessException`: how an attendee-flow error shows. Entities-based answers (16.0+) report
/// a refused request (`InvalidRequestException`, `ObjectNotFoundException`) as 2 and any other failure as 4;
/// `LegacyRespond` reports the refusals it checks itself as 4.
fn status_of(e: &AssistError, legacy: bool) -> i64 {
    match e {
        AssistError::Invalid(code, _) if matches!(*code, "ErrorItemNotFound" | "ErrorNonExistentMailbox") => 2,
        AssistError::Invalid(..) => {
            if legacy {
                4
            } else {
                2
            }
        }
        AssistError::Store(ex_store::Error::NotFound) => 2,
        _ => 4,
    }
}

pub async fn meeting_response(ctx: &Ctx, body: Option<Element>) -> Res {
    let invalid = || Reply::Xml(Element::new(mr::MEETING_RESPONSE).with(Element::new(mr::RESULT).with(Element::text(mr::STATUS, 2))));
    let root = match take_root(body, mr::MEETING_RESPONSE, invalid) {
        Ok(r) => r,
        Err(res) => return res,
    };
    let requests: Vec<&Element> = root.find_all(mr::REQUEST).collect();
    // No Request is the validation reply here; more than MaxRetrievedItems is 400/101.
    if requests.is_empty() {
        return Ok(invalid());
    }
    if requests.len() >= MAX_RETRIEVED_ITEMS {
        return Err(Fail::BAD_REQUEST);
    }

    if !requests.iter().all(|r| schema_ok(r, ctx.version)) {
        return Ok(invalid());
    }

    let mut out = Element::new(mr::MEETING_RESPONSE);
    let mut long_ids: Vec<Request> = Vec::new();
    let mut short_ids: Vec<(String, Vec<Request>)> = Vec::new();
    for req in requests {
        let user_response = req.text_of(mr::USER_RESPONSE).unwrap_or("");
        let collection = req.find(mr::COLLECTION_ID);
        let request_id = req.find(mr::REQUEST_ID);
        let long = req.find(se::LONG_ID);
        let instance = req.find(mr::INSTANCE_ID);
        let id_text = long.or(request_id).and_then(Element::as_str).unwrap_or("");
        let ok = match long {
            Some(l) => l.as_str().is_some_and(|s| !s.is_empty()) && request_id.is_none() && collection.is_none(),
            None => request_id.and_then(Element::as_str).is_some_and(|s| !s.is_empty()) && collection.and_then(Element::as_str).is_some_and(|s| !s.is_empty()),
        } && matches!(user_response, "1" | "2" | "3")
            && instance.is_none_or(|i| i.as_str().is_some_and(|s| !s.is_empty()));
        if !ok {
            let mut r = Element::new(mr::RESULT).with(Element::text(if long.is_some() { se::LONG_ID } else { mr::REQUEST_ID }, id_text));
            r.push(Element::text(mr::STATUS, 2));
            out.push(r);
            continue;
        }
        // An unparsable InstanceId is InvalidDateTime (104) and replaces the whole
        // answer by one Result without a request id (OnExecute's LocalizedException handler; live).
        let instance = match instance.and_then(Element::as_str) {
            None => None,
            Some(s) => match parse_instance(s) {
                Some(i) => Some(i),
                None => return Ok(Reply::Xml(Element::new(mr::MEETING_RESPONSE).with(Element::new(mr::RESULT).with(Element::new(mr::REQUEST_ID)).with(Element::text(mr::STATUS, 104))))),
            },
        };
        let params = if ctx.version >= 160 {
            match parse_params(req) {
                Ok(p) => p,
                Err(Invalid) => {
                    out.push(Element::new(mr::RESULT).with(Element::text(if long.is_some() { se::LONG_ID } else { mr::REQUEST_ID }, id_text)).with(Element::text(mr::STATUS, 2)));
                    continue;
                }
            }
        } else {
            Params::default()
        };
        let r = Request { user_response: user_response.to_owned(), request_id: id_text.to_owned(), instance, params };
        if long.is_some() {
            long_ids.push(r);
        } else {
            let c = collection.and_then(Element::as_str).unwrap_or("").to_owned();
            match short_ids.iter_mut().find(|(k, _)| *k == c) {
                Some((_, v)) => v.push(r),
                None => short_ids.push((c, vec![r])),
            }
        }
    }

    let host = ex_smtp::assist::host(&ctx.state).await.map_err(|e| {
        tracing::error!(error = %e, "meeting host");
        Fail::SERVER_ERROR
    })?;
    // The LongId is the id a Search result carries
    // (`collection:n`, url-decoded; StoreObjectIdDeserializer.Deserialize(UrlDecode(id))); one that does not parse
    // is Sync_ProtocolVersionMismatch (2) with the LongId echoed.
    for r in &long_ids {
        let decoded = String::from_utf8_lossy(&crate::http::percent_decode(&r.request_id)).into_owned();
        let outcome = match crate::search::parse_long_id(&decoded) {
            Some((c, n)) => {
                let resolved = Request { request_id: format!("{c}:{n}"), ..r.clone() };
                respond_one(ctx, &host, &c, &resolved).await?
            }
            None => Outcome::Status(2),
        };
        match outcome {
            Outcome::Done(cal_id) => out.push(result_element(true, &r.request_id, 1, cal_id.as_deref(), &r.user_response)),
            Outcome::Status(n) => out.push(result_element(true, &r.request_id, n, None, &r.user_response)),
        }
    }
    for (collection, list) in &short_ids {
        for r in list {
            match respond_one(ctx, &host, collection, r).await? {
                Outcome::Done(cal_id) => out.push(result_element(false, &r.request_id, 1, cal_id.as_deref(), &r.user_response)),
                Outcome::Status(n) => out.push(result_element(false, &r.request_id, n, None, &r.user_response)),
            }
        }
    }
    Ok(Reply::Xml(out))
}

/// `GlobalSettings.MaxRetrievedItems`.
const MAX_RETRIEVED_ITEMS: usize = 100;

async fn respond_one(ctx: &Ctx, host: &dyn Host, collection: &str, r: &Request) -> Result<Outcome, Fail> {
    let store = ctx.store();
    let aid = ctx.aid();
    let legacy = ctx.version <= 141;
    // A `<short>:<n>` id must belong to the collection it is sent with; a 16.1
    // self-contained id names the item whatever the CollectionId is.
    let Some(crate::serverid::Found { item, .. }) = crate::serverid::find_item(ctx, collection, &r.request_id).await? else {
        return Ok(Outcome::Status(2));
    };
    let class = item.item_class.to_ascii_lowercase();
    let is_calendar = calendar::is_calendar_class(&class);
    // Only IPM.Schedule.Meeting.Request is a MeetingRequest; calendar items are accepted from 14.1.
    let is_request = class.starts_with("ipm.schedule.meeting.request");
    if !is_request && !(is_calendar && ctx.version >= 141) {
        return Ok(Outcome::Status(2));
    }
    // The instance names an occurrence of a recurring meeting in the calendar.
    let mut occurrence = None;
    if let (Some(instance), true) = (r.instance, is_calendar) {
        let c = CalendarItem::from_props(&item.props);
        if c.recurrence.is_none() {
            // NoRecurrenceInCalendar (146): a result of its own (live), the other requests go on.
            return Ok(Outcome::Status(146));
        }
        if !(c.is_meeting || !c.attendees.is_empty()) {
            return Ok(Outcome::Status(2));
        }
        if Series::from_item(&c).ok().and_then(|s| s.occurrence_at(instance)).is_none() {
            return Ok(Outcome::Status(2));
        }
        occurrence = Some(instance);
    }
    let status = match r.user_response.as_str() {
        "1" => ResponseStatus::Accepted,
        "2" => ResponseStatus::Tentative,
        _ => ResponseStatus::Declined,
    };
    let me = host.mailbox(aid);
    let info: Option<MeetingInfo> = meeting::info_of(&item);
    if legacy && is_request {
        // A delegated copy is not answered from a device.
        if let (Some(rep), Some(me)) = (info.as_ref().and_then(|i| i.represents.as_deref()), me.as_ref())
            && !me.owns(rep)
        {
            return Ok(Outcome::Status(4));
        }
    }
    if !legacy && r.params.send {
        // A response nobody asked for.
        let requested = if is_calendar { CalendarItem::from_props(&item.props).response_requested != Some(false) } else { info.as_ref().is_none_or(|i| i.response_requested) };
        if !requested {
            return Ok(Outcome::Status(2));
        }
    }
    // Without it nothing is composed at all.
    let send = !legacy && r.params.send;
    let answer = Answer { comment: r.params.comment.clone(), proposed: r.params.proposed, instance: occurrence, importance: r.params.importance, ..Answer::new(status) };
    if !legacy && is_request {
        let _ = store.set_flags(aid, item.id, item.flags.with(Flags::SEEN), None).await;
    }
    let disposition = if send { Disposition::SendAndSaveCopy } else { Disposition::None };
    let done = match respond::respond(host, aid, aid, &item, &answer, disposition).await {
        Ok(d) => d,
        Err(e) => {
            tracing::debug!(error = %e, "MeetingResponse");
            return Ok(Outcome::Status(status_of(&e, legacy)));
        }
    };
    let cal_id = match &done.calendar {
        Some(c) if status != ResponseStatus::Declined => {
            let short = ctx.dev.ensure_short(c.folder_id).await?;
            Some(ctx.dev.server_id(&short, c.folder_id, c.id, ctx.version).await?.1)
        }
        _ => None,
    };
    Ok(Outcome::Done(cal_id))
}

// ---------------------------------------------------------------------- the MeetingRequest element

fn airsync_message_type(t: u32) -> i64 {
    match t {
        meeting_type::REQUEST => 1,
        meeting_type::FULL => 2,
        meeting_type::INFO => 3,
        meeting_type::OUT_OF_DATE => 4,
        meeting_type::DELEGATOR_COPY => 5,
        // None and SilentUpdate are Unspecified.
        _ => 0,
    }
}

/// The calendar object of the message (its iCalendar part), read like the attendant does.
fn calendar_of(raw: &[u8]) -> Option<(CalendarItem, Option<DateTime<Utc>>)> {
    use ex_cal::ical::Method;
    let ex = imip::extract(raw).ok()?;
    let cal = ex.calendars().into_iter().find(|c| matches!(c.method, Some(Method::Request | Method::Cancel | Method::Reply | Method::Counter | Method::DeclineCounter | Method::Refresh)))?;
    let imp = items_from_calendar(&cal, &ImportOptions::new(Zone::utc(), Utc::now())).into_iter().next()?;
    Some((imp.item, imp.recurrence_id))
}

fn recurrence_element(r: &ex_pim::Recurrence, version: u16) -> Element {
    let (typ, mask, dom, week, month) = match &r.pattern {
        RecurrencePattern::Daily => (0, None, None, None, None),
        RecurrencePattern::Weekly { days } => (1, Some(Weekday::mask(days)), None, None, None),
        RecurrencePattern::MonthlyByDate { day } => (2, None, Some(*day), None, None),
        RecurrencePattern::MonthlyByWeekday { week, days } => (3, Some(Weekday::mask(days)), None, Some(*week), None),
        RecurrencePattern::YearlyByDate { month, day } => (5, None, Some(*day), None, Some(*month)),
        RecurrencePattern::YearlyByWeekday { month, week, days } => (6, Some(Weekday::mask(days)), None, Some(*week), Some(*month)),
    };
    let mut e = Element::new(em::RECURRENCE).with(Element::text(em::TYPE, typ)).with(Element::text(em::INTERVAL, r.interval.max(1)));
    match &r.range {
        RecurrenceRange::Until { date } => e.push(Element::text(em::UNTIL, compact_date(*date))),
        RecurrenceRange::Count { occurrences } => e.push(Element::text(em::OCCURRENCES, occurrences)),
        RecurrenceRange::NoEnd => {}
    }
    if let Some(w) = week {
        e.push(Element::text(em::WEEK_OF_MONTH, w));
    }
    if let Some(d) = dom {
        e.push(Element::text(em::DAY_OF_MONTH, d));
    }
    if let Some(m) = mask {
        e.push(Element::text(em::DAY_OF_WEEK, m));
    }
    if let Some(m) = month {
        e.push(Element::text(em::MONTH_OF_YEAR, m));
    }
    if version >= 141 {
        e.push(Element::text(em2::FIRST_DAY_OF_WEEK, r.first_day_of_week.map_or(0, |d| d as u8)));
    }
    e
}

/// The `Email:MeetingRequest` element of a meeting message, or `None` for any other message.
pub fn meeting_request_element(item: &Item, raw: &[u8], version: u16, display_from: impl Fn(&str, &str) -> String) -> Option<Element> {
    if !meeting::is_meeting_class(&item.item_class) {
        return None;
    }
    let info = meeting::info_of(item);
    let parsed = calendar_of(raw);
    if info.is_none() && parsed.is_none() {
        return None;
    }
    let c = parsed.as_ref().map(|(c, _)| c.clone()).unwrap_or_default();
    let recurrence_id = parsed.as_ref().and_then(|(_, r)| *r);
    let start = info.as_ref().and_then(|i| i.start_whole).or(c.start);
    let end = info.as_ref().and_then(|i| i.end_whole).or(c.end);
    let all_day = info.as_ref().map_or(c.all_day, |i| i.is_all_day);
    let location = info.as_ref().map(|i| i.location.clone()).filter(|l| !l.is_empty()).unwrap_or_else(|| c.location.clone());
    let dtstamp = c.dtstamp.or(info.as_ref().and_then(|i| i.appointment_sequence_time)).or(item.received_at.into());
    let mut mr_el = Element::new(em::MEETING_REQUEST);
    mr_el.push(Element::text(em::ALL_DAY_EVENT, i32::from(all_day)));
    if let Some(s) = start {
        mr_el.push(Element::text(em::START_TIME, email_date(s)));
    }
    if let Some(d) = dtstamp {
        mr_el.push(Element::text(em::DT_STAMP, email_date(d)));
    }
    if let Some(e) = end {
        mr_el.push(Element::text(em::END_TIME, email_date(e)));
    }
    // InstanceType: 0 single, 1 recurring master, 3 exception (an occurrence message without its master).
    let instance_type = if c.recurrence.is_some() {
        1
    } else if recurrence_id.is_some() {
        3
    } else {
        0
    };
    mr_el.push(Element::text(em::INSTANCE_TYPE, instance_type));
    if !location.is_empty() {
        if version < 160 {
            mr_el.push(Element::text(em::LOCATION, &location));
        } else {
            mr_el.push(Element::new(ab::LOCATION).with(Element::text(ab::DISPLAY_NAME, &location)));
        }
    }
    let organizer = c.organizer.as_ref().filter(|o| !o.email.is_empty()).map(|o| display_from(&o.name, &o.email)).or_else(|| info.as_ref().filter(|i| !i.organizer.is_empty()).map(|i| display_from("", &i.organizer)));
    if let Some(o) = organizer {
        mr_el.push(Element::text(em::ORGANIZER, o));
    }
    if let Some(r) = recurrence_id.filter(|_| instance_type == 3) {
        mr_el.push(Element::text(em::RECURRENCE_ID, email_date(r)));
    }
    if let Some(m) = c.reminder_minutes {
        let secs = u64::from(m) * 60;
        // More than two weeks is reset to 15 minutes.
        mr_el.push(Element::text(em::REMINDER, if secs > 1_209_600 { 900 } else { secs }));
    }
    let requested = info.as_ref().map_or_else(|| c.response_requested != Some(false), |i| i.response_requested) && c.response_requested != Some(false);
    mr_el.push(Element::text(em::RESPONSE_REQUESTED, i32::from(requested)));
    if let Some(r) = &c.recurrence {
        mr_el.push(Element::new(em::RECURRENCES).with(recurrence_element(r, version)));
    }
    mr_el.push(Element::text(em::SENSITIVITY, c.sensitivity.eas()));
    // The organizer's intended free/busy value (IntendedFreeBusyStatus), not the tentative one of the request.
    let intended = match c.extra.get("intended_busy").and_then(|v| v.as_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("free") => 0,
        Some("tentative") => 1,
        Some("busy") => 2,
        Some("oof") => 3,
        Some("workingelsewhere") => 4,
        _ => c.busy.eas(),
    };
    mr_el.push(Element::text(em::BUSY_STATUS, intended));
    mr_el.push(Element::text(em::TIME_ZONE, pim::time_zone_blob(&c)));
    let goid = info.as_ref().map(|i| i.global_object_id.clone()).filter(|g| !g.is_empty()).or_else(|| c.global_object_id.clone());
    if version < 160
        && let Some(g) = &goid
    {
        mr_el.push(Element::text(em::GLOBAL_OBJ_ID, g));
    }
    // The
    // iCalendar of the request always says FALSE (VEvent.DemoteXDisallowCounter), so only TRUE is the property set (live:
    // a request from a device-made meeting has no element).
    if version >= 140 && c.allow_new_time_proposal == Some(false) {
        mr_el.push(Element::text(em::DISALLOW_NEW_TIME_PROPOSAL, 1));
    }
    if version >= 141 {
        let t = info.as_ref().map_or(meeting_type::EMPTY, |i| i.meeting_type);
        mr_el.push(Element::text(em2::MEETING_MESSAGE_TYPE, airsync_message_type(t)));
    }
    if version >= 160
        && let Some(g) = goid.as_deref().and_then(|g| GlobalObjectId::from_base64(g).ok())
    {
        mr_el.push(Element::text(ex_wbxml::tags::calendar::UID, g.uid()));
    }
    if version >= 161
        && let Some(i) = info.as_ref().filter(|i| i.counter_proposal)
    {
        if let Some(s) = i.proposed_start {
            mr_el.push(Element::text(mr::PROPOSED_START_TIME, compact_date(s)));
        }
        if let Some(e) = i.proposed_end {
            mr_el.push(Element::text(mr::PROPOSED_END_TIME, compact_date(e)));
        }
    }
    Some(mr_el)
}
