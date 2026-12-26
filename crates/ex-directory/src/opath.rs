//! The OPATH filter language of the Exchange Management Shell (`-RecipientFilter`, `-Filter`,
//! `-RecipientPreviewFilter`), as accepted by `Get-Recipient`, `New-DynamicDistributionGroup` and friends.
//!
//! ```text
//! expr    := and ("-or" and)*            -or binds weakest
//! and     := not ("-and" not)*
//! not     := "-not" not | "(" expr ")" | PROP op value
//! op      := -eq -ne -gt -lt -ge -le -like -notlike         (-match and any other "-word" is refused)
//! value   := 'text' ("''" is a quote) | "text" (backtick escapes) | number | $null | $var | ${var}
//! ```
//!
//! Semantics follow the way Exchange turns the filter into an LDAP query: comparisons are case-insensitive, a
//! multi-valued property matches when any value does, `-ne` is the negation of `-eq` (so it also matches a
//! recipient without the property), `-like` knows only a leading and/or a trailing `*`, `-eq $null` means "has no
//! value" and `-ne $null` "has a value", `-like '*'` is "has a value".


/// A parse failure; `message` is the text Exchange shows.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct OpathError {
    pub message: String,
}

fn syntax_error(query: &str, pos: usize) -> OpathError {
    OpathError {
        message: format!(
            "Invalid filter syntax. For a description of the filter parameter syntax see the command help.\n\"{query}\" at position {pos}."
        ),
    }
}

fn operator_error(op: &str, query: &str, pos: usize) -> OpathError {
    OpathError {
        message: format!(
            "\"{op}\" is not a valid operator. For a list of supported operators see the command help.\n\"{query}\" at position {pos}."
        ),
    }
}

fn property_error(prop: &str, query: &str, pos: usize) -> OpathError {
    OpathError {
        message: format!(
            "\"{prop}\" is not a recognized filterable property. For a complete list of filterable properties see the command help.\n\"{query}\" at position {pos}."
        ),
    }
}

/// The type of a filterable property; decides how a literal is converted and compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Int,
    Bool,
    /// `RecipientType` (the names of the enum).
    RecipientType,
    /// `RecipientTypeDetails` and `RecipientTypeDetailsValue`.
    RecipientTypeDetails,
    /// A `System.Guid` (`Guid`, `ExchangeGuid`, `ArchiveGuid`).
    Guid,
    /// An `ADObjectId` (`Members`, `MemberOfGroup`, `DirectReports`, `Database`): compared as a DN.
    Dn,
}

/// A value of a property of a recipient (or the literal of a comparison).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Val {
    Text(String),
    Int(i64),
    Bool(bool),
}

impl Val {
    pub fn text(s: impl Into<String>) -> Val {
        Val::Text(s.into())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    Gt,
    Lt,
    Ge,
    Le,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Match {
    Full,
    Prefix,
    Suffix,
    Sub,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
    /// Property (canonical name) has a value.
    Exists(String),
    Cmp {
        prop: String,
        op: Cmp,
        value: Val,
    },
    Text {
        prop: String,
        mode: Match,
        text: String,
    },
}

/// Where property names and types come from.
pub trait Schema {
    /// The canonical name and type of a filterable property (case-insensitive lookup).
    fn lookup(&self, name: &str) -> Option<(&'static str, Kind)>;
}

/// What a filter is evaluated against: the values of a property of one recipient (empty: not set).
pub trait Subject {
    fn values(&self, prop: &str) -> Vec<Val>;
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Prop(String),
    Str(String),
    Num(String),
    Var(String),
    LParen,
    RParen,
    Or,
    And,
    Not,
    Op(&'static str),
    Match,
    Unsupported(String),
}

fn lex(q: &str) -> Result<Vec<(Tok, usize)>, OpathError> {
    let chars: Vec<char> = q.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let start = i + 1; // 1-based column
        match c {
            c if c.is_whitespace() => i += 1,
            '(' => {
                out.push((Tok::LParen, start));
                i += 1;
            }
            ')' => {
                out.push((Tok::RParen, start));
                i += 1;
            }
            '\'' => {
                let mut s = String::new();
                i += 1;
                loop {
                    match chars.get(i) {
                        None => return Err(syntax_error(q, start)),
                        Some('\'') if chars.get(i + 1) == Some(&'\'') => {
                            s.push('\'');
                            i += 2;
                        }
                        Some('\'') => {
                            i += 1;
                            break;
                        }
                        Some(&ch) => {
                            s.push(ch);
                            i += 1;
                        }
                    }
                }
                out.push((Tok::Str(s), start));
            }
            '"' => {
                let mut s = String::new();
                i += 1;
                loop {
                    match chars.get(i) {
                        None => return Err(syntax_error(q, start)),
                        Some('`') if matches!(chars.get(i + 1), Some('\'' | '"')) => {
                            s.push(chars[i + 1]);
                            i += 2;
                        }
                        Some('"') => {
                            i += 1;
                            break;
                        }
                        Some(&ch) => {
                            s.push(ch);
                            i += 1;
                        }
                    }
                }
                out.push((Tok::Str(s), start));
            }
            '$' => {
                i += 1;
                let mut name = String::new();
                if chars.get(i) == Some(&'{') {
                    i += 1;
                    while let Some(&ch) = chars.get(i) {
                        i += 1;
                        if ch == '}' {
                            break;
                        }
                        name.push(ch);
                    }
                } else {
                    while let Some(&ch) = chars.get(i) {
                        if ch.is_alphanumeric() || ch == '_' {
                            name.push(ch);
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
                if name.is_empty() {
                    return Err(syntax_error(q, start));
                }
                out.push((Tok::Var(name), start));
            }
            '-' if chars.get(i + 1).is_some_and(|d| d.is_ascii_alphabetic()) => {
                let mut w = String::from("-");
                i += 1;
                while let Some(&ch) = chars.get(i) {
                    if ch.is_ascii_alphabetic() {
                        w.push(ch);
                        i += 1;
                    } else {
                        break;
                    }
                }
                let t = match w.to_ascii_lowercase().as_str() {
                    "-or" => Tok::Or,
                    "-and" => Tok::And,
                    "-not" => Tok::Not,
                    "-eq" => Tok::Op("eq"),
                    "-ne" => Tok::Op("ne"),
                    "-gt" => Tok::Op("gt"),
                    "-lt" => Tok::Op("lt"),
                    "-ge" => Tok::Op("ge"),
                    "-le" => Tok::Op("le"),
                    "-like" => Tok::Op("like"),
                    "-notlike" => Tok::Op("notlike"),
                    "-match" => Tok::Match,
                    _ => Tok::Unsupported(w),
                };
                out.push((t, start));
            }
            c if c.is_ascii_digit()
                || (c == '-' && chars.get(i + 1).is_some_and(char::is_ascii_digit)) =>
            {
                let mut s = String::from(c);
                i += 1;
                while let Some(&ch) = chars.get(i) {
                    if ch.is_ascii_digit() || ch == '.' {
                        s.push(ch);
                        i += 1;
                    } else {
                        break;
                    }
                }
                out.push((Tok::Num(s), start));
            }
            c if c.is_alphabetic() || c == '_' => {
                let mut s = String::from(c);
                i += 1;
                while let Some(&ch) = chars.get(i) {
                    if ch.is_alphanumeric() || ch == '_' || ch == '.' {
                        s.push(ch);
                        i += 1;
                    } else {
                        break;
                    }
                }
                out.push((Tok::Prop(s), start));
            }
            _ => return Err(syntax_error(q, start)),
        }
    }
    Ok(out)
}

struct Parser<'a> {
    q: &'a str,
    toks: Vec<(Tok, usize)>,
    pos: usize,
    schema: &'a dyn Schema,
}

enum Lit {
    Null,
    Text(String),
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos).map(|(t, _)| t)
    }

    fn here(&self) -> usize {
        self.toks
            .get(self.pos)
            .map_or(self.q.chars().count() + 1, |(_, p)| *p)
    }

    fn fail<T>(&self) -> Result<T, OpathError> {
        Err(syntax_error(self.q, self.here()))
    }

    fn or(&mut self) -> Result<Expr, OpathError> {
        let mut left = self.and()?;
        while self.peek() == Some(&Tok::Or) {
            self.pos += 1;
            let right = self.and()?;
            left = Expr::Or(vec![left, right]);
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Expr, OpathError> {
        let mut left = self.not()?;
        while self.peek() == Some(&Tok::And) {
            self.pos += 1;
            let right = self.not()?;
            left = Expr::And(vec![left, right]);
        }
        Ok(left)
    }

    fn not(&mut self) -> Result<Expr, OpathError> {
        match self.peek() {
            Some(Tok::Not) => {
                self.pos += 1;
                Ok(Expr::Not(Box::new(self.not()?)))
            }
            Some(Tok::LParen) => {
                self.pos += 1;
                let e = self.or()?;
                if self.peek() != Some(&Tok::RParen) {
                    return self.fail();
                }
                self.pos += 1;
                Ok(e)
            }
            Some(Tok::Prop(_)) => self.comparison(),
            Some(Tok::Unsupported(w)) => Err(operator_error(w, self.q, self.here())),
            Some(Tok::Match) => Err(operator_error("-match", self.q, self.here())),
            _ => self.fail(),
        }
    }

    fn comparison(&mut self) -> Result<Expr, OpathError> {
        let (Some((Tok::Prop(name), name_pos)), _) = (self.toks.get(self.pos).cloned(), 0) else {
            return self.fail();
        };
        self.pos += 1;
        let op_pos = self.here();
        let op = match self.peek() {
            Some(Tok::Op(o)) => *o,
            Some(Tok::Match) => {
                // Exchange reports the parser position after the lookahead: the end of the query when the
                // comparison is the last thing in it.
                let after = self
                    .toks
                    .get(self.pos + 2)
                    .map_or(self.q.chars().count() + 1, |(_, p)| *p);
                return Err(operator_error("-match", self.q, after));
            }
            Some(Tok::Unsupported(w)) => return Err(operator_error(w, self.q, op_pos)),
            _ => return self.fail(),
        };
        self.pos += 1;
        let lit = match self.peek().cloned() {
            Some(Tok::Str(s)) => Lit::Text(s),
            Some(Tok::Num(n)) => Lit::Text(n),
            Some(Tok::Var(v)) if v.eq_ignore_ascii_case("null") => Lit::Null,
            Some(Tok::Var(_)) => {
                return Err(OpathError {
                    message: format!(
                        "This filter parameter does not accept filters that contain variables. For a description of the filter parameter syntax, see the command help.\n\"{}\" at position {}.",
                        self.q,
                        self.here()
                    ),
                });
            }
            _ => return self.fail(),
        };
        let _value_pos = self.here();
        self.pos += 1;
        // The property is looked up when the parser reduces it, which is before the operator is checked for
        // validity of the value: an unknown property is reported first.
        let Some((prop, kind)) = self.schema.lookup(&name) else {
            return Err(property_error(&name, self.q, name_pos));
        };
        let prop = prop.to_owned();
        Ok(match lit {
            Lit::Null => match op {
                "eq" => Expr::Not(Box::new(Expr::Exists(prop))),
                _ => Expr::Exists(prop),
            },
            Lit::Text(t) if t == "*" || t == "**" => match op {
                "like" => Expr::Exists(prop),
                "eq" => Expr::Text {
                    prop,
                    mode: Match::Full,
                    text: t,
                },
                "notlike" => Expr::Not(Box::new(Expr::Exists(prop))),
                _ => Expr::Not(Box::new(Expr::Exists(prop))),
            },
            Lit::Text(t) => match op {
                "like" => like(prop, &t),
                "notlike" => Expr::Not(Box::new(like(prop, &t))),
                // A flags value (`A, B`) of `RecipientTypeDetails` is a bit mask filter that matches any of the flags
                // (the control panel's `StringExtension.ToRecipeintFilterString` sends such a list).
                "eq" | "ne" if kind == Kind::RecipientTypeDetails && t.contains(',') => {
                    let mut any = Vec::new();
                    for part in t.split(',') {
                        let value = convert(part.trim(), kind).ok_or_else(|| OpathError {
                            message: format!("The value \"{t}\" could not be converted to type {}.", type_name(kind)),
                        })?;
                        any.push(Expr::Cmp { prop: prop.clone(), op: Cmp::Eq, value });
                    }
                    if op == "eq" { Expr::Or(any) } else { Expr::Not(Box::new(Expr::Or(any))) }
                }
                _ => {
                    let value = convert(&t, kind).ok_or_else(|| OpathError {
                        message: format!(
                            "The value \"{t}\" could not be converted to type {}.",
                            type_name(kind)
                        ),
                    })?;
                    match op {
                        "eq" => Expr::Cmp {
                            prop,
                            op: Cmp::Eq,
                            value,
                        },
                        "ne" => Expr::Not(Box::new(Expr::Cmp {
                            prop,
                            op: Cmp::Eq,
                            value,
                        })),
                        "gt" => Expr::Cmp {
                            prop,
                            op: Cmp::Gt,
                            value,
                        },
                        "lt" => Expr::Cmp {
                            prop,
                            op: Cmp::Lt,
                            value,
                        },
                        "ge" => Expr::Cmp {
                            prop,
                            op: Cmp::Ge,
                            value,
                        },
                        _ => Expr::Cmp {
                            prop,
                            op: Cmp::Le,
                            value,
                        },
                    }
                }
            },
        })
    }
}

fn type_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Text => "System.String",
        Kind::Int => "System.Int32",
        Kind::Bool => "System.Boolean",
        Kind::RecipientType => "Microsoft.Exchange.Data.Directory.Recipient.RecipientType",
        Kind::RecipientTypeDetails => {
            "Microsoft.Exchange.Data.Directory.Recipient.RecipientTypeDetails"
        }
        Kind::Guid => "System.Guid",
        Kind::Dn => "Microsoft.Exchange.Data.Directory.ADObjectId",
    }
}

fn like(prop: String, t: &str) -> Expr {
    let (mut text, mut mode) = (t, Match::Full);
    if let Some(rest) = text.strip_prefix('*') {
        text = rest;
        mode = Match::Suffix;
    }
    if let Some(rest) = text.strip_suffix('*') {
        text = rest;
        mode = if mode == Match::Suffix {
            Match::Sub
        } else {
            Match::Prefix
        };
    }
    Expr::Text {
        prop,
        mode,
        text: text.to_owned(),
    }
}

/// Converts the literal of a comparison to the type of the property.
fn convert(t: &str, kind: Kind) -> Option<Val> {
    match kind {
        Kind::Text => Some(Val::Text(t.to_owned())),
        Kind::Int => t
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|n| i32::try_from(*n).is_ok())
            .map(Val::Int),
        Kind::Bool => match t.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => Some(Val::Bool(true)),
            "false" | "0" => Some(Val::Bool(false)),
            _ => None,
        },
        Kind::RecipientType => crate::recipient_type::RECIPIENT_TYPES
            .iter()
            .find(|n| n.eq_ignore_ascii_case(t.trim()))
            .map(|n| Val::Text((*n).to_owned())),
        Kind::RecipientTypeDetails => {
            crate::recipient_type::details_name(t.trim()).map(|n| Val::Text(n.to_owned()))
        }
        // The filter converts the literal with Guid.Parse; an ADObjectId literal that names no object matches nothing.
        Kind::Guid => uuid::Uuid::parse_str(t.trim()).ok().map(|g| Val::Text(g.to_string())),
        Kind::Dn => Some(Val::Text(crate::objprops::normalize_dn(t))),
    }
}

/// Parses a filter. An empty string yields `None` (no filter).
pub fn parse(query: &str, schema: &dyn Schema) -> Result<Option<Expr>, OpathError> {
    let toks = lex(query)?;
    if toks.is_empty() {
        return Ok(None);
    }
    let mut p = Parser {
        q: query,
        toks,
        pos: 0,
        schema,
    };
    let e = p.or()?;
    if p.pos < p.toks.len() {
        return p.fail();
    }
    Ok(Some(e))
}

fn eq_val(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Text(x), Val::Text(y)) => x.to_lowercase() == y.to_lowercase(),
        (Val::Int(x), Val::Int(y)) => x == y,
        (Val::Bool(x), Val::Bool(y)) => x == y,
        _ => false,
    }
}

fn ord_val(a: &Val, b: &Val) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (Val::Text(x), Val::Text(y)) => Some(x.to_lowercase().cmp(&y.to_lowercase())),
        (Val::Int(x), Val::Int(y)) => Some(x.cmp(y)),
        (Val::Bool(x), Val::Bool(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

impl Expr {
    /// Does the subject match?
    pub fn matches(&self, s: &dyn Subject) -> bool {
        match self {
            Expr::And(v) => v.iter().all(|e| e.matches(s)),
            Expr::Or(v) => v.iter().any(|e| e.matches(s)),
            Expr::Not(e) => !e.matches(s),
            Expr::Exists(p) => !s.values(p).is_empty(),
            Expr::Cmp { prop, op, value } => s.values(prop).iter().any(|v| match op {
                Cmp::Eq => eq_val(v, value),
                Cmp::Gt => ord_val(v, value).is_some_and(|o| o.is_gt()),
                Cmp::Lt => ord_val(v, value).is_some_and(|o| o.is_lt()),
                Cmp::Ge => ord_val(v, value).is_some_and(|o| o.is_ge()),
                Cmp::Le => ord_val(v, value).is_some_and(|o| o.is_le()),
            }),
            Expr::Text { prop, mode, text } => {
                let needle = text.to_lowercase();
                s.values(prop).iter().any(|v| {
                    let Val::Text(h) = v else { return false };
                    let h = h.to_lowercase();
                    match mode {
                        Match::Full => h == needle,
                        Match::Prefix => h.starts_with(&needle),
                        Match::Suffix => h.ends_with(&needle),
                        Match::Sub => h.contains(&needle),
                    }
                })
            }
        }
    }

    /// The filter in the infix form Exchange stores and shows (`RecipientFilter`).
    pub fn infix(&self) -> String {
        match self {
            Expr::And(v) => format!(
                "({})",
                v.iter()
                    .map(|e| format!("({})", e.infix()))
                    .collect::<Vec<_>>()
                    .join(" -and ")
            ),
            Expr::Or(v) => format!(
                "({})",
                v.iter()
                    .map(|e| format!("({})", e.infix()))
                    .collect::<Vec<_>>()
                    .join(" -or ")
            ),
            Expr::Not(e) => format!("-not({})", e.infix()),
            Expr::Exists(p) => format!("{p} -ne $null"),
            Expr::Cmp { prop, op, value } => {
                let o = match op {
                    Cmp::Eq => "-eq",
                    Cmp::Gt => "-gt",
                    Cmp::Lt => "-lt",
                    Cmp::Ge => "-ge",
                    Cmp::Le => "-le",
                };
                let v = match value {
                    Val::Text(t) => format!("'{}'", t.replace('\'', "''")),
                    Val::Int(n) => n.to_string(),
                    Val::Bool(b) => format!("'{}'", if *b { "True" } else { "False" }),
                };
                format!("{prop} {o} {v}")
            }
            Expr::Text { prop, mode, text } => {
                let t = text.replace('\'', "''");
                match mode {
                    Match::Full => format!("{prop} -eq '{t}'"),
                    Match::Prefix => format!("{prop} -like '{t}*'"),
                    Match::Suffix => format!("{prop} -like '*{t}'"),
                    Match::Sub => format!("{prop} -like '*{t}*'"),
                }
            }
        }
    }
}

/// Conjunction of filters; `None` entries are skipped.
pub fn and_together(parts: Vec<Expr>) -> Option<Expr> {
    match parts.len() {
        0 => None,
        1 => parts.into_iter().next(),
        _ => Some(Expr::And(parts)),
    }
}
