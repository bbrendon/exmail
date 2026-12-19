//! `PidLidRecurrencePattern`: the human readable description of a recurrence (en-US).
//!
//! The text depends on the current time (the number of occurrences
//! still to come) and on the culture; this is the invariant en-US text a lab mailbox shows.

use super::{Blob, Pattern, Range, midnight};
use crate::recur::rule_from_pim;
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Timelike};

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

fn days_text(mask: u8, format: char) -> String {
    const WEEKDAYS: u8 = 0b0011_1110;
    const WEEKEND: u8 = 0b0100_0001;
    if mask == WEEKDAYS {
        return match format {
            's' => "weekday",
            'p' => "weekdays",
            _ => "weekday(s)",
        }
        .into();
    }
    if mask == WEEKEND {
        return "weekend day".into();
    }
    if mask == 0x7F {
        return match format {
            's' => "day",
            'p' => "every day of the week",
            _ => "every day",
        }
        .into();
    }
    let names: Vec<&str> = (0..7).filter(|i| mask & (1 << i) != 0).map(|i| DAYS[i]).collect();
    match names.len() {
        1 => names[0].to_owned(),
        2 => format!("{} and {}", names[0], names[1]),
        3 => format!("{}, {}, and {}", names[0], names[1], names[2]),
        4 => format!("{}, {}, {} and {}", names[0], names[1], names[2], names[3]),
        5 => format!("{}, {}, {}, {}, and {}", names[0], names[1], names[2], names[3], names[4]),
        6 => format!("{}, {}, {}, {}, {}, and {}", names[0], names[1], names[2], names[3], names[4], names[5]),
        _ => format!("{}, {}, {}, {}, {}, {} and {}", names[0], names[1], names[2], names[3], names[4], names[5], names[6]),
    }
}

fn order_text(order: i8) -> &'static str {
    match order {
        1 => "first",
        2 => "second",
        3 => "third",
        4 => "fourth",
        _ => "last",
    }
}

fn pattern_text(p: &Pattern) -> String {
    match p {
        Pattern::Daily { interval: 1 } => "Occurs every day".into(),
        Pattern::Daily { interval: 2 } => "Occurs every other day".into(),
        Pattern::Daily { interval } => format!("Occurs every {interval} days"),
        Pattern::Weekly { interval: 1, days, .. } => format!("Occurs every {}", days_text(*days, 's')),
        Pattern::Weekly { interval: 2, days, .. } => format!("Occurs on {} every other week", days_text(*days, 'p')),
        Pattern::Weekly { interval, days, .. } => format!("Occurs on {} every {interval} weeks", days_text(*days, 'p')),
        Pattern::Monthly { interval: 1, day, .. } => format!("Occurs every month on day {day} of the month"),
        Pattern::Monthly { interval: 2, day, .. } => format!("Occurs every other month on day {day} of the month"),
        Pattern::Monthly { interval, day, .. } => format!("Occurs every {interval} months on day {day} of the month"),
        Pattern::MonthlyNth { interval: 1, days, order, .. } => format!("Occurs every month on the {} {} of the month", order_text(*order), days_text(*days, 's')),
        Pattern::MonthlyNth { interval: 2, days, order, .. } => format!("Occurs every other month on the {} {} of the month", order_text(*order), days_text(*days, 's')),
        Pattern::MonthlyNth { interval, days, order, .. } => format!("Occurs every {interval} months on the {} {} of the month", order_text(*order), days_text(*days, 's')),
        Pattern::Yearly { month, day, .. } => format!("Occurs every {} {day}", MONTHS[usize::from((*month).clamp(1, 12) - 1)]),
        Pattern::YearlyNth { month, days, order, .. } => format!("Occurs on the {} {} of {}", order_text(*order), days_text(*days, 's'), MONTHS[usize::from((*month).clamp(1, 12) - 1)]),
    }
}

fn date_text(d: NaiveDate) -> String {
    format!("{}/{}/{}", d.month(), d.day(), d.year())
}

fn time_text(minutes: i64) -> String {
    let t = NaiveDate::from_ymd_opt(2000, 1, 1).expect("date").and_hms_opt(0, 0, 0).expect("midnight") + Duration::minutes(minutes);
    let (h, m) = (t.hour(), t.minute());
    format!("{}:{:02} {}", if h % 12 == 0 { 12 } else { h % 12 }, m, if h < 12 { "AM" } else { "PM" })
}

impl Blob {
    /// The description Exchange stores in `PidLidRecurrencePattern`; `now` is the current local time of the series
    /// time zone (the "N more occurrences" count depends on it).
    pub fn when(&self, now: NaiveDateTime) -> String {
        let span = i64::from(self.end_offset - self.start_offset);
        if self.start_offset < 0 || self.end_offset < 0 {
            return String::new();
        }
        let (days, hours, minutes) = (span / 1440, span / 60 % 24, span % 60);
        let pattern = pattern_text(&self.pattern);
        let start_date = date_text(self.start_date);
        let end_date = date_text(self.end_date);
        let with_end = self.range != Range::NoEnd;
        let from = time_text(i64::from(self.start_offset));
        let effective = if with_end { format!("effective {start_date} until {end_date}.") } else { format!("effective {start_date}.") };
        let mut text = if self.start_offset % 1440 == 0 && (span == 1440 || span == 0) {
            format!("{pattern} {effective}")
        } else if days == 0 {
            if hours != 0 || minutes != 0 {
                format!("{pattern} from {from} to {} {effective}", time_text(i64::from(self.start_offset) + span))
            } else {
                format!("{pattern} at {from} {effective}")
            }
        } else {
            let mut parts: Vec<String> = vec![if days == 1 { "1 day".into() } else { format!("{days} days") }];
            if hours != 0 {
                parts.push(if hours == 1 { "1 hour".into() } else { format!("{hours} hours") });
            }
            if minutes != 0 {
                parts.push(format!("{minutes} minutes"));
            }
            // The "no end date" texts of several days put a comma before "and".
            let oxford = !with_end && days > 1;
            let last = parts.pop().expect("a part");
            let duration = match parts.len() {
                0 => last,
                1 => format!("{} and {last}", parts[0]),
                _ => format!("{}{} and {last}", parts.join(", "), if oxford { "," } else { "" }),
            };
                        if hours == 0 && minutes == 0 {
                format!("{pattern} at {from} for {duration} {effective}")
            } else {
                format!("{pattern} from {from} for {duration} {effective}")
            }
        };
        if let Range::Numbered(total) = self.range {
            let since = self.occurrences_since_start(now);
            let left = i64::from(total) - since;
            if left > 0 {
                text.push(' ');
                text.push_str(&if left == 1 { "There is one more occurrence.".to_owned() } else { format!("There are {left} more occurrences.") });
            }
        }
        text
    }

    fn occurrences_since_start(&self, now: NaiveDateTime) -> i64 {
        let start = midnight(self.start_date) + Duration::minutes(i64::from(self.start_offset));
        if now < start {
            return 0;
        }
        let cutoff = if now.time().num_seconds_from_midnight() < (self.start_offset.max(0) as u32) * 60 { now.date() - Duration::days(1) } else { now.date() };
        let Ok(rec) = self.to_recurrence() else { return 0 };
        rule_from_pim(&rec).iter_local(start, None).take(2000).take_while(|l| l.date() <= cutoff).count() as i64
    }
}
