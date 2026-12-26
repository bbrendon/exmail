//! Meeting processing through SOAP and local SMTP delivery: organizer sends, the attendant at delivery, the
//! response objects, and a booking room.

use crate::tests::{Env, call_as, codes, env, first};
use chrono::{Duration, Utc};
use ex_store::{AccountKind, FolderRole};

pub(crate) async fn world() -> Env {
    let e = env().await;
    let st = &e.state.store;
    st.create_account("carol@example.test", "Carol", Some(&ex_auth::hash_password("secret"))).await.unwrap();
    let room = st.create_account_kind("room1@example.test", "Room One", AccountKind::Room, None).await.unwrap();
    // A new room only auto-updates (as in Exchange); these tests book it, as after
    // Set-CalendarProcessing -AutomateProcessing AutoAccept.
    st.set_booking_policy(room.id, &ex_store::BookingPolicy { automate_processing: ex_store::Processing::AutoAccept, ..ex_store::BookingPolicy::for_resource() }).await.unwrap();
    e
}

pub(crate) fn when(days: i64, hour: u32) -> (String, String) {
    let s = (Utc::now() + Duration::days(days)).date_naive().and_hms_opt(hour, 0, 0).unwrap().and_utc();
    (s.format("%Y-%m-%dT%H:%M:%SZ").to_string(), (s + Duration::hours(1)).format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

pub(crate) fn attendee(kind: &str, addr: &str) -> String {
    format!("<t:{kind}><t:Attendee><t:Mailbox><t:EmailAddress>{addr}</t:EmailAddress></t:Mailbox></t:Attendee></t:{kind}>")
}

pub(crate) fn create(attr: &str, subject: &str, days: i64, hour: u32, people: &str) -> String {
    let (s, e) = when(days, hour);
    format!(
        r#"<m:CreateItem MessageDisposition="SaveOnly" {attr}><m:SavedItemFolderId><t:DistinguishedFolderId Id="calendar"/></m:SavedItemFolderId><m:Items><t:CalendarItem><t:Subject>{subject}</t:Subject><t:Start>{s}</t:Start><t:End>{e}</t:End>{people}</t:CalendarItem></m:Items></m:CreateItem>"#
    )
}

fn find(folder: &str) -> String {
    format!(r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:ItemClass"/><t:FieldURI FieldURI="item:Subject"/></t:AdditionalProperties></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="{folder}"/></m:ParentFolderIds></m:FindItem>"#)
}

fn get(id: &str) -> String {
    format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)
}

fn respond(kind: &str, disposition: &str, id: &str, body: &str) -> String {
    let b = if body.is_empty() { String::new() } else { format!(r#"<t:Body BodyType="Text">{body}</t:Body>"#) };
    format!(r#"<m:CreateItem MessageDisposition="{disposition}"><m:Items><t:{kind}><t:ReferenceItemId Id="{id}"/>{b}</t:{kind}></m:Items></m:CreateItem>"#)
}

/// `(ItemId, class, subject)` of the items of a folder.
pub(crate) async fn listing(e: &Env, user: &str, folder: &str) -> Vec<(String, String, String)> {
    let (_, text, d) = call_as(e, user, &find(folder)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let root = first(&d, "Items");
    root.children
        .iter()
        .map(|i| (first(i, "ItemId").attr("Id").unwrap().to_owned(), i.t_text("ItemClass").unwrap_or_default().to_owned(), i.t_text("Subject").unwrap_or_default().to_owned()))
        .collect()
}

/// Items in a folder of the room (it has no password to log in with).
async fn room_items(e: &Env, role: FolderRole) -> usize {
    let st = &e.state.store;
    let room = st.account_by_address("room1@example.test").await.unwrap().unwrap();
    let f = st.folder_by_role(room.id, role).await.unwrap();
    st.items(room.id, f.id).await.unwrap().len()
}

fn text_of(n: &crate::xml::Node, name: &str) -> String {
    first(n, name).trimmed().to_owned()
}

#[tokio::test]
async fn create_with_attendees_sends_a_meeting_request() {
    let e = world().await;
    let (_, text, d) = call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendToAllAndSaveCopy""#, "Plan", 3, 10, &attendee("RequiredAttendees", "bob@example.test"))).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    // Bob: a MeetingRequest in the Inbox, a tentative item in the calendar.
    let inbox = listing(&e, "bob@example.test", "inbox").await;
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].1, "IPM.Schedule.Meeting.Request");
    let (_, text, d) = call_as(&e, "bob@example.test", &get(&inbox[0].0)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let req = first(&d, "MeetingRequest");
    assert_eq!(text_of(req, "MeetingRequestType"), "NewMeetingRequest");
    assert_eq!(text_of(req, "HasBeenProcessed"), "true");
    assert_eq!(text_of(req, "IsOutOfDate"), "false");
    let cal = listing(&e, "bob@example.test", "calendar").await;
    assert_eq!(cal.len(), 1);
    let (_, _, d) = call_as(&e, "bob@example.test", &get(&cal[0].0)).await;
    let item = first(&d, "CalendarItem");
    assert_eq!(text_of(item, "LegacyFreeBusyStatus"), "Tentative");
    assert_eq!(text_of(item, "IsMeeting"), "true");
    assert_eq!(text_of(item, "MyResponseType"), "NoResponseReceived");
    // Alice's own item and her Sent Items copy.
    let mine = listing(&e, "alice@example.test", "calendar").await;
    let (_, _, d) = call_as(&e, "alice@example.test", &get(&mine[0].0)).await;
    let item = first(&d, "CalendarItem");
    assert_eq!(text_of(item, "MeetingRequestWasSent"), "true");
    assert_eq!(text_of(item, "AppointmentSequenceNumber"), "0");
    assert_eq!(text_of(item, "MyResponseType"), "Organizer");
    let sent = listing(&e, "alice@example.test", "sentitems").await;
    assert_eq!(sent[0].1, "IPM.Schedule.Meeting.Request");
}

#[tokio::test]
async fn send_attributes_are_required_for_calendar_items() {
    let e = world().await;
    let (_, _, d) = call_as(&e, "alice@example.test", &create("", "Plan", 3, 10, "")).await;
    assert_eq!(codes(&d), vec!["ErrorSendMeetingInvitationsRequired"]);
    let (_, _, d) = call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendToNone""#, "Plan", 3, 10, "")).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let id = listing(&e, "alice@example.test", "calendar").await.remove(0).0;
    let upd = format!(r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="calendar:Location"/><t:CalendarItem><t:Location>Here</t:Location></t:CalendarItem></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#);
    let (_, _, d) = call_as(&e, "alice@example.test", &upd).await;
    assert_eq!(codes(&d), vec!["ErrorSendMeetingInvitationsOrCancellationsRequired"]);
    let (_, _, d) = call_as(&e, "alice@example.test", &format!(r#"<m:DeleteItem DeleteType="MoveToDeletedItems"><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:DeleteItem>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorSendMeetingCancellationsRequired"]);
}

#[tokio::test]
async fn attendee_answers_and_the_organizer_sees_it() {
    let e = world().await;
    call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendOnlyToAll""#, "Plan", 3, 10, &attendee("RequiredAttendees", "bob@example.test"))).await;
    let req = listing(&e, "bob@example.test", "inbox").await.remove(0).0;
    // Without a MessageDisposition the response objects are refused.
    let (_, _, d) = call_as(&e, "bob@example.test", &format!(r#"<m:CreateItem><m:Items><t:AcceptItem><t:ReferenceItemId Id="{req}"/></t:AcceptItem></m:Items></m:CreateItem>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorMessageDispositionRequired"]);
    let (_, text, d) = call_as(&e, "bob@example.test", &respond("AcceptItem", "SendAndSaveCopy", &req, "gladly")).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    // The request is gone from the Inbox; Alice has the response.
    assert!(listing(&e, "bob@example.test", "inbox").await.is_empty());
    let msgs = listing(&e, "alice@example.test", "inbox").await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].1, "IPM.Schedule.Meeting.Resp.Pos");
    assert_eq!(msgs[0].2, "Accepted: Plan");
    let (_, _, d) = call_as(&e, "alice@example.test", &get(&msgs[0].0)).await;
    assert_eq!(text_of(first(&d, "MeetingResponse"), "ResponseType"), "Accept");
    let mine = listing(&e, "alice@example.test", "calendar").await.remove(0).0;
    let (_, _, d) = call_as(&e, "alice@example.test", &get(&mine)).await;
    let att = first(first(&d, "RequiredAttendees"), "Attendee");
    assert_eq!(text_of(att, "ResponseType"), "Accept");
    // An answered attendee has a LastResponseTime, no proposal.
    assert!(!text_of(att, "LastResponseTime").is_empty());
    assert!(att.children.iter().all(|c| c.name != "ProposedStart"));
    // Bob's item is busy now; his copy of the answer is in Sent Items.
    let (_, _, d) = call_as(&e, "bob@example.test", &get(&listing(&e, "bob@example.test", "calendar").await[0].0)).await;
    assert_eq!(text_of(first(&d, "CalendarItem"), "LegacyFreeBusyStatus"), "Busy");
    assert_eq!(text_of(first(&d, "CalendarItem"), "MyResponseType"), "Accept");
    assert_eq!(listing(&e, "bob@example.test", "sentitems").await.len(), 1);
    // The organizer cannot answer her own meeting.
    let (_, _, d) = call_as(&e, "alice@example.test", &respond("AcceptItem", "SendOnly", &mine, "")).await;
    assert_eq!(codes(&d), vec!["ErrorCalendarIsOrganizerForAccept"]);
}

#[tokio::test]
async fn decline_without_sending_and_tentative() {
    let e = world().await;
    call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendOnlyToAll""#, "Plan", 3, 10, &attendee("RequiredAttendees", "bob@example.test"))).await;
    let item = listing(&e, "bob@example.test", "calendar").await.remove(0).0;
    let (_, _, d) = call_as(&e, "bob@example.test", &respond("TentativelyAcceptItem", "SaveOnly", &item, "")).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert!(listing(&e, "alice@example.test", "inbox").await.is_empty(), "SaveOnly sends nothing");
    assert_eq!(listing(&e, "bob@example.test", "drafts").await.len(), 1);
    let (_, text, d) = call_as(&e, "bob@example.test", &respond("DeclineItem", "SendOnly", &item, "no")).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert!(listing(&e, "bob@example.test", "calendar").await.is_empty());
    assert_eq!(listing(&e, "bob@example.test", "deleteditems").await.iter().filter(|i| i.1.starts_with("IPM.Appointment")).count(), 1);
    assert_eq!(listing(&e, "alice@example.test", "inbox").await[0].1, "IPM.Schedule.Meeting.Resp.Neg");
    // ProposeNewTime is not a CreateItem type.
    let (_, _, d) = call_as(&e, "bob@example.test", &format!(r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:ProposeNewTime><t:ReferenceItemId Id="{item}"/></t:ProposeNewTime></m:Items></m:CreateItem>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidOperation"]);
}

#[tokio::test]
async fn update_and_cancel_reach_the_attendee() {
    let e = world().await;
    call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendOnlyToAll""#, "Plan", 3, 10, &attendee("RequiredAttendees", "bob@example.test"))).await;
    let mine = listing(&e, "alice@example.test", "calendar").await.remove(0).0;
    let upd = format!(
        r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" SendMeetingInvitationsOrCancellations="SendOnlyToAll"><m:ItemChanges><t:ItemChange><t:ItemId Id="{mine}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="calendar:Location"/><t:CalendarItem><t:Location>Room 9</t:Location></t:CalendarItem></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#
    );
    let (_, text, d) = call_as(&e, "alice@example.test", &upd).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let (_, _, d) = call_as(&e, "alice@example.test", &get(&mine)).await;
    assert_eq!(text_of(first(&d, "CalendarItem"), "AppointmentSequenceNumber"), "1");
    let inbox = listing(&e, "bob@example.test", "inbox").await;
    assert_eq!(inbox.len(), 1, "the first request is removed");
    let (_, _, d) = call_as(&e, "bob@example.test", &get(&inbox[0].0)).await;
    // A location change is informational (ex-cal `is_critical_change`).
    assert_eq!(text_of(first(&d, "MeetingRequest"), "MeetingRequestType"), "InformationalUpdate");
    assert_eq!(text_of(first(&d, "MeetingRequest"), "Location"), "Room 9");
    // Cancel.
    let (_, _, d) = call_as(&e, "alice@example.test", &format!(r#"<m:DeleteItem DeleteType="MoveToDeletedItems" SendMeetingCancellations="SendToAllAndSaveCopy"><m:ItemIds><t:ItemId Id="{mine}"/></m:ItemIds></m:DeleteItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let inbox = listing(&e, "bob@example.test", "inbox").await;
    let cancel = inbox.iter().find(|i| i.1 == "IPM.Schedule.Meeting.Canceled").expect("cancellation");
    assert_eq!(cancel.2, "Canceled: Plan");
    let cal = listing(&e, "bob@example.test", "calendar").await.remove(0).0;
    let (_, _, d) = call_as(&e, "bob@example.test", &get(&cal)).await;
    assert_eq!(text_of(first(&d, "CalendarItem"), "IsCancelled"), "true");
    // RemoveItem takes it off the calendar.
    let (_, text, d) = call_as(&e, "bob@example.test", &format!(r#"<m:CreateItem><m:Items><t:RemoveItem><t:ReferenceItemId Id="{}"/></t:RemoveItem></m:Items></m:CreateItem>"#, cancel.0)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert!(listing(&e, "bob@example.test", "calendar").await.is_empty());
}

#[tokio::test]
async fn a_room_books_itself_and_declines_conflicts() {
    let e = world().await;
    let room = attendee("Resources", "room1@example.test");
    let (_, text, d) = call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendOnlyToAll""#, "Standup", 3, 9, &room)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let msgs = listing(&e, "alice@example.test", "inbox").await;
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    assert_eq!(msgs[0].1, "IPM.Schedule.Meeting.Resp.Pos");
    assert_eq!(msgs[0].2, "Accepted: Standup");
    assert_eq!(room_items(&e, FolderRole::Calendar).await, 1);
    // The organizer's item tracks the room's answer (the item is stored before the request goes out).
    let mine = listing(&e, "alice@example.test", "calendar").await.remove(0).0;
    let (_, _, d) = call_as(&e, "alice@example.test", &get(&mine)).await;
    assert_eq!(text_of(first(first(&d, "Resources"), "Attendee"), "ResponseType"), "Accept");
    // A second booking of the same hour by Bob is declined.
    call_as(&e, "bob@example.test", &create(r#"SendMeetingInvitations="SendOnlyToAll""#, "Clash", 3, 9, &room)).await;
    let msgs = listing(&e, "bob@example.test", "inbox").await;
    assert_eq!(msgs[0].1, "IPM.Schedule.Meeting.Resp.Neg");
    assert_eq!(msgs[0].2, "Declined: Clash");
    assert_eq!(room_items(&e, FolderRole::Calendar).await, 1);
    // The room's Inbox is empty: handled requests move to Deleted Items.
    assert_eq!(room_items(&e, FolderRole::Inbox).await, 0);
}

#[tokio::test]
async fn tracking_follows_every_answer_of_a_mixed_invitation() {
    let e = world().await;
    let people = format!("{}{}", attendee("RequiredAttendees", "bob@example.test"), attendee("Resources", "room1@example.test"));
    call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendToAllAndSaveCopy""#, "Sync", 4, 9, &people)).await;
    let req = listing(&e, "bob@example.test", "inbox").await.remove(0).0;
    call_as(&e, "bob@example.test", &respond("AcceptItem", "SendAndSaveCopy", &req, "")).await;
    let mine = listing(&e, "alice@example.test", "calendar").await.remove(0).0;
    let (_, _, d) = call_as(&e, "alice@example.test", &get(&mine)).await;
    assert_eq!(text_of(first(first(&d, "RequiredAttendees"), "Attendee"), "ResponseType"), "Accept");
    assert_eq!(text_of(first(first(&d, "Resources"), "Attendee"), "ResponseType"), "Accept");
}

#[tokio::test]
async fn cancel_calendar_item_sends_the_cancellation_and_deletes_the_item() {
    let e = world().await;
    call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendOnlyToAll""#, "Plan", 3, 10, &attendee("RequiredAttendees", "bob@example.test"))).await;
    let mine = listing(&e, "alice@example.test", "calendar").await.remove(0).0;
    let cancel = |disp: &str, id: &str, ck: &str| format!(r#"<m:CreateItem MessageDisposition="{disp}"><m:Items><t:CancelCalendarItem><t:ReferenceItemId Id="{id}" ChangeKey="{ck}"/><t:NewBodyContent BodyType="Text">called off</t:NewBodyContent></t:CancelCalendarItem></m:Items></m:CreateItem>"#);
    async fn key(e: &Env, who: &str, id: &str) -> String {
        let (_, _, d) = call_as(e, who, &get(id)).await;
        first(&d, "ItemId").attr("ChangeKey").unwrap().to_owned()
    }
    // A MessageDisposition is required; the attendee cannot cancel; a message cannot be cancelled.
    let (_, _, d) = call_as(&e, "alice@example.test", &format!(r#"<m:CreateItem><m:Items><t:CancelCalendarItem><t:ReferenceItemId Id="{mine}"/></t:CancelCalendarItem></m:Items></m:CreateItem>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorMessageDispositionRequired"]);
    // Lab: CancelCalendarItem is a write operation: the reference id needs its ChangeKey.
    let (_, _, d) = call_as(&e, "alice@example.test", &format!(r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:CancelCalendarItem><t:ReferenceItemId Id="{mine}"/></t:CancelCalendarItem></m:Items></m:CreateItem>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorChangeKeyRequiredForWriteOperations"]);
    let theirs = listing(&e, "bob@example.test", "calendar").await.remove(0).0;
    let theirs_ck = key(&e, "bob@example.test", &theirs).await;
    let (_, _, d) = call_as(&e, "bob@example.test", &cancel("SendOnly", &theirs, &theirs_ck)).await;
    assert_eq!(codes(&d), vec!["ErrorCalendarIsNotOrganizer"]);
    let msg = listing(&e, "bob@example.test", "inbox").await.remove(0).0;
    let msg_ck = key(&e, "bob@example.test", &msg).await;
    let (_, _, d) = call_as(&e, "bob@example.test", &cancel("SendOnly", &msg, &msg_ck)).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidItemForOperationCancelItem"]);
    // SaveOnly keeps the cancellation as a draft: nothing is sent.
    let mine_ck = key(&e, "alice@example.test", &mine).await;
    let (_, text, d) = call_as(&e, "alice@example.test", &cancel("SaveOnly", &mine, &mine_ck)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert_eq!(listing(&e, "alice@example.test", "drafts").await[0].1, "IPM.Schedule.Meeting.Canceled");
    assert!(listing(&e, "alice@example.test", "calendar").await.is_empty());
    assert_eq!(listing(&e, "alice@example.test", "deleteditems").await.iter().filter(|i| i.1.starts_with("IPM.Appointment")).count(), 1);
    // SendAndSaveCopy reaches the attendee, whose copy of the meeting is cancelled.
    call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendOnlyToAll""#, "Second", 4, 10, &attendee("RequiredAttendees", "bob@example.test"))).await;
    let mine = listing(&e, "alice@example.test", "calendar").await.remove(0).0;
    let mine_ck = key(&e, "alice@example.test", &mine).await;
    let (_, text, d) = call_as(&e, "alice@example.test", &cancel("SendAndSaveCopy", &mine, &mine_ck)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert!(listing(&e, "bob@example.test", "inbox").await.iter().any(|i| i.1 == "IPM.Schedule.Meeting.Canceled" && i.2 == "Canceled: Second"));
    assert_eq!(listing(&e, "alice@example.test", "sentitems").await.iter().filter(|i| i.1 == "IPM.Schedule.Meeting.Canceled").count(), 1);
}

#[tokio::test]
async fn editing_one_occurrence_sends_a_request_for_that_occurrence_only() {
    let e = world().await;
    let (s, en) = when(3, 10);
    let day = &s[..10];
    let series = format!(
        r#"<m:CreateItem MessageDisposition="SaveOnly" SendMeetingInvitations="SendToAllAndSaveCopy"><m:SavedItemFolderId><t:DistinguishedFolderId Id="calendar"/></m:SavedItemFolderId><m:Items><t:CalendarItem><t:Subject>Daily</t:Subject><t:Start>{s}</t:Start><t:End>{en}</t:End>{}<t:Recurrence><t:DailyRecurrence><t:Interval>1</t:Interval></t:DailyRecurrence><t:NumberedRecurrence><t:StartDate>{day}</t:StartDate><t:NumberOfOccurrences>5</t:NumberOfOccurrences></t:NumberedRecurrence></t:Recurrence></t:CalendarItem></m:Items></m:CreateItem>"#,
        attendee("RequiredAttendees", "bob@example.test")
    );
    let (_, text, d) = call_as(&e, "alice@example.test", &series).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let mine = listing(&e, "alice@example.test", "calendar").await.remove(0).0;
    assert_eq!(listing(&e, "bob@example.test", "inbox").await.len(), 1);
    let upd = format!(
        r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" SendMeetingInvitationsOrCancellations="SendToAllAndSaveCopy"><m:ItemChanges><t:ItemChange><t:OccurrenceItemId RecurringMasterId="{mine}" InstanceIndex="3"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:Subject"/><t:CalendarItem><t:Subject>Daily (this one)</t:Subject></t:CalendarItem></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#
    );
    let (_, text, d) = call_as(&e, "alice@example.test", &upd).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    // The series itself is unchanged apart from the exception and the raised sequence.
    let (_, _, d) = call_as(&e, "alice@example.test", &get(&mine)).await;
    let cal = first(&d, "CalendarItem");
    assert_eq!(text_of(cal, "Subject"), "Daily");
    assert_eq!(text_of(cal, "AppointmentSequenceNumber"), "1");
    assert_eq!(first(first(cal, "ModifiedOccurrences"), "Occurrence").t_text("OriginalStart").map(|t| &t[..10]), Some(&*(Utc::now() + Duration::days(5)).format("%Y-%m-%d").to_string()));
    // Bob got the request of that occurrence, besides the one of the series.
    let inbox = listing(&e, "bob@example.test", "inbox").await;
    let sub = inbox.iter().find(|i| i.2 == "Daily (this one)").unwrap_or_else(|| panic!("{inbox:?}"));
    let (_, _, d) = call_as(&e, "bob@example.test", &get(&sub.0)).await;
    assert_eq!(text_of(first(&d, "MeetingRequest"), "IsRecurring"), "true");
    // Bob's calendar now has the modified occurrence in the series.
    let bobs = listing(&e, "bob@example.test", "calendar").await.remove(0).0;
    let (_, _, d) = call_as(&e, "bob@example.test", &get(&bobs)).await;
    assert_eq!(all_n(&d, "Occurrence"), 1);
}

fn all_n(d: &crate::xml::Node, name: &str) -> usize {
    fn walk(n: &crate::xml::Node, name: &str, c: &mut usize) {
        if n.name == name {
            *c += 1;
        }
        n.children.iter().for_each(|x| walk(x, name, c));
    }
    let mut c = 0;
    walk(d, name, &mut c);
    c
}

#[tokio::test]
async fn a_request_offers_the_answers_and_is_not_yet_responded_to() {
    let e = world().await;
    call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendOnlyToAll""#, "Plan", 3, 10, &attendee("RequiredAttendees", "bob@example.test"))).await;
    let req = listing(&e, "bob@example.test", "inbox").await.remove(0).0;
    let (_, _, d) = call_as(&e, "bob@example.test", &get(&req)).await;
    let objects: Vec<&str> = first(&d, "ResponseObjects").children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(objects, ["AcceptItem", "TentativelyAcceptItem", "DeclineItem", "ProposeNewTime", "ReplyToItem", "ReplyAllToItem", "ForwardItem"]);
    assert_eq!(text_of(first(&d, "MeetingRequest"), "ResponseType"), "NoResponseReceived");
}

fn get_default(id: &str) -> String {
    format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)
}

#[tokio::test]
async fn a_request_read_with_the_default_shape_has_the_meeting_request_members() {
    let e = world().await;
    call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendOnlyToAll""#, "Plan", 3, 10, &attendee("RequiredAttendees", "bob@example.test"))).await;
    let req = listing(&e, "bob@example.test", "inbox").await.remove(0).0;
    let (_, text, d) = call_as(&e, "bob@example.test", &get_default(&req)).await;
    let m = first(&d, "MeetingRequest");
    let names: Vec<&str> = m.children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "ItemId", "Subject", "Sensitivity", "ResponseObjects", "HasAttachments", "IsAssociated", "ToRecipients", "IsRead", "AssociatedCalendarItemId", "IsDelegated",
            "IsOutOfDate", "HasBeenProcessed", "ResponseType", "MeetingRequestType", "IntendedFreeBusyStatus", "Start", "End", "Organizer", "RequiredAttendees",
            "ConflictingMeetingCount", "AdjacentMeetingCount"
        ],
        "{text}"
    );
    assert!(first(m, "AssociatedCalendarItemId").attr("ChangeKey").is_some());
    let attendees: Vec<(String, String)> = first(m, "RequiredAttendees").children.iter().map(|a| (text_of(a, "EmailAddress"), text_of(a, "ResponseType"))).collect();
    assert_eq!(attendees, [("alice@example.test".to_owned(), "Unknown".to_owned()), ("bob@example.test".to_owned(), "Unknown".to_owned())]);
    assert_eq!(text_of(m, "ConflictingMeetingCount"), "0");
    assert_eq!(text_of(m, "AdjacentMeetingCount"), "0");
}

#[tokio::test]
async fn a_delivered_message_names_who_received_it_after_reply_to() {
    let e = world().await;
    call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendOnlyToAll""#, "Plan", 3, 10, &attendee("RequiredAttendees", "bob@example.test"))).await;
    let req = listing(&e, "bob@example.test", "inbox").await.remove(0).0;
    let (_, _, d) = call_as(&e, "bob@example.test", &get(&req)).await;
    let m = first(&d, "MeetingRequest");
    let names: Vec<&str> = m.children.iter().map(|c| c.name.as_str()).collect();
    let at = |n: &str| names.iter().position(|x| *x == n).unwrap();
    assert!(at("IsRead") < at("IsResponseRequested") && at("IsResponseRequested") < at("ReceivedBy") && at("ReceivedBy") < at("ReceivedRepresenting"));
    assert!(at("ReceivedRepresenting") < at("AssociatedCalendarItemId"));
    assert_eq!(text_of(first(m, "ReceivedBy"), "EmailAddress"), "bob@example.test");
    assert!(names.contains(&"ReminderIsSet") && names.contains(&"UID") && names.contains(&"IsOrganizer"));
}

#[tokio::test]
async fn overlapping_and_adjacent_appointments_are_counted_on_the_request() {
    // An item ending where the meeting starts is adjacent, one overlapping conflicts.
    let e = world().await;
    let (s, _) = when(3, 10);
    let other = |subject: &str, from: &str, to: &str| {
        format!(r#"<m:CreateItem SendMeetingInvitations="SendToNone"><m:SavedItemFolderId><t:DistinguishedFolderId Id="calendar"/></m:SavedItemFolderId><m:Items><t:CalendarItem><t:Subject>{subject}</t:Subject><t:Start>{from}</t:Start><t:End>{to}</t:End></t:CalendarItem></m:Items></m:CreateItem>"#)
    };
    let day = &s[..11];
    call_as(&e, "bob@example.test", &other("Before", &format!("{day}09:00:00Z"), &format!("{day}10:00:00Z"))).await;
    call_as(&e, "bob@example.test", &other("Overlap", &format!("{day}10:30:00Z"), &format!("{day}11:30:00Z"))).await;
    call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendOnlyToAll""#, "Plan", 3, 10, &attendee("RequiredAttendees", "bob@example.test"))).await;
    let req = listing(&e, "bob@example.test", "inbox").await.remove(0).0;
    let (_, _, d) = call_as(&e, "bob@example.test", &get_default(&req)).await;
    let m = first(&d, "MeetingRequest");
    assert_eq!(text_of(m, "ConflictingMeetingCount"), "1");
    assert_eq!(text_of(m, "AdjacentMeetingCount"), "1");
}

/// Lab: a meeting message keeps the organizer's body in its own format (a text body stays text, a cancellation carries the
/// body of the calendar item), and the answer to a meeting reports the Location of the meeting it answers.
#[tokio::test]
async fn meeting_messages_keep_the_organizers_body_and_a_response_the_location() {
    let e = world().await;
    let (s, en) = when(5, 11);
    let item = |subject: &str| {
        format!(
            r#"<m:CreateItem MessageDisposition="SaveOnly" SendMeetingInvitations="SendToAllAndSaveCopy"><m:SavedItemFolderId><t:DistinguishedFolderId Id="calendar"/></m:SavedItemFolderId><m:Items><t:CalendarItem><t:Subject>{subject}</t:Subject><t:Body BodyType="Text">agenda</t:Body><t:Start>{s}</t:Start><t:End>{en}</t:End><t:Location>Room Z</t:Location>{}</t:CalendarItem></m:Items></m:CreateItem>"#,
            attendee("RequiredAttendees", "bob@example.test")
        )
    };
    call_as(&e, "alice@example.test", &item("Body check")).await;
    let req = listing(&e, "bob@example.test", "inbox").await.into_iter().find(|i| i.2 == "Body check").unwrap().0;
    let (_, _, d) = call_as(&e, "bob@example.test", &get(&req)).await;
    let m = first(&d, "MeetingRequest");
    assert_eq!(first(m, "Body").attr("BodyType"), Some("Text"));
    assert_eq!(text_of(m, "Body"), "agenda");
    // The answer: Location of the meeting.
    call_as(&e, "bob@example.test", &respond("AcceptItem", "SendAndSaveCopy", &req, "")).await;
    let resp = listing(&e, "alice@example.test", "inbox").await.into_iter().find(|i| i.1 == "IPM.Schedule.Meeting.Resp.Pos").unwrap().0;
    let (_, _, d) = call_as(&e, "alice@example.test", &get(&resp)).await;
    let m = first(&d, "MeetingResponse");
    assert_eq!(text_of(m, "Location"), "Room Z");
    assert_eq!(first(m, "Body").attr("BodyType"), Some("Text"));
    // The cancellation without NewBodyContent carries the item's body.
    call_as(&e, "alice@example.test", &item("Cancel check")).await;
    let mine = listing(&e, "alice@example.test", "calendar").await.into_iter().find(|i| i.2 == "Cancel check").unwrap().0;
    let (_, _, d) = call_as(&e, "alice@example.test", &get(&mine)).await;
    let ck = first(&d, "ItemId").attr("ChangeKey").unwrap().to_owned();
    call_as(&e, "alice@example.test", &format!(r#"<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:Items><t:CancelCalendarItem><t:ReferenceItemId Id="{mine}" ChangeKey="{ck}"/></t:CancelCalendarItem></m:Items></m:CreateItem>"#)).await;
    let can = listing(&e, "bob@example.test", "inbox").await.into_iter().find(|i| i.1 == "IPM.Schedule.Meeting.Canceled").unwrap().0;
    let (_, _, d) = call_as(&e, "bob@example.test", &get(&can)).await;
    let m = first(&d, "MeetingCancellation");
    assert_eq!(first(m, "Body").attr("BodyType"), Some("Text"));
    assert_eq!(text_of(m, "Body"), "agenda");
}

// ------------------------------------------------------------------ importance and times

#[tokio::test]
async fn importance_of_a_meeting_goes_to_the_request_and_updates() {
    let e = world().await;
    let (s, en) = when(3, 10);
    let people = attendee("RequiredAttendees", "bob@example.test");
    let body = format!(
        r#"<m:CreateItem MessageDisposition="SaveOnly" SendMeetingInvitations="SendToAllAndSaveCopy"><m:SavedItemFolderId><t:DistinguishedFolderId Id="calendar"/></m:SavedItemFolderId><m:Items><t:CalendarItem><t:Subject>Imp</t:Subject><t:Importance>High</t:Importance><t:Start>{s}</t:Start><t:End>{en}</t:End>{people}</t:CalendarItem></m:Items></m:CreateItem>"#
    );
    let (_, text, d) = call_as(&e, "alice@example.test", &body).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let mine = listing(&e, "alice@example.test", "calendar").await.remove(0).0;
    let (_, _, d) = call_as(&e, "alice@example.test", &get(&mine)).await;
    assert_eq!(text_of(first(&d, "CalendarItem"), "Importance"), "High");
    let inbox = listing(&e, "bob@example.test", "inbox").await;
    let (_, _, d) = call_as(&e, "bob@example.test", &get(&inbox[0].0)).await;
    assert_eq!(text_of(first(&d, "MeetingRequest"), "Importance"), "High");
    let cal = listing(&e, "bob@example.test", "calendar").await.remove(0).0;
    let (_, _, d) = call_as(&e, "bob@example.test", &get(&cal)).await;
    assert_eq!(text_of(first(&d, "CalendarItem"), "Importance"), "High");
    // An update changes it; the item keeps the other fields.
    let upd = format!(
        r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" SendMeetingInvitationsOrCancellations="SendOnlyToAll"><m:ItemChanges><t:ItemChange><t:ItemId Id="{mine}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:Importance"/><t:CalendarItem><t:Importance>Low</t:Importance></t:CalendarItem></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#
    );
    let (_, text, d) = call_as(&e, "alice@example.test", &upd).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let (_, _, d) = call_as(&e, "alice@example.test", &get(&mine)).await;
    assert_eq!(text_of(first(&d, "CalendarItem"), "Importance"), "Low");
    assert_eq!(text_of(first(&d, "CalendarItem"), "Subject"), "Imp");
    // The reply of the attendee is normal.
    let inbox = listing(&e, "bob@example.test", "inbox").await;
    let req = inbox.iter().find(|i| i.1 == "IPM.Schedule.Meeting.Request").unwrap();
    let (_, text, d) = call_as(&e, "bob@example.test", &respond("AcceptItem", "SendAndSaveCopy", &req.0, "")).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let back = listing(&e, "alice@example.test", "inbox").await;
    let resp = back.iter().find(|i| i.1.starts_with("IPM.Schedule.Meeting.Resp")).expect("response");
    let (_, _, d) = call_as(&e, "alice@example.test", &get(&resp.0)).await;
    assert_eq!(text_of(first(&d, "MeetingResponse"), "Importance"), "Normal");
    // The cancellation carries the importance of the meeting.
    let (_, _, d) = call_as(&e, "alice@example.test", &format!(r#"<m:DeleteItem DeleteType="MoveToDeletedItems" SendMeetingCancellations="SendToAllAndSaveCopy"><m:ItemIds><t:ItemId Id="{mine}"/></m:ItemIds></m:DeleteItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let inbox = listing(&e, "bob@example.test", "inbox").await;
    let cancel = inbox.iter().find(|i| i.1 == "IPM.Schedule.Meeting.Canceled").expect("cancellation");
    let (_, _, d) = call_as(&e, "bob@example.test", &get(&cancel.0)).await;
    assert_eq!(text_of(first(&d, "MeetingCancellation"), "Importance"), "Low");
}

#[tokio::test]
async fn the_ics_of_an_appointment_has_its_modified_time_and_priority() {
    use base64::Engine as _;
    let e = world().await;
    let (s, en) = when(4, 9);
    let body = format!(
        r#"<m:CreateItem SendMeetingInvitations="SendToNone"><m:SavedItemFolderId><t:DistinguishedFolderId Id="calendar"/></m:SavedItemFolderId><m:Items><t:CalendarItem><t:Subject>Ics</t:Subject><t:Importance>High</t:Importance><t:Start>{s}</t:Start><t:End>{en}</t:End></t:CalendarItem></m:Items></m:CreateItem>"#
    );
    let (_, text, d) = call_as(&e, "alice@example.test", &body).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let id = listing(&e, "alice@example.test", "calendar").await.remove(0).0;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let item = e.state.store.items(alice.id, e.state.store.folder_by_role(alice.id, FolderRole::Calendar).await.unwrap().id).await.unwrap().remove(0);
    let pinned = 1_700_000_000_000;
    e.state.store.set_item_times(alice.id, item.id, Some(pinned), Some(pinned)).await.unwrap();
    let req = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:IncludeMimeContent>true</t:IncludeMimeContent></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    let (_, text, d) = call_as(&e, "alice@example.test", &req).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let ics = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(first(&d, "MimeContent").trimmed()).unwrap()).unwrap();
    // The modified time is the DTSTAMP when no critical-change time applies (CalendarItemBase.LastModifiedTime).
    assert!(ics.contains("DTSTAMP:20231114T221320Z"), "{ics}");
    assert!(ics.contains("PRIORITY:1"), "{ics}");
}

/// PidTagConversationIndex (0x0071) of an item, base64.
async fn conv_index(e: &Env, user: &str, id: &str) -> String {
    let body = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:ExtendedFieldURI PropertyTag="0x71" PropertyType="Binary"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    let (_, text, d) = call_as(e, user, &body).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    first(&d, "Value").trimmed().to_owned()
}

// A meeting request, its copy in Sent Items, the attendee's calendar item and the cancellation carry the
// organizer's calendar item's PidTagConversationIndex (lab: `Ad2K...`); an answer appends one child block to it.
#[tokio::test]
async fn meeting_messages_carry_the_calendar_items_conversation_index() {
    use base64::{Engine, engine::general_purpose::STANDARD as B64};
    let e = world().await;
    call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendToAllAndSaveCopy""#, "Plan", 3, 10, &attendee("RequiredAttendees", "bob@example.test"))).await;
    let mine = listing(&e, "alice@example.test", "calendar").await.remove(0).0;
    let index = conv_index(&e, "alice@example.test", &mine).await;
    let raw = B64.decode(&index).unwrap();
    assert_eq!(raw.len(), 22, "{index}");
    assert!(index.starts_with("Ad"), "the store's own form: {index}");
    let sent = listing(&e, "alice@example.test", "sentitems").await.remove(0).0;
    assert_eq!(conv_index(&e, "alice@example.test", &sent).await, index);
    let req = listing(&e, "bob@example.test", "inbox").await.remove(0).0;
    assert_eq!(conv_index(&e, "bob@example.test", &req).await, index);
    let theirs = listing(&e, "bob@example.test", "calendar").await.remove(0).0;
    assert_eq!(conv_index(&e, "bob@example.test", &theirs).await, index);
    // The answer: the same 22 bytes and one child block, in the sent copy and as delivered.
    call_as(&e, "bob@example.test", &respond("AcceptItem", "SendAndSaveCopy", &req, "")).await;
    for (user, folder) in [("bob@example.test", "sentitems"), ("alice@example.test", "inbox")] {
        let m = listing(&e, user, folder).await.into_iter().find(|i| i.1 == "IPM.Schedule.Meeting.Resp.Pos").expect("response");
        let r = B64.decode(conv_index(&e, user, &m.0).await).unwrap();
        assert_eq!(r.len(), 27, "{user} {folder}");
        assert_eq!(r[..22], raw[..]);
    }
    // The cancellation.
    call_as(&e, "alice@example.test", &format!(r#"<m:DeleteItem DeleteType="MoveToDeletedItems" SendMeetingCancellations="SendToAllAndSaveCopy"><m:ItemIds><t:ItemId Id="{mine}"/></m:ItemIds></m:DeleteItem>"#)).await;
    for (user, folder) in [("alice@example.test", "sentitems"), ("bob@example.test", "inbox")] {
        let m = listing(&e, user, folder).await.into_iter().find(|i| i.1 == "IPM.Schedule.Meeting.Canceled").expect("cancellation");
        assert_eq!(conv_index(&e, user, &m.0).await, index, "{user} {folder}");
    }
}

#[tokio::test]
async fn change_highlights_come_only_when_asked_for() {
    let e = world().await;
    let (_, text, d) = call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendToAllAndSaveCopy""#, "Plan", 3, 10, &attendee("RequiredAttendees", "bob@example.test"))).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let inbox = listing(&e, "bob@example.test", "inbox").await;
    let (_, all, _) = call_as(&e, "bob@example.test", &get(&inbox[0].0)).await;
    assert!(!all.contains("ChangeHighlights"), "{all}");
    assert!(all.contains("InternetMessageHeaders"), "a delivered message lists its headers in AllProperties: {all}");
    let ask = format!(
        r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="meetingRequest:ChangeHighlights"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{}"/></m:ItemIds></m:GetItem>"#,
        inbox[0].0
    );
    let (_, text, d) = call_as(&e, "bob@example.test", &ask).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let h = first(&d, "ChangeHighlights");
    assert_eq!(text_of(h, "HasLocationChanged"), "false");
    assert_eq!(text_of(h, "HasStartTimeChanged"), "false");
    assert_eq!(text_of(h, "HasEndTimeChanged"), "false");
}

/// A counter proposal shows on the organizer's attendee: ResponseType, LastResponseTime, ProposedStart / ProposedEnd.
#[tokio::test]
async fn a_counter_proposal_shows_on_the_organizers_attendee() {
    let e = world().await;
    call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendOnlyToAll""#, "Plan", 3, 10, &attendee("RequiredAttendees", "bob@example.test"))).await;
    let req = listing(&e, "bob@example.test", "inbox").await.remove(0).0;
    let body = format!(r#"<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:Items><t:TentativelyAcceptItem><t:ReferenceItemId Id="{req}"/><t:ProposedStart>2026-12-20T09:00:00Z</t:ProposedStart><t:ProposedEnd>2026-12-20T10:00:00Z</t:ProposedEnd></t:TentativelyAcceptItem></m:Items></m:CreateItem>"#);
    let (_, text, d) = call_as(&e, "bob@example.test", &body).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let mine = listing(&e, "alice@example.test", "calendar").await.remove(0).0;
    let (_, _, d) = call_as(&e, "alice@example.test", &get(&mine)).await;
    let att = first(first(&d, "RequiredAttendees"), "Attendee");
    assert_eq!(text_of(att, "ResponseType"), "Tentative");
    assert!(!text_of(att, "LastResponseTime").is_empty());
    assert!(text_of(att, "ProposedStart").starts_with("2026-12-20T09:00:00"), "{text}");
    assert!(text_of(att, "ProposedEnd").starts_with("2026-12-20T10:00:00"));
}

/// A response sent without a copy (`SendOnly`) is kept in Recoverable Items\Purges under a hold, and nowhere else.
#[tokio::test]
async fn a_hold_keeps_a_meeting_response_sent_without_a_copy() {
    let e = world().await;
    let st = &e.state.store;
    let bob = st.account_by_address("bob@example.test").await.unwrap().unwrap().id;
    st.set_attr(bob, ex_store::quota::attrs::LITIGATION_HOLD, "true", ex_store::Source::Local).await.unwrap();
    call_as(&e, "alice@example.test", &create(r#"SendMeetingInvitations="SendOnlyToAll""#, "Plan", 3, 10, &attendee("RequiredAttendees", "bob@example.test"))).await;
    let item = listing(&e, "bob@example.test", "calendar").await.remove(0).0;
    let (_, text, d) = call_as(&e, "bob@example.test", &respond("DeclineItem", "SendOnly", &item, "no")).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let kept = st.dumpster_items(bob, ex_store::DumpsterFolder::Purges).await.unwrap();
    assert_eq!(kept.iter().filter(|i| i.item.item_class == "IPM.Schedule.Meeting.Resp.Neg").count(), 1, "{kept:?}");
    assert!(listing(&e, "bob@example.test", "sentitems").await.is_empty());
}
