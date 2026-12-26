//! `Get-InboxRule`, `New-InboxRule`, `Set-InboxRule`, `Remove-InboxRule`, `Enable-InboxRule` and `Disable-InboxRule`: the
//! server-side rules of a mailbox (the rule table Outlook shows and delivery runs).
//!
//! The rules live in the mailbox store and are converted between the stored form and the properties of the `InboxRule` object
//! by the EWS and OWA code (`ex-ews` sits above this crate), so the server hands the shell an [`InboxRules`] in [`super::Env`].
//! The members it exchanges are the properties of `Get-InboxRule` (the same members Outlook on the web's `InboxRule` has):
//! this module binds the parameters of the cmdlets to them, resolves recipients and folders, and writes the objects.

use super::args::Bound;
use super::common::apply_multi;
use super::fmt::{Cell, Obj};
use super::lookup::{self, Scope};
use super::mobile::BoxFut;
use super::{Ctx, Error, Out};
use crate::snapshot::{Snapshot, Target};
use serde_json::{Map, Value, json};

/// What the Inbox holds of Outlook's own rule list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BlobState {
    /// The associated `IPM.RuleOrganizer` messages exist (rules Outlook turned off are kept there).
    pub exists: bool,
    /// `OWA.UserOptions` `NewEnabledPonts` has the bit 0x10: the user chose to always delete the blob.
    pub always_delete: bool,
}

/// The rules of a mailbox. The members are the properties of `Get-InboxRule`.
pub trait InboxRules: Send + Sync {
    /// The rules in priority order as `Get-InboxRule` shows them (every member, the folders as identities, `Description`).
    /// `include_hidden`: every rule of the Inbox, not only the Inbox rules (`Get-InboxRule -IncludeHidden`).
    fn list(&self, account_id: i64, include_hidden: bool)
    -> BoxFut<'_, Result<Vec<Value>, String>>;
    /// Adds a rule from the members given (`Name`, `Priority`, the conditions and actions); answers the rule as stored.
    /// `remove_blob`: the Outlook rule blob is deleted with the save.
    fn create(
        &self,
        account_id: i64,
        members: Map<String, Value>,
        remove_blob: bool,
    ) -> BoxFut<'_, Result<Value, String>>;
    /// Changes the members given of the rule with this `RuleIdentity`.
    fn change(
        &self,
        account_id: i64,
        rule_number: u64,
        members: Map<String, Value>,
        remove_blob: bool,
    ) -> BoxFut<'_, Result<(), String>>;
    /// Switches the rule on or off, whatever it holds. `false`: no such rule.
    fn set_enabled(
        &self,
        account_id: i64,
        rule_number: u64,
        on: bool,
        remove_blob: bool,
    ) -> BoxFut<'_, Result<bool, String>>;
    /// Deletes the rule.
    fn remove(
        &self,
        account_id: i64,
        rule_number: u64,
        remove_blob: bool,
    ) -> BoxFut<'_, Result<(), String>>;
    fn blob(&self, account_id: i64) -> BoxFut<'_, Result<BlobState, String>>;
    fn always_delete_blob(&self, account_id: i64) -> BoxFut<'_, Result<(), String>>;
}

fn backend<'a>(ctx: &'a Ctx<'_>) -> Result<&'a dyn InboxRules, Error> {
    ctx.env.inbox_rules.as_deref().ok_or_else(|| {
        Error::new("The Inbox rules of the mailbox are not available in this process.")
    })
}

fn store_err(e: String) -> Error {
    Error::new(e)
}

// ---------------------------------------------------------------------------------------------- identity

/// What an `-Identity` of an Inbox rule names.
struct RuleRef {
    mailbox: Option<String>,
    name: Option<String>,
    number: Option<u64>,
    raw: String,
}

fn parse_ref(ident: &str) -> Result<RuleRef, Error> {
    let chars: Vec<char> = ident.chars().collect();
    let mut split = None;
    let mut i = chars.len();
    while i > 0 {
        i -= 1;
        if chars[i] == '\\' {
            // an escaped separator is a pair
            if i > 0 && chars[i - 1] == '\\' {
                i -= 1;
                continue;
            }
            split = Some(i);
            break;
        }
    }
    if split == Some(0)
        || split == Some(chars.len().saturating_sub(1))
            && !chars.is_empty()
            && chars[chars.len() - 1] == '\\'
    {
        return Err(Error::new(
            "The value specified for parameter 'inboxRuleId' is in an invalid format.\nParameter name: inboxRuleId",
        ));
    }
    let (mailbox, tail): (Option<String>, String) = match split {
        Some(at) => (
            Some(chars[..at].iter().collect()),
            chars[at + 1..].iter().collect(),
        ),
        None => (None, ident.to_owned()),
    };
    let tail = tail.replace("\\\\", "\\");
    let (name, number) = match tail.parse::<u64>() {
        Ok(n) => (None, Some(n)),
        Err(_) => (Some(tail), None),
    };
    Ok(RuleRef {
        mailbox: mailbox.filter(|m| !m.is_empty()),
        name,
        number,
        raw: ident.to_owned(),
    })
}

fn mailbox_account(ctx: &Ctx<'_>, snap: &Snapshot, m: &str) -> Result<i64, Error> {
    match lookup::find_all(ctx, snap, m, Scope::Mailbox).as_slice() {
        [] => Err(Error::new(format!(
            "The specified mailbox \"{m}\" doesn't exist."
        ))),
        [Target::Account(id)] => Ok(*id),
        [_] => Err(Error::new(format!(
            "The specified mailbox \"{m}\" doesn't exist."
        ))),
        _ => Err(Error::new(format!(
            "The specified mailbox \"{m}\"  isn't unique."
        ))),
    }
}

/// Is the caller (`Ctx::caller`) limited to her own mailbox for this cmdlet? Every role entry that allows the cmdlet has a recipient
/// scope of `Self` (the end user's `MyBaseOptions`); the local operator and an organization-wide role are not limited.
pub(super) fn self_only(ctx: &Ctx<'_>, cmdlet: &str, params: &[String], read: bool) -> Option<i64> {
    use crate::rbac_model::{DEFAULT_SNAPIN, ScopeType};
    let c = ctx.caller?;
    let lists = c.parameter_scopes(&format!("{DEFAULT_SNAPIN}\\{cmdlet}"), params);
    let unrestricted = lists.iter().all(|l| l.iter().any(|s| if read { super::invoke::is_wide(s.recipient_read) && s.recipient_read != ScopeType::NotApplicable } else { super::invoke::is_wide(s.recipient_write) }));
    (!unrestricted).then_some(c.account)
}

/// The mailbox of a call and the rule it names, when an `-Identity` is given. A caller whose role is scoped to `Self` always works on
/// her own mailbox: without `-Mailbox` and a mailbox in the identity it is hers, and another mailbox is out of scope.
fn target(ctx: &Ctx<'_>, snap: &Snapshot, b: &Bound, cmdlet: &str) -> Result<(i64, Option<RuleRef>), Error> {
    let rule = match b.str("Identity") {
        Some(i) => Some(parse_ref(i)?),
        None => None,
    };
    let from_ident = rule.as_ref().and_then(|r| r.mailbox.clone());
    if from_ident.is_some() && b.str("Mailbox").is_some() {
        return Err(Error::new(
            "You can't use both the Identity and Mailbox parameters to specify a mailbox.",
        ));
    }
    let read = cmdlet.starts_with("Get-");
    let own = self_only(ctx, cmdlet, &b.names().map(str::to_owned).collect::<Vec<_>>(), read);
    let Some(m) = from_ident.or_else(|| b.str("Mailbox").map(str::to_owned)) else {
        if let Some(me) = ctx.caller.map(|c| c.account) {
            return Ok((me, rule));
        }
        return Err(Error::new(
            "The mailbox of the user running the command can't be determined. Specify the Mailbox parameter.",
        ));
    };
    let account = mailbox_account(ctx, snap, &m)?;
    if let Some(me) = own
        && account != me
    {
        let id = ctx.env.identity(&owner_name(snap, account));
        let (scope, hint) = if read { ("read", " You may need elevated permissions.") } else { ("write", "") };
        return Err(Error::new(format!(
            "The operation on mailbox \"{id}\" failed because it's out of the current user's {scope} scope.{hint} The object '{id}' must be within the read scope before and after it's modified. Can't perform the save operation."
        )));
    }
    Ok((account, rule))
}

// ---------------------------------------------------------------------------------------------- members

/// The `RuleIdentity` of a presented rule: the number after the last backslash of its identity.
fn rule_number(v: &Value) -> u64 {
    v["Identity"]["RawIdentity"]
        .as_str()
        .and_then(|s| s.rsplit('\\').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// A recipient the way `ADRecipientOrAddress.ToString` shows it.
fn person_text(p: &Value) -> String {
    let addr = p["SmtpAddress"]
        .as_str()
        .or_else(|| p["Address"].as_str())
        .unwrap_or_default();
    let name = p["DisplayName"].as_str().unwrap_or(addr);
    format!("\"{name}\" [SMTP:{addr}]")
}

fn is_null(v: &Value) -> bool {
    v.is_null() || v.as_array().is_some_and(Vec::is_empty)
}

/// `ByteQuantifiedSize.ToString`: the largest unit that keeps the value at 1 or more, and the byte count.
pub(crate) fn size_text(bytes: u64) -> String {
    let d = bytes.to_string();
    let mut grouped = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(c);
    }
    let units = ["B", "KB", "MB", "GB", "TB"];
    let (mut u, mut v) = (0, bytes as f64);
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    let num = if u == 0 {
        bytes.to_string()
    } else {
        format!("{v:.3}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    };
    format!("{num} {} ({grouped} bytes)", units[u])
}

/// `RuleDescription.ToString` of the description members.
fn description_text(d: &Value) -> String {
    let lines = |key: &str, head: &str, delim: &str, out: &mut String| {
        let items = strings(&d[key]);
        if items.is_empty() {
            return;
        }
        out.push_str(head);
        out.push_str("\r\n");
        for (i, l) in items.iter().enumerate() {
            out.push('\t');
            if i > 0 {
                out.push_str(delim);
                out.push(' ');
            }
            out.push_str(l);
            out.push_str("\r\n");
        }
    };
    let mut s = String::new();
    lines(
        "ConditionDescriptions",
        d["RuleDescriptionIf"].as_str().unwrap_or("If the message:"),
        "and",
        &mut s,
    );
    lines(
        "ActionDescriptions",
        d["RuleDescriptionTakeActions"]
            .as_str()
            .unwrap_or("Take the following actions:"),
        "and",
        &mut s,
    );
    lines(
        "ExceptionDescriptions",
        d["RuleDescriptionExceptIf"]
            .as_str()
            .unwrap_or("Except if the message:"),
        "or",
        &mut s,
    );
    s
}

/// How a member of the rule is shown.
#[derive(Clone, Copy)]
enum K {
    Words,
    Flag,
    Text,
    People,
    Size,
    Folder,
    Date,
    /// `FlaggedForAction`: the text of `ClientStrings.RequestedAction*` of the `RequestedAction` the rule holds.
    Flagged,
    Other,
}

/// Every property of `Get-InboxRule | Format-List *` after `SupportedByTask`, with the `ExceptIf` twin right after its condition.
const MEMBERS: &[(&str, K)] = &[
    ("BodyContainsWords", K::Words),
    ("ExceptIfBodyContainsWords", K::Words),
    ("FlaggedForAction", K::Flagged),
    ("ExceptIfFlaggedForAction", K::Flagged),
    ("FromAddressContainsWords", K::Words),
    ("ExceptIfFromAddressContainsWords", K::Words),
    ("From", K::People),
    ("ExceptIfFrom", K::People),
    ("HasAttachment", K::Flag),
    ("ExceptIfHasAttachment", K::Flag),
    ("HasClassification", K::Other),
    ("ExceptIfHasClassification", K::Other),
    ("HeaderContainsWords", K::Words),
    ("ExceptIfHeaderContainsWords", K::Words),
    ("FromSubscription", K::Other),
    ("ExceptIfFromSubscription", K::Other),
    ("MessageTypeMatches", K::Text),
    ("ExceptIfMessageTypeMatches", K::Text),
    ("MyNameInCcBox", K::Flag),
    ("ExceptIfMyNameInCcBox", K::Flag),
    ("MyNameInToBox", K::Flag),
    ("ExceptIfMyNameInToBox", K::Flag),
    ("MyNameInToOrCcBox", K::Flag),
    ("ExceptIfMyNameInToOrCcBox", K::Flag),
    ("MyNameNotInToBox", K::Flag),
    ("ExceptIfMyNameNotInToBox", K::Flag),
    ("ReceivedAfterDate", K::Date),
    ("ExceptIfReceivedAfterDate", K::Date),
    ("ReceivedBeforeDate", K::Date),
    ("ExceptIfReceivedBeforeDate", K::Date),
    ("RecipientAddressContainsWords", K::Words),
    ("ExceptIfRecipientAddressContainsWords", K::Words),
    ("SentOnlyToMe", K::Flag),
    ("ExceptIfSentOnlyToMe", K::Flag),
    ("SentTo", K::People),
    ("ExceptIfSentTo", K::People),
    ("SubjectContainsWords", K::Words),
    ("ExceptIfSubjectContainsWords", K::Words),
    ("SubjectOrBodyContainsWords", K::Words),
    ("ExceptIfSubjectOrBodyContainsWords", K::Words),
    ("WithImportance", K::Text),
    ("ExceptIfWithImportance", K::Text),
    ("WithinSizeRangeMaximum", K::Size),
    ("ExceptIfWithinSizeRangeMaximum", K::Size),
    ("WithinSizeRangeMinimum", K::Size),
    ("ExceptIfWithinSizeRangeMinimum", K::Size),
    ("WithSensitivity", K::Text),
    ("ExceptIfWithSensitivity", K::Text),
    ("ApplyCategory", K::Words),
    ("ApplySystemCategory", K::Words),
    ("CopyToFolder", K::Folder),
    ("DeleteMessage", K::Flag),
    ("DeleteSystemCategory", K::Words),
    ("ForwardAsAttachmentTo", K::People),
    ("ForwardTo", K::People),
    ("MarkAsRead", K::Flag),
    ("MarkImportance", K::Text),
    ("MoveToFolder", K::Folder),
    ("PinMessage", K::Flag),
    ("RedirectTo", K::People),
];

fn member_cell(v: &Value, k: K) -> Cell {
    match k {
        K::Words => Cell::Multi(strings(v)),
        K::Flag => Cell::Bool(v == &json!(true)),
        K::Text => match v.as_str() {
            Some(s) if !s.starts_with("Null") && !s.is_empty() => {
                Cell::text(if s == "CompanyConfidential" {
                    "CompanyConfidential"
                } else {
                    s
                })
            }
            _ => Cell::Empty,
        },
        K::People => {
            if is_null(v) {
                Cell::Empty
            } else {
                Cell::Multi(
                    v.as_array()
                        .into_iter()
                        .flatten()
                        .map(person_text)
                        .collect(),
                )
            }
        }
        K::Size => v.as_u64().map_or(Cell::Empty, |n| Cell::text(size_text(n))),
        K::Folder => v["RawIdentity"].as_str().map_or(Cell::Empty, Cell::text),
        K::Date => v.as_str().map_or(Cell::Empty, |s| {
            chrono::DateTime::parse_from_rfc3339(s).map_or_else(
                |_| Cell::text(s),
                |d| Cell::text(d.format("%-m/%-d/%Y %-I:%M:%S %p").to_string()),
            )
        }),
        K::Flagged => v
            .as_str()
            .and_then(|a| FLAGGED.iter().find(|f| f.0 == a))
            .map_or(Cell::Empty, |f| Cell::text(f.1)),
        // The objects the condition names (`MessageClassification`, `AggregationSubscriptionIdentity`) by their identity.
        K::Other => {
            if is_null(v) {
                Cell::Empty
            } else {
                Cell::Multi(
                    v.as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|i| i["DisplayName"].as_str().or_else(|| i.as_str()))
                        .map(str::to_owned)
                        .collect(),
                )
            }
        }
    }
}

/// The `InboxRule` object of a presented rule, in the order of `Get-InboxRule | Format-List *` on the lab Exchange SE.
fn rule_obj(ctx: &Ctx<'_>, owner: &str, v: &Value) -> Obj {
    let number = rule_number(v);
    let mut o = Obj::new()
        .with(
            "Description",
            Cell::text(description_text(&v["Description"])),
        )
        .with("Enabled", Cell::Bool(v["Enabled"] == json!(true)))
        .with(
            "Identity",
            Cell::text(format!("{}\\{number}", ctx.env.identity(owner))),
        )
        .with("InError", Cell::Bool(v["InError"] == json!(true)))
        .with(
            "ErrorType",
            Cell::text(match v["ErrorType"].as_i64().unwrap_or(0) {
                0 => "None",
                1 => "PropertiesInError",
                2 => "InternalError",
                _ => "PropertiesInError, InternalError",
            }),
        )
        .with("Name", Cell::text(v["Name"].as_str().unwrap_or_default()))
        .with("Priority", Cell::Int(v["Priority"].as_i64().unwrap_or(1)))
        .with("RuleIdentity", Cell::text(number.to_string()))
        .with(
            "SupportedByTask",
            Cell::Bool(v["SupportedByTask"] != json!(false)),
        )
        .with("Legacy", Cell::Empty);
    for &(name, k) in MEMBERS {
        o = o.with(name, member_cell(&v[name], k));
    }
    o.with("SendTextMessageNotificationTo", Cell::Multi(Vec::new()))
        .with(
            "StopProcessingRules",
            Cell::Bool(v["StopProcessingRules"] == json!(true)),
        )
        .with("MailboxOwnerId", Cell::text(ctx.env.identity(owner)))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"))
}

const RULE_VIEW: &[&str] = &["Name", "Enabled", "Priority", "RuleIdentity"];

/// The local part of a mailbox, the name the identity of the mailbox ends in.
fn owner_name(snap: &Snapshot, account: i64) -> String {
    snap.account(account)
        .map(|a| a.name().to_owned())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------- Get-InboxRule

pub(crate) async fn get_inbox_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let (account, rule) = target(ctx, &snap, &b, "Get-InboxRule")?;
    // With -SweepRules the sweep rules list is converted and, when the mailbox
    // has none, the enumeration ends (`yield break`) before any Inbox rule is returned. Nothing here keeps sweep rules.
    let rules = if b.switch("SweepRules") {
        Vec::new()
    } else {
        backend(ctx)?
            .list(account, b.switch("IncludeHidden"))
            .await
            .map_err(store_err)?
    };
    let owner = owner_name(&snap, account);
    let found = select(ctx, &owner, &rules, rule.as_ref());
    if let Some(r) = &rule
        && found.is_empty()
    {
        return Err(not_found(ctx, &owner, r));
    }
    let mut objs = Vec::new();
    for v in found {
        if v["InError"] == json!(true) {
            ctx.warn(format!("The Inbox rule \"{}\" contains errors. To resolve the error, please edit the rule or re-create it.", v["Name"].as_str().unwrap_or_default()));
        }
        objs.push(rule_obj(ctx, &owner, v));
    }
    Ok(Out::table(objs, RULE_VIEW))
}

/// The rules an identity names (all when there is none): a rule number, or every rule with the name.
fn select<'a>(
    _ctx: &Ctx<'_>,
    _owner: &str,
    rules: &'a [Value],
    r: Option<&RuleRef>,
) -> Vec<&'a Value> {
    match r {
        None => rules.iter().collect(),
        Some(RuleRef {
            number: Some(n), ..
        }) => rules.iter().filter(|v| rule_number(v) == *n).collect(),
        Some(RuleRef {
            name: Some(name), ..
        }) => rules
            .iter()
            .filter(|v| {
                v["Name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(name))
            })
            .collect(),
        Some(_) => Vec::new(),
    }
}

fn not_found(ctx: &Ctx<'_>, owner: &str, r: &RuleRef) -> Error {
    // The rule name, else `<mailbox>\<rule id>`
    let shown = match (&r.name, r.number) {
        (Some(n), _) => n.clone(),
        (None, Some(n)) => format!("{}\\{n}", ctx.env.identity(owner)),
        _ => r.raw.clone(),
    };
    Error::new(format!(
        "The operation couldn't be performed because '{shown}' couldn't be found."
    ))
}

/// The one rule an identity names, for the cmdlets that change a rule.
async fn one_rule(ctx: &Ctx<'_>, account: i64, owner: &str, r: &RuleRef) -> Result<Value, Error> {
    let rules = backend(ctx)?
        .list(account, false)
        .await
        .map_err(store_err)?;
    let found = select(ctx, owner, &rules, Some(r));
    match found.as_slice() {
        [] => Err(not_found(ctx, owner, r)),
        [one] => Ok((*one).clone()),
        _ => Err(Error::new(format!(
            "The operation couldn't be performed because '{}' matches multiple entries.",
            r.raw
        ))),
    }
}

// ---------------------------------------------------------------------------------------------- blob

/// The `ShouldContinue(WarningInboxRuleOutlookBlobExists)` of the cmdlets. Without `-Force` or the always-delete
/// choice a mailbox that holds the blob asks first; a shell without a console cannot ask (PowerShell's text of that case).
async fn blob_policy(ctx: &Ctx<'_>, account: i64, b: &Bound) -> Result<bool, Error> {
    let be = backend(ctx)?;
    if b.switch("AlwaysDeleteOutlookRulesBlob") {
        be.always_delete_blob(account).await.map_err(store_err)?;
        return Ok(true);
    }
    let st = be.blob(account).await.map_err(store_err)?;
    if !st.exists || st.always_delete || b.switch("Force") {
        return Ok(st.exists);
    }
    Err(Error::new(
        "A command that prompts the user failed because the host program or the command type does not support user interaction. The host was attempting to request confirmation with the following message: \
         Using Outlook Web App or Windows PowerShell to modify your rules will delete any rules that were previously turned off using Outlook. If you want to preserve the rules you turned off using Outlook, click Cancel and use Outlook to edit your rules. If you want to proceed, click OK. \
         Use the Force or AlwaysDeleteOutlookRulesBlob parameter to proceed.",
    ))
}

// ---------------------------------------------------------------------------------------------- parameters to members

/// `RequestedAction` as the members of the rule name it, with the text `FlaggedForActionCondition` stores
/// (`ClientStrings.RequestedAction*`, en-US).
const FLAGGED: [(&str, &str); 11] = [
    ("Any", "Any"),
    ("Call", "Call"),
    ("DoNotForward", "Do Not Forward"),
    ("FollowUp", "Follow Up"),
    ("ForYourInformation", "For Your Information"),
    ("Forward", "Forward"),
    ("NoResponseNecessary", "No Response Necessary"),
    ("Read", "Read"),
    ("Reply", "Reply"),
    ("ReplyToAll", "Reply All"),
    ("Review", "Review"),
];

/// The en-US date formats a `DateTime` parameter takes without an offset; a date alone is midnight.
pub(super) fn naive_date_time(t: &str) -> Option<chrono::NaiveDateTime> {
    [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%m/%d/%Y %I:%M:%S %p",
        "%m/%d/%Y %I:%M %p",
        "%m/%d/%Y %H:%M:%S",
        "%m/%d/%Y %H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%m/%d/%Y",
        "%Y-%m-%d",
    ]
    .iter()
    .find_map(|f| {
        chrono::NaiveDateTime::parse_from_str(t, f)
            .ok()
            .or_else(|| {
                chrono::NaiveDate::parse_from_str(t, f)
                    .ok()
                    .and_then(|d| d.and_hms_opt(0, 0, 0))
            })
    })
}

/// `ExDateTime` of a `-ReceivedAfterDate` value: a date and time with an offset or `Z`, or the formats of the en-US culture
/// (no offset: UTC, the time zone of this server's mailboxes).
fn parse_date(param: &str, text: &str) -> Result<String, Error> {
    let t = text.trim();
    let parsed = chrono::DateTime::parse_from_rfc3339(t)
        .map(|d| d.with_timezone(&chrono::Utc))
        .ok()
        .or_else(|| naive_date_time(t).map(|d| d.and_utc()));
    match parsed {
        Some(d) => Ok(d.format("%Y-%m-%dT%H:%M:%SZ").to_string()),
        None => Err(Error::new(format!(
            "Cannot process argument transformation on parameter '{param}'. Cannot convert value \"{text}\" to type \"Microsoft.Exchange.ExchangeSystem.ExDateTime\". Error: \"{}\"",
            super::args::date_reason(text)
        ))),
    }
}

const ASCII_ONLY: [&str; 4] = [
    "FromAddressContainsWords",
    "RecipientAddressContainsWords",
    "ExceptIfFromAddressContainsWords",
    "ExceptIfRecipientAddressContainsWords",
];
const WORD_PARAMS: [&str; 13] = [
    "BodyContainsWords",
    "ExceptIfBodyContainsWords",
    "FromAddressContainsWords",
    "ExceptIfFromAddressContainsWords",
    "RecipientAddressContainsWords",
    "ExceptIfRecipientAddressContainsWords",
    "HeaderContainsWords",
    "ExceptIfHeaderContainsWords",
    "SubjectContainsWords",
    "ExceptIfSubjectContainsWords",
    "SubjectOrBodyContainsWords",
    "ExceptIfSubjectOrBodyContainsWords",
    "ApplyCategory",
];
const PEOPLE_PARAMS: [&str; 7] = [
    "From",
    "ExceptIfFrom",
    "SentTo",
    "ExceptIfSentTo",
    "ForwardTo",
    "ForwardAsAttachmentTo",
    "RedirectTo",
];
const FLAG_PARAMS: [&str; 14] = [
    "HasAttachment",
    "ExceptIfHasAttachment",
    "MyNameInCcBox",
    "ExceptIfMyNameInCcBox",
    "MyNameInToBox",
    "ExceptIfMyNameInToBox",
    "MyNameInToOrCcBox",
    "ExceptIfMyNameInToOrCcBox",
    "MyNameNotInToBox",
    "ExceptIfMyNameNotInToBox",
    "SentOnlyToMe",
    "ExceptIfSentOnlyToMe",
    "DeleteMessage",
    "MarkAsRead",
];
const ENUM_PARAMS: [&str; 7] = [
    "WithImportance",
    "ExceptIfWithImportance",
    "MarkImportance",
    "WithSensitivity",
    "ExceptIfWithSensitivity",
    "MessageTypeMatches",
    "ExceptIfMessageTypeMatches",
];
const SIZE_PARAMS: [&str; 4] = [
    "WithinSizeRangeMaximum",
    "ExceptIfWithinSizeRangeMaximum",
    "WithinSizeRangeMinimum",
    "ExceptIfWithinSizeRangeMinimum",
];
const FOLDER_PARAMS: [&str; 2] = ["MoveToFolder", "CopyToFolder"];
/// Conditions and actions the mailbox rule table here has no form for.
// The rule providers behind them (message classifications, system categories) are not part of this server; a pinned
// message has no place in the rule table (`PinMessageAction`).
const UNSUPPORTED_PARAMS: [&str; 4] = [
    "ApplySystemCategory",
    "DeleteSystemCategory",
    "PinMessage",
    "FromMessageId",
];

fn is_ascii(s: &str) -> bool {
    s.chars().all(|c| c <= '\u{7f}')
}

/// `ByteQuantifiedSize.Parse`: a number with an optional unit (`B`, `KB`, `MB`, `GB`, `TB`) and optional `(n bytes)` text.
pub(crate) fn parse_size(param: &str, text: &str) -> Result<u64, Error> {
    let t = text.trim();
    let head = t.split('(').next().unwrap_or(t).trim();
    let digits: String = head
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ',')
        .collect();
    let unit = head[digits.len()..].trim().to_ascii_uppercase();
    let factor: f64 = match unit.as_str() {
        "" | "B" => 1.0,
        "KB" => 1024.0,
        "MB" => 1024.0 * 1024.0,
        "GB" => 1024.0 * 1024.0 * 1024.0,
        "TB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return Err(size_error(param, text)),
    };
    let n: f64 = digits
        .replace(',', "")
        .parse()
        .map_err(|_| size_error(param, text))?;
    if !(0.0..=9.0e18).contains(&(n * factor)) {
        return Err(size_error(param, text));
    }
    Ok((n * factor) as u64)
}

fn size_error(param: &str, text: &str) -> Error {
    Error::new(format!(
        "Cannot process argument transformation on parameter '{param}'. Cannot convert value \"{text}\" to type \"Microsoft.Exchange.Data.ByteQuantifiedSize\". Error: \"The string '{text}' isn't correctly formatted. It can contain a number with an optional unit specifier or the long ByteQuantifiedSize format. Examples include \"12345\", \"104 MB\", and \"1 KB\". Using the short format limits the string to 15 digits. However, the long format supports strings up to the maximum ByteQuantifiedSize value.\""
    ))
}

/// Resolves the recipients of `-From`, `-SentTo`, `-ForwardTo` ...: a recipient of the directory, or an SMTP address.
fn resolve_people(ctx: &Ctx<'_>, snap: &Snapshot, items: &[String]) -> Result<Value, Error> {
    let mut out = Vec::new();
    for item in items {
        let hits = lookup::find_all(ctx, snap, item, Scope::Recipient);
        let facts = match hits.as_slice() {
            [one] => snap.facts(*one),
            _ => None,
        };
        let (name, addr) = match facts.and_then(|f| {
            f.primary
                .clone()
                .or(f.external.clone())
                .map(|a| (f.display_name.clone(), a))
        }) {
            Some(x) => x,
            None => match super::common::check_smtp(item.trim()) {
                Ok(a) => (a.clone(), a),
                Err(_) => {
                    return Err(Error::new(format!(
                        "The specified user \"{item}\" wasn't found or is invalid. Please make sure you have typed the name correctly."
                    )));
                }
            },
        };
        out.push(json!({"Address": addr, "AddressOrigin": 3, "DisplayName": name, "RoutingType": "SMTP", "SmtpAddress": addr}));
    }
    Ok(Value::Array(out))
}

/// The members the parameters of a call set. `current` is the rule being changed (`None`: a new rule).
fn members_of(
    ctx: &Ctx<'_>,
    snap: &Snapshot,
    b: &Bound,
    mailbox: &str,
    current: Option<&Value>,
) -> Result<Map<String, Value>, Error> {
    let mut m = Map::new();
    for p in UNSUPPORTED_PARAMS {
        if b.has(p) && !b.is_null(p) && !matches!(b.get(p), Some(super::args::Val::Bool(false))) {
            return Err(Error::new(
                "The Inbox rule can't be saved because it uses a condition or action that this server doesn't support.",
            ));
        }
    }
    for p in WORD_PARAMS {
        let Some(v) = b.get(p) else { continue };
        let words = match v {
            super::args::Val::Null => Vec::new(),
            super::args::Val::Multi(mu) => {
                apply_multi(current.map(|c| strings(&c[p])).unwrap_or_default(), mu)
            }
            _ => b.list(p),
        };
        if ASCII_ONLY.contains(&p)
            && let Some(bad) = words.iter().find(|w| !is_ascii(w))
        {
            return Err(Error::new(format!(
                "{} ({bad})",
                "An SMTP e-mail address can only contain ASCII characters."
            )));
        }
        m.insert(
            p.to_owned(),
            if words.is_empty() {
                Value::Null
            } else {
                json!(words)
            },
        );
    }
    for p in PEOPLE_PARAMS {
        let Some(v) = b.get(p) else { continue };
        let items = if matches!(v, super::args::Val::Null) {
            Vec::new()
        } else {
            b.list(p)
        };
        m.insert(
            p.to_owned(),
            if items.is_empty() {
                Value::Null
            } else {
                resolve_people(ctx, snap, &items)?
            },
        );
    }
    for p in FLAG_PARAMS.iter().copied().chain(["StopProcessingRules"]) {
        if let Some(v) = b.bool(p) {
            m.insert(p.to_owned(), json!(v));
        }
    }
    for p in ENUM_PARAMS {
        if let Some(v) = b.str(p) {
            m.insert(p.to_owned(), json!(v));
        } else if b.is_null(p) {
            let none = if p.contains("Importance") {
                "NullImportance"
            } else if p.contains("Sensitivity") {
                "NullSensitivity"
            } else {
                "NullInboxRuleMessageType"
            };
            m.insert(p.to_owned(), json!(none));
        }
    }
    for p in ["FlaggedForAction", "ExceptIfFlaggedForAction"] {
        // The member is `RequestedAction` (`NullableInboxRuleMessageFlag`, the same condition as `FlaggedForAction`).
        let member = p.replace("FlaggedForAction", "RequestedAction");
        if let Some(v) = b.str(p) {
            if v.chars().count() > 100 {
                return Err(Error::new(format!(
                    "The value you specified for the \"{p}\" parameter exceeds the maximum allowable length, 100. Provide a shorter value and try again."
                )));
            }
            // The name of a `RequestedAction` (any case) or its text.
            match FLAGGED
                .iter()
                .find(|(n, t)| n.eq_ignore_ascii_case(v) || t.eq_ignore_ascii_case(v))
            {
                Some((n, _)) => m.insert(member, json!(n)),
                None => {
                    return Err(Error::new(format!(
                        "The Inbox rule can't be saved because the value \"{v}\" of {p} is not an action this server knows."
                    )));
                }
            };
        } else if b.is_null(p) {
            m.insert(member, json!("NullInboxRuleMessageFlag"));
        }
    }
    for p in [
        "ReceivedAfterDate",
        "ReceivedBeforeDate",
        "ExceptIfReceivedAfterDate",
        "ExceptIfReceivedBeforeDate",
    ] {
        if let Some(v) = b.str(p) {
            m.insert(p.to_owned(), json!(parse_date(p, v)?));
        } else if b.is_null(p) {
            m.insert(p.to_owned(), Value::Null);
        }
    }
    // A classification is found in the organization's configuration;
    // this server has none (`Get-MessageClassification` is empty).
    for p in ["HasClassification", "ExceptIfHasClassification"] {
        if b.has(p)
            && !b.is_null(p)
            && let Some(first) = b.list(p).first()
        {
            return Err(Error::new(format!(
                "The operation couldn't be performed because object '{first}' couldn't be found on '{}'.",
                ctx.env.hostname
            )));
        }
    }
    for p in SIZE_PARAMS {
        if let Some(v) = b.str(p) {
            m.insert(p.to_owned(), json!(parse_size(p, v)?));
        } else if b.is_null(p) {
            m.insert(p.to_owned(), Value::Null);
        }
    }
    for p in FOLDER_PARAMS {
        if let Some(v) = b.str(p) {
            if let Some((owner, _)) = v.split_once(":\\")
                && !owner.is_empty()
                && !same_mailbox(ctx, snap, owner, mailbox)
            {
                return Err(Error::new(format!(
                    "Folder {v} doesn't belong to {}. You cannot move it.",
                    ctx.env.identity(mailbox)
                )));
            }
            m.insert(p.to_owned(), json!({"DisplayName": v, "RawIdentity": v}));
        } else if b.is_null(p) {
            m.insert(p.to_owned(), Value::Null);
        }
    }
    Ok(m)
}

fn same_mailbox(ctx: &Ctx<'_>, snap: &Snapshot, who: &str, mailbox: &str) -> bool {
    let hits = lookup::find_all(ctx, snap, who, Scope::Mailbox);
    match hits.as_slice() {
        [Target::Account(id)] => snap
            .account(*id)
            .is_some_and(|a| a.name().eq_ignore_ascii_case(mailbox)),
        _ => false,
    }
}

/// The checks the rule object makes before it is written (`InboxRule.ValidateInterdependentParameters`, `ValidateWrite`).
fn check_ranges(merged: &Map<String, Value>) -> Result<(), Error> {
    for (lo, hi, text) in [
        (
            "WithinSizeRangeMinimum",
            "WithinSizeRangeMaximum",
            "In the size range condition, the minimum size must be smaller than the maximum size.",
        ),
        (
            "ExceptIfWithinSizeRangeMinimum",
            "ExceptIfWithinSizeRangeMaximum",
            "In the size range exception, the minimum size must be smaller than the maximum size.",
        ),
    ] {
        if let (Some(a), Some(z)) = (
            merged.get(lo).and_then(Value::as_u64),
            merged.get(hi).and_then(Value::as_u64),
        ) && a > z
        {
            return Err(Error::new(text));
        }
    }
    for (lo, hi) in [
        ("ReceivedAfterDate", "ReceivedBeforeDate"),
        ("ExceptIfReceivedAfterDate", "ExceptIfReceivedBeforeDate"),
    ] {
        if let (Some(a), Some(z)) = (
            merged.get(lo).and_then(Value::as_str),
            merged.get(hi).and_then(Value::as_str),
        ) && a > z
        {
            return Err(Error::new(
                "Specified argument was out of the range of valid values.\nParameter name: rangeLow cannot be > rangeHigh",
            ));
        }
    }
    Ok(())
}

fn priority_of(b: &Bound) -> Result<Option<i64>, Error> {
    match b.int("Priority") {
        Some(p) if !(0..=2_147_483_637).contains(&p) => Err(Error::new(format!(
            "The property, ({p}), is out of range. The valid range is from 0 to 2147483637."
        ))),
        other => Ok(other),
    }
}

// ---------------------------------------------------------------------------------------------- New-InboxRule

pub(crate) async fn new_inbox_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let (account, _) = target(ctx, &snap, &b, "New-InboxRule")?;
    let owner = owner_name(&snap, account);
    if b.has("FromMessageId") {
        return Err(Error::new(
            "The Inbox rule can't be saved because it uses a condition or action that this server doesn't support.",
        ));
    }
    let name = b.str("Name").unwrap_or_default().to_owned();
    let mut m = members_of(ctx, &snap, &b, &owner, None)?;
    check_ranges(&m)?;
    if let Some(p) = priority_of(&b)? {
        m.insert("Priority".into(), json!(p));
    }
    m.insert("Name".into(), json!(name));
    let remove_blob = blob_policy(ctx, account, &b).await?;
    let made = backend(ctx)?
        .create(account, m, remove_blob)
        .await
        .map_err(store_err)?;
    Ok(Out::table(vec![rule_obj(ctx, &owner, &made)], RULE_VIEW))
}

// ---------------------------------------------------------------------------------------------- Set-InboxRule

pub(crate) async fn set_inbox_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let (account, rule) = target(ctx, &snap, &b, "Set-InboxRule")?;
    let rule = rule.ok_or_else(|| {
        Error::new("Cannot bind argument to parameter 'Identity' because it is null.")
    })?;
    let owner = owner_name(&snap, account);
    let current = one_rule(ctx, account, &owner, &rule).await?;
    let mut m = members_of(ctx, &snap, &b, &owner, Some(&current))?;
    // The ranges are checked on the rule as it will be.
    let mut merged = Map::new();
    for k in SIZE_PARAMS.iter().chain(
        [
            "ReceivedAfterDate",
            "ReceivedBeforeDate",
            "ExceptIfReceivedAfterDate",
            "ExceptIfReceivedBeforeDate",
        ]
        .iter(),
    ) {
        if let Some(v) = current.get(*k) {
            merged.insert((*k).to_owned(), v.clone());
        }
    }
    merged.extend(m.clone());
    check_ranges(&merged)?;
    if let Some(p) = priority_of(&b)? {
        m.insert("Priority".into(), json!(p));
    }
    if let Some(n) = b.str("Name") {
        m.insert("Name".into(), json!(n));
    }
    let remove_blob = blob_policy(ctx, account, &b).await?;
    backend(ctx)?
        .change(account, rule_number(&current), m, remove_blob)
        .await
        .map_err(store_err)?;
    Ok(Out::none())
}

// ---------------------------------------------------------------------------------------------- Remove / Enable / Disable

pub(crate) async fn remove_inbox_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let (account, rule) = target(ctx, &snap, &b, "Remove-InboxRule")?;
    let rule = rule.ok_or_else(|| {
        Error::new("Cannot bind argument to parameter 'Identity' because it is null.")
    })?;
    let owner = owner_name(&snap, account);
    let current = one_rule(ctx, account, &owner, &rule).await?;
    let remove_blob = blob_policy(ctx, account, &b).await?;
    backend(ctx)?
        .remove(account, rule_number(&current), remove_blob)
        .await
        .map_err(store_err)?;
    Ok(Out::none())
}

pub(crate) async fn enable_inbox_rule(ctx: &mut Ctx<'_>, b: Bound, on: bool) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let (account, rule) = target(ctx, &snap, &b, if on { "Enable-InboxRule" } else { "Disable-InboxRule" })?;
    let rule = rule.ok_or_else(|| {
        Error::new("Cannot bind argument to parameter 'Identity' because it is null.")
    })?;
    let owner = owner_name(&snap, account);
    let current = one_rule(ctx, account, &owner, &rule).await?;
    let remove_blob = blob_policy(ctx, account, &b).await?;
    if !backend(ctx)?
        .set_enabled(account, rule_number(&current), on, remove_blob)
        .await
        .map_err(store_err)?
    {
        return Err(not_found(ctx, &owner, &rule));
    }
    Ok(Out::none())
}

#[cfg(test)]
mod lab_parser_texts {
    /// `Set-InboxRule -<P> zz -WhatIf` on the lab (`crates/ex-directory/tests/data/binding-lab-parsers.txt`): the converters' texts.
    #[test]
    fn dates_and_sizes_answer_like_the_lab() {
        for line in include_str!("../../tests/data/binding-lab-parsers.txt").lines() {
            let f: Vec<&str> = line.splitn(5, '|').collect();
            let [cmdlet, param, _, value, answer] = f[..] else { continue };
            if cmdlet != "Set-InboxRule" {
                continue;
            }
            let got = if param.ends_with("Date") { super::parse_date(param, value).err() } else { super::parse_size(param, value).err() };
            assert_eq!(got.map(|e| e.0).as_deref(), Some(answer), "{param}");
        }
    }
}
