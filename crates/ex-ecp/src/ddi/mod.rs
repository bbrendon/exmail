//! The DDI engine (`/ecp/DDI/DDIService.svc`): the operator's `DDI/*.xaml` files read at run time, an interpreter for their
//! expressions and activities, and the 11 methods of `IDDIService`. Trace: `analysis/101-ecp-ddi-trace.md`.

pub mod async_work;
pub mod connector_fns;
pub mod expr;
mod server_fns;
pub mod group_helpers;
pub mod helpers;
pub mod service;
pub mod validators;
pub mod value;
pub mod workflow;
pub mod xaml;

use std::collections::HashMap;
use axum::response::Response;
use ex_directory::rbac_query::RbacContext;
use ex_directory::shell::invoke::{ErrorCategory, Typed, invoke_as};
use ex_directory::shell::{Env, Value};
use ex_http::AppState;
use workflow::{BoxFut, CmdletFailure, CmdletOutput, Host};

/// `(table, key)` of the control panel's resources: `Strings`, `EnumStrings`.
type Strings = std::sync::Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;

/// The caller, as the cmdlets and the expressions see him.
pub struct LiveHost {
    pub(crate) state: AppState,
    env: Env,
    pub(crate) rbac: RbacContext,
    user: (String, String),
    strings: Option<Strings>,
    /// The canary of the request (`HttpContext.Request.Cookies[canaryName]`), for the URLs a service writes for downloads.
    canary: String,
}

impl LiveHost {
    /// Builds the runspace of the account: `Env` like `ex-server` builds it, the role set of the account.
    pub async fn new(state: &AppState, account: &ex_store::Account) -> Result<LiveHost, String> {
        let env = Env {
            hostname: state.config.hostname.clone(),
            domains: state.config.domains.clone(),
            hash_password: Box::new(ex_auth::hash_password),
            nt_hash: Box::new(ex_auth::nt_hash),
            data_dir: state.config.data_dir.clone(),
            devices: Some(std::sync::Arc::new(ex_eas::EasDevices::new(state.config.data_dir.clone()).with_state(state.clone()))),
            // the mailbox rules of the user (`Get-InboxRule` of the Inbox rules page), the store OWA's rules actions use
            inbox_rules: Some(std::sync::Arc::new(ex_owa::ShellInboxRules::new(state.clone()))),
            dkim: Some(std::sync::Arc::new(ex_smtp::dkim::ShellDkim::new(state.config.dns.clone()))),
            certificates: None,
        };
        let dir = ex_directory::Directory::with_options(state.store.clone(), ex_directory::Options { poll_interval: std::time::Duration::ZERO });
        let snap = dir.snapshot().await.map_err(|e| e.to_string())?;
        let rbac = ex_directory::rbac_model::Rbac::load(&state.store).await.map_err(|e| e.to_string())?;
        let mut rbac = RbacContext::load(&rbac, &snap, account.id);
        rbac.facts.apply_switches(&ex_directory::casmailbox::load(&state.store, account.id).await.map_err(|e| e.to_string())?);
        rbac.facts.has_retention_policy = crate::has_retention_policy(&state.store, account.id).await.map_err(|e| e.to_string())?;
        Ok(LiveHost { state: state.clone(), env, rbac, user: (account.primary_address.clone(), account.display_name.clone()), strings: None, canary: String::new() })
    }

    /// The mailbox rule store of the runspace (`Env.inbox_rules`).
    pub(crate) fn inbox_rules(&self) -> Option<&std::sync::Arc<dyn ex_directory::shell::InboxRules>> {
        self.env.inbox_rules.as_ref()
    }

    /// The date format of the executing user (`EacRbacPrincipal.DateFormat`, the regional settings of the mailbox).
    pub async fn date_format(&self) -> String {
        let Ok(account) = self.state.store.account(self.rbac.account).await else {
            return "M/d/yyyy".to_owned();
        };
        let prefs = crate::services::prefs::user_preferences(&self.state, &account).await.and_then(|j| serde_json::from_str::<serde_json::Value>(&j).ok());
        prefs.and_then(|p| p.get("DateFormat").and_then(|d| d.as_str().map(str::to_owned))).unwrap_or_else(|| "M/d/yyyy".to_owned())
    }

    /// `ADObjectId.ObjectGuid` of the executing user (`Identity.FromExecutingUserId` of the typed services).
    pub async fn executing_guid(&self) -> Option<String> {
        let dir = ex_directory::Directory::with_options(self.state.store.clone(), ex_directory::Options { poll_interval: std::time::Duration::ZERO });
        let snap = dir.snapshot().await.ok()?;
        Some(snap.object_guid(ex_directory::Target::Account(self.rbac.account)).to_string())
    }

    /// The formats and time zone the list columns show dates in (`EcpDateTimeHelper.UtcToUserDateTimeString`).
    pub(crate) async fn user_time(&self) -> Option<crate::userfmt::UserTime> {
        let account = self.state.store.account(self.rbac.account).await.ok()?;
        Some(crate::userfmt::UserTime::of(&self.state, &account).await)
    }

    /// The time zone of the executing user's mailbox (`MailboxRegionalConfiguration.TimeZone`), a Windows key name.
    pub async fn time_zone(&self) -> Option<String> {
        let account = self.state.store.account(self.rbac.account).await.ok()?;
        ex_owa::load_regional(&self.state, &account).await.time_zone
    }

    /// A string of another resource table (`OwaOptionStrings`...), for the typed services' own error texts.
    pub fn table_string(&self, table: &str, name: &str) -> Option<String> {
        self.strings.as_ref().and_then(|f| f(table, name))
    }

    /// The string table of the control panel (`Strings.<Name>`), supplied by `ex_ecp::resources`.
    pub fn with_strings(mut self, f: Strings) -> LiveHost {
        self.strings = Some(f);
        self
    }

    /// The canary cookie of the request (`CanaryExtensions.AppendDownloadCanary`).
    pub fn with_canary(mut self, canary: &str) -> LiveHost {
        self.canary = canary.to_owned();
        self
    }

    pub fn canary(&self) -> &str {
        &self.canary
    }

    /// A text of one of the control panel's resource tables (`Strings`, `ClientStrings`, `OwaOptionStrings`, `EnumStrings`).
    pub fn text_in(&self, table: &str, key: &str) -> Option<String> {
        self.strings.as_ref().and_then(|f| f(table, key))
    }

    /// The GUID of a role assignment policy (`ADObjectId.ObjectGuid` of `Mailbox.RoleAssignmentPolicy`).
    pub async fn role_assignment_policy_guid(&self, name: &str) -> Option<String> {
        let rbac = ex_directory::rbac_model::Rbac::load(&self.state.store).await.ok()?;
        rbac.policies().into_iter().find(|p| p.name.eq_ignore_ascii_case(name)).map(|p| p.guid)
    }

    /// The GUID of a retention policy (`ADObjectId.ObjectGuid` of `Mailbox.RetentionPolicy`).
    pub async fn retention_policy_guid(&self, name: &str) -> Option<String> {
        ex_directory::retention::load_policies(&self.state.store).await.ok()?.into_iter().find(|p| p.name.eq_ignore_ascii_case(name)).map(|p| p.guid)
    }

    /// `RecipientObjectResolver.ResolveObjects`: the directory reads the objects a user's own object links to (manager, direct reports) with
    /// the service's rights, not the caller's scope (lab: a user with the `Self` scope sees both). Only what the resolver row shows leaves.
    pub async fn resolve_recipient(&self, identity: &str) -> Option<workflow::Obj> {
        let inv = ex_directory::shell::invoke::invoke(&self.state.store, &self.env, "Get-Recipient", &[("Identity", Value::Str(identity.to_owned()))]).await.ok()?;
        inv.objects.first().map(|o| o.props.iter().map(|(n, t)| (n.clone(), typed(t))).collect())
    }
}

impl expr::ExprHost for LiveHost {
    fn is_in_role(&self, role: &str) -> bool {
        self.rbac.is_in_role(role).unwrap_or(false)
    }
    fn string(&self, name: &str) -> Option<String> {
        self.strings.as_ref().and_then(|f| f("Strings", name))
    }
    fn directory_string(&self, name: &str) -> Option<String> {
        self.strings.as_ref().and_then(|f| f("Directory", name))
    }
    // Each flag name of the value (`A, B`) is looked up in `EnumStrings`
    // and the texts are joined with ", "; a name the table lacks gives an empty text (`EcpEventLogConstants.Tuple_LocStringMissing`).
    // exmail has no enum types: a value of an enum that Exchange takes from another assembly's strings stays its raw name.
    fn enum_text(&self, value: &str) -> String {
        let Some(f) = self.strings.as_ref() else { return value.to_owned() };
        let parts: Vec<&str> = value.split(',').map(str::trim).collect();
        // a `RecipientTypeDetails` name is a key of its own (`LocDescription` of the enum value)
        let text = |p: &str| f("EnumStrings", p).or_else(|| group_helpers::recipient_type_details_loc_key(p).and_then(|k| f("EnumStrings", k)));
        if parts.iter().all(|p| text(p).is_none()) {
            return value.to_owned();
        }
        parts.iter().map(|p| text(p).unwrap_or_default()).collect::<Vec<_>>().join(", ")
    }
    fn executing_user(&self) -> (String, String) {
        self.user.clone()
    }
}

/// `Cannot bind parameter 'P' to the target. Exception setting "P": "text"` (a property setter of the cmdlet's object refused the value):
/// the control panel reports the inner exception's text for the property (lab `SetObject` of `MobileDeviceMailboxPolicyService`,
/// `The property, (99), is out of range. The valid range is from 4 to 16.`).
fn setting_error_message(m: &str) -> Option<(String, String)> {
    // `Cannot process argument transformation on parameter 'P'. Cannot convert value "V" to type "T". Error: "inner"`: the argument
    // converter's own exception text (lab: `Unable to match the identifier name Bogus ...`, `Input string was not in a correct format.`);
    // .NET's line breaks are CR LF.
    if let Some(rest) = m.strip_prefix("Cannot process argument transformation on parameter '")
        && let Some((param, rest)) = rest.split_once("'. ")
        && let Some((_, inner)) = rest.split_once(". Error: \"")
        && let Some(inner) = inner.strip_suffix('"')
    {
        return Some((param.to_owned(), inner.replace("\r\n", "\n").replace('\n', "\r\n")));
    }
    let rest = m.strip_prefix("Cannot bind parameter '")?;
    let (param, rest) = rest.split_once("' to the target. Exception setting \"")?;
    let (_, inner) = rest.split_once("\": \"")?;
    Some((param.to_owned(), inner.strip_suffix('"')?.to_owned()))
}

/// The properties of one output object as DDI values. `DateTime` properties of a policy are sent in the user's short date and time
/// (`DDIHelper`'s `DateTime` serialisation: the lab sends `12/5/2026 1:40 AM`, no seconds), in the time zone of the executing user's
/// mailbox (`MailboxRegionalConfiguration.TimeZone`; `EcpDateTimeHelper.ToUserExDateTime`), UTC without one.
fn cmdlet_object(cmdlet: &str, o: &ex_directory::shell::invoke::Object, policies: &[ex_directory::mobilepolicy::Policy], guids: &HashMap<String, String>, user: Option<&crate::userfmt::UserTime>) -> workflow::Obj {
    if cmdlet.eq_ignore_ascii_case("Get-UserPrincipalNamesSuffix")
        && let Some((_, t)) = o.props.iter().find(|(n, _)| n == "UPNDomainName")
    {
        return vec![(workflow::SCALAR.to_owned(), typed(t))];
    }
    let policy = cmdlet.eq_ignore_ascii_case("Get-MobileDeviceMailboxPolicy");
    let text = |name: &str| o.props.iter().find_map(|(n, t)| match t {
        Typed::Str(s) if n == name => Some(s.as_str()),
        _ => None,
    });
    o.props
        .iter()
        .map(|(n, t)| {
            if n == "ActiveSyncMailboxPolicy"
                && cmdlet.eq_ignore_ascii_case("Get-CASMailbox")
                && let Typed::Str(name) = t
                && let Some(p) = policies.iter().find(|p| p.name.eq_ignore_ascii_case(name))
            {
                return (n.clone(), value::V::Id { raw: p.guid.clone(), display: p.name.clone() });
            }
            if n == "Identity"
                && cmdlet.eq_ignore_ascii_case("Get-CASMailbox")
                && let Some(address) = text("PrimarySmtpAddress")
                && let Some(guid) = guids.get(&address.to_ascii_lowercase())
            {
                let display = text("DisplayName").unwrap_or_default().to_owned();
                return (n.clone(), value::V::Id { raw: guid.clone(), display });
            }
            let v = typed(t);
            match v {
                // The DDI answer writes a `DateTime` in the user's formats and time zone (lab: a public folder's
                // `LastModificationTime` is `12/24/2026 3:19 AM`).
                value::V::Str(ref s) if policy && matches!(n.as_str(), "WhenChangedUTC" | "WhenCreatedUTC")
                    || n == "LastModificationTime" && cmdlet.eq_ignore_ascii_case("Get-PublicFolderStatistics") =>
                {
                    (n.clone(), user.and_then(|u| u.show(s)).map_or(v.clone(), value::V::Str))
                }
                _ => (n.clone(), v),
            }
        })
        .collect()
}

fn typed(t: &Typed) -> value::V {
    value::V::from_typed(t)
}

impl Host for LiveHost {
    fn adjust_params(&self, cmdlet: &str, params: &mut Vec<(String, Value)>) -> Result<(), ()> {
        if cmdlet.eq_ignore_ascii_case("New-SendConnector") || cmdlet.eq_ignore_ascii_case("Set-SendConnector") {
            let this = |s: &String| ex_directory::shell::is_this_server(&self.env.hostname, s);
            params.retain(|(n, v)| {
                let only_this = match v {
                    Value::Str(s) => this(s),
                    Value::List(l) => !l.is_empty() && l.iter().all(this),
                    _ => false,
                };
                !(only_this && n.eq_ignore_ascii_case("SourceTransportServers"))
            });
        }
        workflow::connectors::refuse_unsupported(cmdlet, params)
    }

    fn recipient_sid<'a>(&'a self, guid: &'a str) -> BoxFut<'a, Option<String>> {
        Box::pin(async move {
            let found = self.resolve_recipient(guid).await?;
            let address = found.iter().find(|(n, _)| n == "PrimarySmtpAddress").map(|(_, v)| v.to_text())?;
            let id = self.state.store.account_by_address(&address).await.ok()??.id;
            let synced = self.state.store.attrs(id).await.ok()?.into_iter().find(|a| a.name == ex_store::attrs::OBJECT_SID).map(|a| a.value);
            Some(synced.unwrap_or_else(|| ex_http::backend_cookie::sid(&self.state.config.hostname, id)))
        })
    }

    // the same name the permission cmdlets show a user under (`CONTOSO\\alias`)
    fn netbios_domain(&self) -> String {
        self.env.default_domain().split('.').next().unwrap_or_default().to_uppercase()
    }

    fn user_date_time(&self, utc: String) -> BoxFut<'_, Option<String>> {
        Box::pin(async move { self.user_time().await.and_then(|u| u.show(&utc)) })
    }

    /// The empty objects of the data types DDI files create: the property values of the type's parameterless constructor.
    fn default_object(&self, type_name: &str) -> workflow::Obj {
        match type_name {
            // `AcceptedDomain.DomainType` is a bit field of `AcceptedDomainFlags`; zero is `Authoritative`.
            "AcceptedDomain" => vec![("DomainType".to_owned(), value::V::Str("Authoritative".to_owned()))],
            t => workflow::connectors::default_object(t).unwrap_or_default(),
        }
    }

    fn run<'a>(&'a self, cmdlet: &'a str, params: Vec<(String, Value)>) -> BoxFut<'a, Result<CmdletOutput, CmdletFailure>> {
        Box::pin(async move {
            // `-Properties` only narrows what Exchange asks the directory for; exmail's recipient cmdlets always answer every property.
            let p: Vec<(&str, Value)> = params
                .iter()
                .filter(|(n, _)| !(n.eq_ignore_ascii_case("Properties") && matches!(cmdlet.to_ascii_lowercase().as_str(), "get-mailbox" | "get-user")))
                .map(|(n, v)| (n.as_str(), v.clone()))
                .collect();
            match invoke_as(&self.state.store, &self.env, &self.rbac, cmdlet, &p).await {
                Ok(inv) => Ok(CmdletOutput {
                    objects: {
                        let policies = if cmdlet.eq_ignore_ascii_case("Get-CASMailbox") { ex_directory::mobilepolicy::load(&self.state.store).await.unwrap_or_default() } else { Vec::new() };
                        let guids = if cmdlet.eq_ignore_ascii_case("Get-CASMailbox") { self.object_guids(&inv.objects).await } else { HashMap::new() };
                        let dated = ["Get-MobileDeviceMailboxPolicy", "Get-PublicFolderStatistics"].iter().any(|c| cmdlet.eq_ignore_ascii_case(c));
                        let user = if dated { self.user_time().await } else { None };
                        let mut objects: Vec<workflow::Obj> = inv.objects.iter().map(|o| cmdlet_object(cmdlet, o, &policies, &guids, user.as_ref())).collect();
                        if cmdlet.eq_ignore_ascii_case("Get-SendConnector") {
                            self.send_connector_credentials(&mut objects).await;
                        }
                        if cmdlet.eq_ignore_ascii_case("Get-User") {
                            self.disabled_mailbox_users(&p, &mut objects).await;
                        }
                        objects
                    },
                    warnings: inv.warnings,
                    informations: inv.informations,
                }),
                Err(e) => {
                    // The client is told; the administrator reads it here. The cmdlet and who ran it, never the parameters.
                    if let Some(error) = ex_store::Error::fault_of(&e.record.message) {
                        tracing::warn!(cmdlet, user = %self.user.0, error, "ECP cmdlet failed in the store");
                    }
                    // the control panel's host raises `ShouldContinueException` with the question; the retry adds `Force`
                    let question = e.record.message.strip_prefix(ex_directory::shell::PROMPT_FAILED).filter(|_| ["Set-WebServicesVirtualDirectory", "Connect-Mailbox"].iter().any(|c| cmdlet.eq_ignore_ascii_case(c)));
                    Err(CmdletFailure {
                        not_found: e.record.category == ErrorCategory::ObjectNotFound,
                        message: question.map(str::to_owned).unwrap_or_else(|| {
                            setting_error_message(&e.record.message).map_or_else(|| e.record.message.clone(), |(_, m)| m)
                        }),
                        parameter: e.record.parameter.clone().or_else(|| setting_error_message(&e.record.message).map(|(p, _)| p)),
                        prompt: question.is_some(),
                        warnings: e.warnings.clone(),
                    })
                }
            }
        })
    }
}

impl LiveHost {
    /// The search of `ConnectMailboxWizard.xaml` (`FindMatchedUser`) for the user to connect a disabled mailbox to: the
    /// mailbox's own user, named by its old address for `Connect-Mailbox -User` (analysis/117). `Get-User` itself has run
    /// before, with its roles.
    async fn disabled_mailbox_users(&self, params: &[(&str, Value)], objects: &mut Vec<workflow::Obj>) {
        const SEARCH: &str = " -and (RecipientTypeDetails -eq 'User' -or RecipientTypeDetails -eq 'DisabledUser')";
        let Some(filter) = params.iter().find_map(|(n, v)| match v {
            Value::Str(s) if n.eq_ignore_ascii_case("Filter") && s.ends_with(SEARCH) => Some(s),
            _ => None,
        }) else {
            return;
        };
        for (name, address, kind) in ex_directory::shell::disabled_users(&self.state.store, filter).await.unwrap_or_default() {
            objects.push(vec![
                ("Identity".to_owned(), value::V::Id { raw: address, display: name.clone() }),
                ("DisplayName".to_owned(), value::V::Str(name)),
                ("RecipientTypeDetails".to_owned(), value::V::Str(kind.to_owned())),
            ]);
        }
    }

    /// `ADObjectId.ObjectGuid` of the listed mailboxes, by their lower-case primary address.
    async fn object_guids(&self, objects: &[ex_directory::shell::invoke::Object]) -> HashMap<String, String> {
        let dir = ex_directory::Directory::with_options(self.state.store.clone(), ex_directory::Options { poll_interval: std::time::Duration::ZERO });
        let Ok(snap) = dir.snapshot().await else { return HashMap::new() };
        let mut found = HashMap::new();
        for o in objects {
            let Some(address) = o.props.iter().find_map(|(n, t)| match t {
                Typed::Str(s) if n == "PrimarySmtpAddress" => Some(s),
                _ => None,
            }) else {
                continue;
            };
            if let Ok(Some(a)) = self.state.store.account_by_address(address).await {
                found.insert(address.to_ascii_lowercase(), snap.object_guid(ex_directory::Target::Account(a.id)).to_string());
            }
        }
        found
    }

    /// The credential is the connector's own, read from the store.
    async fn send_connector_credentials(&self, objects: &mut [workflow::Obj]) {
        let Ok(all) = ex_directory::transport::connector::load(&self.state.store).await else { return };
        for o in objects {
            let name = o.iter().find(|(k, _)| k == "Name").map(|(_, v)| v.to_text()).unwrap_or_default();
            let Some(c) = all.iter().find(|c| c.name.eq_ignore_ascii_case(&name)) else { continue };
            let Some(user) = c.user.clone() else { continue };
            let cred = value::V::Obj(vec![("UserName".into(), value::V::Str(user)), ("Password".into(), value::V::Str(c.password.clone().unwrap_or_default()))]);
            if let Some(cell) = o.iter_mut().find(|(k, _)| k == "AuthenticationCredential") {
                cell.1 = cred;
            }
        }
    }
}

/// A fault as the control panel's error module sends it (`ErrorHandlingModule.SendJsonError`).
pub fn fault_response(f: &workflow::Fault) -> Response {
    match f {
        workflow::Fault::Fault(m) => crate::fault::wcf_fault(m, "System.ServiceModel.FaultException"),
        workflow::Fault::Unavailable => {
            // Lab answer of `TransportRules.IncreasePriority` for an identity that is not there (no body, no content type)
            let mut r = Response::new(axum::body::Body::empty());
            *r.status_mut() = axum::http::StatusCode::SERVICE_UNAVAILABLE;
            r.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("private"));
            r
        }
        workflow::Fault::Exception { ty, message, cause } => {
            let mut r = crate::fault::wcf_fault(message, ty);
            if let Some(c) = cause {
                r.headers_mut().insert("X-ECP-ERROR", axum::http::HeaderValue::from_static(c));
            }
            r
        }
    }
}

/// The coverage of the operator's DDI files (skipped without `exchange-install`): what the engine does not run, per file.
/// `cargo test -p ex-ecp ddi::coverage -- --nocapture` prints the list that `analysis/101-ecp-ddi-trace.md` section 8 holds.
#[cfg(test)]
mod coverage {
    use super::xaml::{self, Activity, Service, ValueSpec};
    use std::collections::BTreeSet;

    const FILES: &[&str] = &[
        "AcceptedDomains", "AcceptedDomainPicker", "DistributionGroups", "MailContact", "MailboxService", "MailUserService", "GeneralRecipientPicker",
        "ManagerPicker", "OwnerPicker", "MailUserPicker", "SecurityGroupPicker", "DynamicDistributionGroup", "bulkeditmailbox", "bulkeditcontact", "ReceiveConnectors", "SendConnectors", "ServerPicker",
    ];

    /// The functions the expression evaluator knows (`analysis/101-ecp-ddi-trace.md` section 4), lower case.
    const KNOWN: &[&str] = &[
        "iif", "boolean", "string", "int32", "format", "tostring", "trim", "equals", "contains", "compare", "isemptyvalue", "asteriskaround", "isffo",
        "getlistdefaultresultsize", "isgetlistasync", "getlistasyncmoderesultsize", "isinrole", "enumtolocalizedstring", "join", "length",
        "adobjectidstonames", "bytequantifiedsizetombstring", "zerotounlimited", "rawidentity", "identity", "value", "empty", "maxvalue", "minvalue",
        "startswith", "endswith", "tolower", "toupper", "tostringarray", "isnullorempty", "mbstringtobytequantifiedsize",
        "mbstringtounlimitedbytequantifiedsize", "extractserverid", "retractusernamefrompscredential", "retractplainpasswordfrompscredential",
        "securestring", "topscredential", "tosecurestring",
    ];

    fn walk(a: &Activity, f: &mut dyn FnMut(&Activity)) {
        f(a);
        match a {
            Activity::If { then, otherwise, .. } | Activity::IfInRole { then, otherwise, .. } => {
                for b in [then, otherwise].into_iter().flatten() {
                    walk(b, f);
                }
            }
            Activity::Sequence { body, .. } => body.iter().for_each(|b| walk(b, f)),
            Activity::Foreach { body, .. } => walk(body, f),
            Activity::Pipeline { get, set, .. } => {
                for c in [get, set] {
                    f(&Activity::Cmdlet((**c).clone()));
                }
            }
            _ => {}
        }
    }

    fn calls(expr: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let b = expr.as_bytes();
        for (i, c) in b.iter().enumerate() {
            if *c == b'(' {
                let mut j = i;
                while j > 0 && (b[j - 1].is_ascii_alphanumeric() || b[j - 1] == b'_') {
                    j -= 1;
                }
                if j < i {
                    out.insert(expr[j..i].to_ascii_lowercase());
                }
            }
        }
        out
    }

    fn report(name: &str, svc: &Service) -> Vec<String> {
        report_workflows(name, svc, None)
    }

    /// `only`: the one workflow to inspect (the variables of the service always count).
    fn report_workflows(name: &str, svc: &Service, only: Option<&str>) -> Vec<String> {
        let mut gaps: BTreeSet<String> = BTreeSet::new();
        let known_cmdlets: BTreeSet<String> = ex_directory::shell::cmdlets().iter().map(|c| c.to_ascii_lowercase()).collect();
        let mut expressions: Vec<String> = Vec::new();
        for v in &svc.variables {
            for c in [v.in_conv.as_ref(), v.out_conv.as_ref()].into_iter().flatten() {
                if !super::workflow::hooks::converter_known(c) {
                    gaps.insert(format!("converter {c}"));
                }
            }
            if let Some(c) = &v.other_conv {
                gaps.insert(format!("converter {c}"));
            }
            match &v.value {
                Some(ValueSpec::Unsupported(u)) => {
                    gaps.insert(format!("value {{{u}}}"));
                }
                Some(ValueSpec::Expr(e)) => expressions.push(e.clone()),
                _ => {}
            }
        }
        for w in svc.workflows.iter().filter(|w| only.is_none_or(|o| w.name.eq_ignore_ascii_case(o))) {
            for a in &w.activities {
                walk(a, &mut |a| match a {
                    Activity::Unsupported { what } => {
                        gaps.insert(format!("activity {what}"));
                    }
                    Activity::If { condition, .. } => expressions.push(condition.clone()),
                    Activity::Cmdlet(c) => {
                        let text = c.command_text.clone().filter(|t| !t.is_empty()).or_else(|| {
                            let d = svc.data_object(c.data_object.as_deref()?)?;
                            Some(format!("{}{}", c.verb.prefix(), d.type_name))
                        });
                        if let Some(t) = text
                            && !known_cmdlets.contains(&t.to_ascii_lowercase())
                        {
                            gaps.insert(format!("cmdlet {t}"));
                        }
                        if let Some(h) = c.post_action.as_deref().filter(|h| !super::workflow::hooks::known(h)) {
                            gaps.insert(format!("code-behind {h}"));
                        }
                        for p in &c.parameters {
                            match (&p.value, &p.condition) {
                                (Some(ValueSpec::Unsupported(u)), _) => {
                                    gaps.insert(format!("value {{{u}}}"));
                                }
                                (Some(ValueSpec::Expr(e)), _) => expressions.push(e.clone()),
                                _ => {}
                            }
                            if let Some(c) = &p.condition {
                                expressions.push(c.clone());
                            }
                        }
                    }
                    _ => {}
                });
            }
        }
        for e in &expressions {
            if let Err(err) = super::expr::compile(e) {
                gaps.insert(format!("expression does not parse: {err}"));
            }
            for f in calls(e) {
                if !KNOWN.contains(&f.as_str()) {
                    gaps.insert(format!("function {f}"));
                }
            }
        }
        gaps.into_iter().map(|g| format!("{name}: {g}")).collect()
    }

    /// Every schema the operator's details panes read with `GetObject?workflow=GetForSDO`: what the engine does not run in that workflow.
    /// `cargo nextest run -p ex-ecp get_for_sdo_coverage --run-ignored all --no-capture`
    #[test]
    #[ignore = "exploration: prints the gaps of every GetForSDO workflow"]
    fn get_for_sdo_coverage() {
        let dir = std::path::PathBuf::from(std::env::var_os("EXMAIL_ECP_DIR").unwrap_or_else(|| "/srv/exchange/exchange-install/V15/ClientAccess/ecp".into()));
        let mut files: Vec<_> = std::fs::read_dir(dir.join("DDI")).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "xaml")).collect();
        files.sort();
        for f in files {
            let name = f.file_stem().unwrap().to_string_lossy().into_owned();
            let Ok(svc) = xaml::load(&std::fs::read(&f).unwrap()) else { continue };
            if !svc.workflows.iter().any(|w| w.name.eq_ignore_ascii_case("GetForSDO")) {
                continue;
            }
            let gaps = report_workflows(&name, &svc, Some("GetForSDO"));
            if gaps.is_empty() {
                println!("OK {name}");
            }
            for g in gaps {
                println!("GAP {g}");
            }
        }
    }

    /// Every workflow of every operator schema file: what the engine does not run (an unsupported activity, hook, value, function or cmdlet).
    /// `cargo nextest run -p ex-ecp all_workflows_coverage --run-ignored all --no-capture`
    #[test]
    #[ignore = "exploration: prints the gaps of every workflow of every schema"]
    fn all_workflows_coverage() {
        let dir = std::path::PathBuf::from(std::env::var_os("EXMAIL_ECP_DIR").unwrap_or_else(|| "/srv/exchange/exchange-install/V15/ClientAccess/ecp".into()));
        let mut files: Vec<_> = std::fs::read_dir(dir.join("DDI")).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "xaml")).collect();
        files.sort();
        for f in files {
            let name = f.file_stem().unwrap().to_string_lossy().into_owned();
            let Ok(svc) = xaml::load(&std::fs::read(&f).unwrap()) else {
                println!("NOLOAD {name}");
                continue;
            };
            for g in report_workflows(&name, &svc, None) {
                println!("GAP {g}");
            }
        }
    }

    #[test]
    fn operator_files_coverage() {
        let Some(dir) = std::env::var_os("EXMAIL_ECP_DIR").map(std::path::PathBuf::from).or_else(|| {
            let p = std::path::PathBuf::from("/srv/exchange/exchange-install/V15/ClientAccess/ecp");
            p.is_dir().then_some(p)
        }) else {
            return;
        };
        let mut all = Vec::new();
        for f in FILES {
            let Ok(bytes) = std::fs::read(dir.join("DDI").join(format!("{f}.xaml"))) else { continue };
            let svc = xaml::load(&bytes).unwrap_or_else(|e| panic!("{f}: {e:?}"));
            all.extend(report(f, &svc));
        }
        for l in &all {
            println!("GAP {l}");
        }
        // The accepted domains page runs completely.
        assert!(all.iter().all(|l| !l.starts_with("AcceptedDomains:") && !l.starts_with("AcceptedDomainPicker:")), "{all:#?}");
    }
}
