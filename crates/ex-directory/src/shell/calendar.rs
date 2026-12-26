//! `Set-CalendarProcessing`, `Get-CalendarProcessing` and the junk e-mail configuration.

use super::args::Bound;
use super::common::*;
use super::fmt::{Cell, Obj};
use super::lookup::{self, Many, Miss, Scope};
use super::{Ctx, Error, Out};
use crate::snapshot::{Snapshot, Target};
use ex_store::{BookingList, BookingPolicy, Processing, Trustee};
use serde_json::{Value, json};

fn mailbox_of(ctx: &Ctx<'_>, snap: &Snapshot, ident: &str) -> Result<i64, Error> {
    match lookup::find_one(
        ctx,
        snap,
        ident,
        Scope::Mailbox,
        Miss::Object,
        Many::Entries,
    )? {
        Target::Account(id) => Ok(id),
        _ => Err(lookup::miss_error(ctx, ident, Miss::Object)),
    }
}

async fn policy_of(ctx: &Ctx<'_>, snap: &Snapshot, id: i64) -> Result<BookingPolicy, Error> {
    Ok(match ctx.store.booking_policy(id).await? {
        Some(p) => p,
        None if snap.account(id).is_some_and(|a| a.kind.is_resource()) => {
            BookingPolicy::for_resource()
        }
        None => BookingPolicy::default(),
    })
}

fn out_of_range(param: &str, v: i64, lo: i64, hi: i64) -> Error {
    Error::new(format!(
        "Cannot bind parameter '{param}' to the target. Exception setting \"{param}\": \"The property, ({v}), is out of range. The valid range is from {lo} to {hi}.\""
    ))
}

fn ranged(b: &Bound, param: &str, lo: i64, hi: i64) -> Result<Option<i32>, Error> {
    match b.int(param) {
        Some(v) if !(lo..=hi).contains(&v) => Err(out_of_range(param, v, lo, hi)),
        Some(v) => Ok(Some(v as i32)),
        None => Ok(None),
    }
}

pub(crate) async fn set_calendar_processing(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = mailbox_of(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    let read = policy_of(ctx, &snap, id).await?;
    let mut p = ex_store::Loaded::new(read.clone(), &read);
    if let Some(a) = b.str("AutomateProcessing") {
        p.automate_processing = match a {
            "AutoAccept" => Processing::AutoAccept,
            "AutoUpdate" => Processing::AutoUpdate,
            _ => Processing::None,
        };
    }
    if let Some(v) = ranged(&b, "BookingWindowInDays", 0, 1080)? {
        p.booking_window_in_days = v;
    }
    if let Some(v) = ranged(&b, "MaximumDurationInMinutes", 0, i64::from(i32::MAX))? {
        p.maximum_duration_in_minutes = v;
    }
    if let Some(v) = ranged(&b, "ConflictPercentageAllowed", 0, 100)? {
        p.conflict_percentage_allowed = v;
    }
    if let Some(v) = ranged(&b, "MaximumConflictInstances", 0, i64::from(i32::MAX))? {
        p.maximum_conflict_instances = v;
    }
    macro_rules! flags {
        ($($param:literal => $field:ident),* $(,)?) => {$(
            if let Some(v) = b.bool($param) { p.$field = v; }
        )*};
    }
    flags! {
        "AllowConflicts" => allow_conflicts,
        "AllowRecurringMeetings" => allow_recurring_meetings,
        "EnforceSchedulingHorizon" => enforce_scheduling_horizon,
        "ScheduleOnlyDuringWorkHours" => schedule_only_during_work_hours,
        "ForwardRequestsToDelegates" => forward_requests_to_delegates,
        "DeleteAttachments" => delete_attachments,
        "DeleteComments" => delete_comments,
        "RemovePrivateProperty" => remove_private_property,
        "DeleteSubject" => delete_subject,
        "AddOrganizerToSubject" => add_organizer_to_subject,
        "DeleteNonCalendarItems" => delete_non_calendar_items,
        "TentativePendingApproval" => tentative_pending_approval,
        "EnableResponseDetails" => enable_response_details,
        "OrganizerInfo" => organizer_info,
        "AllRequestOutOfPolicy" => all_request_out_of_policy,
        "AllBookInPolicy" => all_book_in_policy,
        "AllRequestInPolicy" => all_request_in_policy,
        "AddAdditionalResponse" => add_additional_response,
        "RemoveOldMeetingMessages" => remove_old_meeting_messages,
        "AddNewRequestsTentatively" => add_new_requests_tentatively,
        "ProcessExternalMeetingMessages" => process_external_meeting_messages,
        "RemoveForwardedMeetingNotifications" => remove_forwarded_meeting_notifications,
    }
    if b.has("AdditionalResponse") {
        p.additional_response = b.str("AdditionalResponse").map(str::to_owned);
    }
    if b.multi("ResourceDelegates").is_some()
        && !snap.account(id).is_some_and(|a| a.kind.is_resource())
    {
        return Err(Error::new(
            "ResourceDelegates can only be enabled on resource mailboxes.",
        ));
    }
    let mut lists = Vec::new();
    for (param, list) in [
        ("BookInPolicy", BookingList::Book),
        ("RequestInPolicy", BookingList::Request),
        ("RequestOutOfPolicy", BookingList::OutOfPolicy),
        ("ResourceDelegates", BookingList::Delegate),
    ] {
        if let Some(m) = b.multi(param) {
            let current: Vec<Target> = ctx
                .store
                .booking_trustees(id, list)
                .await?
                .into_iter()
                .filter_map(target_of)
                .collect();
            let read = trustees_of(&current);
            lists.push((
                list,
                apply_targets(&snap, ctx, current, m, Scope::Principal)?,
                read,
                super::common::is_replaced(&b, param),
            ));
        }
    }
    ctx.store.save_booking_policy(id, &p).await?;
    for (list, wanted, read, replaced) in lists {
        let have = ctx.store.booking_trustees(id, list).await?;
        let wanted = trustees_of(&wanted);
        // With `@{..}` only what this command took away is removed; what another one added meanwhile stays.
        for t in have.iter().filter(|t| !wanted.contains(t) && (replaced || read.contains(t))) {
            ctx.store.remove_booking_trustee(id, list, *t).await?;
        }
        for t in wanted.iter().filter(|t| !have.contains(t) && (replaced || !read.contains(t))) {
            ctx.store.add_booking_trustee(id, list, *t).await?;
        }
    }
    Ok(Out::none())
}

async fn names(ctx: &Ctx<'_>, snap: &Snapshot, id: i64, list: BookingList) -> Result<Cell, Error> {
    let ts: Vec<Trustee> = ctx.store.booking_trustees(id, list).await?;
    Ok(Cell::multi(
        ts.into_iter()
            .filter_map(target_of)
            .map(|t| lookup::identity_of(ctx, snap, t)),
    ))
}

pub(crate) async fn get_calendar_processing(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = mailbox_of(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    let p = policy_of(ctx, &snap, id).await?;
    let name = snap
        .account(id)
        .map(|a| a.name().to_owned())
        .unwrap_or_default();
    let identity = ctx.env.identity(&name);
    let o = Obj::new()
        .with(
            "AutomateProcessing",
            Cell::text(p.automate_processing.as_str()),
        )
        .with("AllowConflicts", Cell::Bool(p.allow_conflicts))
        .with(
            "BookingWindowInDays",
            Cell::Int(p.booking_window_in_days.into()),
        )
        .with(
            "MaximumDurationInMinutes",
            Cell::Int(p.maximum_duration_in_minutes.into()),
        )
        .with(
            "AllowRecurringMeetings",
            Cell::Bool(p.allow_recurring_meetings),
        )
        .with(
            "EnforceSchedulingHorizon",
            Cell::Bool(p.enforce_scheduling_horizon),
        )
        .with(
            "ScheduleOnlyDuringWorkHours",
            Cell::Bool(p.schedule_only_during_work_hours),
        )
        .with(
            "ConflictPercentageAllowed",
            Cell::Int(p.conflict_percentage_allowed.into()),
        )
        .with(
            "MaximumConflictInstances",
            Cell::Int(p.maximum_conflict_instances.into()),
        )
        .with(
            "ForwardRequestsToDelegates",
            Cell::Bool(p.forward_requests_to_delegates),
        )
        .with("DeleteAttachments", Cell::Bool(p.delete_attachments))
        .with("DeleteComments", Cell::Bool(p.delete_comments))
        .with(
            "RemovePrivateProperty",
            Cell::Bool(p.remove_private_property),
        )
        .with("DeleteSubject", Cell::Bool(p.delete_subject))
        .with(
            "AddOrganizerToSubject",
            Cell::Bool(p.add_organizer_to_subject),
        )
        .with(
            "DeleteNonCalendarItems",
            Cell::Bool(p.delete_non_calendar_items),
        )
        .with(
            "TentativePendingApproval",
            Cell::Bool(p.tentative_pending_approval),
        )
        .with(
            "EnableResponseDetails",
            Cell::Bool(p.enable_response_details),
        )
        .with("OrganizerInfo", Cell::Bool(p.organizer_info))
        .with(
            "ResourceDelegates",
            names(ctx, &snap, id, BookingList::Delegate).await?,
        )
        .with(
            "RequestOutOfPolicy",
            names(ctx, &snap, id, BookingList::OutOfPolicy).await?,
        )
        .with(
            "AllRequestOutOfPolicy",
            Cell::Bool(p.all_request_out_of_policy),
        )
        .with(
            "BookInPolicy",
            names(ctx, &snap, id, BookingList::Book).await?,
        )
        .with("AllBookInPolicy", Cell::Bool(p.all_book_in_policy))
        .with(
            "RequestInPolicy",
            names(ctx, &snap, id, BookingList::Request).await?,
        )
        .with("AllRequestInPolicy", Cell::Bool(p.all_request_in_policy))
        .with(
            "AddAdditionalResponse",
            Cell::Bool(p.add_additional_response),
        )
        .with(
            "AdditionalResponse",
            Cell::opt(p.additional_response.as_deref()),
        )
        .with(
            "RemoveOldMeetingMessages",
            Cell::Bool(p.remove_old_meeting_messages),
        )
        .with(
            "AddNewRequestsTentatively",
            Cell::Bool(p.add_new_requests_tentatively),
        )
        .with(
            "ProcessExternalMeetingMessages",
            Cell::Bool(p.process_external_meeting_messages),
        )
        .with(
            "RemoveForwardedMeetingNotifications",
            Cell::Bool(p.remove_forwarded_meeting_notifications),
        )
        .with("MailboxOwnerId", Cell::text(&identity))
        .with("Identity", Cell::text(&identity))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"));
    Ok(Out::list(vec![o]))
}

// ------------------------------------------------------------------------------------------ junk e-mail

const JUNK_KEY: &str = "junk_email";
const LISTS: [&str; 3] = [
    "TrustedSendersAndDomains",
    "BlockedSendersAndDomains",
    "TrustedRecipientsAndDomains",
];

async fn junk_config(ctx: &Ctx<'_>, id: i64) -> Result<Value, Error> {
    let mut v = ctx
        .store
        .get_config(id, JUNK_KEY)
        .await?
        .unwrap_or_else(|| json!({}));
    let o = v
        .as_object_mut()
        .ok_or_else(|| Error::new("the stored junk e-mail configuration is not an object"))?;
    o.entry("Enabled").or_insert(json!(true));
    o.entry("TrustedListsOnly").or_insert(json!(false));
    o.entry("ContactsTrusted").or_insert(json!(false));
    for l in LISTS {
        o.entry(l).or_insert(json!([]));
    }
    Ok(v)
}

const JUNK_MAX_ENTRY: usize = 512;
const JUNK_MAX_TRUSTED: usize = 1024;
const JUNK_MAX_BLOCKED: usize = 65535;

fn valid_domain(d: &str) -> bool {
    !d.is_empty()
        && d.len() <= 255
        && d.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars().all(|c| c.is_alphanumeric() || c == '-')
        })
}

fn valid_address(a: &str) -> bool {
    a.split_once('@').is_some_and(|(l, d)| {
        !l.is_empty()
            && l.len() <= 64
            && !l
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || c == '@')
            && valid_domain(d)
    }) && a.len() <= 571
}

/// The merged safe list: senders and recipients as one list, a leading `@` dropped, no duplicates.
fn merged_trusted(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for k in ["TrustedSendersAndDomains", "TrustedRecipientsAndDomains"] {
        for e in v[k]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let e = e.trim_start_matches('@');
            if !out.iter().any(|x| x.eq_ignore_ascii_case(e)) {
                out.push(e.to_owned());
            }
        }
    }
    out
}

/// One list of the rule from the wanted values.
// An entry is
// an address (`RoutingAddress.IsValidAddress`) or a domain (`@domain` or a bare valid domain), anything else fails with
// the "invalid address" text; an address of the owner or of any recipient of the organization, and a domain of the owner,
// fail too; `JunkEmailCollection.AddRange` drops duplicates, entries over 512 characters, the accepted domains and
// everything past `MaxNumberOf*Entries` without an error.
fn junk_list(
    want: &[String],
    blocked: bool,
    own: &[String],
    in_org: &dyn Fn(&str) -> bool,
    accepted: &[String],
    max: usize,
) -> Result<Vec<String>, String> {
    let (label, which) = if blocked {
        ("Blocked Senders", "your Blocked Senders list")
    } else {
        (
            "Safe Senders and Recipients",
            "your Safe Senders and Recipients list",
        )
    };
    let mut kept: Vec<String> = vec![];
    for e in want {
        let (is_addr, d) = if valid_address(e) {
            (true, e.as_str())
        } else if let Some(d) = e
            .strip_prefix('@')
            .or(if e.contains('@') {
                None
            } else {
                Some(e.as_str())
            })
            .filter(|d| valid_domain(d))
        {
            (false, d)
        } else if e.is_empty() {
            return Err(format!(
                "An empty address can't be added to {}",
                if blocked {
                    "Blocked Senders"
                } else {
                    "the Safe Senders and Recipients list"
                }
            ));
        } else {
            return Err(format!(
                "\"{e}\" is an invalid address and can't be added to {label}"
            ));
        };
        let domain_of_own = || {
            own.iter().any(|a| {
                a.rsplit_once('@')
                    .is_some_and(|(_, dom)| dom.eq_ignore_ascii_case(d))
            })
        };
        if is_addr && own.iter().any(|a| a.eq_ignore_ascii_case(d)) || !is_addr && domain_of_own() {
            return Err(format!(
                "\"{}\" is your email address or domain and can't be added to {which}",
                if is_addr {
                    d.to_owned()
                } else {
                    format!("@{d}")
                }
            ));
        }
        if is_addr && in_org(d) {
            return Err(format!(
                "\"{d}\" is in your organization and can't be added to {label}"
            ));
        }
        let dropped = e.len() > JUNK_MAX_ENTRY
            || !is_addr && accepted.iter().any(|a| a.eq_ignore_ascii_case(d))
            || kept.iter().any(|k| k.eq_ignore_ascii_case(d))
            || kept.len() >= max;
        if !dropped {
            kept.push(d.to_owned());
        }
    }
    Ok(kept)
}

pub(crate) async fn set_junk(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = mailbox_of(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    let mut v = junk_config(ctx, id).await?;
    let read = v.as_object().cloned().unwrap_or_default();
    let all_of = |a: &crate::snapshot::AccountInfo| {
        std::iter::once(a.address.clone())
            .chain(a.aliases.iter().cloned())
            .collect::<Vec<_>>()
    };
    let mut own = snap.account(id).map(all_of).unwrap_or_default();
    own.extend(ctx.store.addresses(id).await?);
    let mut org: std::collections::HashSet<String> = std::collections::HashSet::new();
    for a in snap.accounts() {
        org.extend(all_of(a).into_iter().map(|x| x.to_ascii_lowercase()));
        org.extend(
            ctx.store
                .addresses(a.id)
                .await?
                .into_iter()
                .map(|x| x.to_ascii_lowercase()),
        );
    }
    let in_org = |a: &str| org.contains(&a.to_ascii_lowercase());
    // The blocked list is validated first, then the safe list; nothing is saved on an error.
    let mut blocked = None;
    if let Some(m) = b.multi("BlockedSendersAndDomains") {
        let cur: Vec<String> = v["BlockedSendersAndDomains"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(|s| s.trim_start_matches('@').to_owned()))
            .collect();
        blocked = Some(
            junk_list(
                &apply_multi(cur, m),
                true,
                &own,
                &in_org,
                &ctx.accepted_names(),
                JUNK_MAX_BLOCKED,
            )
            .map_err(|e| prop_error("BlockedSendersAndDomains", &e))?,
        );
    }
    let merged = merged_trusted(&v);
    let trusted = match b.multi("TrustedSendersAndDomains") {
        Some(m) => junk_list(
            &apply_multi(merged, m),
            false,
            &own,
            &in_org,
            &ctx.accepted_names(),
            JUNK_MAX_TRUSTED,
        )
        .map_err(|e| prop_error("TrustedSendersAndDomains", &e))?,
        None => merged,
    };
    for flag in ["Enabled", "TrustedListsOnly", "ContactsTrusted"] {
        if let Some(x) = b.bool(flag) {
            v[flag] = json!(x);
        }
    }
    if let Some(l) = blocked {
        v["BlockedSendersAndDomains"] = json!(l);
    }
    v["TrustedSendersAndDomains"] = json!(trusted);
    v["TrustedRecipientsAndDomains"] = json!(trusted);
    // `-P a,b` replaces a list, `@{..}` changes what is stored now.
    let mut replaced = Vec::new();
    if super::common::is_replaced(&b, "BlockedSendersAndDomains") {
        replaced.push("BlockedSendersAndDomains");
    }
    if super::common::is_replaced(&b, "TrustedSendersAndDomains") {
        replaced.extend(["TrustedSendersAndDomains", "TrustedRecipientsAndDomains"]);
    }
    let after = v.as_object().cloned().unwrap_or_default();
    ctx.store.save_junk_config(id, JUNK_KEY, read, after, &replaced).await?;
    Ok(Out::none())
}

fn prop_error(prop: &str, msg: &str) -> Error {
    Error::new(format!(
        "Property validation failed. Property = {prop} (System.String)\r\nError = {msg}.."
    ))
}

pub(crate) async fn get_junk(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = mailbox_of(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    let v = junk_config(ctx, id).await?;
    let name = snap
        .account(id)
        .map(|a| a.name().to_owned())
        .unwrap_or_default();
    let identity = ctx.env.identity(&name);
    let flag = |k: &str| Cell::Bool(v[k].as_bool().unwrap_or(false));
    let list = |k: &str| {
        Cell::multi(
            v[k].as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(str::to_owned)),
        )
    };
    let o = Obj::new()
        .with("Enabled", flag("Enabled"))
        .with("TrustedListsOnly", flag("TrustedListsOnly"))
        .with("ContactsTrusted", flag("ContactsTrusted"))
        // Both safe lists read as the merged list.
        .with("TrustedSendersAndDomains", Cell::multi(merged_trusted(&v)))
        .with("BlockedSendersAndDomains", list("BlockedSendersAndDomains"))
        .with(
            "TrustedRecipientsAndDomains",
            Cell::multi(merged_trusted(&v)),
        )
        .with("MailboxOwnerId", Cell::text(&identity))
        .with("Identity", Cell::text(&identity))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"));
    Ok(Out::list(vec![o]))
}
