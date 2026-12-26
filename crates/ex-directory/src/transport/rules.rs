//! Transport rules (mail flow rules: `Get-/New-/Set-/Remove-/Enable-/Disable-TransportRule`): the stored rules, their
//! order and the text matching their predicates use.
//!
//! The evaluation itself runs in the
//! categorizer: `ex-smtp/src/transport_rules.rs`.
//!
//! The rules are stored as one JSON list under one directory key, in priority order. Exchange keeps each rule as XML
//! with a sequence number; neither is visible to the shell.

use ex_store::{Loaded, Shape};
use ex_store::Store;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

const KEY: &str = "transport_rules";

/// `Word.MaxLength` and `Pattern.MaxLength`.
pub const MAX_WORD: usize = 128;
pub const MAX_PATTERN: usize = 128;
/// `DisclaimerText.MaxLength`, `DsnText.MaxLength`, `SubjectPrefix.MaxLength`, `HeaderName.MaxLength`, `HeaderValue.MaxLength`.
pub const MAX_DISCLAIMER: usize = 5120;
pub const MAX_DSN_TEXT: usize = 256;
pub const MAX_SUBJECT_PREFIX: usize = 32;
pub const MAX_HEADER_NAME: usize = 64;
pub const MAX_HEADER_VALUE: usize = 128;
/// `Utils.ValidateRuleComments`.
pub const MAX_COMMENTS: usize = 1024;
/// `ADRuleStorageManager.MaxRuleXmlSize` is 8192 bytes of XML; the same bound on the stored form of a rule here, and on
/// the number of values of one parameter (a client cannot make a rule that is slow to match).
pub const MAX_RULE_BYTES: usize = 8192;
pub const MAX_VALUES: usize = 100;
/// Rules of one organization (`TransportRulesPerTenantSettings`: 300 on-premises is the documented limit).
pub const MAX_RULES: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    Audit,
    AuditAndNotify,
    Enforce,
}

impl Mode {
    pub const NAMES: &'static [&'static str] = &["Audit", "AuditAndNotify", "Enforce"];
    pub fn name(self) -> &'static str {
        match self {
            Mode::Audit => "Audit",
            Mode::AuditAndNotify => "AuditAndNotify",
            Mode::Enforce => "Enforce",
        }
    }
    pub fn parse(s: &str) -> Option<Mode> {
        [Mode::Audit, Mode::AuditAndNotify, Mode::Enforce].into_iter().find(|m| m.name().eq_ignore_ascii_case(s))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorAction {
    Ignore,
    Defer,
}

impl ErrorAction {
    pub const NAMES: &'static [&'static str] = &["Ignore", "Defer"];
    pub fn name(self) -> &'static str {
        match self {
            ErrorAction::Ignore => "Ignore",
            ErrorAction::Defer => "Defer",
        }
    }
    pub fn parse(s: &str) -> Option<ErrorAction> {
        [ErrorAction::Ignore, ErrorAction::Defer].into_iter().find(|m| m.name().eq_ignore_ascii_case(s))
    }
}

/// `SenderAddressLocation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SenderLocation {
    Header,
    Envelope,
    HeaderOrEnvelope,
}

impl SenderLocation {
    pub const NAMES: &'static [&'static str] = &["Header", "Envelope", "HeaderOrEnvelope"];
    pub fn name(self) -> &'static str {
        match self {
            SenderLocation::Header => "Header",
            SenderLocation::Envelope => "Envelope",
            SenderLocation::HeaderOrEnvelope => "HeaderOrEnvelope",
        }
    }
    pub fn parse(s: &str) -> Option<SenderLocation> {
        [SenderLocation::Header, SenderLocation::Envelope, SenderLocation::HeaderOrEnvelope].into_iter().find(|m| m.name().eq_ignore_ascii_case(s))
    }
}

/// `FromUserScope` / `ToUserScope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    InOrganization,
    NotInOrganization,
    ExternalPartner,
    ExternalNonPartner,
}

impl Scope {
    pub const FROM_NAMES: &'static [&'static str] = &["InOrganization", "NotInOrganization"];
    pub const TO_NAMES: &'static [&'static str] = &["InOrganization", "NotInOrganization", "ExternalPartner", "ExternalNonPartner"];
    pub fn name(self) -> &'static str {
        match self {
            Scope::InOrganization => "InOrganization",
            Scope::NotInOrganization => "NotInOrganization",
            Scope::ExternalPartner => "ExternalPartner",
            Scope::ExternalNonPartner => "ExternalNonPartner",
        }
    }
    pub fn parse(s: &str) -> Option<Scope> {
        [Scope::InOrganization, Scope::NotInOrganization, Scope::ExternalPartner, Scope::ExternalNonPartner].into_iter().find(|m| m.name().eq_ignore_ascii_case(s))
    }
}

/// `System.Net.Mail.MailPriority`-like `Importance` of the `WithImportance` predicate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Importance {
    Low,
    Normal,
    High,
}

impl Importance {
    pub const NAMES: &'static [&'static str] = &["Low", "Normal", "High"];
    pub fn name(self) -> &'static str {
        match self {
            Importance::Low => "Low",
            Importance::Normal => "Normal",
            Importance::High => "High",
        }
    }
    pub fn parse(s: &str) -> Option<Importance> {
        [Importance::Low, Importance::Normal, Importance::High].into_iter().find(|m| m.name().eq_ignore_ascii_case(s))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisclaimerLocation {
    Append,
    Prepend,
}

impl DisclaimerLocation {
    pub const NAMES: &'static [&'static str] = &["Append", "Prepend"];
    pub fn name(self) -> &'static str {
        match self {
            DisclaimerLocation::Append => "Append",
            DisclaimerLocation::Prepend => "Prepend",
        }
    }
    pub fn parse(s: &str) -> Option<DisclaimerLocation> {
        [DisclaimerLocation::Append, DisclaimerLocation::Prepend].into_iter().find(|m| m.name().eq_ignore_ascii_case(s))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fallback {
    Wrap,
    Ignore,
    Reject,
}

impl Fallback {
    pub const NAMES: &'static [&'static str] = &["Wrap", "Ignore", "Reject"];
    pub fn name(self) -> &'static str {
        match self {
            Fallback::Wrap => "Wrap",
            Fallback::Ignore => "Ignore",
            Fallback::Reject => "Reject",
        }
    }
    pub fn parse(s: &str) -> Option<Fallback> {
        [Fallback::Wrap, Fallback::Ignore, Fallback::Reject].into_iter().find(|m| m.name().eq_ignore_ascii_case(s))
    }
}

/// A condition or exception. The same variants serve both: `Rule.conditions` and `Rule.exceptions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Pred {
    /// Sender (`From`): one of these addresses.
    From(Vec<String>),
    /// Sender is a member of one of these groups (addresses of the groups).
    FromMemberOf(Vec<String>),
    FromScope(Scope),
    /// A recipient is one of these addresses (bifurcates).
    SentTo(Vec<String>),
    SentToMemberOf(Vec<String>),
    SentToScope(Scope),
    SubjectContainsWords(Vec<String>),
    SubjectOrBodyContainsWords(Vec<String>),
    SubjectMatchesPatterns(Vec<String>),
    SubjectOrBodyMatchesPatterns(Vec<String>),
    HeaderContains { header: String, words: Vec<String> },
    HeaderMatches { header: String, patterns: Vec<String> },
    FromAddressContainsWords(Vec<String>),
    FromAddressMatchesPatterns(Vec<String>),
    /// A recipient's address contains one of the words (bifurcates).
    RecipientAddressContainsWords(Vec<String>),
    RecipientAddressMatchesPatterns(Vec<String>),
    /// Any recipient of the message (does not bifurcate).
    AnyOfRecipientAddressContainsWords(Vec<String>),
    AnyOfRecipientAddressMatchesPatterns(Vec<String>),
    SenderDomainIs(Vec<String>),
    RecipientDomainIs(Vec<String>),
    AttachmentNameMatchesPatterns(Vec<String>),
    AttachmentExtensionMatchesWords(Vec<String>),
    SclOver(i32),
    /// Bytes.
    MessageSizeOver(u64),
    AttachmentSizeOver(u64),
    WithImportance(Importance),
}

impl Pred {
    /// The condition parameter of `New-TransportRule` (`ConditionParameterName`); the exception adds `ExceptIf`.
    pub fn param(&self) -> &'static str {
        match self {
            Pred::From(_) => "From",
            Pred::FromMemberOf(_) => "FromMemberOf",
            Pred::FromScope(_) => "FromScope",
            Pred::SentTo(_) => "SentTo",
            Pred::SentToMemberOf(_) => "SentToMemberOf",
            Pred::SentToScope(_) => "SentToScope",
            Pred::SubjectContainsWords(_) => "SubjectContainsWords",
            Pred::SubjectOrBodyContainsWords(_) => "SubjectOrBodyContainsWords",
            Pred::SubjectMatchesPatterns(_) => "SubjectMatchesPatterns",
            Pred::SubjectOrBodyMatchesPatterns(_) => "SubjectOrBodyMatchesPatterns",
            Pred::HeaderContains { .. } => "HeaderContainsWords",
            Pred::HeaderMatches { .. } => "HeaderMatchesPatterns",
            Pred::FromAddressContainsWords(_) => "FromAddressContainsWords",
            Pred::FromAddressMatchesPatterns(_) => "FromAddressMatchesPatterns",
            Pred::RecipientAddressContainsWords(_) => "RecipientAddressContainsWords",
            Pred::RecipientAddressMatchesPatterns(_) => "RecipientAddressMatchesPatterns",
            Pred::AnyOfRecipientAddressContainsWords(_) => "AnyOfRecipientAddressContainsWords",
            Pred::AnyOfRecipientAddressMatchesPatterns(_) => "AnyOfRecipientAddressMatchesPatterns",
            Pred::SenderDomainIs(_) => "SenderDomainIs",
            Pred::RecipientDomainIs(_) => "RecipientDomainIs",
            Pred::AttachmentNameMatchesPatterns(_) => "AttachmentNameMatchesPatterns",
            Pred::AttachmentExtensionMatchesWords(_) => "AttachmentExtensionMatchesWords",
            Pred::SclOver(_) => "SCLOver",
            Pred::MessageSizeOver(_) => "MessageSizeOver",
            Pred::AttachmentSizeOver(_) => "AttachmentSizeOver",
            Pred::WithImportance(_) => "WithImportance",
        }
    }

    /// Does the predicate depend on the recipient (`RuleBifurcationInfo`): it splits the message per recipient.
    pub fn per_recipient(&self) -> bool {
        matches!(
            self,
            Pred::SentTo(_)
                | Pred::SentToMemberOf(_)
                | Pred::SentToScope(_)
                | Pred::RecipientAddressContainsWords(_)
                | Pred::RecipientAddressMatchesPatterns(_)
                | Pred::RecipientDomainIs(_)
        )
    }

    /// The values shown by `Get-TransportRule`.
    pub fn values(&self) -> Vec<String> {
        match self {
            Pred::From(v)
            | Pred::FromMemberOf(v)
            | Pred::SentTo(v)
            | Pred::SentToMemberOf(v)
            | Pred::SubjectContainsWords(v)
            | Pred::SubjectOrBodyContainsWords(v)
            | Pred::SubjectMatchesPatterns(v)
            | Pred::SubjectOrBodyMatchesPatterns(v)
            | Pred::FromAddressContainsWords(v)
            | Pred::FromAddressMatchesPatterns(v)
            | Pred::RecipientAddressContainsWords(v)
            | Pred::RecipientAddressMatchesPatterns(v)
            | Pred::AnyOfRecipientAddressContainsWords(v)
            | Pred::AnyOfRecipientAddressMatchesPatterns(v)
            | Pred::SenderDomainIs(v)
            | Pred::RecipientDomainIs(v)
            | Pred::AttachmentNameMatchesPatterns(v)
            | Pred::AttachmentExtensionMatchesWords(v) => v.clone(),
            Pred::HeaderContains { words, .. } => words.clone(),
            Pred::HeaderMatches { patterns, .. } => patterns.clone(),
            Pred::FromScope(s) | Pred::SentToScope(s) => vec![s.name().into()],
            Pred::SclOver(n) => vec![n.to_string()],
            Pred::MessageSizeOver(n) | Pred::AttachmentSizeOver(n) => vec![n.to_string()],
            Pred::WithImportance(i) => vec![i.name().into()],
        }
    }
}

/// An action, in the order `TransportRuleAction.BridgeheadMappings` lists them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Act {
    PrependSubject(String),
    ApplyHtmlDisclaimer { location: DisclaimerLocation, text: String, fallback: Fallback },
    SetScl(i32),
    SetHeader { name: String, value: String },
    RemoveHeader(String),
    AddToRecipients(Vec<String>),
    CopyTo(Vec<String>),
    BlindCopyTo(Vec<String>),
    /// `ModerateMessageByUser`: the moderators' primary addresses.
    ModerateMessageByUser(Vec<String>),
    /// `ModerateMessageByManager`: the manager of the sender moderates.
    ModerateMessageByManager,
    RedirectMessageTo(Vec<String>),
    /// `RejectMessageEnhancedStatusCode` and `RejectMessageReasonText`.
    RejectMessage { status: String, text: String },
    DeleteMessage,
    StopRuleProcessing,
}

pub const DEFAULT_REJECT_STATUS: &str = "5.7.1";
pub const DEFAULT_REJECT_TEXT: &str = "Delivery not authorized, message refused";

impl Act {
    /// Sort key: the position in `BridgeheadMappings`.
    pub fn rank(&self) -> u8 {
        match self {
            Act::PrependSubject(_) => 0,
            Act::ApplyHtmlDisclaimer { .. } => 1,
            Act::SetScl(_) => 2,
            Act::SetHeader { .. } => 3,
            Act::RemoveHeader(_) => 4,
            Act::AddToRecipients(_) => 5,
            Act::CopyTo(_) => 6,
            Act::BlindCopyTo(_) => 7,
            Act::ModerateMessageByUser(_) => 8,
            Act::ModerateMessageByManager => 9,
            Act::RedirectMessageTo(_) => 10,
            Act::RejectMessage { .. } => 11,
            Act::DeleteMessage => 12,
            Act::StopRuleProcessing => 13,
        }
    }

    /// `Utils.ActionWhichMustBeSingleton`: Delete and Reject must be the only action (StopRuleProcessing may go along).
    pub fn must_be_single(&self) -> Option<&'static str> {
        match self {
            Act::DeleteMessage => Some("An action to delete the message was specified, but there is more than one action in this rule. When the Delete Message action is used, it must be the only action in a rule."),
            Act::RejectMessage { .. } => Some("An action to reject the message was specified, but there is more than one action.  When this action is used, it must be the only action in the rule."),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub name: String,
    pub guid: String,
    pub comments: Option<String>,
    pub enabled: bool,
    pub mode: Mode,
    pub error_action: ErrorAction,
    pub sender_location: SenderLocation,
    /// Unix seconds.
    pub activation: Option<i64>,
    pub expiry: Option<i64>,
    pub created: i64,
    pub changed: i64,
    pub conditions: Vec<Pred>,
    pub exceptions: Vec<Pred>,
    pub actions: Vec<Act>,
}

impl Rule {
    /// A rule with the defaults of `New-TransportRule` (`Enabled` true, `Mode` Enforce, `RuleErrorAction` Ignore,
    /// `SenderAddressLocation` Header).
    pub fn new(name: &str) -> Rule {
        let now = chrono::Utc::now().timestamp();
        Rule {
            name: name.to_owned(),
            guid: uuid::Uuid::new_v4().to_string(),
            comments: None,
            enabled: true,
            mode: Mode::Enforce,
            error_action: ErrorAction::Ignore,
            sender_location: SenderLocation::Header,
            activation: None,
            expiry: None,
            created: now,
            changed: now,
            conditions: vec![],
            exceptions: vec![],
            actions: vec![],
        }
    }

    /// `RulesEvaluator.ShouldEvaluateRule`: enabled, inside its dates, with an action.
    pub fn is_active(&self, now: i64) -> bool {
        self.enabled && self.expiry.is_none_or(|e| now <= e) && self.activation.is_none_or(|a| now >= a) && !self.actions.is_empty()
    }

    /// The size of the stored form: the stand-in for Exchange's 8192-byte XML limit.
    pub fn stored_size(&self) -> usize {
        serde_json::to_string(self).map_or(usize::MAX, |s| s.len())
    }
}

/// The rules in priority order.
pub async fn load_all(store: &Store) -> ex_store::Result<Vec<Rule>> {
    match store.dir_meta(KEY).await? {
        Some(json) => serde_json::from_str(&json).map_err(|e| ex_store::Error::Invalid(format!("transport rules: {e}"))),
        None => Ok(vec![]),
    }
}

/// The rules, to be changed and given to [`save_all`].
pub async fn edit_all(store: &Store) -> ex_store::Result<Loaded<Vec<Rule>>> {
    Ok(Loaded::read(load_all(store).await?))
}

pub async fn save_all(store: &Store, all: &Loaded<Vec<Rule>>) -> ex_store::Result<()> {
    // The conditions, exceptions and actions are one property in Exchange (`TransportRuleXml`).
    const RULE: Shape = Shape::Record(&[("conditions", Shape::Whole), ("exceptions", Shape::Whole), ("actions", Shape::Whole)]);
    let shape = Shape::Objects { id: "guid", name: Some("name"), item: &RULE };
    let check = |current: Option<&Vec<Rule>>, merged: &mut Vec<Rule>| {
        crate::within(current.map_or(0, Vec::len), merged.len(), MAX_RULES, || "The number of rules exceeds the maximum number of rules allowed.".into())
    };
    store.save_dir_meta_checked(KEY, all, shape, None, check).await.map(drop)
}

// ------------------------------------------------------------------------------------------------ text matching

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `RegexTermMatch`: the term, upper-cased, between non-word characters (or the ends of the text).
pub fn contains_word(text: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let (text, word): (Vec<char>, Vec<char>) = (text.to_uppercase().chars().collect(), word.to_uppercase().chars().collect());
    if word.len() > text.len() {
        return false;
    }
    (0..=text.len() - word.len()).any(|i| {
        text[i..i + word.len()] == word[..]
            && (i == 0 || !is_word_char(text[i - 1]))
            && text.get(i + word.len()).is_none_or(|c| !is_word_char(*c))
    })
}

pub fn contains_any_word(text: &str, words: &[String]) -> bool {
    words.iter().any(|w| contains_word(text, w))
}

/// A compiled pattern (case-insensitive, unanchored), or the parser's complaint. The compiled size is bounded, so a
/// pattern cannot be made to cost much: `regex` has no backtracking.
pub fn compile_pattern(pattern: &str) -> Result<Regex, String> {
    if pattern.is_empty() {
        return Err("The pattern is empty.".into());
    }
    if pattern.chars().count() > MAX_PATTERN {
        return Err(format!("The pattern '{pattern}' exceeds the maximum length of {MAX_PATTERN} characters."));
    }
    RegexBuilder::new(pattern).case_insensitive(true).size_limit(256 * 1024).dfa_size_limit(1 << 20).nest_limit(32).build().map_err(|e| {
        let text = e.to_string();
        text.lines().last().unwrap_or("invalid pattern").trim().to_owned()
    })
}

fn cached(pattern: &str) -> Option<Regex> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Regex>>>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock().ok()?;
    if cache.len() > 1024 {
        cache.clear();
    }
    cache.entry(pattern.to_owned()).or_insert_with(|| compile_pattern(pattern).ok()).clone()
}

/// Does any pattern match somewhere in the text? A pattern that does not compile matches nothing.
pub fn matches_any_pattern(text: &str, patterns: &[String]) -> bool {
    // The text a pattern sees is bounded too.
    let text = if text.len() > 1 << 20 { &text[..text.floor_char_boundary(1 << 20)] } else { text };
    patterns.iter().any(|p| cached(p).is_some_and(|r| r.is_match(text)))
}

/// `Utils.ValidateContainsWordsPredicate` input check: not blank, no leading or trailing blank, at most 128 characters.
pub fn word_problem(w: &str) -> Option<&'static str> {
    if w.is_empty() || w.chars().count() > MAX_WORD {
        return Some("The value for this parameter is invalid. Please provide a valid input for this parameter.");
    }
    if w.trim().len() != w.len() {
        return Some("A word specified for a transport rule must contain at least one non-blank character and may not begin or end with a blank character. A word that consists of only blank spaces isn't allowed.");
    }
    None
}

/// `Utils.PatternContainsLeadingTrailingProhibitedRegex`: a pattern may not begin or end with `\S` (and its repeaters).
pub fn pattern_prohibited(p: &str) -> bool {
    let core = p.trim_end_matches(['*', '+']);
    p.starts_with("\\S") || core.ends_with("\\S") && !core.ends_with("\\\\S")
}

/// `TransportUtils.CheckForInvalidMacroName`: the first `%%name%%` that is not an attribute of the macro table.
pub fn invalid_macro(text: &str) -> Option<String> {
    for (i, seg) in text.split("%%").enumerate() {
        if i % 2 == 1 && !macro_names().contains(&seg.to_lowercase().trim()) {
            return Some(seg.to_owned());
        }
    }
    None
}

/// The macros of `TransportUtils.GetDisclaimerMacroLookupTable`.
pub fn macro_names() -> &'static [&'static str] {
    &[
        "displayname", "firstname", "initials", "lastname", "office", "phone", "othertelephone", "windowsemailaddress", "streetaddress", "postofficebox", "city", "stateorprovince",
        "postalcode", "countryorregion", "userprincipalname", "homephone", "otherhomephone", "pager", "mobilephone", "fax", "otherfax", "notes", "title", "department", "company",
        "manager", "phonenumber", "otherphonenumber", "email", "street", "pobox", "state", "zipcode", "country", "userlogonname", "homephonenumber", "otherhomephonenumber", "pagernumber",
    ]
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_match_whole_words_only() {
        assert!(contains_word("Please review the Invoice today", "invoice"));
        assert!(contains_word("INVOICE", "invoice"));
        assert!(contains_word("re: invoice-42", "invoice"));
        assert!(!contains_word("invoices", "invoice"));
        assert!(!contains_word("an_invoice", "invoice"));
        assert!(contains_word("a free offer here", "free offer"));
        assert!(!contains_word("anything", ""));
    }

    #[test]
    fn patterns_are_bounded_and_case_insensitive() {
        assert!(matches_any_pattern("Order 12345 shipped", &["\\d{5}".into()]));
        assert!(matches_any_pattern("ABC", &["abc".into()]));
        assert!(compile_pattern(&"a".repeat(200)).is_err());
        assert!(compile_pattern("(unclosed").is_err());
        assert!(compile_pattern("(a{1000}){1000}").is_err());
        assert!(!matches_any_pattern("x", &["(unclosed".into()]));
    }

    #[test]
    fn inactive_rules() {
        let mut r = Rule::new("r");
        assert!(!r.is_active(100), "no actions");
        r.actions.push(Act::DeleteMessage);
        assert!(r.is_active(100));
        r.expiry = Some(50);
        assert!(!r.is_active(100));
        r.expiry = None;
        r.activation = Some(200);
        assert!(!r.is_active(100));
        r.activation = None;
        r.enabled = false;
        assert!(!r.is_active(100));
    }
}
