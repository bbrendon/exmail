//! The Resource Booking Attendant for room and equipment mailboxes with `AutomateProcessing = AutoAccept`.
//!
//! The decision and
//! the texts are `ex_cal::booking`. Every handled message ends in Deleted Items.

use crate::{
    Host, MailboxInfo, Result,
    attendant::{self, DELEGATION_HEADER, Delivery, Verdict, apply, booking_config, remove_message},
    calendar::{self, Entry},
    meeting::{self, MeetingInfo},
};
use chrono::Utc;
use ex_cal::{
    Zone,
    booking::{self as rules, BookingRole, CalendarConfiguration, MeetingConflict, Outcome as Decision, ResponseText, RoleQuery},
    busy::{ConflictOptions, check_conflicts},
    ical::{Calendar, ExportOptions, Imported, Method},
    itip::{self, Action, MeetingMessageClass, ProcessContext},
};
use ex_pim::{CalendarItem, ResponseStatus};

/// Plain text of the generated HTML body, as Exchange's converter writes it (verified against the lab):
/// paragraphs and `<br>` give blank lines, a rule is 32 underscores, a link keeps its target as `text<mailto:a@b>`,
/// the empty first cell of a table row indents it by eight spaces.
// The text alternative of a resource booking response (HTML to plain text conversion of the body).
pub(crate) fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    // Newlines owed before the next text.
    let mut owed = 0usize;
    let mut href: Option<String> = None;
    let mut cell_text = false;
    let mut skip = false;
    let mut rest = html;
    let mut text_run = String::new();
    let flush = |run: &mut String, out: &mut String, owed: &mut usize, cell_text: &mut bool| {
        let t = run.replace("&nbsp;", "\u{a0}").replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">");
        run.clear();
        let collapsed = t.split(|c: char| c.is_whitespace() && c != '\u{a0}').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            return;
        }
        let collapsed = collapsed.replace('\u{a0}', " ");
        // Only a non-breaking space in a cell: keep it as the indentation.
        if collapsed.trim().is_empty() {
            return;
        }
        if *owed > 0 && !out.is_empty() {
            out.push_str(&"\n".repeat(*owed));
        }
        *owed = 0;
        out.push_str(&collapsed);
        *cell_text = true;
    };
    while let Some(i) = rest.find('<') {
        text_run.push_str(&rest[..i]);
        let Some(j) = rest[i..].find('>') else { break };
        let tag = rest[i + 1..i + j].trim().to_owned();
        rest = &rest[i + j + 1..];
        let lower = tag.to_ascii_lowercase();
        let name = lower.trim_start_matches('/').split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("").to_owned();
        let closing = lower.starts_with('/');
        if name == "head" {
            skip = !closing;
            continue;
        }
        if skip {
            continue;
        }
        match (name.as_str(), closing) {
            ("a", false) => {
                flush(&mut text_run, &mut out, &mut owed, &mut cell_text);
                href = tag.split("href=\"").nth(1).and_then(|h| h.split('"').next()).map(str::to_owned);
            }
            ("a", true) => {
                flush(&mut text_run, &mut out, &mut owed, &mut cell_text);
                if let Some(h) = href.take() {
                    out.push_str(&format!("<{h}>"));
                }
            }
            ("p", _) | ("table", false) => {
                flush(&mut text_run, &mut out, &mut owed, &mut cell_text);
                owed = owed.max(2);
            }
            ("br", _) => {
                flush(&mut text_run, &mut out, &mut owed, &mut cell_text);
                owed += 1;
            }
            ("hr", _) => {
                flush(&mut text_run, &mut out, &mut owed, &mut cell_text);
                out.push_str(&"\n".repeat(owed.max(1)));
                out.push_str(&"_".repeat(32));
                owed = 1;
            }
            ("b", true) => {
                flush(&mut text_run, &mut out, &mut owed, &mut cell_text);
                owed = owed.max(1);
            }
            ("tr", true) => {
                flush(&mut text_run, &mut out, &mut owed, &mut cell_text);
                owed = owed.max(1);
            }
            ("td", false) | ("th", false) => {
                flush(&mut text_run, &mut out, &mut owed, &mut cell_text);
                cell_text = false;
            }
            ("td", true) | ("th", true) => {
                let empty = text_run.replace("&nbsp;", "").trim().is_empty() && !cell_text;
                let had_nbsp = text_run.contains("&nbsp;");
                flush(&mut text_run, &mut out, &mut owed, &mut cell_text);
                if empty && had_nbsp {
                    // The indentation cell opens a row: the row starts a new line.
                    if owed > 0 && !out.is_empty() {
                        out.push_str(&"\n".repeat(owed));
                    }
                    owed = 0;
                    out.push_str("        ");
                }
            }
            _ => {}
        }
        if !matches!(name.as_str(), "a" | "td" | "th" | "p" | "table" | "br" | "hr" | "b" | "tr") {
            // Inline markup (font, body, html, tbody): its text joins the current run.
        }
    }
    text_run.push_str(rest);
    flush(&mut text_run, &mut out, &mut owed, &mut cell_text);
    out
}

fn roles(host: &dyn Host, resource: i64, requester: Option<i64>) -> RoleQuery {
    let s = host.standing(requester, resource);
    RoleQuery {
        role: if s.may_request_out_of_policy {
            BookingRole::RequestOutOfPolicy
        } else if s.may_book {
            BookingRole::BookInPolicy
        } else if s.may_request {
            BookingRole::RequestInPolicy
        } else {
            BookingRole::NoRole
        },
        request_in_policy: s.may_request,
        book_in_policy: s.may_book,
    }
}

/// The calendar items of the resource that collide with the request, as the attendant lists them.
fn conflicts_of(item: &CalendarItem, others: &[&Entry], cfg: &CalendarConfiguration, now: chrono::DateTime<Utc>, zone: &Zone) -> (ex_cal::busy::ConflictReport, Vec<MeetingConflict>) {
    let existing: Vec<CalendarItem> = others.iter().map(|e| e.cal.clone()).filter(|c| !c.is_cancelled).collect();
    // The window ends at the end of the booking window (also for 0
    // days: the end of today), and is dropped when it ends before the request starts.
    let horizon = Some(rules::end_of_booking_window(now, zone, cfg.booking_window_in_days)).filter(|h| item.start.is_none_or(|s| *h >= s));
    let report = check_conflicts(item, &existing, &ConflictOptions { horizon, ..Default::default() });
    let mut list: Vec<MeetingConflict> = vec![];
    for c in &report.conflicts {
        for w in if item.recurrence.is_some() { &c.with[..1] } else { &c.with[..] } {
            let display = w.organizer.as_ref().and_then(|o| existing.iter().find(|e| e.uid == w.uid).and_then(|e| e.organizer.as_ref()).filter(|p| p.email.eq_ignore_ascii_case(o)).map(|p| p.name.clone())).filter(|n| !n.is_empty());
            let smtp = w.organizer.clone().unwrap_or_default();
            list.push(MeetingConflict { start: w.start, end: w.end, organizer_display: display.unwrap_or_else(|| smtp.clone()), organizer_smtp: smtp });
        }
    }
    rules::sort_conflicts(&mut list);
    (report, list)
}

/// Answers `item` as the resource: updates the item, sends the response with the attendant's text.
async fn respond(host: &dyn Host, me: &MailboxInfo, item: &CalendarItem, status: ResponseStatus, text: &ResponseText, prefix: bool, now: chrono::DateTime<Utc>) -> Result<CalendarItem> {
    let html = text.body();
    let plain = strip_tags(&html);
    let r = itip::respond(item, &me.address, status, Some(&plain), &ExportOptions::new(now))?;
    if let Some(mut msg) = r.reply {
        if prefix {
            let p = text.subject_prefix();
            if !p.is_empty() {
                msg.subject = format!("{p}{}", item.subject);
            }
        }
        let raw = meeting::compose(&msg, &me.display_name, now, host.hostname(), Some(plain), Some(html))?;
        let raw = meeting::with_item_child_index(host.store(), me.id, &msg, raw, now).await;
        host.send(me.id, raw.clone(), msg.to.clone()).await.map_err(crate::Error::Send)?;
        meeting::save_sent_copy(host.store(), me.id, &raw, &msg).await?;
    }
    Ok(r.item)
}

/// Sends the request (or cancellation) to a delegate of the resource for approval.
async fn forward_to_delegates(host: &dyn Host, me: &MailboxInfo, cal: &Calendar, imp: Option<&Imported>, text: Option<&ResponseText>, now: chrono::DateTime<Utc>) -> Result<()> {
    let Some(method) = cal.method.clone() else { return Ok(()) };
    for id in host.delegates(me.id) {
        let Some(d) = host.mailbox(id) else { continue };
        let Some(props) = meeting::props_from_calendar(cal, now, &Zone::utc()) else { continue };
        let subject = imp.map(|i| i.item.subject.clone()).unwrap_or_default();
        let msg = itip::Message {
            method: method.clone(),
            calendar: cal.clone(),
            from: me.address.clone(),
            to: vec![d.address.clone()],
            subject: format!("FW: {subject}"),
            class: if method == Method::Cancel { MeetingMessageClass::Canceled } else { MeetingMessageClass::Request },
            props,
        };
        let html = text.map(|t| t.delegate_body());
        let plain = html.as_deref().map(strip_tags);
        let raw = meeting::compose(&msg, &me.display_name, now, host.hostname(), plain, html)?;
        let mut tagged = format!("{DELEGATION_HEADER}: {}\r\n", me.address).into_bytes();
        tagged.extend_from_slice(&raw);
        host.send(me.id, tagged.clone(), vec![d.address]).await.map_err(crate::Error::Send)?;
        meeting::save_sent_copy(host.store(), me.id, &tagged, &msg).await?;
    }
    Ok(())
}

pub(crate) async fn process(host: &dyn Host, me: &MailboxInfo, cfg: &CalendarConfiguration, d: &Delivery<'_>, cal: &Calendar, imp: Option<&Imported>, sender: Option<&str>) -> Result<Verdict> {
    let account = me.id;
    let store = host.store();
    let now = Utc::now();
    let zone = Zone::utc();
    // The resource's zone and working hours come from its own
    // working hours configuration (the server zone and no working hours test without one).
    let hours = crate::hours::Hours::load(store.working_hours(account).await.ok());
    let mut message = d.item.clone();
    if let Some((class, info)) = attendant::message_info(None, cal, imp, now, &zone, d) {
        message = meeting::stamp(store, account, &d.item, &class, &info).await?;
    }
    if !d.internal && !cfg.process_external_meeting_messages {
        remove_message(host, account, &message).await?;
        return Ok(Verdict::Removed);
    }
    let (folder, entries) = calendar::entries(store, account).await?;
    let existing: Vec<CalendarItem> = entries.iter().map(|e| e.cal.clone()).collect();
    let addresses = me.addresses();
    let mut ctx = ProcessContext::new(&addresses.iter().map(String::as_str).collect::<Vec<_>>(), now, zone.clone());
    ctx.sender = sender.map(str::to_owned);
    ctx.attachments = meeting::files_of(d.raw);
    ctx.remove_cancelled = true;
    ctx.tentative_on_request = true;
    let outcomes = itip::process(cal, &existing, &ctx);
    let Some(o) = outcomes.first() else {
        remove_message(host, account, &message).await?;
        return Ok(Verdict::Removed);
    };
    match &cal.method {
        Some(Method::Request) => {}
        Some(Method::Cancel) => {
            // ProcessMeetingCancellation: the item goes; a request that was pending approval is cancelled at the
            // delegates too.
            let pending = match &o.action {
                Action::Delete { index } => entries[*index].cal.busy == ex_pim::BusyStatus::Tentative,
                _ => false,
            };
            apply(host, account, &folder, &entries, o, me, message.conv_index.as_deref()).await?;
            if pending && cfg.forward_requests_to_delegates {
                forward_to_delegates(host, me, cal, imp, None, now).await?;
            }
            remove_message(host, account, &message).await?;
            return Ok(Verdict::Removed);
        }
        _ => {
            // Responses and the like: only the organizer's tracking changes.
            apply(host, account, &folder, &entries, o, me, message.conv_index.as_deref()).await?;
            remove_message(host, account, &message).await?;
            return Ok(Verdict::Removed);
        }
    }
    let item = match &o.action {
        Action::Create(c) => c.clone(),
        Action::Replace { item, .. } => item.clone(),
        _ => {
            remove_message(host, account, &message).await?;
            return Ok(Verdict::Removed);
        }
    };
    let saved = apply(host, account, &folder, &entries, o, me, message.conv_index.as_deref()).await?;
    // The resource's other items: the request itself is not a conflict with its own earlier version.
    let others: Vec<&Entry> = entries.iter().filter(|e| e.cal.uid != item.uid).collect();
    let bcfg = booking_config(cfg);
    let (report, list) = conflicts_of(&item, &others, &bcfg, now, &hours.zone);
    let requester = if d.internal { sender.and_then(|s| host.mailbox_for_address(s)).map(|m| m.id) } else { None };
    // Every occurrence of a series up to the end of the booking window (or the single meeting) must lie inside.
    let inside_working_hours = match &hours.period {
        Some(_) if bcfg.schedule_only_during_work_hours => {
            if item.recurrence.is_some() {
                let end = rules::end_of_booking_window(now, &hours.zone, bcfg.booking_window_in_days);
                ex_cal::series::expand(&item, now, end).iter().all(|o| hours.contains(o.start, o.end))
            } else {
                match (item.start, item.end) {
                    (Some(s), Some(e)) => hours.contains(s, e),
                    _ => true,
                }
            }
        }
        _ => true,
    };
    let request = rules::Request {
        item: &item,
        now,
        resource_zone: &hours.zone,
        roles: roles(host, account, requester),
        conflicts: list,
        working_hours: hours.period.clone(),
        inside_working_hours,
        resource_name: me.display_name.clone(),
    };
    let eval = rules::evaluate(&bcfg, &request);
    let mut stored = saved;
    let save = |c: CalendarItem, stored: &Option<ex_store::Item>| {
        let stored = stored.clone();
        async move {
            match stored {
                Some(i) => calendar::save(store, account, &i, &c).await.map(Some),
                None => Ok(None),
            }
        }
    };
    match eval.outcome {
        Decision::Delete => {}
        Decision::Decline => {
            respond(host, me, &item, ResponseStatus::Declined, &eval.response, true, now).await?;
            if let Some(i) = &stored {
                calendar::to_deleted(store, account, i).await?;
            }
        }
        Decision::Accept => {
            let mut c = respond(host, me, &item, ResponseStatus::Accepted, &eval.response, true, now).await?;
            if rules::must_decline_conflicting_occurrences(&bcfg, item.recurrence.is_some(), report.conflict_count()) {
                // Each conflicting occurrence of an accepted series is declined on its own.
                let one = rules::declined_instance_response(&eval.response);
                for x in &report.conflicts {
                    let r = itip::respond_occurrence(&c, x.occurrence.original_start, &me.address, ResponseStatus::Declined, None, &ExportOptions::new(now))?;
                    if let Some(mut msg) = r.reply {
                        let p = one.subject_prefix();
                        msg.subject = format!("{p}{}", item.subject);
                        let html = one.body();
                        let raw = meeting::compose(&msg, &me.display_name, now, host.hostname(), Some(strip_tags(&html)), Some(html))?;
                        let raw = meeting::with_item_child_index(host.store(), me.id, &msg, raw, now).await;
                        host.send(me.id, raw.clone(), msg.to.clone()).await.map_err(crate::Error::Send)?;
                        meeting::save_sent_copy(host.store(), me.id, &raw, &msg).await?;
                    }
                    c = r.item;
                    if !c.deleted_occurrences.contains(&x.occurrence.original_start) {
                        c.deleted_occurrences.push(x.occurrence.original_start);
                    }
                }
            }
            rules::post_process(&mut c, &bcfg, now, &hours.zone);
            stored = save(c, &stored).await?.or(stored);
        }
        Decision::Tentative => {
            if bcfg.forward_requests_to_delegates {
                forward_to_delegates(host, me, cal, imp, Some(&eval.response), now).await?;
            }
            let ack = eval.response.acknowledgement();
            let mut c = respond(host, me, &item, ResponseStatus::Tentative, &ack, false, now).await?;
            c.busy = ex_pim::BusyStatus::Tentative;
            rules::post_process(&mut c, &bcfg, now, &hours.zone);
            stored = save(c, &stored).await?.or(stored);
        }
    }
    let _ = stored;
    remove_message(host, account, &message).await?;
    let _ = MeetingInfo::default();
    Ok(Verdict::Removed)
}
