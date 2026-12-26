//! The mailbox owner's own options, for OWA's options commands (`Services.Wcf.GetMailboxByIdentityCommand`,
//! `SetMailboxCommand`, `SetUserCommand`, `GetMailboxPermissionCommand`).
//!
//! Exchange runs `Get-Mailbox`, `Set-Mailbox`, `Set-User` and `Get-MailboxPermission` for them with the caller's RBAC
//! role assignment policy, whose roles (`MyBaseOptions`, `MyContactInformation`) are scoped to the user himself: an
//! identity that names anybody else is not found. These functions are those cmdlets restricted that way, over the same
//! directory attributes the shell's cmdlets read and write; the values come typed, not through the shell's text binder.

use super::common::{check_smtp, set_attr};
use super::lookup::{self, Many, Miss, Scope};
use super::{Ctx, Env, Error};
use crate::props::ATTR_PROPS;
use crate::snapshot::Target;
use ex_store::{Store, mailbox_rights};

/// `ForwardingSmtpAddress` (a `ProxyAddress`, kept without its `smtp:` prefix) and `DeliverToMailboxAndForward`.
pub const FORWARDING_SMTP_ADDRESS: &str = "forwarding_smtp_address";
pub const DELIVER_TO_MAILBOX_AND_FORWARD: &str = "deliver_to_mailbox_and_forward";
/// `ExternalOofOptions` (`msExchExternalOOFOptions`): `External` (the default) or `InternalOnly`.
pub const EXTERNAL_OOF_OPTIONS: &str = "external_oof_options";
/// `ForwardingAddress` (AD `altRecipient`): a [`crate::TargetRef`] (`account:<id>`, `contact:<id>`, ...).
pub const FORWARDING_ADDRESS: &str = "forwarding_address";

/// The `Set-User` parameters of the `MyContactInformation` role (the part a user may change about himself).
pub const CONTACT_PROPS: [&str; 10] = [
    "City",
    "CountryOrRegion",
    "Fax",
    "HomePhone",
    "MobilePhone",
    "Office",
    "Phone",
    "PostalCode",
    "StateOrProvince",
    "StreetAddress",
];

/// The longest value of each string property (`StringLengthConstraint` of the AD schema definitions).
fn max_length(prop: &str) -> Option<usize> {
    Some(match prop {
        "Fax" | "HomePhone" | "MobilePhone" | "Phone" => 64,
        "City" | "Office" | "StateOrProvince" => 128,
        "PostalCode" => 40,
        "StreetAddress" => 1024,
        _ => return None,
    })
}

/// What `Get-Mailbox` shows of a mailbox the user may see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnMailbox {
    pub id: i64,
    /// The `Identity` (`domain/Users/name`).
    pub identity: String,
    pub display_name: String,
    /// `RecipientTypeDetails` (`UserMailbox`, `SharedMailbox`, ...).
    pub recipient_type_details: &'static str,
    pub forwarding_smtp_address: Option<String>,
    pub deliver_to_mailbox_and_forward: bool,
}

fn ctx<'a>(store: &'a Store, env: &'a Env) -> Ctx<'a> {
    Ctx {
        store,
        env,
        warnings: Vec::new(),
        caller: None,
    }
}

/// The mailbox `ident` names (the caller's own when `None`), within the caller's scope: any other recipient, or
/// nothing, is the cmdlet's "couldn't be found" error.
// The `Self` implicit scope of the end-user roles; ADRecipient reads outside it find no object.
pub async fn own_mailbox(
    store: &Store,
    env: &Env,
    self_id: i64,
    ident: Option<&str>,
) -> Result<OwnMailbox, Error> {
    let ctx = ctx(store, env);
    let snap = ctx.snapshot().await?;
    let id = match ident {
        None => self_id,
        // Only the caller is in scope, so an identity that also names him finds him alone.
        Some(i)
            if lookup::find_all(&ctx, &snap, i, Scope::Mailbox)
                .contains(&Target::Account(self_id)) =>
        {
            self_id
        }
        Some(i) => return Err(lookup::miss_error(&ctx, i, Miss::Object)),
    };
    let f = snap
        .facts(Target::Account(id))
        .ok_or_else(|| lookup::miss_error(&ctx, ident.unwrap_or_default(), Miss::Object))?;
    Ok(OwnMailbox {
        id,
        identity: ctx.env.identity(&f.name),
        display_name: f.display_name.clone(),
        recipient_type_details: f.details,
        forwarding_smtp_address: f.attrs.get(FORWARDING_SMTP_ADDRESS).cloned(),
        deliver_to_mailbox_and_forward: f
            .attrs
            .get(DELIVER_TO_MAILBOX_AND_FORWARD)
            .is_some_and(|v| v == "true"),
    })
}

/// `Set-Mailbox -ForwardingSmtpAddress` / `-DeliverToMailboxAndForward` of a mailbox: `Some(None)` clears the address.
pub async fn set_forwarding(
    store: &Store,
    env: &Env,
    id: i64,
    address: Option<Option<&str>>,
    deliver_and_forward: Option<bool>,
) -> Result<(), Error> {
    let ctx = ctx(store, env);
    let t = Target::Account(id);
    // Validate before anything is written: the task saves the object once, or not at all.
    let address = match address {
        Some(Some(a)) => Some(Some(check_smtp(a)?)),
        Some(None) => Some(None),
        None => None,
    };
    if let Some(a) = address {
        set_attr(&ctx, t, FORWARDING_SMTP_ADDRESS, a.as_deref()).await?;
    }
    if let Some(v) = deliver_and_forward {
        set_attr(
            &ctx,
            t,
            DELIVER_TO_MAILBOX_AND_FORWARD,
            Some(if v { "true" } else { "false" }),
        )
        .await?;
    }
    Ok(())
}

/// The person attributes `Get-User` shows (`FirstName`, `City`, ...) that have a value.
pub async fn user_attributes(
    store: &Store,
    env: &Env,
    id: i64,
) -> Result<Vec<(&'static str, String)>, Error> {
    let ctx = ctx(store, env);
    let snap = ctx.snapshot().await?;
    let Some(f) = snap.facts(Target::Account(id)) else {
        return Ok(Vec::new());
    };
    Ok(ATTR_PROPS
        .iter()
        .filter_map(|(p, a)| f.attrs.get(*a).map(|v| (*p, v.clone())))
        .collect())
}

/// `Set-User` of the user's own contact properties ([`CONTACT_PROPS`]); `None` or an empty value clears one.
pub async fn set_contact_info(
    store: &Store,
    env: &Env,
    id: i64,
    changes: &[(&str, Option<&str>)],
) -> Result<(), Error> {
    let ctx = ctx(store, env);
    let t = Target::Account(id);
    let mut todo = Vec::new();
    for (prop, value) in changes {
        let Some((name, attr)) = CONTACT_PROPS
            .iter()
            .find(|p| p.eq_ignore_ascii_case(prop))
            .and_then(|p| ATTR_PROPS.iter().find(|(n, _)| n == p))
        else {
            return Err(Error::new(format!(
                "A parameter cannot be found that matches parameter name '{prop}'."
            )));
        };
        let len = value.map_or(0, |v| v.encode_utf16().count());
        if let Some(max) = max_length(name).filter(|m| len > *m) {
            return Err(Error::new(format!(
                "The property is too long. The maximum length is {max} and the length of the value provided is {len}."
            )));
        }
        todo.push((*attr, value.filter(|v| !v.is_empty())));
    }
    for (attr, value) in todo {
        set_attr(&ctx, t, attr, value).await?;
    }
    Ok(())
}

/// The rights of the first permission entry `Get-MailboxPermission -Identity <mailbox> -User <user>` lists, as
/// Exchange's `MailboxRights` names in flag order; empty when the user has none or is not found (the command ignores
/// the task's errors).
pub async fn mailbox_rights_of(
    store: &Store,
    env: &Env,
    mailbox_id: i64,
    user: &str,
) -> Result<Vec<&'static str>, Error> {
    let ctx = ctx(store, env);
    let snap = ctx.snapshot().await?;
    let trustee = match lookup::find_one(
        &ctx,
        &snap,
        user,
        Scope::Principal,
        Miss::UserOrGroup,
        Many::UsersOrGroups,
    ) {
        Ok(t) => lookup::trustee_of(t),
        Err(_) => None,
    };
    let Some(trustee) = trustee else {
        return Ok(Vec::new());
    };
    let grant = snap
        .grants
        .get(&mailbox_id)
        .and_then(|g| g.iter().find(|g| g.trustee == trustee));
    let rights = match grant {
        Some(g) if g.deny != 0 => g.deny,
        Some(g) => g.rights & !(mailbox_rights::SEND_AS | mailbox_rights::SEND_ON_BEHALF),
        None => 0,
    };
    // `NT AUTHORITY\SELF` is an entry of its own: the user's own SID matches no entry of his own mailbox.
    if rights == 0 {
        return Ok(Vec::new());
    }
    Ok([
        (mailbox_rights::FULL_ACCESS, "FullAccess"),
        (mailbox_rights::SEND_AS, "SendAs"),
        (mailbox_rights::EXTERNAL_ACCOUNT, "ExternalAccount"),
        (mailbox_rights::DELETE_ITEM, "DeleteItem"),
        (mailbox_rights::READ_PERMISSION, "ReadPermission"),
        (mailbox_rights::CHANGE_PERMISSION, "ChangePermission"),
        (mailbox_rights::CHANGE_OWNER, "ChangeOwner"),
    ]
    .into_iter()
    .filter(|(bit, _)| rights & bit != 0)
    .map(|(_, n)| n)
    .collect())
}
