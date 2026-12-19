//! Ghosting: what a `Change` that omits properties does to them, and the `Supported` list of a sync-key-0 request.
//!
//! A property the client left out of a Change is set to its default unless the client sent
//! a `Supported` list at sync key 0 that does not name it, or the property class tracks client changes (bodies and
//! the contact picture). Properties of a Calendar at 16.0 and later are not ghosted: that collection is an
//! `EntitySyncCollection`, which only applies what the client sent (lab 16.1).
//!
//! Which properties a default really clears was observed on the lab (14.1 and 16.1, `tests/live/eas_compare_pim.py`
//! group `chg`): times, time zone, UID, DtStamp and the organizer of an appointment, Importance, Complete, ReminderSet
//! and ReminderTime of a task survive; the rest goes back to its default.

use crate::Class;
use ex_wbxml::{Element, Tag};

const CONTACTS: u8 = 1;
const CALENDAR: u8 = 4;
const TASKS: u8 = 9;
const CONTACTS2: u8 = 12;

/// The local names of the children of a `Supported` element and their code pages.
pub fn supported_of(el: &Element) -> Vec<(u8, String)> {
    el.children.iter().map(|c| (c.tag.page, c.tag.name().unwrap_or("").to_owned())).collect()
}

/// Tags a client must list in `Supported` for the class (`requiresClientSupport: true` in the version's prototype
/// schema); a list that lacks one fails the key-0 request (`ConversionException` -> Sync status 4).
fn required(class: Class, version: u16) -> &'static [&'static str] {
    match class {
        Class::Calendar if version >= 160 => &[
            "InstanceId", "AllDayEvent", "TimeZone", "DtStamp", "StartTime", "Subject", "UID", "ClientUid", "Location", "EndTime",
            "Recurrence", "Categories", "Sensitivity", "BusyStatus", "Reminder", "Exceptions",
        ],
        Class::Calendar => &[
            "TimeZone", "DtStamp", "StartTime", "Subject", "UID", "Location", "EndTime", "Recurrence", "Categories", "Sensitivity", "BusyStatus",
            "AllDayEvent", "Reminder", "Exceptions",
        ],
        Class::Tasks => &["UtcStartDate", "Subject", "Importance", "Categories", "Recurrence", "Complete", "Sensitivity", "ReminderTime", "ReminderSet"],
        _ => &[],
    }
}

/// Is the `Supported` list of a key-0 request acceptable for the class? `false` fails the whole `Sync` with status 4:
/// a tag outside the class's namespace, a tag twice, a missing required tag, or any list at all for Notes (whose body
/// property needs support that no Notes tag can express) and Email (which has no ghosting namespace).
pub fn supported_valid(class: Class, version: u16, list: &[(u8, String)], key_zero: bool) -> bool {
    let namespace_ok = |page: u8| match class {
        Class::Contacts => page == CONTACTS || page == CONTACTS2,
        Class::Calendar => page == CALENDAR,
        Class::Tasks => page == TASKS,
        _ => false,
    };
    if list.iter().any(|(p, _)| !namespace_ok(*p)) {
        return false;
    }
    let mut seen: Vec<&str> = Vec::new();
    for (_, n) in list {
        if seen.contains(&n.as_str()) {
            return false;
        }
        seen.push(n);
    }
    // The schema (and with it the required tags) is only built for sync key 0.
    !key_zero || (class != Class::Notes && required(class, version).iter().all(|r| seen.contains(r)))
}

/// (namespace, tag, value the default stands for or `None` for an empty element) of the properties of the class that
/// an omitted element resets.
fn clearable(class: Class, version: u16) -> Vec<(&'static str, &'static str, Option<&'static str>)> {
    match class {
        Class::Calendar if version < 160 => vec![
            ("Calendar", "Location", None),
            ("Calendar", "Recurrence", None),
            ("Calendar", "Categories", None),
            ("Calendar", "Reminder", None),
            ("Calendar", "Sensitivity", Some("0")),
            ("Calendar", "BusyStatus", Some("0")),
            ("Calendar", "AllDayEvent", Some("0")),
        ],
        Class::Tasks => vec![
            ("Tasks", "Categories", None),
            ("Tasks", "UtcStartDate", None),
            ("Tasks", "StartDate", None),
            ("Tasks", "UtcDueDate", None),
            ("Tasks", "DueDate", None),
            ("Tasks", "Recurrence", None),
            ("Tasks", "Sensitivity", Some("0")),
        ],
        Class::Notes => vec![("Notes", "Categories", None)],
        Class::Contacts => CONTACT_PROPS.iter().map(|n| ("Contacts", *n, None)).collect(),
        _ => Vec::new(),
    }
}

const CONTACT_PROPS: &[&str] = &[
    "Anniversary", "Birthday", "WebPage", "Children", "BusinessAddressCountry", "Department", "Email1Address", "Email2Address",
    "Email3Address", "BusinessFaxNumber", "FileAs", "FirstName", "HomeAddressCity", "HomeAddressCountry", "HomeFaxNumber",
    "HomePhoneNumber", "Home2PhoneNumber", "HomeAddressPostalCode", "HomeAddressState", "HomeAddressStreet", "BusinessAddressCity",
    "MiddleName", "MobilePhoneNumber", "Suffix", "CompanyName", "OtherAddressCity", "OtherAddressCountry", "CarPhoneNumber",
    "OtherAddressPostalCode", "OtherAddressState", "OtherAddressStreet", "PagerNumber", "Title", "BusinessAddressPostalCode",
    "AssistantName", "AssistantPhoneNumber", "LastName", "Spouse", "BusinessAddressState", "BusinessAddressStreet",
    "BusinessPhoneNumber", "Business2PhoneNumber", "JobTitle", "YomiFirstName", "YomiLastName", "YomiCompanyName", "OfficeLocation",
    "RadioPhoneNumber", "Categories", "CustomerId", "GovernmentId", "IMAddress", "ManagerName", "CompanyMainPhone", "AccountName",
    "NickName", "MMS", "IMAddress2", "IMAddress3",
];

/// The `ApplicationData` of a Change with an element for every property the client left out (and did not protect
/// through its `Supported` list), so that the usual conversion resets it.
pub fn fill_absent(class: Class, version: u16, data: &Element, supported: Option<&[String]>) -> Element {
    let mut out = data.clone();
    for (ns, name, value) in clearable(class, version) {
        let tag = Tag::lookup(ns, name).or_else(|| Tag::lookup("Contacts2", name));
        let Some(tag) = tag else { continue };
        if data.find(tag).is_some() || supported.is_some_and(|s| !s.iter().any(|x| x == name)) {
            continue;
        }
        out.push(match value {
            Some(v) => Element::text(tag, v),
            None => Element::new(tag),
        });
    }
    out
}

/// The scalar properties for which an empty element is a conversion error (item status 6): numbers, flags, dates and
/// the structured recurrence, per protocol version.
pub fn empty_scalar(class: Class, version: u16, data: &Element) -> bool {
    let names: &[&str] = match class {
        Class::Calendar if version >= 160 => &[
            "Sensitivity", "BusyStatus", "AllDayEvent", "MeetingStatus", "Exceptions", "StartTime", "EndTime", "TimeZone", "OrganizerName",
            "OrganizerEmail", "ResponseRequested", "ResponseType",
        ],
        Class::Calendar => &[
            "Reminder", "Recurrence", "Sensitivity", "BusyStatus", "AllDayEvent", "MeetingStatus", "StartTime", "EndTime", "TimeZone", "UID",
            "DtStamp", "ResponseRequested", "ResponseType",
        ],
        Class::Contacts => &["Birthday", "Anniversary"],
        Class::Tasks => &[
            "Importance", "Sensitivity", "Complete", "DateCompleted", "StartDate", "UtcStartDate", "DueDate", "UtcDueDate", "ReminderSet",
            "ReminderTime", "Recurrence",
        ],
        _ => &[],
    };
    let container = |n: &str| matches!(n, "Recurrence" | "Exceptions");
    data.children.iter().any(|el| {
        let Some(n) = el.tag.name() else { return false };
        let in_class = match class {
            Class::Calendar => el.tag.page == CALENDAR,
            Class::Contacts => el.tag.page == CONTACTS,
            Class::Tasks => el.tag.page == TASKS,
            _ => false,
        };
        in_class
            && names.contains(&n)
            && if container(n) { el.children.is_empty() } else { el.as_str().is_none_or(|s| s.trim().is_empty()) && el.children.is_empty() }
    })
}
