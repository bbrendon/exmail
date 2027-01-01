//! `Get-AntiPhishPolicy`, `Set-AntiPhishPolicy`: the SPF, DKIM and DMARC checks of incoming mail.
//!
//! These cmdlets belong to Exchange Online; Exchange Server has none and no DMARC. Of the cloud's policy there is the part
//! about DMARC only, and every other parameter is unknown here: accepting one would promise a protection that does not exist.
//! There is exactly one policy, built in and always shown, so nothing makes or removes one. The documentation does not publish
//! the error texts, so the texts here are our own.

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::remotedomain::time;
use super::{Ctx, Error, Out};
use ex_store::antiphish::{AntiPhishPolicy, DmarcAction};

const NAME: &str = "AntiPhish Default";
/// The same on every server: the policy is there before anything is stored.
const GUID: &str = "6c0f5a52-3d1e-4b6b-9f0a-7f1c2f6f8a11";
const TABLE: &[&str] = &["Name", "Enabled", "HonorDmarcPolicy", "DmarcQuarantineAction", "DmarcRejectAction"];

fn dn(ctx: &Ctx<'_>) -> String {
    let dc: Vec<String> = ctx.env.default_domain().split('.').map(|l| format!("DC={l}")).collect();
    format!("CN={NAME},CN=AntiPhish,CN=Transport Settings,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}", dc.join(","))
}

fn object(ctx: &Ctx<'_>, p: &AntiPhishPolicy) -> Obj {
    let changed = |utc: bool| p.changed.map_or(Cell::Empty, |t| time(t, utc));
    Obj::new()
        .with("Name", Cell::text(NAME))
        .with("AdminDisplayName", Cell::text(&p.admin_display_name))
        .with("Enabled", Cell::Bool(p.enabled))
        .with("HonorDmarcPolicy", Cell::Bool(p.honor_dmarc_policy))
        .with("DmarcQuarantineAction", Cell::text(DmarcAction::MoveToJmf.name()))
        .with("DmarcRejectAction", Cell::text(p.dmarc_reject_action.name()))
        .with("IsDefault", Cell::Bool(true))
        .with("DistinguishedName", Cell::text(dn(ctx)))
        .with("Identity", Cell::text(NAME))
        .with("Guid", Cell::text(GUID))
        .with("WhenChanged", changed(false))
        .with("WhenChangedUTC", changed(true))
        .with("OrganizationId", Cell::Empty)
        .with("Id", Cell::text(NAME))
        .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"))
}

/// Characters that a terminal acts on or that change the order of the text around them: with them a value could fake lines of
/// output.
fn unprintable(c: char) -> bool {
    c.is_control() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// A value from elsewhere for an error text.
fn shown(v: &str) -> String {
    v.chars().flat_map(|c| if unprintable(c) { c.escape_default().collect::<Vec<_>>() } else { vec![c] }).collect()
}

fn known(ctx: &Ctx<'_>, b: &Bound) -> Result<(), Error> {
    match b.str("Identity") {
        Some(i) if ![NAME, GUID, &dn(ctx)].iter().any(|n| n.eq_ignore_ascii_case(i)) => {
            Err(Error::new(format!("The operation couldn't be performed because object '{}' couldn't be found on '{}'. The only policy is '{NAME}'.", shown(i), ctx.env.hostname)))
        }
        _ => Ok(()),
    }
}

pub(crate) async fn get_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    known(ctx, &b)?;
    let p = ctx.store.load_anti_phish_policy().await?;
    Ok(Out::table(vec![object(ctx, &p)], TABLE))
}

/// The value of an action parameter, one of `allowed`.
fn action(b: &Bound, param: &'static str, allowed: &[DmarcAction]) -> Result<Option<DmarcAction>, Error> {
    if !b.has(param) {
        return Ok(None);
    }
    let v = b.str(param).unwrap_or_default();
    if let Some(a) = allowed.iter().find(|a| a.name().eq_ignore_ascii_case(v)) {
        return Ok(Some(*a));
    }
    let names = allowed.iter().map(|a| a.name()).collect::<Vec<_>>().join(" or ");
    let why = if v.eq_ignore_ascii_case("Quarantine") { "the quarantine of this server isn't available for mail that fails DMARC".to_owned() } else { format!("'{}' isn't an action for it", shown(v)) };
    Err(Error::new(format!("{param} can't be set to this value: {why}. Use {names}.")).with_param(param))
}

pub(crate) async fn set_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    known(ctx, &b)?;
    // For a domain with `p=quarantine` there is one action, so there is nothing to store.
    action(&b, "DmarcQuarantineAction", &[DmarcAction::MoveToJmf])?;
    let reject = action(&b, "DmarcRejectAction", &[DmarcAction::MoveToJmf, DmarcAction::Reject])?;
    if b.str("AdminDisplayName").is_some_and(|n| n.contains(unprintable)) {
        return Err(Error::new("AdminDisplayName can't contain line breaks or other control characters.").with_param("AdminDisplayName"));
    }
    let (before, now) = ctx
        .store
        .update_anti_phish_policy(|before| {
            // A damaged record: whether mail is checked from now on is for the administrator to say, not for a default.
            let before = match before {
                Err(e) if !b.has("Enabled") => return Err(e),
                other => other.ok(),
            };
            let mut p = before.clone().unwrap_or_default();
            if b.has("AdminDisplayName") {
                p.admin_display_name = b.str("AdminDisplayName").unwrap_or_default().to_owned();
            }
            p.enabled = b.bool("Enabled").unwrap_or(p.enabled);
            p.honor_dmarc_policy = b.bool("HonorDmarcPolicy").unwrap_or(p.honor_dmarc_policy);
            p.dmarc_reject_action = reject.unwrap_or(p.dmarc_reject_action);
            if before.as_ref() != Some(&p) {
                p.changed = Some(chrono::Utc::now().timestamp());
            }
            Ok((p.clone(), (before, p)))
        })
        .await?;
    match before {
        None => {
            let flag = |v: bool| if v { "$true" } else { "$false" };
            ctx.warn(format!(
                "The stored policy was damaged and has been replaced. Settings you didn't give have their default value. The policy is now: Enabled {}, HonorDmarcPolicy {}, DmarcRejectAction {}.",
                flag(now.enabled),
                flag(now.honor_dmarc_policy),
                now.dmarc_reject_action.name()
            ));
        }
        Some(before) if before == now => ctx.warn(format!("The command completed successfully but no settings of '{NAME}' have been modified.")),
        Some(_) => {}
    }
    if b.bool("HonorDmarcPolicy") == Some(true) && !now.enabled {
        ctx.warn(format!("HonorDmarcPolicy has no effect while the policy isn't enabled: incoming mail isn't checked. To enable it, run Set-AntiPhishPolicy -Identity \"{NAME}\" -Enabled $true"));
    }
    Ok(Out::none())
}
