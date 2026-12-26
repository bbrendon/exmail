//! The typed web services of the control panel (`DataSourceService` and its subclasses, one `.svc` each): the user options
//! pages call them with `GetObject`/`SetObject`/`GetList`... and get a `PowerShellResults<T>` back (plan slice 12).
//!
//! Every method runs its
//! cmdlets through the caller's runspace (`ex_directory::shell::invoke::invoke_as`), so the cmdlets and the stores are the ones
//! OWA's options and the shell use; the identity is always the executing user's, whatever the client sends.

mod account;
mod accepteddomains;
mod autoreply;
mod calendar;
mod groups;
mod inboxrule_members;
mod inboxrules;
mod junk;
mod mailboxfolders;
mod mailmessage;
mod ownedgroups;
mod messagecategories;
mod rules;
pub(crate) mod transportrules;
mod tracking;
mod pickers;
mod allgroups;
mod principalpicker;
mod messaging;
mod regional;
pub mod prefs;

use crate::ddi::value::{V, write_json};
use crate::ddi::workflow::{CmdletFailure, ErrRec, Fault, Host, error_record};
use crate::ddi::LiveHost;
use crate::fault::js_string;
use ex_directory::shell::Value;

/// One parsed request body: the members of the JSON object, names compared without case (`DataContractJsonSerializer`
/// is case sensitive, but the client always sends the contract's names).
pub struct Args(Vec<(String, serde_json::Value)>);

impl Args {
    pub fn get(&self, name: &str) -> Option<&serde_json::Value> {
        self.0.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)
    }
}

/// One output object: its type, its identity and its members in the order of the contract.
pub type Row = (String, V, Vec<(String, V)>);

/// The result of one typed service call.
#[derive(Default)]
pub struct Results {
    pub type_name: String,
    pub cmdlets: Vec<String>,
    pub errors: Vec<ErrRec>,
    pub warnings: Vec<String>,
    pub informations: Vec<String>,
    pub output: Vec<Row>,
    /// 0: `Output` is the list of rows; 1: `"Output":null`; 2: no `Output` member (a plain `PowerShellResults`).
    pub output_kind: u8,
}

impl Results {
    pub fn new(row_type: &str) -> Results {
        Results { type_name: format!("{row_type}Results:ECP"), ..Results::default() }
    }

    /// Runs one cmdlet and records it; `Err` is the failure as an error record.
    pub async fn run(&mut self, host: &LiveHost, cmdlet: &str, params: Vec<(String, Value)>) -> Option<Vec<Vec<(String, V)>>> {
        self.cmdlets.push(cmdlet.to_owned());
        match host.run(cmdlet, params).await {
            Ok(o) => {
                for w in o.warnings {
                    if !self.warnings.contains(&w) {
                        self.warnings.push(w);
                    }
                }
                self.informations.extend(o.informations);
                Some(o.objects)
            }
            Err(f) => {
                self.fail(&f, cmdlet);
                None
            }
        }
    }

    fn fail(&mut self, f: &CmdletFailure, cmdlet: &str) {
        for w in &f.warnings {
            if !self.warnings.contains(w) {
                self.warnings.push(w.clone());
            }
        }
        let mut e = error_record(f, cmdlet);
        // `HelpProvider.TryGetErrorAssistanceUrl`: the code of `ManagementObjectNotFoundException` (lab: `Remove-JournalRule` of a missing rule); the shell's
        // errors carry no category for the `GetDataObject` miss, so the text decides
        if e.help_url.is_none() && e.message.starts_with("The operation couldn't be performed because object '") && e.message.contains("couldn't be found on '") {
            e.help_url = Some("http://technet.microsoft.com/en-US/library/ms.exch.err.default(EXCHG.150).aspx?v=15.2.2562.57&e=ms.exch.err.Ex6F9304&l=0".to_owned());
        }
        // lab (`dr-admin-searchnomailbox.body`): a mailbox that does not exist
        if e.help_url.is_none() && e.message.starts_with("The operation couldn't be performed because '") && e.message.ends_with("' couldn't be found.") {
            e.help_url = Some("http://technet.microsoft.com/en-US/library/ms.exch.err.default(EXCHG.150).aspx?v=15.2.2562.57&e=ms.exch.err.Ex43C0AC&l=0".to_owned());
        }
        self.errors.push(e);
    }

    /// `PowerShellResults` as `DataContractJsonSerializer` writes it: the base members alphabetical, then `Output`.
    pub fn json(&self) -> String {
        fn list(o: &mut String, l: &[String]) {
            o.push('[');
            o.push_str(&l.iter().map(|s| js_string(s)).collect::<Vec<_>>().join(","));
            o.push(']');
        }
        let mut o = String::with_capacity(512);
        o.push_str(&format!("{{\"__type\":{},\"Cmdlets\":", js_string(&self.type_name)));
        list(&mut o, &self.cmdlets);
        o.push_str(",\"ErrorRecords\":[");
        for (i, e) in self.errors.iter().enumerate() {
            if i > 0 {
                o.push(',');
            }
            o.push_str(&format!("{{\"__type\":\"ErrorRecord:ECP\",\"Message\":{}", js_string(&e.message)));
            if let Some(h) = &e.help_url {
                o.push_str(&format!(",\"HelpUrl\":{}", js_string(h)));
            }
            if let Some(p) = &e.property {
                o.push_str(&format!(",\"Property\":{}", js_string(p)));
            }
            if let Some(t) = &e.target {
                o.push_str(&format!(",\"TargetObject\":{}", js_string(t)));
            }
            o.push('}');
        }
        o.push_str("],\"Informations\":");
        list(&mut o, &self.informations);
        o.push_str(",\"IsDDIEnabled\":false,\"Warnings\":");
        list(&mut o, &self.warnings);
        match self.output_kind {
            1 => {
                o.push_str(",\"Output\":null}");
                return o;
            }
            2 => {
                o.push('}');
                return o;
            }
            _ => {}
        }
        o.push_str(",\"Output\":[");
        for (i, (ty, id, members)) in self.output.iter().enumerate() {
            if i > 0 {
                o.push(',');
            }
            o.push_str(&format!("{{\"__type\":{}", js_string(ty)));
            // a row without an identity (`BaseRow(null, ...)`) has no `Identity` member
            if !matches!(id, V::Null) {
                o.push_str(",\"Identity\":");
                write_json(&mut o, id);
            }
            for (k, v) in members {
                o.push_str(&format!(",{}:", js_string(k)));
                write_json(&mut o, v);
            }
            o.push('}');
        }
        o.push_str("]}");
        o
    }
}

/// `Identity.FromExecutingUserId`: the logged-on user, whatever identity the request carries.
pub async fn executing_identity(host: &LiveHost) -> V {
    let (address, display) = crate::ddi::expr::ExprHost::executing_user(host);
    V::Id { raw: host.executing_guid().await.unwrap_or(address.clone()), display: if display.is_empty() { address } else { display } }
}

/// The answer of a typed service whose `PrincipalPermission` demand fails (lab `OwnedGroups.svc` `SetObject` of a user without the role).
pub(crate) fn access_denied() -> Fault {
    Fault::Exception { ty: "System.ServiceModel.FaultException", message: "Access is denied.".to_owned(), cause: None }
}

/// `WebServiceParametersExtensions.FaultIfNull`.
pub fn fault_if_null(name: &str) -> Fault {
    Fault::Fault(format!("Value cannot be null.\r\nParameter name: {name}"))
}

/// `DataContractJsonSerializer` of the request body: a JSON object (an empty body is no members).
/// The fault of a request body the contract cannot deserialize.
pub(crate) fn bad_request(method: &str, d: &str) -> Fault {
    Fault::Exception {
        ty: "System.ServiceModel.Dispatcher.NetDispatcherFaultException",
        message: format!("The formatter threw an exception while trying to deserialize the message: Error in deserializing body of request message for operation '{method}'. {d}"),
        cause: None,
    }
}

fn parse_args(method: &str, body: &[u8]) -> Result<Args, Fault> {
    let bad = |d: &str| bad_request(method, d);
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(Args(Vec::new()));
    }
    match serde_json::from_slice::<serde_json::Value>(body).map_err(|e| bad(&e.to_string()))? {
        serde_json::Value::Object(o) => Ok(Args(o.into_iter().collect())),
        serde_json::Value::Null => Ok(Args(Vec::new())),
        _ => Err(bad("The request body must be an object.")),
    }
}

/// The rule `RuleDetails` shows (`InboxRules.GetObject`): `inboxrules::details`.
pub async fn inbox_rule_details(host: &LiveHost, identity: &str) -> Option<String> {
    inboxrules::details(host, identity).await
}

pub async fn transport_rule_details(host: &LiveHost, identity: &str) -> Option<String> {
    transportrules::details(host, identity).await
}

/// Does `path` (lower case, `/ecp/...`) name a typed service this server implements?
pub fn is_service(path: &str) -> bool {
    junk::PATH == path || autoreply::PATH == path || inboxrules::PATH == path || mailboxfolders::PATH == path || messagecategories::PATH == path || groups::is_path(path) || rules::is_path(path) || transportrules::is_path(path) || account::is_path(path) || messaging::is_path(path) || calendar::is_path(path) || regional::is_path(path) || pickers::is_path(path) || tracking::is_path(path) || mailmessage::PATH == path || principalpicker::PATH == path || allgroups::PATH == path || accepteddomains::PATH == path
}

pub use tracking::detail_page as tracking_detail_page;

/// Runs a call of a typed service. `Ok(None)`: not a method of that service.
pub async fn call(host: &LiveHost, path: &str, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    if path == junk::PATH {
        return Box::pin(junk::call(host, method, body)).await;
    }
    if path == inboxrules::PATH {
        return Box::pin(inboxrules::call(host, method, body)).await;
    }
    if path == mailboxfolders::PATH {
        return Box::pin(mailboxfolders::call(host, method, body)).await;
    }
    if path == messagecategories::PATH {
        return Box::pin(messagecategories::call(host, method, body)).await;
    }
    if path == autoreply::PATH {
        return Box::pin(autoreply::call(host, method, body)).await;
    }
    if groups::is_path(path) {
        return Box::pin(groups::call(host, path, method, body)).await;
    }
    if rules::is_path(path) {
        return Box::pin(rules::call(host, path, method, body)).await;
    }
    if transportrules::is_path(path) {
        return Box::pin(transportrules::call(host, method, body)).await;
    }
    if account::is_path(path) {
        return Box::pin(account::call(host, path, method, body)).await;
    }
    if messaging::is_path(path) {
        return Box::pin(messaging::call(host, path, method, body)).await;
    }
    if calendar::is_path(path) {
        return Box::pin(calendar::call(host, path, method, body)).await;
    }
    if regional::is_path(path) {
        return Box::pin(regional::call(host, method, body)).await;
    }
    if path == accepteddomains::PATH {
        return Box::pin(accepteddomains::call(host, method, body)).await;
    }
    if path == mailmessage::PATH {
        return Box::pin(mailmessage::call(host, method, body)).await;
    }
    if tracking::is_path(path) {
        return Box::pin(tracking::call(host, path, method, body)).await;
    }
    if allgroups::PATH == path {
        return Box::pin(allgroups::call(host, method, body)).await;
    }
    if principalpicker::PATH == path {
        return Box::pin(principalpicker::call(host, method, body)).await;
    }
    if pickers::is_path(path) {
        return Box::pin(pickers::call(host, path, method, body)).await;
    }
    Ok(None)
}
