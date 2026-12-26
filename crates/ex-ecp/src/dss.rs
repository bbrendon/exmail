//! The control panel's hand-written web services of the permissions pages (`DataSourceService`): `AdminRoleGroups`,
//! `ViewAdminRoleGroups`, `ManagementRoles`, `ManagementScopes`, `EndUserRoles`, `RoleAssignmentPolicies`. Every call runs
//! the cmdlets the original runs, as the caller (`invoke_as`: the caller's role entries, the manager check of the role
//! group and the delegating assignments of `ex-directory`). Trace: `analysis/109-ecp-permissions-trace.md`.
//!
//! The `[PrincipalPermission]` strings are checked first; a failure is the access-denied fault.

use crate::ddi::value::V;
use crate::ddi::workflow::{CmdletFailure, ErrRec, Fault, Host, error_record};
use crate::fault::js_string;
use ex_directory::shell::Value;

pub(crate) type Obj = Vec<(String, V)>;

pub const SERVICES: &[&str] = &[
    "usersgroups/adminrolegroups.svc",
    "usersgroups/viewadminrolegroups.svc",
    "usersgroups/managementroles.svc",
    "usersgroups/managementscopes.svc",
    "usersgroups/enduserroles.svc",
    "usersgroups/roleassignmentpolicies.svc",
];

/// `/ecp/<dir>/<svc>.svc/<method>` of one of the services above: `(service, method)`.
pub fn route(lpath: &str) -> Option<(&'static str, &str)> {
    let rest = lpath.strip_prefix("/ecp/")?;
    let i = rest.find(".svc/")?;
    let svc = &rest[..i + 4];
    let method = &rest[i + 5..];
    SERVICES.iter().find(|s| s.eq_ignore_ascii_case(svc)).map(|s| (*s, method))
}

// ---- answers

#[derive(Default)]
pub(crate) struct Results {
    pub(crate) cmdlets: Vec<String>,
    pub(crate) errors: Vec<ErrRec>,
    pub(crate) warnings: Vec<String>,
}

impl Results {
    fn run_err(&mut self, f: &CmdletFailure, cmd: &str) {
        let mut e = error_record(f, cmd);
        // `HelpProvider.TryGetErrorAssistanceUrl`: the code of `ManagementObjectNotFoundException` (lab: `Get-RoleGroup` of a missing group)
        if e.help_url.is_none() && e.message.starts_with("The operation couldn't be performed because object '") && e.message.contains("couldn't be found on '") {
            e.help_url = Some("http://technet.microsoft.com/en-US/library/ms.exch.err.default(EXCHG.150).aspx?v=15.2.2562.57&e=ms.exch.err.Ex6F9304&l=0".to_owned());
        }
        self.errors.push(e);
        self.warnings.extend(f.warnings.iter().cloned());
    }
    fn err(&mut self, m: impl Into<String>) {
        self.errors.push(ErrRec { message: m.into(), ..ErrRec::default() });
    }
}

fn strings(o: &mut String, l: &[String]) {
    o.push('[');
    for (i, s) in l.iter().enumerate() {
        if i > 0 {
            o.push(',');
        }
        o.push_str(&js_string(s));
    }
    o.push(']');
}

/// `PowerShellResults<T>` as `DataContractJsonSerializer` writes it: `__type`, the members alphabetical, `Output`.
pub(crate) fn envelope(ty: &str, r: &Results, output: &[String]) -> String {
    let mut o = format!("{{\"__type\":{},\"Cmdlets\":", js_string(ty));
    strings(&mut o, &r.cmdlets);
    o.push_str(",\"ErrorRecords\":[");
    for (i, e) in r.errors.iter().enumerate() {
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
        o.push('}');
    }
    o.push_str("],\"Informations\":[],\"IsDDIEnabled\":false,\"Warnings\":");
    strings(&mut o, &r.warnings);
    o.push_str(",\"Output\":[");
    o.push_str(&output.join(","));
    o.push_str("]}");
    o
}

pub(crate) fn ident(raw: &str, display: &str) -> String {
    format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":{},\"RawIdentity\":{}}}", js_string(display), js_string(raw))
}

pub(crate) fn obj(ty: &str, members: Vec<(&str, String)>) -> String {
    let mut o = format!("{{\"__type\":{}", js_string(ty));
    for (k, v) in members {
        o.push_str(&format!(",\"{k}\":{v}"));
    }
    o.push('}');
    o
}

pub(crate) fn s(v: &str) -> String {
    js_string(v)
}

pub(crate) fn b(v: bool) -> String {
    if v { "true".into() } else { "false".into() }
}

pub(crate) fn arr(items: Vec<String>) -> String {
    format!("[{}]", items.join(","))
}

pub(crate) fn text(o: &Obj, name: &str) -> String {
    o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.to_text()).unwrap_or_default()
}

pub(crate) fn list(o: &Obj, name: &str) -> Vec<String> {
    match o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v) {
        Some(V::List(l)) => l.iter().map(V::to_text).collect(),
        Some(V::Null) | None => Vec::new(),
        Some(v) => vec![v.to_text()],
    }
}

// ---- request

pub(crate) struct Args(pub(crate) serde_json::Map<String, serde_json::Value>);

impl Args {
    pub(crate) fn get(&self, n: &str) -> Option<&serde_json::Value> {
        self.0.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v).filter(|v| !v.is_null())
    }
    /// `identity.FaultIfNull()`.
    pub(crate) fn identity(&self) -> Result<(String, String), Fault> {
        let Some(j) = self.get("identity") else { return Err(null_fault("identity")) };
        let raw = j.get("RawIdentity").and_then(serde_json::Value::as_str).filter(|r| !r.is_empty()).ok_or_else(|| Fault::Fault("RawIdentity cannot be null.".into()))?;
        Ok((raw.to_owned(), j.get("DisplayName").and_then(serde_json::Value::as_str).unwrap_or(raw).to_owned()))
    }
}

pub(crate) fn null_fault(p: &str) -> Fault {
    Fault::Fault(format!("Value cannot be null.\r\nParameter name: {p}"))
}

/// `Identity[]`: the raw identities (`ToIdParameters` drops nulls).
pub(crate) fn id_array(j: Option<&serde_json::Value>) -> Option<Vec<String>> {
    let a = j?.as_array()?;
    Some(a.iter().filter_map(|i| i.get("RawIdentity").and_then(serde_json::Value::as_str)).filter(|r| !r.is_empty()).map(str::to_owned).collect())
}

fn is_guid(s: &str) -> bool {
    s.len() == 36 && s.char_indices().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() })
}

pub struct Ctx<'a> {
    pub host: &'a dyn Host,
    /// `Strings.<name>` of the control panel.
    pub string: &'a (dyn Fn(&str) -> Option<String> + Sync),
}

enum Reply {
    Json(String),
}

impl Ctx<'_> {
    pub(crate) fn allowed(&self, role: &str) -> Result<(), Fault> {
        if self.host.is_in_role(role) { Ok(()) } else { Err(Fault::denied()) }
    }

    pub(crate) async fn run(&self, r: &mut Results, cmd: &str, params: Vec<(&str, Value)>) -> Option<Vec<Obj>> {
        r.cmdlets.push(cmd.to_owned());
        let p = params.into_iter().map(|(n, v)| (n.to_owned(), v)).collect();
        match self.host.run(cmd, p).await {
            Ok(o) => {
                r.warnings.extend(o.warnings);
                Some(o.objects)
            }
            Err(f) => {
                r.run_err(&f, cmd);
                None
            }
        }
    }

    /// The role group an identity names: a GUID (what the client got in `Identity`) or a name.
    async fn group(&self, r: &mut Results, raw: &str) -> Option<Obj> {
        if is_guid(raw) {
            let all = self.run(r, "Get-RoleGroup", vec![]).await?;
            let found = all.into_iter().find(|g| text(g, "Guid").eq_ignore_ascii_case(raw));
            if found.is_none() {
                // the cmdlet's own not-found answer
                self.run(r, "Get-RoleGroup", vec![("Identity", Value::Str(raw.into()))]).await;
            }
            return found;
        }
        self.run(r, "Get-RoleGroup", vec![("Identity", Value::Str(raw.into()))]).await?.into_iter().next()
    }

    fn sprite(&self, group: bool) -> (String, String) {
        if group {
            ("CommandSprite AA-CS".into(), (self.string)("DistributionGroupAltText").unwrap_or_default())
        } else {
            ("CommandSprite BE-CS".into(), (self.string)("MailboxAltText").unwrap_or_default())
        }
    }

    /// `SecurityPrincipalObjectResolver.ResolveObjects`: one row per member that can be read.
    async fn members(&self, r: &mut Results, g: &Obj) -> Vec<String> {
        let mut rows = Vec::new();
        let mut keep = Results::default();
        for m in list(g, "Members") {
            let Some(o) = self.run(&mut keep, "Get-Recipient", vec![("Identity", Value::Str(m.clone()))]).await.and_then(|v| v.into_iter().next()) else { continue };
            let name = text(&o, "Name");
            let is_group = text(&o, "RecipientTypeDetails").to_ascii_lowercase().contains("group");
            let (sprite, alt) = self.sprite(is_group);
            let display = Some(text(&o, "DisplayName")).filter(|d| !d.is_empty()).unwrap_or_else(|| name.clone());
            rows.push(obj(
                "SecurityPrincipalRow:ECP",
                vec![("Identity", ident(&text(&o, "Guid"), &display)), ("DisplayName", s(&display)), ("IconAltText", s(&alt)), ("Name", s(&name)), ("SpriteId", s(&sprite))],
            ));
        }
        let _ = r;
        rows
    }

    /// `ManagementRoleObjectResolver`: a row per role of the role group (`Roles` of the cmdlet, names).
    fn role_rows(&self, g: &Obj) -> Vec<String> {
        list(g, "Roles")
            .iter()
            .map(|n| obj("ManagementRoleResolveRow:ECP", vec![("Identity", ident(&role_guid(n), n)), ("DisplayName", s(n))]))
            .collect()
    }

    fn row(&self, g: &Obj) -> Vec<(&'static str, String)> {
        let name = text(g, "Name");
        let edit = self.host.is_in_role("Update-RoleGroupMember?Members");
        vec![
            ("Identity", ident(&text(g, "Guid"), &name)),
            ("DisplayName", s(&name)),
            ("IsCopyAllowed", b(edit)),
            ("IsEditRoleGroupAllowed", b(edit)),
            ("IsMultipleScopesScenario", b(false)),
            ("Name", s(&name)),
            ("RoleGroupObjectIdentity", s(&text(g, "Identity"))),
        ]
    }

    async fn group_object(&self, r: &mut Results, g: &Obj, copy: bool) -> String {
        let mut m = self.row(g);
        if copy {
            let mut name = (self.string)("CopyOf").unwrap_or_default().replace("{0}", &text(g, "Name"));
            if name.chars().count() > 64 {
                name = name.chars().take(64).collect::<String>().trim().to_owned();
            }
            for e in &mut m {
                if e.0 == "Name" || e.0 == "DisplayName" {
                    e.1 = s(&name);
                }
            }
        }
        // No custom scope on the assignments is the default scope (Guid.Empty).
        m.push(("AggregatedScope", "{\"__type\":\"AggregatedScope:ECP\",\"ID\":\"00000000-0000-0000-0000-000000000000\",\"IsOrganizationalUnit\":false}".into()));
        m.push(("Description", s(&text(g, "Description"))));
        m.push(("ManagedBy", arr(list(g, "ManagedBy").iter().map(|x| s(x)).collect())));
        m.push(("ManagementScopeName", s(&(self.string)("DefaultScope").unwrap_or_default())));
        let members = if copy { Vec::new() } else { self.members(r, g).await };
        m.push(("Members", arr(members)));
        m.push(("Roles", arr(self.role_rows(g))));
        obj("AdminRoleGroupObject:ECP", m)
    }
}

/// The identity of a management role: exmail's roles have no GUID, a stable one is derived from the name.
fn role_guid(name: &str) -> String {
    ex_directory::rbac_model::name_guid("role", name)
}

fn filter_text(a: &Args) -> String {
    a.get("filter").and_then(|f| f.get("SearchText")).and_then(serde_json::Value::as_str).unwrap_or("").to_owned()
}

fn sort_of(a: &Args) -> (bool, bool) {
    // (sorted by Name, descending); the services sort by `Name` and the client sends the column it shows
    let d = a.get("sort").and_then(|s| s.get("Direction")).and_then(serde_json::Value::as_i64) == Some(1);
    (true, d)
}

/// .NET's culture (word sort) comparison for the names the services sort: the hyphen and the apostrophe carry no weight, the rest is
/// `culture_cmp`'s (case-insensitive first). Lab: `ManagementRoles.GetList` lists `Edge Subscriptions` before `E-Mail Address Policies`.
pub(crate) fn word_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let key = |s: &str| s.chars().filter(|c| !matches!(c, '-' | '\'' | '\u{2010}')).collect::<String>();
    crate::ddi::expr::culture_cmp(&key(a), &key(b)).then_with(|| crate::ddi::expr::culture_cmp(a, b))
}

fn sort_rows(rows: &mut [(String, String)], desc: bool) {
    // The services sort by the culture's string comparison (`Edge Subscriptions` before `E-Mail Address Policies`: the hyphen is ignored)
    rows.sort_by(|a, b| word_cmp(&a.0, &b.0));
    if desc {
        rows.reverse();
    }
}

/// Runs one call of one service.
pub async fn call(c: &Ctx<'_>, svc: &str, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    let args = if body.iter().all(u8::is_ascii_whitespace) {
        serde_json::Value::Object(Default::default())
    } else {
        serde_json::from_slice(body).map_err(|e| Fault::Exception { ty: "System.Runtime.Serialization.SerializationException", message: e.to_string(), cause: None })?
    };
    let serde_json::Value::Object(args) = args else { return Err(Fault::Fault("The request body must be an object.".into())) };
    let a = Args(args);
    let m = method.to_ascii_lowercase();
    let reply = match (svc, m.as_str()) {
        ("usersgroups/adminrolegroups.svc", "getlist") => admin_get_list(c, &a).await?,
        ("usersgroups/adminrolegroups.svc", "getobject") => admin_get_object(c, &a, false).await?,
        ("usersgroups/viewadminrolegroups.svc", "getobject") => admin_get_object(c, &a, true).await?,
        ("usersgroups/adminrolegroups.svc", "getobjectforlist") => admin_get_for_list(c, &a).await?,
        ("usersgroups/adminrolegroups.svc", "newobject") => admin_new(c, &a).await?,
        ("usersgroups/adminrolegroups.svc", "setobject") => admin_set(c, &a).await?,
        ("usersgroups/adminrolegroups.svc", "removeobjects") => remove(c, &a, "AdminRoleGroup", "Remove-RoleGroup", "Remove-RoleGroup?Identity@W:Organization", true).await?,
        ("usersgroups/managementroles.svc", "getlist") => roles_list(c, &a, false).await?,
        ("usersgroups/enduserroles.svc", "getlist") => roles_list(c, &a, true).await?,
        ("usersgroups/managementroles.svc", "getobject") => role_get_object(c, &a).await?,
        ("usersgroups/managementscopes.svc", "getlist") => scopes_list(c).await?,
        ("usersgroups/roleassignmentpolicies.svc", "getlist") => policy_list(c, &a).await?,
        ("usersgroups/roleassignmentpolicies.svc", "getobject") => policy_get(c, &a, false).await?,
        ("usersgroups/roleassignmentpolicies.svc", "getobjectforlist") => policy_get(c, &a, true).await?,
        ("usersgroups/roleassignmentpolicies.svc", "newobject") => policy_new(c, &a).await?,
        ("usersgroups/roleassignmentpolicies.svc", "setobject") => policy_set(c, &a).await?,
        ("usersgroups/roleassignmentpolicies.svc", "removeobjects") => remove(c, &a, "RoleAssignmentPolicy", "Remove-RoleAssignmentPolicy", "Remove-RoleAssignmentPolicy?Identity@W:Organization", false).await?,
        _ => return Ok(None),
    };
    let Reply::Json(j) = reply;
    Ok(Some(j))
}

async fn admin_get_list(c: &Ctx<'_>, a: &Args) -> Result<Reply, Fault> {
    c.allowed("Get-RoleGroup?ResultSize&Filter@R:Organization")?;
    let mut r = Results::default();
    let search = filter_text(a).to_lowercase();
    let mut rows = Vec::new();
    if let Some(all) = c.run(&mut r, "Get-RoleGroup", vec![]).await {
        for g in all {
            // `AdminRoleGroupFilter`: Name contains the text
            if search.is_empty() || text(&g, "Name").to_lowercase().contains(&search) {
                rows.push((text(&g, "Name"), obj("AdminRoleGroupRow:ECP", c.row(&g))));
            }
        }
    }
    sort_rows(&mut rows, sort_of(a).1);
    Ok(Reply::Json(envelope("AdminRoleGroupRowResults:ECP", &r, &rows.into_iter().map(|x| x.1).collect::<Vec<_>>())))
}

async fn admin_get_object(c: &Ctx<'_>, a: &Args, view: bool) -> Result<Reply, Fault> {
    admin_get_object_as(c, a, view, false).await
}

async fn admin_get_object_as(c: &Ctx<'_>, a: &Args, view: bool, copy: bool) -> Result<Reply, Fault> {
    c.allowed("Get-RoleGroup?Identity@R:Organization")?;
    let (raw, _) = a.identity()?;
    let mut r = Results::default();
    let mut out = Vec::new();
    if let Some(g) = c.group(&mut r, &raw).await {
        out.push(c.group_object(&mut r, &g, copy).await);
    }
    // ViewAdminRoleGroups: "CannotCopyWarning" for several scopes (never here: one scope kind)
    let _ = view;
    Ok(Reply::Json(envelope("AdminRoleGroupObjectResults:ECP", &r, &out)))
}

async fn admin_get_for_list(c: &Ctx<'_>, a: &Args) -> Result<Reply, Fault> {
    c.allowed("Get-RoleGroup?Identity@R:Organization")?;
    let (raw, _) = a.identity()?;
    let mut r = Results::default();
    let mut out = Vec::new();
    if let Some(g) = c.group(&mut r, &raw).await {
        out.push(obj("AdminRoleGroupRow:ECP", c.row(&g)));
    }
    Ok(Reply::Json(envelope("AdminRoleGroupRowResults:ECP", &r, &out)))
}

/// The management scope of a request: `None` is the default scope; one that exmail cannot apply is an error.
fn scope_of(a: &serde_json::Value) -> Result<Option<String>, String> {
    let Some(sc) = a.get("AggregatedScope").filter(|v| !v.is_null()) else { return Ok(None) };
    let id = sc.get("ID").and_then(serde_json::Value::as_str).unwrap_or("");
    if sc.get("IsOrganizationalUnit").and_then(serde_json::Value::as_bool) == Some(true) {
        return Err("A scope of an organizational unit is not supported by this server.".into());
    }
    if id.is_empty() || id == "00000000-0000-0000-0000-000000000000" {
        return Ok(None);
    }
    Ok(Some(id.to_owned()))
}

/// Role names of identities (GUIDs of `role_guid`, or names).
async fn role_names(c: &Ctx<'_>, r: &mut Results, ids: &[String]) -> Option<Vec<String>> {
    let all = c.run(r, "Get-ManagementRole", vec![]).await?;
    let mut out = Vec::new();
    for i in ids {
        let hit = all.iter().map(|o| text(o, "Name")).find(|n| role_guid(n).eq_ignore_ascii_case(i) || n.eq_ignore_ascii_case(i));
        match hit {
            Some(n) => out.push(n),
            None => {
                r.err(format!("The \"{i}\" management role can't be found. Check the role entry name, and try again."));
                return None;
            }
        }
    }
    Some(out)
}

async fn admin_new(c: &Ctx<'_>, a: &Args) -> Result<Reply, Fault> {
    c.allowed("New-RoleGroup@W:Organization")?;
    let p = a.get("properties").ok_or_else(|| null_fault("properties"))?;
    let mut r = Results::default();
    let mut out = Vec::new();
    'run: {
        let scope = match scope_of(p) {
            Ok(x) => x,
            Err(e) => {
                r.err(e);
                break 'run;
            }
        };
        let roles = id_array(p.get("Roles")).filter(|l| !l.is_empty());
        let members = id_array(p.get("Members")).filter(|l| !l.is_empty());
        let mut params = vec![("Name", Value::Str(p.get("Name").and_then(serde_json::Value::as_str).unwrap_or("").to_owned()))];
        if let Some(d) = p.get("Description").and_then(serde_json::Value::as_str) {
            params.push(("Description", Value::Str(d.trim().to_owned())));
        }
        if let Some(l) = roles {
            let Some(names) = role_names(c, &mut r, &l).await else { break 'run };
            params.push(("Roles", Value::List(names)));
        }
        if let Some(l) = members {
            params.push(("Members", Value::List(l)));
        }
        if let Some(sc) = scope {
            params.push(("CustomRecipientWriteScope", Value::Str(sc)));
        }
        if let Some(created) = c.run(&mut r, "New-RoleGroup", params).await {
            r.warnings.clear();
            out.extend(created.iter().map(|g| obj("AdminRoleGroupRow:ECP", c.row(g))));
        }
    }
    Ok(Reply::Json(envelope("AdminRoleGroupRowResults:ECP", &r, &out)))
}

async fn admin_set(c: &Ctx<'_>, a: &Args) -> Result<Reply, Fault> {
    c.allowed("Get-RoleGroup?Identity@R:Organization+Set-RoleGroup?Identity")?;
    let (raw, _) = a.identity()?;
    let p = a.get("properties").ok_or_else(|| null_fault("properties"))?;
    let mut r = Results::default();
    let mut out = Vec::new();
    'run: {
        let Some(orig) = c.group(&mut r, &raw).await else { break 'run };
        let gname = text(&orig, "Name");
        // 1. HandleManagementRoleAssignments
        let roles = id_array(p.get("Roles"));
        let scope_modified = p.get("AggregatedScope").is_some_and(|v| !v.is_null());
        if roles.is_some() || scope_modified {
            if scope_modified {
                // a scope change has to rewrite the assignments of all roles: only the default scope is supported
                match scope_of(p) {
                    Ok(None) => {}
                    Ok(Some(_)) | Err(_) => {
                        r.err("A management scope on the role group is not supported by this server.");
                        break 'run;
                    }
                }
            }
            let old: Vec<String> = list(&orig, "Roles");
            let wanted = match &roles {
                Some(l) => {
                    let Some(n) = role_names(c, &mut r, l).await else { break 'run };
                    n
                }
                None => old.clone(),
            };
            let added: Vec<&String> = wanted.iter().filter(|n| !old.iter().any(|o| o.eq_ignore_ascii_case(n))).collect();
            let kept = wanted.iter().filter(|n| old.iter().any(|o| o.eq_ignore_ascii_case(n))).count();
            if kept == 0 && added.is_empty() {
                return Err(Fault::Fault((c.string)("NoRoles").unwrap_or_default()));
            }
            for n in &added {
                if c.run(&mut r, "New-ManagementRoleAssignment", vec![("Role", Value::Str((*n).clone())), ("SecurityGroup", Value::Str(gname.clone()))]).await.is_none() {
                    break 'run;
                }
            }
            for n in old.iter().filter(|o| !wanted.iter().any(|w| w.eq_ignore_ascii_case(o))) {
                let Some(found) = c.run(&mut r, "Get-ManagementRoleAssignment", vec![("Role", Value::Str(n.clone())), ("RoleAssignee", Value::Str(gname.clone())), ("Delegating", Value::Bool(false))]).await else { break 'run };
                for asg in found {
                    if c.run(&mut r, "Remove-ManagementRoleAssignment", vec![("Identity", Value::Str(text(&asg, "Name")))]).await.is_none() {
                        break 'run;
                    }
                }
            }
        }
        // 2. UpdateRoleGroupMembers: a full replace
        if let Some(members) = id_array(p.get("Members")) {
            c.allowed("Update-RoleGroupMember?Identity")?;
            if c.run(&mut r, "Update-RoleGroupMember", vec![("Identity", Value::Str(gname.clone())), ("Members", Value::List(members))]).await.is_none() {
                break 'run;
            }
        }
        // 3. SetRoleGroup: only Name and Description are ever sent
        let name = p.get("Name").and_then(serde_json::Value::as_str);
        let description = p.get("Description").and_then(serde_json::Value::as_str);
        if name.is_some() || description.is_some() {
            if name.is_some_and(|n| n != gname) {
                r.err("Renaming a role group is not supported by this server.");
                break 'run;
            }
            let mut params = vec![("Identity", Value::Str(gname.clone()))];
            if let Some(d) = description {
                params.push(("Description", Value::Str(d.trim().to_owned())));
            }
            if c.run(&mut r, "Set-RoleGroup", params).await.is_none() {
                break 'run;
            }
            r.warnings.clear();
            if let Some(g) = c.run(&mut r, "Get-RoleGroup", vec![("Identity", Value::Str(gname.clone()))]).await.and_then(|v| v.into_iter().next()) {
                out.push(c.group_object(&mut r, &g, false).await);
            }
        }
    }
    Ok(Reply::Json(envelope("AdminRoleGroupRowResults:ECP", &r, &out)))
}

/// `RemoveObjects`: the cmdlet once per identity (the cmdlet takes its identity as a name, a GUID is looked up first).
async fn remove(c: &Ctx<'_>, a: &Args, ty: &str, cmd: &str, role: &str, groups: bool) -> Result<Reply, Fault> {
    c.allowed(role)?;
    let ids = match a.get("identities") {
        None => return Err(Fault::Fault("Value cannot be null.\r\nParameter name: identities".into())),
        Some(j) => id_array(Some(j)).unwrap_or_default(),
    };
    if ids.is_empty() {
        return Err(Fault::Fault("Value cannot be null or empty.\r\nParameter name: identities".into()));
    }
    let mut r = Results::default();
    for raw in ids {
        let name = if groups {
            match c.group(&mut r, &raw).await {
                Some(g) => text(&g, "Name"),
                None => continue,
            }
        } else if is_guid(&raw) {
            match c.run(&mut r, "Get-RoleAssignmentPolicy", vec![]).await.and_then(|l| l.into_iter().find(|p| text(p, "Guid").eq_ignore_ascii_case(&raw))) {
                Some(p) => text(&p, "Name"),
                None => {
                    c.run(&mut r, "Get-RoleAssignmentPolicy", vec![("Identity", Value::Str(raw.clone()))]).await;
                    continue;
                }
            }
        } else {
            raw
        };
        c.run(&mut r, cmd, vec![("Identity", Value::Str(name))]).await;
    }
    let _ = ty;
    // the base `PowerShellResults`: no `Output`
    let mut j = envelope("PowerShellResults:ECP", &r, &[]);
    j.truncate(j.len() - ",\"Output\":[]}".len());
    j.push('}');
    Ok(Reply::Json(j))
}

/// `ExchangeRole.DescriptionGetter`: the description of the role object; when it has none, a root role takes the text of its role type
/// (`RoleTypeDescription_<RoleType>`), a derived one the `CustomRoleDescription_<part of the name before the first underscore>`
/// of the core resources. A text the resources do not have is empty.
fn self_description(c: &Ctx<'_>, o: &Obj, name: &str, ty: &str, root: bool) -> String {
    let d = text(o, "Description");
    if !d.is_empty() {
        return d;
    }
    let key = if root { format!("core:RoleTypeDescription_{ty}") } else { format!("core:CustomRoleDescription_{}", name.split('_').next().unwrap_or(name)) };
    (c.string)(&key).unwrap_or_default()
}

async fn roles_list(c: &Ctx<'_>, a: &Args, end_user: bool) -> Result<Reply, Fault> {
    c.allowed("Get-ManagementRole@R:Organization")?;
    let mut r = Results::default();
    let mut rows = Vec::new();
    if let Some(all) = c.run(&mut r, "Get-ManagementRole", vec![]).await {
        for o in all {
            let name = text(&o, "Name");
            let eu = matches!(o.iter().find(|(k, _)| k == "IsEndUserRole").map(|(_, v)| v), Some(V::Bool(true)));
            // ManagementRoles drops the end-user roles, EndUserRoles keeps only them
            if eu != end_user {
                continue;
            }
            let id = ident(&role_guid(&name), &name);
            let row = if end_user {
                // GroupedCheckBoxTreeItem: Identity, Description, Group, Name, Parent; then IsEndUserRole, MailboxPlanIndex
                let ty = text(&o, "RoleType");
                let root = !matches!(o.iter().find(|(k, _)| k == "IsRootRole").map(|(_, v)| v), Some(V::Bool(false)));
                obj(
                    "EndUserRoleRow:ECP",
                    vec![
                        ("Identity", id),
                        ("Description", s(&self_description(c, &o, &name, &ty, root))),
                        ("Group", s(&ty)),
                        ("Name", s(&name)),
                        ("Parent", if root { "null".into() } else { s(&ty) }),
                        ("IsEndUserRole", b(true)),
                        ("MailboxPlanIndex", s("")),
                    ],
                )
            } else {
                obj("ManagementRoleRow:ECP", vec![("Identity", id), ("DisplayName", s(&name)), ("IsEndUserRole", b(false)), ("Name", s(&name))])
            };
            rows.push((name, row));
        }
    }
    sort_rows(&mut rows, sort_of(a).1);
    let ty = if end_user { "EndUserRoleRowResults:ECP" } else { "ManagementRoleRowResults:ECP" };
    Ok(Reply::Json(envelope(ty, &r, &rows.into_iter().map(|x| x.1).collect::<Vec<_>>())))
}

async fn role_get_object(c: &Ctx<'_>, a: &Args) -> Result<Reply, Fault> {
    c.allowed("Get-ManagementRole?Identity@R:Organization")?;
    let (raw, _) = a.identity()?;
    let mut r = Results::default();
    let mut out = Vec::new();
    if let Some(all) = c.run(&mut r, "Get-ManagementRole", vec![]).await
        && let Some(o) = all.into_iter().find(|o| {
            let name = text(o, "Name");
            raw.eq_ignore_ascii_case(&name) || raw.eq_ignore_ascii_case(&role_guid(&name))
        })
    {
        let name = text(&o, "Name");
        let root = !matches!(o.iter().find(|(k, _)| k == "IsRootRole").map(|(_, v)| v), Some(V::Bool(false)));
        let end_user = matches!(o.iter().find(|(k, _)| k == "IsEndUserRole").map(|(_, v)| v), Some(V::Bool(true)));
        out.push(obj(
            "ManagementRoleObject:ECP",
            vec![
                ("Identity", ident(&role_guid(&name), &name)),
                ("DisplayName", s(&name)),
                ("IsEndUserRole", b(end_user)),
                ("Name", s(&name)),
                ("Description", s(&self_description(c, &o, &name, &text(&o, "RoleType"), root))),
                ("ImplicitConfigWriteScopeName", s(&text(&o, "ImplicitConfigWriteScope"))),
                ("ImplicitRecipientWriteScopeName", s(&text(&o, "ImplicitRecipientWriteScope"))),
            ],
        ));
    }
    Ok(Reply::Json(envelope("ManagementRoleObjectResults:ECP", &r, &out)))
}

async fn scopes_list(c: &Ctx<'_>) -> Result<Reply, Fault> {
    c.allowed("Get-ManagementScope?Exclusive@R:Organization")?;
    let mut r = Results::default();
    let default = (c.string)("DefaultScope").unwrap_or_default();
    let mut out = vec![obj(
        "ManagementScopeRow:ECP",
        vec![("Selected", b(false)), ("Text", s(&default)), ("Value", s("00000000-0000-0000-0000-000000000000")), ("DisplayName", s(&default)), ("Name", s(&default))],
    )];
    if let Some(all) = c.run(&mut r, "Get-ManagementScope", vec![("Exclusive", Value::Bool(false))]).await {
        for o in all {
            let n = text(&o, "Name");
            out.push(obj("ManagementScopeRow:ECP", vec![("Identity", ident(&text(&o, "Guid"), &n)), ("Selected", b(false)), ("Text", s(&n)), ("Value", s(&n)), ("DisplayName", s(&n)), ("Name", s(&n))]));
        }
    }
    Ok(Reply::Json(envelope("ManagementScopeRowResults:ECP", &r, &out)))
}

async fn policy_list(c: &Ctx<'_>, a: &Args) -> Result<Reply, Fault> {
    c.allowed("Get-RoleAssignmentPolicy@R:Organization")?;
    let mut r = Results::default();
    let mut rows = Vec::new();
    if let Some(all) = c.run(&mut r, "Get-RoleAssignmentPolicy", vec![]).await {
        for p in all {
            rows.push((text(&p, "Name"), policy_row(&p)));
        }
    }
    sort_rows(&mut rows, sort_of(a).1);
    Ok(Reply::Json(envelope("RoleAssignmentPolicyRowResults:ECP", &r, &rows.into_iter().map(|x| x.1).collect::<Vec<_>>())))
}

fn policy_row(p: &Obj) -> String {
    let n = text(p, "Name");
    obj("RoleAssignmentPolicyRow:ECP", vec![("Identity", ident(&text(p, "Guid"), &n)), ("Name", s(&n))])
}

async fn find_policy(c: &Ctx<'_>, r: &mut Results, raw: &str) -> Option<Obj> {
    if is_guid(raw) {
        let all = c.run(r, "Get-RoleAssignmentPolicy", vec![]).await?;
        let hit = all.into_iter().find(|p| text(p, "Guid").eq_ignore_ascii_case(raw));
        if hit.is_none() {
            c.run(r, "Get-RoleAssignmentPolicy", vec![("Identity", Value::Str(raw.into()))]).await;
        }
        return hit;
    }
    c.run(r, "Get-RoleAssignmentPolicy", vec![("Identity", Value::Str(raw.into()))]).await?.into_iter().next()
}

async fn policy_get(c: &Ctx<'_>, a: &Args, for_list: bool) -> Result<Reply, Fault> {
    if for_list {
        c.allowed("Get-RoleAssignmentPolicy@R:Organization")?;
    } else {
        c.allowed("Enterprise+Get-ManagementRoleAssignment@R:Organization+Get-RoleAssignmentPolicy?Identity@R:Organization")?;
    }
    let (raw, _) = a.identity()?;
    let mut r = Results::default();
    let mut out = Vec::new();
    if let Some(p) = find_policy(c, &mut r, &raw).await {
        out.push(if for_list { policy_row(&p) } else { policy_object(c, &mut r, &p).await });
    }
    Ok(Reply::Json(envelope(if for_list { "RoleAssignmentPolicyRowResults:ECP" } else { "RoleAssignmentPolicyResults:ECP" }, &r, &out)))
}

async fn policy_object(c: &Ctx<'_>, _r: &mut Results, p: &Obj) -> String {
    let n = text(p, "Name");
    // AssignedEndUserRoles: the end-user roles of the policy
    let mut ids = Vec::new();
    let roles = list(p, "AssignedRoles");
    // the lookup of the roles' identities is not one of the cmdlets the service reports (lab: only `Get-RoleAssignmentPolicy`)
    let mut lookup = Results::default();
    if let Some(all) = c.run(&mut lookup, "Get-ManagementRole", vec![]).await {
        for o in all {
            let rn = text(&o, "Name");
            if matches!(o.iter().find(|(k, _)| k == "IsEndUserRole").map(|(_, v)| v), Some(V::Bool(true))) && roles.iter().any(|x| x.eq_ignore_ascii_case(&rn)) {
                ids.push(ident(&role_guid(&rn), &rn));
            }
        }
    }
    let caption = (c.string)("EditRoleAssignmentPolicyCaption").map(|t| t.replace("{0}", &n)).unwrap_or_else(|| n.clone());
    obj(
        "RoleAssignmentPolicy:ECP",
        vec![("Identity", ident(&text(p, "Guid"), &n)), ("Name", s(&n)), ("AssignedEndUserRoles", arr(ids)), ("CaptionText", s(&caption)), ("Description", s(&text(p, "Description")))],
    )
}

async fn policy_new(c: &Ctx<'_>, a: &Args) -> Result<Reply, Fault> {
    c.allowed("New-RoleAssignmentPolicy@W:Organization")?;
    let p = a.get("properties").ok_or_else(|| null_fault("properties"))?;
    let mut r = Results::default();
    let mut out = Vec::new();
    'run: {
        let mut params = vec![("Name", Value::Str(p.get("Name").and_then(serde_json::Value::as_str).unwrap_or("").to_owned()))];
        if let Some(d) = p.get("Description").and_then(serde_json::Value::as_str) {
            params.push(("Description", Value::Str(d.to_owned())));
        }
        // the cmdlet needs every role to be an end-user role: ECP sends `Roles` only when it is not empty
        if let Some(l) = id_array(p.get("Roles")).filter(|l| !l.is_empty()) {
            let Some(names) = role_names(c, &mut r, &l).await else { break 'run };
            params.push(("Roles", Value::List(names)));
        }
        if let Some(created) = c.run(&mut r, "New-RoleAssignmentPolicy", params).await {
            out.extend(created.iter().map(policy_row));
        }
    }
    Ok(Reply::Json(envelope("RoleAssignmentPolicyRowResults:ECP", &r, &out)))
}

async fn policy_set(c: &Ctx<'_>, a: &Args) -> Result<Reply, Fault> {
    c.allowed("Enterprise+Get-ManagementRoleAssignment@R:Organization+Get-RoleAssignmentPolicy?Identity@R:Organization+Set-RoleAssignmentPolicy?Identity+Get-ManagementRole@R:Organization+New-ManagementRoleAssignment@W:Organization+Remove-ManagementRoleAssignment?Identity@W:Organization")?;
    let (raw, _) = a.identity()?;
    let p = a.get("properties").ok_or_else(|| null_fault("properties"))?;
    let mut r = Results::default();
    let mut out = Vec::new();
    'run: {
        let Some(cur) = find_policy(c, &mut r, &raw).await else { break 'run };
        let pname = text(&cur, "Name");
        let new_name = p.get("Name").and_then(serde_json::Value::as_str).filter(|n| !n.is_empty());
        if new_name.is_some_and(|n| n != pname) {
            r.err("Renaming a role assignment policy is not supported by this server.");
            break 'run;
        }
        if let Some(d) = p.get("Description").and_then(serde_json::Value::as_str).filter(|d| !d.is_empty())
            && c.run(&mut r, "Set-RoleAssignmentPolicy", vec![("Identity", Value::Str(pname.clone())), ("Description", Value::Str(d.to_owned()))]).await.is_none()
        {
            break 'run;
        }
        // UpdateRoleAssignments: remove first, then add; a failure stops
        if let Some(wanted) = id_array(p.get("AssignedEndUserRoles")) {
            let Some(wanted) = role_names(c, &mut r, &wanted).await else { break 'run };
            let Some(now) = c.run(&mut r, "Get-RoleAssignmentPolicy", vec![("Identity", Value::Str(pname.clone()))]).await.and_then(|v| v.into_iter().next()) else { break 'run };
            let have: Vec<String> = list(&now, "AssignedRoles");
            for rn in have.iter().filter(|h| !wanted.iter().any(|w| w.eq_ignore_ascii_case(h))) {
                let Some(found) = c.run(&mut r, "Get-ManagementRoleAssignment", vec![("Role", Value::Str(rn.clone())), ("RoleAssignee", Value::Str(pname.clone()))]).await else { break 'run };
                for asg in found {
                    if c.run(&mut r, "Remove-ManagementRoleAssignment", vec![("Identity", Value::Str(text(&asg, "Name")))]).await.is_none() {
                        break 'run;
                    }
                }
            }
            for rn in wanted.iter().filter(|w| !have.iter().any(|h| h.eq_ignore_ascii_case(w))) {
                if c.run(&mut r, "New-ManagementRoleAssignment", vec![("Role", Value::Str(rn.clone())), ("Policy", Value::Str(pname.clone()))]).await.is_none() {
                    break 'run;
                }
            }
        }
        if let Some(n) = c.run(&mut r, "Get-RoleAssignmentPolicy", vec![("Identity", Value::Str(pname))]).await.and_then(|v| v.into_iter().next()) {
            out.push(policy_row(&n));
        }
    }
    Ok(Reply::Json(envelope("RoleAssignmentPolicyRowResults:ECP", &r, &out)))
}

/// Runs a call as the logged-on account (default deny: the cmdlets check the caller's roles). `None`: the service has no such method.
pub async fn serve(state: &ex_http::AppState, account: &ex_store::Account, dir: Option<&std::path::Path>, culture: &str, svc: &str, method: &str, body: &[u8]) -> Option<Result<String, Fault>> {
    serve_as(state, account, dir, culture, svc, method, body, false).await
}

/// The call a page makes while it renders (`Properties.OnPreRender`, `GroupedCheckBoxTree`, `WebServiceDropDown`): the same services and the
/// same role checks, plus `AdminRoleGroups.GetObjectForNew`, which is no service operation of the web (the HTTP route answers 404).
pub async fn serve_page(state: &ex_http::AppState, account: &ex_store::Account, dir: Option<&std::path::Path>, culture: &str, svc: &str, method: &str, body: &[u8]) -> Option<Result<String, Fault>> {
    serve_as(state, account, dir, culture, svc, method, body, true).await
}

#[allow(clippy::too_many_arguments)]
async fn serve_as(state: &ex_http::AppState, account: &ex_store::Account, dir: Option<&std::path::Path>, culture: &str, svc: &str, method: &str, body: &[u8], page: bool) -> Option<Result<String, Fault>> {
    let host = match crate::ddi::LiveHost::new(state, account).await {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!(error = %e, "ECP service: runspace could not be built");
            return Some(Err(Fault::denied()));
        }
    };
    let res = dir.map(crate::resources::Resources::for_dir);
    let culture = culture.to_owned();
    let core_dir = dir.map(std::path::Path::to_path_buf);
    let lookup = move |n: &str| match n.strip_prefix("core:") {
        Some(k) => core_dir.as_deref().and_then(|d| crate::resources::core_string(d, &culture, k)),
        None => res.as_ref().and_then(|r| r.strings(&culture, "Strings", n)),
    };
    let c = Ctx { host: &host, string: &lookup };
    if page && svc == "usersgroups/adminrolegroups.svc" && method.eq_ignore_ascii_case("getobjectfornew") {
        let args: serde_json::Value = serde_json::from_slice(body).ok()?;
        let serde_json::Value::Object(args) = args else { return None };
        return match admin_get_object_as(&c, &Args(args), false, true).await {
            Ok(Reply::Json(j)) => Some(Ok(j)),
            Err(e) => Some(Err(e)),
        };
    }
    call(&c, svc, method, body).await.transpose()
}
