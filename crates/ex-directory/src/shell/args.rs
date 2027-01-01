//! PowerShell-style argument parsing and binding for the cmdlets: `-Param value`, `-Switch`, `-Param:$true`,
//! comma lists, `@{Add=...;Remove=...}`, parameter sets, mandatory parameters and the binder's error texts.

use super::Error;
use std::collections::HashMap;

/// An enumeration parameter: the .NET type name and the names (the order of the error text).
#[derive(Debug)]
pub struct EnumDef {
    pub ty: &'static str,
    pub names: &'static [&'static str],
}

#[derive(Debug, Clone, Copy)]
pub enum Kind {
    /// A string (or any object the cmdlet looks up by text).
    Str,
    /// A list of strings (`a,b,c`).
    List,
    /// `System.Boolean` (`$true`, `$false`, `1`, `0`).
    Bool,
    /// `Nullable<bool>`.
    NBool,
    /// A switch (`-Shared`, `-Shared:$false`).
    Switch,
    /// `Nullable<int>` (range checked by the cmdlet, like Exchange's setters do).
    Int,
    /// One value of an enumeration.
    Enum(&'static EnumDef),
    /// A list of values of an enumeration.
    EnumList(&'static EnumDef),
    /// `Unlimited<uint>` (`ResultSize`): a number or `Unlimited`.
    Unlimited,
    /// `MultiValuedProperty`: a list, `$null`, or `@{Add=...;Remove=...}`.
    Multi,
}

#[derive(Debug, Clone, Copy)]
pub struct Param {
    pub name: &'static str,
    pub kind: Kind,
    /// Parameter sets the parameter belongs to; empty: all.
    pub sets: &'static [&'static str],
    /// Sets in which it is mandatory.
    pub mandatory: &'static [&'static str],
}

impl Param {
    pub const fn new(name: &'static str, kind: Kind) -> Param {
        Param {
            name,
            kind,
            sets: &[],
            mandatory: &[],
        }
    }
    pub const fn sets(mut self, sets: &'static [&'static str]) -> Param {
        self.sets = sets;
        self
    }
    pub const fn mandatory(mut self, sets: &'static [&'static str]) -> Param {
        self.mandatory = sets;
        self
    }
    /// Mandatory in every set.
    pub const fn req(mut self) -> Param {
        self.mandatory = &["*"];
        self
    }
}

pub const fn p(name: &'static str, kind: Kind) -> Param {
    Param::new(name, kind)
}

#[derive(Debug)]
pub struct Spec {
    pub cmdlet: &'static str,
    pub params: &'static [Param],
    /// Parameter set names, the default first. Empty: a single set.
    pub sets: &'static [&'static str],
    /// Names of the positional parameters, in order.
    pub positional: &'static [&'static str],
}

/// A bound `MultiValuedProperty` value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Multi {
    /// Replace the whole list (`a,b`, or `$null` for an empty list).
    pub replace: Option<Vec<String>>,
    pub add: Vec<String>,
    pub remove: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    Str(String),
    List(Vec<String>),
    Bool(bool),
    Null,
    Int(i64),
    Multi(Multi),
}

/// The arguments of one cmdlet call after binding.
#[derive(Debug, Default)]
pub struct Bound {
    vals: HashMap<&'static str, Val>,
    /// The parameter set that was chosen (empty for single-set cmdlets).
    pub set: &'static str,
}

impl Bound {
    /// Moves the value given for `from` to `to` (a cmdlet that is another one with other parameter names).
    pub(super) fn rename(&mut self, from: &str, to: &'static str) {
        if let Some(v) = self.vals.remove(from) {
            self.vals.insert(to, v);
        }
    }
    pub fn has(&self, name: &str) -> bool {
        self.vals.contains_key(name)
    }
    pub fn get(&self, name: &str) -> Option<&Val> {
        self.vals.get(name)
    }
    /// A string parameter (`None` when absent or `$null`).
    pub fn str(&self, name: &str) -> Option<&str> {
        match self.vals.get(name) {
            Some(Val::Str(s)) => Some(s),
            Some(Val::List(l)) => l.first().map(String::as_str),
            _ => None,
        }
    }
    pub fn list(&self, name: &str) -> Vec<String> {
        match self.vals.get(name) {
            Some(Val::List(l)) => l.clone(),
            Some(Val::Str(s)) => vec![s.clone()],
            Some(Val::Multi(m)) => m.replace.clone().unwrap_or_default(),
            _ => Vec::new(),
        }
    }
    pub fn bool(&self, name: &str) -> Option<bool> {
        match self.vals.get(name) {
            Some(Val::Bool(b)) => Some(*b),
            _ => None,
        }
    }
    /// A switch is on when given without `:$false`.
    pub fn switch(&self, name: &str) -> bool {
        matches!(self.vals.get(name), Some(Val::Bool(true)))
    }
    pub fn int(&self, name: &str) -> Option<i64> {
        match self.vals.get(name) {
            Some(Val::Int(n)) => Some(*n),
            _ => None,
        }
    }
    pub fn multi(&self, name: &str) -> Option<&Multi> {
        match self.vals.get(name) {
            Some(Val::Multi(m)) => Some(m),
            _ => None,
        }
    }
    /// `$null` was given.
    pub fn is_null(&self, name: &str) -> bool {
        matches!(self.vals.get(name), Some(Val::Null))
    }
    /// Names of the parameters that were given, in no particular order.
    pub fn names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.vals.keys().copied()
    }
}

#[derive(Debug, Clone)]
enum Raw {
    /// A parameter with the values after it (`-Name a b`) or attached (`-Name:a`).
    Named {
        name: String,
        values: Vec<String>,
        attached: bool,
    },
    Positional(String),
}

fn is_param_token(t: &str) -> bool {
    let mut c = t.chars();
    c.next() == Some('-') && c.next().is_some_and(|ch| ch.is_ascii_alphabetic())
}

fn tokenize(args: &[String]) -> Vec<Raw> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if is_param_token(a) {
            let body = &a[1..];
            if let Some((name, value)) = body.split_once(':') {
                out.push(Raw::Named {
                    name: name.to_owned(),
                    values: vec![value.to_owned()],
                    attached: true,
                });
                i += 1;
                continue;
            }
            let mut values = Vec::new();
            i += 1;
            while i < args.len() && !is_param_token(&args[i]) {
                values.push(args[i].clone());
                i += 1;
            }
            out.push(Raw::Named {
                name: body.to_owned(),
                values,
                attached: false,
            });
        } else {
            out.push(Raw::Positional(a.clone()));
            i += 1;
        }
    }
    out
}

/// Splits `a,b, c` into its items, with quotes removed.
pub fn split_list(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in s.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => quote = Some(ch),
            (None, ',') => {
                out.push(std::mem::take(&mut cur).trim().to_owned());
            }
            (None, c) => cur.push(c),
        }
    }
    out.push(cur.trim().to_owned());
    out.retain(|x| !x.is_empty());
    out
}

fn unquote(s: &str) -> String {
    let t = s.trim();
    for q in ['\'', '"'] {
        if t.len() >= 2 && t.starts_with(q) && t.ends_with(q) {
            return t[1..t.len() - 1].replace(&format!("{q}{q}"), &q.to_string());
        }
    }
    // Not quoted: a trailing blank stays (a prefix like `[EXT] `).
    s.trim_start().to_owned()
}

/// `@{Add="a","b";Remove='c'}`.
fn parse_hash(s: &str, param: &str) -> Result<Multi, Error> {
    let body = s.trim().strip_prefix("@{").and_then(|b| b.strip_suffix('}')).ok_or_else(|| Error::new(format!("Cannot process argument transformation on parameter '{param}'. Cannot convert the \"{s}\" value of type \"System.String\" to type \"Microsoft.Exchange.Data.MultiValuedProperty\".")))?;
    let mut m = Multi::default();
    // `;` separates the entries, except inside quotes (`@{Add="smtp:contoso.com;5"}`).
    let mut parts: Vec<String> = vec![String::new()];
    let mut quote: Option<char> = None;
    for ch in body.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (None, '\'' | '"') => quote = Some(ch),
            (None, ';') => {
                parts.push(String::new());
                continue;
            }
            _ => {}
        }
        parts.last_mut().expect("one part").push(ch);
    }
    for part in &parts {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((k, v)) = part.split_once('=') else {
            return Err(Error::new(format!(
                "Cannot process argument transformation on parameter '{param}'. The hash table entry \"{part}\" is not of the form key=value."
            )));
        };
        let items = split_list(v);
        match k.trim().to_ascii_lowercase().as_str() {
            "add" => m.add.extend(items),
            "remove" => m.remove.extend(items),
            other => {
                return Err(Error::new(format!(
                    "Cannot process argument transformation on parameter '{param}'. The key \"{other}\" is not valid; use \"Add\" and \"Remove\"."
                )));
            }
        }
    }
    Ok(m)
}

fn convert_error(p: &Param, v: &str, ty: &str, detail: &str) -> Error {
    Error::new(format!(
        "Cannot process argument transformation on parameter '{}'. Cannot convert value \"{v}\" to type \"{ty}\". {detail}",
        p.name
    ))
    .with_param(p.name)
}

fn enum_name(def: &EnumDef, v: &str) -> Option<&'static str> {
    def.names
        .iter()
        .find(|n| n.eq_ignore_ascii_case(v.trim()))
        .copied()
}

fn enum_detail(def: &EnumDef, v: &str) -> String {
    // .NET `Enum.Parse` of `""` through the PowerShell converter (lab: every enum parameter given `""`)
    if v.is_empty() {
        return format!(
            "Error: \"The identifier name  cannot be processed because it is either too similar or identical to the following enumerator names: {}. Use a more specific identifier name.\"",
            def.names.join(", ")
        );
    }
    format!(
        "Error: \"Unable to match the identifier name {v} to a valid enumerator name. Specify one of the following enumerator names and try again:\n{}\"",
        def.names.join(", ")
    )
}

fn parse_bool(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "$true" | "true" | "1" => Some(true),
        "$false" | "false" | "0" => Some(false),
        _ => v.trim().parse::<f64>().ok().map(|n| n != 0.0),
    }
}

/// Plain `string` parameters take an empty text (`Set-User -City ''` clears the city); PowerShell refuses `""` only for a
/// mandatory parameter (`New-Mailbox -Name ''`) and the cmdlets' validators refuse it for the others (`Name`, `DisplayName`, `Alias`,
/// the typed ones). The names are those the lab accepts: `Set-<X> -Identity <none> -<Param> ''` of every `Set-` cmdlet answered
/// "object not found" (the binding passed), not a binding error.
fn empty_text_ok(p: &Param) -> bool {
    // the `SecureString` parameters of `Set-Mailbox` take an empty one (length 0: not set); the URL parameters of the
    // virtual directories are refused by their own check (lab text)
    p.mandatory.is_empty() && (EMPTY_TEXT_PARAMS.contains(&p.name) || matches!(p.name, "OldPassword" | "NewPassword" | "InternalUrl" | "ExternalUrl" | "ContactEmail" | "DirectoryUrl" | "HttpListen" | "RootCertificateFile"))
}

/// What the lab answers for `""` to a parameter that refuses it (`Set-<X> -<Param> ''`, svc-rea sessions 2026-12-23 and -24). A
/// mandatory parameter is PowerShell's own refusal; the others are the cmdlet's validator or the type's converter
/// ([`super::binding_texts`]).
fn empty_error(cmdlet: &str, p: &Param) -> Error {
    if p.name == "Filter" {
        return Error::new("Cannot validate argument on parameter 'Filter'. The argument is null or empty. Provide an argument that is not null or empty, and then try the command again.").with_param(p.name);
    }
    let id_type = |ty: &str| {
        format!("Cannot process argument transformation on parameter '{}'. Cannot convert value \"\" to type \"{ty}\". Error: \"Parameter values of type {ty} can't be empty. Specify a value, and try again.\r\nParameter name: identity\"", p.name)
    };
    let m = if !p.mandatory.is_empty() {
        None
    } else {
        // the lab's answer for this cmdlet, else the one the parameter's type gives on the other cmdlets
        super::binding_texts::empty_message(cmdlet, p.name).or_else(|| match p.name {
            "Name" => Some("Cannot validate argument on parameter 'Name'. The argument is null or empty. Provide an argument that is not null or empty, and then try the command again.".to_owned()),
            "DisplayName" | "Alias" => Some(format!("Cannot bind parameter '{0}' to the target. Exception setting \"{0}\": \"The property {0} can't be empty.\"", p.name)),
            "CountryOrRegion" => Some("Cannot process argument transformation on parameter 'CountryOrRegion'. Cannot convert value \"\" to type \"Microsoft.Exchange.Data.Directory.CountryInfo\". Error: \"Value cannot be null.\r\nParameter name: name\"".to_owned()),
            "Manager" => Some(id_type("Microsoft.Exchange.Configuration.Tasks.UserContactIdParameter")),
            "ManagedBy" => Some(id_type("Microsoft.Exchange.Configuration.Tasks.GeneralRecipientIdParameter")),
            _ => None,
        })
    };
    Error::new(m.unwrap_or_else(|| format!("Cannot bind argument to parameter '{}' because it is an empty string.", p.name))).with_param(p.name)
}

const EMPTY_TEXT_PARAMS: &[&str] = &[
    "AdditionalResponse", "Banner", "City", "Comment",
    "Comments", "Company", "CustomAttribute1", "CustomAttribute10", "CustomAttribute11", "CustomAttribute12",
    "CustomAttribute13", "CustomAttribute14", "CustomAttribute15", "CustomAttribute2", "CustomAttribute3",
    "CustomAttribute4", "CustomAttribute5", "CustomAttribute6", "CustomAttribute7", "CustomAttribute8",
    "CustomAttribute9", "DeclineMeetingMessage", "Department", "Description",
    "ExceptIfFlaggedForAction", "ExternalMessage", "Fax", "FirstName", "FlaggedForAction", "HomePhone",
    "Initials", "InternalMessage", "LastName", "MailTip", "MobilePhone",
    "Notes", "OOFEventSubject", "Office", "OtaNotificationMailInsert", "Phone", "PostalCode",
    "SignatureHtml", "SignatureText", "SignatureTextOnMobile", "StateOrProvince", "StreetAddress",
    "Title", "UserMailInsert", "WebPage",
];

/// `Cannot convert value "System.String" to type "System.Boolean". ..`: the binder names the type of the value, not the value
/// (lab: every `Boolean` parameter given `""` or `zz`; `Set-RoleAssignmentPolicy -IsDefault` is a switch there).
fn bool_error(cmdlet: &str, p: &Param) -> Error {
    let ty = match p.kind {
        // the parameters the lab declares `Nullable<bool>` (the other `NBool` of exmail are plain `Boolean` there)
        Kind::NBool if matches!(p.name, "UseDatabaseQuotaDefaults" | "TNEFEnabled" | "EwsEnabled" | "EwsAllowOutlook" | "EwsAllowMacOutlook" | "EwsAllowEntourage") => "System.Nullable`1[System.Boolean]",
        Kind::Bool if cmdlet == "Set-RoleAssignmentPolicy" && p.name == "IsDefault" => "System.Management.Automation.SwitchParameter",
        _ => "System.Boolean",
    };
    convert_error(p, "System.String", ty, "Boolean parameters accept only Boolean values and numbers, such as $True, $False, 1 or 0.")
}

/// A text for an `Int32` parameter. PowerShell converts `""` to 0 (lab: `-MaxHopCount ''` is "The property, (0), is out of
/// range"), except where the parameter has its own type.
fn int_value(p: &Param, v: &str) -> Result<i64, Error> {
    let ty = match p.name {
        "SCLOver" | "SetSCL" | "ExceptIfSCLOver" => "Microsoft.Exchange.Data.SclValue",
        "MailTipsLargeAudienceThreshold" => "System.UInt32",
        _ => "System.Int32",
    };
    if v.is_empty() && ty != "Microsoft.Exchange.Data.SclValue" {
        return Ok(0);
    }
    v.trim().parse::<i64>().map_err(|_| convert_error(p, v, ty, "Error: \"Input string was not in a correct format.\""))
}

/// `Unlimited<int>` (`Unlimited<uint>` for `-ResultSize`): a number or `Unlimited`.
fn unlimited_value(p: &Param, v: &str) -> Result<i64, Error> {
    if v.eq_ignore_ascii_case("unlimited") {
        return Ok(-1);
    }
    let ty = if p.name == "ResultSize" { "Microsoft.Exchange.Data.Unlimited`1[System.UInt32]" } else { "Microsoft.Exchange.Data.Unlimited`1[System.Int32]" };
    let n = v.trim().parse::<u32>().map_err(|_| convert_error(p, v, ty, "Error: \"Input string was not in a correct format.\""))?;
    if n == 0 && p.name == "ResultSize" {
        return Err(zero_result_size());
    }
    Ok(i64::from(n))
}

/// A `[Flags]` or enum parameter refusing a name: an array parameter (`Get-`) nests the element's error, a `[Flags]` value of a
/// `Set-`/`New-` cmdlet is one enum value.
fn enum_error(cmdlet: &str, p: &Param, def: &EnumDef, v: &str) -> Error {
    if p.name == "IISAuthenticationMethods" {
        let ty = def.ty;
        return convert_error(p, v, &format!("Microsoft.Exchange.Data.MultiValuedProperty`1[{ty}]"), &format!(
            "Error: \"Failed to convert {v} from System.String to {ty}. Error: Error while converting string '{v}' to result type {ty}: Conversion failed due to invalid enumeration value. Please specify one of the following enumeration values and try again. The possible enumeration values are \"{}\".\"",
            def.names.join(", ")
        ));
    }
    if matches!(p.kind, Kind::EnumList(_)) && cmdlet.starts_with("Get-") {
        return Error::new(format!(
            "Cannot process argument transformation on parameter '{}'. Cannot convert value \"{v}\" to type \"{ty}[]\". Error: \"Cannot convert value \"{v}\" to type \"{ty}\". {}\"",
            p.name,
            enum_detail(def, v),
            ty = def.ty,
        ))
        .with_param(p.name);
    }
    convert_error(p, v, def.ty, &enum_detail(def, v))
}

fn convert(cmdlet: &str, p: &Param, values: &[String], attached: bool) -> Result<Val, Error> {
    let first = values.first().map(String::as_str);
    let is_null = first.is_some_and(|v| v.trim().eq_ignore_ascii_case("$null"));
    match p.kind {
        Kind::Switch => match first {
            None => Ok(Val::Bool(true)),
            Some(v) if attached => parse_bool(v).map(Val::Bool).ok_or_else(|| {
                Error::new(format!("Cannot process argument transformation on parameter '{}'. Cannot convert value \"{v}\" to type \"System.Management.Automation.SwitchParameter\". Error: \"Invalid cast from 'System.String' to 'System.Management.Automation.SwitchParameter'.\"", p.name)).with_param(p.name)
            }),
            Some(_) => Ok(Val::Bool(true)),
        },
        _ if values.is_empty() => Err(Error::new(format!("Missing an argument for parameter '{}'. Specify a parameter of type 'System.Object' and try again.", p.name)).with_param(p.name)),
        Kind::Str => {
            if is_null {
                return Ok(Val::Null);
            }
            let v = unquote(&values.join(" "));
            if v.is_empty() && !empty_text_ok(p) {
                return Err(empty_error(cmdlet, p));
            }
            Ok(Val::Str(v))
        }
        Kind::List => {
            if is_null {
                return Ok(Val::Null);
            }
            Ok(Val::List(values.iter().flat_map(|v| split_list(v)).collect()))
        }
        Kind::Bool | Kind::NBool => {
            if is_null && matches!(p.kind, Kind::NBool) {
                return Ok(Val::Null);
            }
            let v = unquote(first.unwrap_or_default());
            parse_bool(&v).map(Val::Bool).ok_or_else(|| bool_error(cmdlet, p))
        }
        Kind::Int => {
            if is_null {
                return Ok(Val::Null);
            }
            int_value(p, &unquote(first.unwrap_or_default())).map(Val::Int)
        }
        Kind::Unlimited => unlimited_value(p, &unquote(first.unwrap_or_default())).map(Val::Int),
        Kind::Enum(def) => {
            let v = unquote(first.unwrap_or_default());
            match enum_name(def, &v) {
                Some(n) => Ok(Val::Str(n.to_owned())),
                None => Err(enum_error(cmdlet, p, def, &v)),
            }
        }
        Kind::EnumList(def) => {
            let mut out = Vec::new();
            let items: Vec<String> = values.iter().flat_map(|v| split_list(v)).collect();
            if items.is_empty() {
                return Err(enum_error(cmdlet, p, def, ""));
            }
            for v in items {
                match enum_name(def, &v) {
                    Some(n) => out.push(n.to_owned()),
                    None => return Err(enum_error(cmdlet, p, def, &v)),
                }
            }
            Ok(Val::List(out))
        }
        Kind::Multi => {
            if is_null {
                return Ok(Val::Multi(Multi { replace: Some(Vec::new()), ..Default::default() }));
            }
            let joined = values.join(" ");
            if joined.trim_start().starts_with("@{") {
                return parse_hash(&joined, p.name).map(Val::Multi);
            }
            Ok(Val::Multi(Multi { replace: Some(values.iter().flat_map(|v| split_list(v)).collect()), ..Default::default() }))
        }
    }
}

fn lookup(spec: &Spec, name: &str) -> Result<&'static Param, Error> {
    // `Param` entries are 'static in every spec table.
    let p: &'static [Param] = unsafe_static(spec.params);
    if let Some(x) = p.iter().find(|x| x.name.eq_ignore_ascii_case(name)) {
        return Ok(x);
    }
    let matches: Vec<&Param> = p
        .iter()
        .filter(|x| x.name.len() >= name.len() && x.name[..name.len()].eq_ignore_ascii_case(name))
        .collect();
    match matches.as_slice() {
        [one] => Ok(one),
        [] => Err(Error::new(format!(
            "A parameter cannot be found that matches parameter name '{name}'."
        ))),
        many => Err(Error::new(format!(
            "Parameter cannot be processed because the parameter name '{name}' is ambiguous. Possible matches include: {}.",
            many.iter()
                .map(|x| format!("-{}", x.name))
                .collect::<Vec<_>>()
                .join(" ")
        ))),
    }
}

fn unsafe_static(p: &'static [Param]) -> &'static [Param] {
    p
}

/// Binds `args` to the parameters of the cmdlet.
// The PowerShell parameter binder (named, positional, parameter set resolution, mandatory parameters).
pub fn bind(spec: &'static Spec, args: &[String]) -> Result<Bound, Error> {
    let mut bound = Bound::default();
    let mut positional_names = spec.positional.iter();
    let mut used: Vec<&'static Param> = Vec::new();
    for raw in tokenize(args) {
        match raw {
            Raw::Named {
                name,
                values,
                attached,
            } => {
                let p = lookup(spec, &name)?;
                let v = convert(spec.cmdlet, p, &values, attached)?;
                if bound.vals.insert(p.name, v).is_some() {
                    return Err(Error::new(format!(
                        "Cannot bind parameter because parameter '{}' is specified more than once. To provide multiple values to parameters that can accept multiple values, use the array syntax. For example, \"-parameter value1,value2,value3\".",
                        p.name
                    )));
                }
                used.push(p);
            }
            Raw::Positional(v) => {
                let Some(name) = positional_names
                    .by_ref()
                    .find(|n| !bound.vals.contains_key(**n))
                else {
                    return Err(Error::new(format!(
                        "A positional parameter cannot be found that accepts argument '{v}'."
                    )));
                };
                let p = lookup(spec, name)?;
                bound.vals.insert(p.name, convert(spec.cmdlet, p, &[v], true)?);
                used.push(p);
            }
        }
    }
    finish(spec, bound, used)
}

/// A parameter value of a caller that is not a command line: typed, never re-tokenized.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Str(String),
    Bool(bool),
    Int(i64),
    /// A list (`-Members a,b`): the items as given, not split at commas.
    List(Vec<String>),
    /// A `Hashtable` `@{Add=...;Remove=...}` passed as an object (ECP's `DDIHelper.ConvertToAddHashTable`).
    Table { add: Vec<String>, remove: Vec<String> },
}

fn convert_value(cmdlet: &str, p: &Param, v: &Value) -> Result<Val, Error> {
    let bad = |ty: &str, shown: String| convert_error(p, &shown, ty, "").with_param(p.name);
    let shown = |v: &Value| match v {
        Value::Null => "$null".to_owned(),
        Value::Str(s) => s.clone(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_owned(),
        Value::Int(n) => n.to_string(),
        Value::List(l) => l.join(","),
        Value::Table { .. } => "System.Collections.Hashtable".to_owned(),
    };
    match (&p.kind, v) {
        (Kind::Switch | Kind::Bool, Value::Bool(b)) | (Kind::NBool, Value::Bool(b)) => Ok(Val::Bool(*b)),
        (Kind::NBool | Kind::Str | Kind::List | Kind::Int | Kind::Unlimited | Kind::Enum(_) | Kind::EnumList(_), Value::Null) => Ok(Val::Null),
        (Kind::Multi, Value::Null) => Ok(Val::Multi(Multi { replace: Some(Vec::new()), ..Default::default() })),
        (Kind::Str, Value::Str(s)) => {
            // Plain `string` parameters (no `ValidateNotNullOrEmpty`/identity type) take an empty text: the mail inserts of the
            // ActiveSync organization settings (lab `SetObject` of `ActiveSyncSettings.svc` sends `UserMailInsert=""`).
            if s.is_empty() && !empty_text_ok(p) {
                return Err(empty_error(cmdlet, p));
            }
            Ok(Val::Str(s.clone()))
        }
        // PowerShell converts a number to the text of a `String` or `Unlimited<int>` parameter.
        (Kind::Str, Value::Int(n)) => Ok(Val::Str(n.to_string())),
        (Kind::List, Value::List(l)) => Ok(Val::List(l.clone())),
        (Kind::List, Value::Str(s)) => Ok(Val::List(vec![s.clone()])),
        (Kind::Multi, Value::Table { add, remove }) => Ok(Val::Multi(Multi { add: add.clone(), remove: remove.clone(), ..Default::default() })),
        (Kind::Multi, Value::List(l)) => Ok(Val::Multi(Multi { replace: Some(l.clone()), ..Default::default() })),
        (Kind::Multi, Value::Str(s)) => Ok(Val::Multi(Multi { replace: Some(vec![s.clone()]), ..Default::default() })),
        (Kind::Int, Value::Int(n)) => Ok(Val::Int(*n)),
        // PowerShell converts a numeric string to the parameter's `Int32` (the control panel sends its text boxes as strings).
        (Kind::Int, Value::Str(s)) => int_value(p, s).map(Val::Int),
        // The tasks with a `ResultSize` refuse 0 (`Strings.ErrorInvalidResultSize`: checked at validation, seen by every caller)
        (Kind::Unlimited, Value::Int(0)) if p.name == "ResultSize" => Err(zero_result_size()),
        (Kind::Unlimited, Value::Int(n)) if *n >= -1 => Ok(Val::Int(*n)),
        (Kind::Unlimited, Value::Str(s)) => unlimited_value(p, s).map(Val::Int),
        (Kind::Enum(def), Value::Str(s)) => enum_name(def, s).map(|n| Val::Str(n.to_owned())).ok_or_else(|| enum_error(cmdlet, p, def, s)),
        // PowerShell binds a scalar to an array parameter as a one-item array (ECP sends `-AccessRights FullAccess`).
        // A `[Flags]` enum takes `A,B` in one string (the dialog posts `IncludedRecipients` as `MailboxUsers,MailContacts`): one item per name.
        (Kind::EnumList(def), Value::Str(s)) if def.ty.ends_with(".WellKnownRecipientType") && s.contains(',') => {
            let mut out = Vec::new();
            for x in s.split(',').map(str::trim) {
                out.push(enum_name(def, x).ok_or_else(|| convert_error(p, s, def.ty, &enum_detail(def, x)).with_param(p.name))?.to_owned());
            }
            Ok(Val::List(out))
        }
        (Kind::EnumList(def), Value::Str(s)) => enum_name(def, s).map(|n| Val::List(vec![n.to_owned()])).ok_or_else(|| if p.name == "IISAuthenticationMethods" { enum_error(cmdlet, p, def, s) } else { convert_error(p, s, def.ty, &enum_detail(def, s)).with_param(p.name) }),
        (Kind::EnumList(def), Value::List(l)) => {
            let mut out = Vec::new();
            for x in l {
                out.push(enum_name(def, x).ok_or_else(|| convert_error(p, x, def.ty, &enum_detail(def, x)).with_param(p.name))?.to_owned());
            }
            Ok(Val::List(out))
        }
        (Kind::Bool | Kind::NBool | Kind::Switch, Value::Str(s)) => parse_bool(s).map(Val::Bool).ok_or_else(|| bool_error(cmdlet, p)),
        (k, v) => Err(bad(
            match k {
                Kind::Str => "System.String",
                Kind::List | Kind::Multi | Kind::EnumList(_) => "System.String[]",
                Kind::Bool | Kind::NBool | Kind::Switch => "System.Boolean",
                Kind::Int | Kind::Unlimited => "System.Int32",
                Kind::Enum(d) => d.ty,
            },
            shown(v),
        )),
    }
}

/// Binds typed values to the parameters of the cmdlet: the same name lookup, parameter sets and mandatory checks as [`bind`].
pub fn bind_values(spec: &'static Spec, args: &[(String, Value)]) -> Result<Bound, Error> {
    let mut bound = Bound::default();
    let mut used: Vec<&'static Param> = Vec::new();
    for (name, v) in args {
        let p = lookup(spec, name)?;
        let val = convert_value(spec.cmdlet, p, v)?;
        // PowerShell's binder: `$null` for a mandatory parameter is refused (`ParameterBindingException`,
        // ParameterArgumentValidationErrorNullNotAllowed); the control panel's DDI engine passes an empty column as `$null`.
        if matches!(val, Val::Null) && !p.mandatory.is_empty() {
            return Err(Error::new(format!("Cannot bind argument to parameter '{}' because it is null.", p.name)).with_param(p.name));
        }
        if bound.vals.insert(p.name, val).is_some() {
            return Err(Error::new(format!("Cannot bind parameter because parameter '{}' is specified more than once. To provide multiple values to parameters that can accept multiple values, use the array syntax. For example, \"-parameter value1,value2,value3\".", p.name)).with_param(p.name));
        }
        used.push(p);
    }
    finish(spec, bound, used)
}

fn finish(spec: &'static Spec, mut bound: Bound, used: Vec<&'static Param>) -> Result<Bound, Error> {
    // Parameter set resolution.
    let in_set = |p: &Param, set: &str| p.sets.is_empty() || p.sets.contains(&set);
    let sets: &[&'static str] = if spec.sets.is_empty() {
        &[""]
    } else {
        spec.sets
    };
    let mut candidates: Vec<&'static str> = sets
        .iter()
        .copied()
        .filter(|s| used.iter().all(|p| in_set(p, s)))
        .collect();
    // PowerShell drops a set whose mandatory parameters were not given when another candidate has them all.
    if candidates.len() > 1 {
        let satisfied: Vec<&'static str> = candidates
            .iter()
            .copied()
            .filter(|s| {
                spec.params.iter().all(|p| {
                    !(p.mandatory.contains(s) && !p.mandatory.contains(&"*"))
                        || used.iter().any(|u| u.name == p.name)
                })
            })
            .collect();
        if !satisfied.is_empty() {
            candidates = satisfied;
        }
    }
    if candidates.is_empty() {
        return Err(Error::new(
            "Parameter set cannot be resolved using the specified named parameters.",
        ));
    }
    // A set that has a parameter only it has is preferred; otherwise the default set (the first) when it is a candidate.
    let exclusive: Vec<&'static str> = candidates
        .iter()
        .copied()
        .filter(|s| {
            used.iter()
                .any(|p| !p.sets.is_empty() && p.sets.contains(s) && p.sets.len() < sets.len())
        })
        .collect();
    let chosen = match exclusive.as_slice() {
        [one] => *one,
        [] if candidates.contains(&sets[0]) => sets[0],
        [] if candidates.len() == 1 => candidates[0],
        _ => {
            if candidates.contains(&sets[0]) && exclusive.is_empty() {
                sets[0]
            } else {
                return Err(Error::new(
                    "Parameter set cannot be resolved using the specified named parameters.",
                ));
            }
        }
    };
    bound.set = chosen;
    let missing: Vec<&str> = spec
        .params
        .iter()
        .filter(|p| {
            in_set(p, chosen)
                && (p.mandatory.contains(&"*") || p.mandatory.contains(&chosen))
                && !bound.vals.contains_key(p.name)
        })
        .map(|p| p.name)
        .collect();
    if !missing.is_empty() {
        return Err(Error::new(format!(
            "Cannot process command because of one or more missing mandatory parameters: {}.",
            missing.join(", ")
        ))
        .with_param(missing[0]));
    }
    Ok(bound)
}

/// `-ResultSize 0`: "The Result size must be greater than 0 or 'Unlimited'" (lab: `Get-Recipient`, `Get-Mailbox`).
fn zero_result_size() -> Error {
    Error::new("The Result size must be greater than 0 or 'Unlimited'")
}

/// The .NET date parser's reason for a text it cannot read: a text that starts with a word that is no month, day or `AM`/`PM`
/// names that word's position (lab: `zz`), else the general one.
pub(crate) fn date_reason(text: &str) -> &'static str {
    const WORDS: [&str; 40] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec", "january", "february", "march", "april", "june", "july", "august", "september", "october",
        "november", "december", "mon", "tue", "wed", "thu", "fri", "sat", "sun", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday", "am", "pm", "gmt",
    ];
    let word: String = text.chars().take_while(char::is_ascii_alphabetic).take(16).collect::<String>().to_ascii_lowercase();
    if word.len() > 1 && word != "t" && !WORDS.contains(&word.as_str()) {
        "The string was not recognized as a valid DateTime. There is an unknown word starting at index 0."
    } else {
        "String was not recognized as a valid DateTime."
    }
}

#[cfg(test)]
mod lab_binding {
    use super::*;

    /// `Set-<X> -Identity <none> -<P> <value> -WhatIf` of every typed parameter on the lab (`cmdlet|parameter|kind|value|answer`).
    const LAB: &str = include_str!("../../tests/data/binding-lab.txt");
    /// The same of the `New-<X>` cmdlets (no `-Identity`).
    const LAB_NEW: &str = include_str!("../../tests/data/binding-lab-new.txt");

    #[test]
    fn typed_parameters_answer_like_the_lab() {
        let mut wrong = Vec::new();
        let mut checked = 0;
        for line in LAB.lines().chain(LAB_NEW.lines()) {
            let f: Vec<&str> = line.splitn(5, '|').collect();
            let [cmdlet, param, _, value, answer] = f[..] else { continue };
            let Some((_, spec)) = super::super::specs::find(cmdlet) else { continue };
            let Some(p) = spec.params.iter().find(|p| p.name == param) else { continue };
            // the lab's role set lacks the parameter: nothing to compare
            if answer.starts_with("A parameter cannot be found") {
                continue;
            }
            let bound = bind_values(spec, &[(param.to_owned(), Value::Str(value.to_owned()))]);
            let binder = ["Cannot process argument transformation", "Cannot validate argument", "Parameter set cannot be resolved"].iter().any(|s| answer.starts_with(s))
                || (answer.starts_with("Cannot bind parameter") && !answer.contains("is out of range"));
            let got = bound.err().map(|e| e.0).filter(|m| !m.starts_with("Cannot process command because of one or more missing mandatory"));
            // exmail has no `XMSWLHeader` device characteristic, so its enum texts do not list it
            if param == "Characteristic" && answer.contains("XMSWLHeader") {
                continue;
            }
            checked += 1;
            // the texts of `Str` parameters given a non-empty text come from the cmdlet's own parser, after binding
            if matches!(p.kind, Kind::Str | Kind::Multi | Kind::List) && !value.is_empty() {
                continue;
            }
            let want = binder.then(|| answer.replace("\\r\\n", "\n"));
            let got = got.map(|m| m.replace("\r\n", "\n"));
            if got != want {
                wrong.push(format!("{cmdlet} -{param} '{value}':\n  lab  {want:?}\n  ours {got:?}"));
            }
        }
        assert!(checked > 600, "{checked}");
        assert!(wrong.is_empty(), "{} of {checked}:\n{}", wrong.len(), wrong.join("\n"));
    }
}
