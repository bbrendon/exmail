//! The Calendar Repair Assistant (CRA): compares each meeting of a mailbox with the other side's copy and repairs
//! the other side with Repair Update Messages (RUMs).
//!
//! The policy is built
//! from the server's `CalendarRepairMode` (default `RepairAndValidate`, `msExchCalendarRepairFlags` 11),
//! `CalendarRepairIntervalEndWindow` (default 7 days) and `CalendarRepairMissingItemFixDisabled` (default
//! false), with a window of 0 days back (`CalendarRepairAssistant.OnWorkCycleCheckpoint`).
//!
//! What it does per meeting in the window (`CalendarValidator.ValidateMeeting`): the organizer's copy is compared
//! with every attendee's copy, an attendee's copy with the organizer's (`MeetingComparer.Run`: the primary
//! checks `CanValidateOwnerCheck`, `MeetingExistenceCheck`, then the chain of `ConsistencyCheckFactory`). Every
//! check that fails yields an `Inconsistency`; `RumFactory.ShouldSendRum` turns the ones owned by the other
//! side into a RUM, and only when the policy repairs that flag and the other mailbox's `AutomateProcessing` is
//! `AutoUpdate`:
//!
//! | base copy | inconsistency (flag)                                            | RUM                         |
//! |-----------|-----------------------------------------------------------------|-----------------------------|
//! | organizer | attendee copy lost (`MissingItem`)                              | update (`MissingAttendeeItemRumInfo`) |
//! | organizer | version, time, time zone, location, recurrence differ           | update (`UpdateRumInfo`)    |
//! | organizer | cancelled meeting still live at the attendee / the reverse (`Cancellation`) | cancellation / update |
//! | attendee  | organizer's copy gone (`OrphanedMeeting`)                       | inquiry (`AttendeeInquiryRumInfo`) |
//! | attendee  | the organizer recorded another answer (`Response`)              | response (`ResponseRumInfo`) |
//! | either    | the same meeting twice in one calendar (`DuplicatedItem`)       | the extra copies go to Deleted Items |
//!
//! `ValidateOnly` reports and sends nothing.
//!
//! exmail differences, all because it has no Calendar Version Store (CVS) and only sees its own mailboxes:
//! * the organizer and the attendee must both be mailboxes of this server (others are not validated);
//! * what the CVS answers ("the client deleted this", "the client moved this", "the meeting was cancelled") is
//!   answered from the mailbox itself: Deleted Items and the Recoverable Items deletions of the calendar
//!   folder are client deletions; an item that sits in another folder was moved out by something else;
//!   a cancellation in Sent Items is a cancelled meeting. Without a trace the CVS has no deleted version and
//!   Exchange repairs nothing either;
//! * the attendee's `ModifiedLocation` client intent is read from the last meeting request in the attendee's
//!   Inbox and Deleted Items: a location that differs from what that request said was changed by the attendee
//!   and is left alone, and so is one with no such request to compare with;
//! * Exchange's inquiry travels as an `IPM.Schedule.Inquiry` message that the organizer's Calendar Attendant
//!   processes; here the organizer side (`MeetingInquiryMessage.Process`) runs in the same step;
//! * the recurrence blob of an item is the projection of exmail's recurrence model (`mapi_recur::Blob::from_item`),
//!   so the anomalies of a blob and the differences between blob and exception attachments cannot occur; the
//!   checks that report them are ported all the same;
//! * `ExtraOccurrenceDeletion` and `MissingOccurrenceDeletion` are never produced by this build's checks, and
//!   `ModifiedOccurrenceMatch` (a single-occurrence update) only with `RepairPolicy::repair_modified_occurrence_time`
//!   (`RepairAttendeeInconsistentModifiedOccurrenceTime`, `Enabled=false` by default);
//! * both items are never occurrences here (a series is one item), so `RumFactory.ShouldSendRum`'s
//!   "occurrence against occurrence" refusal has nothing to refuse.

use crate::{
    DistributionList, Error, Host, MailboxInfo, Result,
    calendar::{self, Entry},
    meeting, settings,
};
use chrono::{DateTime, Duration, Utc};
use ex_cal::{
    Zone,
    booking::CalendarProcessing,
    goid::{self, GlobalObjectId},
    ical::ExportOptions,
    itip,
    mapi_recur::{self, Blob},
};
use ex_pim::{CalendarItem, ResponseStatus};
use ex_store::{AccountKind, DumpsterFolder, Flags, FolderRole, Item, Store};
use std::{collections::HashSet, time::Duration as StdDuration};
use tracing::{debug, info, warn};

/// RUMs on their way through the transport. Exchange marks a repair update with
/// `PidLidAppointmentAuxiliaryFlags` `RepairUpdateMessage` on the message item (`RumDecorator.AdjustRumMessage`);
/// the MIME of the message carries nothing of it. The mark travels in this process, keyed by the Message-ID the
/// RUM was composed with, and the attendant stores it on the delivered message (`MeetingInfo::repair_update`).
static PENDING_RUMS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn mark_rum(raw: &[u8]) {
    if let Some(id) = crate::attendant::header(raw, "Message-ID")
        && let Ok(mut p) = PENDING_RUMS.lock()
    {
        if p.len() > 10_000 {
            p.clear();
        }
        p.push(id);
    }
}

/// Whether a delivered message is a repair update (and forgets the mark).
pub(crate) fn take_rum_mark(raw: &[u8]) -> bool {
    let Some(id) = crate::attendant::header(raw, "Message-ID") else { return false };
    let Ok(mut p) = PENDING_RUMS.lock() else { return false };
    match p.iter().position(|x| *x == id) {
        Some(i) => {
            p.swap_remove(i);
            true
        }
        None => false,
    }
}

/// `CalendarRepairType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairMode {
    ValidateOnly,
    RepairAndValidate,
}

/// The server's CRA policy (`CalendarRepairPolicy`, filled as in `CalendarRepairAssistant.OnWorkCycleCheckpoint`).
#[derive(Debug, Clone)]
pub struct RepairPolicy {
    /// `TimeBasedAssistants.settings.ini [CalendarRepairAssistant] Enabled`.
    pub enabled: bool,
    /// `ADServer.CalendarRepairMode`.
    pub mode: RepairMode,
    /// `DaysInWindowBackward`, set to 0 by the assistant.
    pub days_back: u32,
    /// `ADServer.CalendarRepairIntervalEndWindow`.
    pub days_forward: u32,
    /// Not `ADServer.CalendarRepairMissingItemFixDisabled`: removes `MissingItem` from the repair flags.
    pub missing_item_fix: bool,
    /// `[CalendarRepairAssistant] WorkCycle`.
    pub work_cycle: StdDuration,
    /// `CalendarRepairConfiguration.RepairAttendeeInconsistentModifiedOccurrenceTime.Enabled`: the attendee's
    /// modified occurrence that starts or ends at another time than the organizer's is repaired with a
    /// single-occurrence update. Off in the shipped configuration.
    pub repair_modified_occurrence_time: bool,
}

impl Default for RepairPolicy {
    fn default() -> Self {
        RepairPolicy { enabled: true, mode: RepairMode::RepairAndValidate, days_back: 0, days_forward: 7, missing_item_fix: true, work_cycle: StdDuration::from_secs(24 * 3600), repair_modified_occurrence_time: false }
    }
}

impl RepairPolicy {
    /// `CalendarRepairPolicy.ContainsRepairFlag`: `InitializeWithDefaults` has every flag, the server setting
    /// takes `MissingItem` (and `ExtraOccurrenceDeletion`) away.
    fn repairs(&self, flag: Flag) -> bool {
        self.mode == RepairMode::RepairAndValidate && (self.missing_item_fix || flag != Flag::MissingItem)
    }
}

/// `CalendarInconsistencyFlag` (the ones this port can detect).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Flag {
    OrphanedMeeting,
    VersionInfo,
    TimeOverlap,
    StartTime,
    StartTimeZone,
    RecurringTimeZone,
    Location,
    Cancellation,
    RecurrenceBlob,
    /// `CalendarInconsistencyFlag.RecurrenceAnomaly`: reported, never repaired (`Inconsistency.CreateRumInfo` is a no-op).
    RecurrenceAnomaly,
    /// `CalendarInconsistencyFlag.RecurringException`: reported, never repaired.
    RecurringException,
    ModifiedOccurrenceMatch,
    MissingItem,
    DuplicatedItem,
    Response,
    UserNotFound,
}

/// `RoleType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Organizer,
    Attendee,
}

/// One inconsistency the assistant found (Exchange logs these in the CRA log, `CalendarRepairLogInconsistencyEntry`).
#[derive(Debug, Clone)]
pub struct Finding {
    pub uid: String,
    pub subject: String,
    /// The mailbox the other copy lives in.
    pub counterpart: Option<String>,
    pub flag: Flag,
    /// Whose copy is wrong.
    pub owner: Role,
    pub description: String,
    /// A RUM (or the duplicate removal) was made for it.
    pub repaired: bool,
}

/// What one pass over a mailbox did (`CalendarRepairAssistantLogEntry`).
#[derive(Debug, Clone, Default)]
pub struct Report {
    pub account: i64,
    /// Meetings looked at (`CalendarRepairPerfmon.TotalItemsInspected`).
    pub inspected: usize,
    /// Meetings for which a RUM went out or a duplicate was removed (`TotalItemsRepaired`).
    pub repaired: usize,
    pub findings: Vec<Finding>,
}

const MAX_MEETINGS: usize = 500;
const MAX_MEETINGS_WITH_DUPLICATES: usize = 1000;
/// `MeetingPropertiesMatchCheck.MaxTravelTimeThresholdInMinutes`.
const TIME_TOLERANCE_MINUTES: i64 = 120;

/// Runs the assistant over every user mailbox once (one work cycle). Does nothing when the policy is off.
pub async fn run_cycle(host: &dyn Host, policy: &RepairPolicy) -> Vec<Report> {
    run_cycle_at(host, policy, Utc::now()).await
}

pub async fn run_cycle_at(host: &dyn Host, policy: &RepairPolicy, now: DateTime<Utc>) -> Vec<Report> {
    if !policy.enabled {
        return vec![];
    }
    let accounts = match host.store().accounts().await {
        Ok(a) => a,
        Err(e) => {
            warn!(error = %e, "CalendarRepairAssistant could not list the mailboxes");
            return vec![];
        }
    };
    let mut reports = vec![];
    for a in accounts {
        match run_mailbox_at(host, policy, a.id, now).await {
            Ok(r) => reports.push(r),
            Err(e) => warn!(account = a.id, error = %e, "CalendarRepairAssistant failed for a mailbox"),
        }
    }
    reports
}

pub async fn run_mailbox(host: &dyn Host, policy: &RepairPolicy, account: i64) -> Result<Report> {
    run_mailbox_at(host, policy, account, Utc::now()).await
}

/// `CalendarRepairAssistant.InvokeTimeBasedCalendarAssistant` for one mailbox.
pub async fn run_mailbox_at(host: &dyn Host, policy: &RepairPolicy, account: i64, now: DateTime<Utc>) -> Result<Report> {
    let mut report = Report { account, ..Default::default() };
    let Some(me) = host.mailbox(account) else { return Ok(report) };
    // Only `UserMailbox`, `LinkedMailbox` and `GroupMailbox` (and no automated booking resource).
    if me.kind != AccountKind::User {
        return Ok(report);
    }
    let store = host.store();
    let (from, to) = (now - Duration::days(i64::from(policy.days_back)), now + Duration::days(i64::from(policy.days_forward)));
    // `CalendarQuery.GetMeetingsInRange`: meetings that overlap the window.
    let (_, entries) = calendar::entries(store, account).await?;
    let mut meetings: Vec<Entry> = entries.into_iter().filter(|e| e.cal.is_meeting && in_window(&e.cal, from, to)).collect();
    meetings.sort_by_key(|e| (e.cal.start, e.item.id));
    meetings.truncate(MAX_MEETINGS_WITH_DUPLICATES);

    // `CalendarValidator.RemoveDuplicates`: of the copies of one meeting the last stays.
    let mut duplicated: HashSet<String> = HashSet::new();
    let mut kept: Vec<Entry> = vec![];
    for e in meetings.into_iter().rev() {
        let uid = goid::uid_of_item(&e.cal);
        if !uid.is_empty() && kept.iter().any(|k| same_meeting(&k.cal, &e.cal)) {
            duplicated.insert(uid.clone());
            let mut repaired = false;
            if policy.mode == RepairMode::RepairAndValidate {
                calendar::to_deleted(store, account, &e.item).await?;
                repaired = true;
            }
            report.findings.push(Finding {
                uid,
                subject: e.cal.subject.clone(),
                counterpart: None,
                flag: Flag::DuplicatedItem,
                owner: Role::Organizer,
                description: "The calendar has the same meeting more than once.".into(),
                repaired,
            });
            if repaired {
                report.repaired += 1;
            }
        } else {
            kept.push(e);
        }
    }
    kept.reverse();
    kept.truncate(MAX_MEETINGS);

    // `RumFactory`/`RepairSteps`: what was sent to whom for which meeting.
    let mut sent: HashSet<(String, i64)> = HashSet::new();
    for e in &kept {
        report.inspected += 1;
        let uid = goid::uid_of_item(&e.cal);
        // `(!repairMode || !hasDuplicates)`: a meeting that had duplicates is only compared when nothing repairs.
        if policy.mode == RepairMode::RepairAndValidate && duplicated.contains(&uid) {
            continue;
        }
        let before = report.findings.len();
        let did = validate_meeting(host, policy, &me, e, now, &mut sent, &mut report.findings).await?;
        if did {
            report.repaired += 1;
        }
        for f in &report.findings[before..] {
            info!(account, uid = %f.uid, flag = ?f.flag, owner = ?f.owner, repaired = f.repaired, counterpart = ?f.counterpart, "CalendarRepairAssistant: {}", f.description);
        }
    }
    debug!(account, inspected = report.inspected, repaired = report.repaired, "CalendarRepairAssistant pass done");
    Ok(report)
}

fn same_meeting(a: &CalendarItem, b: &CalendarItem) -> bool {
    let (ua, ub) = (goid::uid_of_item(a), goid::uid_of_item(b));
    !ua.is_empty() && (ua == ub || GlobalObjectId::from_uid(&ua).same_meeting(&GlobalObjectId::from_uid(&ub)))
}

fn in_window(c: &CalendarItem, from: DateTime<Utc>, to: DateTime<Utc>) -> bool {
    if c.recurrence.is_some() {
        return !ex_cal::expand_limited(c, from, to, 1).is_empty();
    }
    match c.start {
        Some(s) => s < to && (c.end.unwrap_or(s) > from || s >= from),
        None => false,
    }
}

/// The other side of a meeting: its mailbox and, for an organizer's view, what the organizer recorded for it.
struct Counterpart {
    mailbox: MailboxInfo,
    /// The organizer's record of the attendee (`UserObject.ResponseType` / `ReplyTime`).
    recorded: ResponseStatus,
}

/// `CalendarValidator.ValidateMeeting`. Returns whether something was repaired.
async fn validate_meeting(host: &dyn Host, policy: &RepairPolicy, me: &MailboxInfo, base: &Entry, now: DateTime<Utc>, sent: &mut HashSet<(String, i64)>, findings: &mut Vec<Finding>) -> Result<bool> {
    let c = &base.cal;
    let uid = goid::uid_of_item(c);
    let Some(org) = c.organizer.as_ref().filter(|o| !o.email.trim().is_empty()) else {
        // "Unable to retrieve the organizer of the meeting."
        findings.push(Finding { uid, subject: c.subject.clone(), counterpart: None, flag: Flag::UserNotFound, owner: Role::Organizer, description: "Unable to retrieve the organizer of the meeting.".into(), repaired: false });
        return Ok(false);
    };
    let is_organizer = me.owns(&org.email);
    let mut counterparts: Vec<Counterpart> = vec![];
    if is_organizer {
        // `AttendeeExtractor.ExtractAttendees`: the individual attendees, the organizer left out. People of other
        // organizations are not mailboxes here.
        for u in extract_attendees(host, c, &org.email) {
            let Some(mb) = u.mailbox else { continue };
            if mb.id == me.id || counterparts.iter().any(|x| x.mailbox.id == mb.id) {
                continue;
            }
            counterparts.push(Counterpart { mailbox: mb, recorded: u.attendee.map_or(ResponseStatus::Unknown, |a| a.0) });
        }
    } else if let Some(mb) = host.mailbox_for_address(&org.email) {
        counterparts.push(Counterpart { mailbox: mb, recorded: ResponseStatus::Unknown });
    }
    let mut repaired = false;
    for other in counterparts {
        let r = if is_organizer { as_organizer(host, policy, me, base, &other, now, sent, findings).await? } else { as_attendee(host, policy, me, base, &other, now, findings).await? };
        repaired |= r;
    }
    Ok(repaired)
}

// ---------------------------------------------------------------------------------------------------------
// `AttendeeExtractor`: the individuals of an attendee list, distribution lists expanded.
// ---------------------------------------------------------------------------------------------------------

/// `maxAttendees` of the extractor (`CalendarValidator`'s participant limit).
const MAX_ATTENDEES: usize = 1000;
/// `Configuration.DLExpansionLimit` (`DefaultDLExpansionLimit`): lists expanded per meeting, the root lists included.
const DL_EXPANSION_LIMIT: usize = 10;

/// `UserObject`: one individual of the extraction.
#[derive(Debug, Clone)]
pub(crate) struct Individual {
    key: String,
    /// The mailbox of this server, when the recipient is one.
    pub(crate) mailbox: Option<MailboxInfo>,
    /// The meeting's `Attendee` (response, reply time); `None` for a member found through a list.
    pub(crate) attendee: Option<(ResponseStatus, Option<DateTime<Utc>>)>,
}

enum Recipient {
    Mailbox(MailboxInfo),
    List(DistributionList),
    /// Not in the directory (`ExtractUnaccessibleAttendee`), or a recipient that is neither.
    Other(String),
}

enum Control {
    Terminate,
    Skip,
    Continue,
}

struct Extractor<'a> {
    host: &'a dyn Host,
    organizer: &'a str,
    /// `AllVisitedAttendees` (`ADObjectId`s).
    visited: HashSet<String>,
    individuals: Vec<Individual>,
    /// `unaccessibleUsers`, by address.
    unaccessible: Vec<String>,
    /// `expandedDLCount`.
    expanded: usize,
}

impl Extractor<'_> {
    fn resolve(&self, address: &str) -> Recipient {
        if let Some(m) = self.host.mailbox_for_address(address) {
            return Recipient::Mailbox(m);
        }
        match self.host.distribution_list(address) {
            Some(l) => Recipient::List(l),
            None => Recipient::Other(address.trim().to_owned()),
        }
    }

    fn key(r: &Recipient) -> String {
        match r {
            Recipient::Mailbox(m) => format!("mailbox:{}", m.id),
            Recipient::List(l) => format!("list:{}", l.key),
            Recipient::Other(a) => format!("address:{}", a.to_ascii_lowercase()),
        }
    }

    fn count(&self) -> usize {
        self.individuals.len() + self.unaccessible.len()
    }

    /// `DLExpansionHandler.AddOrganizerFilteredAttendee`.
    fn add(&mut self, r: &Recipient, attendee: Option<(ResponseStatus, Option<DateTime<Utc>>)>) {
        let is_organizer = match r {
            Recipient::Mailbox(m) => m.owns(self.organizer),
            Recipient::Other(a) => a.eq_ignore_ascii_case(self.organizer.trim()),
            Recipient::List(_) => false,
        };
        if !is_organizer {
            self.individuals.push(Individual { key: Self::key(r), mailbox: if let Recipient::Mailbox(m) = r { Some(m.clone()) } else { None }, attendee });
        }
    }

    /// `DLExpansionHandler.OnRecipientExtracted`.
    fn on_extracted(&mut self, r: &Recipient) -> Control {
        if self.individuals.len() >= MAX_ATTENDEES {
            return Control::Terminate;
        }
        if !self.visited.insert(Self::key(r)) {
            return Control::Skip;
        }
        if let Recipient::List(l) = r {
            // Not a Microsoft 365 group, one more list within the limit, and not too many members.
            if !l.unified_group && self.expand_another() && l.members.len() <= MAX_ATTENDEES {
                return Control::Continue;
            }
            self.add(r, None);
            return Control::Skip;
        }
        self.add(r, None);
        Control::Continue
    }

    /// `DLExpansionHandler.ExpandAnotherDL`.
    fn expand_another(&mut self) -> bool {
        if self.expanded < DL_EXPANSION_LIMIT {
            self.expanded += 1;
            return true;
        }
        false
    }

    /// `ADRecipientExpansion.Expand` over a list that `on_extracted` let continue. `false` is `Terminate`.
    fn expand(&mut self, list: &DistributionList) -> bool {
        for m in &list.members {
            let r = self.resolve(m);
            match self.on_extracted(&r) {
                Control::Terminate => return false,
                Control::Skip => {}
                Control::Continue => {
                    if let Recipient::List(l) = &r
                        && !self.expand(l)
                    {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// `AttendeeExtractor.RevisitAttendee`: an attendee seen again (through a list first) keeps the later reply.
    fn revisit(&mut self, r: &Recipient, attendee: (ResponseStatus, Option<DateTime<Utc>>)) {
        if matches!(r, Recipient::List(_)) {
            return;
        }
        let key = Self::key(r);
        if let Some(u) = self.individuals.iter_mut().find(|u| u.key == key)
            && match &u.attendee {
                None => true,
                Some((_, old)) => matches!((old, attendee.1), (Some(a), Some(b)) if *a < b),
            }
        {
            u.attendee = Some(attendee);
        }
    }
}

/// `AttendeeExtractor.ExtractAttendees`: the individuals of the meeting's attendee list. Lists are expanded
/// (at most 10 lists, none with more than 1000 members, none that is a Microsoft 365 group), every recipient
/// is visited once, the organizer is left out and at most 1000 individuals are returned.
pub(crate) fn extract_attendees(host: &dyn Host, c: &CalendarItem, organizer: &str) -> Vec<Individual> {
    let mut x = Extractor { host, organizer, visited: HashSet::new(), individuals: vec![], unaccessible: vec![], expanded: 0 };
    for a in &c.attendees {
        if x.count() >= MAX_ATTENDEES {
            break;
        }
        // `CalendarValidator.IsValidParticipant`.
        if a.email.trim().is_empty() {
            continue;
        }
        let reply = c.attendee_details.iter().find(|d| d.email.eq_ignore_ascii_case(a.email.trim())).and_then(|d| d.reply_time);
        let attendee = (a.response, reply);
        let r = x.resolve(&a.email);
        match &r {
            Recipient::Other(addr) => {
                // `ExtractUnaccessibleAttendee`.
                if !x.unaccessible.iter().any(|u| u.eq_ignore_ascii_case(addr)) && !addr.eq_ignore_ascii_case(organizer.trim()) {
                    x.unaccessible.push(addr.clone());
                }
            }
            r if x.visited.contains(&Extractor::key(r)) => x.revisit(r, attendee),
            Recipient::List(l) if !l.unified_group => {
                if matches!(x.on_extracted(&r), Control::Continue) {
                    x.expand(l);
                }
            }
            _ => {
                x.visited.insert(Extractor::key(&r));
                x.add(&r, Some(attendee));
            }
        }
    }
    x.individuals
}

/// `RumFactory.ShouldSendRum` for what concerns the other mailbox: the policy repairs the flag and the other
/// mailbox has `AutomateProcessing` `AutoUpdate` (`CalendarLocalItem.GetCalendarConfig`).
fn may_send(host: &dyn Host, policy: &RepairPolicy, other: &MailboxInfo, flag: Flag) -> bool {
    policy.repairs(flag) && settings::load(host, other.id).automate_processing == CalendarProcessing::AutoUpdate
}

async fn calendar_of(store: &Store, account: i64) -> Result<Vec<Entry>> {
    Ok(calendar::entries(store, account).await?.1)
}

// ---------------------------------------------------------------------------------------------------------
// The organizer's copy against one attendee's.
// ---------------------------------------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn as_organizer(host: &dyn Host, policy: &RepairPolicy, me: &MailboxInfo, base: &Entry, other: &Counterpart, now: DateTime<Utc>, sent: &mut HashSet<(String, i64)>, findings: &mut Vec<Finding>) -> Result<bool> {
    let store = host.store();
    let c = &base.cal;
    let uid = goid::uid_of_item(c);
    let mut push = |flag: Flag, description: String, repaired: bool| {
        findings.push(Finding { uid: uid.clone(), subject: c.subject.clone(), counterpart: Some(other.mailbox.address.clone()), flag, owner: Role::Attendee, description, repaired });
    };
    // `MeetingComparer.SkipItem`: one update per attendee and meeting.
    if sent.contains(&(uid.clone(), other.mailbox.id)) {
        return Ok(false);
    }
    let theirs = calendar_of(store, other.mailbox.id).await?;
    let cals: Vec<CalendarItem> = theirs.iter().map(|e| e.cal.clone()).collect();
    let opposite = itip::find_existing(&cals, c).map(|i| &theirs[i]);

    // `MeetingExistenceCheck`.
    let Some(opposite) = opposite else {
        // `ProcessResult`: only reported (and so repaired) when the meeting is live, the organizer asked for
        // answers and the attendee had accepted or tentatively accepted.
        let fail_on_absence = other.recorded != ResponseStatus::Declined;
        let reported = !c.is_cancelled && c.response_requested != Some(false) && matches!(other.recorded, ResponseStatus::Accepted | ResponseStatus::Tentative);
        if !fail_on_absence || !reported {
            return Ok(false);
        }
        // `CalendarLocalItem.GetInconsistency`: what became of the attendee's copy.
        let traces = traces(store, other.mailbox.id, c).await?;
        if traces.iter().any(|t| matches!(t.place, Place::DeletedItems | Place::Dumpster)) {
            // `DeletedWithNoResponse`: the attendee deleted it; no inconsistency.
            return Ok(false);
        }
        if traces.is_empty() {
            // No deleted version: Exchange's check fails without an inconsistency, nothing to repair.
            debug!(uid = %uid, attendee = %other.mailbox.address, "CalendarRepairAssistant: meeting missing at the attendee, no deleted version known");
            return Ok(false);
        }
        let ok = may_send(host, policy, &other.mailbox, Flag::MissingItem) && c.meeting_request_sent;
        if ok {
            send_update(host, me, base, &other.mailbox, &[Flag::MissingItem], true, now).await?;
            sent.insert((uid.clone(), other.mailbox.id));
        }
        push(Flag::MissingItem, "Could not find the matching meeting in attendee's calendar.".into(), ok);
        return Ok(ok);
    };
    let att = &opposite.cal;

    // The general chain (`ConsistencyCheckFactory.CreateGeneralConsistencyCheckChain`, repair mode).
    if c.is_cancelled {
        // Only `MeetingCancellationCheck`: the attendee must not keep a live meeting.
        if !att.is_cancelled {
            let ok = may_send(host, policy, &other.mailbox, Flag::Cancellation) && c.meeting_request_sent;
            if ok {
                send_cancellation(host, me, base, &other.mailbox, now).await?;
                sent.insert((uid.clone(), other.mailbox.id));
            }
            push(Flag::Cancellation, "IsCancelled: expected True, actual False".into(), ok);
            return Ok(ok);
        }
        return Ok(false);
    }
    let mut found: Vec<(Flag, String)> = vec![];
    // `MeetingCancellationCheck`: organizer live, attendee cancelled.
    if att.is_cancelled {
        found.push((Flag::Cancellation, "IsCancelled: expected False, actual True".into()));
    }
    // `TimeZoneConsistentCheck`.
    if c.recurrence.is_some()
        && let Some(oz) = Zone::try_for_item(c)
    {
        let differs = match Zone::try_for_item(att) {
            None => true,
            Some(az) => !same_rules(&oz, &az, c.start.unwrap_or(now)),
        };
        if differs {
            found.push((Flag::RecurringTimeZone, "TimeZone differs from the organizer's".into()));
        }
    }
    // `MeetingPropertiesMatchCheck`.
    for f in properties_differ(c, att, now) {
        // `ClientIntentFlags.ModifiedLocation`: a location the attendee changed is theirs.
        if f.0 == Flag::Location && attendee_changed_location(store, other.mailbox.id, att).await? {
            debug!(uid = %uid, attendee = %other.mailbox.address, "CalendarRepairAssistant: the attendee changed the location, not repaired");
            continue;
        }
        found.push(f);
    }
    // `RecurrenceBlobsConsistentCheck` / `RecurrencesMatchCheck`.
    let mut modified: Vec<(DateTime<Utc>, String)> = vec![];
    if c.recurrence.is_some() || att.recurrence.is_some() {
        let r = recurrence_checks(c, att, now, policy.repair_modified_occurrence_time);
        found.extend(r.found);
        modified = r.modified;
    }
    // What never makes a RUM (`Inconsistency.CreateRumInfo` is a no-op for them) is only reported.
    let report_only = |f: Flag| matches!(f, Flag::RecurrenceAnomaly | Flag::RecurringException);
    for (flag, text) in found.iter().filter(|f| report_only(f.0)) {
        push(*flag, text.clone(), false);
    }
    found.retain(|f| !report_only(f.0));
    // One merged update for everything (`RepairSteps.AddStep` merges the update RUMs).
    let flags: Vec<Flag> = found.iter().map(|f| f.0).collect();
    let ok = c.meeting_request_sent && flags.iter().any(|f| may_send(host, policy, &other.mailbox, *f));
    if ok {
        let fix: Vec<Flag> = flags.iter().copied().filter(|f| policy.repairs(*f)).collect();
        send_update(host, me, base, &other.mailbox, &fix, false, now).await?;
        sent.insert((uid.clone(), other.mailbox.id));
    }
    for (flag, text) in found {
        push(flag, text, ok && policy.repairs(flag));
    }
    // `RepairSteps.AddOccurrenceRum`: the occurrence updates only count when no master RUM goes to the attendee.
    let mut occurrence_sent = false;
    for (original, text) in modified {
        let rum = !ok && c.meeting_request_sent && may_send(host, policy, &other.mailbox, Flag::ModifiedOccurrenceMatch);
        if rum {
            send_occurrence_update(host, me, base, &other.mailbox, original, now).await?;
            occurrence_sent = true;
        }
        push(Flag::ModifiedOccurrenceMatch, text, rum);
    }
    if occurrence_sent {
        sent.insert((uid.clone(), other.mailbox.id));
    }
    Ok(ok || occurrence_sent)
}

/// What the recurrence checks found.
#[derive(Debug, Default)]
pub(crate) struct RecurrenceFindings {
    /// Inconsistencies of the series (`RecurrenceBlobsConsistentCheck`, `RecurrencesMatchCheck`).
    pub(crate) found: Vec<(Flag, String)>,
    /// `ModifiedOccurrenceMatch`: the original start of the occurrence and the description.
    pub(crate) modified: Vec<(DateTime<Utc>, String)>,
}

/// `AnomaliesFlags` of a blob, by name.
pub(crate) fn anomaly_names(a: &mapi_recur::Anomalies) -> Vec<&'static str> {
    let mut out = vec![];
    for (on, name) in [
        (a.multiple_exceptions_with_same_date, "MultipleExceptionsWithSameDate"),
        (a.mismatched_original_date, "MismatchedOriginalDateFromExceptionList"),
        (a.extra_exception_not_in_pattern, "ExtraExceptionNotInPattern"),
        (a.zero_occurrences_is_no_end, "NumOccurIsZeroSoTreatAsNoEndRange"),
    ] {
        if on {
            out.push(name);
        }
    }
    out
}

/// `RecurrenceBlobsConsistentCheck.DetectInconsistencies`, then (when it passed) `RecurrencesMatchCheck`.
/// `RecurrenceBlobComparison` (blob equality) is recorded by Exchange but is never an inconsistency.
pub(crate) fn recurrence_checks(org: &CalendarItem, att: &CalendarItem, now: DateTime<Utc>, repair_modified: bool) -> RecurrenceFindings {
    let mut out = RecurrenceFindings::default();
    let anomalies = |b: &Blob, out: &mut RecurrenceFindings| {
        for n in anomaly_names(&b.anomalies) {
            out.found.push((Flag::RecurrenceAnomaly, n.to_owned()));
        }
    };
    let (zo, za) = (Zone::for_item(org), Zone::for_item(att));
    let org_blob = org.recurrence.is_some().then(|| Blob::from_item(org, &zo));
    let att_blob = att.recurrence.is_some().then(|| Blob::from_item(att, &za));
    // A blob that cannot be read fails the check; only the attendee's is an inconsistency (`FailCheck`, role).
    if let Some(Err(_)) = &org_blob {
        return out;
    }
    let att_blob = match att_blob {
        Some(Err(e)) => {
            out.found.push((Flag::RecurrenceBlob, format!("RecurrenceBlobsConsistentCheck: RecurrenceFormatException for Attendee ({e})")));
            return out;
        }
        Some(Ok(b)) => Some(b),
        None => None,
    };
    let Some(Ok(org_blob)) = org_blob else {
        // `A single meeting is recurring in the attendee's calendar.`
        if let Some(b) = &att_blob {
            out.found.push((Flag::RecurrenceBlob, "A single meeting is recurring in the attendee's calendar.".into()));
            anomalies(b, &mut out);
        }
        return out;
    };
    let mut passed = true;
    match &att_blob {
        Some(b) => anomalies(b, &mut out),
        None => {
            out.found.push((Flag::RecurrenceBlob, "Attendee's missing the recurrence in a recurring meeting.".into()));
            passed = false;
        }
    }
    anomalies(&org_blob, &mut out);
    // `DetectExceptionInconsistencies`: the differences between an exception's blob entry and its attachment cannot
    // arise from one model, so `BlobDifferences` is always `None` (`Flag::RecurringException` stays unused).
    if let Some(ab) = &att_blob {
        // `CompareModifiedOccurrenceTimes`: both lists are ordered by the original start.
        let (mut i, mut j) = (0, 0);
        while i < org_blob.exceptions.len() && j < ab.exceptions.len() {
            let (oe, ae) = (&org_blob.exceptions[i], &ab.exceptions[j]);
            if oe.original_start == ae.original_start {
                let differs = oe.start != ae.start || oe.end != ae.end;
                if differs && zo.local_to_utc(oe.start) > now && repair_modified {
                    out.modified.push((zo.local_to_utc(oe.original_start), "Attendee's modified instance start or end time does not match organizer's.".into()));
                }
                i += 1;
                j += 1;
            } else if oe.original_start < ae.original_start {
                i += 1;
            } else {
                j += 1;
            }
        }
    }
    passed &= out.found.is_empty() && out.modified.is_empty();
    // `RecurrencesMatchCheck` runs only when the check above passed.
    if passed && let Some(ab) = &att_blob {
        out.found.extend(recurrences_match(&org_blob, ab));
    }
    out
}

/// The `RecurrenceInfo` fields `RecurrencesMatchCheck` compares (`RecurrenceInfo.SetPatternSpecificProperties`).
#[derive(Debug, PartialEq)]
struct Info {
    group: &'static str,
    kind: &'static str,
    period: u32,
    day_mask: u8,
    day_of_month: u8,
    nth: i8,
    range: &'static str,
    start: chrono::NaiveDate,
    end: chrono::NaiveDate,
    occurrences: u32,
    first_day: i32,
}

fn info_of_blob(b: &Blob) -> Info {
    use mapi_recur::{Cal, Pattern, Range};
    let hijri = |c: &Cal| *c == Cal::Hijri;
    let mut i = Info { group: "", kind: "", period: 1, day_mask: 0, day_of_month: 0, nth: 0, range: "", start: b.start_date, end: b.end_date, occurrences: 0, first_day: 0 };
    match &b.pattern {
        Pattern::Daily { interval } => {
            (i.group, i.kind, i.period) = ("Daily", "Minute", interval.saturating_mul(24 * 60));
        }
        Pattern::Weekly { interval, days, first_day } => {
            (i.group, i.kind, i.period, i.day_mask, i.first_day) = ("Weekly", "Week", *interval, *days, *first_day as i32);
        }
        Pattern::Monthly { interval, day, cal } => {
            (i.group, i.kind, i.period, i.day_of_month) = ("Monthly", if hijri(cal) { "HjMonth" } else { "Month" }, *interval, *day);
        }
        Pattern::Yearly { day, cal, .. } => {
            (i.group, i.kind, i.period, i.day_of_month) = ("Yearly", if hijri(cal) { "HjMonth" } else { "Month" }, 12, *day);
        }
        Pattern::MonthlyNth { interval, days, order, cal } => {
            (i.group, i.kind, i.period, i.day_mask, i.nth) = ("Monthly", if hijri(cal) { "HjMonthNth" } else { "MonthNth" }, *interval, *days, *order);
        }
        Pattern::YearlyNth { days, order, cal, .. } => {
            (i.group, i.kind, i.period, i.day_mask, i.nth) = ("Yearly", if hijri(cal) { "HjMonthNth" } else { "MonthNth" }, 12, *days, *order);
        }
    }
    match b.range {
        Range::End { .. } => i.range = "End",
        Range::Numbered(n) => (i.range, i.occurrences) = ("AfterNOccur", n),
        Range::NoEnd => i.range = "NoEnd",
    }
    i
}

/// `RecurrencesMatchCheck.DetectInconsistencies`: every difference is a `RecurrenceBlob` property inconsistency.
pub(crate) fn recurrences_match(org: &Blob, att: &Blob) -> Vec<(Flag, String)> {
    let (o, a) = (info_of_blob(org), info_of_blob(att));
    let mut out = vec![];
    let mut fail = |name: &str, e: &dyn std::fmt::Debug, x: &dyn std::fmt::Debug| out.push((Flag::RecurrenceBlob, format!("{name}: expected {e:?}, actual {x:?}")));
    if o.group != a.group {
        fail("RecurrenceGroup", &o.group, &a.group);
    }
    if o.kind != a.kind {
        fail("RecurrenceTypeInBlob", &o.kind, &a.kind);
    }
    if o.period != a.period {
        fail("Period", &o.period, &a.period);
    }
    if o.day_mask != a.day_mask && matches!(o.kind, "Week" | "MonthNth") {
        fail("DayMask", &o.day_mask, &a.day_mask);
    }
    if o.day_of_month != a.day_of_month && o.kind == "Month" {
        fail("DayOfMonth", &o.day_of_month, &a.day_of_month);
    }
    if o.nth != a.nth && o.kind == "MonthNth" {
        fail("NthOccurrence", &o.nth, &a.nth);
    }
    if o.range != a.range {
        fail("RecurrenceRange", &o.range, &a.range);
    }
    if o.start != a.start {
        fail("StartDate", &o.start, &a.start);
    }
    if o.end != a.end && o.range == "End" {
        fail("EndDate", &o.end, &a.end);
    }
    if o.occurrences != a.occurrences && o.range == "AfterNOccur" {
        fail("NumberOfOccurrences", &o.occurrences, &a.occurrences);
    }
    if o.first_day != a.first_day {
        fail("FirstDayOfWeek", &o.first_day, &a.first_day);
    }
    out
}

/// `MeetingPropertiesMatchCheck.DetectInconsistencies` and its helpers. The organizer's item is `org`.
fn properties_differ(org: &CalendarItem, att: &CalendarItem, now: DateTime<Utc>) -> Vec<(Flag, String)> {
    let mut out = vec![];
    let tol = Duration::seconds(1);
    let close = |a: Option<DateTime<Utc>>, b: Option<DateTime<Utc>>| match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => (a - b).abs() <= tol,
        _ => false,
    };
    // Version information: equal sequence numbers, or equal critical change times, are consistent.
    let consistent = org.sequence == att.sequence || close(org.dtstamp, att.dtstamp) || close(org.attendee_critical_change, att.attendee_critical_change);
    if !consistent {
        out.push((Flag::VersionInfo, format!("SequenceNumber: expected {}, actual {}", org.sequence, att.sequence)));
        let recent = org.dtstamp.is_some_and(|t| (t - now).abs() <= Duration::minutes(TIME_TOLERANCE_MINUTES));
        if !recent {
            out.push((Flag::VersionInfo, "DelayedUpdates".into()));
        }
    }
    let (Some(os), Some(oe)) = (org.start, org.end.or(org.start)) else { return out };
    let (Some(as_), Some(ae)) = (att.start, att.end.or(att.start)) else { return out };
    // `CheckForMeetingOverlapInconsistency`.
    let overlap = if os == oe {
        ae < os || as_ > oe
    } else if as_ < os {
        ae <= os
    } else if as_ >= oe {
        ae > oe
    } else {
        false
    };
    if overlap {
        out.push((Flag::TimeOverlap, "MeetingOverlap".into()));
    }
    // `CheckTimeConsistency` for the start and the end.
    let mut zone_failed = false;
    for (name, a, b) in [("StartTime", os, as_), ("EndTime", oe, ae)] {
        if a == b {
            continue;
        }
        if (a - b).num_minutes().abs() > TIME_TOLERANCE_MINUTES {
            out.push((Flag::StartTime, format!("{name}: expected {a}, actual {b}")));
        } else if !zone_failed && let Some(oz) = Zone::try_for_item(org) {
            let differs = match Zone::try_for_item(att) {
                None => true,
                Some(az) => !same_rules(&oz, &az, os),
            };
            if differs {
                out.push((Flag::StartTimeZone, format!("{name}: expected {a}, actual {b}")));
                zone_failed = true;
            }
        }
    }
    // Location: the attendee's must contain the organizer's.
    if !org.location.is_empty() && !att.location.contains(&org.location) {
        out.push((Flag::Location, format!("Location: expected {}, actual {}", org.location, att.location)));
    }
    out
}

/// `TransitionalClientIntentQuery` for the location: the attendee changed it when it is not what the last meeting
/// request the attendee got said. The Calendar Version Store is replaced by those messages (Inbox and Deleted
/// Items). Without such a request the intent cannot be told and the attendee's location is left alone.
async fn attendee_changed_location(store: &Store, attendee: i64, att: &CalendarItem) -> Result<bool> {
    let mut last: Option<(u32, DateTime<Utc>, String)> = None;
    let want = GlobalObjectId::from_uid(&goid::uid_of_item(att));
    for role in [FolderRole::Inbox, FolderRole::DeletedItems] {
        let folder = store.folder_by_role(attendee, role).await?;
        for i in store.items(attendee, folder.id).await? {
            if !i.item_class.eq_ignore_ascii_case("IPM.Schedule.Meeting.Request") {
                continue;
            }
            let Some(info) = meeting::info_of(&i) else { continue };
            let same = GlobalObjectId::from_base64(&info.global_object_id).is_ok_and(|g| g.same_meeting(&want));
            if same && last.as_ref().is_none_or(|l| (info.appointment_sequence, i.received_at) > (l.0, l.1)) {
                last = Some((info.appointment_sequence, i.received_at, info.location));
            }
        }
    }
    Ok(match last {
        Some((_, _, location)) => att.location != location,
        None => true,
    })
}

/// The same effective zone rule (`REG_TIMEZONE_INFO`): the same UTC offsets over a year from `t`.
fn same_rules(a: &Zone, b: &Zone, t: DateTime<Utc>) -> bool {
    (0..=12).all(|m| {
        let at = t + Duration::days(30 * m);
        a.offset_at(at) == b.offset_at(at)
    })
}

// ---------------------------------------------------------------------------------------------------------
// An attendee's copy against the organizer's.
// ---------------------------------------------------------------------------------------------------------

async fn as_attendee(host: &dyn Host, policy: &RepairPolicy, me: &MailboxInfo, base: &Entry, other: &Counterpart, now: DateTime<Utc>, findings: &mut Vec<Finding>) -> Result<bool> {
    let store = host.store();
    let c = &base.cal;
    let uid = goid::uid_of_item(c);
    // A cancelled attendee copy has an empty chain in repair mode.
    if c.is_cancelled {
        return Ok(false);
    }
    let theirs = calendar_of(store, other.mailbox.id).await?;
    let cals: Vec<CalendarItem> = theirs.iter().map(|e| e.cal.clone()).collect();
    let found = itip::find_existing(&cals, c).map(|i| &theirs[i]);
    // `OppositeRoleOrganizerIsValid`: the organizer's own item, not a received copy.
    let valid = found.is_some_and(|e| !e.cal.is_received && e.cal.organizer.as_ref().is_some_and(|o| other.mailbox.owns(&o.email)));
    let mut push = |flag: Flag, description: String, repaired: bool| {
        findings.push(Finding { uid: uid.clone(), subject: c.subject.clone(), counterpart: Some(other.mailbox.address.clone()), flag, owner: Role::Organizer, description, repaired });
    };
    if !valid {
        if found.is_some() {
            // `MissingItemInconsistency.CreateRumInfo`: the organizer's side is not an organizer item: no inquiry.
            return Ok(false);
        }
        // `MeetingInquiryMessage.WouldTryToRepairIfMissing`.
        let action = inquiry_action(store, other.mailbox.id, c).await?;
        let Some(action) = action else {
            debug!(uid = %uid, organizer = %other.mailbox.address, "CalendarRepairAssistant: organizer's meeting missing, no deleted version known");
            return Ok(false);
        };
        let ok = may_send(host, policy, &other.mailbox, Flag::OrphanedMeeting);
        if ok {
            // The inquiry message and the organizer's processing of it (`MeetingInquiryMessage.Process`).
            process_inquiry(host, &other.mailbox, me, action, now).await?;
        }
        push(Flag::OrphanedMeeting, "Could not find the matching meeting in organizer's calendar.".into(), ok);
        return Ok(ok);
    }
    let org_item = &found.unwrap().cal;
    let mine = c.my_response.unwrap_or(ResponseStatus::Unknown);
    let reply_time = c.attendee_details.iter().find(|d| me.owns(&d.email)).and_then(|d| d.reply_time);
    // `AttendeeOnListCheck`.
    let mut recorded: Option<(ResponseStatus, Option<DateTime<Utc>>)> = None;
    if matches!(mine, ResponseStatus::Unknown | ResponseStatus::Organizer) {
        // `ResponseType.None` / `Organizer`: the failure has no reply time, so no RUM; the correct-response check
        // that depends on this one does not run.
        return Ok(false);
    } else if org_item.response_requested != Some(false) {
        match org_item.attendees.iter().find(|a| me.owns(&a.email)) {
            Some(a) => recorded = Some((a.response, org_item.attendee_details.iter().find(|d| me.owns(&d.email)).and_then(|d| d.reply_time))),
            None => {
                // The organizer's list has no such attendee (and no list that could hold them).
                if matches!(mine, ResponseStatus::Accepted | ResponseStatus::Tentative) {
                    return respond_again(host, policy, me, base, other, mine, reply_time, "The attendee is not on the organizer's list.", now, &mut push).await;
                }
            }
        }
    }
    // `CorrectResponseCheck` (depends on the attendee being on the list).
    if c.response_requested != Some(false)
        && let Some((response, Some(_))) = recorded
        && mine != ResponseStatus::NotResponded
        && response != mine
    {
        return respond_again(host, policy, me, base, other, mine, reply_time, &format!("The organizer recorded {response:?}, the attendee answered {mine:?}."), now, &mut push).await;
    }
    Ok(false)
}

/// `ResponseInconsistency.CreateRumInfo`: the attendee sends its answer again, when it ever answered.
#[allow(clippy::too_many_arguments)]
async fn respond_again(host: &dyn Host, policy: &RepairPolicy, me: &MailboxInfo, base: &Entry, other: &Counterpart, mine: ResponseStatus, reply_time: Option<DateTime<Utc>>, text: &str, now: DateTime<Utc>, push: &mut impl FnMut(Flag, String, bool)) -> Result<bool> {
    let answered = reply_time.is_some() && matches!(mine, ResponseStatus::Tentative | ResponseStatus::Accepted | ResponseStatus::Declined);
    let ok = answered && may_send(host, policy, &other.mailbox, Flag::Response);
    if ok {
        let r = itip::respond(&base.cal, &me.address, mine, None, &ExportOptions::new(now))?;
        if let Some(msg) = r.reply {
            let raw = meeting::compose(&msg, &me.display_name, now, host.hostname(), Some(String::new()), None)?;
            let raw = meeting::with_child_index(raw, base.item.conv_index.as_deref(), now);
            let raw = with_rum_sender(host, raw);
            host.send(me.id, raw, msg.to.clone()).await.map_err(Error::Send)?;
        }
    }
    push(Flag::Response, text.to_owned(), ok);
    Ok(ok)
}

// ---------------------------------------------------------------------------------------------------------
// What became of a copy (stands in for the Calendar Version Store).
// ---------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    DeletedItems,
    Dumpster,
    Elsewhere,
}

struct Trace {
    item: Item,
    cal: CalendarItem,
    place: Place,
}

/// The copies of a meeting a mailbox has outside its calendar folder.
async fn traces(store: &Store, account: i64, like: &CalendarItem) -> Result<Vec<Trace>> {
    let calendar_folder = store.folder_by_role(account, FolderRole::Calendar).await?;
    let deleted = store.folder_by_role(account, FolderRole::DeletedItems).await?;
    let is_copy = |i: &Item| i.blob.is_none() && calendar::is_calendar_class(&i.item_class) && !i.flags.contains(Flags::ASSOCIATED);
    let mut out = vec![];
    for f in store.folders(account).await? {
        if f.deleted || f.id == calendar_folder.id || f.hidden || f.special.is_some() {
            continue;
        }
        let place = if f.id == deleted.id { Place::DeletedItems } else { Place::Elsewhere };
        for item in store.items(account, f.id).await? {
            if !is_copy(&item) {
                continue;
            }
            let cal = CalendarItem::from_props(&item.props);
            if same_meeting(&cal, like) {
                out.push(Trace { item, cal, place });
            }
        }
    }
    // Soft-deleted from the calendar folder (Recoverable Items\Deletions).
    if let Ok(list) = store.dumpster_items(account, DumpsterFolder::Deletions).await {
        for d in list.into_iter().filter(|d| d.original_folder == Some(calendar_folder.id) && is_copy(&d.item)) {
            let cal = CalendarItem::from_props(&d.item.props);
            if same_meeting(&cal, like) {
                out.push(Trace { item: d.item, cal, place: Place::Dumpster });
            }
        }
    }
    Ok(out)
}

/// `MeetingInquiryAction`s that repair something.
#[derive(Debug, Clone)]
enum Inquiry {
    /// The organizer cancelled the meeting: the cancellation goes out again (from this deleted version).
    SendCancellation(Box<CalendarItem>),
    /// The organizer's item is brought back from where it went.
    ReviveMeeting(Box<Item>, Place),
}

/// `MeetingInquiryMessage.WouldTryToRepairIfMissing`: a deleted version of the organizer's item that was
/// cancelled gets a cancellation; one that was deleted without a cancellation is revived; with no deleted
/// version nothing is done (`DeletedVersionNotFound`).
async fn inquiry_action(store: &Store, organizer: i64, like: &CalendarItem) -> Result<Option<Inquiry>> {
    let mut found = traces(store, organizer, like).await?;
    // The deleted copy that is the organizer's.
    found.retain(|t| !t.cal.is_received);
    found.sort_by_key(|t| t.place == Place::Elsewhere);
    let Some(version) = found.into_iter().next() else { return Ok(None) };
    // `ClientIntentFlags.MeetingCanceled`: the copy is cancelled, or the organizer sent a cancellation.
    if version.cal.is_cancelled || cancellation_sent(store, organizer, like).await? {
        let mut v = version.cal;
        // The cancellation must be newer than the attendee's copy: itip::cancel adds one.
        v.sequence = v.sequence.max(like.sequence);
        return Ok(Some(Inquiry::SendCancellation(Box::new(v))));
    }
    // `GetReviveAction`: the organizer's mailbox is revived unless a cancellation pairs with the deleted version
    // (excluded above). Delegates are not modelled.
    Ok(Some(Inquiry::ReviveMeeting(Box::new(version.item), version.place)))
}

/// A cancellation of the meeting in Sent Items (`PairWithCancellation` looks for `IPM.Schedule.Meeting.Canceled`).
async fn cancellation_sent(store: &Store, organizer: i64, like: &CalendarItem) -> Result<bool> {
    let want = GlobalObjectId::from_uid(&goid::uid_of_item(like));
    let sent = store.folder_by_role(organizer, FolderRole::SentItems).await?;
    for i in store.items(organizer, sent.id).await? {
        if !i.item_class.eq_ignore_ascii_case("IPM.Schedule.Meeting.Canceled") {
            continue;
        }
        if let Some(info) = meeting::info_of(&i)
            && GlobalObjectId::from_base64(&info.global_object_id).is_ok_and(|g| g.same_meeting(&want))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The organizer's side of an inquiry from `attendee` (`MeetingInquiryMessage.TryRepairMissingItem`).
async fn process_inquiry(host: &dyn Host, organizer: &MailboxInfo, attendee: &MailboxInfo, action: Inquiry, now: DateTime<Utc>) -> Result<()> {
    let store = host.store();
    match action {
        Inquiry::SendCancellation(version) => {
            // `SendCancellationBasedOnFoundIntent`: a cancellation RUM to the asking attendee only.
            let mut msg = itip::cancel(&version, &ExportOptions::new(now))?;
            msg.to = vec![attendee.address.clone()];
            let (text, html) = rum_body("This meeting has been canceled by the organizer. To see the contents of the meeting, view the event on your calendar.", &[]);
            let raw = meeting::compose(&msg, &organizer.display_name, now, host.hostname(), Some(text), Some(html))?;
            let raw = with_rum_sender(host, raw);
            host.send(organizer.id, raw, msg.to.clone()).await.map_err(Error::Send)?;
        }
        Inquiry::ReviveMeeting(item, place) => {
            // `TryReviveMeeting`: the deleted version is saved into the calendar folder again.
            let folder = store.folder_by_role(organizer.id, FolderRole::Calendar).await?;
            match place {
                Place::Dumpster => {
                    store.recover_item(organizer.id, item.id, Some(folder.id)).await?;
                }
                _ => {
                    store.move_item(organizer.id, item.id, folder.id).await?;
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------
// The RUMs the organizer sends.
// ---------------------------------------------------------------------------------------------------------

/// `CalendarItemBase.SendUpdateRums`: the organizer's current meeting to one attendee as an informational
/// update (`MissingAttendeeItemRumInfo` when the attendee's copy was lost).
async fn send_update(host: &dyn Host, me: &MailboxInfo, base: &Entry, to: &MailboxInfo, flags: &[Flag], missing: bool, now: DateTime<Utc>) -> Result<()> {
    let mut msg = itip::request(&base.cal, true, &ExportOptions::new(now))?;
    msg.to = vec![to.address.clone()];
    msg.props.meeting_type = itip::meeting_type::INFO;
    let (description, details) = if missing {
        ("Exchange Server re-created a meeting that was missing from your calendar.", vec![])
    } else {
        ("Your meeting was found to be out of date and has been automatically updated.", flag_texts(flags))
    };
    let (text, html) = rum_body(description, &details);
    let raw = meeting::compose(&msg, &me.display_name, now, host.hostname(), Some(text), Some(html))?;
    let raw = meeting::with_item_index(host.store(), me.id, &msg, raw).await;
    let raw = with_rum_sender(host, raw);
    mark_rum(&raw);
    host.send(me.id, raw, msg.to.clone()).await.map_err(Error::Send)
}

/// `CalendarItemBase.SendUpdateRums` for one occurrence (`UpdateRumInfo.CreateOccurrenceInstance`): the occurrence
/// as an informational single-occurrence request.
async fn send_occurrence_update(host: &dyn Host, me: &MailboxInfo, base: &Entry, to: &MailboxInfo, original: DateTime<Utc>, now: DateTime<Utc>) -> Result<()> {
    let mut msg = itip::request_occurrence(&base.cal, original, &ExportOptions::new(now))?;
    msg.to = vec![to.address.clone()];
    msg.props.meeting_type = itip::meeting_type::INFO;
    let (text, html) = rum_body("Your meeting was found to be out of date and has been automatically updated.", &flag_texts(&[Flag::ModifiedOccurrenceMatch]));
    let raw = meeting::compose(&msg, &me.display_name, now, host.hostname(), Some(text), Some(html))?;
    let raw = meeting::with_item_index(host.store(), me.id, &msg, raw).await;
    let raw = with_rum_sender(host, raw);
    mark_rum(&raw);
    host.send(me.id, raw, msg.to.clone()).await.map_err(Error::Send)
}

/// The Microsoft Exchange recipient (`ADMicrosoftExchangeRecipient`: `MicrosoftExchange329e71ec88ae4615bbc36ab6ce41109e`,
/// display name `Microsoft Outlook`) in the default domain.
fn exchange_recipient(host: &dyn Host) -> String {
    let domain = host.default_domain().unwrap_or_else(|| host.hostname().to_owned());
    format!("Microsoft Outlook <MicrosoftExchange329e71ec88ae4615bbc36ab6ce41109e@{domain}>")
}

/// `RumDecorator.AdjustRumMessage`: `message.Sender = InternalGetRumSender(...)` (the Microsoft Exchange recipient)
/// while `From` stays the mailbox owner. Every RUM gets it.
fn with_rum_sender(host: &dyn Host, raw: Vec<u8>) -> Vec<u8> {
    let mut out = format!("Sender: {}\r\n", exchange_recipient(host)).into_bytes();
    out.extend_from_slice(&raw);
    out
}

/// `CalendarItemBase.SendCancellationRums`.
async fn send_cancellation(host: &dyn Host, me: &MailboxInfo, base: &Entry, to: &MailboxInfo, now: DateTime<Utc>) -> Result<()> {
    let mut msg = itip::cancel(&base.cal, &ExportOptions::new(now))?;
    msg.to = vec![to.address.clone()];
    let (text, html) = rum_body("This meeting has been canceled by the organizer. To see the contents of the meeting, view the event on your calendar.", &[]);
    let raw = meeting::compose(&msg, &me.display_name, now, host.hostname(), Some(text), Some(html))?;
    let raw = meeting::with_item_index(host.store(), me.id, &msg, raw).await;
    let raw = with_rum_sender(host, raw);
    host.send(me.id, raw, msg.to.clone()).await.map_err(Error::Send)
}

/// `RumDecorator.ProjectInconsistencyFlag`: the groups of changes a RUM lists, once each.
fn flag_texts(flags: &[Flag]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut add = |s: &str| {
        if !out.iter().any(|o| o == s) {
            out.push(s.to_owned());
        }
    };
    for f in flags {
        match f {
            Flag::TimeOverlap => {
                add("Start Time");
                add("End Time");
            }
            Flag::StartTime | Flag::StartTimeZone => add("Start Time"),
            Flag::RecurringTimeZone | Flag::RecurrenceBlob | Flag::RecurrenceAnomaly | Flag::RecurringException | Flag::ModifiedOccurrenceMatch => add("Meeting Recurrence"),
            Flag::Location => add("Location"),
            Flag::Cancellation => add("The meeting was canceled."),
            Flag::MissingItem => add("The meeting was missing."),
            Flag::DuplicatedItem => add("Duplicate events were removed."),
            _ => {}
        }
    }
    out
}

/// `RumDecorator.DecorateRumBody`: the HTML body of a RUM and its plain text.
fn rum_body(description: &str, details: &[String]) -> (String, String) {
    let mut html = format!("<html><body><p><font color='#000000' size='2' face='Tahoma'>{description}</font></p>");
    let mut text = format!("{description}\r\n");
    if !details.is_empty() {
        html.push_str("<table border='0' cellpadding='2'><tr><td width='29'>&nbsp;</td><td><b><font color='#808080' size='2' face='Tahoma'>Updated meeting details:</font></b></td></tr>");
        text.push_str("\r\nUpdated meeting details:\r\n");
        for d in details {
            html.push_str(&format!("<tr><td width='29'>&nbsp;</td><td><font color='#000000' size='2' face='Tahoma'>{d}</font></td></tr>"));
            text.push_str(&format!("{d}\r\n"));
        }
        html.push_str("</table><br />");
    }
    html.push_str("<hr/><font color='#808080' size='1' face='Arial'>Sent by Microsoft Exchange Server</font></body></html>");
    text.push_str("\r\nSent by Microsoft Exchange Server\r\n");
    (text, html)
}
