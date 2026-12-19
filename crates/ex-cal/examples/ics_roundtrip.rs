//! Reads an iCalendar file (as a lab Exchange sent it), imports it as the recipient would and exports the
//! meeting again as the organizer's REQUEST or CANCEL. diff the result (tests/live/cal_send_series.py captures the lab messages, `tests/fixtures/exchange` keeps three) against
//! the original to find export differences. Usage: ics_roundtrip <file.ics> <request|cancel|update>
use chrono::{TimeZone, Utc};
use ex_cal::ical::{Calendar, ExportOptions, TzidStyle};
use ex_cal::itip::{self, Action, ProcessContext};
use ex_cal::Zone;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let text = std::fs::read_to_string(&args[1]).unwrap();
    let mode = args.get(2).map(String::as_str).unwrap_or("request");
    let now = Utc.with_ymd_and_hms(2026, 12, 5, 8, 22, 58).unwrap();
    let cal = Calendar::parse(&text).unwrap();
    let ctx = ProcessContext::new(&["nobody@invalid.test"], now, Zone::utc());
    let out = itip::process(&cal, &[], &ctx);
    let Action::Create(mut item) = out[0].action.clone() else { panic!("not a request: {:?}", out[0].action) };
    item.is_received = false;
    item.extra.remove("intended_busy");
    // The attendee copy is tentative; the organizer's own item shows the intended status.
    if item.busy == ex_pim::BusyStatus::Tentative {
        item.busy = ex_pim::BusyStatus::Busy;
    }
    let mut opts = ExportOptions::new(now);
    opts.tzid_style = TzidStyle::Windows;
    let msg = match mode {
        "cancel" => itip::cancel(&item, &opts).unwrap(),
        "update" => itip::request(&item, true, &opts).unwrap(),
        _ => itip::request(&item, false, &opts).unwrap(),
    };
    print!("{}", msg.calendar.to_text());
    eprintln!("subject: {}", msg.subject);
}
