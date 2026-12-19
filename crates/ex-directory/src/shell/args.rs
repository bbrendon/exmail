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
}

fn enum_name(def: &EnumDef, v: &str) -> Option<&'static str> {
    def.names
        .iter()
        .find(|n| n.eq_ignore_ascii_case(v.trim()))
        .copied()
}

fn enum_detail(def: &EnumDef, v: &str) -> String {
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

fn convert(p: &Param, values: &[String], attached: bool) -> Result<Val, Error> {
    let first = values.first().map(String::as_str);
    let is_null = first.is_some_and(|v| v.trim().eq_ignore_ascii_case("$null"));
    match p.kind {
        Kind::Switch => match first {
            None => Ok(Val::Bool(true)),
            Some(v) if attached => parse_bool(v).map(Val::Bool).ok_or_else(|| {
                Error::new(format!("Cannot process argument transformation on parameter '{}'. Cannot convert value \"{v}\" to type \"System.Management.Automation.SwitchParameter\". Error: \"Invalid cast from 'System.String' to 'System.Management.Automation.SwitchParameter'.\"", p.name))
            }),
            Some(_) => Ok(Val::Bool(true)),
        },
        _ if values.is_empty() => Err(Error::new(format!("Missing an argument for parameter '{}'. Specify a parameter of type 'System.Object' and try again.", p.name))),
        Kind::Str => {
            if is_null {
                return Ok(Val::Null);
            }
            let v = unquote(&values.join(" "));
            if v.is_empty() {
                return Err(Error::new(format!("Cannot bind argument to parameter '{}' because it is an empty string.", p.name)));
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
            let ty = if matches!(p.kind, Kind::Bool) { "System.Boolean" } else { "System.Nullable`1[System.Boolean]" };
            parse_bool(&v).map(Val::Bool).ok_or_else(|| convert_error(p, &v, ty, "Boolean parameters accept only Boolean values and numbers, such as $True, $False, 1 or 0."))
        }
        Kind::Int => {
            if is_null {
                return Ok(Val::Null);
            }
            let v = unquote(first.unwrap_or_default());
            v.trim().parse::<i64>().map(Val::Int).map_err(|_| convert_error(p, &v, "System.Nullable`1[System.Int32]", "Error: \"Input string was not in a correct format.\""))
        }
        Kind::Unlimited => {
            let v = unquote(first.unwrap_or_default());
            if v.eq_ignore_ascii_case("unlimited") {
                return Ok(Val::Int(-1));
            }
            v.trim().parse::<u32>().map(|n| Val::Int(i64::from(n))).map_err(|_| convert_error(p, &v, "Microsoft.Exchange.Data.Unlimited`1[System.UInt32]", "Error: \"Input string was not in a correct format.\""))
        }
        Kind::Enum(def) => {
            let v = unquote(first.unwrap_or_default());
            match enum_name(def, &v) {
                Some(n) => Ok(Val::Str(n.to_owned())),
                None => Err(convert_error(p, &v, def.ty, &enum_detail(def, &v))),
            }
        }
        Kind::EnumList(def) => {
            let mut out = Vec::new();
            for v in values.iter().flat_map(|v| split_list(v)) {
                match enum_name(def, &v) {
                    Some(n) => out.push(n.to_owned()),
                    None => {
                        return Err(Error::new(format!(
                            "Cannot process argument transformation on parameter '{}'. Cannot convert value \"{v}\" to type \"{}[]\". Error: \"Cannot convert value \"{v}\" to type \"{}\". {}\"",
                            p.name,
                            def.ty,
                            def.ty,
                            enum_detail(def, &v)
                        )));
                    }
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
                let v = convert(p, &values, attached)?;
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
                bound.vals.insert(p.name, convert(p, &[v], true)?);
                used.push(p);
            }
        }
    }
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
        )));
    }
    Ok(bound)
}
