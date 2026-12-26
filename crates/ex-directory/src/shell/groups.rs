//! Distribution group cmdlets and the shared group object.

use super::args::Bound;
use super::common::*;
use super::fmt::{Cell, Obj};
use super::lookup::{self, Many, Miss, Scope};
use super::mailbox::select;
use super::{Ctx, Error, Out};
use crate::snapshot::{Snapshot, Target};
use ex_store::{GroupList, GroupUpdate, Member, NewGroup, Source, Trustee, attrs, mailbox_rights};

const GROUP_VIEW: &[&str] = &["Name", "DisplayName", "GroupType", "PrimarySmtpAddress"];
const NAME_TYPE: &[&str] = &["Name", "RecipientType"];

fn names(ctx: &Ctx<'_>, snap: &Snapshot, ts: impl IntoIterator<Item = Trustee>) -> Cell {
    Cell::multi(
        ts.into_iter()
            .filter_map(owner_target_of)
            .map(|t| lookup::identity_of(ctx, snap, t)),
    )
}

/// The object `Get-DistributionGroup` shows.
pub(crate) fn group_obj(ctx: &Ctx<'_>, snap: &Snapshot, id: i64) -> Option<Obj> {
    let g = snap.group(id)?.clone();
    let mut o = recipient_obj(ctx, snap, Target::Group(id))?;
    let accept = snap.group_senders(id);
    let reject = snap.group_rejects(id);
    let from = |ts: &[Trustee], group: bool| {
        ts.iter()
            .copied()
            .filter(move |t| matches!(t, Trustee::Group(_)) == group)
            .collect::<Vec<_>>()
    };
    let behalf = snap
        .group_grants(id)
        .iter()
        .filter(|x| x.rights & mailbox_rights::SEND_ON_BEHALF != 0)
        .map(|x| x.trustee)
        .collect::<Vec<_>>();
    let members: Vec<String> = snap
        .direct_members(id)
        .iter()
        .filter_map(|m| member_target(*m))
        .filter_map(|t| snap.facts(t))
        .map(|f| f.name)
        .collect();
    o = o
        .with(
            "GroupType",
            Cell::text(if g.security {
                "Universal, SecurityEnabled"
            } else {
                "Universal"
            }),
        )
        .with(
            "ManagedBy",
            Cell::multi(snap.group_owners(id).iter().copied().filter_map(owner_target_of).map(|t| lookup::identity_of(ctx, snap, t))),
        )
        .with("MemberJoinRestriction", Cell::text(&g.member_join))
        .with("MemberDepartRestriction", Cell::text(&g.member_depart))
        .with(
            "RequireSenderAuthenticationEnabled",
            Cell::Bool(g.internal_only),
        )
        .with(
            "ReportToOriginatorEnabled",
            Cell::Bool(g.report_to_originator),
        )
        .with("ReportToManagerEnabled", Cell::Bool(g.report_to_manager))
        .with(
            "SendOofMessageToOriginatorEnabled",
            Cell::Bool(g.send_oof_to_originator),
        )
        .with(
            "AcceptMessagesOnlyFrom",
            names(ctx, snap, from(accept, false)),
        )
        .with(
            "AcceptMessagesOnlyFromDLMembers",
            names(ctx, snap, from(accept, true)),
        )
        .with(
            "AcceptMessagesOnlyFromSendersOrMembers",
            names(ctx, snap, accept.iter().copied()),
        )
        .with("RejectMessagesFrom", names(ctx, snap, from(reject, false)))
        .with(
            "RejectMessagesFromDLMembers",
            names(ctx, snap, from(reject, true)),
        )
        .with(
            "RejectMessagesFromSendersOrMembers",
            names(ctx, snap, reject.iter().copied()),
        )
        .with("GrantSendOnBehalfTo", names(ctx, snap, behalf))
        .with("MembersName", Cell::multi(members));
    Some(o)
}

pub(crate) fn member_target(m: Member) -> Option<Target> {
    Some(match m {
        Member::Account(i) => Target::Account(i),
        Member::Group(i) => Target::Group(i),
        Member::Contact(i) => Target::Contact(i),
    })
}

pub(crate) fn member_of_target(t: Target) -> Option<Member> {
    member_of(t)
}

fn member_of(t: Target) -> Option<Member> {
    match t {
        Target::Account(i) => Some(Member::Account(i)),
        Target::Group(i) => Some(Member::Group(i)),
        Target::Contact(i) => Some(Member::Contact(i)),
        Target::PublicFolder(_) => None,
    }
}

/// Finds a mail-enabled group (not a dynamic one).
pub(crate) fn one_group(ctx: &Ctx<'_>, snap: &Snapshot, ident: &str) -> Result<i64, Error> {
    match lookup::find_one(ctx, snap, ident, Scope::Group, Miss::Object, Many::Entries)? {
        Target::Group(id) => Ok(id),
        _ => Err(lookup::miss_error(ctx, ident, Miss::Object)),
    }
}

fn check_restrictions(security: bool, join: &str, depart: &str) -> Result<(), Error> {
    if security {
        if !matches!(join, "Closed" | "ApprovalRequired") {
            return Err(Error::new(
                "Members can't add themselves to security groups. Please set the group to Closed or Owner Approval for requests to join.",
            ));
        }
        if depart != "Closed" {
            return Err(Error::new(
                "Members can't remove themselves from security groups. Please set the group to Closed for requests to leave.",
            ));
        }
    }
    Ok(())
}

pub(crate) async fn new_group(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    super::ou::check(ctx, &b)?;
    let snap = ctx.snapshot().await?;
    let name = b.str("Name").unwrap_or_default().to_owned();
    let security = b.str("Type") == Some("Security");
    if b.switch("RoomList") && security {
        return Err(Error::new(format!(
            "Can't create room list \"{name}\". Room lists should not be security groups."
        )));
    }
    if lookup::name_taken(&snap, &name, None) {
        return Err(lookup::exists_error(ctx, &name));
    }
    let alias = b
        .str("Alias")
        .map(str::to_owned)
        .unwrap_or_else(|| alias_of(&name));
    let address = match b.str("PrimarySmtpAddress") {
        Some(a) => {
            let a = check_smtp(a)?;
            if snap.resolve(&a).is_some() {
                return Err(lookup::address_taken_error(ctx, &snap, &a));
            }
            a
        }
        None => default_address(ctx, &snap, &alias),
    };
    let owners = lookup::find_each(
        ctx,
        &snap,
        &b.list("ManagedBy"),
        Scope::Recipient,
        Miss::Recipient,
        Many::Recipients,
    )?;
    check_owner_types(ctx, &snap, &name, &owners)?;
    let members = lookup::find_each(
        ctx,
        &snap,
        &b.list("Members"),
        Scope::Member,
        Miss::Recipient,
        Many::Recipients,
    )?;
    let join = b
        .str("MemberJoinRestriction")
        .unwrap_or("Closed")
        .to_owned();
    let depart = b
        .str("MemberDepartRestriction")
        .unwrap_or(if security { "Closed" } else { "Open" })
        .to_owned();
    check_restrictions(security, &join, &depart)?;
    let g = ctx
        .store
        .create_group(NewGroup {
            name: name.clone(),
            address: Some(address),
            display_name: b.str("DisplayName").unwrap_or(&name).to_owned(),
            room_list: b.switch("RoomList"),
            security,
            member_join: Some(join),
            member_depart: Some(depart),
            internal_only: b.bool("RequireSenderAuthenticationEnabled").unwrap_or(true),
            source: Source::Local,
            ..NewGroup::default()
        })
        .await?;
    let t = Target::Group(g.id);
    set_attr(ctx, t, attrs::NAME, Some(&name)).await?;
    set_attr(ctx, t, attrs::ALIAS, Some(&alias)).await?;
    // A group without an explicit primary address follows the default address policy.
    if b.str("PrimarySmtpAddress").is_none() {
        set_attr(ctx, t, crate::objprops::POLICIES_INCLUDED, Some("{26491cfc-9e50-4857-861b-0cb8df22b5d7}")).await?;
    }
    if let Some(n) = b.str("Notes") {
        set_attr(ctx, t, attrs::NOTES, Some(n)).await?;
    }
    let owner_trustees = owner_trustees_of(&owners);
    ctx.store
        .set_group_list(g.id, GroupList::Owner, &owner_trustees)
        .await?;
    // A room list accepts messages from its owners only.
    if b.switch("RoomList") && !owner_trustees.is_empty() {
        ctx.store
            .set_group_list(g.id, GroupList::Accept, &owner_trustees)
            .await?;
    }
    let mut all = members;
    if b.switch("CopyOwnerToMember") {
        for o in owners {
            if !all.contains(&o) {
                all.push(o);
            }
        }
    }
    for m in all {
        if let Some(m) = member_of(m) {
            ctx.store.add_group_member(g.id, m, Source::Local).await?;
        }
    }
    let snap = ctx.snapshot().await?;
    if let Err(e) = super::moderation::apply(ctx, &snap, t, &b).await {
        let _ = ctx.store.delete_group(g.id).await;
        return Err(e);
    }
    let snap = ctx.snapshot().await?;
    Ok(Out::table(
        group_obj(ctx, &snap, g.id).map(|o| super::mailtip::with_cells(&snap, Target::Group(g.id), o)).into_iter().collect(),
        GROUP_VIEW,
    ))
}

pub(crate) async fn set_group(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    if let Some(m) = b.multi("ManagedBy")
        && m.replace.as_ref().is_some_and(Vec::is_empty)
    {
        return Err(Error::new("The ManagedBy property can't be empty. A group must have at least one owner."));
    }
    let snap = ctx.snapshot().await?;
    let id = one_group(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    set_group_common(ctx, &snap, id, &b).await?;
    Ok(Out::none())
}

/// What `Set-DistributionGroup` and `Set-DynamicDistributionGroup` have in common.
pub(crate) async fn set_group_common(
    ctx: &Ctx<'_>,
    snap: &Snapshot,
    id: i64,
    b: &Bound,
) -> Result<(), Error> {
    super::restrictions::check_conflicts(b)?;
    // The delivery restriction lists, resolved and type-checked before anything is written.
    let stored = |l: &[Trustee]| l.iter().copied().filter_map(owner_target_of).collect::<Vec<_>>();
    let accept_list = super::restrictions::list(ctx, snap, stored(snap.group_senders(id)), b, super::restrictions::ACCEPT)?;
    let reject_list = super::restrictions::list(ctx, snap, stored(snap.group_rejects(id)), b, super::restrictions::REJECT)?;
    let g = snap
        .group(id)
        .ok_or_else(|| Error::new("group vanished"))?
        .clone();
    let t = Target::Group(id);
    super::mailtip::apply(ctx, snap, t, b).await?;
    let mut up = GroupUpdate::default();
    if let Some(name) = b.str("Name") {
        if lookup::name_taken(snap, name, Some(t)) {
            return Err(lookup::exists_error(ctx, name));
        }
        up.name = Some(name.to_owned());
    }
    up.display_name = b.str("DisplayName").map(str::to_owned);
    if let Some(p) = b.str("PrimarySmtpAddress").or(b.str("WindowsEmailAddress")) {
        let p = check_smtp(p)?;
        if let Some(other) = snap.resolve(&p)
            && !matches!(&other, crate::Recipient::Group(x) if x.id == id)
        {
            return Err(lookup::address_taken_error(ctx, snap, &p));
        }
        up.address = Some(Some(p));
    }
    let join = b.str("MemberJoinRestriction").map(str::to_owned);
    let depart = b.str("MemberDepartRestriction").map(str::to_owned);
    check_restrictions(
        g.security,
        join.as_deref().unwrap_or(&g.member_join),
        depart.as_deref().unwrap_or(&g.member_depart),
    )?;
    up.member_join = join;
    up.member_depart = depart;
    up.internal_only = b.bool("RequireSenderAuthenticationEnabled");
    up.report_to_originator = b.bool("ReportToOriginatorEnabled");
    up.report_to_manager = b.bool("ReportToManagerEnabled");
    up.send_oof_to_originator = b.bool("SendOofMessageToOriginatorEnabled");
    up.hidden = b.bool("HiddenFromAddressListsEnabled");
    if b.has("RoomList") && !g.is_dynamic() {
        if b.switch("RoomList") && g.security {
            return Err(Error::new(format!(
                "Can't create room list \"{}\". Room lists should not be security groups.",
                g.name
            )));
        }
        up.room_list = Some(b.switch("RoomList"));
    }
    ctx.store.update_group(id, up).await?;
    super::moderation::apply(ctx, snap, t, b).await?;
    if let Some(alias) = b.str("Alias") {
        set_attr(ctx, t, attrs::ALIAS, Some(alias)).await?;
    }
    if let Some(n) = b.str("Notes") {
        set_attr(ctx, t, attrs::NOTES, Some(n)).await?;
    }
    if let Some(m) = b.multi("EmailAddresses") {
        let mut current: Vec<String> = Vec::new();
        for (i, a) in g
            .address
            .iter()
            .chain(snap.group_aliases(id).iter())
            .enumerate()
        {
            current.push(format!("{}:{a}", if i == 0 { "SMTP" } else { "smtp" }));
        }
        let wanted = apply_multi(current, m);
        let mut addrs = Vec::new();
        for w in &wanted {
            let a = check_smtp(w)?;
            if let Some(other) = snap.resolve(&a)
                && !matches!(&other, crate::Recipient::Group(x) if x.id == id)
            {
                return Err(lookup::address_taken_error(ctx, snap, &a));
            }
            addrs.push((w.starts_with("SMTP:"), a));
        }
        let primary = addrs
            .iter()
            .find(|(p, _)| *p)
            .or(addrs.first())
            .map(|(_, a)| a.clone());
        for existing in snap.group_aliases(id) {
            // An address another administrator added after this command read the list is not in `snap`, so it stays.
            if !addrs.iter().any(|(_, a)| a.eq_ignore_ascii_case(existing)) {
                ctx.store.remove_group_alias(id, existing).await?;
            }
        }
        if let Some(p) = &primary
            && g.address
                .as_deref()
                .is_none_or(|x| !x.eq_ignore_ascii_case(p))
        {
            if snap
                .group_aliases(id)
                .iter()
                .any(|x| x.eq_ignore_ascii_case(p))
            {
                ctx.store.remove_group_alias(id, p).await?;
            }
            if let Some(old) = &g.address
                && addrs.iter().any(|(_, a)| a.eq_ignore_ascii_case(old))
                && !snap
                    .group_aliases(id)
                    .iter()
                    .any(|x| x.eq_ignore_ascii_case(old))
            {
                // the old primary stays as a secondary address
                ctx.store
                    .update_group(
                        id,
                        GroupUpdate {
                            address: Some(None),
                            ..GroupUpdate::default()
                        },
                    )
                    .await?;
                ctx.store.add_group_alias(id, old).await?;
            }
            ctx.store
                .update_group(
                    id,
                    GroupUpdate {
                        address: Some(Some(p.clone())),
                        ..GroupUpdate::default()
                    },
                )
                .await?;
        }
        let have: Vec<String> = ctx.store.group_aliases(id).await?;
        for (_, a) in &addrs {
            if primary
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(a))
                || have.iter().any(|x| x.eq_ignore_ascii_case(a))
            {
                continue;
            }
            ctx.store.add_group_alias(id, a).await?;
        }
    }
    if let Some(m) = b.multi("ManagedBy") {
        let cur: Vec<Target> = snap
            .group_owners(id)
            .iter()
            .filter_map(|t| owner_target_of(*t))
            .collect();
        let wanted = apply_targets(snap, ctx, cur, m, Scope::Recipient)?;
        let group_name = snap.facts(Target::Group(id)).map(|f| f.name).unwrap_or_default();
        check_owner_types(ctx, snap, &group_name, &wanted)?;
        if super::common::is_replaced(b, "ManagedBy") {
            ctx.store.set_group_list(id, GroupList::Owner, &owner_trustees_of(&wanted)).await?;
        } else {
            let read: Vec<Target> = snap.group_owners(id).iter().filter_map(|t| owner_target_of(*t)).collect();
            ctx.store.change_group_list(id, GroupList::Owner, &owner_trustees_of(&read), &owner_trustees_of(&wanted)).await?;
        }
    }
    for (kind, list, read, params) in [
        (GroupList::Accept, accept_list, snap.group_senders(id), super::restrictions::ACCEPT),
        (GroupList::Reject, reject_list, snap.group_rejects(id), super::restrictions::REJECT),
    ] {
        let Some(list) = list else { continue };
        if params.iter().any(|p| super::common::is_replaced(b, p)) {
            ctx.store.set_group_list(id, kind, &owner_trustees_of(&list)).await?;
        } else {
            ctx.store.change_group_list(id, kind, &owner_trustees_of(&stored(read)), &owner_trustees_of(&list)).await?;
        }
    }
    if let Some(m) = b.multi("GrantSendOnBehalfTo") {
        let cur: Vec<Target> = snap
            .group_grants(id)
            .iter()
            .filter(|x| x.rights & mailbox_rights::SEND_ON_BEHALF != 0)
            .filter_map(|x| target_of(x.trustee))
            .collect();
        let wanted = apply_targets(snap, ctx, cur.clone(), m, Scope::Sender)?;
        for c in cur.iter().filter(|c| !wanted.contains(c)) {
            if let Some(tr) = lookup::trustee_of(*c) {
                ctx.store
                    .revoke_group_rights(id, tr, mailbox_rights::SEND_ON_BEHALF)
                    .await?;
            }
        }
        for w in wanted.iter().filter(|w| !cur.contains(w)) {
            if let Some(tr) = lookup::trustee_of(*w) {
                ctx.store
                    .grant_group_rights(id, tr, mailbox_rights::SEND_ON_BEHALF)
                    .await?;
            }
        }
    }
    apply_attr_params(ctx, t, b, &[]).await
}

pub(crate) async fn get_group(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let mut ts: Vec<Target> = if let Some(ident) = b.str("Identity") {
        vec![Target::Group(one_group(ctx, &snap, ident)?)]
    } else {
        select(ctx, &snap, &b, Scope::Group, "Filter")?
    };
    super::mailbox::filter_found(&snap, &b, Scope::Group, &mut ts)?;
    let details = b.list("RecipientTypeDetails");
    if !details.is_empty() {
        ts.retain(|t| {
            snap.facts(*t)
                .is_some_and(|f| details.iter().any(|d| d == f.details))
        });
    }
    super::mailbox::identity_hit(ctx, &b, &ts)?;
    if let Some(m) = b.str("ManagedBy") {
        let owner = lookup::find_one(
            ctx,
            &snap,
            m,
            Scope::Principal,
            Miss::Recipient,
            Many::Recipients,
        )?;
        ts.retain(|t| matches!(t, Target::Group(g) if lookup::trustee_of(owner).is_some_and(|tr| snap.group_owners(*g).contains(&tr))));
    }
    let size = result_size(&b, 1000);
    let ts = limit(ctx, ts, size);
    Ok(Out::table(
        ts.iter()
            .filter_map(|t| {
                if let Target::Group(id) = t {
                    group_obj(ctx, &snap, *id).map(|o| super::mailtip::with_cells(&snap, *t, o))
                } else {
                    None
                }
            })
            .collect(),
        GROUP_VIEW,
    ))
}

pub(crate) async fn remove_group(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = one_group(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    ctx.store.delete_group(id).await?;
    Ok(Out::none())
}

pub(crate) async fn add_member(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = one_group(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    let ident = b.str("Member").unwrap_or_default();
    let m = lookup::find_one(
        ctx,
        &snap,
        ident,
        Scope::Member,
        Miss::Recipient,
        Many::Recipients,
    )?;
    let Some(member) = member_of(m) else {
        return Ok(Out::none());
    };
    if snap.direct_members(id).contains(&member) {
        let g = snap.group(id).map(|g| g.name.clone()).unwrap_or_default();
        // The recipient is named by its name, whatever identity was given (lab: a GUID names "ZZ8CMu").
        let who = snap.facts(m).map_or_else(|| ident.to_owned(), |f| f.name);
        return Err(Error::new(format!(
            "The recipient \"{who}\" is already a member of the group \"{}\".",
            ctx.env.identity(&g)
        )));
    }
    ctx.store
        .add_group_member(id, member, Source::Local)
        .await?;
    Ok(Out::none())
}

pub(crate) async fn remove_member(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let gident = b.str("Identity").unwrap_or_default();
    let id = one_group(ctx, &snap, gident)?;
    let ident = b.str("Member").unwrap_or_default();
    let m = lookup::find_one(
        ctx,
        &snap,
        ident,
        Scope::Member,
        Miss::Recipient,
        Many::Recipients,
    )?;
    match member_of(m) {
        Some(member) if snap.direct_members(id).contains(&member) => {
            ctx.store.remove_group_member(id, member).await?;
            Ok(Out::none())
        }
        _ => {
            let who = snap.facts(m).map_or_else(|| ident.to_owned(), |f| f.name);
            Err(Error::new(format!("The recipient \"{who}\" isn't a member of the group \"{gident}\".")))
        }
    }
}

pub(crate) async fn get_members(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let ident = b.str("Identity").unwrap_or_default();
    let id = one_group(ctx, &snap, ident)?;
    let members: Vec<Target> = snap
        .direct_members(id)
        .iter()
        .filter_map(|m| member_target(*m))
        .collect();
    let size = result_size(&b, 1000);
    let members = limit(ctx, members, size);
    Ok(Out::table(
        members
            .iter()
            .filter_map(|t| recipient_obj(ctx, &snap, *t))
            .collect(),
        NAME_TYPE,
    ))
}

/// `RecipientConstants.DistributionGroup_OwnerRecipientTypeDetails`, in the order of the array.
const OWNER_TYPES: [&str; 13] = [
    "UserMailbox", "LegacyMailbox", "SharedMailbox", "TeamMailbox", "MailUser", "LinkedMailbox", "RemoteUserMailbox", "RemoteSharedMailbox",
    "RemoteTeamMailbox", "MailContact", "User", "UniversalSecurityGroup", "MailUniversalSecurityGroup",
];

fn check_owner_types(ctx: &Ctx<'_>, snap: &Snapshot, group: &str, owners: &[Target]) -> Result<(), Error> {
    for t in owners {
        let Some(f) = snap.facts(*t) else { continue };
        if !OWNER_TYPES.contains(&f.details) {
            return Err(Error::new(format!(
                "The group \"{}\" can't be managed by recipient \"{}\". The owner of the group should have the following recipient type details: {}",
                ctx.env.identity(group),
                ctx.env.identity(&f.name),
                OWNER_TYPES.join(",")
            )));
        }
    }
    Ok(())
}
