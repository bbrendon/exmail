//! The RBAC query language and its evaluator: what ECP asks (`Get-Mailbox?Identity@R:Organization&W:Self`, `MyBaseOptions`,
//! `Enterprise`, `!FFO`, `Mailbox+OWA`) and what a runspace of a user answers.
//!
//! The `,` ("any") of ASP.NET's `roles` attributes is not part of `RbacPrincipal`: [`RbacContext::is_in_any_role`].
//!
//! Default deny: a word nothing knows is an error (`'x' is not a valid RBAC query`), and `allows` turns an error into `false`.
//! A word that needs data exmail does not have (flighting, tenants, UM, the data center) is `false`.

use crate::rbac_data::ROLE_TYPE_NAMES;
use crate::rbac_model::{AssigneeRef, DEFAULT_SNAPIN, Rbac, ScopeType, Scopes, is_admin_role_type};
use crate::snapshot::Snapshot;
use ex_store::AccountKind;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// The error text of `RbacQuery`'s constructor.
pub fn invalid_query_message(q: &str) -> String {
    format!("'{q}' is not a valid RBAC query.")
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct QueryError(pub String);

/// A parsed cmdlet query: `[snapin\]verb-noun[?p1&p2][@R:x&W:a|b&C:OrganizationConfig&S:ServerScope]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdletQuery {
    pub snapin: String,
    pub cmdlet: String,
    pub params: Vec<String>,
    pub read: String,
    pub write: Vec<String>,
    pub config: String,
    pub server: bool,
}

impl CmdletQuery {
    /// `SnapInName\CmdletName`.
    pub fn qualified(&self) -> String {
        format!("{}\\{}", self.snapin, self.cmdlet)
    }

    /// The scopes the query asks for.
    pub fn requested_scopes(&self) -> Requested {
        Requested {
            recipient_read: ScopeType::parse(&self.read),
            config_read: ScopeType::parse(&self.config),
            recipient_write: self
                .write
                .iter()
                .map(|w| {
                    let t = ScopeType::parse(w);
                    if t == ScopeType::Organization { ScopeType::None } else { t }
                })
                .collect(),
        }
    }
}

/// What a caller needs from an assignment. The `ScopeSet` of the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requested {
    pub recipient_read: ScopeType,
    pub config_read: ScopeType,
    pub recipient_write: Vec<ScopeType>,
}

impl Requested {
    pub fn none() -> Requested {
        Requested { recipient_read: ScopeType::None, config_read: ScopeType::None, recipient_write: Vec::new() }
    }
}

const READ_WRITE_SCOPES: &[&str] = &["Organization", "MyGAL", "Self", "MyDirectReports", "OU", "MyDistributionGroups", "MyExecutive"];

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn word(s: &str) -> Option<(&str, &str)> {
    let end = s.char_indices().find(|(_, c)| !is_word(*c)).map_or(s.len(), |(i, _)| i);
    if end == 0 { None } else { Some((&s[..end], &s[end..])) }
}

/// `[\w]+(\.[\w]+)*` followed by a backslash.
fn snapin(s: &str) -> Option<(&str, &str)> {
    let (_, mut rest) = word(s)?;
    while let Some(r) = rest.strip_prefix('.') {
        let (_, r2) = word(r)?;
        rest = r2;
    }
    let name = &s[..s.len() - rest.len()];
    rest.strip_prefix('\\').map(|r| (name, r))
}

fn scope_value<'a>(s: &'a str, allowed: &[&str]) -> Option<(&'a str, &'a str)> {
    allowed.iter().find(|a| s.starts_with(**a)).map(|a| (&s[..a.len()], &s[a.len()..]))
}

/// Parses a cmdlet query. The regular expression of `RbacQuery.txt` (case sensitive for the scope words).
pub fn parse_cmdlet_query(q: &str) -> Option<CmdletQuery> {
    let q = q.strip_suffix('\n').unwrap_or(q); // `$` also matches before a final newline
    let (snap, rest) = match snapin(q) {
        Some((name, rest)) => (name.to_owned(), rest),
        None => (String::new(), q),
    };
    let (verb, r) = word(rest)?;
    let r = r.strip_prefix('-')?;
    let (noun, mut r) = word(r)?;
    let mut out = CmdletQuery {
        snapin: if snap.is_empty() { DEFAULT_SNAPIN.to_owned() } else { snap },
        cmdlet: format!("{verb}-{noun}"),
        params: Vec::new(),
        read: String::new(),
        write: Vec::new(),
        config: String::new(),
        server: false,
    };
    // `[\?|%]` (the class holds a literal `|`) then `\w+(&\w+)*`
    if r.starts_with(['?', '|', '%']) {
        let (p, mut after) = word(&r[1..])?;
        out.params.push(p.to_owned());
        while let Some(n) = after.strip_prefix('&') {
            // `&R:`, `&W:`, ... start the scopes: a word followed by `:` is not a parameter
            match word(n) {
                Some((p, a)) if !a.starts_with(':') => {
                    out.params.push(p.to_owned());
                    after = a;
                }
                _ => break,
            }
        }
        r = after;
    }
    if r.is_empty() {
        return Some(out);
    }
    let mut r = r.strip_prefix('@')?;
    if !r.starts_with(['R', 'W', 'C', 'S']) {
        return None;
    }
    // the blocks come in the order R, W, C, S; every block after the first needs a `&`
    let mut first = true;
    let mut next = |r: &mut &str, tag: &str| -> bool {
        let t = if first { r.strip_prefix(tag) } else { r.strip_prefix('&').and_then(|x| x.strip_prefix(tag)) };
        match t {
            Some(x) => {
                *r = x;
                first = false;
                true
            }
            None => false,
        }
    };
    if next(&mut r, "R:") {
        let (v, rest) = scope_value(r, READ_WRITE_SCOPES)?;
        out.read = v.to_owned();
        r = rest;
    }
    if next(&mut r, "W:") {
        loop {
            let (v, rest) = scope_value(r, READ_WRITE_SCOPES)?;
            out.write.push(v.to_owned());
            r = rest;
            match r.strip_prefix('|') {
                Some(x) => r = x,
                None => break,
            }
        }
    }
    if next(&mut r, "C:") {
        let (v, rest) = scope_value(r, &["OrganizationConfig"])?;
        out.config = v.to_owned();
        r = rest;
    }
    if next(&mut r, "S:") {
        let (_, rest) = scope_value(r, &["ServerScope"])?;
        out.server = true;
        r = rest;
    }
    if r.is_empty() { Some(out) } else { None }
}

/// What exmail knows about the logon user for the account-feature words. The `ExecutingUser*` properties of
/// `IExchangeRunspaceConfiguration`.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub recipient_type: Option<&'static str>,
    pub owa_enabled: bool,
    pub active_sync_enabled: bool,
    pub mapi_enabled: bool,
    pub external_oof: bool,
    pub resource: bool,
    pub um_enabled: bool,
    pub has_retention_policy: bool,
}

impl Facts {
    /// The mailbox's `OWAEnabled`, `ActiveSyncEnabled` and `MAPIEnabled` (the `OWA`, `ActiveSync` and `Outlook` words).
    pub fn apply_switches(&mut self, s: &crate::casmailbox::Switches) {
        self.owa_enabled = s.owa;
        self.active_sync_enabled = s.active_sync;
        self.mapi_enabled = s.mapi;
    }

    /// The facts of a mailbox, with every switch on until [`Facts::apply_switches`].
    pub fn of_account(snap: &Snapshot, account: i64) -> Facts {
        match snap.account(account) {
            Some(a) => Facts {
                recipient_type: Some("UserMailbox"),
                owa_enabled: true,
                active_sync_enabled: true,
                mapi_enabled: true,
                external_oof: a.allow_external_oofs(),
                resource: matches!(a.kind, AccountKind::Room | AccountKind::Equipment),
                um_enabled: false,
                has_retention_policy: false,
            },
            None => Facts::default(),
        }
    }
}

type Named = Arc<dyn Fn(&RbacContext) -> Option<bool> + Send + Sync>;

/// One role entry of the user's roles with the scopes of the assignment that gave it.
#[derive(Debug, Clone)]
struct CtxEntry {
    name: String,
    params: BTreeSet<String>,
    scopes: Scopes,
}

/// The common parameters every cmdlet has. The role entry table leaves them out (scripts/gen-rbac-data.py).
const COMMON: &[&str] = &[
    "debug", "erroraction", "errorvariable", "outbuffer", "outvariable", "verbose", "warningaction", "warningvariable", "whatif",
    "confirm", "domaincontroller", "informationaction", "informationvariable", "pipelinevariable",
];

/// The role set of one user.
#[derive(Clone)]
pub struct RbacContext {
    pub account: i64,
    pub identity: String,
    pub facts: Facts,
    role_types: BTreeSet<String>,
    entries: Vec<CtxEntry>,
    named: BTreeMap<String, Named>,
}

impl std::fmt::Debug for RbacContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RbacContext").field("account", &self.account).field("role_types", &self.role_types).finish()
    }
}

/// `Strings.NoRoleAssignmentsFound` (Configuration.ObjectModel).
pub fn no_role_assignments_message(identity: &str) -> String {
    format!("The user \"{identity}\" isn't assigned to any management roles.")
}

impl RbacContext {
    /// The roles of the account. The
    /// assignments whose assignee covers the user (the user, its security groups, the role groups it is in, its policy); only
    /// enabled `Regular` ones count (delegating ones let the assignee delegate the role, not use it); an assignment of a policy
    /// counts only for an end-user role.
    pub fn load(rbac: &Rbac, snap: &Snapshot, account: i64) -> RbacContext {
        let mut role_types = BTreeSet::new();
        let mut entries = Vec::new();
        for a in rbac.assignments() {
            if !a.enabled || a.delegation != crate::rbac::Delegation::Regular {
                continue;
            }
            if matches!(a.assignee, AssigneeRef::Policy(_)) && !a.role.is_end_user() {
                continue;
            }
            if !rbac.covers(snap, &a.assignee, account) {
                continue;
            }
            role_types.insert(a.role.role_type.to_owned());
            for e in a.role.all_entries() {
                entries.push(CtxEntry {
                    name: format!("{}\\{}", e.snapin, e.cmdlet).to_ascii_lowercase(),
                    params: e.params.split(',').filter(|p| !p.is_empty()).map(str::to_ascii_lowercase).collect(),
                    scopes: a.scopes,
                });
            }
        }
        let identity = snap.account(account).map(|a| a.address.clone()).unwrap_or_default();
        RbacContext { account, identity, facts: Facts::of_account(snap, account), role_types, entries, named: BTreeMap::new() }
    }

    /// Registers a named query word (`RbacQuery.RegisterQueryProcessor`; ECP registers its feature words this way). The
    /// `!name` form is derived.
    pub fn with_named(mut self, name: &str, f: impl Fn(&RbacContext) -> Option<bool> + Send + Sync + 'static) -> RbacContext {
        self.named.insert(name.to_owned(), Arc::new(f));
        self
    }

    /// The user has no enabled role assignment at all: Exchange refuses the runspace (`CmdletAccessDeniedException`,
    /// `NoRoleAssignmentsFound`) and ECP shows the `noroles` page.
    pub fn is_empty(&self) -> bool {
        self.role_types.is_empty()
    }

    pub fn has_role_of_type(&self, role_type: &str) -> bool {
        self.role_types.contains(role_type)
    }

    pub fn has_admin_roles(&self) -> bool {
        self.role_types.iter().any(|t| is_admin_role_type(t))
    }

    pub fn role_types(&self) -> impl Iterator<Item = &str> {
        self.role_types.iter().map(String::as_str)
    }

    fn params_ok(merged: &BTreeSet<&str>, params: &[String]) -> bool {
        params.iter().all(|p| {
            let p = p.to_ascii_lowercase();
            COMMON.contains(&p.as_str()) || merged.contains(p.as_str())
        })
    }

    pub fn is_cmdlet_allowed_in_scope(&self, qualified: &str, params: &[String], req: &Requested) -> bool {
        let want = qualified.to_ascii_lowercase();
        let ok: Vec<&CtxEntry> = self.entries.iter().filter(|e| e.name == want && scopes_match(&e.scopes, req)).collect();
        if ok.is_empty() {
            return false;
        }
        if params.is_empty() {
            return true;
        }
        let merged: BTreeSet<&str> = ok.iter().flat_map(|e| e.params.iter().map(String::as_str)).collect();
        Self::params_ok(&merged, params)
    }

    /// The scopes of the assignments that allow the cmdlet with these parameters (empty: not allowed). Used to decide whether
    /// a user may run a cmdlet on everybody or only on himself.
    pub fn cmdlet_scopes(&self, qualified: &str, params: &[String]) -> Vec<Scopes> {
        let want = qualified.to_ascii_lowercase();
        let own: Vec<&CtxEntry> = self.entries.iter().filter(|e| e.name == want).collect();
        let merged: BTreeSet<&str> = own.iter().flat_map(|e| e.params.iter().map(String::as_str)).collect();
        if own.is_empty() || !Self::params_ok(&merged, params) {
            return Vec::new();
        }
        own.iter().map(|e| e.scopes).collect()
    }

    /// For each parameter given, the scopes of the entries that grant it (one list of all entries when none is given). An object is
    /// writable when each list has a scope that holds it: the scope of one role never carries a parameter only another one grants.
    pub fn parameter_scopes(&self, qualified: &str, params: &[String]) -> Vec<Vec<Scopes>> {
        let want = qualified.to_ascii_lowercase();
        let own: Vec<&CtxEntry> = self.entries.iter().filter(|e| e.name == want).collect();
        let mut lists: Vec<Vec<Scopes>> = params
            .iter()
            .map(|p| {
                let p = p.to_ascii_lowercase();
                own.iter().filter(|e| e.params.iter().any(|x| x.eq_ignore_ascii_case(&p))).map(|e| e.scopes).collect::<Vec<_>>()
            })
            // a parameter no entry names is a common one (`params_ok` refused the others)
            .filter(|l| !l.is_empty())
            .collect();
        if lists.is_empty() {
            lists.push(own.iter().map(|e| e.scopes).collect());
        }
        lists
    }

    /// `RbacQuery.TryIsInRole` of one word: `Ok(None)` is the unknown of a processor that cannot tell.
    pub fn try_is_in_role(&self, query: &str) -> Result<Option<bool>, QueryError> {
        if query.is_empty() {
            return Err(QueryError("Value cannot be null. Parameter name: rbacQuery".into()));
        }
        if let Some(v) = self.well_known(query) {
            return Ok(v);
        }
        if let Some(rest) = query.strip_prefix('!')
            && let Some(v) = self.well_known(rest)
        {
            return Ok(v.map(|b| !b));
        }
        if let Some(f) = self.named.get(query) {
            return Ok(f(self));
        }
        if let Some(rest) = query.strip_prefix('!')
            && let Some(f) = self.named.get(rest)
        {
            return Ok(f(self).map(|b| !b));
        }
        match parse_cmdlet_query(query) {
            Some(c) => Ok(Some(self.is_cmdlet_allowed_in_scope(&c.qualified(), &c.params, &c.requested_scopes()))),
            None => Err(QueryError(invalid_query_message(query))),
        }
    }

    /// `RbacQuery.IsInRole`: the unknown is false.
    pub fn is_in_query(&self, query: &str) -> Result<bool, QueryError> {
        Ok(self.try_is_in_role(query)? == Some(true))
    }

    /// `RbacPrincipal.IsInRole(role)`: the words joined by `+` must all hold. An empty string is an error.
    pub fn is_in_role(&self, role: &str) -> Result<bool, QueryError> {
        if role.is_empty() {
            return Err(QueryError("Value cannot be null. Parameter name: role".into()));
        }
        let mut flag = false;
        for part in role.split('+').filter(|p| !p.is_empty()) {
            flag = self.is_in_query(part)?;
            if !flag {
                break;
            }
        }
        Ok(flag)
    }

    /// ASP.NET `roles="a,b"` (web.config `authorization`, `Web.sitemap`, control `Roles`): any of the comma separated roles,
    /// each an [`Self::is_in_role`] string. Errors count as no.
    pub fn is_in_any_role(&self, roles: &str) -> bool {
        roles.split(',').map(str::trim).filter(|r| !r.is_empty()).any(|r| self.is_in_role(r).unwrap_or(false))
    }

    /// Default deny: an invalid query is not granted.
    pub fn allows(&self, role: &str) -> bool {
        self.is_in_role(role).unwrap_or(false)
    }

    /// The well-known words. `None`: not a well-known word. `Some(None)`: a processor that cannot tell.
    fn well_known(&self, name: &str) -> Option<Option<bool>> {
        let f = &self.facts;
        let b = |v: bool| Some(Some(v));
        match name {
            "*" | "Enterprise" | "MailboxFullAccess" | "OrgMgmControlPanel" => b(true),
            // data center, tenants, hosting, partners, consumer mailboxes, Forefront: none of it exists on premises
            "LiveID" | "Hosted" | "MultiTenant" | "Dedicated" | "Partner" | "DelegatedAdmin" | "ByoidAdmin" | "Consumer" | "BposUser"
            | "FFO" | "FFODatacenter" | "EOPStandardOnly" | "EOPPremium" | "EOPPremiumPlus" | "FFOMigrationInProgress" | "IsPilotMode"
            | "IsGallatin" | "Impersonated" | "SkipToUAndParentalControlCheck" | "IsLicensingEnforced" | "IE" => b(false),
            "Admin" => b(self.has_admin_roles()),
            "OWA" => b(f.owa_enabled),
            "ActiveSync" => b(f.active_sync_enabled),
            "Outlook" => b(f.mapi_enabled),
            "UM" => b(f.um_enabled),
            "UMConfigured" | "CallAnsweringRulesEnabled" | "SkypeBusinessVoiceEnabled" | "MachineToPersonTextingOnly" => b(false),
            "ExternalReplies" => b(f.external_oof),
            "Resource" => b(f.resource),
            "RetentionPolicy" => b(f.has_retention_policy),
            "Mailbox" | "LogonUserMailbox" => b(f.recipient_type == Some("UserMailbox")),
            "LogonMailUser" => b(f.recipient_type == Some("MailUser")),
            "EndUserExperience" | "PublishingEnabled" => b(false),
            // the quarantine admin words list role types in a data blob not read yet (TODO(live)): nobody
            "QuarantineReleaseAdmin" | "QuarantinePreviewAdmin" | "QuarantineViewAdmin" => b(false),
            // OWA mailbox policy: the defaults of the default policy, checked on the lab (`OwaSegmentationQueryProcessor`)
            "Rules" | "Signatures" | "SpellChecker" | "Calendar" | "RemindersAndNotifications" | "GlobalAddressList" | "Contacts"
            | "OWALight" | "ChangePassword" | "SMime" | "UMIntegration" | "TextMessaging" | "JunkEmail" | "SetPhotoEnabled" | "MobileDevices"
            | "InterestingCalendarsPolicyEnabled" | "FacebookEnabled" | "LinkedInEnabled" | "WacExternalServicesEnabled"
            | "ReportJunkEmailEnabled" | "GroupCreationEnabled" | "ThemesEnabled" | "FreCardsEnabled" => b(true),
            "WeatherPolicyEnabled" | "LocalEventsPolicyEnabled" | "WacOMEXEnabled" | "OnSendAddinsEnabled" => b(false),
            // organization configuration defaults (checked on the lab)
            "IsLinkPreviewEnabled" | "IsAsyncSendEnabled" => b(true),
            "IsLeanPopoutEnabled" => b(false),
            // OWA server variants (flighting): not modelled
            "WeatherEnabled" | "LocalEventsEnabled" | "InterestingCalendarsEnabled" | "ContentSubmissionEnabled"
            | "AttachmentPreferencesEnabled" | "XOWASeparateSafeLists" | "ConnectedCalendarsEnabled" | "EventsFromEmailEnabled"
            | "FlightAndScriptVersionOptionEnabled" | "AutoOnlineMeetingEnabled" | "ConversationalSchedulingEnabled" | "AgendaMailEnabled" => {
                b(false)
            }
            t if ROLE_TYPE_NAMES.contains(&t) => b(self.has_role_of_type(t)),
            _ => None,
        }
    }
}

/// `ExchangeRoleAssignment.AllPresentScopesMatch`.
fn scopes_match(have: &Scopes, req: &Requested) -> bool {
    req.recipient_read.is_smaller_or_equal(have.recipient_read)
        && req.config_read.is_smaller_or_equal(have.config_read)
        && (req.recipient_write.is_empty() || req.recipient_write.iter().any(|w| w.is_smaller_or_equal(have.recipient_write)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(s: &str) -> CmdletQuery {
        parse_cmdlet_query(s).unwrap_or_else(|| panic!("{s} should parse"))
    }

    // The examples of RbacQuery.txt.
    #[test]
    fn grammar_examples_of_the_regex_file() {
        let c = q("Microsoft.Exchange.Management.PowerShell.E2010\\move-mailbox?Identity&TargetDatabase@R:Organization&W:Self|MyDirectReports&C:OrganizationConfig&S:ServerScope");
        assert_eq!(c.snapin, "Microsoft.Exchange.Management.PowerShell.E2010");
        assert_eq!(c.cmdlet, "move-mailbox");
        assert_eq!(c.params, ["Identity", "TargetDatabase"]);
        assert_eq!(c.read, "Organization");
        assert_eq!(c.write, ["Self", "MyDirectReports"]);
        assert_eq!((c.config.as_str(), c.server), ("OrganizationConfig", true));
        assert_eq!(q("move-mailbox").snapin, DEFAULT_SNAPIN);
        assert_eq!(q("move-mailbox?Identity").params, ["Identity"]);
        assert_eq!(q("move-mailbox?Identity&TargetDatabase").params, ["Identity", "TargetDatabase"]);
        let c = q("move-mailbox@R:Organization&W:Self");
        assert_eq!((c.read.as_str(), c.params.len()), ("Organization", 0));
        assert_eq!(c.write, ["Self"]);
        let c = q("set-ExchangeServer?Identity&ErrorReportingEnabled@S:ServerScope");
        assert!(c.server && c.params == ["Identity", "ErrorReportingEnabled"]);
        assert_eq!(q("customSnapIn\\custom-cmdlet").snapin, "customSnapIn");
        assert_eq!(q("customSnapIn\\custom-cmdlet").cmdlet, "custom-cmdlet");
    }

    #[test]
    fn grammar_variants_and_rejections() {
        assert_eq!(q("Get-Mailbox%Identity").params, ["Identity"]);
        assert_eq!(q("Get-Mailbox|Identity").params, ["Identity"]);
        assert_eq!(q("Get-Mailbox@R:Self").read, "Self");
        assert_eq!(q("Get-Mailbox@W:Organization|Self").write, ["Organization", "Self"]);
        assert_eq!(q("Get-Mailbox@C:OrganizationConfig").config, "OrganizationConfig");
        assert!(q("Get-Mailbox@S:ServerScope").server);
        assert_eq!(q("Get-Mailbox?A@R:OU&C:OrganizationConfig").read, "OU");
        assert_eq!(q("Get-Mailbox?ResultSize&Filter@R:Organization").params, ["ResultSize", "Filter"]);
        for bad in [
            "Mailbox", "Get-", "-Mailbox", "Get-Mailbox@", "Get-Mailbox@X:Self", "Get-Mailbox@R:", "Get-Mailbox@R:self", "Get-Mailbox@r:Self",
            "Get-Mailbox@W:Self&R:Self", "Get-Mailbox@R:Self&&W:Self", "Get-Mailbox@R:SelfX", "Get-Mailbox@C:Org", "Get-Mailbox?",
            "Get-Mailbox?A&", "Get-Mailbox@R:Self&", "Get-Mailbox@S:ServerScope&R:Self", "Get Mailbox", "a\\b", "!Get-Mailbox",
            "Get-Mailbox,Set-Mailbox",
        ] {
            assert!(parse_cmdlet_query(bad).is_none(), "{bad} must not parse");
        }
        assert!(parse_cmdlet_query("Get-Mailbox\n").is_some(), "`$` matches before a final newline");
    }

    #[test]
    fn write_organization_becomes_none_and_read_does_not() {
        let r = q("Get-X@R:Organization&W:Organization").requested_scopes();
        assert_eq!(r.recipient_read, ScopeType::Organization);
        assert_eq!(r.recipient_write, [ScopeType::None]);
        assert_eq!(q("Get-X@W:Self").requested_scopes().recipient_write, [ScopeType::Self_]);
        assert_eq!(q("Get-X@C:OrganizationConfig").requested_scopes().config_read, ScopeType::OrganizationConfig);
        let r = q("Get-X").requested_scopes();
        assert_eq!((r.recipient_read, r.config_read, r.recipient_write.len()), (ScopeType::None, ScopeType::None, 0));
    }

    #[test]
    fn scope_order_matches_rbacscope() {
        use ScopeType::*;
        assert!(Self_.is_smaller(Organization) && Self_.is_smaller(MyGAL) && !Self_.is_smaller(Self_));
        assert!(MyGAL.is_smaller(Organization) && !MyGAL.is_smaller(Self_));
        assert!(OU.is_smaller(Organization) && !OU.is_smaller(MyGAL));
        assert!(!Organization.is_smaller(Self_) && !OrganizationConfig.is_smaller(Organization));
        assert!(None.is_smaller(Self_) && !None.is_smaller(None) && None.is_smaller_or_equal(None));
        assert!(CustomConfigScope.is_smaller(OrganizationConfig));
        assert!(Organization.is_smaller_or_equal(Organization));
    }

    fn ctx(types: &[&str], entries: Vec<(&str, &str, Scopes)>) -> RbacContext {
        RbacContext {
            account: 1,
            identity: "x".into(),
            facts: Facts { recipient_type: Some("UserMailbox"), owa_enabled: true, ..Facts::default() },
            role_types: types.iter().map(|s| (*s).to_owned()).collect(),
            entries: entries
                .into_iter()
                .map(|(n, p, s)| CtxEntry {
                    name: format!("{DEFAULT_SNAPIN}\\{n}").to_ascii_lowercase(),
                    params: p.split(',').filter(|x| !x.is_empty()).map(str::to_ascii_lowercase).collect(),
                    scopes: s,
                })
                .collect(),
            named: BTreeMap::new(),
        }
    }

    const ORG: Scopes = Scopes {
        recipient_read: ScopeType::Organization,
        recipient_write: ScopeType::Organization,
        config_read: ScopeType::OrganizationConfig,
        config_write: ScopeType::OrganizationConfig,
    };
    const SELF: Scopes = Scopes {
        recipient_read: ScopeType::Self_,
        recipient_write: ScopeType::Self_,
        config_read: ScopeType::OrganizationConfig,
        config_write: ScopeType::OrganizationConfig,
    };
    const VIEW: Scopes = Scopes {
        recipient_read: ScopeType::Organization,
        recipient_write: ScopeType::None,
        config_read: ScopeType::OrganizationConfig,
        config_write: ScopeType::None,
    };

    #[test]
    fn well_known_words_and_their_not_forms() {
        let c = ctx(&["MyBaseOptions"], vec![]);
        assert_eq!(c.try_is_in_role("*").unwrap(), Some(true));
        assert_eq!(c.try_is_in_role("Enterprise").unwrap(), Some(true));
        assert_eq!(c.try_is_in_role("!Enterprise").unwrap(), Some(false));
        assert_eq!(c.try_is_in_role("LiveID").unwrap(), Some(false));
        assert_eq!(c.try_is_in_role("!LiveID").unwrap(), Some(true));
        assert!(c.is_in_query("MyBaseOptions").unwrap());
        assert!(!c.is_in_query("!MyBaseOptions").unwrap());
        assert!(!c.is_in_query("OrganizationManagement").unwrap());
        assert!(c.is_in_query("!OrganizationManagement").unwrap());
        // the words are an ordinal dictionary: `mybaseoptions` is no word, and no cmdlet either
        assert!(c.is_in_query("mybaseoptions").is_err());
        assert!(!c.is_in_query("Admin").unwrap());
        assert!(c.is_in_query("Mailbox").unwrap() && c.is_in_query("OWA").unwrap());
    }

    #[test]
    fn invalid_queries_are_errors_and_default_to_false() {
        let c = ctx(&[], vec![]);
        for bad in ["Nonsense", "!Nonsense", "Get Mailbox", "Get-Mailbox@Bad"] {
            assert_eq!(c.is_in_query(bad).unwrap_err().0, invalid_query_message(bad), "{bad}");
            assert!(!c.allows(bad));
        }
        assert!(c.is_in_role("").is_err());
    }

    #[test]
    fn plus_is_and_comma_is_any() {
        let c = ctx(&["MyBaseOptions"], vec![]);
        assert!(c.is_in_role("MyBaseOptions+Enterprise").unwrap());
        assert!(!c.is_in_role("MyBaseOptions+LiveID").unwrap());
        assert!(!c.is_in_role("OrganizationManagement+Enterprise").unwrap());
        assert!(c.is_in_role("MyBaseOptions++Enterprise").unwrap(), "empty parts are dropped");
        assert!(c.is_in_any_role("MyTeamMailboxes,MyBaseOptions,Admin"));
        assert!(!c.is_in_any_role("MyTeamMailboxes,Admin"));
        assert!(c.is_in_any_role("Admin, MyBaseOptions+Enterprise"));
        assert!(!c.is_in_any_role("Nonsense"));
        assert!(!c.is_in_role("LiveID+Nonsense").unwrap(), "a false part stops before a later invalid one");
    }

    #[test]
    fn tri_state_not_and_unknown() {
        let c = ctx(&[], vec![]).with_named("Maybe", |_| None).with_named("Yes", |_| Some(true));
        assert_eq!(c.try_is_in_role("Maybe").unwrap(), None);
        assert_eq!(c.try_is_in_role("!Maybe").unwrap(), None);
        assert!(!c.is_in_query("Maybe").unwrap() && !c.is_in_query("!Maybe").unwrap(), "unknown is neither");
        assert!(c.is_in_query("Yes").unwrap() && !c.is_in_query("!Yes").unwrap());
        let c = c.with_named("Enterprise", |_| Some(false));
        assert!(c.is_in_query("Enterprise").unwrap(), "a registered word does not shadow a well-known one");
    }

    #[test]
    fn cmdlet_queries_check_entries_params_and_scopes() {
        let c = ctx(
            &["MailRecipients"],
            vec![("Get-Mailbox", "Identity,ResultSize,Filter", ORG), ("Set-Mailbox", "Identity,DisplayName", ORG), ("Get-User", "Identity", VIEW)],
        );
        assert!(c.is_in_query("Get-Mailbox").unwrap());
        assert!(c.is_in_query("get-mailbox").unwrap(), "cmdlet names are case insensitive");
        assert!(c.is_in_query("Microsoft.Exchange.Management.PowerShell.E2010\\Get-Mailbox").unwrap());
        assert!(!c.is_in_query("Get-Contact").unwrap(), "a cmdlet no role has");
        assert!(c.is_in_query("Get-Mailbox?ResultSize&Filter@R:Organization").unwrap());
        assert!(!c.is_in_query("Get-Mailbox?ResultSize&Anr").unwrap(), "a parameter the entries lack");
        assert!(c.is_in_query("Set-Mailbox?Identity&Confirm&WhatIf").unwrap(), "common parameters are always there");
        assert!(c.is_in_query("Set-Mailbox@W:Organization").unwrap());
        assert!(c.is_in_query("Set-Mailbox@R:Organization&W:Self").unwrap(), "organization covers self");
        assert!(c.is_in_query("Get-User@R:Organization").unwrap());
        assert!(c.is_in_query("Get-User@W:Organization").unwrap(), "W:Organization is read as None, which equals a None write scope");
        assert!(!c.is_in_query("Get-User@W:Self").unwrap());
        assert!(c.is_in_query("Get-User@C:OrganizationConfig").unwrap());
    }

    #[test]
    fn self_scoped_assignment_does_not_satisfy_organization() {
        let c = ctx(&["MyBaseOptions"], vec![("Get-Mailbox", "Identity", SELF), ("Set-Mailbox", "Identity,DisplayName", SELF)]);
        assert!(c.is_in_query("Get-Mailbox@R:Self").unwrap());
        assert!(!c.is_in_query("Get-Mailbox@R:Organization").unwrap());
        assert!(c.is_in_query("Set-Mailbox@W:Self").unwrap());
        assert!(c.is_in_query("Set-Mailbox@W:Organization").unwrap(), "W:Organization is read as None: every write scope satisfies it");
        assert!(!c.is_in_query("Set-Mailbox@W:MyGAL").unwrap(), "my GAL is wider than self");
    }

    #[test]
    fn entries_merge_their_parameters_only_within_matching_scopes() {
        let c = ctx(&[], vec![("Set-Mailbox", "Identity", ORG), ("Set-Mailbox", "DisplayName", ORG), ("Set-Mailbox", "Name", SELF)]);
        assert!(c.is_in_query("Set-Mailbox?Identity&DisplayName@W:Organization").unwrap());
        assert!(!c.is_in_query("Set-Mailbox?Name@R:Organization").unwrap(), "Name is only in the self scoped entry");
        assert!(c.is_in_query("Set-Mailbox?Name@R:Self").unwrap());
    }
}
