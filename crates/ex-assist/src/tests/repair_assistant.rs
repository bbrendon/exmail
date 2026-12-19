//! The Calendar Repair Assistant over a bare store (`crate::repair`): organizer and attendees are mailboxes of
//! the test host, which delivers the RUMs through the Calendar Attendant as the server does.

use super::*;
use crate::repair::{self, Flag, RepairMode, RepairPolicy};
use chrono::Datelike;

/// Alice organizes `Plan` (in 3 days) with Bob; Bob accepts. Returns the organizer's stored item.
async fn accepted_meeting(h: &TestHost) -> (MailboxInfo, MailboxInfo, Item) {
    let (alice, bob) = (id(h, "alice@contoso.test"), id(h, "bob@contoso.test"));
    let (stored, _) = organize(h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    let req = inbox(h, &bob).await.remove(0);
    respond::respond(h, bob.id, bob.id, &req, &Answer::new(ResponseStatus::Accepted), Disposition::SendAndSaveCopy).await.unwrap();
    let stored = h.store.item(alice.id, stored.id).await.unwrap();
    assert_eq!(CalendarItem::from_props(&stored.props).attendees[0].response, ResponseStatus::Accepted);
    (alice, bob, stored)
}

async fn organizer_item(h: &TestHost, alice: &MailboxInfo) -> crate::calendar::Entry {
    calendar_of(h, alice).await.remove(0)
}

/// The organizer's item with its time moved by `by`, stored without any message.
async fn shift_organizer(h: &TestHost, alice: &MailboxInfo, by: Duration) -> CalendarItem {
    let e = organizer_item(h, alice).await;
    let mut moved = e.cal.clone();
    moved.start = moved.start.map(|s| s + by);
    moved.end = moved.end.map(|s| s + by);
    crate::calendar::save(&h.store, alice.id, &e.item, &moved).await.unwrap();
    moved
}

#[test]
fn defaults_are_those_of_the_server_policy() {
    let p = RepairPolicy::default();
    assert!(p.enabled && p.mode == RepairMode::RepairAndValidate && p.missing_item_fix);
    assert_eq!((p.days_back, p.days_forward), (0, 7));
    assert_eq!(p.work_cycle.as_secs(), 86_400);
}

#[tokio::test]
async fn a_consistent_meeting_needs_no_repair() {
    let h = host().await;
    let (alice, bob, _) = accepted_meeting(&h).await;
    let before = inbox(&h, &bob).await.len();
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    assert_eq!((r.inspected, r.repaired), (1, 0));
    assert!(r.findings.is_empty(), "{:?}", r.findings);
    assert_eq!(inbox(&h, &bob).await.len(), before);
}

#[tokio::test]
async fn organizer_time_change_is_repaired_at_the_attendee_and_the_answer_stays() {
    let h = host().await;
    let (alice, bob, _) = accepted_meeting(&h).await;
    // The organizer's item moved by three hours without the update reaching Bob.
    let moved = shift_organizer(&h, &alice, Duration::hours(3)).await;
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    assert_eq!((r.inspected, r.repaired), (1, 1));
    assert!(r.findings.iter().any(|f| f.flag == Flag::StartTime && f.repaired && f.counterpart.as_deref() == Some("bob@contoso.test")), "{:?}", r.findings);
    let b = calendar_of(&h, &bob).await;
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].cal.start, moved.start);
    assert_eq!(b[0].cal.end, moved.end);
    // An informational update: Bob's answer is kept.
    assert_eq!(b[0].cal.my_response, Some(ResponseStatus::Accepted));
    assert_eq!(b[0].cal.busy, ex_pim::BusyStatus::Busy);
    // The RUM is a meeting request with the repair text and no copy in Sent Items.
    let rum = inbox(&h, &bob).await.into_iter().find(|i| i.item_class == "IPM.Schedule.Meeting.Request").unwrap();
    let raw = String::from_utf8_lossy(&h.store.item_content(&rum).await.unwrap()).to_string();
    assert!(raw.contains("Your meeting was found to be out of date and has been automatically updated."), "{raw}");
    assert!(raw.contains("Start Time"));
    assert!(!raw.to_ascii_lowercase().contains("x-ms-exchange-calendar-repair"), "no header of ours in the delivered message");
    assert!(crate::meeting::info_of(&rum).unwrap().repair_update, "RepairUpdateMessage is kept on the message item");
    let sent = h.store.items(alice.id, h.store.folder_by_role(alice.id, FolderRole::SentItems).await.unwrap().id).await.unwrap();
    assert_eq!(sent.len(), 0, "CopyRumsToSentItems is not set");
    // A second pass finds nothing.
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    assert_eq!(r.repaired, 0);
    assert!(r.findings.is_empty(), "{:?}", r.findings);
}

#[tokio::test]
async fn a_time_difference_within_two_hours_is_no_start_time_inconsistency() {
    let h = host().await;
    let (alice, bob, _) = accepted_meeting(&h).await;
    let moved = shift_organizer(&h, &alice, Duration::minutes(30)).await;
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    assert!(r.findings.iter().all(|f| f.flag != Flag::StartTime), "{:?}", r.findings);
    assert_ne!(calendar_of(&h, &bob).await[0].cal.start, moved.start);
}

#[tokio::test]
async fn validate_only_reports_and_sends_nothing() {
    let h = host().await;
    let (alice, bob, _) = accepted_meeting(&h).await;
    shift_organizer(&h, &alice, Duration::hours(3)).await;
    let before = inbox(&h, &bob).await.len();
    let policy = RepairPolicy { mode: RepairMode::ValidateOnly, ..Default::default() };
    let r = repair::run_mailbox(&h, &policy, alice.id).await.unwrap();
    assert!(r.findings.iter().any(|f| f.flag == Flag::StartTime && !f.repaired));
    assert_eq!(r.repaired, 0);
    assert_eq!(inbox(&h, &bob).await.len(), before);
}

#[tokio::test]
async fn disabled_policy_does_nothing_and_attendees_without_auto_update_get_no_rum() {
    let mut h = host().await;
    let (alice, bob, _) = accepted_meeting(&h).await;
    shift_organizer(&h, &alice, Duration::hours(3)).await;
    let off = RepairPolicy { enabled: false, ..Default::default() };
    assert!(repair::run_cycle(&h, &off).await.is_empty());
    h.policies.insert(bob.id, BookingPolicy { automate_processing: Processing::None, ..BookingPolicy::for_resource() });
    let before = inbox(&h, &bob).await.len();
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    assert_eq!(r.repaired, 0);
    assert!(r.findings.iter().any(|f| f.flag == Flag::StartTime && !f.repaired));
    assert_eq!(inbox(&h, &bob).await.len(), before);
}

#[tokio::test]
async fn lost_attendee_item_that_was_moved_out_is_recreated() {
    let h = host().await;
    let (alice, bob, _) = accepted_meeting(&h).await;
    // The calendar item went somewhere else (not a deletion by the attendee).
    let drafts = h.store.folder_by_role(bob.id, FolderRole::Drafts).await.unwrap();
    let mine = calendar_of(&h, &bob).await.remove(0);
    h.store.move_item(bob.id, mine.item.id, drafts.id).await.unwrap();
    assert!(calendar_of(&h, &bob).await.is_empty());
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    assert!(r.findings.iter().any(|f| f.flag == Flag::MissingItem && f.repaired), "{:?}", r.findings);
    let b = calendar_of(&h, &bob).await;
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].cal.subject, "Plan");
    // `CalendarRepairMissingItemFixDisabled` turns this repair off.
    h.store.move_item(bob.id, b[0].item.id, drafts.id).await.unwrap();
    let off = RepairPolicy { missing_item_fix: false, ..Default::default() };
    let r = repair::run_mailbox(&h, &off, alice.id).await.unwrap();
    assert!(r.findings.iter().all(|f| !f.repaired), "{:?}", r.findings);
    assert!(calendar_of(&h, &bob).await.is_empty());
}

#[tokio::test]
async fn an_item_the_attendee_deleted_or_that_left_no_trace_is_not_recreated() {
    let h = host().await;
    let (alice, bob, _) = accepted_meeting(&h).await;
    // Deleted by the attendee: `DeletedWithNoResponse`, no inconsistency.
    let mine = calendar_of(&h, &bob).await.remove(0);
    crate::calendar::to_deleted(&h.store, bob.id, &mine.item).await.unwrap();
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    assert!(r.findings.is_empty(), "{:?}", r.findings);
    assert!(calendar_of(&h, &bob).await.is_empty());
    // Dana is on the list as accepted but never had the meeting: no deleted version, no repair.
    let dana = id(&h, "dana@contoso.test");
    let e = organizer_item(&h, &alice).await;
    let mut c = e.cal.clone();
    c.attendees.push(Attendee { name: String::new(), email: dana.address.clone(), kind: AttendeeKind::Required, response: ResponseStatus::Accepted });
    crate::calendar::save(&h.store, alice.id, &e.item, &c).await.unwrap();
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    assert_eq!(r.repaired, 0, "{:?}", r.findings);
    assert!(inbox(&h, &dana).await.is_empty());
}

#[tokio::test]
async fn orphan_of_a_cancelled_meeting_gets_the_cancellation_again() {
    let h = host().await;
    let (alice, bob, _) = accepted_meeting(&h).await;
    // Alice cancelled the meeting (the item sits cancelled in Deleted Items) but Bob never got the cancellation.
    let e = organizer_item(&h, &alice).await;
    let mut cancelled = e.cal.clone();
    cancelled.is_cancelled = true;
    let saved = crate::calendar::save(&h.store, alice.id, &e.item, &cancelled).await.unwrap();
    crate::calendar::to_deleted(&h.store, alice.id, &saved).await.unwrap();
    assert!(!calendar_of(&h, &bob).await[0].cal.is_cancelled);
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), bob.id).await.unwrap();
    assert!(r.findings.iter().any(|f| f.flag == Flag::OrphanedMeeting && f.repaired), "{:?}", r.findings);
    assert!(calendar_of(&h, &bob).await[0].cal.is_cancelled);
    assert!(calendar_of(&h, &alice).await.is_empty(), "the cancelled meeting stays deleted");
}

#[tokio::test]
async fn orphan_deleted_without_a_cancellation_is_revived_and_unknown_orphans_are_left() {
    let h = host().await;
    let (alice, bob, _) = accepted_meeting(&h).await;
    let e = organizer_item(&h, &alice).await;
    crate::calendar::to_deleted(&h.store, alice.id, &e.item).await.unwrap();
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), bob.id).await.unwrap();
    assert!(r.findings.iter().any(|f| f.flag == Flag::OrphanedMeeting && f.repaired), "{:?}", r.findings);
    assert_eq!(calendar_of(&h, &alice).await.len(), 1, "MeetingInquiryAction.ReviveMeeting");
    // An attendee copy whose organizer never had the meeting: `DeletedVersionNotFound`.
    let dana = id(&h, "dana@contoso.test");
    let mut ghost = calendar_of(&h, &bob).await.remove(0).cal;
    ghost.uid = "ghost@contoso.test".into();
    ghost.global_object_id = None;
    ghost.subject = "Ghost".into();
    let (folder, _) = crate::calendar::entries(&h.store, dana.id).await.unwrap();
    crate::calendar::create(&h.store, dana.id, folder.id, &ghost).await.unwrap();
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), dana.id).await.unwrap();
    assert!(r.findings.iter().all(|f| !f.repaired), "{:?}", r.findings);
}

#[tokio::test]
async fn attendee_sends_its_answer_again_when_the_organizer_recorded_another() {
    let h = host().await;
    let (alice, bob, _) = accepted_meeting(&h).await;
    let e = organizer_item(&h, &alice).await;
    let mut c = e.cal.clone();
    c.attendees[0].response = ResponseStatus::Tentative;
    crate::calendar::save(&h.store, alice.id, &e.item, &c).await.unwrap();
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), bob.id).await.unwrap();
    assert!(r.findings.iter().any(|f| f.flag == Flag::Response && f.repaired), "{:?}", r.findings);
    assert_eq!(organizer_item(&h, &alice).await.cal.attendees[0].response, ResponseStatus::Accepted);
}

#[tokio::test]
async fn duplicates_of_a_meeting_go_to_deleted_items() {
    let h = host().await;
    let (_, bob, _) = accepted_meeting(&h).await;
    let mine = calendar_of(&h, &bob).await.remove(0);
    let (folder, _) = crate::calendar::entries(&h.store, bob.id).await.unwrap();
    crate::calendar::create(&h.store, bob.id, folder.id, &mine.cal).await.unwrap();
    assert_eq!(calendar_of(&h, &bob).await.len(), 2);
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), bob.id).await.unwrap();
    assert!(r.findings.iter().any(|f| f.flag == Flag::DuplicatedItem && f.repaired));
    assert_eq!(calendar_of(&h, &bob).await.len(), 1);
    assert_eq!(deleted(&h, &bob).await.iter().filter(|i| crate::calendar::is_calendar_class(&i.item_class)).count(), 1);
}

#[tokio::test]
async fn only_user_mailboxes_and_meetings_in_the_window_are_validated() {
    let h = host().await;
    let room = id(&h, "room1@contoso.test");
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), room.id).await.unwrap();
    assert_eq!(r.inspected, 0);
    // A meeting beyond the 7 day window is not looked at.
    let alice = id(&h, "alice@contoso.test");
    organize(&h, &alice, meeting_item("Later", 20, &[("bob@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    assert_eq!(r.inspected, 0);
}

/// Alice organizes `Plan` at `Room A` with Bob, who accepts.
async fn located_meeting(h: &TestHost) -> (MailboxInfo, MailboxInfo) {
    let (alice, bob) = (id(h, "alice@contoso.test"), id(h, "bob@contoso.test"));
    let mut item = meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]);
    item.location = "Room A".into();
    organize(h, &alice, item, Send::OnlyToAll).await;
    let req = inbox(h, &bob).await.remove(0);
    respond::respond(h, bob.id, bob.id, &req, &Answer::new(ResponseStatus::Accepted), Disposition::SendAndSaveCopy).await.unwrap();
    (alice, bob)
}

#[tokio::test]
async fn location_the_organizer_changed_is_repaired_but_the_attendees_own_edit_is_kept() {
    let h = host().await;
    let (alice, bob) = located_meeting(&h).await;
    let e = organizer_item(&h, &alice).await;
    let mut c = e.cal.clone();
    c.location = "Room B".into();
    crate::calendar::save(&h.store, alice.id, &e.item, &c).await.unwrap();
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    assert!(r.findings.iter().any(|f| f.flag == Flag::Location && f.repaired), "{:?}", r.findings);
    assert_eq!(calendar_of(&h, &bob).await[0].cal.location, "Room B");
    // Bob moved it himself: `ModifiedLocation` intent, so it stays.
    let mine = calendar_of(&h, &bob).await.remove(0);
    let mut edited = mine.cal.clone();
    edited.location = "Bob's office".into();
    crate::calendar::save(&h.store, bob.id, &mine.item, &edited).await.unwrap();
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    assert!(r.findings.iter().all(|f| f.flag != Flag::Location), "{:?}", r.findings);
    assert_eq!(calendar_of(&h, &bob).await[0].cal.location, "Bob's office");
}

// ---- AttendeeExtractor ---------------------------------------------------------------------------------

fn list(key: &str, members: &[&str]) -> crate::DistributionList {
    crate::DistributionList { key: key.into(), members: members.iter().map(|m| (*m).to_owned()).collect(), unified_group: false }
}

fn with_attendees(emails: &[&str]) -> CalendarItem {
    meeting_item("Plan", 3, &emails.iter().map(|e| (*e, AttendeeKind::Required)).collect::<Vec<_>>())
}

fn addresses(u: &[repair::Individual]) -> Vec<String> {
    u.iter().map(|u| u.mailbox.as_ref().map_or_else(|| "-".to_owned(), |m| m.address.clone())).collect()
}

#[tokio::test]
async fn lists_are_expanded_once_nested_and_without_the_organizer() {
    let mut h = host().await;
    h.lists.insert("team@contoso.test".into(), list("team", &["alice@contoso.test", "bob@contoso.test", "list:inner"]));
    h.lists.insert("list:inner".into(), list("inner", &["dana@contoso.test", "bob@contoso.test", "list:team"]));
    h.lists.insert("list:team".into(), h.lists["team@contoso.test"].clone());
    // The list twice and Bob again as an individual after the list: everybody once.
    let c = with_attendees(&["team@contoso.test", "TEAM@contoso.test", "bob@contoso.test"]);
    let u = repair::extract_attendees(&h, &c, "alice@contoso.test");
    assert_eq!(addresses(&u), ["bob@contoso.test", "dana@contoso.test"]);
}

#[tokio::test]
async fn an_attendee_seen_again_keeps_the_later_reply_time() {
    let mut h = host().await;
    h.lists.insert("team@contoso.test".into(), list("team", &["bob@contoso.test"]));
    let mut c = with_attendees(&["team@contoso.test", "bob@contoso.test"]);
    c.attendees[1].response = ResponseStatus::Accepted;
    let u = repair::extract_attendees(&h, &c, "alice@contoso.test");
    assert_eq!(u.len(), 1);
    // `RevisitAttendee`: found through the list first (no attendee), the individual entry is taken over.
    assert_eq!(u[0].attendee.map(|a| a.0), Some(ResponseStatus::Accepted));
}

#[tokio::test]
async fn at_most_ten_lists_are_expanded_and_big_lists_and_365_groups_are_not() {
    let mut h = host().await;
    let mut emails = vec![];
    for i in 0..12 {
        h.lists.insert(format!("l{i}@contoso.test"), list(&format!("l{i}"), &[&format!("u{i}@other.test")]));
        emails.push(format!("l{i}@contoso.test"));
    }
    let refs: Vec<&str> = emails.iter().map(String::as_str).collect();
    let u = repair::extract_attendees(&h, &with_attendees(&refs), "alice@contoso.test");
    // Ten lists give their member, the last two stay a single recipient each.
    assert_eq!(u.len(), 12);
    // A list with more than 1000 members is not expanded (and counts for the limit).
    let many: Vec<String> = (0..1001).map(|i| format!("m{i}@other.test")).collect();
    h.lists.insert("big@contoso.test".into(), list("big", &many.iter().map(String::as_str).collect::<Vec<_>>()));
    let u = repair::extract_attendees(&h, &with_attendees(&["big@contoso.test", "bob@contoso.test"]), "alice@contoso.test");
    assert_eq!(addresses(&u), ["-", "bob@contoso.test"]);
    // A Microsoft 365 group is never expanded.
    let mut g = list("group", &["dana@contoso.test"]);
    g.unified_group = true;
    h.lists.insert("group@contoso.test".into(), g);
    let u = repair::extract_attendees(&h, &with_attendees(&["group@contoso.test"]), "alice@contoso.test");
    assert_eq!(addresses(&u), ["-"]);
    // A nested list counts, too: the root list is one of the ten.
    h.lists.insert("outer@contoso.test".into(), list("outer", &["list:l0", "list:l1"]));
    h.lists.insert("list:l0".into(), list("l0", &["bob@contoso.test"]));
    h.lists.insert("list:l1".into(), list("l1", &["dana@contoso.test"]));
    let u = repair::extract_attendees(&h, &with_attendees(&["outer@contoso.test"]), "alice@contoso.test");
    assert_eq!(addresses(&u), ["bob@contoso.test", "dana@contoso.test"]);
}

#[tokio::test]
async fn a_member_of_a_list_attendee_is_repaired() {
    let mut h = host().await;
    let (alice, bob, _) = accepted_meeting(&h).await;
    h.lists.insert("team@contoso.test".into(), list("team", &["bob@contoso.test"]));
    let e = organizer_item(&h, &alice).await;
    let mut c = e.cal.clone();
    c.attendees[0].email = "team@contoso.test".into();
    c.start = c.start.map(|s| s + Duration::hours(3));
    c.end = c.end.map(|s| s + Duration::hours(3));
    crate::calendar::save(&h.store, alice.id, &e.item, &c).await.unwrap();
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    assert!(r.findings.iter().any(|f| f.flag == Flag::StartTime && f.repaired && f.counterpart.as_deref() == Some("bob@contoso.test")), "{:?}", r.findings);
    assert_eq!(calendar_of(&h, &bob).await[0].cal.start, c.start);
}

// ---- the sender of a RUM ----------------------------------------------------------------------------

#[tokio::test]
async fn a_rum_is_sent_by_the_microsoft_exchange_recipient_on_behalf_of_the_mailbox() {
    let h = host().await;
    let (alice, bob, _) = accepted_meeting(&h).await;
    shift_organizer(&h, &alice, Duration::hours(3)).await;
    repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    let rum = inbox(&h, &bob).await.into_iter().find(|i| i.item_class == "IPM.Schedule.Meeting.Request" && meeting::info_of(i).is_some_and(|m| m.repair_update)).unwrap();
    let raw = String::from_utf8_lossy(&h.store.item_content(&rum).await.unwrap()).to_string();
    assert!(raw.contains("Sender: Microsoft Outlook <MicrosoftExchange329e71ec88ae4615bbc36ab6ce41109e@mail.test>\r\n"), "{raw}");
    assert!(raw.contains("From: \"Alice\" <alice@contoso.test>") || raw.contains("From: Alice <alice@contoso.test>"), "{raw}");
}

// ---- recurrence ----------------------------------------------------------------------------------------

fn weekly(interval: u32) -> ex_pim::Recurrence {
    ex_pim::Recurrence { pattern: ex_pim::RecurrencePattern::Weekly { days: vec![ex_pim::Weekday::Monday] }, interval, range: ex_pim::RecurrenceRange::NoEnd, first_day_of_week: None }
}

/// Alice organizes a weekly series (starting in 2 days, so the window holds an occurrence) with Bob, who accepts.
async fn series() -> (TestHost, MailboxInfo, MailboxInfo) {
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    let mut item = meeting_item("Weekly", 2, &[("bob@contoso.test", AttendeeKind::Required)]);
    let mut rec = weekly(1);
    rec.pattern = ex_pim::RecurrencePattern::Weekly { days: vec![ex_pim::ALL_DAYS[item.start.unwrap().weekday().num_days_from_sunday() as usize]] };
    item.recurrence = Some(rec);
    organize(&h, &alice, item, Send::OnlyToAll).await;
    let req = inbox(&h, &bob).await.remove(0);
    respond::respond(&h, bob.id, bob.id, &req, &Answer::new(ResponseStatus::Accepted), Disposition::SendAndSaveCopy).await.unwrap();
    (h, alice, bob)
}

async fn edit(h: &TestHost, who: &MailboxInfo, f: impl FnOnce(&mut CalendarItem)) {
    let e = calendar_of(h, who).await.remove(0);
    let mut c = e.cal.clone();
    f(&mut c);
    crate::calendar::save(&h.store, who.id, &e.item, &c).await.unwrap();
}

#[tokio::test]
async fn a_recurrence_that_only_differs_in_the_model_is_consistent() {
    let (h, alice, bob) = series().await;
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    assert!(r.findings.is_empty(), "{:?}", r.findings);
    // `RecurrenceBlobComparison` is never an inconsistency: an unset first day of the week is Sunday in the blob.
    edit(&h, &bob, |c| c.recurrence.as_mut().unwrap().first_day_of_week = Some(ex_pim::Weekday::Sunday)).await;
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    assert!(r.findings.is_empty(), "{:?}", r.findings);
}

#[tokio::test]
async fn differing_recurrence_fields_are_compared_when_the_blobs_are_consistent() {
    let (h, alice, bob) = series().await;
    edit(&h, &bob, |c| c.recurrence.as_mut().unwrap().interval = 2).await;
    let before = inbox(&h, &bob).await.len();
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    let f = r.findings.iter().find(|f| f.flag == Flag::RecurrenceBlob).unwrap_or_else(|| panic!("{:?}", r.findings));
    assert!(f.repaired && f.description.starts_with("Period"), "{f:?}");
    assert_eq!(inbox(&h, &bob).await.len(), before + 1);
    assert_eq!(calendar_of(&h, &bob).await[0].cal.recurrence.as_ref().unwrap().interval, 1);
}

#[tokio::test]
async fn an_attendee_without_the_recurrence_gets_it_back() {
    let (h, alice, bob) = series().await;
    edit(&h, &bob, |c| c.recurrence = None).await;
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    assert!(r.findings.iter().any(|f| f.flag == Flag::RecurrenceBlob && f.repaired && f.description == "Attendee's missing the recurrence in a recurring meeting."), "{:?}", r.findings);
    assert!(calendar_of(&h, &bob).await[0].cal.recurrence.is_some());
}

#[test]
fn recurrence_fields_are_compared_by_the_type_of_the_pattern() {
    let zone = Zone::utc();
    let item = |rec: ex_pim::Recurrence| {
        let start = Utc.with_ymd_and_hms(2027, 1, 4, 10, 0, 0).unwrap();
        CalendarItem { start: Some(start), end: Some(start + Duration::hours(1)), recurrence: Some(rec), ..Default::default() }
    };
    let blob = |c: &CalendarItem| ex_cal::mapi_recur::Blob::from_item(c, &zone).unwrap();
    // A daily pattern has no day mask to compare; the period is.
    let daily = |n| ex_pim::Recurrence { pattern: ex_pim::RecurrencePattern::Daily, interval: n, range: ex_pim::RecurrenceRange::NoEnd, first_day_of_week: None };
    assert!(repair::recurrences_match(&blob(&item(daily(1))), &blob(&item(daily(1)))).is_empty());
    let d = repair::recurrences_match(&blob(&item(daily(1))), &blob(&item(daily(2))));
    assert_eq!(d.len(), 1);
    assert!(d[0].1.starts_with("Period"));
    // The end date counts only for a series that ends on a date, the number of occurrences only for a counted one.
    let counted = |n| ex_pim::Recurrence { range: ex_pim::RecurrenceRange::Count { occurrences: n }, ..daily(1) };
    let d = repair::recurrences_match(&blob(&item(counted(3))), &blob(&item(counted(4))));
    assert!(d.iter().any(|f| f.1.starts_with("NumberOfOccurrences")), "{d:?}");
    assert!(d.iter().all(|f| !f.1.starts_with("EndDate")), "{d:?}");
    let d = repair::recurrences_match(&blob(&item(counted(3))), &blob(&item(daily(1))));
    assert!(d.iter().any(|f| f.1.starts_with("RecurrenceRange")), "{d:?}");
    // The anomalies of a blob are named as Exchange's `AnomaliesFlags`.
    let a = ex_cal::mapi_recur::Anomalies { extra_exception_not_in_pattern: true, zero_occurrences_is_no_end: true, ..Default::default() };
    assert_eq!(repair::anomaly_names(&a), ["ExtraExceptionNotInPattern", "NumOccurIsZeroSoTreatAsNoEndRange"]);
}

/// An exception that moves the second occurrence's start; returns its original start.
fn moved_exception(c: &CalendarItem, by: Duration) -> ex_pim::CalendarException {
    let original = c.start.unwrap() + Duration::days(7);
    ex_pim::CalendarException { original_start: Some(original), start: Some(original + by), end: Some(original + by + Duration::hours(1)), ..Default::default() }
}

async fn series_with_exceptions() -> (TestHost, MailboxInfo, MailboxInfo) {
    let (h, alice, bob) = series().await;
    edit(&h, &alice, |c| c.exceptions = vec![moved_exception(c, Duration::hours(1))]).await;
    edit(&h, &bob, |c| c.exceptions = vec![moved_exception(c, Duration::hours(2))]).await;
    (h, alice, bob)
}

#[tokio::test]
async fn modified_occurrence_times_are_repaired_only_when_the_policy_asks_for_it() {
    // `RepairAttendeeInconsistentModifiedOccurrenceTime.Enabled` is false by default.
    let (h, alice, bob) = series_with_exceptions().await;
    let before = inbox(&h, &bob).await.len();
    let r = repair::run_mailbox(&h, &RepairPolicy::default(), alice.id).await.unwrap();
    assert!(r.findings.is_empty(), "{:?}", r.findings);
    assert_eq!(inbox(&h, &bob).await.len(), before);
    let on = RepairPolicy { repair_modified_occurrence_time: true, ..Default::default() };
    let r = repair::run_mailbox(&h, &on, alice.id).await.unwrap();
    let f = r.findings.iter().find(|f| f.flag == Flag::ModifiedOccurrenceMatch).unwrap_or_else(|| panic!("{:?}", r.findings));
    assert!(f.repaired, "{f:?}");
    // One single-occurrence request (a RECURRENCE-ID event), no update of the series.
    let rums: Vec<Item> = inbox(&h, &bob).await.into_iter().skip(before).collect();
    assert_eq!(rums.len(), 1);
    let raw = String::from_utf8_lossy(&h.store.item_content(&rums[0]).await.unwrap()).to_string();
    assert!(raw.contains("RECURRENCE-ID"), "{raw}");
    assert!(!raw.contains("RRULE"), "{raw}");
    assert!(meeting::info_of(&rums[0]).unwrap().repair_update);
    let theirs = calendar_of(&h, &bob).await.remove(0).cal;
    assert_eq!(theirs.exceptions[0].start, calendar_of(&h, &alice).await[0].cal.exceptions[0].start);
    // A master update to the same attendee replaces the occurrence updates (`RepairSteps.AddOccurrenceRum`).
    let (h, alice, bob) = series_with_exceptions().await;
    edit(&h, &alice, |c| c.location = "Room Z".into()).await;
    let before = inbox(&h, &bob).await.len();
    let r = repair::run_mailbox(&h, &on, alice.id).await.unwrap();
    assert!(r.findings.iter().any(|f| f.flag == Flag::Location && f.repaired), "{:?}", r.findings);
    assert!(r.findings.iter().any(|f| f.flag == Flag::ModifiedOccurrenceMatch && !f.repaired), "{:?}", r.findings);
    assert_eq!(inbox(&h, &bob).await.len(), before + 1);
}
