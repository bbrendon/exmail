//! The working hours and time zone of a mailbox, as the original keeps them: the user configuration message
//! `IPM.Configuration.WorkHours` (an associated message) in the Calendar folder, whose XML stream is the
//! `PidTagRoamingXmlStream` property.

use crate::error::Result;
use crate::model::FolderRole;
use crate::store::Store;

/// Item class of the working hours configuration message.
pub const WORK_HOURS_CLASS: &str = "IPM.Configuration.WorkHours";
/// `PidTagRoamingXmlStream`.
const ROAMING_XML_STREAM: u32 = 0x7C08;
/// Largest document read (the original's are well below 1 KB).
const MAX_XML: usize = 64 * 1024;

/// Days of the week as the original's `DaysOfWeek` flags: Sunday 1, Monday 2, ... Saturday 64.
pub mod days {
    pub const SUNDAY: u8 = 1;
    pub const MONDAY: u8 = 2;
    pub const TUESDAY: u8 = 4;
    pub const WEDNESDAY: u8 = 8;
    pub const THURSDAY: u8 = 16;
    pub const FRIDAY: u8 = 32;
    pub const SATURDAY: u8 = 64;
    pub const WORK_WEEK: u8 = MONDAY | TUESDAY | WEDNESDAY | THURSDAY | FRIDAY;
}

/// One daylight saving transition of the stored time zone (a Windows `SYSTEMTIME` rule, as text).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ZoneTransition {
    /// Bias in minutes added to the zone bias while the rule is in effect.
    pub bias: i32,
    /// `HH:MM:SS`.
    pub time: String,
    /// `YYYY/MM/DD`: year 0000, the month and the week (`DD` is the week of the month).
    pub date: String,
    pub day_of_week: i16,
}

/// The time zone the working hours are expressed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkHoursZone {
    /// Windows time zone id, e.g. `W. Europe Standard Time`.
    pub name: String,
    /// Minutes west of UTC.
    pub bias: i32,
    pub standard: ZoneTransition,
    pub daylight: ZoneTransition,
}

/// The working hours of a mailbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkingHours {
    /// Bit set of [`days`].
    pub days: u8,
    /// Minutes after midnight in the time zone.
    pub start_minutes: u16,
    pub end_minutes: u16,
    pub time_zone: WorkHoursZone,
    /// The mailbox has no working hours message: these are the defaults.
    pub is_default: bool,
}

impl Default for WorkingHours {
    fn default() -> Self {
        Self {
            days: days::WORK_WEEK,
            start_minutes: 8 * 60,
            end_minutes: 17 * 60,
            time_zone: WorkHoursZone {
                name: "UTC".into(),
                bias: 0,
                standard: ZoneTransition::default(),
                daylight: ZoneTransition::default(),
            },
            is_default: true,
        }
    }
}

impl WorkingHours {
    /// Parses the XML of a working hours configuration. `None` when it is not a version 1 document.
    pub fn parse_xml(raw: &[u8]) -> Option<Self> {
        let text = decode(raw)?;
        let v1 = element(&text, "WorkHoursVersion1")?;
        let zone = element(v1, "TimeZone")?;
        let slot = element(v1, "TimeSlot")?;
        let start = minutes(element(slot, "Start")?)?;
        let end = minutes(element(slot, "End")?)?;
        if start >= 24 * 60 || end > 24 * 60 {
            return None;
        }
        let mut mask = 0u8;
        for d in element(v1, "WorkDays")?.split_whitespace() {
            mask |= match d {
                "Sunday" => days::SUNDAY,
                "Monday" => days::MONDAY,
                "Tuesday" => days::TUESDAY,
                "Wednesday" => days::WEDNESDAY,
                "Thursday" => days::THURSDAY,
                "Friday" => days::FRIDAY,
                "Saturday" => days::SATURDAY,
                "Weekdays" => days::WORK_WEEK,
                "WeekendDays" => days::SUNDAY | days::SATURDAY,
                "AllDays" => days::WORK_WEEK | days::SUNDAY | days::SATURDAY,
                _ => 0,
            };
        }
        // The zone's own bias comes before its Standard and DaylightSavings children.
        let head = zone.split("<Standard>").next().unwrap_or(zone);
        let transition = |name: &str| {
            let t = element(zone, name).unwrap_or_default();
            let change = element(t, "ChangeDate").unwrap_or_default();
            ZoneTransition {
                bias: element(t, "Bias")
                    .and_then(|b| b.trim().parse().ok())
                    .unwrap_or(0),
                time: element(change, "Time")
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
                date: element(change, "Date")
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
                day_of_week: element(change, "DayOfWeek")
                    .and_then(|b| b.trim().parse().ok())
                    .unwrap_or(0),
            }
        };
        Some(Self {
            days: mask,
            start_minutes: start as u16,
            end_minutes: end as u16,
            time_zone: WorkHoursZone {
                name: element(zone, "Name").unwrap_or_default().trim().to_owned(),
                bias: element(head, "Bias")
                    .and_then(|b| b.trim().parse().ok())
                    .unwrap_or(0),
                standard: transition("Standard"),
                daylight: transition("DaylightSavings"),
            },
            is_default: false,
        })
    }

    /// The XML document the original writes (`WorkHoursInCalendar.SerializeObject`).
    pub fn to_xml(&self) -> String {
        const NAMES: [(u8, &str); 7] = [
            (days::SUNDAY, "Sunday"),
            (days::MONDAY, "Monday"),
            (days::TUESDAY, "Tuesday"),
            (days::WEDNESDAY, "Wednesday"),
            (days::THURSDAY, "Thursday"),
            (days::FRIDAY, "Friday"),
            (days::SATURDAY, "Saturday"),
        ];
        // XmlSerializer writes a flags value as the largest defined members that fit, so Monday to Friday is `Weekdays`.
        let mut rest = self.days & 0x7F;
        let mut week: Vec<&str> = Vec::new();
        for (mask, name) in [
            (0x7F, "AllDays"),
            (days::WORK_WEEK, "Weekdays"),
            (days::SUNDAY | days::SATURDAY, "WeekendDays"),
        ] {
            if rest & mask == mask {
                week.push(name);
                rest &= !mask;
            }
        }
        week.extend(NAMES.iter().filter(|(b, _)| rest & b != 0).map(|(_, n)| *n));
        let hhmmss = |m: u16| format!("{:02}:{:02}:00", m / 60, m % 60);
        let z = &self.time_zone;
        let tr = |t: &ZoneTransition, tag: &str| {
            let time = if t.time.is_empty() { "00:00:00" } else { t.time.as_str() };
            let date = if t.date.is_empty() { "00/00/00" } else { t.date.as_str() };
            format!(
                "      <{tag}>\r\n        <Bias>{}</Bias>\r\n        <ChangeDate>\r\n          <Time>{}</Time>\r\n          <Date>{}</Date>\r\n          <DayOfWeek>{}</DayOfWeek>\r\n        </ChangeDate>\r\n      </{tag}>\r\n",
                t.bias,
                esc(time),
                esc(date),
                t.day_of_week
            )
        };
        format!(
            "<?xml version=\"1.0\"?>\r\n<Root xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns=\"WorkingHours.xsd\">\r\n  <WorkHoursVersion1>\r\n    <TimeZone>\r\n      <Bias>{}</Bias>\r\n{}{}      <Name>{}</Name>\r\n    </TimeZone>\r\n    <TimeSlot>\r\n      <Start>{}</Start>\r\n      <End>{}</End>\r\n    </TimeSlot>\r\n    <WorkDays>{}</WorkDays>\r\n  </WorkHoursVersion1>\r\n</Root>",
            z.bias,
            tr(&z.standard, "Standard"),
            tr(&z.daylight, "DaylightSavings"),
            esc(&z.name),
            hhmmss(self.start_minutes),
            hhmmss(self.end_minutes),
            week.join(" ")
        )
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn decode(raw: &[u8]) -> Option<String> {
    if raw.len() > MAX_XML {
        return None;
    }
    if raw.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return String::from_utf16(&units).ok();
    }
    let raw = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    String::from_utf8(raw.to_vec()).ok()
}

/// The inner text of the first `<name>` element (attributes and the namespace are tolerated; the document of the
/// original has no nested elements of the same name).
fn element<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}");
    let mut from = 0;
    while let Some(at) = text[from..].find(&open) {
        let start = from + at + open.len();
        match text[start..].chars().next() {
            Some('>') | Some(' ') | Some('/') => {
                let gt = start + text[start..].find('>')?;
                if text[..gt].ends_with('/') {
                    return Some("");
                }
                let close = format!("</{name}>");
                let end = gt + 1 + text[gt + 1..].find(&close)?;
                return Some(&text[gt + 1..end]);
            }
            _ => from = start,
        }
    }
    None
}

fn minutes(hms: &str) -> Option<u32> {
    let mut p = hms.trim().split(':');
    let h: u32 = p.next()?.parse().ok()?;
    let m: u32 = p.next()?.parse().ok()?;
    (h <= 24 && m < 60).then_some(h * 60 + m)
}

impl Store {
    /// The working hours and time zone of a mailbox: the `IPM.Configuration.WorkHours` message of its Calendar folder,
    /// or the defaults (Exchange `StorageWorkingHours.LoadFrom`) when there is none or it cannot be read.
    pub async fn working_hours(&self, account_id: i64) -> Result<WorkingHours> {
        let Ok(calendar) = self.folder_by_role(account_id, FolderRole::Calendar).await else {
            return Ok(WorkingHours::default());
        };
        for item in self
            .items_filtered(account_id, calendar.id, Some(true))
            .await?
        {
            if !item.item_class.eq_ignore_ascii_case(WORK_HOURS_CLASS) {
                continue;
            }
            for blob in self.item_overlay(account_id, item.id).await? {
                if blob.tag >> 16 != ROAMING_XML_STREAM {
                    continue;
                }
                // Overlay values are address book style: presence byte, 32 bit length, bytes.
                if let Some(xml) = blob.value.get(5..).filter(|v| {
                    blob.value.first() == Some(&1)
                        && v.len() as u32
                            == u32::from_le_bytes(blob.value[1..5].try_into().unwrap_or([0; 4]))
                }) && let Some(w) = WorkingHours::parse_xml(xml)
                {
                    return Ok(w);
                }
            }
        }
        Ok(WorkingHours::default())
    }

    /// Whether the Calendar folder holds an `IPM.Configuration.WorkHours` message (readable or not).
    pub async fn has_working_hours_message(&self, account_id: i64) -> Result<bool> {
        let Ok(calendar) = self.folder_by_role(account_id, FolderRole::Calendar).await else {
            return Ok(false);
        };
        Ok(self
            .items_filtered(account_id, calendar.id, Some(true))
            .await?
            .iter()
            .any(|i| i.item_class.eq_ignore_ascii_case(WORK_HOURS_CLASS)))
    }

    /// Stores the working hours the way a client does (replaces the configuration message's XML stream).
    pub async fn set_working_hours(&self, account_id: i64, hours: &WorkingHours) -> Result<()> {
        let calendar = self
            .folder_by_role(account_id, FolderRole::Calendar)
            .await?;
        let xml = hours.to_xml().into_bytes();
        let mut value = vec![1u8];
        value.extend_from_slice(&(xml.len() as u32).to_le_bytes());
        value.extend_from_slice(&xml);
        let blob = crate::mapi::PropBlob {
            tag: (ROAMING_XML_STREAM << 16) | 0x0102,
            value,
        };
        for item in self
            .items_filtered(account_id, calendar.id, Some(true))
            .await?
        {
            if item.item_class.eq_ignore_ascii_case(WORK_HOURS_CLASS) {
                let up = crate::mapi::MessageUpdate {
                    overlay_set: vec![blob],
                    ..Default::default()
                };
                return self
                    .update_message(account_id, item.id, up)
                    .await
                    .map(|_| ());
            }
        }
        let new = crate::mapi::NewMessage {
            item_class: WORK_HOURS_CLASS.to_owned(),
            associated: true,
            props: serde_json::json!({}),
            overlay: vec![blob],
            ..Default::default()
        };
        self.create_message(account_id, calendar.id, new)
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAB_STYLE: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?><Root xmlns=\"WorkingHours.xsd\"><WorkHoursVersion1><TimeZone><Bias>-60</Bias><Standard><Bias>0</Bias><ChangeDate><Time>03:00:00</Time><Date>0000/10/05</Date><DayOfWeek>0</DayOfWeek></ChangeDate></Standard><DaylightSavings><Bias>-60</Bias><ChangeDate><Time>02:00:00</Time><Date>0000/03/05</Date><DayOfWeek>0</DayOfWeek></ChangeDate></DaylightSavings><Name>W. Europe Standard Time</Name></TimeZone><TimeSlot><Start>09:00:00</Start><End>17:30:00</End></TimeSlot><WorkDays>Monday Tuesday Thursday</WorkDays></WorkHoursVersion1></Root>";

    #[test]
    fn parses_what_the_original_writes() {
        let w = WorkingHours::parse_xml(LAB_STYLE.as_bytes()).unwrap();
        assert_eq!((w.start_minutes, w.end_minutes), (540, 1050));
        assert_eq!(w.days, days::MONDAY | days::TUESDAY | days::THURSDAY);
        assert_eq!(
            (w.time_zone.name.as_str(), w.time_zone.bias),
            ("W. Europe Standard Time", -60)
        );
        assert_eq!(
            (
                w.time_zone.daylight.bias,
                w.time_zone.daylight.time.as_str(),
                w.time_zone.standard.date.as_str()
            ),
            (-60, "02:00:00", "0000/10/05")
        );
        assert!(!w.is_default);
    }

    #[test]
    fn combined_day_names_parse_and_serialize_like_the_flags_enum() {
        // Lab: the working hours message of a mailbox says `<WorkDays>Weekdays</WorkDays>`.
        let xml = LAB_STYLE.replace("Monday Tuesday Thursday", "Weekdays");
        let w = WorkingHours::parse_xml(xml.as_bytes()).unwrap();
        assert_eq!(w.days, days::WORK_WEEK);
        assert!(w.to_xml().contains("<WorkDays>Weekdays</WorkDays>"));
        let all = WorkingHours {
            days: 0x7F,
            ..w.clone()
        };
        assert!(all.to_xml().contains("<WorkDays>AllDays</WorkDays>"));
        let mixed = WorkingHours {
            days: days::WORK_WEEK | days::SATURDAY,
            ..w
        };
        assert!(
            mixed
                .to_xml()
                .contains("<WorkDays>Weekdays Saturday</WorkDays>")
        );
    }

    #[test]
    fn round_trips_and_defaults_are_the_work_week() {
        let w = WorkingHours::parse_xml(LAB_STYLE.as_bytes()).unwrap();
        assert_eq!(WorkingHours::parse_xml(w.to_xml().as_bytes()), Some(w));
        let d = WorkingHours::default();
        assert_eq!(
            (d.days, d.start_minutes, d.end_minutes),
            (days::WORK_WEEK, 480, 1020)
        );
    }

    /// The document `Set-MailboxCalendarConfiguration` wrote on the lab (reatest2, 2026-12-13) for a mailbox without one.
    const LAB_SERVER_DOC: &str = "<?xml version=\"1.0\"?>\r\n<Root xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns=\"WorkingHours.xsd\">\r\n  <WorkHoursVersion1>\r\n    <TimeZone>\r\n      <Bias>480</Bias>\r\n      <Standard>\r\n        <Bias>0</Bias>\r\n        <ChangeDate>\r\n          <Time>02:00:00</Time>\r\n          <Date>00/11/01</Date>\r\n          <DayOfWeek>0</DayOfWeek>\r\n        </ChangeDate>\r\n      </Standard>\r\n      <DaylightSavings>\r\n        <Bias>-60</Bias>\r\n        <ChangeDate>\r\n          <Time>02:00:00</Time>\r\n          <Date>00/03/02</Date>\r\n          <DayOfWeek>0</DayOfWeek>\r\n        </ChangeDate>\r\n      </DaylightSavings>\r\n      <Name>Pacific Standard Time</Name>\r\n    </TimeZone>\r\n    <TimeSlot>\r\n      <Start>08:00:00</Start>\r\n      <End>17:00:00</End>\r\n    </TimeSlot>\r\n    <WorkDays>Weekdays</WorkDays>\r\n  </WorkHoursVersion1>\r\n</Root>";

    #[test]
    fn writes_the_document_the_server_writes() {
        let w = WorkingHours::parse_xml(LAB_SERVER_DOC.as_bytes()).unwrap();
        assert_eq!((w.days, w.start_minutes, w.end_minutes, w.time_zone.bias), (days::WORK_WEEK, 480, 1020, 480));
        assert_eq!(w.to_xml(), LAB_SERVER_DOC);
    }

    #[test]
    fn broken_documents_are_refused() {
        assert!(WorkingHours::parse_xml(b"<Root/>").is_none());
        assert!(WorkingHours::parse_xml(&vec![b'<'; 100_000]).is_none());
        assert!(
            WorkingHours::parse_xml(LAB_STYLE.replace("09:00:00", "99:00:00").as_bytes()).is_none()
        );
        let utf16: Vec<u8> = [0xFFu8, 0xFE]
            .into_iter()
            .chain(LAB_STYLE.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert!(WorkingHours::parse_xml(&utf16).is_some());
    }
}
