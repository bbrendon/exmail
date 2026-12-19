//! `GetUserAvailabilityInternal` (OWA's scheduling assistant and the "busy" shading of the event form): the same data as the EWS
//! `GetUserAvailability`, answered as `Responses` of `CalendarView` (a flat list of items in place of `CalendarEventArray`,
//! the working hours as a day bitmask and minutes), with the times in the time zone of the request header, as the lab recorded.

use crate::ewsjson;
use ex_http::AppState;
use ex_store::Account;
use serde_json::{Value, json};

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The request XML of the EWS operation from OWA's JSON (`Body` of the wrapped `request`).
fn request_xml(body: &Value) -> Option<String> {
    let opts = &body["FreeBusyViewOptions"];
    let mut x = String::from("<m:GetUserAvailability xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\" xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\"><m:MailboxDataArray>");
    for m in body["MailboxDataArray"].as_array()? {
        let addr = m["Email"]["Address"].as_str().unwrap_or_default();
        x.push_str(&format!("<t:MailboxData><t:Email><t:Address>{}</t:Address></t:Email><t:AttendeeType>Required</t:AttendeeType><t:ExcludeConflicts>false</t:ExcludeConflicts></t:MailboxData>", esc(addr)));
    }
    x.push_str("</m:MailboxDataArray><t:FreeBusyViewOptions><t:TimeWindow>");
    x.push_str(&format!("<t:StartTime>{}</t:StartTime><t:EndTime>{}</t:EndTime></t:TimeWindow>", esc(opts["TimeWindow"]["StartTime"].as_str()?), esc(opts["TimeWindow"]["EndTime"].as_str()?)));
    x.push_str(&format!("<t:MergedFreeBusyIntervalInMinutes>{}</t:MergedFreeBusyIntervalInMinutes>", opts["MergedFreeBusyIntervalInMinutes"].as_i64().unwrap_or(30)));
    x.push_str(&format!("<t:RequestedView>{}</t:RequestedView></t:FreeBusyViewOptions></m:GetUserAvailability>", esc(opts["RequestedView"].as_str().unwrap_or("FreeBusy"))));
    Some(x)
}

/// `DayOfWeek` names of a working period to the day bitmask (`DaysOfWeek`: Sunday 1 ... Saturday 64).
fn day_bit(name: &str) -> i64 {
    match name {
        "Sunday" => 1,
        "Monday" => 2,
        "Tuesday" => 4,
        "Wednesday" => 8,
        "Thursday" => 16,
        "Friday" => 32,
        "Saturday" => 64,
        _ => 0,
    }
}

fn working_hours(w: &Value) -> Value {
    let periods = w["WorkingPeriodArray"].as_array().cloned().unwrap_or_default();
    let mut days = 0;
    let (mut start, mut end) = (480, 1020);
    for p in &periods {
        for d in p["DayOfWeek"].as_str().unwrap_or_default().split_whitespace() {
            days |= day_bit(d);
        }
        start = p["StartTimeInMinutes"].as_i64().unwrap_or(start);
        end = p["EndTimeInMinutes"].as_i64().unwrap_or(end);
    }
    json!({"WorkDays": days, "WorkHoursEndTimeInMinutes": end, "WorkHoursStartTimeInMinutes": start})
}

fn item(address: &str, e: &Value) -> Value {
    let d = &e["CalendarEventDetails"];
    let mut o = serde_json::Map::new();
    o.insert("ItemId".into(), json!({"ChangeKey": "", "Id": d["ID"].as_str().unwrap_or_default()}));
    o.insert("ParentFolderId".into(), json!({"Id": address, "ChangeKey": ""}));
    if let Some(s) = d["Subject"].as_str() {
        o.insert("Subject".into(), json!(s));
    }
    o.insert("Sensitivity".into(), json!(if d["IsPrivate"] == true { "Private" } else { "Normal" }));
    o.insert("ReminderIsSet".into(), json!(d["IsReminderSet"] == true));
    o.insert("EffectiveRights".into(), json!({"CreateAssociated": false, "CreateContents": false, "CreateHierarchy": false, "Delete": false, "Modify": false, "Read": false}));
    o.insert("Start".into(), e["StartTime"].clone());
    o.insert("End".into(), e["EndTime"].clone());
    o.insert("IsAllDayEvent".into(), json!(false));
    o.insert("FreeBusyType".into(), e["BusyType"].clone());
    o.insert("IsMeeting".into(), json!(d["IsMeeting"] == true));
    o.insert("CalendarItemType".into(), json!(if d["IsException"] == true { "Exception" } else if d["IsRecurring"] == true { "Occurrence" } else { "Single" }));
    if let Some(l) = d["Location"].as_str().filter(|l| !l.is_empty()) {
        o.insert("Location".into(), json!({"DisplayName": l, "IdType": "Unknown", "LocationType": "Unknown"}));
    }
    Value::Object(o)
}

/// `GetUserAvailabilityInternal`: `req` is the whole wrapped request (`{"request": {Header, Body}}`).
pub async fn run(state: &AppState, acct: &Account, req: &Value) -> Result<Value, (String, String)> {
    let inner = req.get("request").unwrap_or(req);
    let body = inner.get("Body").ok_or(("ErrorInvalidRequest".to_owned(), "The request is invalid.".to_owned()))?;
    let xml = request_xml(body).ok_or(("ErrorInvalidRequest".to_owned(), "The request is invalid.".to_owned()))?;
    let version = inner.pointer("/Header/RequestServerVersion").and_then(Value::as_str).unwrap_or("Exchange2013");
    let out = ex_ews::run_operation(state.clone(), acct.clone(), version, xml.as_bytes()).await.map_err(|f| (f.code, f.message))?;
    let dom = ewsjson::parse_xml(&out).map_err(|e| ("ErrorInternalServerError".to_owned(), e))?;
    let ty = ewsjson::response_type("GetUserAvailability").ok_or(("ErrorInternalServerError".to_owned(), "no response schema".to_owned()))?;
    let ews = ewsjson::xml_to_json(&dom, ty, false);
    let mut responses = Vec::new();
    for (i, r) in ews["FreeBusyResponseArray"].as_array().cloned().unwrap_or_default().iter().enumerate() {
        let address = body["MailboxDataArray"][i]["Email"]["Address"].as_str().unwrap_or_default();
        let msg = json!({"ResponseCode": r["ResponseMessage"]["ResponseCode"], "ResponseClass": r["ResponseMessage"]["ResponseClass"]});
        let v = &r["FreeBusyView"];
        if v.is_null() {
            responses.push(json!({"ResponseMessage": msg}));
            continue;
        }
        let items: Vec<Value> = v["CalendarEventArray"].as_array().into_iter().flatten().map(|e| item(address, e)).collect();
        let mut cv = json!({"FreeBusyViewType": v["FreeBusyViewType"], "Items": items});
        if let Some(m) = v.get("MergedFreeBusy") {
            cv["MergedFreeBusy"] = m.clone();
        }
        // A mailbox with no stored working hours has Exchange's defaults (Monday to Friday, 8:00 to 17:00), as the lab's answer shows.
        cv["WorkingHours"] = if v.get("WorkingHours").is_some_and(|w| !w.is_null()) {
            working_hours(&v["WorkingHours"])
        } else {
            json!({"WorkDays": 62, "WorkHoursEndTimeInMinutes": 1020, "WorkHoursStartTimeInMinutes": 480})
        };
        responses.push(json!({"CalendarView": cv, "ResponseMessage": msg}));
    }
    Ok(json!({"Header": {"ServerVersionInfo": {"MajorVersion": 15, "MinorVersion": 2, "MajorBuildNumber": 2562, "MinorBuildNumber": 57, "Version": "V2017_07_11"}},
        "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "Responses": responses}}))
}
