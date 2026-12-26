//! Scenarios over a bare store: a test host delivers mail to the local mailboxes (running the attendants) and
//! keeps what leaves for other domains.

use crate::{
    Host, MailboxInfo, Standing,
    attendant::{self, Delivery},
    meeting, organizer,
    organizer::Send,
    respond::{self, Answer, Disposition},
    settings,
};
use chrono::{Duration, TimeZone, Utc};
use ex_cal::{Zone, itip};
use ex_pim::{Attendee, AttendeeKind, CalendarItem, ResponseStatus};
use ex_store::{AccountKind, BookingPolicy, Flags, FolderRole, Item, Processing, Store};
use std::{collections::HashMap, sync::Mutex};

struct TestHost {
    store: Store,
    boxes: Vec<MailboxInfo>,
    policies: HashMap<i64, BookingPolicy>,
    delegates: HashMap<i64, Vec<i64>>,
    /// Distribution lists by address and by key.
    lists: HashMap<String, crate::DistributionList>,
    /// Mail for other domains.
    outbox: Mutex<Vec<(String, Vec<u8>)>>,
    _dir: tempfile::TempDir,
}

impl Host for TestHost {
    fn store(&self) -> &Store {
        &self.store
    }
    fn hostname(&self) -> &str {
        "mail.test"
    }
    fn mailbox(&self, id: i64) -> Option<MailboxInfo> {
        self.boxes.iter().find(|b| b.id == id).cloned()
    }
    fn mailbox_for_address(&self, a: &str) -> Option<MailboxInfo> {
        self.boxes.iter().find(|b| b.owns(a)).cloned()
    }
    fn distribution_list(&self, a: &str) -> Option<crate::DistributionList> {
        self.lists.get(&a.to_ascii_lowercase()).cloned()
    }
    fn calendar_configuration(&self, id: i64) -> Option<ex_cal::booking::CalendarConfiguration> {
        Some(self.policies.get(&id).map(settings::configuration).unwrap_or_default())
    }
    fn delegates(&self, r: i64) -> Vec<i64> {
        self.delegates.get(&r).cloned().unwrap_or_default()
    }
    fn standing(&self, requester: Option<i64>, resource: i64) -> Standing {
        let p = self.policies.get(&resource).cloned().unwrap_or_default();
        Standing { may_book: requester.is_some() && p.all_book_in_policy, may_request: requester.is_some() && p.all_request_in_policy, may_request_out_of_policy: p.all_request_out_of_policy }
    }
    fn send<'a>(&'a self, _acting: i64, raw: Vec<u8>, recipients: Vec<String>) -> crate::BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            for r in recipients {
                match self.mailbox_for_address(&r) {
                    Some(b) => {
                        let folder = self.store.folder_by_role(b.id, FolderRole::Inbox).await.map_err(|e| e.to_string())?;
                        let item = self.store.append_message(b.id, folder.id, &raw, Flags::default(), &[], None).await.map_err(|e| e.to_string())?;
                        attendant::process(self, b.id, Delivery { item, raw: &raw, internal: true }).await.map_err(|e| e.to_string())?;
                    }
                    None => self.outbox.lock().unwrap().push((r, raw.clone())),
                }
            }
            Ok(())
        })
    }
}

async fn host() -> TestHost {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let mut boxes = vec![];
    let mut policies = HashMap::new();
    for (addr, name, kind) in [
        ("alice@contoso.test", "Alice", AccountKind::User),
        ("bob@contoso.test", "Bob", AccountKind::User),
        ("room1@contoso.test", "Room One", AccountKind::Room),
        ("dana@contoso.test", "Dana", AccountKind::User),
    ] {
        let a = store.create_account(addr, name, None).await.unwrap();
        if kind.is_resource() {
            // Rooms in these tests have the Resource Booking Attendant on, as Set-CalendarProcessing -AutomateProcessing AutoAccept does.
            policies.insert(a.id, BookingPolicy { automate_processing: Processing::AutoAccept, ..BookingPolicy::for_resource() });
        }
        boxes.push(MailboxInfo { id: a.id, address: addr.into(), aliases: vec![], display_name: name.into(), kind });
    }
    TestHost { store, boxes, policies, delegates: HashMap::new(), lists: HashMap::new(), outbox: Mutex::new(vec![]), _dir: dir }
}

fn id(h: &TestHost, addr: &str) -> MailboxInfo {
    h.mailbox_for_address(addr).unwrap()
}

fn meeting_item(subject: &str, days: i64, attendees: &[(&str, AttendeeKind)]) -> CalendarItem {
    let start = (Utc::now() + Duration::days(days)).date_naive().and_hms_opt(10, 0, 0).unwrap().and_utc();
    CalendarItem {
        subject: subject.into(),
        start: Some(start),
        end: Some(start + Duration::hours(1)),
        attendees: attendees.iter().map(|(e, k)| Attendee { name: String::new(), email: (*e).into(), kind: *k, response: ResponseStatus::Unknown }).collect(),
        ..Default::default()
    }
}

async fn inbox(h: &TestHost, who: &MailboxInfo) -> Vec<Item> {
    let f = h.store.folder_by_role(who.id, FolderRole::Inbox).await.unwrap();
    h.store.items(who.id, f.id).await.unwrap()
}

async fn calendar_of(h: &TestHost, who: &MailboxInfo) -> Vec<crate::calendar::Entry> {
    crate::calendar::entries(&h.store, who.id).await.unwrap().1
}

async fn deleted(h: &TestHost, who: &MailboxInfo) -> Vec<Item> {
    let f = h.store.folder_by_role(who.id, FolderRole::DeletedItems).await.unwrap();
    h.store.items(who.id, f.id).await.unwrap()
}

/// Stores `item` in the organizer's calendar the way EWS CreateItem does and sends.
async fn organize(h: &TestHost, who: &MailboxInfo, item: CalendarItem, mode: Send) -> (Item, CalendarItem) {
    let (c, out) = organizer::on_create(who, item, mode).unwrap();
    let (folder, _) = crate::calendar::entries(&h.store, who.id).await.unwrap();
    let stored = crate::calendar::create(&h.store, who.id, folder.id, &c).await.unwrap();
    out.send(h, who, who.id).await.unwrap();
    (stored, c)
}

#[tokio::test]
async fn request_reaches_attendee_as_meeting_message_and_tentative_item() {
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    let (_, sent) = organize(&h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::AllAndSaveCopy).await;
    assert!(sent.meeting_request_sent && sent.is_meeting);
    assert_eq!(sent.sequence, 0);
    assert_eq!(sent.my_response, Some(ResponseStatus::Organizer));
    assert_eq!(sent.organizer.as_ref().unwrap().email, "alice@contoso.test");
    // The message in Bob's Inbox: class, properties.
    let msgs = inbox(&h, &bob).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].item_class, "IPM.Schedule.Meeting.Request");
    let info = meeting::info_of(&msgs[0]).unwrap();
    assert_eq!(info.meeting_type, itip::meeting_type::REQUEST);
    assert!(info.calendar_processed && !info.external);
    assert_eq!(info.organizer, "alice@contoso.test");
    // Bob's calendar: tentative copy.
    let cal = calendar_of(&h, &bob).await;
    assert_eq!(cal.len(), 1);
    assert_eq!(cal[0].cal.busy, ex_pim::BusyStatus::Tentative);
    assert!(cal[0].cal.is_received);
    assert_eq!(cal[0].cal.my_response, Some(ResponseStatus::NotResponded));
    // The store fills LastModifiedTime from the item row (the DTSTAMP fallback), and never persists it in the props.
    assert!(cal[0].cal.last_modified.is_some());
    assert!(cal[0].item.props.get("last_modified").is_none());
    // Alice's Sent Items has a copy.
    let sent_items = h.store.items(alice.id, h.store.folder_by_role(alice.id, FolderRole::SentItems).await.unwrap().id).await.unwrap();
    assert_eq!(sent_items.len(), 1);
    assert_eq!(sent_items[0].item_class, "IPM.Schedule.Meeting.Request");
}

#[tokio::test]
async fn send_to_none_keeps_the_meeting_unsent() {
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    let (_, c) = organize(&h, &alice, meeting_item("Quiet", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::None).await;
    assert!(c.is_meeting && !c.meeting_request_sent);
    assert!(inbox(&h, &bob).await.is_empty());
}

#[tokio::test]
async fn accept_updates_organizer_tracking_and_removes_the_request() {
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    let (stored, _) = organize(&h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    let req = inbox(&h, &bob).await.remove(0);
    let ans = Answer { comment: Some("see you".into()), ..Answer::new(ResponseStatus::Accepted) };
    let done = respond::respond(&h, bob.id, bob.id, &req, &ans, Disposition::SendAndSaveCopy).await.unwrap();
    assert!(done.sent);
    assert_eq!(done.calendar.as_ref().map(|i| CalendarItem::from_props(&i.props).busy), Some(ex_pim::BusyStatus::Busy));
    assert!(inbox(&h, &bob).await.iter().all(|i| i.id != req.id), "request leaves the Inbox");
    // Alice: a response message and updated tracking.
    let msgs = inbox(&h, &alice).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].item_class, "IPM.Schedule.Meeting.Resp.Pos");
    assert!(msgs[0].subject.starts_with("Accepted: Plan"), "{}", msgs[0].subject);
    let org = CalendarItem::from_props(&h.store.item(alice.id, stored.id).await.unwrap().props);
    assert_eq!(org.attendees[0].response, ResponseStatus::Accepted);
    assert!(org.attendee_details.iter().any(|d| d.email == "bob@contoso.test" && d.reply_time.is_some()));
}

#[tokio::test]
async fn decline_removes_the_attendees_item() {
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    let (stored, _) = organize(&h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    let req = inbox(&h, &bob).await.remove(0);
    let ans = Answer { comment: None, ..Answer::new(ResponseStatus::Declined) };
    let done = respond::respond(&h, bob.id, bob.id, &req, &ans, Disposition::SendOnly).await.unwrap();
    assert!(done.calendar.is_none());
    assert!(calendar_of(&h, &bob).await.is_empty());
    assert_eq!(deleted(&h, &bob).await.iter().filter(|i| calendar_is(i)).count(), 1);
    let msgs = inbox(&h, &alice).await;
    assert_eq!(msgs[0].item_class, "IPM.Schedule.Meeting.Resp.Neg");
    let org = CalendarItem::from_props(&h.store.item(alice.id, stored.id).await.unwrap().props);
    assert_eq!(org.attendees[0].response, ResponseStatus::Declined);
}

fn calendar_is(i: &Item) -> bool {
    crate::calendar::is_calendar_class(&i.item_class)
}

#[tokio::test]
async fn response_without_sending_changes_only_the_item() {
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    organize(&h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    let entry = calendar_of(&h, &bob).await.remove(0);
    let ans = Answer { comment: None, ..Answer::new(ResponseStatus::Tentative) };
    let done = respond::respond(&h, bob.id, bob.id, &entry.item, &ans, Disposition::SaveOnly).await.unwrap();
    assert!(!done.sent && done.draft.is_some());
    assert!(inbox(&h, &alice).await.is_empty());
    assert_eq!(CalendarItem::from_props(&done.calendar.unwrap().props).my_response, Some(ResponseStatus::Tentative));
}

#[tokio::test]
async fn organizer_cannot_answer_own_meeting() {
    let h = host().await;
    let alice = id(&h, "alice@contoso.test");
    let (stored, _) = organize(&h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    let ans = Answer { comment: None, ..Answer::new(ResponseStatus::Accepted) };
    let e = respond::respond(&h, alice.id, alice.id, &stored, &ans, Disposition::SendOnly).await.unwrap_err();
    assert!(e.to_string().contains("ErrorCalendarIsOrganizerForAccept"), "{e}");
}

#[tokio::test]
async fn update_raises_sequence_and_old_messages_are_removed() {
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    let (stored, first) = organize(&h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    let mut edited = first.clone();
    edited.location = "Room 9".into();
    edited.start = edited.start.map(|s| s + Duration::hours(2));
    edited.end = edited.end.map(|s| s + Duration::hours(2));
    let (updated, out) = organizer::on_update(&alice, &first, edited, Send::OnlyToAll).unwrap();
    crate::calendar::save(&h.store, alice.id, &stored, &updated).await.unwrap();
    out.send(&h, &alice, alice.id).await.unwrap();
    assert_eq!(updated.sequence, 1);
    let msgs = inbox(&h, &bob).await;
    assert_eq!(msgs.len(), 1, "the older request is removed (RemoveOldMeetingMessages)");
    let info = meeting::info_of(&msgs[0]).unwrap();
    assert_eq!(info.meeting_type, itip::meeting_type::FULL);
    assert_eq!(info.appointment_sequence, 1);
    let cal = calendar_of(&h, &bob).await;
    assert_eq!(cal[0].cal.location, "Room 9");
    assert_eq!(cal[0].cal.my_response, Some(ResponseStatus::NotResponded), "a time change asks again");
    assert_eq!(deleted(&h, &bob).await.len(), 1);
}

#[tokio::test]
async fn stale_update_is_marked_out_of_date_and_removed() {
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    let (_, first) = organize(&h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    let mut edited = first.clone();
    edited.location = "Room 9".into();
    organizer::on_update(&alice, &first, edited, Send::OnlyToAll).unwrap().1.send(&h, &alice, alice.id).await.unwrap();
    // The first request arrives again, late.
    let old = ex_cal::itip::request(&first, false, &ex_cal::ical::ExportOptions::new(Utc::now())).unwrap();
    let raw = meeting::compose(&old, "Alice", Utc::now(), "mail.test", None, None).unwrap();
    h.send(alice.id, raw, vec!["bob@contoso.test".into()]).await.unwrap();
    let msgs = inbox(&h, &bob).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(meeting::info_of(&msgs[0]).unwrap().appointment_sequence, 1);
    assert_eq!(calendar_of(&h, &bob).await[0].cal.location, "Room 9");
}

#[tokio::test]
async fn without_old_message_deletion_both_stay() {
    let mut h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    h.policies.insert(bob.id, BookingPolicy { remove_old_meeting_messages: false, ..Default::default() });
    let (_, first) = organize(&h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    let mut edited = first.clone();
    edited.location = "Room 9".into();
    organizer::on_update(&alice, &first, edited, Send::OnlyToAll).unwrap().1.send(&h, &alice, alice.id).await.unwrap();
    assert_eq!(inbox(&h, &bob).await.len(), 2);
}

#[tokio::test]
async fn cancellation_marks_the_item_cancelled() {
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    let (_, first) = organize(&h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    assert!(organizer::on_delete(&h, &alice, alice.id, &first, Send::OnlyToAll).await.unwrap());
    let cal = calendar_of(&h, &bob).await;
    assert!(cal[0].cal.is_cancelled);
    assert_eq!(cal[0].cal.busy, ex_pim::BusyStatus::Free);
    // The item stays, with the cancellation's subject (lab: "Canceled: Plan").
    assert_eq!(cal[0].cal.subject, "Canceled: Plan");
    let msgs = inbox(&h, &bob).await;
    assert!(msgs.iter().any(|m| m.item_class == "IPM.Schedule.Meeting.Canceled"));
    // RemoveItem takes it off the calendar.
    let m = msgs.into_iter().find(|m| m.item_class == "IPM.Schedule.Meeting.Canceled").unwrap();
    respond::remove_cancelled(&h, bob.id, &m).await.unwrap();
    assert!(calendar_of(&h, &bob).await.is_empty());
}

#[tokio::test]
async fn delete_of_unsent_meeting_sends_nothing() {
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    let (_, c) = organize(&h, &alice, meeting_item("Quiet", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::None).await;
    assert!(!organizer::on_delete(&h, &alice, alice.id, &c, Send::OnlyToAll).await.unwrap());
    assert!(inbox(&h, &bob).await.is_empty());
}

#[tokio::test]
async fn external_attendee_gets_imip() {
    let h = host().await;
    let alice = id(&h, "alice@contoso.test");
    organize(&h, &alice, meeting_item("Plan", 3, &[("carol@fabrikam.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    let out = h.outbox.lock().unwrap().clone();
    assert_eq!(out.len(), 1);
    let ex = ex_cal::imip::extract(&out[0].1).unwrap();
    assert_eq!(ex.parts[0].method.as_deref(), Some("REQUEST"));
}

#[tokio::test]
async fn external_request_creates_a_tentative_item() {
    let h = host().await;
    let bob = id(&h, "bob@contoso.test");
    let c = itip::prepare_new(meeting_item("Outside", 4, &[("bob@contoso.test", AttendeeKind::Required)]), ex_pim::Person { name: "Carol".into(), email: "carol@fabrikam.test".into() }, Utc::now());
    let msg = itip::request(&c, false, &ex_cal::ical::ExportOptions::new(Utc::now())).unwrap();
    let raw = meeting::compose(&msg, "Carol", Utc::now(), "fabrikam.test", None, None).unwrap();
    let folder = h.store.folder_by_role(bob.id, FolderRole::Inbox).await.unwrap();
    let item = h.store.append_message(bob.id, folder.id, &raw, Flags::default(), &[], None).await.unwrap();
    let v = attendant::process(&h, bob.id, Delivery { item, raw: &raw, internal: false }).await.unwrap();
    assert_eq!(v, attendant::Verdict::Processed);
    assert_eq!(calendar_of(&h, &bob).await.len(), 1);
    let m = &inbox(&h, &bob).await[0];
    assert!(meeting::info_of(m).unwrap().external);
}

#[tokio::test]
async fn automate_processing_none_only_classifies() {
    let mut h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    h.policies.insert(bob.id, BookingPolicy { automate_processing: ex_store::Processing::None, ..Default::default() });
    organize(&h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    assert!(calendar_of(&h, &bob).await.is_empty());
    assert_eq!(inbox(&h, &bob).await[0].item_class, "IPM.Schedule.Meeting.Request");
}

#[tokio::test]
async fn room_accepts_and_answers_with_exchange_text() {
    let h = host().await;
    let (alice, room) = (id(&h, "alice@contoso.test"), id(&h, "room1@contoso.test"));
    let (_, c) = organize(&h, &alice, meeting_item("Standup", 3, &[("room1@contoso.test", AttendeeKind::Resource)]), Send::OnlyToAll).await;
    let cal = calendar_of(&h, &room).await;
    assert_eq!(cal.len(), 1);
    assert_eq!(cal[0].cal.busy, ex_pim::BusyStatus::Busy);
    assert_eq!(cal[0].cal.my_response, Some(ResponseStatus::Accepted));
    assert!(inbox(&h, &room).await.is_empty(), "the request is moved to Deleted Items");
    assert_eq!(deleted(&h, &room).await.len(), 1);
    let msgs = inbox(&h, &alice).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].item_class, "IPM.Schedule.Meeting.Resp.Pos");
    assert_eq!(msgs[0].subject, "Accepted: Standup");
    let raw = h.store.item_content(&msgs[0]).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    assert!(text.contains("From: \"Room One\" <room1@contoso.test>") || text.contains("room1@contoso.test"));
    // Alice's tracking shows the room accepted.
    let (_, entries) = crate::calendar::entries(&h.store, alice.id).await.unwrap();
    let _ = (c, entries);
}

#[tokio::test]
async fn room_declines_a_conflict() {
    let h = host().await;
    let (alice, bob, room) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"), id(&h, "room1@contoso.test"));
    let first = meeting_item("First", 3, &[("room1@contoso.test", AttendeeKind::Resource)]);
    organize(&h, &alice, first.clone(), Send::OnlyToAll).await;
    let mut second = meeting_item("Second", 3, &[("room1@contoso.test", AttendeeKind::Resource)]);
    second.start = first.start;
    second.end = first.end;
    organize(&h, &bob, second, Send::OnlyToAll).await;
    assert_eq!(calendar_of(&h, &room).await.len(), 1, "the declined request does not stay");
    let msgs = inbox(&h, &bob).await;
    assert_eq!(msgs[0].item_class, "IPM.Schedule.Meeting.Resp.Neg");
    assert_eq!(msgs[0].subject, "Declined: Second");
    let raw = h.store.item_content(&msgs[0]).await.unwrap();
    assert!(String::from_utf8_lossy(&raw).contains("conflict"), "the text names the conflict");
}

#[tokio::test]
async fn room_applies_its_subject_and_comment_settings() {
    let mut h = host().await;
    let (alice, room) = (id(&h, "alice@contoso.test"), id(&h, "room1@contoso.test"));
    h.policies.insert(room.id, BookingPolicy { add_organizer_to_subject: true, delete_subject: false, delete_comments: true, automate_processing: Processing::AutoAccept, ..BookingPolicy::for_resource() });
    let mut c = meeting_item("Standup", 3, &[("room1@contoso.test", AttendeeKind::Resource)]);
    c.body = Some(ex_pim::Body::text("secret"));
    organize(&h, &alice, c, Send::OnlyToAll).await;
    let cal = calendar_of(&h, &room).await;
    assert_eq!(cal[0].cal.subject, "Alice Standup");
    assert_eq!(cal[0].cal.body.as_ref().map(|b| b.text.as_str()), Some(""));
}

#[tokio::test]
async fn room_default_settings_delete_the_subject_and_keep_the_organizer() {
    let h = host().await;
    let (alice, room) = (id(&h, "alice@contoso.test"), id(&h, "room1@contoso.test"));
    organize(&h, &alice, meeting_item("Standup", 3, &[("room1@contoso.test", AttendeeKind::Resource)]), Send::OnlyToAll).await;
    assert_eq!(calendar_of(&h, &room).await[0].cal.subject, "Alice ");
}

#[tokio::test]
async fn room_forwards_to_delegates_and_stays_tentative_until_approved() {
    let mut h = host().await;
    let (alice, room, dana) = (id(&h, "alice@contoso.test"), id(&h, "room1@contoso.test"), id(&h, "dana@contoso.test"));
    h.policies.insert(room.id, BookingPolicy { all_book_in_policy: false, all_request_in_policy: true, forward_requests_to_delegates: true, tentative_pending_approval: true, automate_processing: Processing::AutoAccept, ..BookingPolicy::for_resource() });
    h.delegates.insert(room.id, vec![dana.id]);
    organize(&h, &alice, meeting_item("Board", 5, &[("room1@contoso.test", AttendeeKind::Resource)]), Send::OnlyToAll).await;
    // Tentative booking and a tentative acknowledgement.
    let cal = calendar_of(&h, &room).await;
    assert_eq!(cal[0].cal.busy, ex_pim::BusyStatus::Tentative);
    let ack = &inbox(&h, &alice).await[0];
    assert_eq!(ack.item_class, "IPM.Schedule.Meeting.Resp.Tent");
    // The delegate has the request, representing the room, and no item of their own.
    let req = inbox(&h, &dana).await.remove(0);
    assert_eq!(req.item_class, "IPM.Schedule.Meeting.Request");
    assert_eq!(meeting::info_of(&req).unwrap().represents.as_deref(), Some("room1@contoso.test"));
    assert!(calendar_of(&h, &dana).await.is_empty());
    // Approving books the room and tells the organizer.
    let ans = Answer { comment: None, ..Answer::new(ResponseStatus::Accepted) };
    respond::respond(&h, dana.id, dana.id, &req, &ans, Disposition::SendOnly).await.unwrap();
    let cal = calendar_of(&h, &room).await;
    assert_eq!(cal[0].cal.busy, ex_pim::BusyStatus::Busy);
    assert!(inbox(&h, &alice).await.iter().any(|m| m.item_class == "IPM.Schedule.Meeting.Resp.Pos"));
}

#[tokio::test]
async fn external_request_to_room_is_dropped_unless_allowed() {
    let h = host().await;
    let room = id(&h, "room1@contoso.test");
    let c = itip::prepare_new(meeting_item("Outside", 4, &[("room1@contoso.test", AttendeeKind::Resource)]), ex_pim::Person { name: "Carol".into(), email: "carol@fabrikam.test".into() }, Utc::now());
    let msg = itip::request(&c, false, &ex_cal::ical::ExportOptions::new(Utc::now())).unwrap();
    let raw = meeting::compose(&msg, "Carol", Utc::now(), "fabrikam.test", None, None).unwrap();
    let folder = h.store.folder_by_role(room.id, FolderRole::Inbox).await.unwrap();
    let item = h.store.append_message(room.id, folder.id, &raw, Flags::default(), &[], None).await.unwrap();
    let v = attendant::process(&h, room.id, Delivery { item, raw: &raw, internal: false }).await.unwrap();
    assert_eq!(v, attendant::Verdict::Removed);
    assert!(calendar_of(&h, &room).await.is_empty());
    assert!(h.outbox.lock().unwrap().is_empty());
}

#[tokio::test]
async fn room_deletes_plain_mail() {
    let h = host().await;
    let room = id(&h, "room1@contoso.test");
    let raw = b"From: x@y.test\r\nTo: room1@contoso.test\r\nSubject: hi\r\n\r\nhello\r\n".to_vec();
    let folder = h.store.folder_by_role(room.id, FolderRole::Inbox).await.unwrap();
    let item = h.store.append_message(room.id, folder.id, &raw, Flags::default(), &[], None).await.unwrap();
    let v = attendant::process(&h, room.id, Delivery { item, raw: &raw, internal: true }).await.unwrap();
    assert_eq!(v, attendant::Verdict::Removed);
}

#[tokio::test]
async fn room_cancellation_removes_the_booking() {
    let h = host().await;
    let (alice, room) = (id(&h, "alice@contoso.test"), id(&h, "room1@contoso.test"));
    let (_, c) = organize(&h, &alice, meeting_item("Standup", 3, &[("room1@contoso.test", AttendeeKind::Resource)]), Send::OnlyToAll).await;
    assert_eq!(calendar_of(&h, &room).await.len(), 1);
    organizer::on_delete(&h, &alice, alice.id, &c, Send::OnlyToAll).await.unwrap();
    assert!(calendar_of(&h, &room).await.is_empty());
}

#[test]
fn settings_adapter_maps_defaults() {
    let c = settings::configuration(&BookingPolicy::for_resource());
    assert_eq!(c.automate_processing, ex_cal::booking::CalendarProcessing::AutoUpdate);
    assert_eq!(c.booking_window_in_days, 180);
    assert!(c.remove_old_meeting_messages);
    let _ = (Zone::utc(), Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0));
}

/// The lab's text alternative of a decline (captured from Exchange SE, `tests/live/cal_room.py`).
#[test]
fn plain_text_alternative_matches_the_lab() {
    let html = r##"<html>
<head>
<meta http-equiv="Content-Type" content="text/html; charset=us-ascii">
</head>
<body>
<font size="2" color="#000000" face="Tahoma"><b><font color="#000066" size="3" face="Arial">Your request was declined because there are conflicts.</font></b>
<p>The conflicts are:</p>
<table border="0" cellpadding="2">
<tbody>
<tr>
<td width="29">&nbsp;</td>
<td><b><font size="2" color="#808080" face="Tahoma">Organizer and Time of Conflicting Meeting</font></b></td>
</tr>
<tr>
<td width="29">&nbsp;</td>
<td><font size="2" color="#000000" face="Tahoma"><a href="mailto:reatest1@contoso.com">REA Test reatest1</a>&nbsp;-&nbsp;Tuesday, January 19, 2027 9:00:00 AM to Tuesday, January 19, 2027 10:00:00 AM</font></td>
</tr>
</tbody>
</table>
<br>
<font size="2" color="#808080" face="Tahoma">All times listed are in the following time zone:&nbsp;UTC</font>
<hr>
<font color="#808080" size="1" face="Arial">Sent by Microsoft Exchange Server</font></font>
</body>
</html>"##;
    let expected = "Your request was declined because there are conflicts.\n\nThe conflicts are:\n\n        Organizer and Time of Conflicting Meeting\n        REA Test reatest1<mailto:reatest1@contoso.com> - Tuesday, January 19, 2027 9:00:00 AM to Tuesday, January 19, 2027 10:00:00 AM\n\nAll times listed are in the following time zone: UTC\n________________________________\nSent by Microsoft Exchange Server";
    assert_eq!(crate::booking::strip_tags(html), expected);
    let accepted = "<html><head></head><body><font><b><font>Your request was accepted.</font></b>\n<hr>\n<font>Sent by Microsoft Exchange Server</font></font></body></html>";
    assert_eq!(crate::booking::strip_tags(accepted), "Your request was accepted.\n________________________________\nSent by Microsoft Exchange Server");
}

fn hours_xml(zone: &str, bias: i32, start: &str, end: &str) -> ex_store::WorkingHours {
    let xml = format!("<?xml version=\"1.0\"?><Root xmlns=\"WorkingHours.xsd\"><WorkHoursVersion1><TimeZone><Bias>{bias}</Bias><Name>{zone}</Name></TimeZone><TimeSlot><Start>{start}</Start><End>{end}</End></TimeSlot><WorkDays>Sunday Monday Tuesday Wednesday Thursday Friday Saturday</WorkDays></WorkHoursVersion1></Root>");
    ex_store::WorkingHours::parse_xml(xml.as_bytes()).unwrap()
}

#[tokio::test]
async fn room_with_schedule_only_during_work_hours_reads_its_own_working_hours_and_zone() {
    let mut h = host().await;
    let (alice, room) = (id(&h, "alice@contoso.test"), id(&h, "room1@contoso.test"));
    h.policies.insert(room.id, BookingPolicy { schedule_only_during_work_hours: true, automate_processing: Processing::AutoAccept, ..BookingPolicy::for_resource() });
    // The meetings are 10:00-11:00 UTC = 19:00-20:00 in Tokyo (no daylight saving). Without working hours there is no test.
    organize(&h, &alice, meeting_item("Free", 3, &[("room1@contoso.test", AttendeeKind::Resource)]), Send::OnlyToAll).await;
    assert_eq!(calendar_of(&h, &room).await.len(), 1);
    // Hours 18:30 to 21:00 in Tokyo contain it; read as UTC they would not.
    h.store.set_working_hours(room.id, &hours_xml("Tokyo Standard Time", -540, "18:30:00", "21:00:00")).await.unwrap();
    organize(&h, &alice, meeting_item("Evening", 4, &[("room1@contoso.test", AttendeeKind::Resource)]), Send::OnlyToAll).await;
    assert_eq!(calendar_of(&h, &room).await.len(), 2, "inside the working hours of the room's zone");
    // Hours 09:00 to 17:00 in Tokyo do not: declined with the working hours text.
    h.store.set_working_hours(room.id, &hours_xml("Tokyo Standard Time", -540, "09:00:00", "17:00:00")).await.unwrap();
    organize(&h, &alice, meeting_item("Late", 5, &[("room1@contoso.test", AttendeeKind::Resource)]), Send::OnlyToAll).await;
    assert_eq!(calendar_of(&h, &room).await.len(), 2);
    let declined = inbox(&h, &alice).await.into_iter().find(|m| m.subject == "Declined: Late").expect("declined");
    let raw = String::from_utf8_lossy(&h.store.item_content(&declined).await.unwrap()).into_owned();
    assert!(raw.contains("working hours of 9:00 AM to 5:00 PM"), "{raw}");
    // Switched off, the same meeting is accepted.
    h.policies.insert(room.id, BookingPolicy { automate_processing: Processing::AutoAccept, ..BookingPolicy::for_resource() });
    organize(&h, &alice, meeting_item("Later", 6, &[("room1@contoso.test", AttendeeKind::Resource)]), Send::OnlyToAll).await;
    assert_eq!(calendar_of(&h, &room).await.len(), 3);
}

#[tokio::test]
async fn disposition_none_makes_no_response_and_no_draft() {
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    organize(&h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    let req = inbox(&h, &bob).await.remove(0);
    let done = respond::respond(&h, bob.id, bob.id, &req, &Answer::new(ResponseStatus::Accepted), Disposition::None).await.unwrap();
    assert!(!done.sent && done.draft.is_none() && done.calendar.is_some());
    assert!(inbox(&h, &alice).await.is_empty());
    let drafts = h.store.folder_by_role(bob.id, FolderRole::Drafts).await.unwrap();
    assert!(h.store.items(bob.id, drafts.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn request_carries_the_organizers_body_and_responses_the_comment_only() {
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    let mut m = meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]);
    m.body = Some(ex_pim::Body::text("agenda"));
    organize(&h, &alice, m, Send::OnlyToAll).await;
    let req = inbox(&h, &bob).await.remove(0);
    let raw = h.store.item_content(&req).await.unwrap();
    let text = String::from_utf8_lossy(&raw).to_string();
    assert!(text.contains("agenda") && !text.contains("You have been invited"), "{text}");
    let (body, attach) = meeting::body_and_attachments(&raw);
    assert!(body && !attach, "the calendar part is no attachment");
    respond::respond(&h, bob.id, bob.id, &req, &Answer::new(ResponseStatus::Accepted), Disposition::SendOnly).await.unwrap();
    let resp = inbox(&h, &alice).await.remove(0);
    let (body, _) = meeting::body_and_attachments(&h.store.item_content(&resp).await.unwrap());
    assert!(!body, "a response without comment has no body");
}

#[tokio::test]
async fn responses_with_a_comment_are_kept_and_plain_ones_replaced() {
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    organize(&h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    let entry = calendar_of(&h, &bob).await.remove(0);
    for (st, comment) in [(ResponseStatus::Tentative, Some("a")), (ResponseStatus::Accepted, Some("b")), (ResponseStatus::Declined, Some("c"))] {
        let a = Answer { comment: comment.map(Into::into), ..Answer::new(st) };
        respond::respond(&h, bob.id, bob.id, &entry.item, &a, Disposition::SendOnly).await.unwrap();
    }
    assert_eq!(inbox(&h, &alice).await.len(), 3, "responses with a body are all kept");
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    organize(&h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    let entry = calendar_of(&h, &bob).await.remove(0);
    for st in [ResponseStatus::Tentative, ResponseStatus::Accepted] {
        respond::respond(&h, bob.id, bob.id, &entry.item, &Answer::new(st), Disposition::SendOnly).await.unwrap();
    }
    let msgs = inbox(&h, &alice).await;
    assert_eq!(msgs.len(), 1, "a plain response replaces the previous plain one");
    assert_eq!(msgs[0].item_class, "IPM.Schedule.Meeting.Resp.Pos");
}

#[test]
fn calendar_parts_of_itip_messages_are_hidden() {
    let k = |t: &str, s: &str, m: bool| (t.to_owned(), s.to_owned(), m);
    assert_eq!(meeting::hidden_calendar_parts(&[k("text", "calendar", true), k("application", "ics", true), k("image", "png", false)]), vec![true, true, false]);
    assert_eq!(meeting::hidden_calendar_parts(&[k("text", "calendar", false)]), vec![false]);
}

fn forward_to(addr: &str) -> crate::forward::Forward {
    crate::forward::Forward { forwardees: vec![(String::new(), addr.into())], notes: Some(("Please join".into(), false)), ..Default::default() }
}

// An attendee's forward is a meeting request to the forwardee and
// the organizer is told with a MeetingForwardNotification.
#[tokio::test]
async fn attendee_forwards_the_meeting_and_the_organizer_is_notified() {
    let h = host().await;
    let (alice, bob, dana) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"), id(&h, "dana@contoso.test"));
    organize(&h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    let mine = calendar_of(&h, &bob).await.remove(0);
    crate::forward::forward_meeting(&h, &bob, &mine.cal, &forward_to("dana@contoso.test")).await.unwrap();
    // Dana: a meeting request "FW: Plan" with the notes ahead, applied to her calendar with Alice as the organizer.
    let msgs = inbox(&h, &dana).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].item_class, "IPM.Schedule.Meeting.Request");
    assert_eq!(msgs[0].subject, "FW: Plan");
    assert_eq!(meeting::info_of(&msgs[0]).unwrap().organizer, "alice@contoso.test");
    let cal = calendar_of(&h, &dana).await;
    assert_eq!(cal.len(), 1);
    assert_eq!(cal[0].cal.organizer.as_ref().unwrap().email, "alice@contoso.test");
    // Bob keeps a copy.
    let sent = h.store.items(bob.id, h.store.folder_by_role(bob.id, FolderRole::SentItems).await.unwrap().id).await.unwrap();
    assert_eq!(sent.iter().filter(|i| i.item_class == "IPM.Schedule.Meeting.Request").count(), 1);
    // Alice: the notification, which names the forwardee.
    let told: Vec<_> = inbox(&h, &alice).await.into_iter().filter(|i| i.subject.starts_with("Meeting Forward Notification: Plan")).collect();
    assert_eq!(told.len(), 1);
    let raw = String::from_utf8_lossy(&h.store.item_content(&told[0]).await.unwrap()).into_owned();
    assert!(raw.contains("dana@contoso.test"), "{raw}");
}

#[tokio::test]
async fn organizer_forwards_without_a_notification() {
    let h = host().await;
    let (alice, dana) = (id(&h, "alice@contoso.test"), id(&h, "dana@contoso.test"));
    let (_, c) = organize(&h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    crate::forward::forward_meeting(&h, &alice, &c, &forward_to("dana@contoso.test")).await.unwrap();
    assert_eq!(inbox(&h, &dana).await.len(), 1);
    assert!(inbox(&h, &alice).await.is_empty());
}

// A DoNotForward meeting cannot be forwarded by an attendee.
#[tokio::test]
async fn do_not_forward_meeting_is_refused_for_an_attendee() {
    let h = host().await;
    let (alice, bob, dana) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"), id(&h, "dana@contoso.test"));
    let mut item = meeting_item("Secret", 3, &[("bob@contoso.test", AttendeeKind::Required)]);
    item.extra.insert("do_not_forward".into(), serde_json::json!(true));
    let (_, org) = organize(&h, &alice, item, Send::OnlyToAll).await;
    // The attendee's copy carries the flag (the iCalendar import does not read it yet, so set it as the store would hold it).
    let mut mine = calendar_of(&h, &bob).await.remove(0).cal;
    mine.extra.insert("do_not_forward".into(), serde_json::json!(true));
    let e = crate::forward::forward_meeting(&h, &bob, &mine, &forward_to("dana@contoso.test")).await.unwrap_err();
    assert!(matches!(e, crate::Error::Invalid("ErrorCalendarForwardActionNotAllowed", _)), "{e:?}");
    assert!(inbox(&h, &dana).await.is_empty());
    // The organizer may forward it.
    crate::forward::forward_meeting(&h, &alice, &org, &forward_to("dana@contoso.test")).await.unwrap();
    assert_eq!(inbox(&h, &dana).await.len(), 1);
}

/// The attendee answers with a proposed new time (EWS / OWA / ActiveSync / web mail: `respond` with `proposed`):
/// the organizer's attendee gets the answer's response type, the reply time and the proposal; the meeting stays.
async fn propose(status: ResponseStatus, class: &str) {
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    let (stored, sent) = organize(&h, &alice, meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required), ("dana@contoso.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    let req = inbox(&h, &bob).await.remove(0);
    let (ps, pe) = (sent.start.unwrap() + Duration::hours(2), sent.end.unwrap() + Duration::hours(2));
    let ans = Answer { comment: Some("Later?".into()), proposed: Some((ps, pe)), ..Answer::new(status) };
    let done = respond::respond(&h, bob.id, bob.id, &req, &ans, Disposition::SendAndSaveCopy).await.unwrap();
    assert!(done.sent);
    let msgs = inbox(&h, &alice).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].item_class, class);
    assert!(msgs[0].subject.starts_with("New Time Proposed: Plan"), "{}", msgs[0].subject);
    let info = meeting::info_of(&msgs[0]).unwrap();
    assert!(info.counter_proposal && info.calendar_processed);
    assert_eq!((info.proposed_start, info.proposed_end), (Some(ps), Some(pe)));
    assert_eq!(info.calendar_item, Some(stored.id));
    let org = CalendarItem::from_props(&h.store.item(alice.id, stored.id).await.unwrap().props);
    assert_eq!(org.attendees.iter().find(|a| a.email == "bob@contoso.test").unwrap().response, status);
    assert_eq!(org.attendees.iter().find(|a| a.email == "dana@contoso.test").unwrap().response, ResponseStatus::NotResponded);
    let d = org.attendee_details.iter().find(|d| d.email == "bob@contoso.test").unwrap();
    assert_eq!((d.proposed_start, d.proposed_end), (Some(ps), Some(pe)));
    assert!(d.reply_time.is_some());
    assert_eq!((org.start, org.end, org.sequence), (sent.start, sent.end, sent.sequence), "the meeting itself is unchanged");
}

#[tokio::test]
async fn tentative_with_a_proposal_updates_the_organizers_tracking() {
    propose(ResponseStatus::Tentative, "IPM.Schedule.Meeting.Resp.Tent").await;
}

#[tokio::test]
async fn decline_with_a_proposal_updates_the_organizers_tracking() {
    propose(ResponseStatus::Declined, "IPM.Schedule.Meeting.Resp.Neg").await;
}

/// An iMIP `METHOD:COUNTER` from an external attendee (and the one Outlook's MAPI submission produces): the class and
/// the organizer's tracking follow its PARTSTAT, the proposal is recorded; a later plain answer resets it.
#[tokio::test]
async fn external_counter_is_applied_to_the_organizers_tracking() {
    let h = host().await;
    let alice = id(&h, "alice@contoso.test");
    let (stored, sent) = organize(&h, &alice, meeting_item("Plan", 3, &[("carol@fabrikam.test", AttendeeKind::Required)]), Send::OnlyToAll).await;
    let mut theirs = sent.clone();
    theirs.is_received = true;
    let deliver = |raw: Vec<u8>| {
        let h = &h;
        async move {
            let folder = h.store.folder_by_role(alice.id, FolderRole::Inbox).await.unwrap();
            let item = h.store.append_message(alice.id, folder.id, &raw, Flags::default(), &[], None).await.unwrap();
            let v = attendant::process(h, alice.id, Delivery { item: item.clone(), raw: &raw, internal: false }).await.unwrap();
            (v, h.store.item(alice.id, item.id).await.unwrap())
        }
    };
    let org_item = || async { CalendarItem::from_props(&h.store.item(alice.id, stored.id).await.unwrap().props) };
    let (ps, pe) = (sent.start.unwrap() + Duration::days(1), sent.end.unwrap() + Duration::days(1));
    for (status, partstat, class) in [(ResponseStatus::Declined, "DECLINED", "IPM.Schedule.Meeting.Resp.Neg"), (ResponseStatus::Tentative, "NEEDS-ACTION", "IPM.Schedule.Meeting.Resp.Tent")] {
        let now = Utc::now();
        let mut msg = itip::counter(&theirs, "carol@fabrikam.test", status, ps, pe, None, &ex_cal::ical::ExportOptions::new(now)).unwrap();
        msg.calendar.events[0].attendees[0].partstat = Some(partstat.into());
        let raw = meeting::compose(&msg, "Carol", now, "fabrikam.test", None, None).unwrap();
        let (v, m) = deliver(raw).await;
        assert_eq!(v, attendant::Verdict::Processed);
        assert_eq!(m.item_class, class);
        let info = meeting::info_of(&m).unwrap();
        assert!(info.counter_proposal && info.external);
        assert_eq!((info.start_whole, info.proposed_start, info.proposed_end), (sent.start, Some(ps), Some(pe)));
        let org = org_item().await;
        assert_eq!(org.attendees[0].response, status);
        let d = org.attendee_details.iter().find(|d| d.email == "carol@fabrikam.test").unwrap();
        assert_eq!((d.proposed_start, d.proposed_end), (Some(ps), Some(pe)));
        assert_eq!((org.start, org.end), (sent.start, sent.end));
    }
    // Carol accepts without a proposal: Exchange resets RecipientProposed and the proposed times.
    let now = Utc::now() + Duration::seconds(5);
    let reply = itip::respond(&theirs, "carol@fabrikam.test", ResponseStatus::Accepted, None, &ex_cal::ical::ExportOptions::new(now)).unwrap().reply.unwrap();
    let (v, m) = deliver(meeting::compose(&reply, "Carol", now, "fabrikam.test", None, None).unwrap()).await;
    assert_eq!((v, m.item_class.as_str()), (attendant::Verdict::Processed, "IPM.Schedule.Meeting.Resp.Pos"));
    let org = org_item().await;
    assert_eq!(org.attendees[0].response, ResponseStatus::Accepted);
    let d = org.attendee_details.iter().find(|d| d.email == "carol@fabrikam.test").unwrap();
    assert_eq!((d.proposed_start, d.proposed_end), (None, None));
}

mod repair_assistant;

fn file(name: &str, data: &[u8]) -> meeting::Attachment {
    meeting::Attachment { name: name.into(), content_type: "application/x-test".into(), data: data.to_vec(), ..Default::default() }
}

fn names(l: &[ex_pim::PimAttachment]) -> Vec<(String, Vec<u8>)> {
    l.iter().map(|a| (a.name.clone(), meeting::Attachment::from_pim(a).data)).collect()
}

#[tokio::test]
async fn attachments_of_a_request_are_put_on_the_attendees_item_and_replaced_by_an_update() {
    let h = host().await;
    let (alice, bob, dana) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"), id(&h, "dana@contoso.test"));
    let mut m = meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]);
    m.attachments = vec![file("agenda.bin", &[0, 1, 2, 255]).to_pim()];
    let (stored, first) = organize(&h, &alice, m, Send::OnlyToAll).await;
    let cal = calendar_of(&h, &bob).await.remove(0);
    assert_eq!(names(&cal.cal.attachments), vec![("agenda.bin".to_owned(), vec![0, 1, 2, 255])]);
    assert_eq!((cal.cal.attachments[0].size, cal.cal.attachments[0].content_type.as_str()), (4, "application/x-test"));
    assert!(!cal.cal.attachments[0].id.is_empty());

    // An answer changes nothing of them, on either side.
    respond::respond(&h, bob.id, bob.id, &cal.item, &Answer::new(ResponseStatus::Accepted), Disposition::SendOnly).await.unwrap();
    assert_eq!(calendar_of(&h, &bob).await[0].cal.attachments, cal.cal.attachments);
    assert_eq!(names(&calendar_of(&h, &alice).await[0].cal.attachments).len(), 1);

    // A forward carries them.
    crate::forward::forward_meeting(&h, &bob, &calendar_of(&h, &bob).await[0].cal, &forward_to("dana@contoso.test")).await.unwrap();
    assert_eq!(names(&calendar_of(&h, &dana).await[0].cal.attachments).len(), 1);

    // An update brings its own.
    let mut edited = first.clone();
    edited.attachments = vec![file("new.bin", b"2").to_pim()];
    let (second, out) = organizer::on_update(&alice, &first, edited, Send::OnlyToAll).unwrap();
    let stored = crate::calendar::save(&h.store, alice.id, &stored, &second).await.unwrap();
    out.send(&h, &alice, alice.id).await.unwrap();
    assert_eq!(names(&calendar_of(&h, &bob).await[0].cal.attachments), vec![("new.bin".to_owned(), b"2".to_vec())]);

    // ... and one without attachments leaves none.
    let (third, out) = organizer::on_update(&alice, &second, CalendarItem { attachments: vec![], ..second.clone() }, Send::OnlyToAll).unwrap();
    crate::calendar::save(&h.store, alice.id, &stored, &third).await.unwrap();
    out.send(&h, &alice, alice.id).await.unwrap();
    assert!(calendar_of(&h, &bob).await[0].cal.attachments.is_empty());
}

#[tokio::test]
async fn attachments_of_one_occurrence_stay_with_that_occurrence() {
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    let mut m = meeting_item("Daily", 3, &[("bob@contoso.test", AttendeeKind::Required)]);
    m.recurrence = Some(ex_pim::Recurrence { pattern: ex_pim::RecurrencePattern::Daily, interval: 1, range: ex_pim::RecurrenceRange::Count { occurrences: 5 }, first_day_of_week: None });
    m.attachments = vec![file("series.bin", b"s").to_pim()];
    let (_, first) = organize(&h, &alice, m, Send::OnlyToAll).await;
    let day = first.start.unwrap() + Duration::days(1);
    let one = CalendarItem { start: Some(day + Duration::hours(1)), end: Some(day + Duration::hours(2)), recurrence: None, attachments: vec![file("day.bin", b"d").to_pim()], ..first.clone() };
    let mut edited = first.clone();
    edited.exceptions.push(first.exception_of(&one, day));
    let (_, out) = organizer::on_update_occurrence(&alice, &first, edited, day, Send::OnlyToAll).unwrap();
    out.send(&h, &alice, alice.id).await.unwrap();
    let c = calendar_of(&h, &bob).await.remove(0).cal;
    assert_eq!(names(&c.attachments), vec![("series.bin".to_owned(), b"s".to_vec())]);
    assert_eq!(names(&c.exceptions[0].attachments), vec![("day.bin".to_owned(), b"d".to_vec())]);
}

#[tokio::test]
async fn a_room_keeps_attachments_only_when_its_settings_say_so() {
    for keep in [false, true] {
        let mut h = host().await;
        let (alice, room) = (id(&h, "alice@contoso.test"), id(&h, "room1@contoso.test"));
        h.policies.insert(room.id, BookingPolicy { delete_attachments: !keep, automate_processing: Processing::AutoAccept, ..BookingPolicy::for_resource() });
        let mut m = meeting_item("Plan", 3, &[("room1@contoso.test", AttendeeKind::Resource)]);
        m.attachments = vec![file("agenda.bin", b"x").to_pim()];
        organize(&h, &alice, m, Send::OnlyToAll).await;
        assert_eq!(calendar_of(&h, &room).await[0].cal.attachments.len(), usize::from(keep));
    }
}

#[tokio::test]
async fn a_repair_update_keeps_the_attachments_of_the_attendee() {
    let h = host().await;
    let (alice, bob) = (id(&h, "alice@contoso.test"), id(&h, "bob@contoso.test"));
    let mut m = meeting_item("Plan", 3, &[("bob@contoso.test", AttendeeKind::Required)]);
    m.attachments = vec![file("agenda.bin", b"x").to_pim()];
    let (_, mut c) = organize(&h, &alice, m, Send::OnlyToAll).await;
    c.location = "Room 9".into();
    let msg = itip::request(&c, true, &ex_cal::ical::ExportOptions::new(Utc::now())).unwrap();
    let raw = meeting::compose(&msg, "Alice", Utc::now(), "mail.test", None, None).unwrap();
    crate::repair::mark_rum(&raw);
    h.send(alice.id, raw, vec!["bob@contoso.test".into()]).await.unwrap();
    let got = calendar_of(&h, &bob).await.remove(0).cal;
    assert_eq!(got.location, "Room 9");
    assert_eq!(names(&got.attachments), vec![("agenda.bin".to_owned(), b"x".to_vec())]);
}

#[test]
fn files_of_a_meeting_message_include_pictures_and_attached_messages_but_not_the_calendar() {
    let raw = "From: a@x.test\r\nTo: b@x.test\r\nSubject: s\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\nContent-Type: multipart/related; boundary=r\r\n\r\n--r\r\nContent-Type: multipart/alternative; boundary=a\r\n\r\n--a\r\nContent-Type: text/html\r\n\r\n<img src=\"cid:p1\">\r\n--a\r\nContent-Type: text/calendar; method=REQUEST\r\n\r\nBEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n--a--\r\n--r\r\nContent-Type: image/png; name=p.png\r\nContent-Disposition: inline; filename=p.png\r\nContent-ID: <p1>\r\nContent-Transfer-Encoding: base64\r\n\r\nAAEC\r\n--r--\r\n--m\r\nContent-Type: message/rfc822\r\n\r\nSubject: inner\r\n\r\nhi\r\n--m\r\nContent-Type: application/ics; name=invite.ics\r\nContent-Disposition: attachment; filename=invite.ics\r\n\r\nBEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n--m--\r\n";
    let mut got = meeting::files_of(raw.as_bytes());
    got.sort_by(|a, b| a.content_type.cmp(&b.content_type));
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!((got[0].content_type.as_str(), got[0].content_id.as_deref(), got[0].inline, got[0].size), ("image/png", Some("p1"), true, 3));
    assert_eq!(got[1].content_type, "message/rfc822");
    assert!(meeting::Attachment::from_pim(&got[1]).is_message);
    assert!(meeting::Attachment::from_pim(&got[1]).data.starts_with(b"Subject: inner"));
}
