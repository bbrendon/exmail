//! `New-JournalRule`, `Get-JournalRule`, `Set-JournalRule`, `Remove-JournalRule`, `Enable-JournalRule`,
//! `Disable-JournalRule`: the rules of the journal agent.
//!
//! Validated
//! against the lab (analysis/100-journaling-trace.md section 1). Not in this slice: `-LawfulInterception` and its
//! parameters (`FullReport`, `NonUserGeneratedHeaders`, `ExpiryDate`), the multi-tenancy checks.

use super::args::{Bound, EnumDef, Kind, Param, p};
use super::fmt::{Cell, Obj};
use super::lookup::{self, Miss, Scope as RScope};
use super::{Ctx, Error, Out};
use crate::transport::journal::{self, JournalRule, Scope};

pub static JOURNAL_SCOPE: EnumDef = EnumDef { ty: "Microsoft.Exchange.MessagingPolicies.Journaling.JournalRuleScope", names: &["Internal", "External", "Global"] };

/// The columns of the default table (the object has no format file entry in the lab: PowerShell's own).
const TABLE: &[&str] = &["Recipient", "JournalEmailAddress", "Scope", "Enabled", "ExpiryDate", "RuleType", "Identity", "DistinguishedName"];

pub(crate) fn new_params() -> Vec<Param> {
    vec![
        p("Name", Kind::Str).req(),
        p("JournalEmailAddress", Kind::Str).req(),
        p("Recipient", Kind::Str),
        p("Scope", Kind::Enum(&JOURNAL_SCOPE)),
        p("Enabled", Kind::Bool),
    ]
}

pub(crate) fn set_params() -> Vec<Param> {
    vec![
        p("Identity", Kind::Str).req(),
        p("Name", Kind::Str),
        p("JournalEmailAddress", Kind::Str),
        p("Recipient", Kind::Str),
        p("Scope", Kind::Enum(&JOURNAL_SCOPE)),
    ]
}

fn arg_error(msg: &str, param: &str) -> Error {
    Error::new(format!("{msg}\nParameter name: {param}"))
}

fn valid_smtp(a: &str) -> bool {
    match a.split_once('@') {
        Some((l, d)) => !l.is_empty() && !d.is_empty() && !a.contains(char::is_whitespace) && d.contains('.') && !d.contains('@') && a.len() <= 320,
        None => false,
    }
}

/// `SmtpAddress` parameter binding (`Recipient`).
fn smtp_param(param: &str, v: &str) -> Result<String, Error> {
    let t = v.trim();
    if valid_smtp(t) {
        return Ok(t.to_owned());
    }
    Err(Error::new(format!(
        "Cannot process argument transformation on parameter '{param}'. Cannot convert value \"{v}\" to type \"Microsoft.Exchange.Data.SmtpAddress\". Error: \"The email address \"{v}\" isn't correct. Please use this format: user name, the @ sign, followed by the domain name. For example, tonysmith@contoso.com or tony.smith@contoso.com.\""
    )))
}

/// `JournalRuleCommon`: the journal address, as an SMTP address or the primary address of the one recipient it names.
async fn journal_address(ctx: &mut Ctx<'_>, v: &str) -> Result<String, Error> {
    let t = v.trim();
    if valid_smtp(t) {
        return Ok(t.to_owned());
    }
    let snap = ctx.snapshot().await?;
    let found = lookup::find_all(ctx, &snap, t, RScope::Recipient);
    match found.len() {
        0 => Err(Error::new("No recipient matched the specified parameter value.")),
        1 => snap
            .facts(found[0])
            .and_then(|f| f.primary)
            .ok_or_else(|| Error::new("The specified recipient doesn't have a valid primary SMTP address.")),
        _ => Err(Error::new("More than one recipient matched the specified parameter value.")),
    }
}

fn find(ctx: &Ctx<'_>, all: &[JournalRule], ident: &str) -> Result<usize, Error> {
    all.iter()
        .position(|r| r.name.eq_ignore_ascii_case(ident) || r.guid.eq_ignore_ascii_case(ident))
        .ok_or_else(|| lookup::miss_error(ctx, ident, Miss::Object))
}

fn when(secs: i64) -> Cell {
    chrono::DateTime::from_timestamp(secs, 0).map_or(Cell::Empty, |t| Cell::text(t.with_timezone(&chrono::Local).format("%-m/%-d/%Y %-I:%M:%S %p").to_string()))
}

fn object(ctx: &Ctx<'_>, r: &JournalRule) -> Obj {
    let dc: Vec<String> = ctx.env.default_domain().split('.').map(|l| format!("DC={l}")).collect();
    let dn = format!(
        "CN={},CN=JournalingVersioned,CN=Rules,CN=Transport Settings,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}",
        r.name,
        dc.join(",")
    );
    Obj::new()
        .with("Recipient", Cell::opt(r.recipient.as_deref()))
        .with("JournalEmailAddress", Cell::text(&r.address))
        .with("Scope", Cell::text(r.scope.name()))
        .with("Enabled", Cell::Bool(r.enabled))
        .with("ExpiryDate", Cell::Empty)
        .with("RuleType", Cell::text("Journaling"))
        .with("Identity", Cell::text(&r.name))
        .with("DistinguishedName", Cell::text(dn))
        .with("Guid", Cell::text(&r.guid))
        .with("ImmutableId", Cell::text(&r.guid))
        .with("OrganizationId", Cell::Empty)
        .with("Name", Cell::text(&r.name))
        .with("IsValid", Cell::Bool(true))
        .with("WhenChanged", when(r.changed))
        .with("ExchangeVersion", Cell::text("0.1 (8.0.535.0)"))
        .with("ObjectState", Cell::text("Unchanged"))
}

fn scope_arg(b: &Bound) -> Result<Option<Scope>, Error> {
    Ok(match b.str("Scope") {
        None => None,
        Some(s) => Some(Scope::parse(s).ok_or_else(|| Error::new(format!("Cannot convert value \"{s}\" to type JournalRuleScope.")))?),
    })
}

pub(crate) async fn new_journal_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    // `NewJournalRule.InternalProcessRecord`.
    let name = b.str("Name").unwrap_or_default().trim().to_owned();
    if name.is_empty() {
        return Err(Error::new("The Rule Name field cannot be blank."));
    }
    let recipient = match b.str("Recipient") {
        Some(r) => Some(smtp_param("Recipient", r)?),
        None => None,
    };
    let address = journal_address(ctx, b.str("JournalEmailAddress").unwrap_or_default()).await?;
    let mut all = journal::edit_all(ctx.store).await?;
    if all.iter().any(|r| r.name.eq_ignore_ascii_case(&name)) {
        return Err(arg_error("A journal rule with that name already exists.", "Name"));
    }
    if all.len() >= journal::MAX_RULES {
        return Err(Error::new("The number of rules exceeds the maximum number of rules allowed."));
    }
    let r = JournalRule {
        guid: uuid::Uuid::new_v4().to_string(),
        name,
        enabled: b.bool("Enabled").unwrap_or(false),
        recipient,
        address,
        scope: scope_arg(&b)?.unwrap_or(Scope::Global),
        changed: chrono::Utc::now().timestamp(),
    };
    all.push(r.clone());
    journal::save_all(ctx.store, &all).await?;
    Ok(Out::list_of(vec![object(ctx, &r)], &["Name", "Enabled", "Recipient", "JournalEmailAddress", "Scope", "RuleType", "ExpiryDate", "Identity", "Guid"]))
}

pub(crate) async fn get_journal_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let all = journal::load_all(ctx.store).await?;
    let shown: Vec<&JournalRule> = match b.str("Identity") {
        Some(i) => vec![&all[find(ctx, &all, i)?]],
        None => all.iter().collect(),
    };
    Ok(Out::table(shown.into_iter().map(|r| object(ctx, r)).collect(), TABLE))
}

pub(crate) async fn set_journal_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let mut all = journal::edit_all(ctx.store).await?;
    let pos = find(ctx, &all, b.str("Identity").unwrap_or_default())?;
    let mut r = all[pos].clone();
    if b.is_null("JournalEmailAddress") {
        // `SetJournalRule`: `NoRecipients` for a JournalEmailAddress modified to null.
        return Err(arg_error("No recipient matched the specified parameter value.", "JournalEmailAddress"));
    }
    if let Some(a) = b.str("JournalEmailAddress") {
        r.address = journal_address(ctx, a).await?;
    }
    if b.is_null("Recipient") {
        r.recipient = None;
    } else if let Some(v) = b.str("Recipient") {
        r.recipient = Some(smtp_param("Recipient", v)?);
    }
    if let Some(s) = scope_arg(&b)? {
        r.scope = s;
    }
    if let Some(n) = b.str("Name") {
        let n = n.trim();
        if n.is_empty() {
            return Err(Error::new("The Rule Name field cannot be blank."));
        }
        if all.iter().enumerate().any(|(i, o)| i != pos && o.name.eq_ignore_ascii_case(n)) {
            return Err(Error::new("A rule with this name already exists."));
        }
        r.name = n.to_owned();
    }
    r.changed = chrono::Utc::now().timestamp();
    all[pos] = r;
    journal::save_all(ctx.store, &all).await?;
    Ok(Out::none())
}

pub(crate) async fn remove_journal_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let mut all = journal::edit_all(ctx.store).await?;
    let pos = find(ctx, &all, b.str("Identity").unwrap_or_default())?;
    all.remove(pos);
    journal::save_all(ctx.store, &all).await?;
    Ok(Out::none())
}

async fn set_enabled(ctx: &mut Ctx<'_>, b: Bound, enabled: bool) -> Result<Out, Error> {
    let mut all = journal::edit_all(ctx.store).await?;
    let pos = find(ctx, &all, b.str("Identity").unwrap_or_default())?;
    if all[pos].enabled != enabled {
        all[pos].enabled = enabled;
        all[pos].changed = chrono::Utc::now().timestamp();
        journal::save_all(ctx.store, &all).await?;
    }
    Ok(Out::none())
}

pub(crate) async fn enable_journal_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    set_enabled(ctx, b, true).await
}

pub(crate) async fn disable_journal_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    set_enabled(ctx, b, false).await
}
