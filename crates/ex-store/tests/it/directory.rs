use ex_store::{
    AccountKind, BookingList, BookingPolicy, Error, FolderRole, GroupUpdate, Member, NewGroup,
    Processing, Source, Store, Trustee, folder_rights, mailbox_rights,
};

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    (dir, store)
}

fn group(name: &str, address: Option<&str>) -> NewGroup {
    NewGroup {
        name: name.into(),
        address: address.map(Into::into),
        display_name: name.into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn account_kinds_and_defaults() {
    let (_d, s) = store().await;
    let bob = s
        .create_account("bob@example.com", "Bob", Some("hash"))
        .await
        .unwrap();
    assert_eq!(
        s.account_profile(bob.id).await.unwrap().kind,
        AccountKind::User
    );
    let help = s
        .create_account_kind("help@example.com", "Help", AccountKind::Shared, None)
        .await
        .unwrap();
    assert_eq!(help.password_hash, None);
    assert_eq!(
        s.account_profile(help.id).await.unwrap().kind,
        AccountKind::Shared
    );
    assert!(matches!(
        s.create_account_kind("x@example.com", "x", AccountKind::Shared, Some("h"))
            .await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.create_account_kind("x@example.com", "x", AccountKind::Public, None)
            .await,
        Err(Error::Invalid(_))
    ));

    // Rooms get a default booking policy and a Calendar that shows limited details to everybody.
    let room = s
        .create_account_kind("room1@example.com", "Room 1", AccountKind::Room, None)
        .await
        .unwrap();
    assert_eq!(
        s.booking_policy(room.id).await.unwrap(),
        Some(BookingPolicy::for_resource())
    );
    let cal = s
        .folder_by_role(room.id, FolderRole::Calendar)
        .await
        .unwrap();
    let acl = s.folder_acl(cal.id).await.unwrap();
    assert_eq!(
        (acl[0].trustee, acl[0].rights),
        (Trustee::Default, folder_rights::ROLE_LIMITED_DETAILS)
    );
    assert_eq!(s.booking_policy(help.id).await.unwrap(), None);

    // Conversions.
    s.set_account_kind(help.id, AccountKind::Equipment)
        .await
        .unwrap();
    assert_eq!(
        s.account_profile(help.id).await.unwrap().kind,
        AccountKind::Equipment
    );
    assert!(s.booking_policy(help.id).await.unwrap().is_some());
    assert!(matches!(
        s.set_account_kind(help.id, AccountKind::Public).await,
        Err(Error::Invalid(_))
    ));
    s.set_account_hidden(help.id, true).await.unwrap();
    assert!(s.account_profile(help.id).await.unwrap().hidden);
    s.set_account_source(bob.id, Source::Ad, Some("guid-1"), Some("CN=Bob,DC=x"))
        .await
        .unwrap();
    let p = s.account_profile(bob.id).await.unwrap();
    assert_eq!(
        (p.source, p.ad_guid.as_deref(), p.ad_dn.as_deref()),
        (Source::Ad, Some("guid-1"), Some("CN=Bob,DC=x"))
    );
    assert_eq!(s.account_profiles().await.unwrap().len(), 3);
    s.set_display_name(bob.id, "Robert").await.unwrap();
    assert_eq!(s.account(bob.id).await.unwrap().display_name, "Robert");
}

#[tokio::test]
async fn addresses_are_unique_across_recipient_types() {
    let (_d, s) = store().await;
    let bob = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    s.create_group(group("sales", Some("sales@example.com")))
        .await
        .unwrap();
    // Every namespace conflicts with every other one.
    assert!(matches!(
        s.create_group(group("g2", Some("BOB@example.com"))).await,
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        s.create_account("sales@example.com", "x", None).await,
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        s.add_address(bob.id, "sales@example.com").await,
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        s.create_contact("bob@example.com", "x").await,
        Err(Error::Conflict(_))
    ));
    let c = s.create_contact("ext@other.org", "Ext").await.unwrap();
    assert_eq!(c.display_name, "Ext");
    assert!(matches!(
        s.create_account("ext@other.org", "x", None).await,
        Err(Error::Conflict(_))
    ));
    let g = s
        .group_by_address("sales@example.com")
        .await
        .unwrap()
        .unwrap();
    s.add_group_alias(g.id, "team-sales@example.com")
        .await
        .unwrap();
    assert_eq!(
        s.group_by_address("TEAM-sales@example.com")
            .await
            .unwrap()
            .unwrap()
            .id,
        g.id
    );
    assert!(matches!(
        s.add_group_alias(g.id, "ext@other.org").await,
        Err(Error::Conflict(_))
    ));
    assert_eq!(
        s.group_aliases(g.id).await.unwrap(),
        vec!["team-sales@example.com"]
    );
    s.remove_group_alias(g.id, "team-sales@example.com")
        .await
        .unwrap();
    assert!(
        s.group_by_address("team-sales@example.com")
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        s.create_group(group("bad", Some("not an address"))).await,
        Err(Error::Invalid(_))
    ));
    s.add_address(bob.id, "robert@example.com").await.unwrap();
    s.remove_address(bob.id, "robert@example.com")
        .await
        .unwrap();
    assert!(matches!(
        s.remove_address(bob.id, "robert@example.com").await,
        Err(Error::NotFound)
    ));
    assert!(!s.address_in_use("robert@example.com").await.unwrap());
}

#[tokio::test]
async fn attributes_and_sync_pinning() {
    let (_d, s) = store().await;
    let bob = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    s.set_attr(bob.id, "department", "Sales", Source::Local)
        .await
        .unwrap();
    s.set_attr(bob.id, "office", "Oslo", Source::Ad)
        .await
        .unwrap();
    let attrs = s.attrs(bob.id).await.unwrap();
    assert_eq!(
        attrs
            .iter()
            .map(|a| (a.name.as_str(), a.value.as_str(), a.source))
            .collect::<Vec<_>>(),
        vec![
            ("department", "Sales", Source::Local),
            ("office", "Oslo", Source::Ad)
        ]
    );
    // AD sync replaces its own values but not a pinned local one.
    assert!(s.sync_attr(bob.id, "office", Some("Bergen")).await.unwrap());
    assert!(
        !s.sync_attr(bob.id, "department", Some("Marketing"))
            .await
            .unwrap()
    );
    assert!(s.sync_attr(bob.id, "title", Some("Boss")).await.unwrap());
    let get = |name: &str, attrs: &[ex_store::Attr]| {
        attrs
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.value.clone())
    };
    let attrs = s.attrs(bob.id).await.unwrap();
    assert_eq!(
        (
            get("office", &attrs).as_deref(),
            get("department", &attrs).as_deref(),
            get("title", &attrs).as_deref()
        ),
        (Some("Bergen"), Some("Sales"), Some("Boss"))
    );
    // Clearing in AD removes an ad value only.
    assert!(s.sync_attr(bob.id, "title", None).await.unwrap());
    assert!(!s.sync_attr(bob.id, "department", None).await.unwrap());
    assert_eq!(s.attrs(bob.id).await.unwrap().len(), 2);
    // Releasing the pin: remove, then AD may set it.
    assert!(s.unset_attr(bob.id, "department").await.unwrap());
    assert!(!s.unset_attr(bob.id, "department").await.unwrap());
    assert!(
        s.sync_attr(bob.id, "department", Some("Marketing"))
            .await
            .unwrap()
    );
    // Validation.
    assert!(matches!(
        s.set_attr(bob.id, "Bad Name", "x", Source::Local).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.set_attr(bob.id, "office", &"x".repeat(2000), Source::Local)
            .await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.set_attr(999, "office", "x", Source::Local).await,
        Err(Error::NotFound)
    ));
}

#[tokio::test]
async fn groups_members_nesting_and_cleanup() {
    let (_d, s) = store().await;
    let bob = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let eve = s
        .create_account("eve@example.com", "Eve", None)
        .await
        .unwrap();
    let sales = s
        .create_group(group("sales", Some("sales@example.com")))
        .await
        .unwrap();
    let all = s.create_group(group("all", None)).await.unwrap();
    assert_eq!(sales.include_kinds, vec![AccountKind::User]);
    assert!(matches!(
        s.create_group(group("SALES", None)).await,
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        s.create_group(group("", None)).await,
        Err(Error::Invalid(_))
    ));
    assert!(all.address.is_none());
    let ext = s.create_contact("ext@other.org", "Ext").await.unwrap();

    s.add_group_member(sales.id, Member::Account(bob.id), Source::Local)
        .await
        .unwrap();
    s.add_group_member(sales.id, Member::Account(bob.id), Source::Local)
        .await
        .unwrap(); // idempotent
    s.add_group_member(sales.id, Member::Contact(ext.id), Source::Local)
        .await
        .unwrap();
    s.add_group_member(all.id, Member::Group(sales.id), Source::Local)
        .await
        .unwrap();
    s.add_group_member(sales.id, Member::Group(all.id), Source::Local)
        .await
        .unwrap(); // a cycle is storable
    assert!(matches!(
        s.add_group_member(sales.id, Member::Account(999), Source::Local)
            .await,
        Err(Error::NotFound)
    ));
    assert_eq!(s.group_members(sales.id).await.unwrap().len(), 3);

    // AD sync replaces only the ad rows.
    s.add_group_member(sales.id, Member::Account(eve.id), Source::Ad)
        .await
        .unwrap();
    s.replace_synced_members(sales.id, &[Member::Account(bob.id)])
        .await
        .unwrap();
    let m = s.group_members(sales.id).await.unwrap();
    assert!(!m.iter().any(|g| g.member == Member::Account(eve.id)));
    assert!(
        m.iter()
            .any(|g| g.member == Member::Contact(ext.id) && g.source == Source::Local)
    );
    assert!(
        m.iter()
            .any(|g| g.member == Member::Account(bob.id) && g.source == Source::Local),
        "a local row is not turned into an ad row"
    );

    s.remove_group_member(sales.id, Member::Contact(ext.id))
        .await
        .unwrap();
    assert!(matches!(
        s.remove_group_member(sales.id, Member::Contact(ext.id))
            .await,
        Err(Error::NotFound)
    ));

    // Update.
    let g = s
        .update_group(
            sales.id,
            GroupUpdate {
                display_name: Some("Sales team".into()),
                filter: Some(Some("department = \"Sales\"".into())),
                internal_only: Some(true),
                room_list: Some(false),
                address: Some(Some("sales@example.com".into())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(g.is_dynamic() && g.internal_only && g.display_name == "Sales team");
    let g = s
        .update_group(
            sales.id,
            GroupUpdate {
                address: Some(None),
                filter: Some(None),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(g.address.is_none() && !g.is_dynamic());
    assert!(!s.address_in_use("sales@example.com").await.unwrap());
    assert!(matches!(
        s.update_group(
            sales.id,
            GroupUpdate {
                include_kinds: Some(vec![]),
                ..Default::default()
            }
        )
        .await,
        Err(Error::Invalid(_))
    ));

    // Deleting a group removes it from other groups, and grants made to it.
    s.grant_mailbox_rights(
        bob.id,
        Trustee::Group(sales.id),
        mailbox_rights::FULL_ACCESS,
        None,
    )
    .await
    .unwrap();
    s.add_group_sender(all.id, Trustee::Group(sales.id))
        .await
        .unwrap();
    s.delete_group(sales.id).await.unwrap();
    assert!(s.group_members(all.id).await.unwrap().is_empty());
    assert!(s.mailbox_grants(bob.id).await.unwrap().is_empty());
    assert!(s.group_senders(all.id).await.unwrap().is_empty());
    assert!(matches!(
        s.delete_group(sales.id).await,
        Err(Error::NotFound)
    ));

    // Deleting a contact removes memberships.
    s.add_group_member(all.id, Member::Contact(ext.id), Source::Local)
        .await
        .unwrap();
    s.delete_contact(ext.id).await.unwrap();
    assert!(s.group_members(all.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn deleting_an_account_removes_references_to_it() {
    let (dir, s) = store().await;
    let bob = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let help = s
        .create_account_kind("help@example.com", "Help", AccountKind::Shared, None)
        .await
        .unwrap();
    let g = s.create_group(group("g", None)).await.unwrap();
    s.add_group_member(g.id, Member::Account(bob.id), Source::Local)
        .await
        .unwrap();
    s.grant_mailbox_rights(
        help.id,
        Trustee::Account(bob.id),
        mailbox_rights::FULL_ACCESS,
        None,
    )
    .await
    .unwrap();
    let inbox = s.folder_by_role(help.id, FolderRole::Inbox).await.unwrap();
    s.set_folder_ace(
        inbox.id,
        Trustee::Account(bob.id),
        folder_rights::ROLE_EDITOR,
    )
    .await
    .unwrap();
    s.add_booking_trustee(help.id, BookingList::Delegate, Trustee::Account(bob.id))
        .await
        .unwrap();
    s.add_group_sender(g.id, Trustee::Account(bob.id))
        .await
        .unwrap();

    // The store has no delete-account API yet; do what one would do.
    use sqlx::sqlite::SqliteConnectOptions;
    let opts = SqliteConnectOptions::new()
        .filename(dir.path().join("store.db"))
        .foreign_keys(true);
    let pool = sqlx::SqlitePool::connect_with(opts).await.unwrap();
    sqlx::query("DELETE FROM account_all WHERE id = ?")
        .bind(bob.id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(s.group_members(g.id).await.unwrap().is_empty());
    assert!(s.mailbox_grants(help.id).await.unwrap().is_empty());
    assert!(s.folder_acl(inbox.id).await.unwrap().is_empty());
    assert!(
        s.booking_trustees(help.id, BookingList::Delegate)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(s.group_senders(g.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn mailbox_grants() {
    let (_d, s) = store().await;
    let bob = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let help = s
        .create_account_kind("help@example.com", "Help", AccountKind::Shared, None)
        .await
        .unwrap();
    let team = s
        .create_group(group("team", Some("team@example.com")))
        .await
        .unwrap();
    s.grant_mailbox_rights(
        help.id,
        Trustee::Account(bob.id),
        mailbox_rights::FULL_ACCESS,
        None,
    )
    .await
    .unwrap();
    s.grant_mailbox_rights(
        help.id,
        Trustee::Account(bob.id),
        mailbox_rights::SEND_AS,
        Some(false),
    )
    .await
    .unwrap();
    s.grant_mailbox_rights(
        help.id,
        Trustee::Group(team.id),
        mailbox_rights::SEND_ON_BEHALF,
        None,
    )
    .await
    .unwrap();
    let grants = s.mailbox_grants(help.id).await.unwrap();
    assert_eq!(grants.len(), 2);
    let b = grants
        .iter()
        .find(|g| g.trustee == Trustee::Account(bob.id))
        .unwrap();
    assert_eq!((b.rights, b.automap), (3, false));
    let t = grants
        .iter()
        .find(|g| g.trustee == Trustee::Group(team.id))
        .unwrap();
    assert_eq!((t.rights, t.automap), (4, true));

    assert_eq!(
        s.revoke_mailbox_rights(
            help.id,
            Trustee::Account(bob.id),
            mailbox_rights::FULL_ACCESS
        )
        .await
        .unwrap(),
        2
    );
    assert_eq!(
        s.revoke_mailbox_rights(help.id, Trustee::Account(bob.id), mailbox_rights::SEND_AS)
            .await
            .unwrap(),
        0
    );
    assert!(matches!(
        s.revoke_mailbox_rights(help.id, Trustee::Account(bob.id), 1)
            .await,
        Err(Error::NotFound)
    ));
    assert_eq!(s.mailbox_grants(help.id).await.unwrap().len(), 1);

    assert!(matches!(
        s.grant_mailbox_rights(help.id, Trustee::Account(bob.id), 0, None)
            .await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.grant_mailbox_rights(help.id, Trustee::Account(bob.id), 0x100, None)
            .await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.grant_mailbox_rights(help.id, Trustee::Default, 1, None)
            .await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.grant_mailbox_rights(help.id, Trustee::Account(help.id), 1, None)
            .await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.grant_mailbox_rights(help.id, Trustee::Group(999), 1, None)
            .await,
        Err(Error::NotFound)
    ));
    let public = s.public_account().await.unwrap();
    assert!(matches!(
        s.grant_mailbox_rights(public.id, Trustee::Account(bob.id), 1, None)
            .await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.grant_mailbox_rights(help.id, Trustee::Account(public.id), 1, None)
            .await,
        Err(Error::NotFound)
    ));
}

#[tokio::test]
async fn folder_acl_and_roles() {
    let (_d, s) = store().await;
    let bob = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let eve = s
        .create_account("eve@example.com", "Eve", None)
        .await
        .unwrap();
    let team = s.create_group(group("team", None)).await.unwrap();
    let inbox = s.folder_by_role(bob.id, FolderRole::Inbox).await.unwrap();
    s.set_folder_ace(
        inbox.id,
        Trustee::Account(eve.id),
        folder_rights::ROLE_REVIEWER,
    )
    .await
    .unwrap();
    s.set_folder_ace(
        inbox.id,
        Trustee::Group(team.id),
        folder_rights::ROLE_EDITOR,
    )
    .await
    .unwrap();
    s.set_folder_ace(inbox.id, Trustee::Default, 0)
        .await
        .unwrap();
    s.set_folder_ace(inbox.id, Trustee::Anonymous, folder_rights::CREATE)
        .await
        .unwrap();
    s.set_folder_ace(
        inbox.id,
        Trustee::Account(eve.id),
        folder_rights::ROLE_AUTHOR,
    )
    .await
    .unwrap(); // replaces
    let acl = s.folder_acl(inbox.id).await.unwrap();
    assert_eq!(acl.len(), 4);
    assert_eq!(
        acl.iter()
            .find(|a| a.trustee == Trustee::Account(eve.id))
            .unwrap()
            .rights,
        folder_rights::ROLE_AUTHOR
    );
    assert_eq!(s.folder_account_id(inbox.id).await.unwrap(), bob.id);
    assert_eq!(
        s.folder_owners(&[inbox.id, 99999])
            .await
            .unwrap()
            .get(&inbox.id),
        Some(&bob.id)
    );
    assert!(matches!(
        s.set_folder_ace(inbox.id, Trustee::Default, 0x8000).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.set_folder_ace(99999, Trustee::Default, 1).await,
        Err(Error::NotFound)
    ));
    s.remove_folder_ace(inbox.id, Trustee::Anonymous)
        .await
        .unwrap();
    assert!(matches!(
        s.remove_folder_ace(inbox.id, Trustee::Anonymous).await,
        Err(Error::NotFound)
    ));

    // A deleted folder drops its ACL.
    let f = s
        .create_folder(bob.id, inbox.parent_id.unwrap(), "Projects", "IPF.Note")
        .await
        .unwrap();
    s.set_folder_ace(f.id, Trustee::Account(eve.id), folder_rights::ROLE_OWNER)
        .await
        .unwrap();
    s.delete_folder(bob.id, f.id).await.unwrap();
    assert!(s.folder_acl(f.id).await.unwrap().is_empty());

    // Role names and numbers.
    assert_eq!(folder_rights::parse("Editor"), Some(0x47B));
    assert_eq!(folder_rights::parse("publishing-editor"), Some(0x4FB));
    assert_eq!(folder_rights::parse("NoneditingAuthor"), Some(0x413));
    assert_eq!(folder_rights::parse("0x403"), Some(0x403));
    assert_eq!(folder_rights::parse("1"), Some(1));
    assert_eq!(folder_rights::parse("0x8000"), None);
    assert_eq!(folder_rights::parse("wizard"), None);
    assert_eq!(folder_rights::role_name(0x7FB), Some("owner"));
    assert_eq!(folder_rights::role_name(0x413), Some("noneditingauthor"));
    assert_eq!(folder_rights::role_name(0x403), None);
    // The roles are made of the individual bits.
    use folder_rights::*;
    assert_eq!(
        ROLE_OWNER,
        READ_ANY
            | CREATE
            | EDIT_OWNED
            | DELETE_OWNED
            | EDIT_ANY
            | DELETE_ANY
            | CREATE_SUBFOLDER
            | OWNER
            | CONTACT
            | VISIBLE
    );
    assert_eq!(
        ROLE_EDITOR,
        READ_ANY | CREATE | EDIT_OWNED | DELETE_OWNED | EDIT_ANY | DELETE_ANY | VISIBLE
    );
    assert_eq!(ALL, ROLE_OWNER | FREE_BUSY_SIMPLE | FREE_BUSY_DETAILED);
}

#[tokio::test]
async fn booking_policy_roundtrip_and_validation() {
    let (_d, s) = store().await;
    let room = s
        .create_account_kind("room1@example.com", "Room 1", AccountKind::Room, None)
        .await
        .unwrap();
    let boss = s
        .create_account("boss@example.com", "Boss", None)
        .await
        .unwrap();
    let staff = s.create_group(group("staff", None)).await.unwrap();
    // The defaults of Set-CalendarProcessing.
    let mut p = BookingPolicy::default();
    assert!(
        p.all_book_in_policy
            && p.allow_recurring_meetings
            && !p.allow_conflicts
            && !p.all_request_in_policy
    );
    assert_eq!(
        (
            p.booking_window_in_days,
            p.maximum_duration_in_minutes,
            p.default_reminder_time
        ),
        (180, 1440, 15)
    );
    assert!(
        p.delete_subject
            && p.delete_comments
            && p.add_organizer_to_subject
            && p.enforce_scheduling_horizon
    );
    assert_eq!(p.automate_processing, Processing::AutoUpdate);
    assert_eq!(
        BookingPolicy::for_resource().automate_processing,
        Processing::AutoUpdate
    );
    p.automate_processing = Processing::AutoAccept;
    p.booking_window_in_days = 30;
    p.maximum_duration_in_minutes = 240;
    p.schedule_only_during_work_hours = true;
    p.conflict_percentage_allowed = 20;
    p.maximum_conflict_instances = 2;
    p.additional_response = Some("Please clean up".into());
    p.add_additional_response = true;
    s.set_booking_policy(room.id, &p).await.unwrap();
    assert_eq!(s.booking_policy(room.id).await.unwrap(), Some(p.clone()));

    p.conflict_percentage_allowed = 101;
    assert!(matches!(
        s.set_booking_policy(room.id, &p).await,
        Err(Error::Invalid(_))
    ));
    p.conflict_percentage_allowed = 0;
    p.booking_window_in_days = 1081;
    assert!(
        matches!(s.set_booking_policy(room.id, &p).await, Err(Error::Invalid(m)) if m == "The property, (1081), is out of range. The valid range is from 0 to 1080.")
    );
    p.booking_window_in_days = 0;
    p.maximum_duration_in_minutes = 0; // Exchange accepts 0 for MaximumDurationInMinutes
    s.set_booking_policy(room.id, &p).await.unwrap();
    p.maximum_duration_in_minutes = -1;
    assert!(matches!(
        s.set_booking_policy(room.id, &p).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.set_booking_policy(9999, &BookingPolicy::default()).await,
        Err(Error::NotFound)
    ));

    s.add_booking_trustee(room.id, BookingList::Delegate, Trustee::Account(boss.id))
        .await
        .unwrap();
    s.add_booking_trustee(room.id, BookingList::Book, Trustee::Group(staff.id))
        .await
        .unwrap();
    s.add_booking_trustee(room.id, BookingList::Book, Trustee::Group(staff.id))
        .await
        .unwrap();
    assert_eq!(
        s.booking_trustees(room.id, BookingList::Delegate)
            .await
            .unwrap(),
        vec![Trustee::Account(boss.id)]
    );
    assert_eq!(
        s.booking_trustees(room.id, BookingList::Book)
            .await
            .unwrap(),
        vec![Trustee::Group(staff.id)]
    );
    assert!(
        s.booking_trustees(room.id, BookingList::Request)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        s.add_booking_trustee(room.id, BookingList::Book, Trustee::Anonymous)
            .await,
        Err(Error::Invalid(_))
    ));
    s.remove_booking_trustee(room.id, BookingList::Book, Trustee::Group(staff.id))
        .await
        .unwrap();
    assert!(matches!(
        s.remove_booking_trustee(room.id, BookingList::Book, Trustee::Group(staff.id))
            .await,
        Err(Error::NotFound)
    ));
    assert_eq!(
        BookingList::parse("OutOfPolicy"),
        Some(BookingList::OutOfPolicy)
    );
    // Unknown JSON fields from a future version are ignored, missing ones default.
    let p: BookingPolicy = serde_json::from_str(r#"{"allow_conflicts":true,"future":1}"#).unwrap();
    assert!(p.allow_conflicts && p.allow_recurring_meetings && p.booking_window_in_days == 180);
}

#[tokio::test]
async fn public_folder_tree_and_mail_enabled_folders() {
    let (_d, s) = store().await;
    assert_eq!(s.public_account_id().await.unwrap(), None);
    let bob = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let public = s.public_account().await.unwrap();
    assert_eq!(
        s.public_account().await.unwrap().id,
        public.id,
        "created once"
    );
    assert_eq!(s.public_account_id().await.unwrap(), Some(public.id));
    assert_eq!(
        s.account_profile(public.id).await.unwrap().kind,
        AccountKind::Public
    );
    assert!(s.account_profile(public.id).await.unwrap().hidden);
    // Never listed with the mailboxes; the user's mailbox is.
    assert_eq!(
        s.accounts()
            .await
            .unwrap()
            .iter()
            .map(|a| a.id)
            .collect::<Vec<_>>(),
        vec![bob.id]
    );
    // The public folder mailbox is a directory object too: bob and the public account.
    assert_eq!(s.account_profiles().await.unwrap().len(), 2);
    assert!(matches!(
        s.set_account_hidden(public.id, false).await,
        Err(Error::NotFound)
    ));

    // Hierarchy: Root -> IPM_SUBTREE, no Inbox or Calendar.
    let root = s.public_root().await.unwrap();
    assert_eq!(root.display_name, "IPM_SUBTREE");
    assert_eq!(root.role(), Some(FolderRole::MsgFolderRoot));
    assert!(
        s.folder_by_role(public.id, FolderRole::Inbox)
            .await
            .is_err()
    );
    assert!(s.folder_by_role(public.id, FolderRole::Root).await.is_ok());
    assert!(
        s.folders(public.id)
            .await
            .unwrap()
            .iter()
            .all(|f| f.role().is_some())
    );

    // ACL of the parent is copied to new folders.
    s.set_folder_ace(root.id, Trustee::Default, folder_rights::ROLE_REVIEWER)
        .await
        .unwrap();
    let contacts = s
        .create_public_folder(root.id, "Company Contacts", "IPF.Contact")
        .await
        .unwrap();
    assert_eq!(contacts.account_id, public.id);
    assert_eq!(
        s.folder_acl(contacts.id)
            .await
            .unwrap()
            .iter()
            .map(|a| (a.trustee, a.rights))
            .collect::<Vec<_>>(),
        vec![(Trustee::Anonymous, folder_rights::ROLE_NONE), (Trustee::Default, folder_rights::ROLE_REVIEWER)]
    );
    s.set_folder_ace(
        contacts.id,
        Trustee::Account(bob.id),
        folder_rights::ROLE_EDITOR,
    )
    .await
    .unwrap();
    let sub = s
        .create_public_folder(contacts.id, "Vendors", "IPF.Contact")
        .await
        .unwrap();
    assert_eq!(s.folder_acl(sub.id).await.unwrap().len(), 3);
    // Items work like in any mailbox.
    let item = s
        .create_item(
            public.id,
            contacts.id,
            ex_store::NewItem {
                item_class: "IPM.Contact".into(),
                subject: "Alice".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        s.items(public.id, contacts.id).await.unwrap()[0].id,
        item.id
    );

    // Mail-enabled.
    let intake = s
        .create_public_folder(root.id, "Intake", "IPF.Note")
        .await
        .unwrap();
    s.add_public_folder_address(intake.id, "intake@example.com")
        .await
        .unwrap();
    s.add_public_folder_address(intake.id, "requests@example.com")
        .await
        .unwrap();
    assert_eq!(
        s.public_folder_by_address("INTAKE@example.com")
            .await
            .unwrap(),
        Some((public.id, intake.id))
    );
    assert_eq!(
        s.public_folder_addresses(intake.id).await.unwrap(),
        vec!["intake@example.com", "requests@example.com"]
    );
    assert!(matches!(
        s.add_public_folder_address(intake.id, "bob@example.com")
            .await,
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        s.create_account("intake@example.com", "x", None).await,
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        s.add_public_folder_address(root.id, "root@example.com")
            .await,
        Err(Error::Invalid(_))
    ));
    let mine = s.folder_by_role(bob.id, FolderRole::Inbox).await.unwrap();
    assert!(
        s.add_public_folder_address(mine.id, "x@example.com")
            .await
            .is_err(),
        "only public folders can be mail-enabled"
    );
    s.remove_public_folder_address("requests@example.com")
        .await
        .unwrap();
    assert_eq!(
        s.public_folder_by_address("requests@example.com")
            .await
            .unwrap(),
        None
    );
    // Deleting the folder drops its addresses.
    s.delete_folder(public.id, intake.id).await.unwrap();
    assert_eq!(
        s.public_folder_by_address("intake@example.com")
            .await
            .unwrap(),
        None
    );
    assert!(!s.address_in_use("intake@example.com").await.unwrap());
}

#[tokio::test]
async fn generation_counter_events_and_cross_handle_visibility() {
    let (dir, s) = store().await;
    let mut events = s.subscribe_directory();
    let g0 = s.directory_generation().await.unwrap();
    let bob = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let g1 = s.directory_generation().await.unwrap();
    assert!(g1 > g0);
    assert_eq!(events.recv().await.unwrap().generation, g1);

    // Message traffic does not move it.
    let inbox = s.folder_by_role(bob.id, FolderRole::Inbox).await.unwrap();
    s.append_message(
        bob.id,
        inbox.id,
        b"Subject: x\r\n\r\nbody",
        ex_store::Flags::default(),
        &[],
        None,
    )
    .await
    .unwrap();
    assert_eq!(s.directory_generation().await.unwrap(), g1);
    // Free-form meta does not either, and 'gen' is protected.
    s.set_dir_meta("sync.last_success", Some("2026-12-04T00:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        s.dir_meta("sync.last_success").await.unwrap().as_deref(),
        Some("2026-12-04T00:00:00Z")
    );
    assert_eq!(s.directory_generation().await.unwrap(), g1);
    assert!(s.set_dir_meta("gen", Some("0")).await.is_err());
    assert_eq!(s.dir_meta("gen").await.unwrap(), None);
    s.set_dir_meta("sync.last_success", None).await.unwrap();

    // Every kind of directory write moves it.
    let mut last = g1;
    macro_rules! moves {
        ($e:expr) => {{
            $e.await.unwrap();
            let g = s.directory_generation().await.unwrap();
            assert!(g > last, stringify!($e));
            #[allow(unused_assignments)]
            {
                last = g;
            }
        }};
    }
    moves!(s.set_attr(bob.id, "office", "Oslo", Source::Local));
    moves!(s.set_account_hidden(bob.id, true));
    moves!(s.add_address(bob.id, "robert@example.com"));
    moves!(s.set_folder_ace(inbox.id, Trustee::Default, 1));
    moves!(s.set_booking_policy(bob.id, &BookingPolicy::default()));

    // Another handle on the same database (the admin CLI) is visible through the counter.
    let other = Store::open(dir.path()).await.unwrap();
    let before = s.directory_generation().await.unwrap();
    other.create_contact("ext@other.org", "Ext").await.unwrap();
    assert!(s.directory_generation().await.unwrap() > before);

    // The dump reflects everything.
    let d = s.directory_dump().await.unwrap();
    assert_eq!(d.generation, s.directory_generation().await.unwrap());
    assert_eq!(d.accounts.len(), 1);
    assert_eq!(d.contacts.len(), 1);
    assert_eq!(
        d.addresses,
        vec![("robert@example.com".to_string(), bob.id)]
    );
    assert_eq!(d.attrs[&bob.id][0].name, "office");
    assert_eq!(d.folder_acls.len(), 1);
    assert!(d.booking.contains_key(&bob.id));
}

#[tokio::test]
async fn reopened_database_keeps_users_as_default_kind() {
    // Accounts created through the old API stay plain users after reopening (migration defaults).
    let dir = tempfile::tempdir().unwrap();
    {
        let s = Store::open(dir.path()).await.unwrap();
        s.create_account("old@example.com", "Old", Some("h"))
            .await
            .unwrap();
    }
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .account_by_address("old@example.com")
        .await
        .unwrap()
        .unwrap();
    let p = s.account_profile(a.id).await.unwrap();
    assert_eq!(
        (p.kind, p.hidden, p.source),
        (AccountKind::User, false, Source::Local)
    );
    assert_eq!(a.password_hash.as_deref(), Some("h"));
}

#[tokio::test]
async fn exchange_directory_additions_primary_address_deny_group_rights_and_lists() {
    use ex_store::{GroupList, mailbox_rights as r};
    let (_d, s) = store().await;
    let help = s
        .create_account_kind("help@example.com", "help", AccountKind::Shared, None)
        .await
        .unwrap();
    let bob = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let team = s
        .create_group(group("team", Some("team@example.com")))
        .await
        .unwrap();

    // The primary address changes; the old one stays as a secondary address; taken addresses are refused.
    s.set_primary_address(help.id, "support@example.com")
        .await
        .unwrap();
    assert_eq!(
        s.account(help.id).await.unwrap().primary_address,
        "support@example.com"
    );
    assert_eq!(
        s.addresses(help.id).await.unwrap(),
        vec!["help@example.com".to_owned()]
    );
    assert!(matches!(
        s.set_primary_address(help.id, "bob@example.com").await,
        Err(Error::Conflict(_))
    ));
    s.set_primary_address(help.id, "help@example.com")
        .await
        .unwrap();
    assert!(
        s.addresses(help.id)
            .await
            .unwrap()
            .contains(&"support@example.com".to_owned())
    );

    // Allow and deny are separate bits; the entry stays while either is left.
    s.grant_mailbox_rights(
        help.id,
        Trustee::Account(bob.id),
        r::FULL_ACCESS | r::DELETE_ITEM,
        Some(false),
    )
    .await
    .unwrap();
    s.deny_mailbox_rights(help.id, Trustee::Account(bob.id), r::FULL_ACCESS)
        .await
        .unwrap();
    let g = &s.mailbox_grants(help.id).await.unwrap()[0];
    assert_eq!(
        (g.rights, g.deny, g.automap),
        (r::FULL_ACCESS | r::DELETE_ITEM, r::FULL_ACCESS, false)
    );
    assert_eq!(
        s.revoke_mailbox_deny(help.id, Trustee::Account(bob.id), r::FULL_ACCESS)
            .await
            .unwrap(),
        0
    );
    assert_eq!(s.mailbox_grants(help.id).await.unwrap()[0].deny, 0);

    // Rights on a group address, cleaned up with the group.
    s.grant_group_rights(team.id, Trustee::Account(bob.id), r::SEND_AS)
        .await
        .unwrap();
    assert_eq!(s.group_grants(team.id).await.unwrap()[0].rights, r::SEND_AS);
    assert_eq!(
        s.revoke_group_rights(team.id, Trustee::Account(bob.id), r::SEND_AS)
            .await
            .unwrap(),
        0
    );
    s.grant_group_rights(team.id, Trustee::Account(bob.id), r::SEND_ON_BEHALF)
        .await
        .unwrap();

    // Accept, reject and manager lists are separate.
    s.add_group_list(team.id, GroupList::Accept, Trustee::Account(bob.id))
        .await
        .unwrap();
    s.add_group_list(team.id, GroupList::Reject, Trustee::Account(help.id))
        .await
        .unwrap();
    s.set_group_list(team.id, GroupList::Owner, &[Trustee::Account(bob.id)])
        .await
        .unwrap();
    assert_eq!(
        s.group_list(team.id, GroupList::Accept).await.unwrap(),
        vec![Trustee::Account(bob.id)]
    );
    assert_eq!(
        s.group_list(team.id, GroupList::Reject).await.unwrap(),
        vec![Trustee::Account(help.id)]
    );
    assert_eq!(
        s.group_senders(team.id).await.unwrap(),
        vec![Trustee::Account(bob.id)],
        "the old API is the accept list"
    );

    // Contacts: mail users and attributes.
    let c = s
        .create_contact_kind("ext@example.org", "Ext", true)
        .await
        .unwrap();
    assert!(c.mail_user);
    s.set_contact_attr(c.id, "department", "Sales")
        .await
        .unwrap();
    assert_eq!(s.contact_attrs(c.id).await.unwrap()[0].value, "Sales");

    // Deleting an account removes the grants of and to it.
    s.delete_account(bob.id).await.unwrap();
    assert!(s.mailbox_grants(help.id).await.unwrap().is_empty());
    assert!(s.group_grants(team.id).await.unwrap().is_empty());
    assert!(
        s.group_list(team.id, GroupList::Owner)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn account_ids_are_never_reused() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let first = store.create_account("a@example.com", "A", None).await.unwrap().id;
    let top = store.create_account("b@example.com", "B", None).await.unwrap().id;
    store.delete_account(top).await.unwrap();
    let next = store.create_account("c@example.com", "C", None).await.unwrap().id;
    assert!(next > top, "{next} {top}");
    // Removing an older one does not lower the mark, and the public folder account follows it too.
    store.delete_account(next).await.unwrap();
    store.delete_account(first).await.unwrap();
    assert!(store.public_account().await.unwrap().id > next);
}
