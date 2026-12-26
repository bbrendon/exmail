use ex_directory::{
    Directory, FailureReason, FolderReason, GalKind, Options, Recipient, Refusal, SendPermission,
    Sender, SenderContext,
};
use ex_store::{
    AccountKind, BookingList, FolderRole, Member, NewGroup, Source, Store, Trustee, folder_rights,
    mailbox_rights,
};
use std::time::Duration;

struct Env {
    _dir: tempfile::TempDir,
    store: Store,
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    Env { _dir: dir, store }
}

impl Env {
    async fn user(&self, addr: &str) -> i64 {
        self.store
            .create_account(addr, addr.split('@').next().unwrap(), None)
            .await
            .unwrap()
            .id
    }
    async fn kind(&self, addr: &str, kind: AccountKind) -> i64 {
        self.store
            .create_account_kind(addr, addr.split('@').next().unwrap(), kind, None)
            .await
            .unwrap()
            .id
    }
    async fn group(&self, name: &str, addr: Option<&str>) -> i64 {
        self.store
            .create_group(NewGroup {
                name: name.into(),
                address: addr.map(Into::into),
                display_name: name.into(),
                ..Default::default()
            })
            .await
            .unwrap()
            .id
    }
    async fn dynamic(&self, name: &str, filter: &str) -> i64 {
        self.store
            .create_group(NewGroup {
                name: name.into(),
                address: Some(format!("{name}@example.com")),
                display_name: name.into(),
                filter: Some(filter.into()),
                ..Default::default()
            })
            .await
            .unwrap()
            .id
    }
    async fn add(&self, g: i64, m: Member) {
        self.store
            .add_group_member(g, m, Source::Local)
            .await
            .unwrap();
    }
    fn dir(&self) -> Directory {
        Directory::with_options(
            self.store.clone(),
            Options {
                poll_interval: Duration::ZERO,
            },
        )
    }
}

// ------------------------------------------------------------------------------------------ groups

#[tokio::test]
async fn nested_groups_expand_with_dedup_and_contacts() {
    let e = env().await;
    let (a, b, c, d) = (
        e.user("a@example.com").await,
        e.user("b@example.com").await,
        e.user("c@example.com").await,
        e.user("d@example.com").await,
    );
    let ext = e
        .store
        .create_contact("ext@other.org", "Ext")
        .await
        .unwrap();
    let (top, mid, leaf) = (
        e.group("top", Some("top@example.com")).await,
        e.group("mid", None).await,
        e.group("leaf", None).await,
    );
    e.add(top, Member::Account(a)).await;
    e.add(top, Member::Group(mid)).await;
    e.add(mid, Member::Account(b)).await;
    e.add(mid, Member::Account(a)).await; // duplicate of a direct member
    e.add(mid, Member::Group(leaf)).await;
    e.add(leaf, Member::Account(c)).await;
    e.add(leaf, Member::Contact(ext.id)).await;
    let snap = e.dir().snapshot().await.unwrap();
    let x = snap.expand_group(top);
    assert_eq!(
        x.accounts.iter().copied().collect::<Vec<_>>(),
        vec![a, b, c]
    );
    assert_eq!(x.contacts.len(), 1);
    assert_eq!(x.groups.len(), 3);
    assert_eq!(snap.expand_group(mid).accounts.len(), 3);
    assert!(snap.is_member(c, top) && !snap.is_member(d, top));
    assert_eq!(snap.groups_of(c), vec![top, mid, leaf]);
    assert_eq!(snap.groups_of(d), Vec::<i64>::new());
    assert!(snap.expand_group(9999).accounts.is_empty());
}

#[tokio::test]
async fn cyclic_groups_terminate_and_include_everyone_once() {
    let e = env().await;
    let (a, b) = (e.user("a@example.com").await, e.user("b@example.com").await);
    let (g1, g2, g3) = (
        e.group("g1", None).await,
        e.group("g2", None).await,
        e.group("g3", None).await,
    );
    e.add(g1, Member::Group(g2)).await;
    e.add(g2, Member::Group(g3)).await;
    e.add(g3, Member::Group(g1)).await; // g1 -> g2 -> g3 -> g1
    e.add(g2, Member::Group(g2)).await; // and a group that contains itself
    e.add(g1, Member::Account(a)).await;
    e.add(g3, Member::Account(b)).await;
    let snap = e.dir().snapshot().await.unwrap();
    for g in [g1, g2, g3] {
        let x = snap.expand_group(g);
        assert_eq!(
            x.accounts.iter().copied().collect::<Vec<_>>(),
            vec![a, b],
            "group {g}"
        );
        assert_eq!(x.groups.len(), 3);
    }
    assert_eq!(snap.groups_of(a), vec![g1, g2, g3]);
    // Permissions through a cycle work too.
    let help = e.kind("help@example.com", AccountKind::Shared).await;
    e.store
        .grant_mailbox_rights(help, Trustee::Group(g2), mailbox_rights::FULL_ACCESS, None)
        .await
        .unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    assert!(snap.can_open(a, help) && snap.can_open(b, help));
}

#[tokio::test]
async fn dynamic_groups_follow_attributes_and_kinds() {
    let e = env().await;
    let sales1 = e.user("s1@example.com").await;
    let sales2 = e.user("s2@example.com").await;
    let eng = e.user("e1@example.com").await;
    let shared = e
        .kind("sales-shared@example.com", AccountKind::Shared)
        .await;
    for (id, dep, office) in [
        (sales1, "Sales", "Oslo"),
        (sales2, "sales", "Bergen"),
        (eng, "Engineering", "Oslo"),
        (shared, "Sales", "Oslo"),
    ] {
        e.store
            .set_attr(id, "department", dep, Source::Local)
            .await
            .unwrap();
        e.store
            .set_attr(id, "office", office, Source::Ad)
            .await
            .unwrap();
    }
    let g = e.dynamic("sales", "Department -eq 'Sales'").await;
    let oslo = e
        .dynamic(
            "oslo-not-eng",
            "Office -eq 'Oslo' -and -not(Department -eq 'Engineering')",
        )
        .await;
    let by_domain = e
        .dynamic(
            "dom",
            "PrimarySmtpAddress -like '*@example.com' -and Name -like 's*'",
        )
        .await;
    let broken = e.dynamic("broken", "Department -eq").await;
    let snap = e.dir().snapshot().await.unwrap();
    // The recipient types are part of the filter, like in the shared mailbox matches too.
    assert_eq!(
        snap.expand_group(g)
            .accounts
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        vec![sales1, sales2, shared]
    );
    assert_eq!(
        snap.expand_group(oslo)
            .accounts
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        vec![sales1, shared]
    );
    assert_eq!(
        snap.expand_group(by_domain)
            .accounts
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        vec![sales1, sales2, shared]
    );
    assert!(snap.expand_group(broken).accounts.is_empty());
    assert!(snap.filter_error(broken).is_some() && snap.filter_error(g).is_none());

    // The type is a property of the recipient.
    let kinds = e
        .dynamic("kinds", "RecipientTypeDetails -eq 'SharedMailbox'")
        .await;
    let users = e.dynamic("users", "Department -eq 'Sales' -and RecipientType -eq 'UserMailbox' -and RecipientTypeDetails -ne 'SharedMailbox'").await;
    let snap = e.dir().snapshot().await.unwrap();
    assert_eq!(
        snap.expand_group(kinds)
            .accounts
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        vec![shared]
    );
    assert_eq!(
        snap.expand_group(users)
            .accounts
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        vec![sales1, sales2]
    );

    // A dynamic group nested in a static one; and a static member of a dynamic one.
    let all = e.group("all", Some("all@example.com")).await;
    e.add(all, Member::Group(oslo)).await;
    e.add(all, Member::Account(eng)).await;
    e.add(oslo, Member::Account(sales2)).await;
    let snap = e.dir().snapshot().await.unwrap();
    assert_eq!(
        snap.expand_group(all)
            .accounts
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        vec![sales1, sales2, eng, shared]
    );

    // The change of an attribute moves the person in and out.
    e.store
        .set_attr(eng, "department", "Sales", Source::Local)
        .await
        .unwrap();
    e.store
        .update_group(
            oslo,
            ex_store::GroupUpdate {
                filter: Some(Some("Department -eq 'Sales'".into())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    assert!(snap.is_member(eng, oslo));
}

// ------------------------------------------------------------------------------------------ permissions

#[tokio::test]
async fn mailbox_permissions_through_direct_group_and_nested_grants() {
    let e = env().await;
    let (alice, bob, carol, dave) = (
        e.user("alice@example.com").await,
        e.user("bob@example.com").await,
        e.user("carol@example.com").await,
        e.user("dave@example.com").await,
    );
    let help = e.kind("help@example.com", AccountKind::Shared).await;
    let billing = e.kind("billing@example.com", AccountKind::Shared).await;
    let support = e.group("support", Some("support@example.com")).await;
    let everyone = e.group("everyone", None).await;
    e.add(support, Member::Account(bob)).await;
    e.add(everyone, Member::Group(support)).await;
    e.add(everyone, Member::Account(carol)).await;

    // help: alice direct FullAccess+SendAs; the support group FullAccess (no automap); everyone SendOnBehalf.
    e.store
        .grant_mailbox_rights(
            help,
            Trustee::Account(alice),
            mailbox_rights::FULL_ACCESS | mailbox_rights::SEND_AS,
            None,
        )
        .await
        .unwrap();
    e.store
        .grant_mailbox_rights(
            help,
            Trustee::Group(support),
            mailbox_rights::FULL_ACCESS,
            Some(false),
        )
        .await
        .unwrap();
    e.store
        .grant_mailbox_rights(
            help,
            Trustee::Group(everyone),
            mailbox_rights::SEND_ON_BEHALF,
            None,
        )
        .await
        .unwrap();
    // billing: only carol SendAs.
    e.store
        .grant_mailbox_rights(
            billing,
            Trustee::Account(carol),
            mailbox_rights::SEND_AS,
            None,
        )
        .await
        .unwrap();

    let snap = e.dir().snapshot().await.unwrap();
    let a = snap.mailbox_access(alice, help);
    assert!(a.full_access && a.send_as && !a.send_on_behalf && a.automap && !a.owner);
    assert_eq!(a.via.len(), 1);
    // Bob: FullAccess through support (without automapping), SendOnBehalf through everyone (nested); no SendAs.
    let b = snap.mailbox_access(bob, help);
    assert!(b.full_access && !b.send_as && b.send_on_behalf && !b.automap);
    assert_eq!(b.via.len(), 2);
    assert!(
        snap.can_open(bob, help)
            && !snap.can_send_as(bob, help)
            && snap.can_send_on_behalf(bob, help)
    );
    // Carol: SendOnBehalf through everyone only; FullAccess does not come from SendAs.
    let c = snap.mailbox_access(carol, help);
    assert!(!c.full_access && c.send_on_behalf && !c.send_as);
    assert!(!snap.can_open(carol, billing) && snap.can_send_as(carol, billing));
    // SendAs allows sending on behalf too.
    assert!(snap.can_send_on_behalf(carol, billing));
    // Dave has nothing; nobody has rights on a mailbox without grants.
    assert!(!snap.mailbox_access(dave, help).any());
    assert!(!snap.mailbox_access(alice, bob).any());
    // The owner always has everything on their own mailbox.
    let own = snap.mailbox_access(bob, bob);
    assert!(own.owner && own.full_access && own.send_as);
    // Unknown ids are safe.
    assert!(!snap.mailbox_access(9999, help).any() && !snap.mailbox_access(alice, 9999).any());

    // Automapping: only FullAccess grants with automap=1.
    assert_eq!(snap.automapped_mailboxes(alice), vec![help]);
    assert!(snap.automapped_mailboxes(bob).is_empty());
    assert!(snap.automapped_mailboxes(carol).is_empty());
    let reach: Vec<i64> = snap
        .accessible_mailboxes(carol)
        .into_iter()
        .map(|(m, _)| m)
        .collect();
    assert_eq!(reach, vec![help, billing]);
    // Exchange (SetMailboxPermissionTaskBase.ApplyDelegationInternal): a FullAccess grant to a group never automaps,
    // even with AutoMapping left at its default; the members get the access only.
    e.store
        .grant_mailbox_rights(
            billing,
            Trustee::Group(everyone),
            mailbox_rights::FULL_ACCESS,
            None,
        )
        .await
        .unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    assert!(snap.can_open(carol, billing) && !snap.mailbox_access(carol, billing).automap);
    assert!(
        snap.automapped_mailboxes(carol).is_empty() && snap.automapped_mailboxes(bob).is_empty()
    );
    assert_eq!(snap.automapped_mailboxes(alice), vec![help]);

    // Removing a person from the group removes the access at once (cache follows the store).
    e.store
        .remove_group_member(support, Member::Account(bob))
        .await
        .unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    assert!(!snap.can_open(bob, help) && !snap.can_send_on_behalf(bob, help));
}

#[tokio::test]
async fn folder_rights_resolution() {
    let e = env().await;
    let (owner, bob, carol, dave) = (
        e.user("owner@example.com").await,
        e.user("bob@example.com").await,
        e.user("carol@example.com").await,
        e.user("dave@example.com").await,
    );
    let team = e.group("team", None).await;
    e.add(team, Member::Account(bob)).await;
    e.add(team, Member::Account(carol)).await;
    let inbox = e
        .store
        .folder_by_role(owner, FolderRole::Inbox)
        .await
        .unwrap();
    let cal = e
        .store
        .folder_by_role(owner, FolderRole::Calendar)
        .await
        .unwrap();
    let st = &e.store;
    st.set_folder_ace(inbox.id, Trustee::Group(team), folder_rights::ROLE_REVIEWER)
        .await
        .unwrap();
    st.set_folder_ace(
        inbox.id,
        Trustee::Account(carol),
        folder_rights::ROLE_CONTRIBUTOR,
    )
    .await
    .unwrap();
    st.set_folder_ace(inbox.id, Trustee::Default, folder_rights::ROLE_NONE)
        .await
        .unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    let fa = |u: Option<i64>, f: &ex_store::Folder| snap.folder_access(u, owner, f.id, f.role());
    // Bob: through the team only.
    let b = fa(Some(bob), &inbox);
    assert_eq!(
        (b.rights, b.reason),
        (folder_rights::ROLE_REVIEWER, FolderReason::Entry)
    );
    // Carol: direct + group are united.
    assert_eq!(
        fa(Some(carol), &inbox).rights,
        folder_rights::ROLE_REVIEWER | folder_rights::ROLE_CONTRIBUTOR
    );
    // Dave: no entry, the Default entry applies.
    let d = fa(Some(dave), &inbox);
    assert_eq!(
        (d.rights, d.reason),
        (folder_rights::ROLE_NONE, FolderReason::Default)
    );
    // Owner: everything, regardless of entries.
    assert_eq!(fa(Some(owner), &inbox).rights, folder_rights::ALL);
    assert_eq!(fa(Some(owner), &inbox).reason, FolderReason::Owner);
    // Anonymous (None) without an anonymous entry: nothing; with one: that.
    assert_eq!(fa(None, &inbox).rights, 0);
    st.set_folder_ace(inbox.id, Trustee::Anonymous, folder_rights::CREATE)
        .await
        .unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    assert_eq!(
        snap.folder_access(None, owner, inbox.id, inbox.role())
            .rights,
        folder_rights::CREATE
    );
    // A folder without ACL: nothing, except the Calendar free/busy fallback.
    let drafts = e
        .store
        .folder_by_role(owner, FolderRole::Drafts)
        .await
        .unwrap();
    assert_eq!(
        snap.folder_access(Some(dave), owner, drafts.id, drafts.role())
            .rights,
        0
    );
    let c = snap.folder_access(Some(dave), owner, cal.id, cal.role());
    assert_eq!(
        (c.rights, c.reason),
        (
            folder_rights::FREE_BUSY_SIMPLE,
            FolderReason::CalendarFallback
        )
    );
    // An explicit entry (even an empty Default) replaces the fallback.
    st.set_folder_ace(cal.id, Trustee::Default, 0)
        .await
        .unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    assert_eq!(
        snap.folder_access(Some(dave), owner, cal.id, cal.role())
            .rights,
        0
    );
    // An explicit zero entry for a user stops Default from applying to them.
    st.set_folder_ace(inbox.id, Trustee::Account(dave), 0)
        .await
        .unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    assert_eq!(
        snap.folder_access(Some(dave), owner, inbox.id, inbox.role())
            .reason,
        FolderReason::Entry
    );

    // FullAccess to the mailbox = every right on every folder, whatever the folder entries say.
    st.grant_mailbox_rights(
        owner,
        Trustee::Group(team),
        mailbox_rights::FULL_ACCESS,
        None,
    )
    .await
    .unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    let f = snap.folder_access(Some(bob), owner, drafts.id, drafts.role());
    assert_eq!(
        (f.rights, f.reason),
        (folder_rights::ALL, FolderReason::FullAccess)
    );
    assert!(f.has(folder_rights::READ_ANY | folder_rights::DELETE_ANY));
    // Through the async wrapper (looks the folder up itself).
    let d = e.dir();
    assert_eq!(
        d.folder_access(Some(bob), inbox.id).await.unwrap().rights,
        folder_rights::ALL
    );
    assert_eq!(
        d.folder_access(Some(dave), drafts.id).await.unwrap().rights,
        0
    );
    assert!(d.folder_access(Some(dave), 99999).await.is_err());
    assert_eq!(
        d.folder_access_in(Some(dave), owner, cal.id, Some(FolderRole::Calendar))
            .await
            .unwrap()
            .rights,
        0
    );
}

#[tokio::test]
async fn public_folder_rights_and_mail_delivery_permission() {
    let e = env().await;
    let (bob, eve) = (
        e.user("bob@example.com").await,
        e.user("eve@example.com").await,
    );
    let staff = e.group("staff", None).await;
    e.add(staff, Member::Account(bob)).await;
    let root = e.store.public_root().await.unwrap();
    let public = root.account_id;
    e.store
        .set_folder_ace(root.id, Trustee::Default, folder_rights::ROLE_REVIEWER)
        .await
        .unwrap();
    e.store
        .set_folder_ace(
            root.id,
            Trustee::Group(staff),
            folder_rights::ROLE_PUBLISHING_EDITOR,
        )
        .await
        .unwrap();
    let contacts = e
        .store
        .create_public_folder(root.id, "Contacts", "IPF.Contact")
        .await
        .unwrap();
    let intake = e
        .store
        .create_public_folder(root.id, "Intake", "IPF.Note")
        .await
        .unwrap();
    e.store
        .add_public_folder_address(intake.id, "intake@example.com")
        .await
        .unwrap();
    e.store
        .set_folder_ace(intake.id, Trustee::Anonymous, folder_rights::CREATE)
        .await
        .unwrap();
    e.store
        .set_folder_ace(intake.id, Trustee::Default, folder_rights::ROLE_NONE)
        .await
        .unwrap();

    let snap = e.dir().snapshot().await.unwrap();
    assert_eq!(snap.public_account_id(), Some(public));
    // Staff edit, everybody else reviews. (Bob also has a mailbox of his own; unrelated.)
    assert!(
        snap.folder_access(Some(bob), public, contacts.id, None)
            .has(folder_rights::CREATE | folder_rights::EDIT_ANY)
    );
    let eve_r = snap.folder_access(Some(eve), public, contacts.id, None);
    assert!(eve_r.has(folder_rights::READ_ANY) && !eve_r.has(folder_rights::CREATE));
    // No mailbox-level rights on the public account, nobody is its owner.
    assert!(!snap.mailbox_access(bob, public).any());
    // Mail to the folder: needs Create (external senders: the anonymous entry).
    assert!(snap.can_deliver_to_folder(None, intake.id));
    assert!(!snap.can_deliver_to_folder(None, contacts.id));
    assert!(
        !snap.can_deliver_to_folder(Some(eve), intake.id),
        "an explicit Default of None wins for internal senders without an entry"
    );
    // Resolution finds the folder by address.
    match snap.resolve("INTAKE@example.com").unwrap() {
        Recipient::PublicFolder { folder_id, .. } => assert_eq!(folder_id, intake.id),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        snap.route(&["intake@example.com", "bob@example.com"])
            .folders,
        vec![intake.id]
    );
}

// ------------------------------------------------------------------------------------------ resolution

#[tokio::test]
async fn recipient_resolution_covers_every_type() {
    let e = env().await;
    let bob = e.user("bob@example.com").await;
    e.store
        .add_address(bob, "robert@example.com")
        .await
        .unwrap();
    let help = e.kind("help@example.com", AccountKind::Shared).await;
    let room = e.kind("room1@example.com", AccountKind::Room).await;
    let proj = e
        .kind("projector@example.com", AccountKind::Equipment)
        .await;
    let team = e.group("team", Some("team@example.com")).await;
    e.store
        .add_group_alias(team, "crew@example.com")
        .await
        .unwrap();
    let dynamic = e.dynamic("sales", "Department -eq 'Sales'").await;
    let secgroup = e.group("secgroup", None).await;
    e.store
        .create_contact("ext@other.org", "Ext Person")
        .await
        .unwrap();
    let root = e.store.public_root().await.unwrap();
    let f = e
        .store
        .create_public_folder(root.id, "Intake", "IPF.Note")
        .await
        .unwrap();
    e.store
        .add_public_folder_address(f.id, "intake@example.com")
        .await
        .unwrap();
    let snap = e.dir().snapshot().await.unwrap();

    let kind = |a: &str| snap.resolve(a).map(|r| r.kind_name());
    assert_eq!(kind("bob@example.com"), Some("user"));
    assert_eq!(kind("Robert@Example.com"), Some("user"));
    assert_eq!(kind("smtp:robert@example.com"), Some("user"));
    assert_eq!(kind("SMTP: help@example.com "), Some("shared"));
    assert_eq!(kind("room1@example.com"), Some("room"));
    assert_eq!(kind("projector@example.com"), Some("equipment"));
    assert_eq!(kind("team@example.com"), Some("group"));
    assert_eq!(kind("crew@example.com"), Some("group"));
    assert_eq!(kind("sales@example.com"), Some("dynamic-group"));
    assert_eq!(kind("ext@other.org"), Some("contact"));
    assert_eq!(kind("intake@example.com"), Some("public-folder"));
    assert_eq!(kind("nobody@example.com"), None);
    assert_eq!(
        kind("public-folders@exsrv.invalid"),
        Some("public"),
        "the public folder mailbox is a directory object"
    );
    assert_eq!(kind(""), None);
    // A group without an address is not routable.
    assert_eq!(snap.resolve("secgroup"), None);
    let _ = (help, room, proj, dynamic, secgroup);
    match snap.resolve("crew@example.com").unwrap() {
        Recipient::Group(g) => assert_eq!(g.id, team),
        other => panic!("{other:?}"),
    }
    // Async wrapper.
    assert!(
        matches!(e.dir().resolve("help@example.com").await.unwrap(), Some(Recipient::Mailbox(a)) if a.kind == AccountKind::Shared)
    );
}

#[tokio::test]
async fn routing_expands_groups_and_deduplicates() {
    let e = env().await;
    let (a, b, c) = (
        e.user("a@example.com").await,
        e.user("b@example.com").await,
        e.user("c@example.com").await,
    );
    let help = e.kind("help@example.com", AccountKind::Shared).await;
    let room = e.kind("room1@example.com", AccountKind::Room).await;
    let ext = e
        .store
        .create_contact("ext@other.org", "Ext")
        .await
        .unwrap();
    let g1 = e.group("g1", Some("g1@example.com")).await;
    let g2 = e.group("g2", Some("g2@example.com")).await;
    e.add(g1, Member::Account(a)).await;
    e.add(g1, Member::Account(help)).await;
    e.add(g1, Member::Group(g2)).await;
    e.add(g2, Member::Account(b)).await;
    e.add(g2, Member::Account(a)).await;
    e.add(g2, Member::Contact(ext.id)).await;
    e.add(g2, Member::Group(g1)).await;
    let snap = e.dir().snapshot().await.unwrap();
    let d = snap.route(&[
        "g1@example.com",
        "G2@example.com",
        "a@example.com",
        "room1@example.com",
        "someone@remote.net",
        "SOMEONE@remote.net",
        "ext@other.org",
        "c@example.com",
    ]);
    assert_eq!(d.accounts, vec![a, b, c, help, room]);
    assert_eq!(
        d.external,
        vec![
            "ext@other.org".to_string(),
            "someone@remote.net".to_string()
        ]
    );
    assert_eq!(d.groups, vec![g1, g2]);
    assert!(d.folders.is_empty());
    assert_eq!(snap.route::<&str>(&[]), Default::default());
    // Routing does not consult hidden-ness: hidden mailboxes still receive mail.
    e.store.set_account_hidden(help, true).await.unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    assert!(snap.route(&["help@example.com"]).accounts.contains(&help));
}

#[tokio::test]
async fn group_delivery_restrictions() {
    let e = env().await;
    let (a, b) = (e.user("a@example.com").await, e.user("b@example.com").await);
    let allowed = e.group("allowed", None).await;
    e.add(allowed, Member::Account(b)).await;
    let open = e.group("open", Some("open@example.com")).await;
    let internal = e.group("internal", Some("internal@example.com")).await;
    let restricted = e.group("restricted", Some("restricted@example.com")).await;
    e.store
        .update_group(
            internal,
            ex_store::GroupUpdate {
                internal_only: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    e.store
        .add_group_sender(restricted, Trustee::Account(a))
        .await
        .unwrap();
    e.store
        .add_group_sender(restricted, Trustee::Group(allowed))
        .await
        .unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    assert_eq!(snap.check_group_sender(open, Sender::External), Ok(()));
    assert_eq!(
        snap.check_group_sender(internal, Sender::External),
        Err(Refusal::InternalOnly)
    );
    assert_eq!(
        snap.check_group_sender(internal, Sender::Account(a)),
        Ok(())
    );
    assert_eq!(
        snap.check_group_sender(restricted, Sender::Account(a)),
        Ok(())
    );
    assert_eq!(
        snap.check_group_sender(restricted, Sender::Account(b)),
        Ok(()),
        "through the allowed group"
    );
    assert_eq!(
        snap.check_group_sender(restricted, Sender::External),
        Err(Refusal::SenderNotAllowed)
    );
    let c = e.user("c@example.com").await;
    let snap = e.dir().snapshot().await.unwrap();
    assert_eq!(
        snap.check_group_sender(restricted, Sender::Account(c)),
        Err(Refusal::SenderNotAllowed)
    );
    assert!(Refusal::InternalOnly.to_string().contains("inside"));
}

#[tokio::test]
async fn room_lists_rooms_and_the_address_list() {
    let e = env().await;
    let _bob = e.user("bob@example.com").await;
    let r1 = e.kind("room-b@example.com", AccountKind::Room).await;
    let r2 = e.kind("room-a@example.com", AccountKind::Room).await;
    let r3 = e.kind("room-c@example.com", AccountKind::Room).await;
    let eq = e
        .kind("projector@example.com", AccountKind::Equipment)
        .await;
    let _help = e.kind("help@example.com", AccountKind::Shared).await;
    e.store.set_account_hidden(r3, true).await.unwrap();
    e.store
        .set_attr(r1, "capacity", "8", Source::Local)
        .await
        .unwrap();
    let hq = e
        .store
        .create_group(NewGroup {
            name: "hq-rooms".into(),
            address: Some("hq-rooms@example.com".into()),
            display_name: "HQ Rooms".into(),
            room_list: true,
            ..Default::default()
        })
        .await
        .unwrap()
        .id;
    let hidden_list = e
        .store
        .create_group(NewGroup {
            name: "secret".into(),
            address: Some("secret@example.com".into()),
            display_name: "Secret".into(),
            room_list: true,
            ..Default::default()
        })
        .await
        .unwrap()
        .id;
    e.store
        .update_group(
            hidden_list,
            ex_store::GroupUpdate {
                hidden: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let plain = e.group("plain", Some("plain@example.com")).await;
    for r in [r1, r2, r3, eq] {
        e.add(hq, Member::Account(r)).await;
    }
    let nested = e.group("annex", None).await;
    e.add(nested, Member::Account(r2)).await;
    e.add(hq, Member::Group(nested)).await;
    let snap = e.dir().snapshot().await.unwrap();
    let lists: Vec<i64> = snap.room_lists().iter().map(|g| g.id).collect();
    assert_eq!(
        lists,
        vec![hq],
        "hidden and non-room-list groups are not offered"
    );
    let rooms: Vec<&str> = snap
        .rooms_of(hq)
        .iter()
        .map(|a| a.address.as_str())
        .collect();
    assert_eq!(
        rooms,
        vec![
            "room-a@example.com",
            "room-b@example.com",
            "room-c@example.com"
        ],
        "equipment is not a room; sorted by name"
    );
    assert_eq!(snap.account(r1).unwrap().attr("capacity"), Some("8"));
    let _ = plain;

    // Address list: hidden objects and address-less groups are left out.
    let gal = snap.gal();
    let addrs: Vec<&str> = gal.iter().map(|g| g.address.as_str()).collect();
    assert!(
        addrs.contains(&"help@example.com")
            && addrs.contains(&"room-a@example.com")
            && addrs.contains(&"hq-rooms@example.com")
    );
    assert!(!addrs.contains(&"room-c@example.com") && !addrs.contains(&"secret@example.com"));
    assert!(gal.iter().any(
        |g| g.address == "room-a@example.com" && g.kind == GalKind::Mailbox(AccountKind::Room)
    ));
    assert!(gal.iter().any(|g| g.address == "hq-rooms@example.com"
        && g.kind
            == GalKind::Group {
                room_list: true,
                dynamic: false
            }));
    assert_eq!(gal.len(), addrs.len());
}

#[tokio::test]
async fn booking_standing_uses_lists_and_groups() {
    let e = env().await;
    let (alice, bob, carol, dave) = (
        e.user("alice@example.com").await,
        e.user("bob@example.com").await,
        e.user("carol@example.com").await,
        e.user("dave@example.com").await,
    );
    let room = e.kind("room1@example.com", AccountKind::Room).await;
    let execs = e.group("execs", None).await;
    e.add(execs, Member::Account(bob)).await;
    let mut p = e.store.booking_policy(room).await.unwrap().unwrap();
    p.all_book_in_policy = false;
    e.store.set_booking_policy(room, &p).await.unwrap();
    e.store
        .add_booking_trustee(room, BookingList::Book, Trustee::Group(execs))
        .await
        .unwrap();
    e.store
        .add_booking_trustee(room, BookingList::Request, Trustee::Account(carol))
        .await
        .unwrap();
    e.store
        .add_booking_trustee(room, BookingList::OutOfPolicy, Trustee::Account(carol))
        .await
        .unwrap();
    e.store
        .add_booking_trustee(room, BookingList::Delegate, Trustee::Account(alice))
        .await
        .unwrap();
    e.store
        .add_booking_trustee(room, BookingList::Delegate, Trustee::Group(execs))
        .await
        .unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    assert!(snap.booking_standing(Some(bob), room).may_book);
    let c = snap.booking_standing(Some(carol), room);
    assert!(!c.may_book && c.may_request && c.may_request_out_of_policy);
    let d = snap.booking_standing(Some(dave), room);
    assert!(!d.may_book && !d.may_request && !d.may_request_out_of_policy);
    assert!(
        !snap.booking_standing(None, room).may_book,
        "outsiders never auto-book"
    );
    assert_eq!(snap.booking_delegates(room), vec![alice, bob]);
    // Everybody may book once all_book_in is set.
    p.all_book_in_policy = true;
    e.store.set_booking_policy(room, &p).await.unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    assert!(snap.booking_standing(Some(dave), room).may_book);
    assert!(!snap.booking_standing(None, room).may_book);
    // Non-resources have no policy and nobody may book.
    assert_eq!(snap.booking_policy(alice), None);
    assert_eq!(snap.booking_standing(Some(bob), alice), Default::default());
    assert!(
        e.dir()
            .booking_standing(Some(dave), room)
            .await
            .unwrap()
            .may_book
    );
}

// ------------------------------------------------------------------------------------------ cache

#[tokio::test]
async fn cache_is_invalidated_by_store_events_without_polling() {
    let e = env().await;
    // Polling effectively off: only events can refresh it.
    let dir = Directory::with_options(
        e.store.clone(),
        Options {
            poll_interval: Duration::from_secs(3600),
        },
    );
    let bob = e.user("bob@example.com").await;
    assert!(dir.resolve("bob@example.com").await.unwrap().is_some());
    assert_eq!(dir.reloads(), 1);
    // Unchanged directory: no reload however often it is asked.
    for _ in 0..10 {
        dir.resolve("bob@example.com").await.unwrap();
    }
    assert_eq!(dir.reloads(), 1);

    // A change through the same Store handle is visible on the very next call.
    let help = e.kind("help@example.com", AccountKind::Shared).await;
    assert!(dir.resolve("help@example.com").await.unwrap().is_some());
    assert_eq!(dir.reloads(), 2);
    e.store
        .grant_mailbox_rights(help, Trustee::Account(bob), mailbox_rights::SEND_AS, None)
        .await
        .unwrap();
    assert!(dir.can_send_as(bob, help).await.unwrap());
    e.store
        .revoke_mailbox_rights(help, Trustee::Account(bob), mailbox_rights::SEND_AS)
        .await
        .unwrap();
    assert!(!dir.can_send_as(bob, help).await.unwrap());
    // Group edits, attribute edits and folder ACL edits too.
    let g = e.group("g", Some("g@example.com")).await;
    assert_eq!(
        dir.route(&["g@example.com"]).await.unwrap().accounts,
        Vec::<i64>::new()
    );
    e.add(g, Member::Account(bob)).await;
    assert_eq!(
        dir.route(&["g@example.com"]).await.unwrap().accounts,
        vec![bob]
    );
    let dynamic = e.dynamic("sales", "Department -eq 'Sales'").await;
    assert!(!dir.snapshot().await.unwrap().is_member(bob, dynamic));
    e.store
        .set_attr(bob, "department", "Sales", Source::Local)
        .await
        .unwrap();
    assert!(dir.snapshot().await.unwrap().is_member(bob, dynamic));
    let inbox = e
        .store
        .folder_by_role(help, FolderRole::Inbox)
        .await
        .unwrap();
    assert_eq!(
        dir.folder_access(Some(bob), inbox.id).await.unwrap().rights,
        0
    );
    e.store
        .set_folder_ace(inbox.id, Trustee::Account(bob), folder_rights::ROLE_EDITOR)
        .await
        .unwrap();
    assert_eq!(
        dir.folder_access(Some(bob), inbox.id).await.unwrap().rights,
        folder_rights::ROLE_EDITOR
    );
    // Message traffic does not reload the directory.
    let before = dir.reloads();
    e.store
        .append_message(
            bob,
            e.store
                .folder_by_role(bob, FolderRole::Inbox)
                .await
                .unwrap()
                .id,
            b"Subject: x\r\n\r\nbody",
            ex_store::Flags::default(),
            &[],
            None,
        )
        .await
        .unwrap();
    dir.resolve("bob@example.com").await.unwrap();
    assert_eq!(dir.reloads(), before);
}

#[tokio::test]
async fn cache_notices_changes_made_by_another_process() {
    let e = env().await;
    let dir = e.dir(); // poll interval zero: checks the change counter on every call
    e.user("bob@example.com").await;
    assert!(dir.resolve("carol@example.com").await.unwrap().is_none());
    let reloads = dir.reloads();
    // A second handle on the same database: its events do not reach `dir`, only the counter does.
    let other = Store::open(e._dir.path()).await.unwrap();
    other
        .create_account("carol@example.com", "Carol", None)
        .await
        .unwrap();
    assert!(dir.resolve("carol@example.com").await.unwrap().is_some());
    assert_eq!(dir.reloads(), reloads + 1);
    // Nothing changed: the counter check does not reload.
    dir.resolve("carol@example.com").await.unwrap();
    assert_eq!(dir.reloads(), reloads + 1);

    // With a long poll interval the other process's change stays invisible until the interval ends or invalidate().
    let slow = Directory::with_options(
        e.store.clone(),
        Options {
            poll_interval: Duration::from_secs(3600),
        },
    );
    assert!(slow.resolve("dave@example.com").await.unwrap().is_none());
    other
        .create_account("dave@example.com", "Dave", None)
        .await
        .unwrap();
    assert!(slow.resolve("dave@example.com").await.unwrap().is_none());
    slow.invalidate();
    assert!(slow.resolve("dave@example.com").await.unwrap().is_some());
}

#[tokio::test]
async fn concurrent_queries_share_one_reload() {
    let e = env().await;
    for i in 0..20 {
        e.user(&format!("u{i}@example.com")).await;
    }
    let dir = Directory::with_options(
        e.store.clone(),
        Options {
            poll_interval: Duration::from_secs(3600),
        },
    );
    let mut tasks = Vec::new();
    for _ in 0..16 {
        let d = dir.clone();
        tasks.push(tokio::spawn(async move {
            d.snapshot().await.unwrap().accounts().count()
        }));
    }
    for t in tasks {
        assert_eq!(t.await.unwrap(), 20);
    }
    assert_eq!(dir.reloads(), 1);
}

#[tokio::test]
async fn categorize_expands_once_and_applies_restrictions_per_group() {
    let e = env().await;
    let (a, b, c) = (
        e.user("a@example.com").await,
        e.user("b@example.com").await,
        e.user("c@example.com").await,
    );
    let contact = e
        .store
        .create_contact("far@other.org", "Far")
        .await
        .unwrap()
        .id;
    // outer -> {a, inner, contact}; inner -> {b, outer (cycle), a}; gated (sender list: a) -> {c}
    let outer = e.group("outer", Some("outer@example.com")).await;
    let inner = e.group("inner", Some("inner@example.com")).await;
    let gated = e.group("gated", Some("gated@example.com")).await;
    for m in [
        Member::Account(a),
        Member::Group(inner),
        Member::Contact(contact),
    ] {
        e.add(outer, m).await;
    }
    for m in [Member::Account(b), Member::Group(outer), Member::Account(a)] {
        e.add(inner, m).await;
    }
    e.add(gated, Member::Account(c)).await;
    e.store
        .add_group_sender(gated, Trustee::Account(a))
        .await
        .unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    let anyone = SenderContext {
        account: None,
        authenticated: false,
        ..Default::default()
    };
    let cat = snap.categorize(
        anyone,
        &[
            "OUTER@example.com",
            "outer@example.com",
            "a@example.com",
            "who@nowhere.org",
        ],
    );
    assert_eq!(cat.delivery.accounts, [a, b]);
    assert_eq!(cat.delivery.external, ["far@other.org"]);
    assert_eq!(cat.unresolved, ["who@nowhere.org"]);
    assert!(cat.failures.is_empty());
    // A refusing group fails alone; the unresolved sender is never on a sender list.
    let cat = snap.categorize(anyone, &["gated@example.com", "b@example.com"]);
    assert_eq!(cat.delivery.accounts, [b]);
    assert_eq!(cat.failures.len(), 1);
    assert_eq!(
        (cat.failures[0].address.as_str(), cat.failures[0].reason),
        ("gated@example.com", FailureReason::GroupRestricted)
    );
    let cat = snap.categorize(
        SenderContext {
            account: Some(a),
            authenticated: true,
            ..Default::default()
        },
        &["gated@example.com"],
    );
    assert_eq!(cat.delivery.accounts, [c]);
    // "Require sender authentication" is judged on the connection, whoever the address belongs to; it is checked first.
    e.store
        .update_group(
            gated,
            ex_store::GroupUpdate {
                internal_only: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    let cat = snap.categorize(
        SenderContext {
            account: Some(a),
            authenticated: false,
            ..Default::default()
        },
        &["gated@example.com"],
    );
    assert_eq!(
        cat.failures[0].reason,
        FailureReason::GroupRequiresAuthentication
    );
    let cat = snap.categorize(
        SenderContext {
            account: None,
            authenticated: false,
            ..Default::default()
        },
        &["gated@example.com"],
    );
    assert_eq!(
        cat.failures[0].reason,
        FailureReason::GroupRequiresAuthentication
    );
}

#[tokio::test]
async fn send_permission_prefers_send_as_and_counts_group_grants() {
    let e = env().await;
    let (a, b, c, d) = (
        e.user("a@example.com").await,
        e.user("b@example.com").await,
        e.user("c@example.com").await,
        e.user("d@example.com").await,
    );
    let shared = e.kind("help@example.com", AccountKind::Shared).await;
    let team = e.group("team", None).await;
    e.add(team, Member::Account(b)).await;
    e.store
        .grant_mailbox_rights(
            shared,
            Trustee::Account(a),
            mailbox_rights::SEND_AS | mailbox_rights::SEND_ON_BEHALF,
            None,
        )
        .await
        .unwrap();
    e.store
        .grant_mailbox_rights(
            shared,
            Trustee::Group(team),
            mailbox_rights::SEND_ON_BEHALF,
            None,
        )
        .await
        .unwrap();
    e.store
        .grant_mailbox_rights(
            shared,
            Trustee::Account(c),
            mailbox_rights::FULL_ACCESS,
            None,
        )
        .await
        .unwrap();
    e.store
        .add_address(shared, "support@example.com")
        .await
        .unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    assert_eq!(
        snap.send_permission(a, "HELP@example.com"),
        SendPermission::SendAs
    );
    assert_eq!(
        snap.send_permission(a, "support@example.com"),
        SendPermission::SendAs,
        "aliases too"
    );
    assert_eq!(
        snap.send_permission(b, "help@example.com"),
        SendPermission::SendOnBehalf
    );
    assert_eq!(
        snap.send_permission(c, "help@example.com"),
        SendPermission::Denied,
        "FullAccess is neither"
    );
    assert_eq!(
        snap.send_permission(d, "help@example.com"),
        SendPermission::Denied
    );
    assert_eq!(
        snap.send_permission(d, "D@example.com"),
        SendPermission::Own
    );
    assert_eq!(
        snap.send_permission(a, "nobody@example.com"),
        SendPermission::Denied
    );
}

// ------------------------------------------------------------------------------------------ calendar configuration

#[tokio::test]
async fn stored_calendar_settings_convert_to_the_booking_engines_configuration() {
    use ex_cal::booking::{CalendarConfiguration, CalendarProcessing};
    let e = env().await;
    let alice = e.user("alice@example.com").await;
    let room = e.kind("room@example.com", AccountKind::Room).await;
    let staff = e.group("staff", Some("staff@example.com")).await;
    let snap = e.dir().snapshot().await.unwrap();
    // A mailbox without stored settings has the schema defaults (the same as ex_cal's).
    assert_eq!(
        snap.calendar_configuration(alice).unwrap(),
        CalendarConfiguration::default()
    );
    // New rooms too: AutoUpdate until Set-CalendarProcessing -AutomateProcessing AutoAccept (as the lab shows).
    assert_eq!(
        snap.calendar_configuration(room)
            .unwrap()
            .automate_processing,
        CalendarProcessing::AutoUpdate
    );
    assert!(snap.calendar_configuration(9999).is_none());
    // The conversion loses nothing, in both directions.
    let c = CalendarConfiguration {
        automate_processing: CalendarProcessing::AutoAccept,
        booking_window_in_days: 30,
        add_additional_response: true,
        additional_response: Some("hello".into()),
        skip_processing: true,
        ..CalendarConfiguration::default()
    };
    let stored = ex_directory::calendar::from_configuration(&c);
    e.store.set_booking_policy(room, &stored).await.unwrap();
    e.store
        .add_booking_trustee(room, BookingList::Book, Trustee::Group(staff))
        .await
        .unwrap();
    e.store
        .add_booking_trustee(room, BookingList::Request, Trustee::Account(alice))
        .await
        .unwrap();
    let got = e
        .dir()
        .snapshot()
        .await
        .unwrap()
        .calendar_configuration(room)
        .unwrap();
    assert_eq!(got.book_in_policy, vec!["staff@example.com".to_owned()]);
    assert_eq!(got.request_in_policy, vec!["alice@example.com".to_owned()]);
    let mut want = c;
    want.book_in_policy = got.book_in_policy.clone();
    want.request_in_policy = got.request_in_policy.clone();
    assert_eq!(got, want);
}

// ------------------------------------------------------------------------------------------ legacyExchangeDN

#[tokio::test]
async fn a_legacy_dn_resolves_by_the_derived_dn_or_an_x500_proxy_address() {
    let e = env().await;
    let alice = e.user("alice@example.com").await;
    e.store.add_address(alice, "al@example.com").await.unwrap();
    let sales = e.group("sales", Some("sales@example.com")).await;
    let old = "/o=Old/ou=First Administrative Group/cn=Recipients/cn=alice";
    let old_group = "/o=Old/ou=First Administrative Group/cn=Recipients/cn=sales";
    e.store
        .set_attr(
            alice,
            "x500_addresses",
            &format!("{old}\n/o=Older/cn=a"),
            Source::Local,
        )
        .await
        .unwrap();
    e.store
        .set_group_attr(sales, "x500_addresses", old_group)
        .await
        .unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    // exmail's own DN of the primary address and of an alias.
    for addr in ["alice@example.com", "al@example.com"] {
        assert!(
            matches!(snap.resolve_legacy_dn(&ex_core::ids::legacy_dn(addr)), Some(Recipient::Mailbox(a)) if a.id == alice),
            "{addr}"
        );
    }
    assert!(
        matches!(snap.resolve_legacy_dn(&ex_core::ids::legacy_dn("sales@example.com").to_ascii_uppercase()), Some(Recipient::Group(g)) if g.id == sales)
    );
    // The old organization's DN, any case, also the second value.
    assert!(
        matches!(snap.resolve_legacy_dn(&old.to_ascii_uppercase()), Some(Recipient::Mailbox(a)) if a.id == alice)
    );
    assert!(
        matches!(snap.resolve_legacy_dn("/o=Older/cn=A"), Some(Recipient::Mailbox(a)) if a.id == alice)
    );
    assert!(
        matches!(snap.resolve_legacy_dn(old_group), Some(Recipient::Group(g)) if g.id == sales)
    );
    assert_eq!(
        snap.account_x500(alice),
        vec![old.to_owned(), "/o=Older/cn=a".to_owned()]
    );
    assert_eq!(snap.group_x500(sales), vec![old_group.to_owned()]);
    // Unknown DNs and anything that is not a DN resolve nothing.
    assert!(
        snap.resolve_legacy_dn("/o=Old/cn=Recipients/cn=nobody")
            .is_none()
    );
    assert!(snap.resolve_x500("alice@example.com").is_none());
}

/// ForwardingAddress in the categorizer: a plain forward replaces the mailbox, DeliverToMailboxAndForward keeps it;
/// a loop is reported only when every step of it was a plain forward, else it ends silently; a vanished target fails
/// the mailbox unless it keeps its copy.
#[tokio::test]
async fn forwarding_address_in_the_categorizer() {
    let e = env().await;
    let a = e.user("a@example.com").await;
    let b = e.user("b@example.com").await;
    let c = e.user("c@example.com").await;
    let set = |id: i64, name: &'static str, v: String| {
        let s = e.store.clone();
        async move { s.set_attr(id, name, &v, Source::Local).await.unwrap() }
    };
    let anyone = SenderContext { account: None, authenticated: false, ..Default::default() };
    // a -> b (plain): b only, with the history of the forward.
    set(a, "forwarding_address", format!("account:{b}")).await;
    let snap = e.dir().snapshot().await.unwrap();
    let cat = snap.categorize(anyone, &["a@example.com"]);
    assert_eq!(cat.delivery.accounts, [b]);
    assert_eq!(cat.redirects.len(), 1);
    assert_eq!((cat.redirects[0].original.as_str(), cat.redirects[0].target.as_str()), ("a@example.com", "b@example.com"));
    assert_eq!(cat.histories[&b][0].kind, ex_directory::HistoryType::Forwarded);
    assert!(cat.failures.is_empty());
    // b -> a too: a plain loop is reported against the mailbox met twice.
    set(b, "forwarding_address", format!("account:{a}")).await;
    let snap = e.dir().snapshot().await.unwrap();
    let cat = snap.categorize(anyone, &["a@example.com"]);
    assert!(cat.delivery.accounts.is_empty());
    assert_eq!(cat.failures.len(), 1);
    assert_eq!((cat.failures[0].address.as_str(), cat.failures[0].reason), ("a@example.com", FailureReason::ForwardingLoop));
    // a keeps its copy: the loop back to a is not reported, a gets one copy, b none.
    set(a, "deliver_to_mailbox_and_forward", "true".into()).await;
    let snap = e.dir().snapshot().await.unwrap();
    let cat = snap.categorize(anyone, &["a@example.com"]);
    assert_eq!(cat.delivery.accounts, [a]);
    assert!(cat.failures.is_empty());
    assert_eq!(cat.redirect_handled, [a]);
    // An earlier pass marked the message handled: no forwarding at all.
    let state = ex_directory::MessageState { redirect_handled: true, ..Default::default() };
    let cat = snap.categorize_with(anyone, &["b@example.com"], &state);
    assert_eq!(cat.delivery.accounts, [b]);
    // A target without an address fails a plain forward (5.2.14) and is ignored with DeliverToMailboxAndForward.
    let bare = e.group("bare", None).await;
    set(c, "forwarding_address", format!("group:{bare}")).await;
    let snap = e.dir().snapshot().await.unwrap();
    let cat = snap.categorize(anyone, &["c@example.com"]);
    assert!(cat.delivery.accounts.is_empty());
    assert_eq!(cat.failures[0].reason, FailureReason::ForwardingTargetNotFound);
    set(c, "deliver_to_mailbox_and_forward", "true".into()).await;
    let snap = e.dir().snapshot().await.unwrap();
    assert_eq!(snap.categorize(anyone, &["c@example.com"]).delivery.accounts, [c]);
    // Removing the target removes the link (as AD does with altRecipient): c gets its mail again.
    let d = e.user("d@example.com").await;
    set(c, "forwarding_address", format!("account:{d}")).await;
    set(c, "deliver_to_mailbox_and_forward", "false".into()).await;
    e.store.delete_account(d).await.unwrap();
    let snap = e.dir().snapshot().await.unwrap();
    assert_eq!(snap.account(c).unwrap().attr("forwarding_address"), None);
    assert_eq!(snap.categorize(anyone, &["c@example.com"]).delivery.accounts, [c]);
}
