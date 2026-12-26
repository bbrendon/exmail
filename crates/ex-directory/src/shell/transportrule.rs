//! `Get-TransportRule`, `New-TransportRule`, `Set-TransportRule`, `Remove-TransportRule`, `Enable-TransportRule`,
//! `Disable-TransportRule`: the mail flow rules of the organization.
//!
//! Not in this slice: the Active Directory predicates (manager, attributes, between members),
//! classifications, data classifications, moderation, notifications, incident reports, outbound connector routing.

use super::args::{Bound, EnumDef, Kind, Param, p};
use super::fmt::{Cell, Obj};
use super::lookup::{self, Many, Miss, Scope as RScope};
use super::{Ctx, Error, Out};
use crate::snapshot::{Facts, Snapshot};
use crate::transport::rules::{self, Act, DisclaimerLocation, ErrorAction, Fallback, Importance, Mode, Pred, Rule, Scope, SenderLocation};

pub static RULE_MODE: EnumDef = EnumDef { ty: "Microsoft.Exchange.MessagingPolicies.Rules.RuleMode", names: Mode::NAMES };
pub static RULE_STATE: EnumDef = EnumDef { ty: "Microsoft.Exchange.MessagingPolicies.Rules.RuleState", names: &["Enabled", "Disabled"] };
pub static RULE_ERROR_ACTION: EnumDef = EnumDef { ty: "Microsoft.Exchange.MessagingPolicies.Rules.RuleErrorAction", names: ErrorAction::NAMES };
pub static SENDER_LOCATION: EnumDef = EnumDef { ty: "Microsoft.Exchange.MessagingPolicies.Rules.SenderAddressLocation", names: SenderLocation::NAMES };
pub static FROM_SCOPE: EnumDef = EnumDef { ty: "Microsoft.Exchange.MessagingPolicies.Rules.Tasks.FromUserScope", names: Scope::FROM_NAMES };
pub static TO_SCOPE: EnumDef = EnumDef { ty: "Microsoft.Exchange.MessagingPolicies.Rules.Tasks.ToUserScope", names: Scope::TO_NAMES };
pub static IMPORTANCE: EnumDef = EnumDef { ty: "Microsoft.Exchange.Management.Tasks.Importance", names: Importance::NAMES };
pub static DISCLAIMER_LOCATION: EnumDef = EnumDef { ty: "Microsoft.Exchange.MessagingPolicies.Rules.Tasks.DisclaimerLocation", names: DisclaimerLocation::NAMES };
pub static DISCLAIMER_FALLBACK: EnumDef = EnumDef { ty: "Microsoft.Exchange.MessagingPolicies.Rules.Tasks.DisclaimerFallbackAction", names: Fallback::NAMES };
pub static RULE_SUB_TYPE: EnumDef = EnumDef { ty: "Microsoft.Exchange.MessagingPolicies.Rules.RuleSubType", names: &["None", "Dlp"] };

/// Default table of `Get-TransportRule`. TODO(live): the column set of the format file (`Rule` view) is not captured.
const TABLE: &[&str] = &["Name", "Priority", "RuleErrorAction", "State"];

/// `Utils.EdgeSpecificParameters`: the Edge Transport role's parameters.
const EDGE_ONLY: &[&str] = &["Disconnect", "LogEventText", "SmtpRejectMessageRejectStatusCode", "SmtpRejectMessageRejectText", "Quarantine"];

/// The condition parameters, in the order of `TransportRulePredicate.BridgeheadMappings`.
fn pred_params() -> Vec<(&'static str, Kind)> {
    let words = Kind::List;
    vec![
        ("SentTo", Kind::List),
        ("RecipientAddressContainsWords", words),
        ("RecipientAddressMatchesPatterns", Kind::List),
        ("SentToScope", Kind::Enum(&TO_SCOPE)),
        ("SentToMemberOf", Kind::List),
        ("SCLOver", Kind::Int),
        ("WithImportance", Kind::Enum(&IMPORTANCE)),
        ("From", Kind::List),
        ("MessageSizeOver", Kind::Str),
        ("AttachmentSizeOver", Kind::Str),
        ("HeaderContainsMessageHeader", Kind::Str),
        ("HeaderContainsWords", words),
        ("FromAddressContainsWords", words),
        ("RecipientDomainIs", words),
        ("SenderDomainIs", words),
        ("AnyOfRecipientAddressContainsWords", words),
        ("SubjectContainsWords", words),
        ("SubjectOrBodyContainsWords", words),
        ("HeaderMatchesMessageHeader", Kind::Str),
        ("HeaderMatchesPatterns", Kind::List),
        ("AnyOfRecipientAddressMatchesPatterns", Kind::List),
        ("SubjectMatchesPatterns", Kind::List),
        ("SubjectOrBodyMatchesPatterns", Kind::List),
        ("FromAddressMatchesPatterns", Kind::List),
        ("FromScope", Kind::Enum(&FROM_SCOPE)),
        ("FromMemberOf", Kind::List),
        ("AttachmentExtensionMatchesWords", words),
        ("AttachmentNameMatchesPatterns", Kind::List),
    ]
}

/// The parameters of `New-TransportRule` and `Set-TransportRule` (`set`: with `Identity`).
pub(crate) fn params(set: bool) -> Vec<Param> {
    let mut v: Vec<Param> = vec![];
    if set {
        v.push(p("Identity", Kind::Str).req());
        v.push(p("Name", Kind::Str));
    } else {
        v.push(p("Name", Kind::Str).req());
    }
    v.extend([
        p("Priority", Kind::Int),
        p("Comments", Kind::Str),
        p("Enabled", Kind::Bool),
        p("Mode", Kind::Enum(&RULE_MODE)),
        p("ActivationDate", Kind::Str),
        p("ExpiryDate", Kind::Str),
        p("RuleErrorAction", Kind::Enum(&RULE_ERROR_ACTION)),
        p("SenderAddressLocation", Kind::Enum(&SENDER_LOCATION)),
        p("RuleSubType", Kind::Enum(&RULE_SUB_TYPE)),
        p("UseLegacyRegex", Kind::Bool),
        // The actions.
        p("PrependSubject", Kind::Str),
        p("ApplyHtmlDisclaimerLocation", Kind::Enum(&DISCLAIMER_LOCATION)),
        p("ApplyHtmlDisclaimerText", Kind::Str),
        p("ApplyHtmlDisclaimerFallbackAction", Kind::Enum(&DISCLAIMER_FALLBACK)),
        p("SetSCL", Kind::Int),
        p("SetHeaderName", Kind::Str),
        p("SetHeaderValue", Kind::Str),
        p("RemoveHeader", Kind::Str),
        p("AddToRecipients", Kind::List),
        p("CopyTo", Kind::List),
        p("BlindCopyTo", Kind::List),
        p("ModerateMessageByUser", Kind::List),
        p("ModerateMessageByManager", Kind::Bool),
        p("RedirectMessageTo", Kind::List),
        p("RejectMessageEnhancedStatusCode", Kind::Str),
        p("RejectMessageReasonText", Kind::Str),
        p("DeleteMessage", Kind::Bool),
        p("StopRuleProcessing", Kind::Bool),
        // Parameters of features that are not available: answered as Exchange answers (see `unavailable`).
        p("DlpPolicy", Kind::Str),
        p("HasClassification", Kind::Str),
        p("ExceptIfHasClassification", Kind::Str),
        p("ApplyClassification", Kind::Str),
        p("ApplyOME", Kind::Bool),
        p("RemoveOME", Kind::Bool),
        p("ApplyRightsProtectionTemplate", Kind::Str),
        p("Disconnect", Kind::Bool),
        p("Quarantine", Kind::Bool),
        p("LogEventText", Kind::Str),
        p("SmtpRejectMessageRejectText", Kind::Str),
        p("SmtpRejectMessageRejectStatusCode", Kind::Str),
    ]);
    for (name, kind) in pred_params() {
        v.push(p(name, kind));
        let except: &'static str = Box::leak(format!("ExceptIf{name}").into_boxed_str());
        v.push(p(except, kind));
    }
    v
}

pub(crate) fn get_params() -> Vec<Param> {
    vec![p("Identity", Kind::Str), p("State", Kind::Enum(&RULE_STATE)), p("DlpPolicy", Kind::Str), p("ResultSize", Kind::Unlimited)]
}

// ------------------------------------------------------------------------------------------------ helpers

fn not_found(ctx: &Ctx<'_>, ident: &str) -> Error {
    lookup::miss_error(ctx, ident, Miss::Object)
}

/// `RuleIdParameter`: the name of the rule, or its GUID.
fn find(ctx: &Ctx<'_>, all: &[Rule], ident: &str) -> Result<usize, Error> {
    all.iter().position(|r| r.name.eq_ignore_ascii_case(ident) || r.guid.eq_ignore_ascii_case(ident)).ok_or_else(|| not_found(ctx, ident))
}

fn arg(msg: &str) -> Error {
    Error::new(msg)
}

fn bind_error(param: &str, value: &str, ty: &str, why: &str) -> Error {
    Error::new(format!("Cannot process argument transformation on parameter '{param}'. Cannot convert value \"{value}\" to type \"{ty}\". Error: \"{why}\""))
}

const INVALID_INPUT: &str = "The value for this parameter is invalid. Please provide a valid input for this parameter.";

fn set_error(param: &str, why: &str) -> Error {
    Error::new(format!("Cannot bind parameter '{param}' to the target. Exception setting \"{param}\": \"{why}\""))
}

/// `Strings.IncompleteParameterGroup`.
fn incomplete(a: &str, b: &str) -> Error {
    Error::new(format!("When the {a} parameter is specified, the following parameters must also be specified: {b}."))
}

/// A date as an administrator types it, in the local time zone.
fn parse_date(param: &str, text: &str) -> Result<i64, Error> {
    use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone};
    let t = text.trim();
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(t) {
        return Ok(d.timestamp());
    }
    let naive = ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M:%S", "%m/%d/%Y %I:%M:%S %p", "%m/%d/%Y %I:%M %p", "%m/%d/%Y %H:%M:%S", "%m/%d/%Y %H:%M"]
        .iter()
        .find_map(|f| NaiveDateTime::parse_from_str(t, f).ok())
        .or_else(|| ["%Y-%m-%d", "%m/%d/%Y"].iter().find_map(|f| NaiveDate::parse_from_str(t, f).ok()).and_then(|d| d.and_hms_opt(0, 0, 0)));
    naive
        .and_then(|n| Local.from_local_datetime(&n).earliest())
        .map(|d| d.timestamp())
        .ok_or_else(|| bind_error(param, text, "System.DateTime", "String was not recognized as a valid DateTime."))
}

fn date_cell(secs: Option<i64>) -> Cell {
    const F: &str = "%-m/%-d/%Y %-I:%M:%S %p";
    secs.and_then(|s| chrono::DateTime::from_timestamp(s, 0)).map_or(Cell::Empty, |t| Cell::text(t.with_timezone(&chrono::Local).format(F).to_string()))
}

fn valid_smtp(a: &str) -> bool {
    let a = a.trim();
    match a.split_once('@') {
        Some((l, d)) => !l.is_empty() && !d.is_empty() && !a.contains(char::is_whitespace) && d.contains('.') && a.len() <= 320,
        None => false,
    }
}

/// `SmtpDomain.TryParse` for the `SenderDomainIs` / `RecipientDomainIs` words.
fn valid_domain(d: &str) -> bool {
    !d.is_empty() && d.len() <= 255 && d.split('.').all(|l| !l.is_empty() && l.len() <= 63 && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
}

/// `HeaderName.ValidatingExpression` `^[\x21-\x39\x3b-\x7e]+$`, 64 characters.
fn valid_header_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= rules::MAX_HEADER_NAME && n.bytes().all(|b| (0x21..=0x39).contains(&b) || (0x3b..=0x7e).contains(&b))
}

/// The given list of a parameter: `None` when it was not given or was `$null`.
fn given_list(b: &Bound, name: &str) -> Option<Vec<String>> {
    if !b.has(name) || b.is_null(name) {
        return None;
    }
    let v: Vec<String> = b.list(name).into_iter().filter(|s| !s.is_empty()).collect();
    (!v.is_empty()).then_some(v)
}

/// A parameter was given (a value or `$null`).
fn modified(b: &Bound, name: &str) -> bool {
    b.has(name)
}

fn too_many(param: &str) -> Error {
    Error::new(format!("The value of the '{param}' parameter has too many entries. A rule can have at most {} values per parameter.", rules::MAX_VALUES))
}

/// `Word[]`: the converter's checks (length, not empty).
fn words_arg(param: &str, v: Vec<String>) -> Result<Vec<String>, Error> {
    if v.len() > rules::MAX_VALUES {
        return Err(too_many(param));
    }
    for w in &v {
        if w.chars().count() > rules::MAX_WORD {
            return Err(bind_error(param, w, "Microsoft.Exchange.Data.Word", INVALID_INPUT));
        }
    }
    Ok(v)
}

/// `Pattern[]`: the converter's checks (length, a parseable expression).
fn patterns_arg(param: &str, v: Vec<String>) -> Result<Vec<String>, Error> {
    if v.len() > rules::MAX_VALUES {
        return Err(too_many(param));
    }
    for pat in &v {
        rules::compile_pattern(pat).map_err(|why| bind_error(param, pat, "Microsoft.Exchange.MessagingPolicies.Rules.Tasks.Pattern", &why))?;
    }
    Ok(v)
}

/// Resolves the recipients of a condition or action: the primary SMTP address of the object the identity names, or the
/// identity itself when it is a valid SMTP address of no known recipient.
fn resolve(ctx: &Ctx<'_>, snap: &Snapshot, param: &str, idents: &[String], groups: bool) -> Result<Vec<String>, Error> {
    let mut out: Vec<String> = vec![];
    for ident in idents {
        let found = lookup::find_all(ctx, snap, ident, RScope::Recipient);
        let facts: Option<Facts> = match found.as_slice() {
            [] => None,
            [one] => snap.facts(*one),
            _ => return Err(Error::new(format!("There are multiple recipients matching the identity \"{ident}\". Please specify a unique value."))),
        };
        let addr = match facts {
            Some(f) => {
                let is_group = matches!(f.details, "MailUniversalDistributionGroup" | "MailUniversalSecurityGroup" | "RoomList" | "DynamicDistributionGroup");
                if is_group && (param == "SentTo" || param == "ExceptIfSentTo") {
                    return Err(Error::new(format!("SentTo predicate does not allow distribution groups. '{ident}'.")));
                }
                if groups && !is_group {
                    return Err(lookup::miss_error(ctx, ident, Miss::Recipient));
                }
                f.primary.clone().or_else(|| f.addresses.first().cloned()).unwrap_or_else(|| ident.clone())
            }
            None if valid_smtp(ident) => ident.trim().to_ascii_lowercase(),
            None => return Err(lookup::miss_error(ctx, ident, Miss::Recipient)),
        };
        if !out.iter().any(|a| a.eq_ignore_ascii_case(&addr)) {
            out.push(addr);
        }
    }
    let _ = Many::Recipients;
    Ok(out)
}

fn size_arg(param: &str, b: &Bound) -> Result<Option<u64>, Error> {
    b.str(param).map(|t| super::inboxrule::parse_size(param, t)).transpose()
}

fn scl_arg(param: &str, b: &Bound) -> Result<Option<i32>, Error> {
    match b.int(param) {
        None => Ok(None),
        Some(n) if (-1..=9).contains(&n) => Ok(Some(n as i32)),
        Some(n) => Err(bind_error(param, &n.to_string(), "Microsoft.Exchange.Data.SclValue", INVALID_INPUT)),
    }
}

// ------------------------------------------------------------------------------------------------ validation

/// `NewTransportRule.InternalValidate` / `SetTransportRule.InternalValidate`, up to the building of the conditions:
/// the checks in Exchange's order.
fn validate(ctx: &mut Ctx<'_>, b: &Bound, set: bool) -> Result<(), Error> {
    // `Name == null` (New only: `Name` is mandatory, an empty one reaches here).
    if !set && b.str("Name").is_none_or(str::is_empty) {
        return Err(arg("The Rule Name field cannot be blank."));
    }
    // `ValidateParametersForRole`: the Edge-only parameters (the Hub role is what this server is).
    for name in EDGE_ONLY {
        if modified(b, name) {
            return Err(arg("A specified parameter isn't valid on a server with the Hub Transport role installed."));
        }
    }
    // `ValidateRuleComments`.
    if let Some(c) = b.str("Comments") {
        let len = c.chars().count();
        if len > rules::MAX_COMMENTS {
            return Err(arg(&format!("Length of comments exceeds the limit. Maximum length is {}; Actual length is {len}.", rules::MAX_COMMENTS)));
        }
        if let Some(bad) = c.chars().find(|ch| ch.is_control() && !matches!(ch, '\t' | '\n' | '\r')) {
            return Err(arg(&format!("Invalid character value {bad}.")));
        }
    }
    // `ValidateRestrictedHeaders` (the tenant-only prefixes do not apply on-premises), then the reserved report headers.
    if let Some(n) = b.str("SetHeaderName") {
        let n = n.to_ascii_lowercase();
        if ["x-ms-exchange-transport-rules-incidentreport", "x-ms-exchange-transport-rules-notification", "x-ms-exchange-dlp-rules-incidentreport", "x-ms-exchange-dlp-rules-notification"].contains(&n.as_str()) {
            let shown = b.str("SetHeaderName").unwrap_or_default();
            return Err(arg(&format!("Creating or modifying header '{shown}' is not allowed because it is restricted to internal use by Exchange Server.")));
        }
    }
    // `ValidateParameterGroups`.
    for (a, c) in [("HeaderContainsMessageHeader", "HeaderContainsWords"), ("HeaderMatchesMessageHeader", "HeaderMatchesPatterns")] {
        for prefix in ["", "ExceptIf"] {
            let (pa, pc) = (format!("{prefix}{a}"), format!("{prefix}{c}"));
            if modified(b, &pa) && !modified(b, &pc) {
                return Err(incomplete(&pa, &pc));
            }
            if modified(b, &pc) && !modified(b, &pa) {
                return Err(incomplete(&pc, &pa));
            }
        }
    }
    for dep in ["ApplyHtmlDisclaimerLocation", "ApplyHtmlDisclaimerFallbackAction"] {
        if modified(b, dep) && !modified(b, "ApplyHtmlDisclaimerText") && !set {
            return Err(incomplete(dep, &format!("{dep}, ApplyHtmlDisclaimerText")));
        }
    }
    if modified(b, "SetHeaderName") && !modified(b, "SetHeaderValue") {
        return Err(incomplete("SetHeaderName", "SetHeaderValue"));
    }
    if modified(b, "SetHeaderValue") && !modified(b, "SetHeaderName") {
        return Err(incomplete("SetHeaderValue", "SetHeaderName"));
    }
    // `ValidateMessageClassification`: no message classification exists in the organization.
    for name in ["HasClassification", "ExceptIfHasClassification", "ApplyClassification"] {
        if let Some(c) = b.str(name).filter(|c| !c.is_empty()) {
            return Err(arg(&format!("Unable to find message classification with the following ID: '{c}'.")));
        }
    }
    // `ValidateContainsWordsPredicate`.
    for (name, _) in pred_params() {
        if !(name.ends_with("Words") || name.ends_with("DomainIs")) {
            continue;
        }
        for prefix in ["", "ExceptIf"] {
            let full = format!("{prefix}{name}");
            if let Some(v) = given_list(b, &full)
                && v.iter().any(|w| w.trim().len() != w.len())
            {
                return Err(arg("A word specified for a transport rule must contain at least one non-blank character and may not begin or end with a blank character. A word that consists of only blank spaces isn't allowed."));
            }
        }
    }
    // `ValidateMatchesPatternsPredicate`.
    for (name, _) in pred_params() {
        if !name.ends_with("Patterns") {
            continue;
        }
        for prefix in ["", "ExceptIf"] {
            let full = format!("{prefix}{name}");
            if let Some(v) = given_list(b, &full)
                && v.iter().any(|x| rules::pattern_prohibited(x))
            {
                return Err(arg("The patterns you specified contains prohibited leading or trailing regex characters."));
            }
        }
    }
    // `ValidateDlpPolicy`: no DLP policy is installed.
    if let Some(d) = b.str("DlpPolicy").filter(|d| !d.is_empty()) {
        return Err(arg(&format!("Unable to find DLP policy with the following name: '{d}'.")));
    }
    if b.str("RuleSubType").is_some_and(|s| s.eq_ignore_ascii_case("Dlp")) {
        return Err(arg("A rule of the sub type Dlp needs a DLP policy."));
    }
    // The rights-protection and message encryption actions.
    if modified(b, "ApplyOME") && b.bool("ApplyOME") == Some(true) || modified(b, "RemoveOME") && b.bool("RemoveOME") == Some(true) {
        return Err(arg("You can't create a rule containing the ApplyOME or RemoveOME action because IRM licensing is disabled."));
    }
    if let Some(t) = b.str("ApplyRightsProtectionTemplate").filter(|t| !t.is_empty()) {
        return Err(arg(&format!("RMS template \"{t}\" not found.  Specify an existing RMS template.")));
    }
    // `ValidateSentToScope` and `ValidateDomainIsPredicates`.
    for name in ["SenderDomainIs", "RecipientDomainIs", "ExceptIfSenderDomainIs", "ExceptIfRecipientDomainIs"] {
        if let Some(v) = given_list(b, name) {
            let bad: Vec<&str> = v.iter().filter(|d| !valid_domain(d)).map(String::as_str).collect();
            if !bad.is_empty() {
                return Err(arg(&format!("Domain name(s) '{}' contain(s) invalid characters. Domain names may contain only ASCII letters 'a' through 'z', 'A' through 'Z', the digits '0' through '9', the hyphen '-' and the underscore '_'.  Domain predicates handle subdomain match, no wildcard is required.", bad.join(","))));
            }
        }
    }
    // `ValidateAttachmentExtensionMatchesWordParameter`.
    for name in ["AttachmentExtensionMatchesWords", "ExceptIfAttachmentExtensionMatchesWords"] {
        if let Some(v) = given_list(b, name) {
            let dotted: Vec<&str> = v.iter().filter(|w| w.starts_with('.')).map(String::as_str).collect();
            if !dotted.is_empty() {
                return Err(arg(&format!("{name} predicate contains extension that start with '.': {}. These parameters will not match any file extensions. Please don't prepend parameters with '.'.", dotted.join(","))));
            }
        }
    }
    let _ = ctx;
    Ok(())
}

/// Builds the predicates of one kind (`prefix` "" for the conditions, "ExceptIf" for the exceptions) from the given
/// parameters: the new predicates, and the parameters given as `$null` (to remove).
fn build_preds(ctx: &Ctx<'_>, snap: &Snapshot, b: &Bound, prefix: &str) -> Result<(Vec<Pred>, Vec<&'static str>), Error> {
    let mut out: Vec<Pred> = vec![];
    let mut cleared: Vec<&'static str> = vec![];
    for (name, _) in pred_params() {
        let full = format!("{prefix}{name}");
        if !modified(b, &full) {
            continue;
        }
        // The header predicates are given as a pair; the pair is built once, at the `...Words` / `...Patterns` parameter.
        if name == "HeaderContainsMessageHeader" || name == "HeaderMatchesMessageHeader" {
            continue;
        }
        if b.is_null(&full) {
            cleared.push(name);
            continue;
        }
        let list = || given_list(b, &full).unwrap_or_default();
        let pred = match name {
            "From" => Pred::From(resolve(ctx, snap, &full, &list(), false)?),
            "SentTo" => Pred::SentTo(resolve(ctx, snap, &full, &list(), false)?),
            "FromMemberOf" => Pred::FromMemberOf(resolve(ctx, snap, &full, &list(), true)?),
            "SentToMemberOf" => Pred::SentToMemberOf(resolve(ctx, snap, &full, &list(), true)?),
            "FromScope" => match b.str(&full).and_then(Scope::parse) {
                Some(s) => Pred::FromScope(s),
                None => continue,
            },
            "SentToScope" => match b.str(&full).and_then(Scope::parse) {
                Some(s) => Pred::SentToScope(s),
                None => continue,
            },
            "SubjectContainsWords" => Pred::SubjectContainsWords(words_arg(&full, list())?),
            "SubjectOrBodyContainsWords" => Pred::SubjectOrBodyContainsWords(words_arg(&full, list())?),
            "SubjectMatchesPatterns" => Pred::SubjectMatchesPatterns(patterns_arg(&full, list())?),
            "SubjectOrBodyMatchesPatterns" => Pred::SubjectOrBodyMatchesPatterns(patterns_arg(&full, list())?),
            "HeaderContainsWords" => {
                let header = b.str(&format!("{prefix}HeaderContainsMessageHeader")).unwrap_or_default().to_owned();
                if !valid_header_name(&header) {
                    return Err(bind_error(&format!("{prefix}HeaderContainsMessageHeader"), &header, "Microsoft.Exchange.Data.HeaderName", INVALID_INPUT));
                }
                Pred::HeaderContains { header, words: words_arg(&full, list())? }
            }
            "HeaderMatchesPatterns" => {
                let header = b.str(&format!("{prefix}HeaderMatchesMessageHeader")).unwrap_or_default().to_owned();
                if !valid_header_name(&header) {
                    return Err(bind_error(&format!("{prefix}HeaderMatchesMessageHeader"), &header, "Microsoft.Exchange.Data.HeaderName", INVALID_INPUT));
                }
                Pred::HeaderMatches { header, patterns: patterns_arg(&full, list())? }
            }
            "FromAddressContainsWords" => Pred::FromAddressContainsWords(words_arg(&full, list())?),
            "FromAddressMatchesPatterns" => Pred::FromAddressMatchesPatterns(patterns_arg(&full, list())?),
            "RecipientAddressContainsWords" => Pred::RecipientAddressContainsWords(words_arg(&full, list())?),
            "RecipientAddressMatchesPatterns" => Pred::RecipientAddressMatchesPatterns(patterns_arg(&full, list())?),
            "AnyOfRecipientAddressContainsWords" => Pred::AnyOfRecipientAddressContainsWords(words_arg(&full, list())?),
            "AnyOfRecipientAddressMatchesPatterns" => Pred::AnyOfRecipientAddressMatchesPatterns(patterns_arg(&full, list())?),
            "SenderDomainIs" => Pred::SenderDomainIs(words_arg(&full, list())?),
            "RecipientDomainIs" => Pred::RecipientDomainIs(words_arg(&full, list())?),
            "AttachmentNameMatchesPatterns" => Pred::AttachmentNameMatchesPatterns(patterns_arg(&full, list())?),
            "AttachmentExtensionMatchesWords" => Pred::AttachmentExtensionMatchesWords(words_arg(&full, list())?),
            "SCLOver" => match scl_arg(&full, b)? {
                Some(n) => Pred::SclOver(n),
                None => continue,
            },
            "MessageSizeOver" => match size_arg(&full, b)? {
                Some(n) => Pred::MessageSizeOver(n),
                None => continue,
            },
            "AttachmentSizeOver" => match size_arg(&full, b)? {
                Some(n) => Pred::AttachmentSizeOver(n),
                None => continue,
            },
            "WithImportance" => match b.str(&full).and_then(Importance::parse) {
                Some(i) => Pred::WithImportance(i),
                None => continue,
            },
            _ => continue,
        };
        out.push(pred);
    }
    Ok((out, cleared))
}

/// The parameter a predicate was given with, to find what a `Set-` replaces.
fn pred_key(p: &Pred) -> &'static str {
    p.param()
}

fn pred_rank(p: &Pred) -> usize {
    let key = pred_key(p);
    pred_params().iter().position(|(n, _)| *n == key || (key == "HeaderContainsWords" && *n == "HeaderContainsMessageHeader")).unwrap_or(usize::MAX)
}

/// The actions the given parameters ask for, in the order of the action mappings.
fn build_actions(ctx: &mut Ctx<'_>, snap: &Snapshot, b: &Bound, existing: &[Act]) -> Result<Vec<Act>, Error> {
    let mut acts: Vec<Act> = existing.to_vec();
    let replace = |acts: &mut Vec<Act>, kind: u8, new: Option<Act>| {
        acts.retain(|a| a.rank() != kind);
        if let Some(n) = new {
            acts.push(n);
        }
    };
    if modified(b, "PrependSubject") {
        let new = match b.str("PrependSubject") {
            Some(s) if !s.is_empty() => {
                if s.chars().count() > rules::MAX_SUBJECT_PREFIX {
                    return Err(bind_error("PrependSubject", s, "Microsoft.Exchange.Data.SubjectPrefix", INVALID_INPUT));
                }
                Some(Act::PrependSubject(s.to_owned()))
            }
            _ => None,
        };
        replace(&mut acts, 0, new);
    }
    if modified(b, "ApplyHtmlDisclaimerText") || modified(b, "ApplyHtmlDisclaimerLocation") || modified(b, "ApplyHtmlDisclaimerFallbackAction") {
        let old = acts.iter().find_map(|a| if let Act::ApplyHtmlDisclaimer { location, text, fallback } = a { Some((*location, text.clone(), *fallback)) } else { None });
        let text = match b.str("ApplyHtmlDisclaimerText") {
            Some(t) => Some(t.to_owned()),
            None if b.is_null("ApplyHtmlDisclaimerText") => None,
            None => old.as_ref().map(|o| o.1.clone()),
        };
        let new = match text.filter(|t| !t.is_empty()) {
            Some(t) => {
                if t.chars().count() > rules::MAX_DISCLAIMER {
                    return Err(bind_error("ApplyHtmlDisclaimerText", &t, "Microsoft.Exchange.Data.DisclaimerText", INVALID_INPUT));
                }
                // `TransportUtils.CheckForInvalidMacroName`.
                if let Some(bad) = rules::invalid_macro(&t) {
                    return Err(arg(&format!("The disclaimer text contains an invalid macro name: '{bad}'.")));
                }
                let location = b.str("ApplyHtmlDisclaimerLocation").and_then(DisclaimerLocation::parse).or(old.as_ref().map(|o| o.0)).unwrap_or(DisclaimerLocation::Append);
                let fallback = b.str("ApplyHtmlDisclaimerFallbackAction").and_then(Fallback::parse).or(old.as_ref().map(|o| o.2)).unwrap_or(Fallback::Wrap);
                Some(Act::ApplyHtmlDisclaimer { location, text: t, fallback })
            }
            None => None,
        };
        replace(&mut acts, 1, new);
    }
    if modified(b, "SetSCL") {
        let new = scl_arg("SetSCL", b)?.map(Act::SetScl);
        replace(&mut acts, 2, new);
    }
    if modified(b, "SetHeaderName") || modified(b, "SetHeaderValue") {
        let new = match (b.str("SetHeaderName"), b.str("SetHeaderValue")) {
            (Some(n), Some(v)) => {
                if !valid_header_name(n) {
                    return Err(bind_error("SetHeaderName", n, "Microsoft.Exchange.Data.HeaderName", INVALID_INPUT));
                }
                if v.is_empty() || v.chars().count() > rules::MAX_HEADER_VALUE {
                    return Err(bind_error("SetHeaderValue", v, "Microsoft.Exchange.Data.HeaderValue", INVALID_INPUT));
                }
                Some(Act::SetHeader { name: n.to_owned(), value: v.to_owned() })
            }
            _ => None,
        };
        replace(&mut acts, 3, new);
    }
    if modified(b, "RemoveHeader") {
        let new = match b.str("RemoveHeader") {
            Some(n) if !n.is_empty() => {
                if !valid_header_name(n) {
                    return Err(bind_error("RemoveHeader", n, "Microsoft.Exchange.Data.HeaderName", INVALID_INPUT));
                }
                // `RemoveHeader` refuses the headers the transport keeps (`CannotRemoveHeader`).
                if ["X-MS-Exchange-Inbox-Rules-Loop", "X-MS-Exchange-Transport-Rules-Loop", "X-MS-Gcc-Journal-Report", "X-MS-Exchange-Moderation-Loop", "X-MS-Exchange-Generated-Message-Source", "X-LD-Processed"]
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(n))
                {
                    return Err(arg(&format!("The header '{n}' can't be removed.")));
                }
                Some(Act::RemoveHeader(n.to_owned()))
            }
            _ => None,
        };
        replace(&mut acts, 4, new);
    }
    for (param, rank, make) in [
        ("AddToRecipients", 5u8, Act::AddToRecipients as fn(Vec<String>) -> Act),
        ("CopyTo", 6, Act::CopyTo),
        ("BlindCopyTo", 7, Act::BlindCopyTo),
        ("ModerateMessageByUser", 8, Act::ModerateMessageByUser),
        ("RedirectMessageTo", 10, Act::RedirectMessageTo),
    ] {
        if !modified(b, param) {
            continue;
        }
        let new = match given_list(b, param) {
            Some(mut l) => {
                if param == "RedirectMessageTo" {
                    // `Utils.RemoveDuplicateRecipients` and its warning.
                    let before = l.len();
                    let mut seen: Vec<String> = vec![];
                    l.retain(|x| {
                        let k = x.to_ascii_lowercase();
                        if seen.contains(&k) {
                            false
                        } else {
                            seen.push(k);
                            true
                        }
                    });
                    if l.len() < before {
                        ctx.warn(format!("Removed {} duplicate recipient(s) specified in RedirectMessageTo.", before - l.len()));
                    }
                }
                if l.len() > rules::MAX_VALUES {
                    return Err(too_many(param));
                }
                Some(make(resolve(ctx, snap, param, &l, false)?))
            }
            None => None,
        };
        replace(&mut acts, rank, new);
    }
    if modified(b, "RejectMessageEnhancedStatusCode") || modified(b, "RejectMessageReasonText") {
        let old = acts.iter().find_map(|a| if let Act::RejectMessage { status, text } = a { Some((status.clone(), text.clone())) } else { None });
        let clear = b.is_null("RejectMessageEnhancedStatusCode") && b.is_null("RejectMessageReasonText");
        let status = b.str("RejectMessageEnhancedStatusCode").map(str::to_owned).or(old.as_ref().map(|o| o.0.clone())).unwrap_or_else(|| rules::DEFAULT_REJECT_STATUS.to_owned());
        let text = b.str("RejectMessageReasonText").map(str::to_owned).or(old.as_ref().map(|o| o.1.clone())).unwrap_or_else(|| rules::DEFAULT_REJECT_TEXT.to_owned());
        if !clear {
            // `RejectEnhancedStatus`: 5.7.1 or 5.7.900 to 5.7.999.
            let ok = status == "5.7.1" || status.strip_prefix("5.7.9").is_some_and(|r| r.len() == 2 && r.bytes().all(|c| c.is_ascii_digit()));
            if !ok {
                return Err(arg(&format!(
                    "The specified enhanced status code '{status}' is invalid or isn't compatible with Transport Rules policy requirement. Valid values are 5.7.1, or a value in the range between 5.7.900 and 5.7.999. The code must contain no spaces or other characters."
                )));
            }
            if text.is_empty() || text.chars().count() > rules::MAX_DSN_TEXT {
                return Err(bind_error("RejectMessageReasonText", &text, "Microsoft.Exchange.Data.DsnText", INVALID_INPUT));
            }
        }
        replace(&mut acts, 11, (!clear).then_some(Act::RejectMessage { status, text }));
    }
    if let Some(v) = b.bool("ModerateMessageByManager") {
        replace(&mut acts, 9, v.then_some(Act::ModerateMessageByManager));
    }
    if let Some(v) = b.bool("DeleteMessage") {
        replace(&mut acts, 12, v.then_some(Act::DeleteMessage));
    }
    if let Some(v) = b.bool("StopRuleProcessing") {
        replace(&mut acts, 13, v.then_some(Act::StopRuleProcessing));
    }
    acts.sort_by_key(Act::rank);
    Ok(acts)
}

/// `Utils.ValidateSingletonAction`: Delete and Reject must be the only action (a StopRuleProcessing may go along).
fn check_singleton(acts: &[Act]) -> Result<(), Error> {
    let others = acts.iter().filter(|a| !matches!(a, Act::StopRuleProcessing)).count();
    if let Some(text) = acts.iter().find_map(Act::must_be_single)
        && others > 1
    {
        return Err(arg(text));
    }
    Ok(())
}

/// `Utils.ValidateActivationAndExpiryDates`.
fn check_dates(ctx: &mut Ctx<'_>, b: &Bound, activation: Option<i64>, expiry: Option<i64>) -> Result<(), Error> {
    if let (Some(a), Some(e)) = (activation, expiry)
        && e <= a
    {
        return Err(arg("The rule expiry date cannot be the same or before the activation date."));
    }
    let now = chrono::Utc::now().timestamp();
    if modified(b, "ActivationDate") && activation.is_some_and(|a| a < now) {
        ctx.warn("The rule activation date is before the current date and 'ActivationDate' parameter will be ignored.");
    }
    if modified(b, "ExpiryDate") && expiry.is_some_and(|e| e <= now) {
        ctx.warn("The rule expiry date is before the current date. The rule is not active.");
    }
    Ok(())
}

/// The date parameters: `Some(None)` clears the date.
fn date_arg(b: &Bound, param: &str) -> Result<Option<Option<i64>>, Error> {
    if !modified(b, param) {
        return Ok(None);
    }
    match b.str(param) {
        Some(t) => Ok(Some(Some(parse_date(param, t)?))),
        None => Ok(Some(None)),
    }
}

/// The settings of the rule that both cmdlets take from the parameters.
fn apply_settings(ctx: &mut Ctx<'_>, r: &mut Rule, b: &Bound, set: bool) -> Result<(), Error> {
    if let Some(c) = b.str("Comments") {
        r.comments = Some(c.to_owned()).filter(|c| !c.is_empty());
    } else if b.is_null("Comments") {
        r.comments = None;
    }
    if let Some(e) = b.bool("Enabled") {
        r.enabled = e;
    }
    if let Some(m) = b.str("Mode").and_then(Mode::parse) {
        r.mode = m;
    }
    if let Some(e) = b.str("RuleErrorAction").and_then(ErrorAction::parse) {
        r.error_action = e;
    }
    if let Some(l) = b.str("SenderAddressLocation").and_then(SenderLocation::parse) {
        r.sender_location = l;
    }
    let activation = date_arg(b, "ActivationDate")?;
    let expiry = date_arg(b, "ExpiryDate")?;
    let (new_activation, new_expiry) = (activation.unwrap_or(r.activation), expiry.unwrap_or(r.expiry));
    check_dates(ctx, b, new_activation, new_expiry)?;
    // A date in the past is stored as no activation date (`GetTaskRuleRepresentation`, `UpdateRuleFromParameters`).
    let now = chrono::Utc::now().timestamp();
    r.activation = new_activation.filter(|a| *a >= now || (set && activation.is_none()));
    r.expiry = new_expiry;
    Ok(())
}

/// Checks the finished rule: an action, the singleton actions, the size.
fn finish(r: &Rule) -> Result<(), Error> {
    if r.actions.is_empty() {
        return Err(arg("To be valid, all rules have to include at least one action. Please specify an action."));
    }
    check_singleton(&r.actions)?;
    if r.stored_size() > rules::MAX_RULE_BYTES {
        return Err(arg(&format!("The rule is too large. The maximum size of a rule is {} characters.", rules::MAX_RULE_BYTES)));
    }
    Ok(())
}

fn invalid_priority(count: usize) -> Error {
    arg(&format!("The specified rule priority is invalid. Use a value between '0' (highest priority), and '{count}' (lowest priority)."))
}

fn priority_arg(b: &Bound) -> Result<Option<usize>, Error> {
    match b.int("Priority") {
        None => Ok(None),
        Some(n) if n < 0 => Err(set_error("Priority", "The priority should not be negative.")),
        Some(n) => Ok(Some(n as usize)),
    }
}

/// `Rule.RuleVersion`: `TransportRule.MinimumVersion` of the stored rule, the highest of `Rule.BaseVersion` (14.0.0.0), the activation and expiry date
/// (15.0.2.0, `Rule.MinimumVersion`) and what each predicate needs (`Condition.MinimumVersion`): `matchesRegex` (every `*MatchesPatterns`, as exmail
/// never writes the legacy `matches`) and `Message.Size` (`MessageSizeOver`) 15.0.0.0, `Message.AttachmentExtensions` (`IsPredicate`) 15.0.1.1, `domainIs`
/// (`DomainIsPredicate`) and a recipient domain (`RuleBifurcationInfo.RecipientDomainIsVersion`) 15.0.5.2. Lab: analysis/live/ecp/bodies/tr10c-getobject*.
fn min_version(r: &Rule) -> String {
    let mut v: (u32, u32, u32, u32) = (14, 0, 0, 0);
    if r.activation.is_some() || r.expiry.is_some() {
        v = v.max((15, 0, 2, 0));
    }
    for p in r.conditions.iter().chain(r.exceptions.iter()) {
        let need = match p {
            Pred::SubjectMatchesPatterns(_)
            | Pred::SubjectOrBodyMatchesPatterns(_)
            | Pred::HeaderMatches { .. }
            | Pred::FromAddressMatchesPatterns(_)
            | Pred::RecipientAddressMatchesPatterns(_)
            | Pred::AnyOfRecipientAddressMatchesPatterns(_)
            | Pred::AttachmentNameMatchesPatterns(_)
            | Pred::MessageSizeOver(_) => (15, 0, 0, 0),
            Pred::AttachmentExtensionMatchesWords(_) => (15, 0, 1, 1),
            Pred::SenderDomainIs(_) | Pred::RecipientDomainIs(_) => (15, 0, 5, 2),
            _ => (14, 0, 0, 0),
        };
        v = v.max(need);
    }
    format!("{}.{}.{}.{}", v.0, v.1, v.2, v.3)
}

/// `Rule` as `Get-TransportRule` shows it.
fn object(ctx: &Ctx<'_>, r: &Rule, position: usize) -> Obj {
    let state = if r.enabled { "Enabled" } else { "Disabled" };
    let mut o = Obj::new()
        .with("Name", Cell::text(&r.name))
        .with("Priority", Cell::Int(position as i64))
        .with("Comments", Cell::opt(r.comments.as_deref()))
        .with("State", Cell::text(state))
        .with("Mode", Cell::text(r.mode.name()))
        .with("RuleErrorAction", Cell::text(r.error_action.name()))
        .with("SenderAddressLocation", Cell::text(r.sender_location.name()))
        .with("ActivationDate", date_cell(r.activation))
        .with("ExpiryDate", date_cell(r.expiry))
        .with("RuleVersion", Cell::text(min_version(r)));
    // The properties of the predicates and actions in use; the others of the class are empty.
    for prefix in ["", "ExceptIf"] {
        let preds = if prefix.is_empty() { &r.conditions } else { &r.exceptions };
        for (name, _) in pred_params() {
            if name == "HeaderContainsMessageHeader" || name == "HeaderMatchesMessageHeader" {
                continue;
            }
            let full: &'static str = if prefix.is_empty() { name } else { Box::leak(format!("ExceptIf{name}").into_boxed_str()) };
            let found = preds.iter().find(|p| p.param() == name);
            let cell = match found {
                Some(p) => {
                    let v = p.values();
                    if matches!(p, Pred::FromScope(_) | Pred::SentToScope(_) | Pred::SclOver(_) | Pred::WithImportance(_)) {
                        Cell::text(v.into_iter().next().unwrap_or_default())
                    } else if matches!(p, Pred::MessageSizeOver(_) | Pred::AttachmentSizeOver(_)) {
                        Cell::text(match p {
                            Pred::MessageSizeOver(n) | Pred::AttachmentSizeOver(n) => super::inboxrule::size_text(*n),
                            _ => String::new(),
                        })
                    } else {
                        Cell::multi(v)
                    }
                }
                None => Cell::Empty,
            };
            o = o.with(full, cell);
            if let Some(Pred::HeaderContains { header, .. }) = found.filter(|_| name == "HeaderContainsWords") {
                o = o.with(if prefix.is_empty() { "HeaderContainsMessageHeader" } else { "ExceptIfHeaderContainsMessageHeader" }, Cell::text(header));
            }
            if let Some(Pred::HeaderMatches { header, .. }) = found.filter(|_| name == "HeaderMatchesPatterns") {
                o = o.with(if prefix.is_empty() { "HeaderMatchesMessageHeader" } else { "ExceptIfHeaderMatchesMessageHeader" }, Cell::text(header));
            }
        }
    }
    let act = |f: &dyn Fn(&Act) -> Option<Cell>| r.actions.iter().find_map(f).unwrap_or(Cell::Empty);
    o = o
        .with("PrependSubject", act(&|a| if let Act::PrependSubject(s) = a { Some(Cell::text(s)) } else { None }))
        .with("ApplyHtmlDisclaimerLocation", act(&|a| if let Act::ApplyHtmlDisclaimer { location, .. } = a { Some(Cell::text(location.name())) } else { None }))
        .with("ApplyHtmlDisclaimerText", act(&|a| if let Act::ApplyHtmlDisclaimer { text, .. } = a { Some(Cell::text(text)) } else { None }))
        .with("ApplyHtmlDisclaimerFallbackAction", act(&|a| if let Act::ApplyHtmlDisclaimer { fallback, .. } = a { Some(Cell::text(fallback.name())) } else { None }))
        .with("SetSCL", act(&|a| if let Act::SetScl(n) = a { Some(Cell::Int(i64::from(*n))) } else { None }))
        .with("SetHeaderName", act(&|a| if let Act::SetHeader { name, .. } = a { Some(Cell::text(name)) } else { None }))
        .with("SetHeaderValue", act(&|a| if let Act::SetHeader { value, .. } = a { Some(Cell::text(value)) } else { None }))
        .with("RemoveHeader", act(&|a| if let Act::RemoveHeader(n) = a { Some(Cell::text(n)) } else { None }))
        .with("AddToRecipients", act(&|a| if let Act::AddToRecipients(v) = a { Some(Cell::multi(v.clone())) } else { None }))
        .with("CopyTo", act(&|a| if let Act::CopyTo(v) = a { Some(Cell::multi(v.clone())) } else { None }))
        .with("BlindCopyTo", act(&|a| if let Act::BlindCopyTo(v) = a { Some(Cell::multi(v.clone())) } else { None }))
        .with("ModerateMessageByUser", act(&|a| if let Act::ModerateMessageByUser(v) = a { Some(Cell::multi(v.clone())) } else { None }))
        .with("ModerateMessageByManager", Cell::Bool(r.actions.contains(&Act::ModerateMessageByManager)))
        .with("RedirectMessageTo", act(&|a| if let Act::RedirectMessageTo(v) = a { Some(Cell::multi(v.clone())) } else { None }))
        .with("RejectMessageEnhancedStatusCode", act(&|a| if let Act::RejectMessage { status, .. } = a { Some(Cell::text(status)) } else { None }))
        .with("RejectMessageReasonText", act(&|a| if let Act::RejectMessage { text, .. } = a { Some(Cell::text(text)) } else { None }))
        .with("DeleteMessage", Cell::Bool(r.actions.contains(&Act::DeleteMessage)))
        .with("StopRuleProcessing", Cell::Bool(r.actions.contains(&Act::StopRuleProcessing)))
        .with("Identity", Cell::text(&r.name))
        .with("Guid", Cell::text(&r.guid))
        .with("ImmutableId", Cell::text(&r.guid))
        .with("WhenChanged", date_cell(Some(r.changed)))
        .with("WhenCreated", date_cell(Some(r.created)))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"));
    let _ = ctx;
    o
}

// ------------------------------------------------------------------------------------------------ cmdlets

pub(crate) async fn get_transport_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let all = rules::load_all(ctx.store).await?;
    if let Some(d) = b.str("DlpPolicy").filter(|d| !d.is_empty()) {
        // `GetTransportRule` filters on the policy of the rule: none has one.
        let _ = d;
        return Ok(Out::table(vec![], TABLE));
    }
    let state = b.str("State").map(str::to_ascii_lowercase);
    let found: Vec<(usize, &Rule)> = match b.str("Identity") {
        Some(i) if i.contains(['*', '?']) => all.iter().enumerate().filter(|(_, r)| super::remotedomain::name_matches(i, &r.name)).collect(),
        Some(i) => {
            let pos = find(ctx, &all, i)?;
            vec![(pos, &all[pos])]
        }
        None => all.iter().enumerate().collect(),
    };
    let found: Vec<(usize, &Rule)> = found
        .into_iter()
        .filter(|(_, r)| match state.as_deref() {
            Some("enabled") => r.enabled,
            Some("disabled") => !r.enabled,
            _ => true,
        })
        .collect();
    let size = super::common::result_size(&b, usize::MAX);
    let objs: Vec<Obj> = found.into_iter().map(|(i, r)| object(ctx, r, i)).collect();
    let objs = super::common::limit(ctx, objs, size);
    Ok(Out::table(objs, TABLE))
}

pub(crate) async fn new_transport_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    validate(ctx, &b, false)?;
    let snap = ctx.snapshot().await?;
    let name = b.str("Name").unwrap_or_default().to_owned();
    let mut r = Rule::new(&name);
    let (conds, _) = build_preds(ctx, &snap, &b, "")?;
    let (excs, _) = build_preds(ctx, &snap, &b, "ExceptIf")?;
    r.conditions = conds;
    r.exceptions = excs;
    r.conditions.sort_by_key(pred_rank);
    r.exceptions.sort_by_key(pred_rank);
    r.actions = build_actions(ctx, &snap, &b, &[])?;
    // `Utils.IsNotifySenderIgnoringRejectParameters` aside, a reject action gets the DSN warning.
    if let Some(Act::RejectMessage { status, .. }) = r.actions.iter().find(|a| matches!(a, Act::RejectMessage { .. })).filter(|a| !matches!(a, Act::RejectMessage { status, .. } if status.eq_ignore_ascii_case("5.7.1"))) {
        ctx.warn(format!("No custom DSN text is configured for the enhanced status code '{status}'. You can use the New-SystemMessage cmdlet to customize DSNs."));
    }
    apply_settings(ctx, &mut r, &b, false)?;
    finish(&r)?;
    let mut all = rules::edit_all(ctx.store).await?;
    // `ADRuleStorageManager.NewRule`: the position, -1 (not given) is the end; then the name.
    let position = priority_arg(&b)?.unwrap_or(all.len());
    if position > all.len() {
        return Err(invalid_priority(all.len()));
    }
    if all.iter().any(|o| o.name.eq_ignore_ascii_case(&r.name)) {
        return Err(arg("A rule with this name already exists."));
    }
    if all.len() >= rules::MAX_RULES {
        return Err(arg("The number of rules exceeds the maximum number of rules allowed."));
    }
    all.insert(position, r);
    rules::save_all(ctx.store, &all).await?;
    let shown = object(ctx, &all[position], position);
    Ok(Out::table(vec![shown], TABLE))
}

pub(crate) async fn set_transport_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = rules::edit_all(ctx.store).await?;
    let pos = find(ctx, &all, &ident)?;
    validate(ctx, &b, true)?;
    let snap = ctx.snapshot().await?;
    let mut r = all[pos].clone();
    // The predicates the parameters name replace the ones of the rule (`$null` removes one).
    for (prefix, list) in [("", 0), ("ExceptIf", 1)] {
        let (new, cleared) = build_preds(ctx, &snap, &b, prefix)?;
        let target = if list == 0 { &mut r.conditions } else { &mut r.exceptions };
        target.retain(|p| !cleared.contains(&pred_key(p)) && !new.iter().any(|n| pred_key(n) == pred_key(p)));
        target.extend(new);
        target.sort_by_key(pred_rank);
    }
    r.actions = build_actions(ctx, &snap, &b, &r.actions)?;
    if let Some(Act::RejectMessage { status, .. }) = r
        .actions
        .iter()
        .find(|a| matches!(a, Act::RejectMessage { .. }))
        .filter(|_| modified(&b, "RejectMessageEnhancedStatusCode") || modified(&b, "RejectMessageReasonText"))
        .filter(|a| !matches!(a, Act::RejectMessage { status, .. } if status.eq_ignore_ascii_case("5.7.1")))
    {
        ctx.warn(format!("No custom DSN text is configured for the enhanced status code '{status}'. You can use the New-SystemMessage cmdlet to customize DSNs."));
    }
    apply_settings(ctx, &mut r, &b, true)?;
    if let Some(n) = b.str("Name") {
        if n.is_empty() {
            return Err(arg("The Rule Name field cannot be blank."));
        }
        if all.iter().enumerate().any(|(i, o)| i != pos && o.name.eq_ignore_ascii_case(n)) {
            return Err(arg("A rule with this name already exists."));
        }
        r.name = n.to_owned();
    }
    finish(&r)?;
    r.changed = chrono::Utc::now().timestamp();
    // `ADRuleStorageManager.UpdateRule`: a new priority is a position among the other rules; the text of the error names
    // the count of all rules.
    let target = match priority_arg(&b)? {
        Some(n) if n > all.len().saturating_sub(1) => return Err(invalid_priority(all.len())),
        Some(n) => n,
        None => pos,
    };
    all.remove(pos);
    all.insert(target, r);
    rules::save_all(ctx.store, &all).await?;
    Ok(Out::none())
}

pub(crate) async fn remove_transport_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = rules::edit_all(ctx.store).await?;
    let pos = find(ctx, &all, &ident)?;
    all.remove(pos);
    rules::save_all(ctx.store, &all).await?;
    Ok(Out::none())
}

async fn set_enabled(ctx: &mut Ctx<'_>, b: Bound, enabled: bool) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = rules::edit_all(ctx.store).await?;
    let pos = find(ctx, &all, &ident)?;
    if all[pos].enabled != enabled {
        all[pos].enabled = enabled;
        all[pos].changed = chrono::Utc::now().timestamp();
        rules::save_all(ctx.store, &all).await?;
    }
    Ok(Out::none())
}

pub(crate) async fn enable_transport_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    set_enabled(ctx, b, true).await
}

pub(crate) async fn disable_transport_rule(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    set_enabled(ctx, b, false).await
}
