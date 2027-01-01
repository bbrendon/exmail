//! Shared mailboxes, delegates, rooms and availability through SOAP.

use crate::tests::{Env, all, call_as, codes, env, first};
use chrono::{TimeZone as _, Utc};
use ex_pim::{BusyStatus, CalendarItem, Recurrence, RecurrencePattern, RecurrenceRange, Weekday};
use ex_store::{AccountKind, Flags, FolderRole, NewGroup, Source, Trustee, folder_rights as fr, mailbox_rights};

struct World {
    e: Env,
    help: ex_store::Account,
    alice: ex_store::Account,
}

async fn world() -> World {
    let e = env().await;
    let st = &e.state.store;
    let alice = st.account_by_address("alice@example.test").await.unwrap().unwrap();
    let help = st.create_account_kind("help@example.test", "Help Desk", AccountKind::Shared, None).await.unwrap();
    st.create_account("carol@example.test", "Carol", Some(&ex_auth::hash_password("secret"))).await.unwrap();
    World { e, help, alice }
}

async fn put(e: &Env, account: i64, role: FolderRole, subject: &str) -> ex_store::Item {
    let f = e.state.store.folder_by_role(account, role).await.unwrap();
    let raw = format!("From: x@elsewhere.test\r\nTo: help@example.test\r\nSubject: {subject}\r\nMessage-ID: <{subject}@x>\r\n\r\nbody\r\n");
    e.state.store.append_message(account, f.id, raw.as_bytes(), Flags(0), &[], None).await.unwrap()
}

fn shared_inbox(addr: &str) -> String {
    format!(r#"<t:DistinguishedFolderId Id="inbox"><t:Mailbox><t:EmailAddress>{addr}</t:EmailAddress></t:Mailbox></t:DistinguishedFolderId>"#)
}

fn get_folder(addr: &str) -> String {
    format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="folder:EffectiveRights"/></t:AdditionalProperties></m:FolderShape><m:FolderIds>{}</m:FolderIds></m:GetFolder>"#, shared_inbox(addr))
}

fn find_items(addr: &str) -> String {
    format!(r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ParentFolderIds>{}</m:ParentFolderIds></m:FindItem>"#, shared_inbox(addr))
}

fn create_msg(addr: &str, subject: &str) -> String {
    format!(
        r#"<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId>{}</m:SavedItemFolderId><m:Items><t:Message><t:Subject>{subject}</t:Subject><t:ToRecipients><t:Mailbox><t:EmailAddress>x@elsewhere.test</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>"#,
        shared_inbox(addr)
    )
}

#[tokio::test]
async fn full_access_covers_every_operation_and_others_are_denied() {
    let w = world().await;
    let st = &w.e.state.store;
    let m = put(&w.e, w.help.id, FolderRole::Inbox, "Ticket 1").await;
    st.grant_mailbox_rights(w.help.id, Trustee::Account(st.account_by_address("bob@example.test").await.unwrap().unwrap().id), mailbox_rights::FULL_ACCESS, None).await.unwrap();

    // bob: FullAccess reads the folder, lists and reads items, creates and deletes.
    let (_, _, d) = call_as(&w.e, "bob@example.test", &get_folder("help@example.test")).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let fid = first(&d, "FolderId").attr("Id").unwrap().to_owned();
    // The EffectiveRights of a FullAccess holder are all set.
    assert_eq!(first(&d, "CreateContents").trimmed(), "true");
    let (_, _, d) = call_as(&w.e, "bob@example.test", &find_items("help@example.test")).await;
    assert_eq!(crate::tests::subjects(&d), vec!["Ticket 1"]);
    let item_id = crate::ids::encode_item(&crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid("help@example.test"), address: "help@example.test".into(), smtp_based: false }, m.id);
    let (_, _, d) = call_as(&w.e, "bob@example.test", &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{item_id}"/></m:ItemIds></m:GetItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    // The folder id from bob's answer works as is (it carries help's mailbox GUID).
    let (_, _, d) = call_as(&w.e, "bob@example.test", &format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds><t:FolderId Id="{fid}"/></m:FolderIds></m:GetFolder>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let (_, _, d) = call_as(&w.e, "bob@example.test", &create_msg("help@example.test", "Reply draft")).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert_eq!(st.items(w.help.id, st.folder_by_role(w.help.id, FolderRole::Inbox).await.unwrap().id).await.unwrap().len(), 2);

    // carol has no right at all.
    for body in [get_folder("help@example.test"), find_items("help@example.test"), create_msg("help@example.test", "x")] {
        let (_, _, d) = call_as(&w.e, "carol@example.test", &body).await;
        assert_eq!(codes(&d), vec!["ErrorAccessDenied"], "{d:?}");
    }
    let (_, _, d) = call_as(&w.e, "carol@example.test", &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{item_id}"/></m:ItemIds></m:GetItem>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"]);
    // A mailbox that does not exist.
    let (_, _, d) = call_as(&w.e, "carol@example.test", &get_folder("nobody@example.test")).await;
    assert_eq!(codes(&d), vec!["ErrorNonExistentMailbox"]);
}

#[tokio::test]
async fn folder_rights_through_a_group_are_checked_per_operation() {
    let w = world().await;
    let st = &w.e.state.store;
    let carol = st.account_by_address("carol@example.test").await.unwrap().unwrap();
    let readers = st.create_group(NewGroup { name: "readers".into(), address: None, display_name: "Readers".into(), filter: None, include_kinds: None, room_list: false, source: Source::Local, ad_dn: None, ..Default::default() }).await.unwrap();
    st.add_group_member(readers.id, ex_store::Member::Account(carol.id), Source::Local).await.unwrap();
    put(&w.e, w.help.id, FolderRole::Inbox, "Ticket 1").await;
    put(&w.e, w.help.id, FolderRole::Drafts, "Secret draft").await;
    let inbox = st.folder_by_role(w.help.id, FolderRole::Inbox).await.unwrap();
    // Reviewer: visible and read, nothing else.
    st.set_folder_ace(inbox.id, Trustee::Group(readers.id), fr::ROLE_REVIEWER).await.unwrap();

    let (_, _, d) = call_as(&w.e, "carol@example.test", &get_folder("help@example.test")).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert_eq!(first(&d, "CreateContents").trimmed(), "false");
    assert_eq!(first(&d, "Read").trimmed(), "true");
    let (_, _, d) = call_as(&w.e, "carol@example.test", &find_items("help@example.test")).await;
    assert_eq!(crate::tests::subjects(&d), vec!["Ticket 1"]);
    // Create needs the Create right.
    let (_, _, d) = call_as(&w.e, "carol@example.test", &create_msg("help@example.test", "Nope")).await;
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"]);
    // Another folder of the mailbox has no entry for the group.
    let (_, _, d) = call_as(
        &w.e,
        "carol@example.test",
        r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="drafts"><t:Mailbox><t:EmailAddress>help@example.test</t:EmailAddress></t:Mailbox></t:DistinguishedFolderId></m:ParentFolderIds></m:FindItem>"#,
    )
    .await;
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"]);
    // Raise the group to Author: create works now, deleting other people's items still does not.
    st.set_folder_ace(inbox.id, Trustee::Group(readers.id), fr::ROLE_AUTHOR).await.unwrap();
    let (_, _, d) = call_as(&w.e, "carol@example.test", &create_msg("help@example.test", "Now allowed")).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let first_item = st.items(w.help.id, inbox.id).await.unwrap().into_iter().find(|i| i.subject == "Ticket 1").unwrap();
    let id = crate::ids::encode_item(&crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid("help@example.test"), address: "help@example.test".into(), smtp_based: false }, first_item.id);
    let (_, _, d) = call_as(&w.e, "carol@example.test", &format!(r#"<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:DeleteItem>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"]);
}

#[tokio::test]
async fn delegates_are_added_listed_updated_and_removed() {
    let w = world().await;
    let st = &w.e.state.store;
    let add = r#"<m:AddDelegate><m:Mailbox><t:EmailAddress>alice@example.test</t:EmailAddress></m:Mailbox><m:DelegateUsers><t:DelegateUser><t:UserId><t:PrimarySmtpAddress>bob@example.test</t:PrimarySmtpAddress></t:UserId><t:DelegatePermissions><t:CalendarFolderPermissionLevel>Editor</t:CalendarFolderPermissionLevel><t:InboxFolderPermissionLevel>Reviewer</t:InboxFolderPermissionLevel></t:DelegatePermissions><t:ReceiveCopiesOfMeetingMessages>true</t:ReceiveCopiesOfMeetingMessages><t:ViewPrivateItems>true</t:ViewPrivateItems></t:DelegateUser></m:DelegateUsers><m:DeliverMeetingRequests>DelegatesAndMe</m:DeliverMeetingRequests></m:AddDelegate>"#;
    // Only the owner (or a FullAccess holder) manages delegates.
    let (_, _, d) = call_as(&w.e, "bob@example.test", add).await;
    assert_eq!(first(&d, "AddDelegateResponse").attr("ResponseClass"), Some("Error"));
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"]);
    let (_, _, d) = call_as(&w.e, "alice@example.test", add).await;
    assert_eq!(codes(&d), vec!["NoError", "NoError"], "{d:?}");
    // Adding twice.
    let (_, _, d) = call_as(&w.e, "alice@example.test", add).await;
    assert!(codes(&d).contains(&"ErrorDelegateAlreadyExists".to_owned()), "{d:?}");

    let get = r#"<m:GetDelegate IncludePermissions="true"><m:Mailbox><t:EmailAddress>alice@example.test</t:EmailAddress></m:Mailbox></m:GetDelegate>"#;
    let (_, _, d) = call_as(&w.e, "alice@example.test", get).await;
    let du = first(&d, "DelegateUser");
    assert_eq!(du.t("UserId").unwrap().t_text("PrimarySmtpAddress"), Some("bob@example.test"));
    let perms = du.t("DelegatePermissions").unwrap();
    assert_eq!(perms.t_text("CalendarFolderPermissionLevel"), Some("Editor"));
    assert_eq!(perms.t_text("InboxFolderPermissionLevel"), Some("Reviewer"));
    assert_eq!(du.t_text("ReceiveCopiesOfMeetingMessages"), Some("true"));
    assert_eq!(du.t_text("ViewPrivateItems"), Some("true"));
    assert_eq!(first(&d, "DeliverMeetingRequests").trimmed(), "DelegatesAndMe");

    // The folder permissions are real ACL entries: bob reads alice's inbox and writes her calendar.
    let alice_cal = st.folder_by_role(w.alice.id, FolderRole::Calendar).await.unwrap();
    let bob = st.account_by_address("bob@example.test").await.unwrap().unwrap();
    let acl = st.folder_acl(alice_cal.id).await.unwrap();
    let ace = acl.iter().find(|a| a.trustee == Trustee::Account(bob.id)).unwrap();
    assert_eq!(ace.rights & !(fr::FREE_BUSY_SIMPLE | fr::FREE_BUSY_DETAILED), fr::ROLE_EDITOR);
    let (_, _, d) = call_as(&w.e, "bob@example.test", &find_items("alice@example.test")).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let (_, _, d) = call_as(&w.e, "bob@example.test", &create_msg("alice@example.test", "Not allowed in inbox")).await;
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"]);

    // Copies of meeting messages need Editor on the Calendar.
    let upd = r#"<m:UpdateDelegate><m:Mailbox><t:EmailAddress>alice@example.test</t:EmailAddress></m:Mailbox><m:DelegateUsers><t:DelegateUser><t:UserId><t:PrimarySmtpAddress>bob@example.test</t:PrimarySmtpAddress></t:UserId><t:DelegatePermissions><t:CalendarFolderPermissionLevel>Reviewer</t:CalendarFolderPermissionLevel></t:DelegatePermissions></t:DelegateUser></m:DelegateUsers></m:UpdateDelegate>"#;
    let (_, _, d) = call_as(&w.e, "alice@example.test", upd).await;
    assert_eq!(codes(&d), vec!["NoError", "ErrorDelegateValidationFailed"], "{d:?}");

    let rm = r#"<m:RemoveDelegate><m:Mailbox><t:EmailAddress>alice@example.test</t:EmailAddress></m:Mailbox><m:UserIds><t:UserId><t:PrimarySmtpAddress>bob@example.test</t:PrimarySmtpAddress></t:UserId></m:UserIds></m:RemoveDelegate>"#;
    let (_, _, d) = call_as(&w.e, "alice@example.test", rm).await;
    assert_eq!(codes(&d), vec!["NoError", "NoError"], "{d:?}");
    let (_, _, d) = call_as(&w.e, "bob@example.test", &find_items("alice@example.test")).await;
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"]);
    let (_, _, d) = call_as(&w.e, "alice@example.test", get).await;
    assert!(all(&d, "DelegateUser").is_empty());
    // Removing again.
    let (_, _, d) = call_as(&w.e, "alice@example.test", rm).await;
    assert!(codes(&d).contains(&"ErrorNotDelegate".to_owned()));
}

async fn rooms(w: &World) -> (ex_store::Account, ex_store::Group) {
    let st = &w.e.state.store;
    let room = st.create_account_kind("room1@example.test", "Boardroom", AccountKind::Room, None).await.unwrap();
    let list = st.create_group(NewGroup { name: "hq-rooms".into(), address: Some("hq-rooms@example.test".into()), display_name: "HQ Rooms".into(), filter: None, include_kinds: None, room_list: true, source: Source::Local, ad_dn: None, ..Default::default() }).await.unwrap();
    st.add_group_member(list.id, ex_store::Member::Account(room.id), Source::Local).await.unwrap();
    (room, list)
}

#[tokio::test]
async fn room_lists_and_rooms() {
    let w = world().await;
    rooms(&w).await;
    let (_, _, d) = call_as(&w.e, "bob@example.test", "<m:GetRoomLists/>").await;
    assert_eq!(first(&d, "GetRoomListsResponse").attr("ResponseClass"), Some("Success"));
    let a = first(&d, "Address");
    assert_eq!(a.t_text("Name"), Some("HQ Rooms"));
    assert_eq!(a.t_text("EmailAddress"), Some("hq-rooms@example.test"));
    assert_eq!(a.t_text("RoutingType"), Some("SMTP"));
    assert_eq!(a.t_text("MailboxType"), Some("PublicDL"));
    let (_, _, d) = call_as(&w.e, "bob@example.test", r#"<m:GetRooms><m:RoomList><t:EmailAddress>hq-rooms@example.test</t:EmailAddress></m:RoomList></m:GetRooms>"#).await;
    let room = first(&d, "Room");
    let id = room.t("Id").unwrap();
    assert_eq!((id.t_text("Name"), id.t_text("EmailAddress"), id.t_text("MailboxType")), (Some("Boardroom"), Some("room1@example.test"), Some("Mailbox")));
    // Not a room list.
    let (_, _, d) = call_as(&w.e, "bob@example.test", r#"<m:GetRooms><m:RoomList><t:EmailAddress>bob@example.test</t:EmailAddress></m:RoomList></m:GetRooms>"#).await;
    assert_eq!(first(&d, "GetRoomsResponse").attr("ResponseClass"), Some("Error"));
    assert_eq!(codes(&d), vec!["ErrorNameResolutionNoResults"]);
}

#[tokio::test]
async fn resolve_names_and_expand_dl_over_the_directory() {
    let w = world().await;
    let (_room, list) = rooms(&w).await;
    let st = &w.e.state.store;
    let bob = st.account_by_address("bob@example.test").await.unwrap().unwrap();
    st.add_group_member(list.id, ex_store::Member::Account(bob.id), Source::Local).await.unwrap();
    let rn = |q: &str| format!(r#"<m:ResolveNames ReturnFullContactData="false" SearchScope="ActiveDirectory"><m:UnresolvedEntry>{q}</m:UnresolvedEntry></m:ResolveNames>"#);
    let (_, _, d) = call_as(&w.e, "bob@example.test", &rn("board")).await;
    let mb = first(&d, "Mailbox");
    assert_eq!((mb.t_text("EmailAddress"), mb.t_text("MailboxType")), (Some("room1@example.test"), Some("Mailbox")));
    let (_, _, d) = call_as(&w.e, "bob@example.test", &rn("hq")).await;
    assert_eq!(first(&d, "MailboxType").trimmed(), "PublicDL");
    // Several matches are a plain success with all of them.
    let (_, _, d) = call_as(&w.e, "bob@example.test", &rn("bo")).await;
    assert_eq!(first(&d, "ResolveNamesResponseMessage").attr("ResponseClass"), Some("Success"));
    assert_eq!(all(&d, "Resolution").len(), 2);
    // ExpandDL: members (one level), sorted by name.
    let (_, _, d) = call_as(&w.e, "bob@example.test", r#"<m:ExpandDL><m:Mailbox><t:EmailAddress>hq-rooms@example.test</t:EmailAddress></m:Mailbox></m:ExpandDL>"#).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let names: Vec<_> = all(&d, "Name").iter().map(|n| n.trimmed().to_owned()).collect();
    assert_eq!(names, vec!["Boardroom", "Bob"]);
    assert_eq!(first(&d, "DLExpansion").attr("TotalItemsInView"), Some("2"));
    let (_, _, d) = call_as(&w.e, "bob@example.test", r#"<m:ExpandDL><m:Mailbox><t:EmailAddress>bob@example.test</t:EmailAddress></m:Mailbox></m:ExpandDL>"#).await;
    assert_eq!(codes(&d), vec!["ErrorNameResolutionNoResults"]);
}

fn seed_series(zone: &str) -> CalendarItem {
    // Weekly on Wednesday 09:00-10:00 Berlin time from 2030-03-20 (DST starts on 2030-03-31).
    let start = chrono_tz_berlin_local(2030, 3, 20, 9);
    CalendarItem {
        uid: "series-1@example.test".into(),
        subject: "Weekly sync".into(),
        start: Some(start),
        end: Some(start + chrono::Duration::hours(1)),
        busy: BusyStatus::Busy,
        timezone: Some(zone.into()),
        recurrence: Some(Recurrence { pattern: RecurrencePattern::Weekly { days: vec![Weekday::Wednesday] }, interval: 1, range: RecurrenceRange::NoEnd, first_day_of_week: None }),
        ..Default::default()
    }
}

fn chrono_tz_berlin_local(y: i32, m: u32, d: u32, h: u32) -> chrono::DateTime<Utc> {
    // 2030-03-20 is before the change (CET, UTC+1).
    Utc.with_ymd_and_hms(y, m, d, h - 1, 0, 0).unwrap()
}

#[tokio::test]
async fn room_availability_expands_a_recurring_meeting_across_dst() {
    let w = world().await;
    let (room, _) = rooms(&w).await;
    let st = &w.e.state.store;
    let cal = st.folder_by_role(room.id, FolderRole::Calendar).await.unwrap();
    let c = seed_series("Europe/Berlin");
    st.create_item(room.id, cal.id, ex_store::NewItem { item_class: "IPM.Appointment".into(), subject: c.subject.clone(), props: c.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    // Window in UTC (no DST in the request zone): Wed 2030-03-27 and Wed 2030-04-03, hourly slots.
    let req = |view: &str| {
        format!(
            r#"<m:GetUserAvailability><t:TimeZone><t:Bias>0</t:Bias><t:StandardTime><t:Bias>0</t:Bias><t:Time>00:00:00</t:Time><t:DayOrder>0</t:DayOrder><t:Month>0</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:StandardTime><t:DaylightTime><t:Bias>0</t:Bias><t:Time>00:00:00</t:Time><t:DayOrder>0</t:DayOrder><t:Month>0</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:DaylightTime></t:TimeZone><m:MailboxDataArray><t:MailboxData><t:Email><t:Address>room1@example.test</t:Address></t:Email><t:AttendeeType>Room</t:AttendeeType></t:MailboxData></m:MailboxDataArray><t:FreeBusyViewOptions><t:TimeWindow><t:StartTime>2030-03-27T00:00:00</t:StartTime><t:EndTime>2030-04-04T00:00:00</t:EndTime></t:TimeWindow><t:MergedFreeBusyIntervalInMinutes>60</t:MergedFreeBusyIntervalInMinutes><t:RequestedView>{view}</t:RequestedView></t:FreeBusyViewOptions></m:GetUserAvailability>"#
        )
    };
    let (_, _, d) = call_as(&w.e, "bob@example.test", &req("DetailedMerged")).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    // Rooms give everybody limited details: a Detailed view with subject and location.
    assert_eq!(first(&d, "FreeBusyViewType").trimmed(), "DetailedMerged");
    let ev = all(&d, "CalendarEvent");
    assert_eq!(ev.len(), 2);
    // 09:00 Berlin: 08:00Z before the change (27 March), 07:00Z after it (3 April).
    assert_eq!(ev[0].t_text("StartTime"), Some("2030-03-27T08:00:00"));
    assert_eq!(ev[1].t_text("StartTime"), Some("2030-04-03T07:00:00"));
    let det = ev[0].t("CalendarEventDetails").unwrap();
    assert_eq!((det.t_text("Subject"), det.t_text("IsRecurring"), det.t_text("IsException")), (Some("Weekly sync"), Some("true"), Some("false")));
    let merged = first(&d, "MergedFreeBusy").trimmed().to_owned();
    // 8 days of 24 hourly slots; busy at 08:00 on day 0 and 07:00 on day 7.
    assert_eq!(merged.len(), 8 * 24);
    let busy: Vec<usize> = merged.char_indices().filter(|(_, c)| *c == '2').map(|(i, _)| i).collect();
    assert_eq!(busy, vec![8, 7 * 24 + 7]);
}

#[tokio::test]
async fn availability_follows_the_requesters_permission() {
    let w = world().await;
    let st = &w.e.state.store;
    let cal = st.folder_by_role(w.alice.id, FolderRole::Calendar).await.unwrap();
    let c = CalendarItem { subject: "Dentist".into(), start: Some(Utc.with_ymd_and_hms(2030, 5, 1, 9, 0, 0).unwrap()), end: Some(Utc.with_ymd_and_hms(2030, 5, 1, 10, 0, 0).unwrap()), sensitivity: ex_pim::Sensitivity::Private, ..Default::default() };
    st.create_item(w.alice.id, cal.id, ex_store::NewItem { item_class: "IPM.Appointment".into(), subject: c.subject.clone(), props: c.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    let bob = st.account_by_address("bob@example.test").await.unwrap().unwrap();
    let body = r#"<m:GetUserAvailability><t:TimeZone><t:Bias>0</t:Bias><t:StandardTime><t:Bias>0</t:Bias><t:Time>00:00:00</t:Time><t:DayOrder>0</t:DayOrder><t:Month>0</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:StandardTime><t:DaylightTime><t:Bias>0</t:Bias><t:Time>00:00:00</t:Time><t:DayOrder>0</t:DayOrder><t:Month>0</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:DaylightTime></t:TimeZone><m:MailboxDataArray><t:MailboxData><t:Email><t:Address>alice@example.test</t:Address></t:Email><t:AttendeeType>Required</t:AttendeeType></t:MailboxData></m:MailboxDataArray><t:FreeBusyViewOptions><t:TimeWindow><t:StartTime>2030-05-01T00:00:00</t:StartTime><t:EndTime>2030-05-02T00:00:00</t:EndTime></t:TimeWindow><t:MergedFreeBusyIntervalInMinutes>60</t:MergedFreeBusyIntervalInMinutes><t:RequestedView>Detailed</t:RequestedView></t:FreeBusyViewOptions></m:GetUserAvailability>"#;
    // No entry: the calendar's free/busy fallback gives the simple view (no details).
    let (_, _, d) = call_as(&w.e, "bob@example.test", body).await;
    assert_eq!(first(&d, "FreeBusyViewType").trimmed(), "FreeBusy");
    assert!(all(&d, "CalendarEventDetails").is_empty());
    // Free/busy detailed: details, but a private item shows only IsPrivate.
    st.set_folder_ace(cal.id, Trustee::Account(bob.id), fr::FREE_BUSY_SIMPLE | fr::FREE_BUSY_DETAILED).await.unwrap();
    let (_, _, d) = call_as(&w.e, "bob@example.test", body).await;
    assert_eq!(first(&d, "FreeBusyViewType").trimmed(), "Detailed");
    let det = first(&d, "CalendarEventDetails");
    assert_eq!(det.t_text("IsPrivate"), Some("true"));
    assert!(det.t("Subject").is_none());
    // The owner sees the subject.
    let (_, _, d) = call_as(&w.e, "alice@example.test", body).await;
    assert_eq!(first(&d, "CalendarEventDetails").t_text("Subject"), Some("Dentist"));
    // No access at all: an explicit ACE without free/busy rights.
    st.set_folder_ace(cal.id, Trustee::Account(bob.id), fr::VISIBLE).await.unwrap();
    st.set_folder_ace(cal.id, Trustee::Default, fr::VISIBLE).await.unwrap();
    let (_, _, d) = call_as(&w.e, "bob@example.test", body).await;
    assert_eq!(codes(&d), vec!["ErrorNoFreeBusyAccess"]);
}

// ------------------------------------------------------------------ calendar fidelity

fn berlin_series_with_exceptions() -> CalendarItem {
    let mut c = seed_series("Europe/Berlin");
    c.subject = "Weekly sync".into();
    // The 27 March occurrence (08:00Z) moves to 10:00Z with a new subject; the one on 10 April is deleted.
    c.exceptions.push(ex_pim::CalendarException {
        original_start: Some(Utc.with_ymd_and_hms(2030, 3, 27, 8, 0, 0).unwrap()),
        start: Some(Utc.with_ymd_and_hms(2030, 3, 27, 10, 0, 0).unwrap()),
        end: Some(Utc.with_ymd_and_hms(2030, 3, 27, 11, 0, 0).unwrap()),
        subject: "Moved sync".into(),
        busy: BusyStatus::Busy,
        ..Default::default()
    });
    c.deleted_occurrences.push(Utc.with_ymd_and_hms(2030, 4, 10, 7, 0, 0).unwrap());
    c
}

async fn seed_calendar(w: &World, c: &CalendarItem) -> ex_store::Item {
    let st = &w.e.state.store;
    let cal = st.folder_by_role(w.alice.id, FolderRole::Calendar).await.unwrap();
    st.create_item(w.alice.id, cal.id, ex_store::NewItem { item_class: "IPM.Appointment".into(), subject: c.subject.clone(), props: c.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap()
}

const VIEW: &str = r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:CalendarView StartDate="2030-03-18T00:00:00Z" EndDate="2030-04-15T00:00:00Z"/><m:ParentFolderIds><t:DistinguishedFolderId Id="calendar"/></m:ParentFolderIds></m:FindItem>"#;

#[tokio::test]
async fn calendar_view_lists_occurrences_with_exceptions_and_deletions() {
    let w = world().await;
    seed_calendar(&w, &berlin_series_with_exceptions()).await;
    let (_, _, d) = call_as(&w.e, "alice@example.test", VIEW).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    let items = all(&d, "CalendarItem");
    // 20 March, the moved 27 March, 3 April; the 10 April one is deleted.
    let starts: Vec<_> = items.iter().map(|i| i.t_text("Start").unwrap().to_owned()).collect();
    assert_eq!(starts, vec!["2030-03-20T08:00:00Z", "2030-03-27T10:00:00Z", "2030-04-03T07:00:00Z"]);
    let kinds: Vec<_> = items.iter().map(|i| i.t_text("CalendarItemType").unwrap().to_owned()).collect();
    assert_eq!(kinds, vec!["Occurrence", "Exception", "Occurrence"]);
    assert_eq!(items[1].t_text("Subject"), Some("Moved sync"));
    // Every occurrence has its own id, and none carries the recurrence pattern.
    let ids: Vec<_> = items.iter().map(|i| i.t("ItemId").unwrap().attr("Id").unwrap().to_owned()).collect();
    assert!(ids[0] != ids[1] && ids[1] != ids[2] && ids[0] != ids[2]);
    assert!(items.iter().all(|i| i.t("Recurrence").is_none()));
    // An occurrence id resolves back to that occurrence.
    let (_, _, d) = call_as(&w.e, "alice@example.test", &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{}"/></m:ItemIds></m:GetItem>"#, ids[2])).await;
    assert_eq!(first(&d, "Start").trimmed(), "2030-04-03T07:00:00Z");
    assert_eq!(first(&d, "CalendarItemType").trimmed(), "Occurrence");
    // A narrower window only has the occurrences inside it.
    let (_, _, d) = call_as(&w.e, "alice@example.test", &VIEW.replace("2030-03-18", "2030-03-26").replace("2030-04-15", "2030-03-29")).await;
    assert_eq!(all(&d, "CalendarItem").len(), 1);
}

#[tokio::test]
async fn series_master_shows_occurrence_lists_and_time_zone_definition() {
    let w = world().await;
    let m = seed_calendar(&w, &berlin_series_with_exceptions()).await;
    let id = crate::ids::encode_item(&crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid("alice@example.test"), address: "alice@example.test".into(), smtp_based: false }, m.id);
    let get = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="calendar:StartTimeZone"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    let (_, _, d) = call_as(&w.e, "alice@example.test", &get).await;
    assert_eq!(first(&d, "CalendarItemType").trimmed(), "RecurringMaster");
    let modified = first(&d, "ModifiedOccurrences");
    let occ = first(modified, "Occurrence");
    assert_eq!(occ.t_text("Start"), Some("2030-03-27T10:00:00Z"));
    assert_eq!(occ.t_text("OriginalStart"), Some("2030-03-27T08:00:00Z"));
    assert_eq!(first(first(&d, "DeletedOccurrences"), "Start").trimmed(), "2030-04-10T07:00:00Z");
    assert_eq!(first(first(&d, "FirstOccurrence"), "Start").trimmed(), "2030-03-20T08:00:00Z");
    // Time zone definition: Windows id, display name, standard and daylight periods and their transitions.
    let tz = first(&d, "StartTimeZone");
    assert_eq!((tz.attr("Id"), tz.attr("Name")), (Some("W. Europe Standard Time"), Some("(UTC+01:00) Amsterdam, Berlin, Bern, Rome, Stockholm, Vienna")));
    let periods = all(tz, "Period");
    assert_eq!(periods.iter().map(|p| (p.attr("Id").unwrap(), p.attr("Bias").unwrap())).collect::<Vec<_>>(), vec![("Std", "-PT1H"), ("Dlt/1", "-PT2H")]);
    let to_dlt = first(tz, "RecurringDayTransition");
    assert_eq!((to_dlt.t_text("Month"), to_dlt.t_text("DayOfWeek"), to_dlt.t_text("Occurrence"), to_dlt.t_text("TimeOffset")), (Some("3"), Some("Sunday"), Some("-1"), Some("PT2H")));
    assert_eq!(first(tz, "Transitions").t("Transition").unwrap().t("To").unwrap().attr("Kind"), Some("Group"));

    // OccurrenceItemId by index: the second one is the exception; deleting it removes it from the series.
    let by_index = |i: u32| format!(r#"<t:OccurrenceItemId RecurringMasterId="{id}" InstanceIndex="{i}"/>"#);
    let (_, _, d) = call_as(&w.e, "alice@example.test", &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ItemIds>{}</m:ItemIds></m:GetItem>"#, by_index(2))).await;
    assert_eq!(first(&d, "CalendarItemType").trimmed(), "Exception");
    let (_, _, d) = call_as(&w.e, "alice@example.test", &format!(r#"<m:DeleteItem DeleteType="HardDelete" SendMeetingCancellations="SendToNone"><m:ItemIds>{}</m:ItemIds></m:DeleteItem>"#, by_index(2))).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    let (_, _, d) = call_as(&w.e, "alice@example.test", &get).await;
    assert!(all(&d, "ModifiedOccurrences").is_empty());
    assert_eq!(all(&d, "DeletedOccurrence").len(), 2);
    // An index past the end of a finite series.
    let (_, _, d) = call_as(&w.e, "alice@example.test", &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ItemIds><t:OccurrenceItemId RecurringMasterId="{id}" InstanceIndex="0"/></m:ItemIds></m:GetItem>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorCalendarOccurrenceIndexIsOutOfRecurrenceRange"]);
}

#[tokio::test]
async fn time_zones_are_accepted_by_id_or_by_definition() {
    let w = world().await;
    let create = |tz: &str| {
        format!(
            r#"<m:CreateItem SendMeetingInvitations="SendToNone"><m:Items><t:CalendarItem><t:Subject>Zoned</t:Subject><t:Start>2030-07-01T08:00:00Z</t:Start><t:End>2030-07-01T09:00:00Z</t:End>{tz}</t:CalendarItem></m:Items></m:CreateItem>"#
        )
    };
    let (_, _, d) = call_as(&w.e, "alice@example.test", &create(r#"<t:StartTimeZone Id="Pacific Standard Time"/><t:EndTimeZone Id="Eastern Standard Time"/>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    let st = &w.e.state.store;
    let cal = st.folder_by_role(w.alice.id, FolderRole::Calendar).await.unwrap();
    let c = CalendarItem::from_props(&st.items(w.alice.id, cal.id).await.unwrap()[0].props);
    assert_eq!((c.timezone.as_deref(), c.end_timezone.as_deref()), (Some("Pacific Standard Time"), Some("Eastern Standard Time")));
    // A definition without a database name keeps its rules.
    let custom = r#"<t:StartTimeZone Id="Custom Plus Seven" Name="Seven"><t:Periods><t:Period Bias="-PT7H30M" Name="Standard" Id="Std"/></t:Periods><t:TransitionsGroups><t:TransitionsGroup Id="0"><t:Transition><t:To Kind="Period">Std</t:To></t:Transition></t:TransitionsGroup></t:TransitionsGroups><t:Transitions><t:Transition><t:To Kind="Group">0</t:To></t:Transition></t:Transitions></t:StartTimeZone>"#;
    let (_, _, d) = call_as(&w.e, "alice@example.test", &create(custom)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let got = st.items(w.alice.id, cal.id).await.unwrap().into_iter().map(|i| CalendarItem::from_props(&i.props)).find(|c| c.timezone.as_deref() == Some("Custom Plus Seven")).expect("custom zone kept");
    assert_eq!(got.time_zone_rules.unwrap().rules[0].bias, -450);
}

#[tokio::test]
async fn tasks_are_t_task_items_and_contacts_have_photos_and_attachments() {
    let w = world().await;
    let (_, _, d) = call_as(
        &w.e,
        "alice@example.test",
        r#"<m:CreateItem><m:SavedItemFolderId><t:DistinguishedFolderId Id="tasks"/></m:SavedItemFolderId><m:Items><t:Task><t:Subject>File taxes</t:Subject><t:Importance>High</t:Importance><t:DueDate>2030-04-15T00:00:00Z</t:DueDate><t:StartDate>2030-04-01T00:00:00Z</t:StartDate><t:Status>InProgress</t:Status><t:PercentComplete>40</t:PercentComplete></t:Task></m:Items></m:CreateItem>"#,
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    let id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    let get = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    let (_, _, d) = call_as(&w.e, "alice@example.test", &get).await;
    let t = first(&d, "Task");
    assert_eq!(t.t_text("Subject"), Some("File taxes"));
    assert_eq!((t.t_text("Status"), t.t_text("StatusDescription"), t.t_text("PercentComplete"), t.t_text("IsComplete")), (Some("InProgress"), Some("In Progress"), Some("40"), Some("false")));
    assert_eq!((t.t_text("DueDate"), t.t_text("StartDate")), (Some("2030-04-15T00:00:00Z"), Some("2030-04-01T00:00:00Z")));
    // Completing it.
    let upd = format!(r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="task:IsComplete"/><t:Task><t:IsComplete>true</t:IsComplete></t:Task></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#);
    let (_, _, d) = call_as(&w.e, "alice@example.test", &upd).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidPropertySet"], "{d:?}");
    assert_eq!(first(&d, "MessageXml").t("FieldURI").and_then(|f| f.attr("FieldURI")), Some("task:IsComplete"));
    let upd = upd.replace("task:IsComplete", "task:Status").replace("<t:IsComplete>true</t:IsComplete>", "<t:Status>Completed</t:Status>");
    let (_, _, d) = call_as(&w.e, "alice@example.test", &upd).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    let (_, _, d) = call_as(&w.e, "alice@example.test", &get).await;
    let t = first(&d, "Task");
    assert_eq!((t.t_text("Status"), t.t_text("PercentComplete"), t.t_text("IsComplete")), (Some("Completed"), Some("100"), Some("true")));
    assert!(t.t_text("CompleteDate").is_some());

    // A contact photo is an attachment flagged IsContactPhoto.
    let (_, _, d) = call_as(&w.e, "alice@example.test", r#"<m:CreateItem><m:Items><t:Contact><t:GivenName>Ann</t:GivenName><t:Surname>Photo</t:Surname></t:Contact></m:Items></m:CreateItem>"#).await;
    let cid = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    let png = base64_png();
    let (_, _, d) = call_as(&w.e, "alice@example.test", &format!(r#"<m:CreateAttachment><m:ParentItemId Id="{cid}"/><m:Attachments><t:FileAttachment><t:Name>ContactPicture.png</t:Name><t:IsContactPhoto>true</t:IsContactPhoto><t:Content>{png}</t:Content></t:FileAttachment></m:Attachments></m:CreateAttachment>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    let att_id = first(&d, "AttachmentId").attr("Id").unwrap().to_owned();
    // What MAPI had written for HasPicture does not outlive a change of the photo made here.
    let store = &w.e.state.store;
    let acct = store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let folder = store.folder_by_role(acct, ex_store::FolderRole::Contacts).await.unwrap().id;
    let row = store.items(acct, folder).await.unwrap().iter().find(|i| i.subject.contains("Photo")).unwrap().id;
    let key = ex_store::NamedPropKey::Lid { guid: uuid::Uuid::from_u128(0x0006_2004_0000_0000_c000_0000_0000_0046), lid: 0x8015 };
    let has = store.named_property_ids(acct, &[key], true).await.unwrap()[0].unwrap();
    let written = ex_store::PropBlob { tag: (u32::from(has) << 16) | 0x000B, value: vec![1] };
    store.update_message(acct, row, ex_store::MessageUpdate { overlay_set: vec![written], ..Default::default() }).await.unwrap();
    let (_, _, d) = call_as(&w.e, "alice@example.test", &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{cid}"/></m:ItemIds></m:GetItem>"#)).await;
    assert_eq!(first(&d, "HasAttachments").trimmed(), "true");
    assert_eq!(first(&d, "IsContactPhoto").trimmed(), "true");
    assert_eq!(first(&d, "HasPicture").trimmed(), "true");
    let (_, _, d) = call_as(&w.e, "alice@example.test", &format!(r#"<m:GetAttachment><m:AttachmentIds><t:AttachmentId Id="{att_id}"/></m:AttachmentIds></m:GetAttachment>"#)).await;
    assert_eq!(first(&d, "Content").trimmed(), png);
    assert_eq!(first(&d, "ContentType").trimmed(), "image/png");
    let (_, _, d) = call_as(&w.e, "alice@example.test", &format!(r#"<m:DeleteAttachment><m:AttachmentIds><t:AttachmentId Id="{att_id}"/></m:AttachmentIds></m:DeleteAttachment>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    let (_, _, d) = call_as(&w.e, "alice@example.test", &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{cid}"/></m:ItemIds></m:GetItem>"#)).await;
    assert_eq!(first(&d, "HasAttachments").trimmed(), "false");
    assert!(store.item_overlay(acct, row).await.unwrap().iter().all(|p| p.tag >> 16 != u32::from(has)));
}

fn base64_png() -> String {
    // The 8-byte PNG signature plus padding: enough for the type sniffing.
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode([0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0])
}

#[tokio::test]
async fn user_configuration_round_trip() {
    let w = world().await;
    let name = r#"<t:UserConfigurationName Name="Test.Config"><t:DistinguishedFolderId Id="calendar"/></t:UserConfigurationName>"#;
    let create = format!(
        r#"<m:CreateUserConfiguration><m:UserConfiguration>{name}<t:Dictionary><t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>color</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>Integer32</t:Type><t:Value>7</t:Value></t:DictionaryValue></t:DictionaryEntry></t:Dictionary><t:XmlData>PHg+PC94Pg==</t:XmlData></m:UserConfiguration></m:CreateUserConfiguration>"#
    );
    let (_, _, d) = call_as(&w.e, "alice@example.test", &create).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    let (_, _, d) = call_as(&w.e, "alice@example.test", &create).await;
    assert_eq!(codes(&d), vec!["ErrorItemSave"]);
    let get = r#"<m:GetUserConfiguration><m:UserConfigurationName Name="Test.Config"><t:DistinguishedFolderId Id="calendar"/></m:UserConfigurationName><m:UserConfigurationProperties>All</m:UserConfigurationProperties></m:GetUserConfiguration>"#;
    let (_, _, d) = call_as(&w.e, "alice@example.test", get).await;
    assert_eq!(first(first(&d, "DictionaryValue"), "Value").trimmed(), "7");
    assert_eq!(first(&d, "XmlData").trimmed(), "PHg+PC94Pg==");
    let upd = format!(
        r#"<m:UpdateUserConfiguration><m:UserConfiguration>{name}<t:Dictionary><t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>color</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>Integer32</t:Type><t:Value>9</t:Value></t:DictionaryValue></t:DictionaryEntry></t:Dictionary></m:UserConfiguration></m:UpdateUserConfiguration>"#
    );
    let (_, _, d) = call_as(&w.e, "alice@example.test", &upd).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let (_, _, d) = call_as(&w.e, "alice@example.test", get).await;
    assert_eq!(first(first(&d, "DictionaryValue"), "Value").trimmed(), "9");
    assert_eq!(all(&d, "DictionaryEntry").len(), 1);
    let del = r#"<m:DeleteUserConfiguration><m:UserConfigurationName Name="Test.Config"><t:DistinguishedFolderId Id="calendar"/></m:UserConfigurationName></m:DeleteUserConfiguration>"#;
    let (_, _, d) = call_as(&w.e, "alice@example.test", del).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let (_, _, d) = call_as(&w.e, "alice@example.test", get).await;
    assert_eq!(codes(&d), vec!["ErrorItemNotFound"]);
}

// ------------------------------------------------------------------ working hours

const BERLIN_HOURS: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?><Root xmlns=\"WorkingHours.xsd\"><WorkHoursVersion1><TimeZone><Bias>-60</Bias><Standard><Bias>0</Bias><ChangeDate><Time>03:00:00</Time><Date>0000/10/05</Date><DayOfWeek>0</DayOfWeek></ChangeDate></Standard><DaylightSavings><Bias>-60</Bias><ChangeDate><Time>02:00:00</Time><Date>0000/03/05</Date><DayOfWeek>0</DayOfWeek></ChangeDate></DaylightSavings><Name>W. Europe Standard Time</Name></TimeZone><TimeSlot><Start>09:00:00</Start><End>17:30:00</End></TimeSlot><WorkDays>Monday Tuesday Thursday</WorkDays></WorkHoursVersion1></Root>";

fn availability_of(who: &str) -> String {
    format!(
        r#"<m:GetUserAvailability><t:TimeZone><t:Bias>0</t:Bias><t:StandardTime><t:Bias>0</t:Bias><t:Time>00:00:00</t:Time><t:DayOrder>0</t:DayOrder><t:Month>0</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:StandardTime><t:DaylightTime><t:Bias>0</t:Bias><t:Time>00:00:00</t:Time><t:DayOrder>0</t:DayOrder><t:Month>0</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:DaylightTime></t:TimeZone><m:MailboxDataArray><t:MailboxData><t:Email><t:Address>{who}</t:Address></t:Email><t:AttendeeType>Required</t:AttendeeType></t:MailboxData></m:MailboxDataArray><t:FreeBusyViewOptions><t:TimeWindow><t:StartTime>2030-05-01T00:00:00</t:StartTime><t:EndTime>2030-05-02T00:00:00</t:EndTime></t:TimeWindow><t:MergedFreeBusyIntervalInMinutes>60</t:MergedFreeBusyIntervalInMinutes><t:RequestedView>FreeBusyMerged</t:RequestedView></t:FreeBusyViewOptions></m:GetUserAvailability>"#
    )
}

#[tokio::test]
async fn availability_returns_the_stored_working_hours_and_none_when_unset() {
    let w = world().await;
    let (_, text, d) = call_as(&w.e, "alice@example.test", &availability_of("alice@example.test")).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert!(all(&d, "WorkingHours").is_empty());
    let hours = ex_store::WorkingHours::parse_xml(BERLIN_HOURS.as_bytes()).unwrap();
    w.e.state.store.set_working_hours(w.alice.id, &hours).await.unwrap();
    // Also visible to another requester: it belongs to the free/busy view.
    let (_, _, d) = call_as(&w.e, "bob@example.test", &availability_of("alice@example.test")).await;
    let wh = first(&d, "WorkingHours");
    assert_eq!(first(wh, "Bias").trimmed(), "-60");
    let std = first(wh, "StandardTime");
    assert_eq!((std.t_text("Time"), std.t_text("DayOrder"), std.t_text("Month"), std.t_text("DayOfWeek")), (Some("03:00:00"), Some("5"), Some("10"), Some("Sunday")));
    assert_eq!(first(first(wh, "DaylightTime"), "Bias").trimmed(), "-60");
    let p = first(wh, "WorkingPeriod");
    assert_eq!((p.t_text("DayOfWeek"), p.t_text("StartTimeInMinutes"), p.t_text("EndTimeInMinutes")), (Some("Monday Tuesday Thursday"), Some("540"), Some("1050")));
}

#[tokio::test]
async fn work_hours_user_configuration_is_the_working_hours() {
    let w = world().await;
    let name = r#"<t:UserConfigurationName Name="WorkHours"><t:DistinguishedFolderId Id="calendar"/></t:UserConfigurationName>"#;
    let get = r#"<m:GetUserConfiguration><m:UserConfigurationName Name="WorkHours"><t:DistinguishedFolderId Id="calendar"/></m:UserConfigurationName><m:UserConfigurationProperties>XmlData</m:UserConfigurationProperties></m:GetUserConfiguration>"#;
    let (_, _, d) = call_as(&w.e, "alice@example.test", get).await;
    assert_eq!(codes(&d), vec!["ErrorItemNotFound"]);
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(BERLIN_HOURS);
    let create = format!(r#"<m:CreateUserConfiguration><m:UserConfiguration>{name}<t:XmlData>{b64}</t:XmlData></m:UserConfiguration></m:CreateUserConfiguration>"#);
    let (_, text, d) = call_as(&w.e, "alice@example.test", &create).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let stored = w.e.state.store.working_hours(w.alice.id).await.unwrap();
    assert_eq!((stored.start_minutes, stored.time_zone.name.as_str()), (540, "W. Europe Standard Time"));
    let (_, _, d) = call_as(&w.e, "alice@example.test", &create).await;
    assert_eq!(codes(&d), vec!["ErrorItemSave"]);
    let (_, _, d) = call_as(&w.e, "alice@example.test", get).await;
    let xml = base64::engine::general_purpose::STANDARD.decode(first(&d, "XmlData").trimmed()).unwrap();
    assert_eq!(ex_store::WorkingHours::parse_xml(&xml), Some(stored));
    // Update replaces the document; a document that is not working hours is refused.
    let later = BERLIN_HOURS.replace("09:00:00", "10:00:00");
    let upd = |x: &str| format!(r#"<m:UpdateUserConfiguration><m:UserConfiguration>{name}<t:XmlData>{}</t:XmlData></m:UserConfiguration></m:UpdateUserConfiguration>"#, base64::engine::general_purpose::STANDARD.encode(x));
    let (_, _, d) = call_as(&w.e, "alice@example.test", &upd(&later)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert_eq!(w.e.state.store.working_hours(w.alice.id).await.unwrap().start_minutes, 600);
    let (_, _, d) = call_as(&w.e, "alice@example.test", &upd("<x/>")).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidValueForProperty"]);
    let del = r#"<m:DeleteUserConfiguration><m:UserConfigurationName Name="WorkHours"><t:DistinguishedFolderId Id="calendar"/></m:UserConfigurationName></m:DeleteUserConfiguration>"#;
    let (_, _, d) = call_as(&w.e, "alice@example.test", del).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert!(w.e.state.store.working_hours(w.alice.id).await.unwrap().is_default);
}

#[tokio::test]
async fn new_calendar_items_get_a_default_reminder_and_local_times_use_their_zone() {
    let w = world().await;
    let body = r#"<m:CreateItem SendMeetingInvitations="SendToNone"><m:Items><t:CalendarItem><t:Subject>Local</t:Subject><t:Start>2027-11-29T09:00:00</t:Start><t:End>2027-11-29T10:00:00</t:End><t:StartTimeZone Id="W. Europe Standard Time"/><t:EndTimeZone Id="W. Europe Standard Time"/></t:CalendarItem></m:Items></m:CreateItem>"#;
    let (_, _, d) = call_as(&w.e, "alice@example.test", body).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    let st = &w.e.state.store;
    let cal = st.folder_by_role(w.alice.id, FolderRole::Calendar).await.unwrap();
    let c = CalendarItem::from_props(&st.items(w.alice.id, cal.id).await.unwrap()[0].props);
    assert_eq!(c.reminder_minutes, Some(15));
    assert_eq!(c.start, Some(chrono::Utc.with_ymd_and_hms(2027, 11, 29, 8, 0, 0).unwrap()));
}

#[tokio::test]
async fn update_item_on_an_occurrence_makes_a_modified_occurrence_not_a_series_change() {
    let w = world().await;
    let m = seed_calendar(&w, &berlin_series_with_exceptions()).await;
    let idc = crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid("alice@example.test"), address: "alice@example.test".into(), smtp_based: false };
    let id = crate::ids::encode_item(&idc, m.id);
    let view = |ids: &str| format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ItemIds>{ids}</m:ItemIds></m:GetItem>"#);
    // The third occurrence (3 April 07:00Z), named by its expanded id.
    let (_, _, d) = call_as(&w.e, "alice@example.test", VIEW).await;
    let occ_id = all(&d, "CalendarItem")[2].t("ItemId").unwrap().attr("Id").unwrap().to_owned();
    let update = |ids: &str| {
        format!(
            r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" SendMeetingInvitationsOrCancellations="SendToNone"><m:ItemChanges><t:ItemChange>{ids}<t:Updates>
            <t:SetItemField><t:FieldURI FieldURI="item:Subject"/><t:CalendarItem><t:Subject>Only this one</t:Subject></t:CalendarItem></t:SetItemField>
            <t:SetItemField><t:FieldURI FieldURI="calendar:Location"/><t:CalendarItem><t:Location>Room 9</t:Location></t:CalendarItem></t:SetItemField>
            <t:SetItemField><t:FieldURI FieldURI="calendar:Start"/><t:CalendarItem><t:Start>2030-04-03T09:00:00Z</t:Start></t:CalendarItem></t:SetItemField>
            <t:SetItemField><t:FieldURI FieldURI="calendar:End"/><t:CalendarItem><t:End>2030-04-03T10:00:00Z</t:End></t:CalendarItem></t:SetItemField>
            </t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#
        )
    };
    let (_, _, d) = call_as(&w.e, "alice@example.test", &update(&format!(r#"<t:ItemId Id="{occ_id}"/>"#))).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    // The response names the occurrence, not the series.
    assert_ne!(first(&d, "ItemId").attr("Id"), Some(id.as_str()));
    let stored = CalendarItem::from_props(&w.e.state.store.item(w.alice.id, m.id).await.unwrap().props);
    assert_eq!(stored.subject, "Weekly sync");
    assert_eq!(stored.start, berlin_series_with_exceptions().start);
    assert_eq!(stored.exceptions.len(), 2);
    let ex = stored.exceptions.iter().find(|e| e.original_start == Some(Utc.with_ymd_and_hms(2030, 4, 3, 7, 0, 0).unwrap())).expect("a new exception");
    assert_eq!((ex.subject.as_str(), ex.location.as_str(), ex.start, ex.end), ("Only this one", "Room 9", Some(Utc.with_ymd_and_hms(2030, 4, 3, 9, 0, 0).unwrap()), Some(Utc.with_ymd_and_hms(2030, 4, 3, 10, 0, 0).unwrap())));
    // The master lists it as modified occurrence, the occurrence id still finds it (by its original start).
    let (_, _, d) = call_as(&w.e, "alice@example.test", &view(&format!(r#"<t:ItemId Id="{id}"/>"#))).await;
    assert_eq!(all(first(&d, "ModifiedOccurrences"), "Occurrence").len(), 2);
    let (_, _, d) = call_as(&w.e, "alice@example.test", &view(&format!(r#"<t:ItemId Id="{occ_id}"/>"#))).await;
    assert_eq!((first(&d, "CalendarItemType").trimmed(), first(&d, "Subject").trimmed(), first(&d, "OriginalStart").trimmed()), ("Exception", "Only this one", "2030-04-03T07:00:00Z"));
    // A second update of the same occurrence replaces its exception, by OccurrenceItemId index (20 Mar, 27 Mar, 3 Apr).
    let by_index = |i: u32| format!(r#"<t:OccurrenceItemId RecurringMasterId="{id}" InstanceIndex="{i}"/>"#);
    let (_, _, d) = call_as(&w.e, "alice@example.test", &update(&by_index(3))).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    assert_eq!(CalendarItem::from_props(&w.e.state.store.item(w.alice.id, m.id).await.unwrap().props).exceptions.len(), 2);
    // Index 4 is the occurrence deleted on 10 April; index 0 names nothing.
    let (_, _, d) = call_as(&w.e, "alice@example.test", &view(&by_index(4))).await;
    assert_eq!(codes(&d), vec!["ErrorCalendarOccurrenceIsDeletedFromRecurrence"]);
    let (_, _, d) = call_as(&w.e, "alice@example.test", &update(&by_index(0))).await;
    assert_eq!(codes(&d), vec!["ErrorCalendarOccurrenceIndexIsOutOfRecurrenceRange"]);
}

// ------------------------------------------------------------------ user configurations are associated messages

fn uc_name(name: &str, folder: &str) -> String {
    format!(r#"<t:UserConfigurationName Name="{name}"><t:DistinguishedFolderId Id="{folder}"/></t:UserConfigurationName>"#)
}

fn uc_get(name: &str, folder: &str) -> String {
    format!(r#"<m:GetUserConfiguration><m:UserConfigurationName Name="{name}"><t:DistinguishedFolderId Id="{folder}"/></m:UserConfigurationName><m:UserConfigurationProperties>All</m:UserConfigurationProperties></m:GetUserConfiguration>"#)
}

async fn config_message(w: &World, class: &str, folder: ex_store::FolderRole) -> Option<ex_store::Item> {
    let st = &w.e.state.store;
    let f = st.folder_by_role(w.alice.id, folder).await.unwrap();
    st.items_filtered(w.alice.id, f.id, Some(true)).await.unwrap().into_iter().find(|i| i.item_class == class)
}

#[tokio::test]
async fn a_user_configuration_is_an_associated_message_with_the_exchange_dictionary_document() {
    let w = world().await;
    let entry = |ty: &str, k: &str, v: &str| format!(r#"<t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>{k}</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>{ty}</t:Type><t:Value>{v}</t:Value></t:DictionaryValue></t:DictionaryEntry>"#);
    let dict = format!(
        "{}{}{}{}{}",
        entry("Boolean", "b", "true"),
        entry("Integer32", "i", "-7"),
        entry("String", "s", "a&amp;b"),
        entry("DateTime", "d", "2024-05-06T07:08:09Z"),
        r#"<t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>arr</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>StringArray</t:Type><t:Value>x</t:Value><t:Value>yz</t:Value></t:DictionaryValue></t:DictionaryEntry>"#
    );
    let create = format!(r#"<m:CreateUserConfiguration><m:UserConfiguration>{}<t:Dictionary>{dict}</t:Dictionary><t:XmlData>PHg+PC94Pg==</t:XmlData><t:BinaryData>AQID</t:BinaryData></m:UserConfiguration></m:CreateUserConfiguration>"#, uc_name("Test.Fai", "inbox"));
    let (_, text, d) = call_as(&w.e, "alice@example.test", &create).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    // The message is in the folder, with every data type and the Exchange dictionary document.
    let msg = config_message(&w, "IPM.Configuration.Test.Fai", ex_store::FolderRole::Inbox).await.expect("the configuration message");
    let blobs = w.e.state.store.item_overlay(w.alice.id, msg.id).await.unwrap();
    let props = ex_mapi::pv::from_blobs(&blobs);
    assert!(matches!(props.get(&0x7C06), Some(ex_rules::props::PropValue::I32(7))), "{props:?}");
    let Some(ex_rules::props::PropValue::Binary(doc)) = props.get(&0x7C07) else { panic!("no dictionary stream: {props:?}") };
    let doc = String::from_utf8(doc.clone()).unwrap();
    assert!(doc.contains(r#"<Info version="Exchange.12""#), "{doc}");
    assert!(doc.contains(r#"<e k="18-b" v="3-True""#), "{doc}");
    assert!(doc.contains(r#"<e k="18-i" v="9--7""#), "{doc}");
    assert!(doc.contains(r#"v="18-a&amp;b""#), "{doc}");
    assert!(doc.contains(r#"<e k="18-arr" v="1-18-2-1-x-2-yz""#), "{doc}");
    assert!(matches!(props.get(&0x7C08), Some(ex_rules::props::PropValue::Binary(b)) if b == b"<x></x>"));
    assert!(matches!(props.get(&0x7C09), Some(ex_rules::props::PropValue::Binary(b)) if b == &[1, 2, 3]));
    // Reading gives back what was written, in every type.
    let (_, _, d) = call_as(&w.e, "alice@example.test", &uc_get("Test.Fai", "inbox")).await;
    let values: Vec<(String, String, String)> = all(&d, "DictionaryEntry").iter().map(|e| (first(first(e, "DictionaryKey"), "Value").trimmed().to_owned(), first(first(e, "DictionaryValue"), "Type").trimmed().to_owned(), first(first(e, "DictionaryValue"), "Value").trimmed().to_owned())).collect();
    assert!(values.contains(&("b".into(), "Boolean".into(), "true".into())), "{values:?}");
    assert!(values.contains(&("i".into(), "Integer32".into(), "-7".into())), "{values:?}");
    assert!(values.contains(&("s".into(), "String".into(), "a&b".into())), "{values:?}");
    assert!(values.contains(&("d".into(), "DateTime".into(), "2024-05-06T07:08:09Z".into())), "{values:?}");
    assert_eq!(first(&d, "BinaryData").trimmed(), "AQID");
    // Updating keeps the same message.
    let upd = format!(r#"<m:UpdateUserConfiguration><m:UserConfiguration>{}<t:XmlData>PHk+PC95Pg==</t:XmlData></m:UserConfiguration></m:UpdateUserConfiguration>"#, uc_name("Test.Fai", "inbox"));
    let (_, _, d) = call_as(&w.e, "alice@example.test", &upd).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let again = config_message(&w, "IPM.Configuration.Test.Fai", ex_store::FolderRole::Inbox).await.unwrap();
    assert_eq!(again.id, msg.id);
    let (_, _, d) = call_as(&w.e, "alice@example.test", &uc_get("Test.Fai", "inbox")).await;
    assert_eq!(first(&d, "XmlData").trimmed(), "PHk+PC95Pg==");
    assert_eq!(all(&d, "DictionaryEntry").len(), 5);
    let del = format!(r#"<m:DeleteUserConfiguration>{}</m:DeleteUserConfiguration>"#, uc_name("Test.Fai", "inbox").replace("t:UserConfigurationName", "m:UserConfigurationName"));
    let (_, _, d) = call_as(&w.e, "alice@example.test", &del).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert!(config_message(&w, "IPM.Configuration.Test.Fai", ex_store::FolderRole::Inbox).await.is_none());
}

/// The master category list is the configuration `CategoryList` of the Calendar folder, the message OWA writes with
/// its XML in `PidTagRoamingXmlStream`; EWS reads and writes that message.
#[tokio::test]
async fn category_list_is_the_message_owa_stores() {
    use base64::Engine as _;
    let w = world().await;
    let xml = br#"<?xml version="1.0"?><categories xmlns="CategoryList.xsd" default="Red"><category name="Red category" color="0" guid="{11111111-1111-1111-1111-111111111111}"/></categories>"#;
    let st = &w.e.state.store;
    let cal = st.folder_by_role(w.alice.id, ex_store::FolderRole::Calendar).await.unwrap();
    // The way ex-owa saves it: no datatypes property, only the XML stream.
    let blob = ex_mapi::pv::to_blob(0x7C08, &ex_rules::props::PropValue::Binary(xml.to_vec()));
    let made = st.create_message(w.alice.id, cal.id, ex_store::NewMessage { item_class: "IPM.Configuration.CategoryList".into(), associated: true, props: serde_json::json!({}), overlay: vec![blob], ..Default::default() }).await.unwrap();
    let (_, text, d) = call_as(&w.e, "alice@example.test", &uc_get("CategoryList", "calendar")).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    assert_eq!(base64::engine::general_purpose::STANDARD.decode(first(&d, "XmlData").trimmed()).unwrap(), xml);
    // Writing replaces the stream of the same message.
    let new_xml = br#"<categories xmlns="CategoryList.xsd"/>"#;
    let upd = format!(r#"<m:UpdateUserConfiguration><m:UserConfiguration>{}<t:XmlData>{}</t:XmlData></m:UserConfiguration></m:UpdateUserConfiguration>"#, uc_name("CategoryList", "calendar"), base64::engine::general_purpose::STANDARD.encode(new_xml));
    let (_, text, d) = call_as(&w.e, "alice@example.test", &upd).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let msg = config_message(&w, "IPM.Configuration.CategoryList", ex_store::FolderRole::Calendar).await.unwrap();
    assert_eq!(msg.id, made.id);
    let blobs = st.item_overlay(w.alice.id, msg.id).await.unwrap();
    assert!(matches!(ex_mapi::pv::from_blobs(&blobs).get(&0x7C08), Some(ex_rules::props::PropValue::Binary(b)) if b == new_xml));
    // The configuration has no dictionary: asking to update one is refused.
    let upd = format!(r#"<m:UpdateUserConfiguration><m:UserConfiguration>{}<t:Dictionary><t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>k</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>String</t:Type><t:Value>v</t:Value></t:DictionaryValue></t:DictionaryEntry></t:Dictionary></m:UserConfiguration></m:UpdateUserConfiguration>"#, uc_name("CategoryList", "calendar"));
    let (_, _, d) = call_as(&w.e, "alice@example.test", &upd).await;
    assert_eq!(codes(&d), vec!["ErrorItemSavePropertyError"]);
}

/// A configuration kept by an earlier version (the JSON setting) is read, and moves into a message when it is changed.
#[tokio::test]
async fn an_old_json_configuration_moves_into_its_message_on_update() {
    let w = world().await;
    let st = &w.e.state.store;
    let inbox = st.folder_by_role(w.alice.id, ex_store::FolderRole::Inbox).await.unwrap();
    let key = format!("userconfig.{}.Old.Cfg", inbox.id);
    let cfg = serde_json::json!({"dictionary": [{"key": {"type": "String", "values": ["k"]}, "value": {"type": "Integer32", "values": ["5"]}}], "xml": null, "binary": null, "rev": 1});
    st.set_config(w.alice.id, &key, Some(&cfg)).await.unwrap();
    let (_, _, d) = call_as(&w.e, "alice@example.test", &uc_get("Old.Cfg", "inbox")).await;
    assert_eq!(first(first(&d, "DictionaryValue"), "Value").trimmed(), "5");
    let upd = format!(r#"<m:UpdateUserConfiguration><m:UserConfiguration>{}<t:BinaryData>AQ==</t:BinaryData></m:UserConfiguration></m:UpdateUserConfiguration>"#, uc_name("Old.Cfg", "inbox"));
    let (_, _, d) = call_as(&w.e, "alice@example.test", &upd).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert!(config_message(&w, "IPM.Configuration.Old.Cfg", ex_store::FolderRole::Inbox).await.is_some());
    assert!(st.get_config(w.alice.id, &key).await.unwrap().is_none());
    let (_, _, d) = call_as(&w.e, "alice@example.test", &uc_get("Old.Cfg", "inbox")).await;
    assert_eq!(first(first(&d, "DictionaryValue"), "Value").trimmed(), "5");
    assert_eq!(first(&d, "BinaryData").trimmed(), "AQ==");
}

// ------------------------------------------------------------------ the flag of completed tasks

fn flag_of(d: &crate::xml::Node) -> (String, Option<String>) {
    let f = first(d, "Flag");
    (first(f, "FlagStatus").trimmed().to_owned(), f.t_text("CompleteDate").map(str::to_owned))
}

type TaskRow = (String, String, (String, Option<String>));

/// `(IsComplete, IsRecurring, (FlagStatus, CompleteDate))` of the tasks with a subject, and the response text.
async fn read_tasks(w: &World, subject: &str) -> (Vec<TaskRow>, String) {
    let find = format!(r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:Restriction><t:IsEqualTo><t:FieldURI FieldURI="item:Subject"/><t:FieldURIOrConstant><t:Constant Value="{subject}"/></t:FieldURIOrConstant></t:IsEqualTo></m:Restriction><m:ParentFolderIds><t:DistinguishedFolderId Id="tasks"/></m:ParentFolderIds></m:FindItem>"#);
    let (_, _, d) = call_as(&w.e, "alice@example.test", &find).await;
    let ids: String = all(&d, "ItemId").iter().map(|i| format!(r#"<t:ItemId Id="{}"/>"#, i.attr("Id").unwrap())).collect();
    let get = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Flag"/><t:FieldURI FieldURI="task:IsComplete"/><t:FieldURI FieldURI="task:IsRecurring"/></t:AdditionalProperties></m:ItemShape><m:ItemIds>{ids}</m:ItemIds></m:GetItem>"#);
    let (_, text, d) = call_as(&w.e, "alice@example.test", &get).await;
    let rows = all(&d, "Task").iter().map(|t| (first(t, "IsComplete").trimmed().to_owned(), first(t, "IsRecurring").trimmed().to_owned(), flag_of(t))).collect();
    (rows, text)
}

/// Lab: a task completed as a single one is `FlagStatus` Complete with its `CompleteDate`; the completed copy a recurring task
/// leaves behind (and the master that moves on) is NotFlagged (`Task.UpdateMaster` -> `SetStatusInternal` resets the flag).
#[tokio::test]
async fn completing_a_recurring_task_leaves_an_unflagged_copy() {
    let w = world().await;
    let make = |subject: &str, recurrence: &str| {
        format!(
            r#"<m:CreateItem><m:SavedItemFolderId><t:DistinguishedFolderId Id="tasks"/></m:SavedItemFolderId><m:Items><t:Task><t:Subject>{subject}</t:Subject><t:StartDate>2031-05-05T00:00:00Z</t:StartDate><t:DueDate>2031-05-05T00:00:00Z</t:DueDate>{recurrence}</t:Task></m:Items></m:CreateItem>"#
        )
    };
    let complete = |id: &str| format!(r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="task:Status"/><t:Task><t:Status>Completed</t:Status></t:Task></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#);
    // A single task.
    let (_, _, d) = call_as(&w.e, "alice@example.test", &make("single", "")).await;
    let id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    call_as(&w.e, "alice@example.test", &complete(&id)).await;
    let (rows, text) = read_tasks(&w, "single").await;
    assert_eq!(rows.len(), 1, "{text}");
    assert_eq!((rows[0].0.as_str(), rows[0].2.0.as_str()), ("true", "Complete"), "{text}");
    assert!(rows[0].2.1.is_some(), "{text}");
    // A series with a next instance: the completed copy and the master that moved on are both NotFlagged.
    let daily = r#"<t:Recurrence><t:DailyRecurrence><t:Interval>1</t:Interval></t:DailyRecurrence><t:NoEndRecurrence><t:StartDate>2031-05-05Z</t:StartDate></t:NoEndRecurrence></t:Recurrence>"#;
    let (_, _, d) = call_as(&w.e, "alice@example.test", &make("daily", daily)).await;
    let id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    call_as(&w.e, "alice@example.test", &complete(&id)).await;
    let (mut rows, text) = read_tasks(&w, "daily").await;
    rows.sort();
    assert_eq!(rows.len(), 2, "{text}");
    assert_eq!((rows[0].0.as_str(), rows[0].1.as_str(), rows[0].2.0.as_str(), rows[0].2.1.clone()), ("false", "true", "NotFlagged", None), "{text}");
    assert_eq!((rows[1].0.as_str(), rows[1].1.as_str(), rows[1].2.0.as_str(), rows[1].2.1.clone()), ("true", "false", "NotFlagged", None), "{text}");
    // The last instance of a regular series completes in place as a single task.
    let one = r#"<t:Recurrence><t:DailyRecurrence><t:Interval>1</t:Interval></t:DailyRecurrence><t:NumberedRecurrence><t:StartDate>2031-05-05Z</t:StartDate><t:NumberOfOccurrences>1</t:NumberOfOccurrences></t:NumberedRecurrence></t:Recurrence>"#;
    let (_, _, d) = call_as(&w.e, "alice@example.test", &make("last", one)).await;
    let id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    call_as(&w.e, "alice@example.test", &complete(&id)).await;
    let (rows, text) = read_tasks(&w, "last").await;
    assert_eq!(rows.len(), 1, "{text}");
    assert_eq!(rows[0].2.0, "Complete", "{text}");
    // A regenerating series of one occurrence still moves on, and its master stops recurring (lab).
    let regen = r#"<t:Recurrence><t:DailyRegeneration><t:Interval>1</t:Interval></t:DailyRegeneration><t:NumberedRecurrence><t:StartDate>2031-05-05Z</t:StartDate><t:NumberOfOccurrences>1</t:NumberOfOccurrences></t:NumberedRecurrence></t:Recurrence>"#;
    let (_, _, d) = call_as(&w.e, "alice@example.test", &make("regen", regen)).await;
    let id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    call_as(&w.e, "alice@example.test", &complete(&id)).await;
    let (mut rows, text) = read_tasks(&w, "regen").await;
    rows.sort();
    assert_eq!(rows.len(), 2, "{text}");
    assert_eq!((rows[0].0.as_str(), rows[0].1.as_str(), rows[0].2.0.as_str()), ("false", "false", "NotFlagged"), "{text}");
    assert_eq!((rows[1].0.as_str(), rows[1].1.as_str(), rows[1].2.0.as_str()), ("true", "false", "NotFlagged"), "{text}");
}
