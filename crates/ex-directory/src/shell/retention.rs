//! Messaging records management cmdlets: `New/Set/Get/Remove-RetentionPolicyTag`, `New/Set/Get/Remove-RetentionPolicy`
//! and `Start-ManagedFolderAssistant`.
//!
//! The validation order and the texts
//! are the lab's (analysis/live/mrm-retention-lab.txt, mrm-probe-errors*.ps1).

use super::args::Bound;
use super::common::apply_multi;
use super::fmt::{Cell, Obj};
use super::quota::parse_timespan;
use super::{Ctx, Error, Out};
use crate::retention::{self, ALL_CONTENT, MAX_AGE_SECS, MAX_POLICIES, MAX_TAGS, MIN_AGE_SECS, Policy, Tag};

const TAG_TABLE: &[&str] = &["Name", "Type", "Description"];
const POLICY_TABLE: &[&str] = &["Name", "RetentionPolicyTagLinks", "Guid"];

fn not_found(ctx: &Ctx<'_>, ident: &str) -> Error {
    Error::new(format!("The operation couldn't be performed because object '{ident}' couldn't be found on '{}'.", ctx.env.hostname))
}

fn dc(ctx: &Ctx<'_>) -> String {
    ctx.env.default_domain().split('.').map(|l| format!("DC={l}")).collect::<Vec<_>>().join(",")
}

fn dn(ctx: &Ctx<'_>, name: &str, container: &str) -> String {
    format!("CN={name},CN={container},CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}", dc(ctx))
}

fn exists(ctx: &Ctx<'_>, name: &str, container: &str) -> Error {
    Error::new(format!("Active Directory operation failed on {}. The object '{}' already exists.", ctx.env.hostname, dn(ctx, name, container)))
}

fn time(secs: i64, utc: bool) -> Cell {
    const F: &str = "%-m/%-d/%Y %-I:%M:%S %p";
    match chrono::DateTime::from_timestamp(secs, 0) {
        Some(t) if utc => Cell::text(t.format(F).to_string()),
        Some(t) => Cell::text(t.with_timezone(&chrono::Local).format(F).to_string()),
        None => Cell::Empty,
    }
}

/// The `ADConfigurationObject` tail in the order of the lab's `fl`.
#[allow(clippy::too_many_arguments)]
fn tail(ctx: &Ctx<'_>, o: Obj, name: &str, guid: &str, container: &str, category: &str, classes: &[&str], created: i64, changed: i64) -> Obj {
    o.with("AdminDisplayName", Cell::Empty)
        .with("ExchangeVersion", Cell::text("1.0 (14.0.100.0)"))
        .with("Name", Cell::text(name))
        .with("DistinguishedName", Cell::text(dn(ctx, name, container)))
        .with("Identity", Cell::text(name))
        .with("Guid", Cell::text(guid))
        .with("ObjectCategory", Cell::text(format!("{}/Configuration/Schema/{category}", ctx.env.default_domain())))
        .with("ObjectClass", Cell::multi(classes.iter().copied()))
        .with("WhenChanged", time(changed, false))
        .with("WhenCreated", time(created, false))
        .with("WhenChangedUTC", time(changed, true))
        .with("WhenCreatedUTC", time(created, true))
        .with("OrganizationId", Cell::Empty)
        .with("Id", Cell::text(name))
        .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"))
}

fn tag_obj(ctx: &Ctx<'_>, t: &Tag) -> Obj {
    let class_name = if t.message_class == ALL_CONTENT { "All Mailbox Content".to_owned() } else if t.message_class.eq_ignore_ascii_case(retention::VOICE_MAIL) { "Voice Mail".to_owned() } else { t.message_class.clone() };
    let o = Obj::new()
        .with("MessageClassDisplayName", Cell::text(class_name))
        .with("MessageClass", Cell::text(&t.message_class))
        .with("Description", Cell::text("Managed Content Settings"))
        .with("RetentionEnabled", Cell::Bool(t.retention_enabled))
        .with("RetentionAction", Cell::text(&t.action))
        .with("AgeLimitForRetention", t.age_secs.map_or(Cell::Empty, |s| Cell::text(retention::fmt_age(s))))
        .with("MoveToDestinationFolder", Cell::Empty)
        .with("TriggerForRetention", Cell::text("WhenDelivered"))
        .with("MessageFormatForJournaling", Cell::text("UseTnef"))
        .with("JournalingEnabled", Cell::Bool(false))
        .with("AddressForJournaling", Cell::Empty)
        .with("LabelForJournaling", Cell::Empty)
        .with("Type", Cell::text(&t.kind))
        .with("IsDefaultAutoGroupPolicyTag", Cell::Bool(t.default_auto_group))
        .with("IsDefaultModeratedRecipientsPolicyTag", Cell::Bool(t.default_moderated))
        .with("SystemTag", Cell::Bool(t.system_tag))
        .with("LocalizedRetentionPolicyTagName", Cell::multi(t.localized_names.iter().cloned()))
        .with("Comment", Cell::Text(t.comment.clone()))
        .with("RetentionId", Cell::text(&t.retention_id))
        .with("LocalizedComment", Cell::multi(t.localized_comments.iter().cloned()))
        .with("MustDisplayCommentEnabled", Cell::Bool(t.must_display_comment))
        .with("LegacyManagedFolder", Cell::opt(t.legacy_managed_folder.as_deref()));
    tail(ctx, o, &t.name, &t.guid, "Retention Policy Tag Container", "ms-Exch-ELC-Folder", &["top", "msExchELCFolder"], t.created, t.changed)
}

fn policy_obj(ctx: &Ctx<'_>, p: &Policy) -> Obj {
    let o = Obj::new()
        .with("RetentionId", Cell::text(&p.retention_id))
        .with("RetentionPolicyTagLinks", Cell::multi(p.links.iter().cloned()))
        .with("IsDefault", Cell::Bool(p.is_default))
        .with("IsDefaultArbitrationMailbox", Cell::Bool(p.is_default_arbitration));
    tail(
        ctx,
        o,
        &p.name,
        &p.guid,
        "Retention Policies Container",
        "ms-Exch-Mailbox-Recipient-Template",
        &["top", "msExchRecipientTemplate", "msExchMailboxRecipientTemplate"],
        p.created,
        p.changed,
    )
}

fn out_of_range(param: &str, shown: &str, range: &str) -> Error {
    Error::new(format!("Cannot bind parameter '{param}' to the target. Exception setting \"{param}\": \"The property, ({shown}), is out of range. The valid range is from {range}.\""))
}

/// `AgeLimitForRetention`: `EnhancedTimeSpan` with the unit of a second, 1 day to 24855.03:14:07.
fn parse_age(b: &Bound) -> Result<Option<i64>, Error> {
    let Some(text) = b.str("AgeLimitForRetention") else { return Ok(None) };
    let secs = parse_timespan("AgeLimitForRetention", text)?.as_secs() as i64;
    if !(MIN_AGE_SECS..=MAX_AGE_SECS).contains(&secs) {
        return Err(out_of_range("AgeLimitForRetention", &retention::fmt_age(secs), "1.00:00:00 to 24855.03:14:07"));
    }
    Ok(Some(secs))
}

fn canon(list: &'static [&'static str], v: &str) -> &'static str {
    list.iter().copied().find(|n| n.eq_ignore_ascii_case(v)).unwrap_or(list[0])
}

fn message_class(v: &str) -> Result<String, Error> {
    retention::map_message_class(v).map(str::to_owned).ok_or_else(|| {
        Error::new(format!("Unable to execute the task, reason: The message class '{v}' is not in a valid message class. Only '*' or 'VoiceMail' are accepted."))
    })
}

fn parse_guid(param: &str, v: &str) -> Result<String, Error> {
    uuid::Uuid::parse_str(v.trim_matches(['{', '}'])).map(|g| g.to_string()).map_err(|_| {
        Error::new(format!(
            "Cannot process argument transformation on parameter '{param}'. Cannot convert value \"{v}\" to type \"System.Guid\". Error: \"Guid should contain 32 digits with 4 dashes (xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx).\""
        ))
    })
}

/// `NewRetentionPolicyTag.InternalValidate` / `SetRetentionPolicyTag`: the checks on the finished tag, in the original's order.
fn validate_tag(ctx: &Ctx<'_>, all: &[Tag], t: &Tag, skip: Option<usize>) -> Result<(), Error> {
    if t.default_auto_group && t.default_moderated {
        return Err(Error::new("The retention policy tag can be set as a default retention policy for only one approval application - AutoGroup or ModeratedRecipients."));
    }
    if t.kind == "RecoverableItems" && t.action != "MoveToArchive" {
        return Err(Error::new(
            "For tags of type RecoverableItems, the only valid RetentionAction is MoveToArchive. To configure the Delete action, please run the command 'Set-Mailbox -RetainDeletedItemsFor'.",
        ));
    }
    if t.kind != "All" && t.message_class != ALL_CONTENT {
        return Err(Error::new("Unable to execute the task, reason: Only default tag (Type equals 'ALL') can have a custom MessageClass. Please change MessageClass to '*'."));
    }
    if let Some(o) = all.iter().enumerate().find(|(i, o)| Some(*i) != skip && o.retention_id.eq_ignore_ascii_case(&t.retention_id)).map(|(_, o)| o) {
        return Err(Error::new(format!(
            "Unable to execute the task, reason: The retention ID '{}' is already in use by retention policy tag '{}'. Please use a unique retention ID.",
            t.retention_id, o.name
        )));
    }
    if t.retention_enabled && t.age_secs.is_none() {
        return Err(Error::new("The retention age limit must be specified when retention is enabled."));
    }
    if t.action == "MoveToFolder" {
        return Err(Error::new("The destination folder must be specified when the retention action is 'Move To A Managed Custom Folder'."));
    }
    let _ = ctx;
    Ok(())
}

pub(crate) async fn new_retention_policy_tag(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let name = b.str("Name").unwrap_or_default().to_owned();
    let mut t = Tag::new(&name);
    t.retention_enabled = false;
    t.action = "DeleteAndAllowRecovery".into();
    t.kind = match b.str("Type") {
        // `NewRetentionPolicyTag.PrepareDataObject`: a managed custom folder tag becomes a personal tag.
        Some(v) if v.eq_ignore_ascii_case("ManagedCustomFolder") => "Personal".into(),
        Some(v) => canon(retention::FOLDER_TYPES, v).to_owned(),
        None => "Personal".into(),
    };
    if let Some(v) = b.str("MessageClass") {
        t.message_class = message_class(v)?;
    }
    if let Some(v) = b.str("RetentionAction") {
        t.action = canon(retention::ACTIONS, v).to_owned();
    }
    if let Some(v) = b.bool("RetentionEnabled") {
        t.retention_enabled = v;
    }
    t.age_secs = parse_age(&b)?;
    if let Some(v) = b.str("Comment") {
        t.comment = v.to_owned();
    }
    t.localized_comments = b.list("LocalizedComment");
    t.localized_names = b.list("LocalizedRetentionPolicyTagName");
    if let Some(v) = b.bool("MustDisplayCommentEnabled") {
        t.must_display_comment = v;
    }
    if let Some(v) = b.bool("SystemTag") {
        t.system_tag = v;
    }
    t.default_auto_group = b.switch("IsDefaultAutoGroupPolicyTag");
    t.default_moderated = b.switch("IsDefaultModeratedRecipientsPolicyTag");
    if let Some(v) = b.str("RetentionId") {
        t.retention_id = parse_guid("RetentionId", v)?;
    }
    // `NewRetentionPolicyTag.PrepareDataObject`: MoveToArchive needs a type that can be archived.
    if t.action == "MoveToArchive" && !matches!(t.kind.as_str(), "All" | "Personal" | "RecoverableItems") {
        return Err(Error::new("Unable to execute the task, reason: MoveToArchive can only be applied to tags of type default ('All') or Personal."));
    }
    let mut all = retention::edit_tags(ctx.store).await?;
    validate_tag(ctx, &all, &t, None)?;
    if all.iter().any(|o| o.name.eq_ignore_ascii_case(&name)) {
        return Err(exists(ctx, &name, "Retention Policy Tag Container"));
    }
    if all.len() >= MAX_TAGS {
        return Err(Error::new(retention::too_many_tags()));
    }
    all.push(t);
    retention::save_tags(ctx.store, &all).await?;
    let t = all.last().map(|t| tag_obj(ctx, t)).unwrap_or_default();
    Ok(Out::table(vec![t], TAG_TABLE))
}

fn find_tag(ctx: &Ctx<'_>, all: &[Tag], ident: &str) -> Result<usize, Error> {
    let found = retention::find_tags(all, ident);
    match found.first() {
        Some(t) => Ok(all.iter().position(|x| x.guid == t.guid).unwrap_or(0)),
        None => Err(not_found(ctx, ident)),
    }
}

pub(crate) async fn get_retention_policy_tag(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let all = retention::load_tags(ctx.store).await?;
    let mut found: Vec<&Tag> = match b.str("Identity") {
        Some(i) => {
            let f = retention::find_tags(&all, i);
            if f.is_empty() {
                return Err(not_found(ctx, i));
            }
            f
        }
        // `GetRetentionPolicyTag`: the system tags are only listed with -IncludeSystemTags.
        None => all.iter().filter(|t| b.switch("IncludeSystemTags") || !t.system_tag).collect(),
    };
    if let Some(types) = Some(b.list("Types")).filter(|l| !l.is_empty()) {
        found.retain(|t| types.iter().any(|v| t.kind.eq_ignore_ascii_case(v)));
    }
    if let Some(m) = b.str("Mailbox") {
        let id = mailbox_id(ctx, m).await?;
        let opted = crate::mrm::opted_in(ctx.store, id).await?;
        let is_opted = |t: &Tag| t.kind == "Personal" && opted.iter().any(|o| o.visible && o.is(t.retention_uuid()));
        // `GetRetentionPolicyTag`: -OptionalInMailbox lists what the user opted in to.
        if b.switch("OptionalInMailbox") {
            found.retain(|t| is_opted(t));
        } else {
            let Some(p) = retention::mailbox_policy(ctx.store, id).await? else {
                return Err(Error::new(NO_POLICY));
            };
            found.retain(|t| p.links.iter().any(|l| l.eq_ignore_ascii_case(&t.name)) || is_opted(t));
        }
    }
    Ok(Out::table(found.into_iter().map(|t| tag_obj(ctx, t)).collect(), TAG_TABLE))
}

async fn mailbox_id(ctx: &Ctx<'_>, ident: &str) -> Result<i64, Error> {
    let snap = ctx.snapshot().await?;
    match super::lookup::find_one(ctx, &snap, ident, super::lookup::Scope::Mailbox, super::lookup::Miss::Object, super::lookup::Many::Entries)? {
        crate::snapshot::Target::Account(id) => Ok(id),
        _ => Err(super::lookup::miss_error(ctx, ident, super::lookup::Miss::Object)),
    }
}

const NO_POLICY: &str = "No retention policies have been applied to this mailbox.";

/// The parameters of `Set-RetentionPolicyTag`'s `ParameterSetMailboxTask`.
pub(super) const MAILBOX_TASK_PARAMS: &[&str] = &["Mailbox", "OptionalInMailbox", "Confirm", "WhatIf", "Force"];

/// `Set-RetentionPolicyTag -Mailbox -OptionalInMailbox` (`SetRetentionPolicyTag.InternalProcessRecord` of
/// `ParameterSetMailboxTask`): the list is what the user is opted into afterwards.
async fn set_optional_tags(ctx: &mut Ctx<'_>, b: &Bound, mailbox: &str) -> Result<Out, Error> {
    if let Some(other) = b.names().find(|n| !MAILBOX_TASK_PARAMS.iter().any(|p| p.eq_ignore_ascii_case(n))) {
        return Err(Error::new(format!("Parameter set cannot be resolved using the specified named parameters: '{other}' cannot be used with 'Mailbox'.")));
    }
    let id = mailbox_id(ctx, mailbox).await?;
    let Some(policy) = retention::mailbox_policy(ctx.store, id).await? else {
        return Err(Error::new(NO_POLICY));
    };
    let all = retention::load_tags(ctx.store).await?;
    let wanted = b.list("OptionalInMailbox");
    if wanted.len() > MAX_TAGS {
        return Err(Error::new("Too many retention tags."));
    }
    let mut tags: Vec<Tag> = Vec::new();
    // `ResolveTag`, then `ProcessOptionalTags`: all are resolved and checked before anything is written.
    for w in &wanted {
        let found = retention::find_tags(&all, w);
        let tag = match found[..] {
            [] => return Err(Error::new(format!("No retention policy tag with name '{w}' was found in the Active Directory.  Make sure the retention policy tag name is spelled correctly."))),
            [t] => t,
            _ => return Err(Error::new(format!("The retention policy tag ID '{w}' identifies more than one retention policy tag."))),
        };
        if tag.kind != "Personal" {
            return Err(Error::new(format!("Optional Retention Policy Tags must be personal tags. The tag {} is of type {}. Please choose a personal tag.", tag.name, tag.kind)));
        }
        if !tags.iter().any(|t| t.guid == tag.guid) {
            tags.push(tag.clone());
        }
    }
    crate::mrm::set_opted_in(ctx.store, id, &policy, &tags).await?;
    Ok(Out::none())
}

pub(crate) async fn set_retention_policy_tag(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    if let Some(m) = b.str("Mailbox") {
        return set_optional_tags(ctx, &b, m).await;
    }
    if b.str("Identity").is_none() {
        return Err(Error::new("Cannot process command because of one or more missing mandatory parameters: Identity."));
    }
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = retention::edit_tags(ctx.store).await?;
    let pos = find_tag(ctx, &all, &ident)?;
    let mut t = all[pos].clone();
    let old_name = t.name.clone();
    // `SetRetentionPolicyTag`: the MoveToFolder action does not exist for retention policy tags.
    if let Some(v) = b.str("RetentionAction") {
        let a = canon(retention::ACTIONS, v);
        if a == "MoveToFolder" {
            return Err(Error::new("Retention action 'MoveToFolder' is not allowed for retention policy tags."));
        }
        t.action = a.to_owned();
    }
    if let Some(v) = b.str("Type") {
        t.kind = if v.eq_ignore_ascii_case("ManagedCustomFolder") { "Personal".into() } else { canon(retention::FOLDER_TYPES, v).to_owned() };
    }
    if let Some(v) = b.str("MessageClass") {
        t.message_class = message_class(v)?;
    }
    if let Some(v) = b.bool("RetentionEnabled") {
        t.retention_enabled = v;
    }
    if let Some(s) = parse_age(&b)? {
        t.age_secs = Some(s);
    } else if b.is_null("AgeLimitForRetention") {
        t.age_secs = None;
    }
    if let Some(v) = b.str("Comment") {
        t.comment = v.to_owned();
    }
    if let Some(m) = b.multi("LocalizedComment") {
        t.localized_comments = apply_multi(t.localized_comments.clone(), m);
    }
    if let Some(m) = b.multi("LocalizedRetentionPolicyTagName") {
        t.localized_names = apply_multi(t.localized_names.clone(), m);
    }
    if let Some(v) = b.bool("MustDisplayCommentEnabled") {
        t.must_display_comment = v;
    }
    if let Some(v) = b.bool("SystemTag") {
        t.system_tag = v;
    }
    if let Some(v) = b.bool("IsDefaultAutoGroupPolicyTag") {
        t.default_auto_group = v;
    }
    if let Some(v) = b.bool("IsDefaultModeratedRecipientsPolicyTag") {
        t.default_moderated = v;
    }
    if let Some(v) = b.str("RetentionId") {
        t.retention_id = parse_guid("RetentionId", v)?;
    }
    if let Some(v) = b.str("LegacyManagedFolder") {
        t.legacy_managed_folder = Some(v.to_owned());
    }
    if t.action == "MoveToArchive" && !matches!(t.kind.as_str(), "All" | "Personal" | "RecoverableItems") {
        return Err(Error::new("Unable to execute the task, reason: MoveToArchive can only be applied to tags of type default ('All') or Personal."));
    }
    validate_tag(ctx, &all, &t, Some(pos))?;
    if let Some(n) = b.str("Name") {
        if !n.eq_ignore_ascii_case(&t.name) && all.iter().any(|o| o.name.eq_ignore_ascii_case(n)) {
            return Err(exists(ctx, n, "Retention Policy Tag Container"));
        }
        t.name = n.to_owned();
    }
    t.changed = chrono::Utc::now().timestamp();
    let new_name = t.name.clone();
    all[pos] = t;
    super::common::mark_replaced(&b, &mut all, &[("LocalizedComment", format!("/{pos}/localized_comments")), ("LocalizedRetentionPolicyTagName", format!("/{pos}/localized_names"))]);
    retention::save_tags(ctx.store, &all).await?;
    if new_name != old_name {
        let mut pols = retention::edit_policies(ctx.store).await?;
        for p in pols.iter_mut() {
            for l in p.links.iter_mut().filter(|l| l.eq_ignore_ascii_case(&old_name)) {
                *l = new_name.clone();
            }
        }
        retention::save_policies(ctx.store, &pols).await?;
    }
    Ok(Out::none())
}

pub(crate) async fn remove_retention_policy_tag(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = retention::edit_tags(ctx.store).await?;
    let pos = find_tag(ctx, &all, &ident)?;
    let gone = all.remove(pos);
    retention::save_tags(ctx.store, &all).await?;
    // The links to a removed tag are dropped with it.
    let mut pols = retention::edit_policies(ctx.store).await?;
    for p in pols.iter_mut() {
        p.links.retain(|l| !l.eq_ignore_ascii_case(&gone.name));
    }
    retention::save_policies(ctx.store, &pols).await?;
    Ok(Out::none())
}

/// Resolves `RetentionPolicyTagLinks` to tag names (`NewRetentionPolicy.ResolveTags`): distinct, every tag must exist.
fn resolve_links(all: &[Tag], names: &[String]) -> Result<Vec<String>, Error> {
    let mut out: Vec<String> = Vec::new();
    for n in names {
        let Some(t) = retention::find_tags(all, n).into_iter().next() else {
            return Err(Error::new(format!(
                "No retention policy tag with name '{n}' was found in the Active Directory.  Make sure the retention policy tag name is spelled correctly."
            )));
        };
        if !out.iter().any(|o| o.eq_ignore_ascii_case(&t.name)) {
            out.push(t.name.clone());
        }
    }
    Ok(out)
}

fn validate_policy(all_tags: &[Tag], all: &[Policy], p: &Policy, skip: Option<usize>) -> Result<(), Error> {
    let linked: Vec<&Tag> = p.links.iter().filter_map(|n| all_tags.iter().find(|t| t.name.eq_ignore_ascii_case(n))).collect();
    retention::validate_links(&p.name, &linked).map_err(Error::new)?;
    if p.is_default && p.is_default_arbitration {
        return Err(Error::new("The retention policy can be set as a default retention policy for only one mailbox type - user mailboxes or arbitration mailboxes."));
    }
    if let Some(o) = all.iter().enumerate().find(|(i, o)| Some(*i) != skip && o.retention_id.eq_ignore_ascii_case(&p.retention_id)).map(|(_, o)| o) {
        return Err(Error::new(format!(
            "Unable to execute the task, reason: The retention ID '{}' is already in use by retention policy '{}'. Please use a unique retention ID.",
            p.retention_id, o.name
        )));
    }
    Ok(())
}

/// Only one policy is the default of each mailbox type (`RetentionPolicy` default handling in `SetMailboxPolicyBase`).
fn single_default(all: &mut [Policy], keep: usize) {
    let (user, arb) = (all[keep].is_default, all[keep].is_default_arbitration);
    for (i, o) in all.iter_mut().enumerate() {
        if i != keep {
            o.is_default &= !user;
            o.is_default_arbitration &= !arb;
        }
    }
}

pub(crate) async fn new_retention_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let name = b.str("Name").unwrap_or_default().to_owned();
    let tags = retention::load_tags(ctx.store).await?;
    let mut pols = retention::edit_policies(ctx.store).await?;
    let mut p = Policy::new(&name);
    p.links = resolve_links(&tags, &b.list("RetentionPolicyTagLinks"))?;
    p.is_default = b.switch("IsDefault");
    p.is_default_arbitration = b.switch("IsDefaultArbitrationMailbox");
    if let Some(v) = b.str("RetentionId") {
        p.retention_id = parse_guid("RetentionId", v)?;
    }
    validate_policy(&tags, &pols, &p, None)?;
    if pols.iter().any(|o| o.name.eq_ignore_ascii_case(&name)) {
        return Err(exists(ctx, &name, "Retention Policies Container"));
    }
    if pols.len() >= MAX_POLICIES {
        return Err(Error::new(retention::too_many_policies()));
    }
    pols.push(p);
    let keep = pols.len() - 1;
    single_default(&mut pols, keep);
    retention::save_policies(ctx.store, &pols).await?;
    Ok(Out::table(vec![policy_obj(ctx, &pols[keep])], POLICY_TABLE))
}

fn find_policy(ctx: &Ctx<'_>, all: &[Policy], ident: &str) -> Result<usize, Error> {
    all.iter()
        .position(|p| retention::name_matches(ident, &p.name) || p.guid.eq_ignore_ascii_case(ident))
        .ok_or_else(|| not_found(ctx, ident))
}

pub(crate) async fn get_retention_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let all = retention::load_policies(ctx.store).await?;
    let found: Vec<&Policy> = match b.str("Identity") {
        Some(i) => {
            let f: Vec<&Policy> = all.iter().filter(|p| retention::name_matches(i, &p.name) || p.guid.eq_ignore_ascii_case(i)).collect();
            if f.is_empty() {
                return Err(not_found(ctx, i));
            }
            f
        }
        None => all.iter().collect(),
    };
    Ok(Out::table(found.into_iter().map(|p| policy_obj(ctx, p)).collect(), POLICY_TABLE))
}

pub(crate) async fn set_retention_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let tags = retention::load_tags(ctx.store).await?;
    let mut pols = retention::edit_policies(ctx.store).await?;
    let pos = find_policy(ctx, &pols, &ident)?;
    let mut p = pols[pos].clone();
    if let Some(m) = b.multi("RetentionPolicyTagLinks") {
        let wanted = apply_multi(p.links.clone(), m);
        p.links = resolve_links(&tags, &wanted)?;
    }
    if let Some(v) = b.bool("IsDefault") {
        p.is_default = v;
    }
    if let Some(v) = b.bool("IsDefaultArbitrationMailbox") {
        p.is_default_arbitration = v;
    }
    if let Some(v) = b.str("RetentionId") {
        p.retention_id = parse_guid("RetentionId", v)?;
    }
    validate_policy(&tags, &pols, &p, Some(pos))?;
    let old = p.name.clone();
    if let Some(n) = b.str("Name") {
        if !n.eq_ignore_ascii_case(&p.name) && pols.iter().any(|o| o.name.eq_ignore_ascii_case(n)) {
            return Err(exists(ctx, n, "Retention Policies Container"));
        }
        p.name = n.to_owned();
    }
    p.changed = chrono::Utc::now().timestamp();
    let renamed = p.name != old;
    let guid = p.guid.clone();
    let name = p.name.clone();
    pols[pos] = p;
    single_default(&mut pols, pos);
    super::common::mark_replaced(&b, &mut pols, &[("RetentionPolicyTagLinks", format!("/{pos}/links"))]);
    retention::save_policies(ctx.store, &pols).await?;
    if renamed {
        for a in ctx.store.accounts().await? {
            let attrs = ctx.store.attrs(a.id).await?;
            if attrs.iter().any(|x| x.name == retention::POLICY_ATTR && x.value.eq_ignore_ascii_case(&guid)) {
                ctx.store.set_attr(a.id, retention::POLICY_NAME_ATTR, &name, ex_store::Source::Local).await?;
            }
        }
    }
    Ok(Out::none())
}

pub(crate) async fn remove_retention_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut pols = retention::edit_policies(ctx.store).await?;
    let pos = find_policy(ctx, &pols, &ident)?;
    // `RemoveRetentionPolicy.InternalValidate`.
    if pols[pos].is_default || pols[pos].is_default_arbitration {
        return Err(Error::new(retention::default_stays(&ident)));
    }
    let gone = pols.remove(pos);
    retention::save_policies(ctx.store, &pols).await?;
    // The mailboxes that had the policy have none now.
    for a in ctx.store.accounts().await? {
        let attrs = ctx.store.attrs(a.id).await?;
        if attrs.iter().any(|x| x.name == retention::POLICY_ATTR && x.value.eq_ignore_ascii_case(&gone.guid)) {
            ctx.store.unset_attr(a.id, retention::POLICY_ATTR).await?;
            ctx.store.unset_attr(a.id, retention::POLICY_NAME_ATTR).await?;
        }
    }
    Ok(Out::none())
}

/// `Set-Mailbox -RetentionPolicy` (`SetMailboxBase.RetentionPolicy`): a policy name, or `$null` for none.
pub(crate) async fn apply_set_mailbox(ctx: &mut Ctx<'_>, id: i64, b: &Bound) -> Result<(), Error> {
    if b.is_null("RetentionPolicy") {
        ctx.store.unset_attr(id, retention::POLICY_ATTR).await?;
        ctx.store.unset_attr(id, retention::POLICY_NAME_ATTR).await?;
        return Ok(());
    }
    let Some(ident) = b.str("RetentionPolicy") else { return Ok(()) };
    let pols = retention::load_policies(ctx.store).await?;
    let Some(p) = pols.iter().find(|p| p.name.eq_ignore_ascii_case(ident) || p.guid.eq_ignore_ascii_case(ident)) else {
        return Err(Error::new(format!("The retention policy \"{ident}\" was not found. Please make sure that you  typed the name correctly.")));
    };
    ctx.store.set_attr(id, retention::POLICY_ATTR, &p.guid, ex_store::Source::Local).await?;
    ctx.store.set_attr(id, retention::POLICY_NAME_ATTR, &p.name, ex_store::Source::Local).await?;
    Ok(())
}

pub(crate) async fn start_managed_folder_assistant(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let snap = ctx.snapshot().await?;
    let id = match super::lookup::find_one(ctx, &snap, &ident, super::lookup::Scope::Mailbox, super::lookup::Miss::Object, super::lookup::Many::Entries) {
        Ok(crate::snapshot::Target::Account(id)) => id,
        _ => return Err(Error::new(format!("The specified mailbox \"{ident}\" doesn't exist."))),
    };
    // `StartElcAssistant` only asks the assistant to process the mailbox; exmail runs the pass now.
    let now = chrono::Utc::now();
    crate::mrm::run_mailbox(ctx.store, id, now).await?;
    crate::mrm::mark_run(ctx.store, id, now).await?;
    Ok(Out::none())
}
