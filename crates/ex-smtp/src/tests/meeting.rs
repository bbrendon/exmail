//! Meeting messages arriving over SMTP: the Calendar Attendant for user mailboxes and the Resource Booking
//! Attendant for rooms.

use super::*;
use ex_store::{AccountKind, FolderRole};

fn invite(method: &str, uid: &str, seq: u32, organizer: &str, to: &str, hour: u32) -> String {
    let cal = format!(
        "BEGIN:VCALENDAR\r\nPRODID:-//Ext//EN\r\nVERSION:2.0\r\nMETHOD:{method}\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20261201T000000Z\r\nDTSTART:20270301T{hour:02}0000Z\r\nDTEND:20270301T{:02}0000Z\r\nSUMMARY:Review\r\nSEQUENCE:{seq}\r\nORGANIZER;CN=Olga:mailto:{organizer}\r\nATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{to}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        hour + 1
    );
    format!(
        "From: Olga <{organizer}>\r\nTo: {to}\r\nSubject: Review\r\nMIME-Version: 1.0\r\nContent-Type: text/calendar; method={method}; charset=utf-8\r\n\r\n{cal}"
    )
}

async fn deliver(e: &Env, from: &str, to: &str, raw: &str) {
    let addr = start(e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    c.expect(&format!("MAIL FROM:<{from}>"), 250).await;
    c.expect(&format!("RCPT TO:<{to}>"), 250).await;
    c.expect("DATA", 354).await;
    c.raw(format!("{}\r\n.\r\n", raw.replace("\r\n.", "\r\n..")).as_bytes()).await;
    let (code, l) = c.reply().await;
    assert_eq!(code, 250, "{l:?}");
}

async fn folder(e: &Env, addr: &str, role: FolderRole) -> Vec<ex_store::Item> {
    let a = e.state.store.account_by_address(addr).await.unwrap().unwrap();
    let f = e.state.store.folder_by_role(a.id, role).await.unwrap();
    e.state.store.items(a.id, f.id).await.unwrap()
}

#[tokio::test]
async fn external_request_becomes_a_meeting_message_and_a_tentative_item() {
    let e = env().await;
    deliver(&e, "olga@remote.test", "bob@example.test", &invite("REQUEST", "ext-1", 0, "olga@remote.test", "bob@example.test", 9)).await;
    let inbox = folder(&e, "bob@example.test", FolderRole::Inbox).await;
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].item_class, "IPM.Schedule.Meeting.Request");
    let cal = folder(&e, "bob@example.test", FolderRole::Calendar).await;
    assert_eq!(cal.len(), 1, "added tentatively");
    assert_eq!(cal[0].subject, "Review");
    // A newer sequence replaces the first message and updates the item.
    deliver(&e, "olga@remote.test", "bob@example.test", &invite("REQUEST", "ext-1", 1, "olga@remote.test", "bob@example.test", 10)).await;
    assert_eq!(folder(&e, "bob@example.test", FolderRole::Inbox).await.len(), 1, "old message removed");
    assert_eq!(folder(&e, "bob@example.test", FolderRole::Calendar).await.len(), 1);
    assert!(!folder(&e, "bob@example.test", FolderRole::DeletedItems).await.is_empty());
    // Cancellation.
    deliver(&e, "olga@remote.test", "bob@example.test", &invite("CANCEL", "ext-1", 2, "olga@remote.test", "bob@example.test", 10)).await;
    let inbox = folder(&e, "bob@example.test", FolderRole::Inbox).await;
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].item_class, "IPM.Schedule.Meeting.Canceled");
}

#[tokio::test]
async fn room_answers_an_external_request_only_when_external_processing_is_on() {
    let e = env().await;
    let room = e.state.store.create_account_kind("room1@example.test", "Room One", AccountKind::Room, None).await.unwrap();
    auto_accept(&e, room.id).await;
    // The default drops external meeting messages (ProcessExternalMeetingMessages = false).
    deliver(&e, "olga@remote.test", "room1@example.test", &invite("REQUEST", "ext-2", 0, "olga@remote.test", "room1@example.test", 9)).await;
    assert!(folder(&e, "room1@example.test", FolderRole::Calendar).await.is_empty());
    assert!(folder(&e, "room1@example.test", FolderRole::Inbox).await.is_empty());
}

#[tokio::test]
async fn plain_mail_to_a_room_is_deleted_and_to_a_user_kept() {
    let e = env().await;
    let room = e.state.store.create_account_kind("room1@example.test", "Room One", AccountKind::Room, None).await.unwrap();
    auto_accept(&e, room.id).await;
    deliver(&e, "x@remote.test", "room1@example.test", "From: x@remote.test\r\nTo: room1@example.test\r\nSubject: hi\r\n\r\nhello\r\n").await;
    assert!(folder(&e, "room1@example.test", FolderRole::Inbox).await.is_empty());
    deliver(&e, "x@remote.test", "bob@example.test", "From: x@remote.test\r\nTo: bob@example.test\r\nSubject: hi\r\n\r\nhello\r\n").await;
    assert_eq!(folder(&e, "bob@example.test", FolderRole::Inbox).await.len(), 1);
}

/// Set-CalendarProcessing -AutomateProcessing AutoAccept: a new room only auto-updates, as in Exchange.
async fn auto_accept(e: &Env, room: i64) {
    let p = ex_store::BookingPolicy { automate_processing: ex_store::Processing::AutoAccept, ..ex_store::BookingPolicy::for_resource() };
    e.state.store.set_booking_policy(room, &p).await.unwrap();
}
