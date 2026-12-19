//! The calendar calls of the OWA client: `GetCalendarView` and `GetCalendarFolders`.
//!
//! `GetCalendarView` (`Microsoft.Exchange.Services.Wcf.GetCalendarView`) reads the events of one calendar folder between
//! `RangeStart` and `RangeEnd` and answers them as `EwsCalendarItemType`s built from the entities
//! (`GetEwsCalendarItemTypesFromEvents`, `CalendarEventTranslator`), sorted by start (`SortByStartTimeComparer`). That is not the
//! EWS `Default` shape of a `FindItem`: the client reads `ParentFolderId`, `FreeBusyType`, `ResponseType`, an `EnhancedLocation`
//! `Location` and so on (lab capture `GetCalendarView`, 67 events). exmail asks its EWS `FindItem` (CalendarView) for the
//! properties and puts them into that shape.

use crate::{Req, actions::Answer, service};
use chrono::{DateTime, NaiveDateTime, Utc};
use ex_store::Account;
use serde_json::{Map, Value, json};

const MY_CALENDARS: &str = "0006f0b7-0000-0000-c000-000000000046";
const OTHER_CALENDARS: &str = "0006f0b8-0000-0000-c000-000000000046";

pub(crate) fn server_version_info() -> Value {
    json!({"MajorVersion": 15, "MinorVersion": 2, "MajorBuildNumber": 2562, "MinorBuildNumber": 57, "Version": "V2017_07_11"})
}

/// The fault of a request the service cannot read (no calendar id, a range that is not a date and time).
pub(crate) fn fault() -> Answer {
    Answer::Fault("ServiceArgumentException", "The request is invalid.")
}

/// `CallContext.RequestTimeZone` of the request: the `TimeZoneContext` of the JSON `Header` (the calendar calls are body-header
/// services, lab: `TimeZoneContext.TimeZoneDefinition.Id`). UTC without one.
pub(crate) fn request_zone(req: &Value) -> ex_cal::Zone {
    let id = req.pointer("/Header/TimeZoneContext/TimeZoneDefinition/Id").and_then(Value::as_str).map(str::trim).filter(|i| !i.is_empty());
    match id {
        None => ex_cal::Zone::utc(),
        Some(i) if i.eq_ignore_ascii_case("UTC") || i.eq_ignore_ascii_case("tzone://Microsoft/Utc") => ex_cal::Zone::utc(),
        Some(i) => ex_cal::Zone::resolve(i).unwrap_or_else(|| {
            tracing::warn!(zone = i, "GetCalendarView: unknown request time zone, the view is read in UTC");
            ex_cal::Zone::utc()
        }),
    }
}

/// `ExDateTime.Parse(RequestTimeZone, s, InvariantInfo)`: a time with an offset (or `Z`) is exact, one without is a wall-clock time
/// of the request's time zone.
pub(crate) fn parse_in_zone(zone: &ex_cal::Zone, s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(d.with_timezone(&Utc));
    }
    let n = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .or_else(|| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").ok().and_then(|d| d.and_hms_opt(0, 0, 0)))?;
    Some(zone.local_to_utc(n))
}

/// `ExDateTime.ToISOString`: local time of the request zone with its offset, `Z` for UTC.
pub(crate) fn iso_string(zone: &ex_cal::Zone, t: DateTime<Utc>) -> String {
    if zone.is_utc() {
        return t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    }
    let off = zone.offset_at(t);
    let local = zone.to_local(t).format("%Y-%m-%dT%H:%M:%S");
    let m = off.abs() / 60;
    format!("{local}{}{:02}:{:02}", if off < 0 { '-' } else { '+' }, m / 60, m % 60)
}

/// The properties the view asks of the EWS `FindItem` (`CalendarEventTranslator`'s set).
pub(crate) const PROPERTIES: &[&str] = &[
    "ItemParentId", "ItemClass", "Subject", "Importance", "Sensitivity", "Categories", "DateTimeCreated", "ReminderIsSet",
    "ReminderMinutesBeforeStart", "HasAttachments", "ItemEffectiveRights", "ItemLastModifiedTime", "InstanceKey", "Preview", "Start", "End",
    "IsAllDayEvent", "LegacyFreeBusyStatus", "IsMeeting", "IsCancelled", "IsRecurring", "MeetingRequestWasSent", "IsResponseRequested",
    "CalendarItemType", "MyResponseType", "Organizer", "AllowNewTimeProposal", "IsOnlineMeeting", "Location", "UID", "StartTimeZone",
];

/// `EnhancedLocation` of a plain location name (`LocationSource` none, a private location named by its text).
pub(crate) fn enhanced_location(name: &str) -> Value {
    json!({"DisplayName": name, "PostalAddress": {"Street": null, "City": null, "State": null, "Country": null, "PostalCode": null, "PostOfficeBox": null,
        "Type": "Home", "LocationSource": "None"}, "Id": name, "IdType": "Private", "LocationType": "Unknown"})
}

/// `EnhancedLocation` of an appointment without a location (lab: `IdType` and `LocationType` `Unknown`, no `Id`).
pub(crate) fn empty_location() -> Value {
    json!({"DisplayName": "", "PostalAddress": {"Street": null, "City": null, "State": null, "Country": null, "PostalCode": null, "PostOfficeBox": null,
        "Type": "Home", "LocationSource": "None"}, "IdType": "Unknown", "LocationType": "Unknown"})
}

/// The mailbox owner as the organizer of an appointment that has none (lab: every appointment made in the mailbox carries its owner as
/// organizer, an `EX` address with the legacy DN; `ResponseType` is `Organizer`).
pub(crate) struct Owner {
    pub name: String,
    pub address: String,
}

fn ex_mailbox(name: &str, address: &str) -> Value {
    json!({"Mailbox": {"Name": name, "EmailAddress": ex_core::ids::legacy_dn(address).to_ascii_uppercase(), "RoutingType": "EX"}})
}

/// How the organizer of an event is written: the view (`GetCalendarView`) names a mailbox of this server by its legacy DN (`EX`),
/// `GetCalendarEvent` by its SMTP address (lab captures of both).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OrganizerStyle {
    Ex,
    Smtp,
}

fn mailbox_of(style: OrganizerStyle, name: &str, address: &str) -> Value {
    match style {
        OrganizerStyle::Ex => ex_mailbox(name, address),
        OrganizerStyle::Smtp => json!({"Mailbox": {"Name": name, "EmailAddress": address, "RoutingType": "SMTP"}}),
    }
}

/// The item's own time zone (`StartTimeZone` as the EWS JSON has it: a name or an object with an `Id`).
pub(crate) fn item_zone(it: &Value) -> Option<ex_cal::Zone> {
    let z = &it["StartTimeZone"];
    let id = z.as_str().or_else(|| z["Id"].as_str()).or_else(|| z["Name"].as_str()).filter(|s| !s.is_empty())?;
    ex_cal::Zone::resolve(id)
}

/// One EWS calendar item (as the JSON of `FindItem` renders it) as the `EwsCalendarItemType` of `GetCalendarView`.
pub(crate) fn event_item(it: &Value, zone: &ex_cal::Zone, owner: &Owner, organizers: &std::collections::HashMap<String, (String, String)>, style: OrganizerStyle) -> Value {
    let mut o = Map::new();
    let mut put = |k: &str, v: Value| {
        o.insert(k.to_owned(), v);
    };
    let kind = it["CalendarItemType"].as_str().unwrap_or("Single").to_owned();
    let own_zone = if it["IsAllDayEvent"] == true { item_zone(it) } else { None };
    // An all-day event is a date, not an instant: its wall clock in its own time
    // zone is shown as midnight of the same date in the request's time zone.
    let time = |k: &str| {
        it[k].as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|d| {
            let t = d.with_timezone(&Utc);
            let t = match &own_zone {
                Some(oz) => zone.local_to_utc(oz.to_local(t)),
                None => t,
            };
            Value::String(iso_string(zone, t))
        })
    };
    put("ItemId", it["ItemId"].clone());
    put("ParentFolderId", it["ParentFolderId"].clone());
    // Occurrences are `IPM.Appointment.Occurrence`, modified occurrences the exception's OLE class.
    let class = match kind.as_str() {
        "Occurrence" => "IPM.Appointment.Occurrence".to_owned(),
        "Exception" => "IPM.OLE.CLASS.{00061055-0000-0000-C000-000000000046}".to_owned(),
        _ => it["ItemClass"].as_str().unwrap_or("IPM.Appointment").to_owned(),
    };
    put("ItemClass", json!(class));
    put("Subject", json!(it["Subject"].as_str().unwrap_or("")));
    put("Importance", json!(it["Importance"].as_str().unwrap_or("Normal")));
    put("Sensitivity", json!(it["Sensitivity"].as_str().unwrap_or("Normal")));
    put("Categories", if it["Categories"].is_array() { it["Categories"].clone() } else { json!([]) });
    put("DateTimeCreated", it["DateTimeCreated"].clone());
    put("ReminderIsSet", json!(it["ReminderIsSet"] == true));
    // Lab: an integer, 15 (the default lead time) when the item has no reminder.
    let minutes = it["ReminderMinutesBeforeStart"].as_i64().or_else(|| it["ReminderMinutesBeforeStart"].as_str().and_then(|s| s.trim().parse().ok())).unwrap_or(15);
    put("ReminderMinutesBeforeStart", json!(minutes));
    put("HasAttachments", json!(it["HasAttachments"] == true));
    // The event's `EffectiveRights` carry no `ViewPrivateItems` (lab).
    let mut rights = it["EffectiveRights"].clone();
    if let Some(o) = rights.as_object_mut() {
        o.remove("ViewPrivateItems");
    }
    put("EffectiveRights", rights);
    put("LastModifiedTime", it["LastModifiedTime"].clone());
    put("InstanceKey", it["InstanceKey"].clone());
    put("EntityExtractionResult", json!({}));
    put("Preview", json!(it["Preview"].as_str().unwrap_or("")));
    put("Apps", json!([]));
    put("Start", time("Start").unwrap_or(Value::Null));
    put("End", time("End").unwrap_or(Value::Null));
    put("IsAllDayEvent", json!(it["IsAllDayEvent"] == true));
    put("FreeBusyType", json!(it["LegacyFreeBusyStatus"].as_str().unwrap_or("Busy")));
    put("IsMeeting", json!(it["IsMeeting"] == true));
    put("IsCancelled", json!(it["IsCancelled"] == true));
    put("IsRecurring", json!(it["IsRecurring"] == true || kind != "Single"));
    put("MeetingRequestWasSent", json!(it["MeetingRequestWasSent"] == true));
    put("IsResponseRequested", json!(it["IsResponseRequested"] != false));
    put("CalendarItemType", json!(kind));
    let mut response = it["MyResponseType"].as_str().unwrap_or("Unknown");
    // Organizer: the item's own, as an `EX` address for a mailbox of this server (lab); the owner when the item has none.
    let mut organizer = it["Organizer"].clone();
    let org_address = organizer.pointer("/Mailbox/EmailAddress").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
    if org_address.is_empty() {
        if it["IsMeeting"] != true && (response == "Unknown" || response.is_empty()) {
            organizer = mailbox_of(style, &owner.name, &owner.address);
            response = "Organizer";
        }
    } else if let Some((name, address)) = organizers.get(&org_address) {
        organizer = mailbox_of(style, name, address);
    }
    put("ResponseType", json!(response));
    if let Some(mb) = organizer.pointer_mut("/Mailbox").and_then(Value::as_object_mut) {
        mb.remove("MailboxType");
    }
    put("Organizer", organizer);
    put("AllowNewTimeProposal", json!(it["AllowNewTimeProposal"] != false));
    put("IsOnlineMeeting", json!(it["IsOnlineMeeting"] == true));
    let location = it["Location"].as_str().unwrap_or("");
    put("Location", if location.is_empty() { empty_location() } else { enhanced_location(location) });
    put("IsOrganizer", json!(response == "Organizer"));
    put("Locations", if location.is_empty() { json!([empty_location()]) } else { json!([enhanced_location(location)]) });
    if kind != "Single" {
        put("IsSeriesCancelled", json!(false));
        // Lab: the series' `UID` (the clean global object id) names the series on every occurrence.
        if let Some(uid) = it["UID"].as_str().filter(|u| !u.is_empty()) {
            put("SeriesId", json!(uid));
        }
    }
    Value::Object(o)
}

/// The organizers of the events that are mailboxes of this server: lower-case address -> (display name, primary address). Boxed by
/// the caller: the store call's future is large in a debug build and would sit in the stack frame of the view.
pub(crate) async fn local_organizers(r: &Req, rows: &[Value]) -> std::collections::HashMap<String, (String, String)> {
    let mut organizers = std::collections::HashMap::new();
    for i in rows {
        let Some(a) = i.pointer("/Organizer/Mailbox/EmailAddress").and_then(Value::as_str).map(str::to_ascii_lowercase).filter(|a| !a.is_empty()) else { continue };
        if organizers.contains_key(&a) {
            continue;
        }
        if let Ok(Some(other)) = r.state.store.account_by_address(&a).await {
            organizers.insert(a, (other.display_name.clone(), other.primary_address.clone()));
        }
    }
    organizers
}

/// `GetCalendarView`: the events of the calendar between `RangeStart` and `RangeEnd`, as a FindItem with a CalendarView.
pub async fn calendar_view(r: &Req, acct: &Account, req: &Value) -> Answer {
    let body = &req["Body"];
    let base = &body["CalendarId"]["BaseFolderId"];
    let Some(id) = base.get("Id").and_then(Value::as_str) else {
        return fault();
    };
    let zone = request_zone(req);
    let (Some(start), Some(end)) = (
        body["RangeStart"].as_str().and_then(|s| parse_in_zone(&zone, s)),
        body["RangeEnd"].as_str().and_then(|s| parse_in_zone(&zone, s)),
    ) else {
        tracing::warn!(user = %acct.primary_address, "GetCalendarView: RangeStart or RangeEnd is not a date and time");
        return fault();
    };
    if end < start {
        return Answer::Fault("ErrorInvalidArgumentException", "Attribute has an invalid value.");
    }
    let folder = if base["__type"].as_str().is_some_and(|t| t.starts_with("DistinguishedFolderId")) {
        json!({"__type": "DistinguishedFolderId:#Exchange", "Id": id})
    } else {
        json!({"__type": "FolderId:#Exchange", "Id": id})
    };
    let stamp = |t: DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let find = json!({"Header": req["Header"].clone(), "Body": {
        "ItemShape": {"BaseShape": "IdOnly", "AdditionalProperties": PROPERTIES.iter().map(|p| json!({"__type": "PropertyUri:#Exchange", "FieldURI": p})).collect::<Vec<_>>()},
        "Traversal": "Shallow", "CalendarView": {"StartDate": stamp(start), "EndDate": stamp(end)}, "ParentFolderIds": [folder]}});
    let v = match service::run_ews(&r.state, acct, "FindItem", &find).await {
        Ok(v) => v,
        Err((code, message)) => {
            tracing::warn!(user = %acct.primary_address, %code, %message, "GetCalendarView: the calendar could not be read");
            return fault();
        }
    };
    let m = v.pointer("/Body/ResponseMessages/Items/0").cloned().unwrap_or(Value::Null);
    if m["ResponseClass"] != "Success" {
        tracing::warn!(user = %acct.primary_address, code = %m["ResponseCode"], message = %m["MessageText"], "GetCalendarView: the calendar view failed, the client sees no events");
    }
    let rows: Vec<Value> = m.pointer("/RootFolder/Items").and_then(Value::as_array).cloned().unwrap_or_default();
    let owner = Owner { name: acct.display_name.clone(), address: acct.primary_address.clone() };
    // Organizers that are mailboxes of this server are `EX` addresses (lab).
    let organizers = Box::pin(local_organizers(r, &rows)).await;
    // Reproduce both so equal-start items are ordered like the lab (a month view of 38 events).
    let mut items: Vec<(DateTime<Utc>, bool, Value)> = rows
        .iter()
        .map(|i| {
            let start = i["Start"].as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map_or(DateTime::<Utc>::MIN_UTC, |d| d.with_timezone(&Utc));
            let recurring = i["CalendarItemType"].as_str().is_some_and(|t| t != "Single");
            (start, recurring, event_item(i, &zone, &owner, &organizers, OrganizerStyle::Ex))
        })
        .collect();
    if items.len() > INTROSORT_SIZE_THRESHOLD {
        let mut ordered: Vec<_> = items.iter().filter(|x| !x.1).chain(items.iter().filter(|x| x.1)).cloned().collect();
        introspective_sort(&mut ordered, &mut |a: &(DateTime<Utc>, bool, Value), b: &(DateTime<Utc>, bool, Value)| a.0.cmp(&b.0));
        items = ordered;
    } else {
        items.sort_by_key(|(t, _, _)| *t);
    }
    if m["ResponseClass"] != "Success" {
        // Lab: a failed view answers `Items` null and the message text.
        return Answer::Json(json!({"Header": {"ServerVersionInfo": server_version_info()}, "Body": {
            "ResponseCode": m["ResponseCode"], "ResponseClass": m["ResponseClass"], "MessageText": m["MessageText"], "Items": null}}));
    }
    Answer::Json(json!({"Header": {"ServerVersionInfo": server_version_info()}, "Body": {
        "ResponseCode": m["ResponseCode"], "ResponseClass": m["ResponseClass"], "Items": items.into_iter().map(|(_, _, i)| i).collect::<Vec<_>>()}}))
}

/// `IntrospectiveSortUtilities.IntrosortSizeThreshold`: partitions at most this large use the (stable) insertion sort.
const INTROSORT_SIZE_THRESHOLD: usize = 16;

/// `System.Array.Sort<T>(T[], IComparer<T>)` of the .NET Framework: introspective sort (quicksort with a median-of-three
/// pivot, heapsort past the depth limit, insertion sort for partitions of at most 16). Equal elements keep their relative
/// order only in insertion-sorted partitions, which is why the lab's larger views reorder equal-start items.
fn introspective_sort<T: Clone>(a: &mut [T], cmp: &mut impl FnMut(&T, &T) -> std::cmp::Ordering) {
    let n = a.len();
    if n < 2 {
        return;
    }
    let depth = 2 * floor_log2(n);
    intro_sort(a, cmp, 0, n - 1, depth);
}

fn floor_log2(mut n: usize) -> usize {
    let mut r = 0;
    while n >= 1 {
        r += 1;
        n /= 2;
    }
    r
}

fn swap_if_greater<T>(a: &mut [T], cmp: &mut impl FnMut(&T, &T) -> std::cmp::Ordering, i: usize, j: usize) {
    if i != j && cmp(&a[i], &a[j]) == std::cmp::Ordering::Greater {
        a.swap(i, j);
    }
}

fn insertion_sort<T>(a: &mut [T], cmp: &mut impl FnMut(&T, &T) -> std::cmp::Ordering, lo: usize, hi: usize) {
    for i in lo + 1..=hi {
        let mut j = i;
        while j > lo && cmp(&a[j], &a[j - 1]) == std::cmp::Ordering::Less {
            a.swap(j, j - 1);
            j -= 1;
        }
    }
}

fn down_heap<T: Clone>(a: &mut [T], cmp: &mut impl FnMut(&T, &T) -> std::cmp::Ordering, i: usize, n: usize, lo: usize) {
    let d = a[lo + i - 1].clone();
    let mut i = i;
    while i <= n / 2 {
        let mut child = 2 * i;
        if child < n && cmp(&a[lo + child - 1], &a[lo + child]) == std::cmp::Ordering::Less {
            child += 1;
        }
        if cmp(&d, &a[lo + child - 1]) != std::cmp::Ordering::Less {
            break;
        }
        a[lo + i - 1] = a[lo + child - 1].clone();
        i = child;
    }
    a[lo + i - 1] = d;
}

fn heap_sort<T: Clone>(a: &mut [T], cmp: &mut impl FnMut(&T, &T) -> std::cmp::Ordering, lo: usize, hi: usize) {
    let n = hi - lo + 1;
    for i in (1..=n / 2).rev() {
        down_heap(a, cmp, i, n, lo);
    }
    for i in (2..=n).rev() {
        a.swap(lo, lo + i - 1);
        down_heap(a, cmp, 1, i - 1, lo);
    }
}

fn pick_pivot_and_partition<T: Clone>(a: &mut [T], cmp: &mut impl FnMut(&T, &T) -> std::cmp::Ordering, lo: usize, hi: usize) -> usize {
    let middle = lo + (hi - lo) / 2;
    swap_if_greater(a, cmp, lo, middle);
    swap_if_greater(a, cmp, lo, hi);
    swap_if_greater(a, cmp, middle, hi);
    let pivot = a[middle].clone();
    a.swap(middle, hi - 1);
    let (mut left, mut right) = (lo, hi - 1);
    while left < right {
        left += 1;
        while cmp(&a[left], &pivot) == std::cmp::Ordering::Less {
            left += 1;
        }
        right -= 1;
        while cmp(&pivot, &a[right]) == std::cmp::Ordering::Less {
            right -= 1;
        }
        if left >= right {
            break;
        }
        a.swap(left, right);
    }
    a.swap(left, hi - 1);
    left
}

fn intro_sort<T: Clone>(a: &mut [T], cmp: &mut impl FnMut(&T, &T) -> std::cmp::Ordering, lo: usize, mut hi: usize, mut depth: usize) {
    while hi > lo {
        let size = hi - lo + 1;
        if size <= INTROSORT_SIZE_THRESHOLD {
            match size {
                1 => return,
                2 => {
                    swap_if_greater(a, cmp, lo, hi);
                    return;
                }
                3 => {
                    swap_if_greater(a, cmp, lo, hi - 1);
                    swap_if_greater(a, cmp, lo, hi);
                    swap_if_greater(a, cmp, hi - 1, hi);
                    return;
                }
                _ => {
                    insertion_sort(a, cmp, lo, hi);
                    return;
                }
            }
        }
        if depth == 0 {
            heap_sort(a, cmp, lo, hi);
            return;
        }
        depth -= 1;
        let p = pick_pivot_and_partition(a, cmp, lo, hi);
        intro_sort(a, cmp, p + 1, hi, depth);
        hi = p - 1;
    }
}

/// `GetCalendarFolders`: the mailbox's calendar folders and the two groups the client shows them in. exmail keeps no calendar
/// navigation nodes, so every calendar is listed in "My Calendars" (the default one first) and "Other Calendars" is empty.
pub async fn calendar_folders(r: &Req, acct: &Account) -> Value {
    ensure_birthday_calendar(r, acct).await;
    let find = json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "FolderShape": {"BaseShape": "AllProperties"}, "Traversal": "Deep",
        "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "msgfolderroot"}],
        "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 10000}}});
    let default = crate::actions::default_folder_ids(&r.state, acct, &["calendar"]).await;
    let mut folders = Vec::new();
    let mut entries = Vec::new();
    match crate::service::run_ews(&r.state, acct, "FindFolder", &find).await {
        Ok(v) => match v.pointer("/Body/ResponseMessages/Items/0/RootFolder/Folders").and_then(Value::as_array) {
            Some(list) => {
                for f in list.iter().filter(|f| f["FolderClass"] == "IPF.Appointment" || f["FolderClass"] == "IPF.Appointment.Birthday") {
                    let id = &f["FolderId"];
                    let is_default = id["Id"] == default[0]["Id"];
                    let birthday = f["FolderClass"] == "IPF.Appointment.Birthday";
                    folders.push(json!({"FolderId": id, "ParentFolderId": f["ParentFolderId"], "FolderClass": "IPF.Appointment", "DisplayName": f["DisplayName"],
                        "EffectiveRights": f["EffectiveRights"], "Charm": if birthday { "Cake" } else { "None" }, "ChangeNotificationStatus": -1}));
                    entries.push(json!({"__type": "LocalCalendarEntry:#Exchange", "CalendarColor": -1,
                        "CalendarFolderType": if is_default { 1 } else if birthday { 3 } else { 0 },
                        "CalendarName": f["DisplayName"], "CanShare": !birthday, "HexColor": 0, "IsGroupMailboxCalendar": false,
                        "ItemId": {"ChangeKey": id["ChangeKey"], "Id": id["Id"]}, "ParentGroupId": MY_CALENDARS,
                        "CalendarFolderId": {"Id": id["Id"], "ChangeKey": id["ChangeKey"]}, "CanViewPrivateItems": true, "FamilyPuid": 0,
                        "IsDefaultCalendar": is_default, "IsInterestingCalendar": false, "IsInternetCalendar": false, "IsReadOnly": birthday,
                        "IsRemovable": !is_default, "IsShared": false, "IsSharedWithMe": false, "OwnerSipUri": null,
                        "SharedOwnerEmailAddress": acct.primary_address, "SharedOwnerName": acct.display_name,
                        "SupportsMeetings": true}));
                }
                if !entries.iter().any(|e| e["IsDefaultCalendar"] == true) {
                    tracing::warn!(user = %acct.primary_address, folders = entries.len(), "GetCalendarFolders: none of the calendar folders is the default calendar");
                }
            }
            None => {
                let code = v.pointer("/Body/ResponseMessages/Items/0/ResponseCode").and_then(|c| c.as_str()).unwrap_or("").to_owned();
                tracing::warn!(user = %acct.primary_address, %code, "GetCalendarFolders: the folder listing has no folders");
            }
        },
        Err((code, message)) => tracing::warn!(user = %acct.primary_address, %code, %message, "GetCalendarFolders: the folders could not be listed"),
    }
    // The groups and entries are the navigation nodes of the Common Views folder (the
    // default groups and the entries of calendar folders without one are created on the way); an entry whose folder is gone is
    // skipped. The node gives the entry's id, group, name and colours.
    let ids = ex_ews::EwsIds::new(acct);
    let Some(groups) = crate::calgroups::provision(&r.state, acct).await else {
        entries.sort_by_key(|e| e["IsDefaultCalendar"] != true);
        return json!({"ErrorCode": 0, "WasSuccessful": true, "CalendarFolders": folders, "CalendarGroups": [
            {"Calendars": entries, "GroupId": MY_CALENDARS, "GroupName": "My Calendars", "GroupType": 0, "ItemId": {"ChangeKey": "", "Id": MY_CALENDARS}},
            {"Calendars": [], "GroupId": OTHER_CALENDARS, "GroupName": "Other Calendars", "GroupType": 1, "ItemId": {"ChangeKey": "", "Id": OTHER_CALENDARS}}]});
    };
    let mut out = Vec::new();
    for g in &groups {
        let class_id = g.node.group_class_id().unwrap_or_default();
        let mut calendars = Vec::new();
        for n in &g.entries {
            let Some(row) = n.folder_row() else { continue };
            let Some(e) = entries.iter().find(|e| ids.folder_store_id(e["CalendarFolderId"]["Id"].as_str().unwrap_or_default()) == Some(row)) else { continue };
            let mut e = e.clone();
            e["ItemId"] = json!({"ChangeKey": ids.item_change_key(n.modseq), "Id": ids.item(n.item)});
            e["ParentGroupId"] = json!(class_id.to_string());
            e["CalendarName"] = json!(n.subject);
            e["CalendarColor"] = json!(n.color());
            e["HexColor"] = json!(n.argb_color());
            calendars.push(e);
        }
        out.push(json!({"Calendars": calendars, "GroupId": class_id.to_string(), "GroupName": g.node.subject, "GroupType": crate::calgroups::group_type(class_id),
            "ItemId": {"ChangeKey": ids.item_change_key(g.node.modseq), "Id": ids.item(g.node.item)}}));
    }
    json!({"ErrorCode": 0, "WasSuccessful": true, "CalendarFolders": folders, "CalendarGroups": out})
}

/// `RequestDispatcher.FirstRunCalendarFeatures` / `CreateBirthdayCalendar`: Outlook on the web provisions the Birthdays
/// calendar on the first run. `DefaultFoldersCatalog`: the folder is a calendar folder under `msgfolderroot` with the
/// container class `IPF.Appointment.Birthday`, named "Birthdays" (`ClientStrings.BirthdayCalendarFolderName`), and
/// `BirthdayCalendar.EnableBirthdayCalendar` gives it the Cake charm (which the folder's class carries here: exmail keeps
/// no per-folder charm column, and OWA's `CalendarFolderType` reads it for exactly this folder).
async fn ensure_birthday_calendar(r: &Req, acct: &Account) {
    let Ok(all) = r.state.store.folders_all(acct.id).await else { return };
    if all.iter().any(|f| f.folder_class == BIRTHDAY_FOLDER_CLASS && !f.deleted) {
        return;
    }
    let Ok(root) = r.state.store.folder_by_role(acct.id, ex_store::FolderRole::MsgFolderRoot).await else { return };
    match r.state.store.create_folder(acct.id, root.id, "Birthdays", BIRTHDAY_FOLDER_CLASS).await {
        Ok(f) => tracing::debug!(user = %acct.primary_address, folder = f.id, "GetCalendarFolders: created the Birthdays calendar"),
        // Another request made it first (the name is unique among the root's children).
        Err(ex_store::Error::Conflict(_)) => {}
        Err(e) => tracing::warn!(user = %acct.primary_address, error = %e, "GetCalendarFolders: the Birthdays calendar could not be created"),
    }
}

/// `ObjectClass.BirthdayCalendarFolder` / `DefaultFoldersCatalog` (`DefaultFolderType.BirthdayCalendar`).
const BIRTHDAY_FOLDER_CLASS: &str = "IPF.Appointment.Birthday";

#[cfg(test)]
mod ordering_tests {
    use super::*;

    /// The month view of `tests/live/owa_compare_calendar.py` (38 seeded events; `local` is the order the local EWS
    /// `FindItem` lists them in, `lab_order` the lab's answer). Exchange's phase order (`GetSyncView`: single items
    /// first, then the recurring occurrences) and its introspective `Array.Sort` reproduce the lab, including the single
    /// `dst single pst` item before the `dst daily pst` occurrence that starts at the same instant.
    #[test]
    fn month_view_order_matches_the_lab() {
        let local = [
            (1803852000, false, "ZZOwaCal crosses month start"),
            (1803909600, true, "ZZOwaCal weekly"),
            (1804068000, false, "ZZOwaCal plain"),
            (1804082400, true, "ZZOwaCal weekly"),
            (1804118400, false, "ZZOwaCal allday"),
            (1804240800, false, "ZZOwaCal private"),
            (1804248000, false, "ZZOwaCal tentative"),
            (1804251600, false, "ZZOwaCal free"),
            (1804255200, false, "ZZOwaCal oof"),
            (1804323600, false, "ZZOwaCal reminder"),
            (1804464000, false, "ZZOwaCal multiday"),
            (1804514400, true, "ZZOwaCal weekly"),
            (1804550400, false, "ZZOwaCal allday cet"),
            (1804586400, false, "ZZOwaCal organizer"),
            (1804665600, true, "ZZOwaCal monthly"),
            (1804672800, false, "ZZOwaCal attachment"),
            (1804687200, true, "ZZOwaCal weekly"),
            (1804784400, true, "ZZOwaCal dst daily pst"),
            (1804845600, false, "ZZOwaCal attendee"),
            (1804852800, false, "Canceled: ZZOwaCal cancelled"),
            (1804870800, true, "ZZOwaCal dst daily pst"),
            (1804957200, true, "ZZOwaCal dst daily pst"),
            (1805040000, true, "ZZOwaCal dst daily pst"),
            (1805040000, false, "ZZOwaCal dst single pst"),
            (1805101200, true, "ZZOwaCal daily"),
            (1805119200, true, "ZZOwaCal weekly"),
            (1805126400, true, "ZZOwaCal dst daily pst"),
            (1805187600, true, "ZZOwaCal daily"),
            (1805212800, true, "ZZOwaCal dst daily pst"),
            (1805288400, true, "ZZOwaCal daily moved"),
            (1805292000, true, "ZZOwaCal weekly"),
            (1805299200, true, "ZZOwaCal dst daily pst"),
            (1805446800, true, "ZZOwaCal daily"),
            (1805533200, true, "ZZOwaCal daily"),
            (1805702400, false, "ZZOwaCal tokyo"),
            (1805788800, false, "ZZOwaCal start cet end pst"),
            (1805976000, true, "ZZOwaCal yearly"),
            (1807344000, true, "ZZOwaCal monthly"),
        ];
        let lab_order = [
            (1803852000, "ZZOwaCal crosses month start"),
            (1803909600, "ZZOwaCal weekly"),
            (1804068000, "ZZOwaCal plain"),
            (1804082400, "ZZOwaCal weekly"),
            (1804118400, "ZZOwaCal allday"),
            (1804240800, "ZZOwaCal private"),
            (1804248000, "ZZOwaCal tentative"),
            (1804251600, "ZZOwaCal free"),
            (1804255200, "ZZOwaCal oof"),
            (1804323600, "ZZOwaCal reminder"),
            (1804464000, "ZZOwaCal multiday"),
            (1804514400, "ZZOwaCal weekly"),
            (1804550400, "ZZOwaCal allday cet"),
            (1804586400, "ZZOwaCal organizer"),
            (1804665600, "ZZOwaCal monthly"),
            (1804672800, "ZZOwaCal attachment"),
            (1804687200, "ZZOwaCal weekly"),
            (1804784400, "ZZOwaCal dst daily pst"),
            (1804845600, "ZZOwaCal attendee"),
            (1804852800, "Canceled: ZZOwaCal cancelled"),
            (1804870800, "ZZOwaCal dst daily pst"),
            (1804957200, "ZZOwaCal dst daily pst"),
            (1805040000, "ZZOwaCal dst single pst"),
            (1805040000, "ZZOwaCal dst daily pst"),
            (1805101200, "ZZOwaCal daily"),
            (1805119200, "ZZOwaCal weekly"),
            (1805126400, "ZZOwaCal dst daily pst"),
            (1805187600, "ZZOwaCal daily"),
            (1805212800, "ZZOwaCal dst daily pst"),
            (1805288400, "ZZOwaCal daily moved"),
            (1805292000, "ZZOwaCal weekly"),
            (1805299200, "ZZOwaCal dst daily pst"),
            (1805446800, "ZZOwaCal daily"),
            (1805533200, "ZZOwaCal daily"),
            (1805702400, "ZZOwaCal tokyo"),
            (1805788800, "ZZOwaCal start cet end pst"),
            (1805976000, "ZZOwaCal yearly"),
            (1807344000, "ZZOwaCal monthly"),
        ];
        let mut items: Vec<(i64, bool, &str)> = local.to_vec();
        if items.len() > INTROSORT_SIZE_THRESHOLD {
            let mut ordered: Vec<_> = items.iter().filter(|x| !x.1).chain(items.iter().filter(|x| x.1)).cloned().collect();
            introspective_sort(&mut ordered, &mut |a: &(i64, bool, &str), b: &(i64, bool, &str)| a.0.cmp(&b.0));
            items = ordered;
        } else {
            items.sort_by_key(|x| x.0);
        }
        let got: Vec<(i64, &str)> = items.iter().map(|(t, _, s)| (*t, *s)).collect();
        assert_eq!(got, lab_order.to_vec());
    }
}
